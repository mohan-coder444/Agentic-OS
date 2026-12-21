// Cookbook state: the atomic JSON writer, the registry, the active model, the
// download history and the per-key locks.
//
// Everything lives in one `CookbookPaths` root and behind one
// `tokio::sync::Mutex`, so a registry update, an active-model change and a
// history append never interleave on disk. Reads tolerate missing or damaged
// files exactly as Python did (`_load_registry`, `_load_active` and
// `download_history` all swallow a parse failure and continue with empty
// state); writers are atomic, so damage can only come from outside the app.
//
// This writer is deliberately not `services.rs::write_atomically`: that one
// follows a symlinked destination because the runtime folder links its `.env`
// files to the originals. Cookbook state is never linked, and a linked state
// file is refused instead of followed.

use std::collections::HashMap;
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::paths::{CookbookPaths, is_reparse_point, refuse_state_link};

/// `app.py:1102`: the history keeps the newest 50 rows.
pub const HISTORY_CAP: usize = 50;

/// `_record_job` keeps exactly these fields, in this order, and writes `null`
/// for any the job did not carry (`app.py:1101`).
const JOB_FIELDS: [&str; 11] = [
    "job_id",
    "repo_id",
    "status",
    "kind",
    "error",
    "path",
    "ollama_name",
    "run_note",
    "bytes_done",
    "bytes_total",
    "elapsed_s",
];

/// How many temp names to try before giving up on a collision.
const TEMP_ATTEMPTS: u32 = 4;

/// Writes `bytes` to `path` atomically: a fresh temp file in the same folder,
/// written, flushed and `sync_all`ed, then renamed over the destination.
///
/// A destination that is a symlink, a junction or any other reparse point is
/// refused before anything is created, so Cookbook state can never be
/// redirected outside its root. A failure at any later step removes the temp
/// file and leaves the destination exactly as it was.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if is_reparse_point(&metadata) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to write through a link: {}", path.display()),
            ));
        }
    }
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state".to_string());

    let mut last_collision = None;
    for _ in 0..TEMP_ATTEMPTS {
        let temp = dir.join(temp_name(&name)?);
        // `create_new` means we created it: a name collision created nothing
        // to remove, and nothing that exists can be a link.
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                last_collision = Some(error);
                continue;
            }
            Err(error) => return Err(error),
        };
        let written = file
            .write_all(bytes)
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(error);
        }
        return match std::fs::rename(&temp, path) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = std::fs::remove_file(&temp);
                Err(error)
            }
        };
    }
    Err(last_collision.unwrap_or_else(|| io::Error::other("could not create a temporary file")))
}

/// A process-unique temp name next to the destination, hidden and recognizable
/// so a crash leaves an obviously temporary file and never a partial state
/// file.
fn temp_name(name: &str) -> io::Result<String> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random)
        .map_err(|_| io::Error::other("the random source is unavailable"))?;
    let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(".{name}.tmp-{}-{suffix}", std::process::id()))
}

/// The Ollama registration registry, keyed by the registered model name. Each
/// entry carries `repo_id`, `gguf`, `size_bytes`, `blob_digest` and optionally
/// `local_sha256` (the managed file's own digest, never the Ollama blob
/// digest) and `config`. Key order is preserved on the way back out, so a
/// registry written by RC3 reads and round-trips unchanged.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Registry(pub Map<String, Value>);

/// The Cookbook's persisted state. Every method that touches a state file is
/// `async` and takes the one mutex, so writers serialize and a reader never
/// sees a half-published file.
pub struct Store {
    paths: CookbookPaths,
    state: Mutex<()>,
    locks: KeyedLocks,
}

impl Store {
    /// Opens `paths` as the state root, making sure the layout exists even when
    /// an older build created only part of it. A linked root or folder is
    /// refused, exactly as `CookbookPaths::new` refuses one.
    pub fn open(paths: CookbookPaths) -> io::Result<Self> {
        refuse_state_link(paths.root())?;
        refuse_state_link(&paths.downloads_dir())?;
        refuse_state_link(&paths.tls_dir())?;
        std::fs::create_dir_all(paths.downloads_dir())?;
        std::fs::create_dir_all(paths.tls_dir())?;
        Ok(Self {
            paths,
            state: Mutex::new(()),
            locks: KeyedLocks::new(),
        })
    }

    /// The paths this store was opened on.
    pub fn paths(&self) -> &CookbookPaths {
        &self.paths
    }

    /// The per-key locks later tasks take around conflicting operations.
    pub fn locks(&self) -> &KeyedLocks {
        &self.locks
    }

    /// The whole registry. A missing or damaged file reads as empty, exactly
    /// as `_load_registry` did; the importer is what validates imported state.
    pub async fn registry(&self) -> Registry {
        let _guard = self.state.lock().await;
        read_registry(&self.paths.registry_file())
    }

