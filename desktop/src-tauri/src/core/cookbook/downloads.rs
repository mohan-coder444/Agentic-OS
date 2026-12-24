// The download manager: resumable, verified, cancellable Hugging Face
// downloads with live progress, ported from `app.py`'s `_run_download` and
// its fetch helpers.
//
// The invariants that matter are all about not trusting bytes:
//   - a file lands at its final name only after every segment is covered,
//     lengths match what the hub reported, and the SHA-256 matches whenever
//     the hub supplies one (an etag that is a 64-hex digest);
//   - resume trusts only segment hashes recorded in the `.parts.json`
//     sidecar and re-verified against the partial file — never a length, and
//     never a sidecar whose revision/validator/size no longer matches;
//   - a server that ignores a Range (200 from offset 0) restarts the file
//     instead of stitching;
//   - partials live under `<repo>/.partial/<file>.part` until the rename.
// At most two workers run at once, and the slot is held from `start` until
// the worker fully terminates — through auto-registration and through
// cancellation. A per-repo key held only while a worker touches files keeps
// a delete or a second download of the same repo from interleaving writes.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::{FutureExt, StreamExt, stream::FuturesUnordered};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use tokio::time::{Instant as TokioInstant, timeout, timeout_at};
use tokio_util::sync::CancellationToken;

use super::BoxFut;
use super::hub::{HubApi, HubError};
use super::ollama::OllamaApi;
use super::paths::{valid_include, valid_repo_id};
use super::state::Store;

pub use super::hub::HubBody;

// ---------------------------------------------------------------------------
// Job handle
// ---------------------------------------------------------------------------

struct JobInner {
    job_id: String,
    repo_id: String,
    cancelled: CancellationToken,
    fields: StdMutex<Map<String, Value>>,
}

/// A cheap clone handle to one job: progress updates merge into its field
/// map, and cancellation is a flag plus a wakeup for the worker's stream
/// loop. The token that authorised the download is never stored here.
#[derive(Clone)]
pub struct JobHandle {
    inner: Arc<JobInner>,
}

impl JobHandle {
    pub fn new(job_id: String, repo_id: String, fields: Map<String, Value>) -> Self {
        Self {
            inner: Arc::new(JobInner {
                job_id,
                repo_id,
                cancelled: CancellationToken::new(),
                fields: StdMutex::new(fields),
            }),
        }
    }

    pub fn job_id(&self) -> &str {
        &self.inner.job_id
    }

    pub fn repo_id(&self) -> &str {
        &self.inner.repo_id
    }

    /// Merges `fields` into the job's live record.
    pub fn update(&self, fields: Map<String, Value>) {
        let mut lock = self
            .inner
            .fields
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        lock.extend(fields);
    }

    /// The job's live record as one JSON object.
    pub fn snapshot(&self) -> Value {
        let lock = self
            .inner
            .fields
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        Value::Object(lock.clone())
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.is_cancelled()
    }

    pub fn cancel(&self) {
        self.inner.cancelled.cancel();
    }

    fn status(&self) -> String {
        let lock = self
            .inner
            .fields
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        lock.get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    fn is_terminal(&self) -> bool {
        matches!(self.status().as_str(), "done" | "error" | "cancelled")
    }
}

// ---------------------------------------------------------------------------
// Public contracts
// ---------------------------------------------------------------------------

/// Why an auto-registration could not run. Task 11's registrar maps its
/// outcomes onto these; `NoAutoRegister` answers `OllamaUnavailable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterError {
    Collision,
    OllamaUnavailable,
    Cancelled,
    Failed(String),
}

/// Registers a freshly downloaded GGUF with the host Ollama. Injectable so
/// the manager's own tests (and this build step) can run without Ollama:
/// production wires `NoAutoRegister` until the serve registrar lands.
pub trait AutoRegister: Send + Sync {
    fn register_auto(
        &self,
        repo_id: &str,
        file: &Path,
        job: &JobHandle,
    ) -> BoxFut<'_, Result<String, RegisterError>>;

    /// Registration under an explicit collision policy (an explicit Run):
    /// `Auto` behaves exactly like `register_auto`; `Explicit` may register
    /// under a suffixed name instead of colliding. The default keeps test
    /// fakes honest about auto registration only.
    fn register_mode(
        &self,
        repo_id: &str,
        file: &Path,
        mode: super::register::RegisterMode,
        job: &JobHandle,
    ) -> BoxFut<'_, Result<String, RegisterError>> {
        let _ = mode;
        self.register_auto(repo_id, file, job)
    }
}

/// The registrar this build step ships: registration is unavailable, so a
/// finished GGUF download reports "Ollama offline — press Run to register".
pub struct NoAutoRegister;

impl AutoRegister for NoAutoRegister {
    fn register_auto(
        &self,
        _repo_id: &str,
        _file: &Path,
        _job: &JobHandle,
    ) -> BoxFut<'_, Result<String, RegisterError>> {
        Box::pin(async { Err(RegisterError::OllamaUnavailable) })
    }
}

#[derive(Debug)]
pub enum StartError {
    Invalid(String),
    TooMany,
}

#[derive(Debug)]
pub enum CancelError {
    Unknown,
}

#[derive(Debug)]
pub enum DeleteError {
    Running,
    Invalid,
    Io(String),
}

/// Manager tuning. Production defaults mirror `app.py`: two concurrent
/// downloads, segmentation at 32 MiB into four ranges, four attempts, and
/// an 8 GiB free-space reserve that every worker's reservation counts
/// against (`reserve_bytes` itself, plus all live reservations).
pub struct DownloadConfig {
    pub max_concurrent: usize,
    pub segment_threshold: u64,
    pub segments: usize,
    pub attempts: u32,
    pub connect_timeout: Duration,
    pub idle_timeout: Duration,
    pub reserve_bytes: u64,
    pub free_space: Arc<dyn Fn(&Path) -> u64 + Send + Sync>,
    /// Budget for waiting on admission, running workers, and the history
    /// writes that record cancelled jobs during `shutdown`.
    pub shutdown_timeout: Duration,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            max_concurrent: 2,
            segment_threshold: 32 * 1024 * 1024,
            segments: 4,
            attempts: 4,
            connect_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(60),
            reserve_bytes: 8 * 1024 * 1024 * 1024,
            free_space: Arc::new(disk_free),
            shutdown_timeout: Duration::from_secs(3),
        }
    }
}

/// Free bytes on the volume holding `path`. Windows goes through
/// `GetDiskFreeSpaceExW`; a failed probe cannot guarantee the reserve.
pub fn disk_free(path: &Path) -> u64 {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        unsafe extern "system" {
            fn GetDiskFreeSpaceExW(
                directory: *const u16,
                free_for_caller: *mut u64,
                total_bytes: *mut u64,
                total_free: *mut u64,
            ) -> i32;
        }
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free_for_caller: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free_for_caller,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok != 0 {
            return free_for_caller;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
    0
}

// ---------------------------------------------------------------------------
// Manager
// ---------------------------------------------------------------------------

pub(super) const SAFETENSORS_NOTE: &str =
    "safetensors weights — Running needs a GGUF build (Ollama can't serve safetensors)";
pub(super) const TOO_MANY_DETAIL: &str =
    "Two downloads are already running. Wait for one to finish, then try again.";

struct Worker {
    job: JobHandle,
    task: tokio::task::JoinHandle<()>,
    repo_gate: Arc<Mutex<()>>,
}

#[derive(Default)]
struct Registry {
    stopped: bool,
    workers: Vec<Worker>,
}

pub struct DownloadManager {
    engine: Arc<Engine>,
    registry: StdMutex<Registry>,
    admission: Mutex<()>,
}

struct Engine {
    store: Arc<Store>,
    hub: Arc<dyn HubApi>,
    registrar: Arc<dyn AutoRegister>,
    cfg: DownloadConfig,
    reserved: StdMutex<u64>,
}

impl DownloadManager {
    pub fn offline(store: Arc<Store>, ollama: Arc<dyn OllamaApi>) -> Self {
        Self::new(
            store,
            Arc::new(super::hub::HttpHub::offline()),
            ollama,
            Arc::new(NoAutoRegister),
            DownloadConfig::default(),
        )
    }

    pub fn new(
        store: Arc<Store>,
        hub: Arc<dyn HubApi>,
        _ollama: Arc<dyn OllamaApi>,
        registrar: Arc<dyn AutoRegister>,
        cfg: DownloadConfig,
    ) -> Self {
        Self {
            engine: Arc::new(Engine {
                store,
                hub,
                registrar,
                cfg,
                reserved: StdMutex::default(),
            }),
            registry: StdMutex::default(),
            admission: Mutex::default(),
        }
    }

    fn registry(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub async fn start(
        &self,
        repo_id: &str,
        include: Option<&str>,
        token: Option<&str>,
    ) -> Result<String, StartError> {
        let include = include.filter(|s| !s.is_empty());
        let invalid = || StartError::Invalid("Invalid download request".into());
        if !valid_repo_id(repo_id)
            || self.engine.store.paths().repo_dir(repo_id).is_err()
            || include.is_some_and(|s| !valid_include(s) || s.len() > 256)
            || contains_token(repo_id, token)
        {
            return Err(invalid());
        }
        let _admission = self.admission.lock().await;
        let mut registry = self.registry();
        if registry.stopped {
            return Err(invalid());
        }
        let workers = &mut registry.workers;
        if workers.iter().filter(|w| !w.task.is_finished()).count()
            >= self.engine.cfg.max_concurrent
        {
            return Err(StartError::TooMany);
        }
        if workers.len() >= super::state::HISTORY_CAP
            && let Some(old) = workers.iter().position(|w| w.task.is_finished())
        {
            workers.remove(old);
        }
        let id = loop {
            let mut bytes = [0; 4];
            getrandom::fill(&mut bytes).map_err(|_| invalid())?;
            let id = format!("cookbook-dl-{}", hex(&bytes));
            if workers.iter().all(|w| w.job.job_id() != id) {
                break id;
            }
        };
        let initial = json!({"job_id":id,"repo_id":repo_id,"kind":"download","status":"queued",
            "bytes_done":0,"bytes_total":0,"speed_bps":0,"eta_s":null,"started_at":now_seconds(),
            "files_total":0,"files_done":0,"current_file":null,"elapsed_s":0,"path":null,
            "ollama_name":null,"run_note":null,"error":null});
        let job = JobHandle::new(
            id.clone(),
            repo_id.into(),
            initial.as_object().unwrap().clone(),
        );
        // Registration can take a model key, so serialize the whole job with
        // a separate gate and release the store's repo key before registering.
        let repo_gate = workers
            .iter()
            .find(|w| w.job.repo_id().eq_ignore_ascii_case(repo_id))
            .map(|w| w.repo_gate.clone())
            .unwrap_or_default();
        let task = tokio::spawn(self.engine.clone().worker(
            job.clone(),
            repo_gate.clone(),
            include.map(str::to_owned),
            token.map(str::to_owned),
        ));
        workers.push(Worker {
            job,
            task,
            repo_gate,
        });
        Ok(id)
    }

    /// Starts an explicit Run (`POST /serve`): a `kind: "serve"` job that
    /// registers an already-downloaded GGUF with Ollama. The job id is
    /// derived like RC3's (`cookbook-run-<8 hex>`); the file is picked by
    /// the worker (the requested name, else the largest managed `.gguf`).
    pub async fn start_run(
        &self,
        repo_id: &str,
        filename: Option<String>,
    ) -> Result<String, StartError> {
        let invalid = || StartError::Invalid("Invalid download request".into());
        if !valid_repo_id(repo_id)
            || self.engine.store.paths().repo_dir(repo_id).is_err()
            || filename
                .as_deref()
                .is_some_and(|name| name.contains(['/', '\\']) || name.contains(".."))
        {
            return Err(invalid());
        }
        let _admission = self.admission.lock().await;
        let mut registry = self.registry();
        if registry.stopped {
            return Err(invalid());
        }
        let workers = &mut registry.workers;
        if workers.len() >= super::state::HISTORY_CAP
            && let Some(old) = workers.iter().position(|w| w.task.is_finished())
        {
            workers.remove(old);
        }
        let id = loop {
            let mut bytes = [0; 4];
            getrandom::fill(&mut bytes).map_err(|_| invalid())?;
            let id = format!("cookbook-run-{}", hex(&bytes));
            if workers.iter().all(|w| w.job.job_id() != id) {
                break id;
            }
        };
        let initial = json!({"job_id":id,"repo_id":repo_id,"kind":"serve","status":"running",
            "bytes_done":0,"bytes_total":0,"speed_bps":0,"eta_s":null,"started_at":now_seconds(),
            "files_total":0,"files_done":0,"current_file":filename,"elapsed_s":0,"path":null,
            "ollama_name":null,"run_note":null,"error":null});
        let job = JobHandle::new(
            id.clone(),
            repo_id.into(),
            initial.as_object().unwrap().clone(),
        );
        let task = tokio::spawn(self.engine.clone().serve_worker(job.clone(), filename));
        workers.push(Worker {
            job,
            task,
            repo_gate: Arc::default(),
        });
        Ok(id)
    }

    pub async fn cancel(&self, job_id: &str) -> Result<Value, CancelError> {
        let registry = self.registry();
        let job = &registry
            .workers
            .iter()
            .find(|w| w.job.job_id() == job_id)
            .ok_or(CancelError::Unknown)?
            .job;
        let status = if job.is_terminal() {
            job.status()
        } else {
            job.cancel();
            "cancelling".into()
        };
        Ok(json!({"ok":true,"status":status}))
    }

    pub fn status(&self, job_id: &str) -> Option<Value> {
        self.registry()
            .workers
            .iter()
            .find(|w| w.job.job_id() == job_id)
            .map(|w| w.job.snapshot())
    }

    pub(super) fn snapshots(&self) -> Vec<Value> {
        self.registry()
            .workers
            .iter()
            .rev()
            .map(|w| w.job.snapshot())
            .collect()
    }

    fn busy(&self, repo: &str) -> bool {
        self.registry()
            .workers
            .iter()
            .any(|w| w.job.repo_id().eq_ignore_ascii_case(repo) && !w.task.is_finished())
    }

    pub async fn delete_repo(&self, repo_id: &str) -> Result<Value, DeleteError> {
        let store = &self.engine.store;
        if !valid_repo_id(repo_id) {
            return Err(DeleteError::Invalid);
        }
        if self.busy(repo_id) {
            return Err(DeleteError::Running);
        }
        let _key = store
            .locks()
            .lock(&super::state::repo_lock_key(repo_id))
            .await;
        let _admission = self.admission.lock().await;
        if self.busy(repo_id) {
            return Err(DeleteError::Running);
        }
        if self.registry().stopped {
            return Err(DeleteError::Invalid);
        }
        let _root = pin_dir(store.paths().root()).map_err(|_| DeleteError::Invalid)?;
        let _downloads =
            pin_dir(&store.paths().downloads_dir()).map_err(|_| DeleteError::Invalid)?;
        let dir = store
            .paths()
            .repo_dir(repo_id)
            .map_err(|_| DeleteError::Invalid)?;
        let io_error = |_: io::Error| DeleteError::Io("Could not remove download".into());
        let mut removed = Vec::new();
        if dir.try_exists().map_err(io_error)? {
            check_tree(&dir).map_err(|_| DeleteError::Invalid)?;
            // std's Windows implementation opens entries without following
            // reparses, including a replacement between validation and removal.
            fs::remove_dir_all(&dir).map_err(io_error)?;
            removed.push(dir);
        }
        let purged = store.purge_jobs_for_repo(repo_id).await.map_err(io_error)?;
        self.registry()
            .workers
            .retain(|w| !w.job.repo_id().eq_ignore_ascii_case(repo_id));
        Ok(
            json!({"ok":true,"removed":removed,"history_purged":purged,"ollama_purged":[],"bytes_freed":0}),
        )
    }

    fn stop(&self) {
        let mut registry = self.registry();
        registry.stopped = true;
        for w in &registry.workers {
            if !w.job.is_terminal() {
                w.job.cancel();
            }
        }
    }

    /// Stops admission, cancels every job, and waits up to `shutdown_timeout`
    /// for workers to finish. A worker that does not finish is aborted, and
    /// its cancellation is recorded in history. Returns `false` when a worker
    /// could not be confirmed stopped or its cancellation could not be saved.
    pub async fn shutdown(&self) -> bool {
        self.stop();
        let budget = self.engine.cfg.shutdown_timeout;
        let deadline = TokioInstant::now() + budget;
        // Preserve the final third of the single budget for joining aborted
        // workers and persisting every cancellation row.
        let grace_deadline = deadline - budget / 3;
        timeout_at(deadline, async {
            let _admission = self.admission.lock().await;
            if timeout_at(grace_deadline, self.drained()).await.is_ok() {
                return true;
            }

            let (handles, aborted) = {
                let mut registry = self.registry();
                let mut handles = Vec::with_capacity(registry.workers.len());
                let mut aborted = Vec::new();
                for worker in registry.workers.drain(..) {
                    let was_running = !worker.task.is_finished();
                    if was_running {
                        worker.task.abort();
                        let terminal = fields(&[
                            ("status", json!("cancelled")),
                            ("error", Value::Null),
                            ("speed_bps", json!(0)),
                            ("eta_s", Value::Null),
                        ]);
                        let mut row = worker.job.snapshot();
                        row.as_object_mut().unwrap().extend(terminal.clone());
                        aborted.push((worker.job, terminal, row));
                    }
                    handles.push((worker.task, was_running));
                }
                (handles, aborted)
            };

            let mut confirmed = true;
            for (handle, aborted) in handles {
                match handle.await {
                    Ok(()) => {}
                    Err(error) if aborted && error.is_cancelled() => {}
                    Err(_) => confirmed = false,
                }
            }
            let mut all_saved = confirmed;
            for (job, mut terminal, row) in aborted {
                let saved = confirmed && self.engine.store.record_job(row).await.is_ok();
                if !saved {
                    terminal.insert("status".into(), json!("error"));
                    terminal.insert("error".into(), json!("Could not save download history"));
                }
                job.update(terminal);
                all_saved &= saved;
            }
            all_saved
        })
        .await
        .unwrap_or(false)
    }

    async fn drained(&self) {
        while self
            .registry()
            .workers
            .iter()
            .any(|w| !w.task.is_finished())
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

impl Drop for DownloadManager {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::future::pending;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use tokio::sync::oneshot;

    /// A temp root created exclusively by this test process. Removal runs
    /// only for the root this guard created; a pre-existing directory with
    /// the same candidate name is skipped, never adopted or deleted.
    struct TestRoot {
        path: PathBuf,
    }

    impl TestRoot {
        fn claim() -> Self {
            static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);
            loop {
                let serial = NEXT_ROOT.fetch_add(1, Ordering::SeqCst);
                let candidate = std::env::temp_dir().join(format!(
                    "nexus-download-shutdown-{}-{serial}",
                    std::process::id()
                ));
                match std::fs::create_dir(&candidate) {
                    Ok(()) => return Self { path: candidate },
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => {
                        panic!("create test root {}: {error}", candidate.display());
                    }
                }
            }
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    /// Field order is the drop order: the manager (and its engine's store
    /// clone) and this store handle are gone before the root is removed.
    struct Fixture {
        manager: DownloadManager,
        store: Arc<Store>,
        _root: TestRoot,
    }

    fn manager(timeout: Duration) -> Fixture {
        let root = TestRoot::claim();
        let paths = super::super::paths::CookbookPaths::new(root.path.clone()).expect("paths");
        let store = Arc::new(Store::open(paths).expect("store"));
        let mut manager = DownloadManager::offline(
            store.clone(),
            Arc::new(super::super::ollama::HttpOllama::loopback(1)),
        );
        Arc::get_mut(&mut manager.engine)
            .expect("unique engine")
            .cfg
            .shutdown_timeout = timeout;
        Fixture {
            manager,
            store,
            _root: root,
        }
    }

    fn fake_job(job_id: &str, repo_id: &str) -> JobHandle {
        // Mirror the fields production `start` seeds: `snapshot` clones only
        // this map, so the identities must live here, not just in the
        // separate `JobHandle::new` arguments.
        JobHandle::new(
            job_id.into(),
            repo_id.into(),
            fields(&[
                ("job_id", json!(job_id)),
                ("repo_id", json!(repo_id)),
                ("kind", json!("download")),
                ("status", json!("downloading")),
            ]),
        )
    }

    #[tokio::test]
    async fn forced_shutdown_joins_releases_and_persists_cancellation() {
        let fixture = manager(Duration::from_millis(300));
        let manager = &fixture.manager;
        let dropped = Arc::new(AtomicBool::new(false));
        let dropped_by_task = dropped.clone();
        let (ready_tx, ready_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            struct DropMark(Arc<AtomicBool>);
            impl Drop for DropMark {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }
            let _mark = DropMark(dropped_by_task);
            let _ = ready_tx.send(());
            pending::<()>().await;
        });
        ready_rx.await.expect("worker started");
        let job = fake_job("shutdown-job", "org/model");
        manager.registry().workers.push(Worker {
            job: job.clone(),
            task,
            repo_gate: Arc::new(Mutex::new(())),
        });

        assert!(manager.shutdown().await);
        assert!(
            dropped.load(Ordering::SeqCst),
            "aborted task was not dropped"
        );
        assert_eq!(job.snapshot()["status"], "cancelled");
        let history = fixture.store.jobs_history().await;
        assert_eq!(history.len(), 1);
        assert_eq!(history[0]["job_id"], "shutdown-job");
        assert_eq!(history[0]["repo_id"], "org/model");
        assert_eq!(history[0]["status"], "cancelled");
        assert!(matches!(
            manager.start("org/another", None, None).await,
            Err(StartError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn blocked_admission_makes_shutdown_fail_and_stays_closed() {
        let fixture = manager(Duration::from_millis(20));
        let manager = &fixture.manager;
        let admission = manager.admission.lock().await;
        assert!(!manager.shutdown().await);
        drop(admission);
        assert!(matches!(
            manager.start("org/model", None, None).await,
            Err(StartError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn forced_shutdown_reserves_time_for_all_cancellation_rows() {
        let fixture = manager(Duration::from_secs(2));
        let manager = &fixture.manager;
        for index in 0..4 {
            let (started_tx, started_rx) = oneshot::channel();
            let task = tokio::spawn(async move {
                let _ = started_tx.send(());
                pending::<()>().await;
            });
            started_rx.await.expect("worker started");
            let job = fake_job(
                &format!("deadline-job-{index}"),
                &format!("org/model-{index}"),
            );
            manager.registry().workers.push(Worker {
                job,
                task,
                repo_gate: Arc::new(Mutex::new(())),
            });
        }
        assert!(manager.shutdown().await);
        let history = fixture.store.jobs_history().await;
        assert_eq!(history.len(), 4);
        assert!(history.iter().all(|row| row["status"] == "cancelled"));
        // Persisted rows may be recorded in shutdown completion order, so
        // compare exact identities as a set, never by position.
        let persisted: BTreeSet<(Option<String>, Option<String>)> = history
            .iter()
            .map(|row| {
                (
                    row["job_id"].as_str().map(str::to_owned),
                    row["repo_id"].as_str().map(str::to_owned),
                )
            })
            .collect();
        let expected: BTreeSet<(Option<String>, Option<String>)> = (0..4)
            .map(|index| {
                (
                    Some(format!("deadline-job-{index}")),
                    Some(format!("org/model-{index}")),
                )
            })
            .collect();
        assert_eq!(persisted, expected);
    }
}

fn contains_token(text: &str, token: Option<&str>) -> bool {
    token.is_some_and(|s| !s.is_empty() && text.contains(s))
}

#[derive(Debug)]
enum Failure {
    Invalid,
    Disk,
    Retry,
    Restart,
    /// The remote file no longer matches the metadata this transfer started
    /// from. The file must be re-measured before any bytes are trusted.
    Changed,
    Cancelled,
    Hub(HubError),
}
type Outcome<T> = Result<T, Failure>;
impl From<io::Error> for Failure {
    fn from(_: io::Error) -> Self {
        Self::Disk
    }
}
impl From<HubError> for Failure {
    fn from(e: HubError) -> Self {
        match e {
            HubError::Transient(_) => Self::Retry,
            HubError::RangeUnsatisfiable => Self::Changed,
            _ => Self::Hub(e),
        }
    }
}

impl Engine {
    async fn worker(
        self: Arc<Self>,
        job: JobHandle,
        gate: Arc<Mutex<()>>,
        include: Option<String>,
        token: Option<String>,
    ) {
        let t0 = Instant::now();
        // Keep the root pinned through the final history write, including
        // when cancellation drops the transfer future before it is polled.
        let root = pin_dir(self.store.paths().root());
        let work = async {
            if root.is_err() {
                return Err(Failure::Disk);
            }
            let _downloads = pin_dir(&self.store.paths().downloads_dir())?;
            self.transition(&job, "waiting").await?;
            let _gate = gate.lock().await;
            self.run(&job, include.as_deref(), token.as_deref(), t0)
                .await
        };
        let outcome = tokio::select! {
            biased;
            _=job.inner.cancelled.cancelled()=>Err(Failure::Cancelled),
            result=std::panic::AssertUnwindSafe(work).catch_unwind()=>result.unwrap_or(Err(Failure::Invalid)),
        };
        let (status, error) = match outcome {
            Ok(()) => ("done", Value::Null),
            Err(Failure::Cancelled) => ("cancelled", Value::Null),
            Err(Failure::Disk) => (
                "error",
                json!("Insufficient disk space or storage unavailable"),
            ),
            Err(Failure::Retry) => ("error", json!("Hub temporarily unavailable")),
            Err(Failure::Hub(e)) => ("error", json!(e.to_string())),
            Err(_) => ("error", json!("Invalid download or verification failed")),
        };
        let mut terminal = fields(&[
            ("status", json!(status)),
            ("error", error),
            ("elapsed_s", json!(elapsed_round(t0))),
            ("speed_bps", json!(0)),
            ("eta_s", Value::Null),
        ]);
        let mut row = job.snapshot();
        row.as_object_mut().unwrap().extend(terminal.clone());
        // Publish terminal status only after persistence. Polling must also
        // terminate when the state volume fills during the transfer.
        if root.is_err() || self.store.record_job(row).await.is_err() {
            terminal.insert("status".into(), json!("error"));
            terminal.insert("error".into(), json!("Could not save download history"));
        }
        job.update(terminal);
    }

    /// The explicit-Run worker: pick the managed GGUF, register it under the
    /// explicit collision policy, and land the job in its terminal state
    /// with the same persist-before-publish discipline as the download
    /// worker, so shutdown (which cancels through the job flag) bounds it.
    async fn serve_worker(self: Arc<Self>, job: JobHandle, filename: Option<String>) {
        enum ServeRun {
            Done,
            Cancelled,
            Error(String),
        }
        let t0 = Instant::now();
        let root = pin_dir(self.store.paths().root());
        let work = async {
            if root.is_err() {
                return ServeRun::Error("Insufficient disk space or storage unavailable".into());
            }
            let repo = job.repo_id().to_string();
            let dir = match self.store.paths().repo_dir(&repo) {
                Ok(dir) => dir,
                Err(_) => return ServeRun::Error("Invalid download or verification failed".into()),
            };
            let Some(file) = pick_gguf(&dir, filename.as_deref()) else {
                return ServeRun::Error(format!(
                    "no .gguf found for {repo} — download a GGUF build first"
                ));
            };
            if let Some(name) = file.file_name().map(|n| n.to_string_lossy().into_owned()) {
                job.update(single_field("current_file", json!(name)));
            }
            if self.transition(&job, "registering").await.is_err() {
                return ServeRun::Error("Could not save download history".into());
            }
            match self
                .registrar
                .register_mode(&repo, &file, super::register::RegisterMode::Explicit, &job)
                .await
            {
                Ok(name) => {
                    job.update(fields(&[
                        ("path", json!(name)),
                        ("ollama_name", json!(name)),
                    ]));
                    ServeRun::Done
                }
                Err(RegisterError::Collision) => ServeRun::Error(
                    "Ollama already has this name registered with different weights; nothing was overwritten".into(),
                ),
                Err(RegisterError::OllamaUnavailable) => {
                    ServeRun::Error("Ollama not reachable".into())
                }
                Err(RegisterError::Cancelled) => ServeRun::Cancelled,
                Err(RegisterError::Failed(message)) => ServeRun::Error(message),
            }
        };
        let outcome = tokio::select! {
            biased;
            _=job.inner.cancelled.cancelled()=>ServeRun::Cancelled,
            result=std::panic::AssertUnwindSafe(work).catch_unwind()=>result.unwrap_or_else(|_| ServeRun::Error("Invalid download or verification failed".into())),
        };
        let (status, error) = match outcome {
            ServeRun::Done => ("done", Value::Null),
            ServeRun::Cancelled => ("cancelled", Value::Null),
            ServeRun::Error(message) => ("error", json!(message)),
        };
        let mut terminal = fields(&[
            ("status", json!(status)),
            ("error", error),
            ("elapsed_s", json!(elapsed_round(t0))),
            ("speed_bps", json!(0)),
            ("eta_s", Value::Null),
        ]);
        let mut row = job.snapshot();
        row.as_object_mut().unwrap().extend(terminal.clone());
        if root.is_err() || self.store.record_job(row).await.is_err() {
            terminal.insert("status".into(), json!("error"));
            terminal.insert("error".into(), json!("Could not save download history"));
        }
        job.update(terminal);
    }

    async fn transition(&self, job: &JobHandle, status: &str) -> Outcome<()> {
        job.update(single_field("status", json!(status)));
        self.store.record_job(job.snapshot()).await?;
        Ok(())
    }

    async fn retry<T, F: Future<Output = Outcome<T>>>(
        &self,
        mut operation: impl FnMut() -> F,
    ) -> Outcome<T> {
        for attempt in 0..self.cfg.attempts {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(100 << attempt.min(4))).await;
            }
            match operation().await {
                Err(Failure::Retry) => continue,
                result => return result,
            }
        }
        Err(Failure::Retry)
    }

    async fn connect<T>(&self, operation: BoxFut<'_, Result<T, HubError>>) -> Outcome<T> {
        Ok(timeout(self.cfg.connect_timeout, operation)
            .await
            .map_err(|_| Failure::Retry)??)
    }

    async fn run(
        &self,
        job: &JobHandle,
        include: Option<&str>,
        token: Option<&str>,
        t0: Instant,
    ) -> Outcome<()> {
        let repo = job.repo_id();
        let _key = self
            .store
            .locks()
            .lock(&super::state::repo_lock_key(repo))
            .await;
        let paths = self.store.paths();
        let dir = paths.repo_dir(repo).map_err(|_| Failure::Invalid)?;
        self.transition(job, "listing").await?;
        let listing = self
            .retry(|| self.connect(self.hub.list(repo, token)))
            .await?;
        let revision = &listing.revision;
        if revision.is_empty()
            || revision.len() > 128
            || !revision
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            || contains_token(revision, token)
        {
            return Err(Failure::Invalid);
        }
        validate_names(&listing.files, token)?;
        let wanted = filter_wanted(&listing.files, include);
        if wanted.is_empty() {
            return Err(Failure::Invalid);
        }
        job.update(single_field("files_total", json!(wanted.len())));
        self.transition(job, "sizing").await?;
        let mut plans = Vec::new();
        let mut bytes = 0u64;
        let mut staging = 0;
        for rel in wanted {
            let path = |name: &str| paths.file_path(repo, name).map_err(|_| Failure::Invalid);
            let final_path = path(&rel)?;
            let partial_path = path(&format!(".partial/{rel}.part"))?;
            let sidecar_path = path(&format!(".partial/{rel}.parts.json"))?;
            let head = self
                .retry(|| self.connect(self.hub.head(repo, revision, &rel, token)))
                .await?;
            let size = head.length.unwrap_or(0);
            bytes = bytes.checked_add(size).ok_or(Failure::Disk)?;
            if is_gguf_name(&rel) {
                staging = staging.max(size);
            }
            if head.etag.as_deref().is_some_and(|s| {
                s.len() > 512
                    || s.contains(['?', '/']) && s.contains("://")
                    || contains_token(s, token)
            }) {
                return Err(Failure::Invalid);
            }
            plans.push(FilePlan {
                rel,
                final_path,
                partial_path,
                sidecar_path,
                revision: revision.clone(),
                size: head.length,
                etag: head.etag,
                accepts_ranges: head.accepts_ranges,
            });
        }
        let mut reservation = Reservation {
            engine: self,
            held: 0,
            file_accounted: 0,
        };
        reservation.grow(bytes.checked_add(staging).ok_or(Failure::Disk)?)?;
        let _repo = ensure_dir(&dir)?;
        let total = plans.iter().all(|p| p.size.is_some()).then_some(bytes);
        job.update(single_field("bytes_total", json!(total.unwrap_or(0))));
        self.transition(job, "downloading").await?;
        let progress = StdMutex::new(Progress::new(t0, 0, total));
        let mut gguf = None;
        for (index, plan) in plans.iter().enumerate() {
            job.update(single_field("current_file", json!(plan.rel)));
            let size = self
                .download(job, plan, token, &progress, &mut reservation)
                .await?;
            if is_gguf_name(&plan.rel) && gguf.is_none_or(|(best, _)| size > best) {
                gguf = Some((size, &plan.final_path));
            }
            job.update(single_field("files_done", json!(index + 1)));
        }
        let actual = progress.into_inner().unwrap().done;
        job.update(fields(&[
            ("bytes_total", json!(actual)),
            ("bytes_done", json!(actual)),
            ("path", json!(dir)),
            ("local_files", json!(true)),
        ]));
        drop(_key);
        let note = if let Some((_, file)) = gguf {
            self.transition(job, "registering").await?;
            match self.registrar.register_auto(repo, file, job).await {
                Ok(name)
                    if !contains_token(&name, token)
                        && !name.contains(['?', '#', '@'])
                        && !name.contains("://") =>
                {
                    job.update(fields(&[
                        ("path", json!(name)),
                        ("ollama_name", json!(name)),
                    ]));
                    return Ok(());
                }
                Err(RegisterError::OllamaUnavailable) => "Ollama offline — press Run to register",
                Err(RegisterError::Collision) => {
                    "Ollama already has this name with different weights — press Run to register under a suffixed name"
                }
                Err(RegisterError::Cancelled) => return Err(Failure::Cancelled),
                _ => "Auto-run failed - press Run to retry",
            }
        } else {
            SAFETENSORS_NOTE
        };
        job.update(single_field("run_note", json!(note)));
        Ok(())
    }
}

struct Reservation<'a> {
    engine: &'a Engine,
    held: u64,
    /// Bytes of the file currently transferring that have been released
    /// from `held` because they are confirmed on disk. Reset per file;
    /// truncation re-takes exactly this, never another file's share or
    /// the staging reserve.
    file_accounted: u64,
}
impl Reservation<'_> {
    fn grow(&mut self, bytes: u64) -> Outcome<()> {
        let cfg = &self.engine.cfg;
        let mut total = self.engine.reserved.lock().unwrap();
        let next = total.checked_add(bytes).ok_or(Failure::Disk)?;
        if next.checked_add(cfg.reserve_bytes).ok_or(Failure::Disk)?
            > (cfg.free_space)(&self.engine.store.paths().downloads_dir())
        {
            return Err(Failure::Disk);
        }
        *total = next;
        self.held += bytes;
        Ok(())
    }

    /// Releases promised bytes that now occupy disk. Free space already
    /// reflects them, so keeping them reserved would count them twice.
    fn consume(&mut self, bytes: u64) {
        let released = bytes.min(self.held);
        self.held -= released;
        *self
            .engine
            .reserved
            .lock()
            .unwrap_or_else(|e| e.into_inner()) -= released;
    }
}
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        *self
            .engine
            .reserved
            .lock()
            .unwrap_or_else(|e| e.into_inner()) -= self.held;
    }
}

#[derive(Clone)]
struct FilePlan {
    rel: String,
    final_path: PathBuf,
    partial_path: PathBuf,
    sidecar_path: PathBuf,
    revision: String,
    size: Option<u64>,
    etag: Option<String>,
    accepts_ranges: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct SegmentRec {
    start: u64,
    end: u64,
    sha256: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Sidecar {
    revision: String,
    etag: Option<String>,
    size: Option<u64>,
    segments: Vec<SegmentRec>,
}

fn validate_names(files: &[String], token: Option<&str>) -> Outcome<()> {
    // Check prefixes too: A/x and a/y alias a directory, and a file may
    // not double as a directory (including inside the partial tree).
    let mut names = HashMap::new();
    for file in files {
        if file.is_empty()
            || file.len() > 4096
            || contains_token(file, token)
            || file.split('/').count() > 64
        {
            return Err(Failure::Invalid);
        }
        let mut prefix = String::new();
        for part in file.split('/') {
            let stem = part
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end()
                .to_uppercase();
            if part.is_empty()
                || part.eq_ignore_ascii_case(".partial")
                || part.to_ascii_lowercase().ends_with(".parts.json")
                || part.contains(['~', ':', '\\', '?', '*', '<', '>', '"', '|'])
                || part.ends_with(['.', ' '])
                || part.chars().any(char::is_control)
                || matches!(
                    stem.as_str(),
                    "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
                )
                || (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.chars().count() == 4
                    && stem.ends_with([
                        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³',
                    ])
            {
                return Err(Failure::Invalid);
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            let leaf = prefix == *file;
            if let Some((old, was_leaf)) =
                names.insert(prefix.to_uppercase(), (prefix.clone(), leaf))
                && (leaf || was_leaf || old != prefix)
            {
                return Err(Failure::Invalid);
            }
        }
    }
    Ok(())
}

// Keep every managed parent open across the operation. OPEN_REPARSE_POINT
// checks the object actually opened; denying delete sharing prevents
// swapping a checked parent for a junction while the network is stalled.
fn pin_dir(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Windows opens the destination parent for write on child rename.
        options.custom_flags(0x02000000 | 0x00200000).share_mode(3);
    }
    super::paths::refuse_state_link(path)?;
    let handle = options.open(path)?;
    let meta = handle.metadata()?;
    if !meta.is_dir() || super::paths::is_reparse_point(&meta) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(handle)
}

fn exact_case(path: &Path) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let folded = name.to_string_lossy().to_uppercase();
    for entry in fs::read_dir(parent)? {
        let existing = entry?.file_name();
        if existing != name && existing.to_string_lossy().to_uppercase() == folded {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    Ok(())
}

fn ensure_dir(path: &Path) -> io::Result<File> {
    match fs::create_dir(path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let handle = pin_dir(path)?;
    exact_case(path)?;
    Ok(handle)
}

fn pin_parents(base: &Path, file: &Path) -> Outcome<Vec<File>> {
    let relative = file
        .parent()
        .ok_or(Failure::Invalid)?
        .strip_prefix(base)
        .map_err(|_| Failure::Invalid)?;
    Ok(pin_relative(base, relative)?)
}

fn pin_relative(base: &Path, relative: &Path) -> io::Result<Vec<File>> {
    let mut dir = base.to_path_buf();
    let mut handles = Vec::new();
    for part in relative {
        dir.push(part);
        handles.push(ensure_dir(&dir)?);
    }
    Ok(handles)
}

fn checked_file(path: &Path, write: bool) -> io::Result<File> {
    exact_case(path)?;
    super::paths::refuse_state_link(path)?;
    let mut options = OpenOptions::new();
    options.read(true).create(write).write(write);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000).share_mode(1);
        // GENERIC_READ | GENERIC_WRITE | DELETE (rename by handle).
        if write {
            options.access_mode(0xc0010000);
        }
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || super::paths::is_reparse_point(&meta) || !single_link(&file)? {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

/// Opens a completed file in Cookbook's managed tree while pinning each
/// containing directory against replacement for the caller's operation.
pub(crate) fn open_managed_file(root: &Path, path: &Path) -> io::Result<(Vec<File>, File)> {
    let root_handle = pin_dir(root)?;
    let relative = path.strip_prefix(root).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "file is outside managed storage",
        )
    })?;
    if relative
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid managed file path",
        ));
    }
    let mut parents = path
        .parent()
        .and_then(|parent| parent.strip_prefix(root).ok())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "file is outside managed storage",
            )
        })
        .and_then(|relative| pin_relative(root, relative))?;
    let file = checked_file(path, false)?;
    parents.push(root_handle);
    Ok((parents, file))
}

#[cfg(windows)]
fn single_link(file: &File) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: *mut std::ffi::c_void, info: *mut u32) -> i32;
    }
    // BY_HANDLE_FILE_INFORMATION consists of 13 DWORDs; nNumberOfLinks
    // follows the attributes, three FILETIMEs, volume id and two size words.
    let mut info = [0u32; 13];
    // SAFETY: the handle is borrowed for this call and `info` has the ABI
    // size and alignment of BY_HANDLE_FILE_INFORMATION.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info[10] == 1)
}