    /// Reads the registry, hands it to `f`, and writes it back atomically
    /// before returning `f`'s result. `f` runs while the one state mutex is
    /// held, so it must not call another `Store` method.
    pub async fn update_registry<R>(&self, f: impl FnOnce(&mut Registry) -> R) -> io::Result<R> {
        let _guard = self.state.lock().await;
        let path = self.paths.registry_file();
        let mut registry = read_registry(&path);
        let outcome = f(&mut registry);
        let bytes = serde_json::to_vec_pretty(&registry).map_err(io::Error::other)?;
        write_atomic(&path, &bytes)?;
        Ok(outcome)
    }

    /// The selected model name, verbatim (a full tag when one was stored).
    pub async fn active(&self) -> Option<String> {
        let _guard = self.state.lock().await;
        read_active(&self.paths.active_file())
    }

    /// Stores the selected model name, or clears the selection. Python wrote
    /// `{"name": <name>}` and unlinked the file to clear (`app.py:922-932`).
    pub async fn set_active(&self, name: Option<&str>) -> io::Result<()> {
        let _guard = self.state.lock().await;
        let path = self.paths.active_file();
        match name {
            Some(name) => {
                let mut active = Map::new();
                active.insert("name".to_string(), Value::String(name.to_string()));
                let bytes =
                    serde_json::to_vec_pretty(&Value::Object(active)).map_err(io::Error::other)?;
                write_atomic(&path, &bytes)
            }
            None => match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            },
        }
    }

    /// Clears the selection only when `matches` accepts the stored name, and
    /// reports whether it did. The read and the unlink happen under the one
    /// state mutex, so a concurrent `set_active` for a different model is never
    /// erased by a removal that was decided before that write.
    pub async fn clear_active_if(&self, matches: impl FnOnce(&str) -> bool) -> io::Result<bool> {
        let _guard = self.state.lock().await;
        let path = self.paths.active_file();
        let Some(name) = read_active(&path) else {
            return Ok(false);
        };
        if !matches(&name) {
            return Ok(false);
        }
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error),
        }
    }

    /// The persisted download history, newest first.
    pub async fn jobs_history(&self) -> Vec<Value> {
        let _guard = self.state.lock().await;
        read_jobs(&self.paths.jobs_file())
    }

    /// Records `job` as the newest history row: an existing row for the same
    /// job id is replaced, the row keeps only `_record_job`'s fields and the
    /// history is capped at 50 rows.
    ///
    /// A job without `job_id` compares equal to every row without one, so those
    /// rows are dropped rather than accumulating — the same behaviour as
    /// Python's list comprehension at `app.py:1100`.
    pub async fn record_job(&self, job: Value) -> io::Result<()> {
        let _guard = self.state.lock().await;
        let path = self.paths.jobs_file();
        let mut history = read_jobs(&path);
        let job_id = job.get("job_id").cloned();
        history.retain(|row| row.get("job_id") != job_id.as_ref());
        history.insert(0, job_row(&job));
        history.truncate(HISTORY_CAP);
        let bytes = serde_json::to_vec_pretty(&history).map_err(io::Error::other)?;
        write_atomic(&path, &bytes)
    }

    /// Drops every history row for `repo_id` (`_purge_history_for_repo`,
    /// `app.py:521`): the download delete answers with the number purged so
    /// the UI row can clear even when the repo folder is already gone. A
    /// repo with no rows leaves the file untouched.
    pub async fn purge_jobs_for_repo(&self, repo_id: &str) -> io::Result<usize> {
        let _guard = self.state.lock().await;
        let path = self.paths.jobs_file();
        let history = read_jobs(&path);
        let kept: Vec<Value> = history
            .iter()
            .filter(|row| {
                // Repo folders are case-insensitive on Windows, so history
                // written under another casing still belongs to this repo.
                !row.get("repo_id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.eq_ignore_ascii_case(repo_id))
            })
            .cloned()
            .collect();
        let purged = history.len() - kept.len();
        if purged == 0 {
            return Ok(0);
        }
        let mut kept = kept;
        kept.truncate(HISTORY_CAP);
        write_atomic(&path, &serde_json::to_vec_pretty(&kept)?)?;
        Ok(purged)
    }
}

/// `_record_job`'s row: the eleven known fields in Python's order, `null` when
/// the job did not carry one. Extra job fields (`speed_bps`, `started_at`, and
/// the rest of the live job shape) never reach the history file.
fn job_row(job: &Value) -> Value {
    let mut row = Map::new();
    for field in JOB_FIELDS {
        let value = job.get(field).cloned().unwrap_or(Value::Null);
        row.insert(field.to_string(), value);
    }
    Value::Object(row)
}

fn read_registry(path: &Path) -> Registry {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<Registry>(&bytes).unwrap_or_default(),
        Err(_) => Registry::default(),
    }
}

fn read_active(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("name")?
        .as_str()
        .map(std::string::ToString::to_string)
}

fn read_jobs(path: &Path) -> Vec<Value> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    serde_json::from_slice::<Vec<Value>>(&bytes).unwrap_or_default()
}