#[cfg(unix)]
fn single_link(file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink() == 1)
}

#[cfg(windows)]
fn publish(file: &File, plan: &FilePlan) -> io::Result<()> {
    use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};
    unsafe extern "system" {
        fn SetFileInformationByHandle(
            handle: *mut std::ffi::c_void,
            class: u32,
            buffer: *const std::ffi::c_void,
            length: u32,
        ) -> i32;
    }
    // FILE_RENAME_INFO with a null RootDirectory and a full destination.
    // Keep the source handle locked until the verified object is in place.
    let name: Vec<u16> = std::path::absolute(&plan.final_path)?
        .as_os_str()
        .encode_wide()
        .collect();
    let len = u32::try_from(name.len() * 2).map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut info = vec![0usize; 3 + (len as usize).div_ceil(size_of::<usize>())];
    info[0] = 1; // ReplaceIfExists
    info[2] = len as usize;
    // SAFETY: allocation is pointer-aligned and has room after the two
    // pointer-sized fields and the DWORD length for the UTF-16 name.
    unsafe {
        let dest = info.as_mut_ptr().add(2).cast::<u32>().add(1).cast::<u16>();
        std::ptr::copy_nonoverlapping(name.as_ptr(), dest, name.len());
        if SetFileInformationByHandle(
            file.as_raw_handle(),
            3,
            info.as_ptr().cast(),
            (info.len() * size_of::<usize>()) as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn publish(file: &File, plan: &FilePlan) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let actual = fs::symlink_metadata(&plan.partial_path)?;
    let opened = file.metadata()?;
    if (actual.dev(), actual.ino()) != (opened.dev(), opened.ino()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    fs::rename(&plan.partial_path, &plan.final_path)
}

fn check_tree(dir: &Path) -> io::Result<()> {
    let _guard = pin_dir(dir)?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            check_tree(&entry.path())?;
        } else {
            checked_file(&entry.path(), false)?;
        }
    }
    Ok(())
}

async fn hash_range(file: &File, start: u64, end: u64) -> Outcome<String> {
    let mut reader = file;
    reader.seek(SeekFrom::Start(start))?;
    let mut hash = Sha256::new();
    let mut left = end - start;
    let mut buf = vec![0u8; 256 * 1024];
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        reader.read_exact(&mut buf[..n])?;
        hash.update(&buf[..n]);
        left -= n as u64;
        tokio::task::yield_now().await;
    }
    Ok(hex(&hash.finalize()))
}

impl FilePlan {
    async fn resume(&self, file: &File) -> Outcome<Sidecar> {
        let mut verified = Sidecar {
            revision: self.revision.clone(),
            etag: self.etag.clone(),
            size: self.size,
            segments: vec![],
        };
        let Some(size) = self
            .size
            .filter(|_| self.accepts_ranges && self.etag.is_some())
        else {
            return Ok(verified);
        };
        let sidecar = match checked_file(&self.sidecar_path, false) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(verified),
            Err(e) => return Err(e.into()),
        };
        let Ok(mut prior) = serde_json::from_reader::<_, Sidecar>(sidecar.take(1024 * 1024)) else {
            return Ok(verified);
        };
        if prior.revision != self.revision || prior.etag != self.etag || prior.size != self.size {
            return Ok(verified);
        }
        prior.segments.sort_by_key(|s| s.start);
        let len = file.metadata()?.len().min(size);
        let mut cursor = 0;
        for s in prior.segments {
            if s.start < cursor || s.start >= s.end || s.end > len {
                continue;
            }
            if hash_range(file, s.start, s.end).await? == s.sha256 {
                cursor = s.end;
                verified.segments.push(s);
            }
        }
        Ok(verified)
    }
}