/// One async mutex per key, so `repo:<repo_id>` and `model:<tag>` operations
/// serialize only against themselves.
///
/// **Rule: an operation holds at most one key.** Nothing Cookbook does needs
/// two: deleting a download no longer touches registrations, a download holds
/// `repo:<id>` only while it touches files and releases it before
/// auto-registration, which takes `model:<name>` alone, and the concurrency
/// slot is a separate counter rather than a key. Naming two keys at once is a
/// deadlock waiting for a second operation to name them in the other order, so
/// a debug build panics instead: `lock` asserts that the task asking does not
/// already hold a guard.
///
/// Enforcement is a per-task count, not a thread-local: tasks move between
/// threads of the multi-threaded runtime, and a thread-local would either
/// panic a task that migrated or miss a nest that migrated back. The count is
/// keyed by `tokio::task::id()` — or, for a future that is not a spawned task,
/// by the thread running it — registered after the guard is acquired (so a
/// cancelled `lock` future cannot leave a mark) and cleared by `KeyGuard`'s
/// `Drop`. It only exists in debug builds. A `KeyGuard` must be dropped by the
/// task that acquired it, which the one-key rule already implies.
#[derive(Default)]
pub struct KeyedLocks {
    guards: StdMutex<HashMap<String, Arc<Mutex<()>>>>,
}

pub(super) fn repo_lock_key(repo_id: &str) -> String {
    format!("repo:{}", repo_id.to_ascii_lowercase())
}

#[cfg(test)]
mod repo_lock_key_tests {
    use super::repo_lock_key;

    #[test]
    fn repo_lock_key_is_case_insensitive() {
        assert_eq!(repo_lock_key("Org/Model"), repo_lock_key("org/model"));
    }
}

impl KeyedLocks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Locks `key`, waiting for another holder of the same key. Different keys
    /// never wait for each other.
    ///
    /// # Panics
    ///
    /// In a debug build, when this task already holds a `KeyGuard`.
    #[must_use = "dropping the future locks nothing"]
    pub async fn lock(&self, key: &str) -> KeyGuard {
        #[cfg(debug_assertions)]
        assert_holds_no_key();
        let mutex = {
            let mut guards = self
                .guards
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            // Forget mutexes nobody holds; a guard keeps its own Arc alive, so
            // this can only drop the idle ones.
            guards.retain(|_, guard| Arc::strong_count(guard) > 1);
            Arc::clone(
                guards
                    .entry(key.to_string())
                    .or_insert_with(|| Arc::new(Mutex::new(()))),
            )
        };
        let guard = mutex.lock_owned().await;
        #[cfg(debug_assertions)]
        mark_key_held();
        KeyGuard(guard)
    }
}

/// One held key. Dropping it releases the key and, in debug builds, clears the
/// task's marker.
#[must_use = "dropping the guard releases the key immediately"]
pub struct KeyGuard(
    // Held, never read: the guard's own `Drop` releases the mutex, and no
    // caller has any reason to touch the inner lock. `dead_code` only sees
    // that in a release build, where the debug `Drop` impl below is absent,
    // so the field is exempted explicitly rather than made public.
    #[allow(dead_code)] OwnedMutexGuard<()>,
);

#[cfg(debug_assertions)]
impl Drop for KeyGuard {
    fn drop(&mut self) {
        clear_key_held();
    }
}

/// The keys each task currently holds, in debug builds only.
#[cfg(debug_assertions)]
fn held_keys() -> &'static StdMutex<HashMap<Holder, usize>> {
    static HELD: std::sync::OnceLock<StdMutex<HashMap<Holder, usize>>> = std::sync::OnceLock::new();
    HELD.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// Who holds a guard. A spawned task is identified by its task id, which
/// survives migration between worker threads. A future that is not a spawned
/// task (a `Runtime::block_on` root future, which is what `#[tokio::test]`
/// runs) has no task id; it is polled only by the thread that called
/// `block_on`, so the thread identifies it just as reliably.
#[cfg(debug_assertions)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Holder {
    Task(tokio::task::Id),
    Thread(std::thread::ThreadId),
}

#[cfg(debug_assertions)]
fn current_holder() -> Holder {
    match tokio::task::try_id() {
        Some(task) => Holder::Task(task),
        None => Holder::Thread(std::thread::current().id()),
    }
}

#[cfg(debug_assertions)]
fn assert_holds_no_key() {
    let holder = current_holder();
    let held = held_keys()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    assert!(
        held.get(&holder).copied().unwrap_or(0) == 0,
        "an operation holds at most one Cookbook key: this task already holds a KeyGuard \
         and asked for another"
    );
}

#[cfg(debug_assertions)]
fn mark_key_held() {
    let mut held = held_keys()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    *held.entry(current_holder()).or_insert(0) += 1;
}

#[cfg(debug_assertions)]
fn clear_key_held() {
    let holder = current_holder();
    let mut held = held_keys()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(count) = held.get_mut(&holder) {
        *count = count.saturating_sub(1);
        if *count == 0 {
            held.remove(&holder);
        }
    }
}