impl Sidecar {
    fn save(&self, plan: &FilePlan) -> Outcome<()> {
        let bytes = serde_json::to_vec(self).map_err(|_| Failure::Invalid)?;
        super::state::write_atomic(&plan.sidecar_path, &bytes)?;
        Ok(())
    }

    // Exclusive ends on disk. Split uncovered gaps at segment boundaries
    // and convert to inclusive HTTP ranges only at the request boundary.
    fn gaps(&self, size: u64, count: u64) -> Vec<(u64, u64)> {
        let mut missing = Vec::new();
        let mut cursor = 0;
        let width = size.div_ceil(count).max(1);
        for (first, last) in self
            .segments
            .iter()
            .map(|s| (s.start, s.end))
            .chain([(size, size)])
        {
            while cursor < first {
                let end = first.min(cursor.saturating_add(width - cursor % width));
                missing.push((cursor, end));
                cursor = end;
            }
            cursor = last;
        }
        missing
    }
}

struct Transfer<'a, 'engine> {
    engine: &'a Engine,
    job: &'a JobHandle,
    token: Option<&'a str>,
    plan: &'a FilePlan,
    file: &'a File,
    progress: &'a StdMutex<Progress>,
    sidecar: StdMutex<Sidecar>,
    reservation: StdMutex<&'a mut Reservation<'engine>>,
    /// Extents whose bytes have been confirmed on disk (hash-verified at
    /// resume or written by this transfer) and released from the
    /// reservation. Coalesced, so retries that rewrite a span add nothing.
    accounted: StdMutex<Vec<(u64, u64)>>,
}

impl Transfer<'_, '_> {
    /// Records a confirmed write of `[start, end)`. Only the part not
    /// already accounted (verified at resume or written by an earlier
    /// attempt of this span) leaves the reservation, so overwriting a
    /// segment on retry never double-releases.
    fn account(&self, start: u64, end: u64) {
        let newly = {
            let mut intervals = self.accounted.lock().unwrap();
            let overlap: u64 = intervals
                .iter()
                .map(|&(s, e)| end.min(e).saturating_sub(start.max(s)))
                .sum();
            intervals.push((start, end));
            intervals.sort_unstable();
            let mut merged: Vec<(u64, u64)> = Vec::with_capacity(intervals.len());
            for &(s, e) in intervals.iter() {
                match merged.last_mut() {
                    Some(last) if s <= last.1 => last.1 = last.1.max(e),
                    _ => merged.push((s, e)),
                }
            }
            *intervals = merged;
            (end - start).saturating_sub(overlap)
        };
        if newly > 0 {
            let mut reservation = self.reservation.lock().unwrap();
            reservation.file_accounted += newly;
            reservation.consume(newly);
        }
    }

    /// Truncates the partial for a fresh single stream. Re-takes only the
    /// accounted bytes being destroyed; sparse holes were never released,
    /// so they must not be reserved twice.
    fn truncate(&self) -> Outcome<()> {
        self.file.set_len(0)?;
        self.accounted.lock().unwrap().clear();
        let mut reservation = self.reservation.lock().unwrap();
        let accounted = std::mem::take(&mut reservation.file_accounted);
        if self.plan.size.is_some() {
            reservation.grow(accounted)?;
        }
        Ok(())
    }

    async fn fetch(&self, range: Option<(u64, u64)>) -> Outcome<()> {
        self.engine
            .retry(|| async {
                let mut written = 0;
                let result = self.attempt(range, &mut written).await;
                if result.is_err() {
                    self.progress.lock().unwrap().sub(written);
                }
                result
            })
            .await
    }

    async fn attempt(&self, range: Option<(u64, u64)>, written: &mut u64) -> Outcome<()> {
        let plan = self.plan;
        let repo = self.job.repo_id();
        let hub = &self.engine.hub;
        let mut body = if let Some((first, end)) = range {
            let total = plan.size.ok_or(Failure::Invalid)?;
            let response = self
                .engine
                .connect(hub.range(
                    repo,
                    &plan.revision,
                    &plan.rel,
                    (first, end - 1),
                    total,
                    self.token,
                ))
                .await?;
            let body = response.ok_or(Failure::Restart)?;
            // A changed validator means the metadata this transfer started
            // from is stale: refresh through HEAD instead of falling back to
            // a whole GET under it. A length mismatch with a matching
            // validator is an ignored range: restart as a single stream.
            if plan.etag.is_some() && body.etag != plan.etag {
                return Err(Failure::Changed);
            }
            if body.length != Some(end - first) {
                return Err(Failure::Restart);
            }
            body
        } else {
            let body = self
                .engine
                .connect(hub.get(repo, &plan.revision, &plan.rel, None, self.token))
                .await?;
            if plan.etag.is_some() && body.etag != plan.etag
                || plan.size.zip(body.length).is_some_and(|(a, b)| a != b)
            {
                return Err(Failure::Changed);
            }
            self.truncate()?;
            body
        };
        let start = range.map_or(0, |r| r.0);
        let expected = body.length.or(plan.size);
        let mut hash = Sha256::new();
        let mut file = self.file;
        let mut checkpoint = 0;
        while let Some(chunk) = timeout(self.engine.cfg.idle_timeout, body.stream.next())
            .await
            .map_err(|_| Failure::Retry)?
        {
            let chunk = chunk?;
            let n = chunk.len() as u64;
            let next = written.checked_add(n).ok_or(Failure::Invalid)?;
            if n == 0 || expected.is_some_and(|len| next > len) {
                return Err(Failure::Invalid);
            }
            // An unknown-length stream holds a margin for this chunk while
            // it is written. The margin leaves the reservation after the write.
            let margin = if plan.size.is_none() {
                let margin = if is_gguf_name(&plan.rel) {
                    n.checked_mul(2).ok_or(Failure::Disk)?
                } else {
                    n
                };
                self.reservation.lock().unwrap().grow(margin)?;
                margin
            } else {
                0
            };
            // All sibling futures are polled by this worker; no await can
            // intervene between seek and write on the shared file cursor.
            let pos = start + *written;
            file.seek(SeekFrom::Start(pos))?;
            file.write_all(&chunk)?;
            if plan.size.is_none() {
                self.reservation.lock().unwrap().consume(margin);
            } else {
                // Release only extents confirmed written now. File length
                // proves nothing: a preallocated sparse partial already
                // reports the full size before any byte lands.
                self.account(pos, pos + n);
            }
            hash.update(&chunk);
            *written = next;
            self.progress.lock().unwrap().add(self.job, n);
            if range.is_none()
                && plan.accepts_ranges
                && plan.size.is_some_and(|size| next < size)
                && (checkpoint == 0 || next - checkpoint >= 4 * 1024 * 1024)
            {
                self.record(0, next, &hash, true)?;
                checkpoint = next;
            }
            tokio::task::yield_now().await;
        }
        if expected.is_some_and(|len| *written != len) {
            return Err(Failure::Retry);
        }
        if range.is_none()
            && let Some(digest) = etag_digest(body.etag.as_deref())
            && digest != hex(&hash.clone().finalize())
        {
            return Err(Failure::Invalid);
        }
        self.record(start, start + *written, &hash, range.is_none())
    }

    fn record(&self, start: u64, end: u64, hash: &Sha256, replace: bool) -> Outcome<()> {
        let mut sidecar = self.sidecar.lock().unwrap();
        if replace {
            sidecar.segments.clear();
        }
        if end > start {
            sidecar.segments.push(SegmentRec {
                start,
                end,
                sha256: hex(&hash.clone().finalize()),
            });
        }
        sidecar.save(self.plan)
    }

    async fn ranges(&self, size: u64, count: u64) -> Outcome<()> {
        let gaps = self.sidecar.lock().unwrap().gaps(size, count);
        let mut pending = FuturesUnordered::new();
        let mut gaps = gaps.into_iter();
        loop {
            while pending.len() < count as usize
                && let Some(span) = gaps.next()
            {
                pending.push(self.fetch(Some(span)));
            }
            match pending.next().await {
                Some(result) => result?,
                None => return Ok(()),
            }
        }
    }
}

/// Re-measurements allowed after a file changes mid-transfer. One extra
/// attempt runs after the last refresh, so a file gets at most four GETs.
const REFRESH_ROUNDS: u32 = 3;

impl Engine {
    async fn download<'a>(
        &'a self,
        job: &JobHandle,
        plan: &FilePlan,
        token: Option<&str>,
        progress: &StdMutex<Progress>,
        reservation: &mut Reservation<'a>,
    ) -> Outcome<u64> {
        let base = progress.lock().unwrap().done;
        let mut plan = plan.clone();
        // Per-file accounted bytes live on the reservation and survive
        // `download_file`, so `refresh` re-takes exactly them on truncation.
        reservation.file_accounted = 0;
        for round in 0..=REFRESH_ROUNDS {
            match self
                .download_file(job, &plan, token, progress, reservation)
                .await
            {
                Err(Failure::Changed) if round < REFRESH_ROUNDS => {
                    plan = self
                        .refresh(job, &plan, token, progress, reservation, base)
                        .await?;
                }
                Err(Failure::Changed) => break,
                result => return result,
            }
        }
        Err(Failure::Invalid)
    }

    /// Re-measures a file whose bytes no longer match its metadata. The
    /// partial file is emptied, its reservation is re-taken at the new size,
    /// and the bytes from the stale transfer leave the progress count.
    async fn refresh(
        &self,
        job: &JobHandle,
        plan: &FilePlan,
        token: Option<&str>,
        progress: &StdMutex<Progress>,
        reservation: &mut Reservation<'_>,
        base: u64,
    ) -> Outcome<FilePlan> {
        let repo = job.repo_id();
        let head = self
            .retry(|| self.connect(self.hub.head(repo, &plan.revision, &plan.rel, token)))
            .await?;
        if head.etag.as_deref().is_some_and(|s| {
            s.len() > 512 || s.contains(['?', '/']) && s.contains("://") || contains_token(s, token)
        }) {
            return Err(Failure::Invalid);
        }
        {
            let mut p = progress.lock().unwrap();
            let extra = p.done - base;
            p.sub(extra);
        }
        let accounted = std::mem::take(&mut reservation.file_accounted);
        if plan.partial_path.try_exists()? {
            let partial = checked_file(&plan.partial_path, true)?;
            partial.set_len(0)?;
            // Re-take only what truncation actually destroys: bytes already
            // released as confirmed-written. Logical length would also
            // re-take sparse holes that were never released.
            if plan.size.is_some() {
                reservation.grow(accounted)?;
            }
        }
        let mut fresh = plan.clone();
        fresh.size = head.length;
        fresh.etag = head.etag;
        fresh.accepts_ranges = head.accepts_ranges;
        let old = plan.size.unwrap_or(0);
        let new = fresh.size.unwrap_or(0);
        if new > old {
            reservation.grow(new - old)?;
        } else {
            reservation.consume(old - new);
        }
        Ok(fresh)
    }

    async fn download_file<'a>(
        &'a self,
        job: &JobHandle,
        plan: &FilePlan,
        token: Option<&str>,
        progress: &StdMutex<Progress>,
        reservation: &mut Reservation<'a>,
    ) -> Outcome<u64> {
        let dir = self
            .store
            .paths()
            .repo_dir(job.repo_id())
            .map_err(|_| Failure::Invalid)?;
        let _final_dirs = pin_parents(&dir, &plan.final_path)?;
        let mut partial_dirs = pin_parents(&dir, &plan.partial_path)?;
        for path in [&plan.final_path, &plan.sidecar_path] {
            if path.try_exists()? {
                checked_file(path, false)?;
            }
        }
        let file = checked_file(&plan.partial_path, true)?;
        let mut sidecar = plan.resume(&file).await?;
        let initial_segments = sidecar.segments.clone();
        // Only hash-verified extents are confirmed on disk. The partial's
        // logical length may be a sparse preallocation whose holes occupy
        // nothing, so it must not release the reservation.
        let verified: u64 = initial_segments.iter().map(|s| s.end - s.start).sum();
        reservation.consume(verified);
        reservation.file_accounted = verified;
        let count =
            if plan.size.is_some_and(|n| n >= self.cfg.segment_threshold) && plan.accepts_ranges {
                self.cfg.segments.max(1) as u64
            } else {
                1
            };
        let ranged =
            plan.size.is_some_and(|size| size > 0) && (count > 1 || !sidecar.segments.is_empty());
        if !ranged {
            sidecar.segments.clear();
        }
        sidecar.save(plan)?;
        let base = progress.lock().unwrap().done;
        let resumed = sidecar.segments.iter().map(|s| s.end - s.start).sum();
        progress.lock().unwrap().add(job, resumed);
        let transfer = Transfer {
            engine: self,
            job,
            token,
            plan,
            file: &file,
            progress,
            sidecar: StdMutex::new(sidecar),
            reservation: StdMutex::new(reservation),
            accounted: StdMutex::new(initial_segments.iter().map(|s| (s.start, s.end)).collect()),
        };
        if ranged {
            let size = plan.size.unwrap();
            // Preallocation only extends the logical length; the reservation
            // is released per extent as writes actually land (`account`).
            file.set_len(size)?;
            match transfer.ranges(size, count).await {
                Err(Failure::Restart) => {
                    {
                        let mut p = progress.lock().unwrap();
                        let extra = p.done - base;
                        p.sub(extra);
                    }
                    transfer.sidecar.lock().unwrap().segments.clear();
                    transfer.sidecar.lock().unwrap().save(plan)?;
                    transfer.fetch(None).await?;
                }
                result => result?,
            }
        } else {
            transfer.fetch(None).await?;
        }
        let mut sidecar = transfer.sidecar.into_inner().unwrap();
        sidecar.segments.sort_by_key(|s| s.start);
        let len = file.metadata()?.len();
        let mut cursor = 0;
        for segment in &sidecar.segments {
            if segment.start != cursor || segment.end <= cursor || segment.end > len {
                return Err(Failure::Invalid);
            }
            cursor = segment.end;
        }
        if cursor != len || plan.size.is_some_and(|n| n != len) {
            return Err(Failure::Invalid);
        }
        if let Some(expected) = etag_digest(plan.etag.as_deref())
            && hash_range(&file, 0, len).await? != expected
        {
            sidecar.segments.clear();
            sidecar.save(plan)?;
            return Err(Failure::Invalid);
        }
        file.sync_all()?;
        if job.is_cancelled() {
            return Err(Failure::Cancelled);
        }
        exact_case(&plan.final_path)?;
        if plan.final_path.try_exists()? {
            checked_file(&plan.final_path, false)?;
        }
        if !single_link(&file)? {
            return Err(Failure::Invalid);
        }
        publish(&file, plan)?;
        drop(file);
        fs::remove_file(&plan.sidecar_path)?;
        // Release only the leaf being removed. Its parent must stay pinned
        // until the removal, even for deeply nested .partial paths.
        for parent in plan
            .partial_path
            .ancestors()
            .skip(1)
            .take_while(|p| *p != dir)
        {
            drop(partial_dirs.pop());
            if fs::remove_dir(parent).is_err() {
                break;
            }
        }
        Ok(len)
    }
}

struct Progress {
    done: u64,
    ema: f64,
    last_t: Instant,
    last_b: u64,
    t0: Instant,
    total: Option<u64>,
}

impl Progress {
    fn new(t0: Instant, initial_done: u64, total: Option<u64>) -> Self {
        Self {
            done: initial_done,
            ema: 0.0,
            last_t: t0,
            last_b: initial_done,
            t0,
            total,
        }
    }

    fn add(&mut self, job: &JobHandle, n: u64) {
        self.done += n;
        self.note(job);
    }

    fn sub(&mut self, n: u64) {
        self.done = self.done.saturating_sub(n);
        self.last_b = self.last_b.min(self.done);
    }

    fn note(&mut self, job: &JobHandle) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_t).as_secs_f64();
        if dt < 0.25 {
            return;
        }
        let inst = (self.done.saturating_sub(self.last_b)) as f64 / dt;
        self.ema = if self.ema == 0.0 {
            inst
        } else {
            self.ema * 0.6 + inst * 0.4
        };
        self.last_t = now;
        self.last_b = self.done;
        let eta = match (self.total, self.ema) {
            (Some(total), ema) if ema > 0.0 => {
                json!((total.saturating_sub(self.done) as f64 / ema).round() as u64)
            }
            _ => Value::Null,
        };
        job.update(fields(&[
            ("bytes_done", Value::from(self.done)),
            ("speed_bps", Value::from(self.ema.round() as u64)),
            ("eta_s", eta),
            ("elapsed_s", Value::from(elapsed_round(self.t0))),
        ]));
    }
}

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

fn single_field(name: &str, value: Value) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(name.to_string(), value);
    map
}

fn fields(pairs: &[(&str, Value)]) -> Map<String, Value> {
    let mut map = Map::new();
    for (name, value) in pairs {
        map.insert(name.to_string(), value.clone());
    }
    map
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn elapsed_round(t0: Instant) -> u64 {
    t0.elapsed().as_secs_f64().round() as u64
}

/// The GGUF an explicit Run registers: the requested file name when given,
/// else the largest managed `.gguf` directly in the repo folder (RC3's
/// `_run_serve` order). Entries that vanish mid-scan are skipped.
fn pick_gguf(dir: &Path, filename: Option<&str>) -> Option<std::path::PathBuf> {
    let mut best: Option<(u64, std::path::PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()? {
        let Ok(entry) = entry else { continue };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if !is_gguf_name(&name) {
            continue;
        }
        if let Some(want) = filename
            && name != want
        {
            continue;
        }
        let size = metadata.len();
        if best.as_ref().is_none_or(|(held, _)| size > *held) {
            best = Some((size, path));
        }
    }
    best.map(|(_, path)| path)
}

fn is_gguf_name(rel: &str) -> bool {
    rel.rsplit('.')
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
        && rel.contains('.')
}

fn filter_wanted(files: &[String], include: Option<&str>) -> Vec<String> {
    let raw = include.unwrap_or("*");
    let mut patterns: Vec<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if patterns.is_empty() {
        patterns.push("*");
    }
    files
        .iter()
        .filter(|file| !file.ends_with('/'))
        .filter(|file| {
            let base = file.rsplit('/').next().unwrap_or(file.as_str());
            patterns
                .iter()
                .any(|pattern| fnmatch(pattern, file) || fnmatch(pattern, base))
        })
        .cloned()
        .collect()
}

fn fnmatch(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    // A star first consumes nothing at the current text position. On a
    // mismatch extend the most recent star by one character and retry.
    let (mut pi, mut ti) = (0, 0);
    let mut star = None;
    while ti < text.len() {
        let (matched, width) = match pattern.get(pi) {
            Some('*') => {
                pi += 1;
                star = Some((pi, ti));
                continue;
            }
            Some('?') => (true, 1),
            Some('[') => match_class(&pattern[pi..], text.get(ti)).unwrap_or((text[ti] == '[', 1)),
            literal => (literal == Some(&text[ti]), 1),
        };
        if matched {
            pi += width;
            ti += 1;
        } else if let Some((after, cursor)) = &mut star {
            *cursor += 1;
            pi = *after;
            ti = *cursor;
        } else {
            return false;
        }
    }
    pattern[pi..].iter().all(|c| *c == '*')
}

/// Matches one `[set]` class (with optional `!` negation and `a-z` ranges)
/// against one character. Returns `(matched, pattern chars consumed)`.
fn match_class(pattern: &[char], ch: Option<&char>) -> Option<(bool, usize)> {
    let mut i = 1;
    let negated = pattern.get(i) == Some(&'!');
    if negated {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    while i < pattern.len() {
        let c = pattern[i];
        if c == ']' && !first {
            return Some((matched != negated, i + 1));
        }
        first = false;
        let is_range =
            pattern.get(i + 1) == Some(&'-') && pattern.get(i + 2).is_some_and(|end| *end != ']');
        if is_range {
            let lo = c;
            let hi = pattern[i + 2];
            if let Some(ch) = ch
                && (lo..=hi).contains(ch)
            {
                matched = true;
            }
            i += 3;
        } else {
            if ch == Some(&c) {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn etag_digest(etag: Option<&str>) -> Option<String> {
    let etag = etag?.trim();
    let etag = etag
        .strip_prefix("W/")
        .unwrap_or(etag)
        .trim()
        .trim_matches('"');
    let etag = etag
        .strip_prefix("sha256:")
        .or_else(|| etag.strip_prefix("SHA256:"))
        .unwrap_or(etag);
    let lowered = etag.to_ascii_lowercase();
    if lowered.len() == 64 && lowered.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(lowered)
    } else {
        None
    }
}
