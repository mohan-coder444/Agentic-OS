// The Cookbook download manager (Task 10): a synthetic `HubApi` serves
// in-memory files, a fake registrar decides the auto-run outcome and the
// free-space probe is a constant, so every case is offline and deterministic.
//
// Contract these tests pin (brief Step 1, verbatim names): listing filters by
// path or basename, at most two workers (the slot is held through
// registration and released by cancel), large files fetch in four ranged
// segments and small ones in a single stream, an ignored range restarts the
// file instead of stitching, a changed validator restarts it too, transient
// failures retry four times, resume trusts only hash-verified segments, a
// killed worker leaves no final file, the disk reserve blocks before any
// write, hostile remote names and foreign redirect hosts are refused, the
// Authorization header only ever goes to huggingface.co, a request token
// overrides the configured one and never appears in job or error text, and
// delete refuses while running (409) but removes files and history only.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use futures_util::stream;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tower::ServiceExt;

use nexus_desktop::core::cookbook::BoxFut;
use nexus_desktop::core::cookbook::downloads::{
    AutoRegister, CancelError, DeleteError, DownloadConfig, DownloadManager, JobHandle,
    RegisterError, StartError,
};
use nexus_desktop::core::cookbook::fit::System;
use nexus_desktop::core::cookbook::hardware::{
    CACHE_TTL, FixedProbe, HardwareCache, PROBE_TIMEOUT,
};
use nexus_desktop::core::cookbook::hub::{
    Head, HubApi, HubBody, HubError, Listing, authorization_allowed, redirect_target,
};
use nexus_desktop::core::cookbook::ollama::{Loaded, OllamaApi, OllamaError, OllamaModel};
use nexus_desktop::core::cookbook::paths::CookbookPaths;
use nexus_desktop::core::cookbook::routes::{CookbookContext, cookbook_router};
use nexus_desktop::core::cookbook::state::Store;
use nexus_desktop::gateway::config::Secret;

const SERVICE_KEY: &str = "test-service-key-0123456789abcdef01";
const PROFILE: &str = include_str!("../../../rust/stage4/profiles/case-103.json");
const ORPHAN_ERROR: &str = "interrupted (service restarted?) — safe to retry, partial files resume";

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Deterministic file bytes: position-dependent, so a stitch on the wrong
/// offset shows up as a content mismatch.
fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i as u32).wrapping_mul(31).wrapping_add(u32::from(seed)) % 251) as u8)
        .collect()
}

fn temp_root() -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "nexus-cookbook-downloads-{}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("temp root");
    root
}

// ---------------------------------------------------------------------------
// The fake hub
// ---------------------------------------------------------------------------

struct FakeFile {
    path: String,
    content: Vec<u8>,
}

struct StreamState {
    chunks: Vec<Bytes>,
    idx: usize,
    gate_at: Option<usize>,
    released: watch::Receiver<bool>,
    entered: Arc<watch::Sender<bool>>,
}

type Fetch = (String, Option<(u64, u64)>);
struct FakeHub {
    revision: String,
    files: Mutex<Vec<FakeFile>>,
    /// Whole-file digest reported as the etag, unless overridden per test.
    etag_override: Mutex<Option<String>>,
    accepts_ranges: AtomicBool,
    ignore_range: AtomicBool,
    list_error: Mutex<Option<HubError>>,
    get_fail_remaining: AtomicUsize,
    get_error_msg: String,
    chunk_len: usize,
    /// Watch gates: the stream pauses before chunk `gate_at` until released.
    gate_at: Option<usize>,
    released: Arc<watch::Sender<bool>>,
    entered: Arc<watch::Sender<bool>>,
    list_tokens: Mutex<Vec<Option<String>>>,
    transfer_tokens: Mutex<Vec<(String, Option<String>)>>,
    gets: Mutex<Vec<Fetch>>,
    unknown_size: bool,
    get_validator: Option<String>,
    /// Contents swapped in, one per whole-file GET, before that GET answers:
    /// simulates the remote file changing between HEAD and GET.
    swap_on_get: Mutex<Vec<Vec<u8>>>,
    /// Contents swapped in, one per ranged GET, before that GET answers.
    swap_on_range: Mutex<Vec<Vec<u8>>>,
    heads: AtomicUsize,
    /// Ranged GETs left to answer with HTTP 416.
    range_416: AtomicUsize,
}

impl FakeHub {
    fn new(files: Vec<(&str, Vec<u8>)>) -> Self {
        Self {
            revision: "rev-seed".to_string(),
            files: Mutex::new(
                files
                    .into_iter()
                    .map(|(path, content)| FakeFile {
                        path: path.to_string(),
                        content,
                    })
                    .collect(),
            ),
            etag_override: Mutex::new(None),
            accepts_ranges: AtomicBool::new(true),
            ignore_range: AtomicBool::new(false),
            list_error: Mutex::new(None),
            get_fail_remaining: AtomicUsize::new(0),
            get_error_msg: "temporary failure".to_string(),
            chunk_len: 8192,
            gate_at: None,
            released: Arc::new(watch::channel(false).0),
            entered: Arc::new(watch::channel(false).0),
            list_tokens: Mutex::default(),
            transfer_tokens: Mutex::default(),
            gets: Mutex::default(),
            unknown_size: false,
            get_validator: None,
            swap_on_get: Mutex::default(),
            swap_on_range: Mutex::default(),
            heads: AtomicUsize::new(0),
            range_416: AtomicUsize::new(0),
        }
    }

    fn gated(files: Vec<(&str, Vec<u8>)>, gate_at: usize) -> Self {
        let mut hub = Self::new(files);
        hub.gate_at = Some(gate_at);
        hub.chunk_len = 10;
        hub
    }

    fn etag_for(&self, content: &[u8]) -> String {
        match &*self.etag_override.lock().expect("etag lock") {
            Some(etag) => etag.clone(),
            None => sha256_hex(content),
        }
    }

    fn release(&self) {
        self.released.send_replace(true);
    }

    async fn wait_entered(&self) {
        let mut rx = self.entered.subscribe();
        tokio::time::timeout(Duration::from_secs(8), rx.wait_for(|entered| *entered))
            .await
            .expect("stream never entered")
            .expect("gate closed");
    }

    fn gets(&self) -> Vec<Fetch> {
        self.gets.lock().expect("gets lock").clone()
    }

    fn heads(&self) -> usize {
        self.heads.load(Ordering::SeqCst)
    }

    fn stream_for(
        &self,
        data: Vec<u8>,
    ) -> Pin<Box<dyn futures_core::Stream<Item = Result<Bytes, HubError>> + Send>> {
        let chunks: Vec<Bytes> = data
            .chunks(self.chunk_len.max(1))
            .map(Bytes::copy_from_slice)
            .collect();
        let state = StreamState {
            chunks,
            idx: 0,
            gate_at: self.gate_at,
            released: self.released.subscribe(),
            entered: Arc::clone(&self.entered),
        };
        Box::pin(stream::unfold(state, |mut state| async move {
            if state.idx >= state.chunks.len() {
                return None;
            }
            if state.gate_at == Some(state.idx) && !*state.released.borrow() {
                state.entered.send_replace(true);
                let mut rx = state.released.clone();
                let _ = rx.wait_for(|released| *released).await;
            }
            let chunk = state.chunks[state.idx].clone();
            state.idx += 1;
            Some((Ok(chunk), state))
        }))
    }
}

use std::pin::Pin;

impl HubApi for FakeHub {
    fn list(&self, _repo_id: &str, token: Option<&str>) -> BoxFut<'_, Result<Listing, HubError>> {
        self.list_tokens
            .lock()
            .expect("token lock")
            .push(token.map(str::to_string));
        let error = self.list_error.lock().expect("list error lock").clone();
        let revision = self.revision.clone();
        let files = self
            .files
            .lock()
            .expect("files lock")
            .iter()
            .map(|file| file.path.clone())
            .collect();
        Box::pin(async move {
            match error {
                Some(error) => Err(error),
                None => Ok(Listing { revision, files }),
            }
        })
    }

    fn head(
        &self,
        repo_id: &str,
        revision: &str,
        file: &str,
        token: Option<&str>,
    ) -> BoxFut<'_, Result<Head, HubError>> {
        self.transfer_tokens
            .lock()
            .unwrap()
            .push((repo_id.into(), token.map(str::to_owned)));
        assert_eq!(revision, self.revision);
        self.heads.fetch_add(1, Ordering::SeqCst);
        let found = self
            .files
            .lock()
            .expect("files lock")
            .iter()
            .find(|entry| entry.path == file)
            .map(|entry| (entry.content.len() as u64, self.etag_for(&entry.content)));
        let accepts = self.accepts_ranges.load(Ordering::SeqCst);
        let unknown = self.unknown_size;
        Box::pin(async move {
            match found {
                Some((length, etag)) => Ok(Head {
                    length: (!unknown).then_some(length),
                    accepts_ranges: accepts,
                    etag: Some(etag),
                }),
                None => Err(HubError::NotFound),
            }
        })
    }

    fn get(
        &self,
        repo_id: &str,
        revision: &str,
        file: &str,
        range: Option<(u64, u64)>,
        token: Option<&str>,
    ) -> BoxFut<'_, Result<HubBody, HubError>> {
        assert_eq!(revision, self.revision);
        self.transfer_tokens
            .lock()
            .unwrap()
            .push((repo_id.into(), token.map(str::to_owned)));
        self.gets
            .lock()
            .expect("gets lock")
            .push((file.to_string(), range));
        if range.is_some() && self.range_416.load(Ordering::SeqCst) > 0 {
            self.range_416.fetch_sub(1, Ordering::SeqCst);
            return Box::pin(async move { Err(HubError::RangeUnsatisfiable) });
        }
        if range.is_some() {
            let next = {
                let mut swaps = self.swap_on_range.lock().expect("range swap lock");
                (!swaps.is_empty()).then(|| swaps.remove(0))
            };
            if let Some(content) = next {
                let mut files = self.files.lock().expect("files lock");
                if let Some(entry) = files.iter_mut().find(|entry| entry.path == file) {
                    entry.content = content;
                }
            }
        }
        if range.is_none() {
            let next = {
                let mut swaps = self.swap_on_get.lock().expect("swap lock");
                (!swaps.is_empty()).then(|| swaps.remove(0))
            };
            if let Some(content) = next {
                let mut files = self.files.lock().expect("files lock");
                if let Some(entry) = files.iter_mut().find(|entry| entry.path == file) {
                    entry.content = content;
                }
            }
        }
        if self.get_fail_remaining.load(Ordering::SeqCst) > 0 {
            self.get_fail_remaining.fetch_sub(1, Ordering::SeqCst);
            let message = self.get_error_msg.clone();
            return Box::pin(async move { Err(HubError::Transient(message)) });
        }
        let found = self
            .files
            .lock()
            .expect("files lock")
            .iter()
            .find(|entry| entry.path == file)
            .map(|entry| (entry.content.clone(), self.etag_for(&entry.content)));
        match found {
            Some((content, etag)) => {
                let data = match range {
                    Some((first, last)) if !self.ignore_range.load(Ordering::SeqCst) => {
                        let end = (last as usize + 1).min(content.len());
                        content[first as usize..end].to_vec()
                    }
                    _ => content,
                };
                let length = (!self.unknown_size).then_some(data.len() as u64);
                let etag = self.get_validator.clone().unwrap_or(etag);
                let stream = self.stream_for(data);
                Box::pin(async move {
                    Ok(HubBody {
                        length,
                        etag: Some(etag),
                        stream,
                    })
                })
            }
            None => Box::pin(async move { Err(HubError::NotFound) }),
        }
    }
}

// ---------------------------------------------------------------------------
// The fake registrar and Ollama
// ---------------------------------------------------------------------------

enum RegMode {
    Ok(String),
    Unavailable,
    Failed(String),
    Gated(watch::Sender<bool>),
}

struct FakeRegistrar {
    mode: RegMode,
    entered: Arc<watch::Sender<bool>>,
    calls: Mutex<Vec<(String, PathBuf)>>,
}

impl FakeRegistrar {
    fn ok(name: &str) -> Self {
        Self {
            mode: RegMode::Ok(name.to_string()),
            entered: Arc::new(watch::channel(false).0),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn unavailable() -> Self {
        Self {
            mode: RegMode::Unavailable,
            entered: Arc::new(watch::channel(false).0),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn gated(name: &str) -> (Self, watch::Sender<bool>) {
        let (release, entered) = (watch::channel(false).0, watch::channel(false).0);
        let gate = FakeRegistrar {
            mode: RegMode::Gated(release),
            entered: Arc::new(entered),
            calls: Mutex::new(Vec::new()),
        };
        let _ = name;
        let sender = match &gate.mode {
            RegMode::Gated(sender) => sender.clone(),
            _ => unreachable!(),
        };
        (gate, sender)
    }

    async fn wait_entered(&self) {
        let mut rx = self.entered.subscribe();
        tokio::time::timeout(Duration::from_secs(8), rx.wait_for(|entered| *entered))
            .await
            .expect("registrar never entered")
            .expect("gate closed");
    }
}

impl AutoRegister for FakeRegistrar {
    fn register_auto(
        &self,
        repo_id: &str,
        file: &Path,
        _job: &JobHandle,
    ) -> BoxFut<'_, Result<String, RegisterError>> {
        self.calls
            .lock()
            .expect("reg calls lock")
            .push((repo_id.to_string(), file.to_path_buf()));
        let entered = Arc::clone(&self.entered);
        let mode = &self.mode;
        Box::pin(async move {
            entered.send_replace(true);
            match mode {
                RegMode::Ok(name) => Ok(name.clone()),
                RegMode::Unavailable => Err(RegisterError::OllamaUnavailable),
                RegMode::Failed(message) => Err(RegisterError::Failed(message.clone())),
                RegMode::Gated(release) => {
                    let mut rx = release.subscribe();
                    let _ = rx.wait_for(|released| *released).await;
                    Ok("org/name:gated".to_string())
                }
            }
        })
    }
}

#[derive(Default)]
struct NeverOllama {
    deletes: AtomicUsize,
}

impl OllamaApi for NeverOllama {
    fn tags(&self) -> BoxFut<'_, Result<Vec<OllamaModel>, OllamaError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn ps(&self) -> BoxFut<'_, Result<Vec<Loaded>, OllamaError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn reachable(&self) -> BoxFut<'_, bool> {
        Box::pin(async { false })
    }

    fn delete(&self, _name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        self.deletes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }

    fn unload(&self, _name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        Box::pin(async { Ok(()) })
    }

    fn load(&self, _name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        Box::pin(async { Ok(()) })
    }
}

// ---------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------

fn test_cfg() -> DownloadConfig {
    DownloadConfig {
        segment_threshold: 1024,
        connect_timeout: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(5),
        reserve_bytes: 0,
        free_space: Arc::new(|_| u64::MAX),
        ..DownloadConfig::default()
    }
}

struct Harness {
    root: PathBuf,
    paths: CookbookPaths,
    store: Arc<Store>,
    manager: Arc<DownloadManager>,
    ollama: Arc<NeverOllama>,
}

impl Harness {
    fn build(hub: Arc<FakeHub>, registrar: Arc<FakeRegistrar>, cfg: DownloadConfig) -> Self {
        let root = temp_root();
        let paths = CookbookPaths::new(root.clone()).expect("temp paths");
        let store = Arc::new(Store::open(paths.clone()).expect("temp store"));
        let ollama = Arc::new(NeverOllama::default());
        let manager = Arc::new(DownloadManager::new(
            Arc::clone(&store),
            hub,
            ollama.clone(),
            registrar,
            cfg,
        ));
        Self {
            root,
            paths,
            store,
            manager,
            ollama,
        }
    }

    fn router(&self, hf_token: Option<String>) -> Router {
        let profile: System = serde_json::from_str(PROFILE).expect("case-103 profile parses");
        let hardware = Arc::new(HardwareCache::new(
            Arc::new(FixedProbe(profile)),
            CACHE_TTL,
            PROBE_TIMEOUT,
            Arc::new(Instant::now),
        ));
        let context = CookbookContext {
            store: Arc::clone(&self.store),
            hardware,
            ollama: self.ollama.clone(),
            catalog_loaded: true,
            hf_token: hf_token.map(Secret::new),
            downloads: Arc::clone(&self.manager),
            registrar: Arc::new(nexus_desktop::core::cookbook::register::Registrar::new(
                Arc::clone(&self.store),
                self.ollama.clone(),
            )),
        };
        cookbook_router(context, &Secret::new(SERVICE_KEY))
    }

    async fn send(
        &self,
        router: Router,
        method: Method,
        path: &str,
        body: Option<&str>,
    ) -> (StatusCode, HeaderMap, String) {
        let mut request = Request::builder().method(method).uri(path);
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        request = request.header("x-nexus-service-key", SERVICE_KEY);
        let request = request
            .body(Body::from(body.unwrap_or("").as_bytes().to_vec()))
            .expect("request");
        let response = router.oneshot(request).await.expect("infallible");
        let headers = response.headers().clone();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (
            status,
            headers,
            String::from_utf8(bytes.to_vec()).expect("utf-8"),
        )
    }

    fn final_path(&self, repo_id: &str, file: &str) -> PathBuf {
        self.paths.file_path(repo_id, file).expect("final path")
    }

    fn partial_path(&self, repo_id: &str, file: &str) -> PathBuf {
        self.paths
            .file_path(repo_id, &format!(".partial/{file}.part"))
            .expect("partial path")
    }

    fn seed_partial(
        &self,
        repo_id: &str,
        file: &str,
        bytes: &[u8],
        sidecar: Option<Value>,
    ) -> (PathBuf, PathBuf) {
        let partial = self.partial_path(repo_id, file);
        std::fs::create_dir_all(partial.parent().expect("partial parent")).expect("partial dir");
        std::fs::write(&partial, bytes).expect("seed partial");
        let sidecar_path = self
            .paths
            .file_path(repo_id, &format!(".partial/{file}.parts.json"))
            .expect("sidecar path");
        if let Some(sidecar) = sidecar {
            std::fs::write(
                &sidecar_path,
                serde_json::to_vec_pretty(&sidecar).expect("sidecar json"),
            )
            .expect("seed sidecar");
        }
        (partial, sidecar_path)
    }

    async fn wait_terminal(&self, job_id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let snapshot = self
                .manager
                .status(job_id)
                .unwrap_or_else(|| panic!("job {job_id} vanished"));
            let status = snapshot["status"].as_str().unwrap_or("").to_string();
            if matches!(status.as_str(), "done" | "error" | "cancelled") {
                return snapshot;
            }
            assert!(
                Instant::now() < deadline,
                "job {job_id} still {status} after 30s"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    async fn wait_until(&self, what: &str, mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

fn no_registrar() -> Arc<FakeRegistrar> {
    Arc::new(FakeRegistrar::unavailable())
}

// ---------------------------------------------------------------------------
// Step 1 cases
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lists_includes_by_path_and_basename() {
    let hub = Arc::new(FakeHub::new(vec![
        ("models/x.gguf", pattern(64, 1)),
        ("y.gguf", pattern(48, 2)),
        ("z.safetensors", pattern(32, 3)),
        ("sub/w.gguf", pattern(56, 4)),
    ]));
    let h = Harness::build(hub, no_registrar(), test_cfg());

    let job = h
        .manager
        .start("org/name", Some("*.gguf"), None)
        .await
        .expect("start by basename");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "done");
    assert_eq!(view["files_total"], 3);
    assert!(h.final_path("org/name", "models/x.gguf").exists());
    assert!(h.final_path("org/name", "y.gguf").exists());
    assert!(h.final_path("org/name", "sub/w.gguf").exists());
    assert!(!h.final_path("org/name", "z.safetensors").exists());

    let job = h
        .manager
        .start("org/name", Some("sub/*"), None)
        .await
        .expect("start by path");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "done");
    assert_eq!(view["files_total"], 1);

    // The wildcard can match zero characters, and it cannot consume part
    // of the prefix a previous wildcard already matched.
    for (pattern, status) in [("models/x*.gguf", "done"), ("*x*x.gguf", "error")] {
        let id = h
            .manager
            .start("org/name", Some(pattern), None)
            .await
            .unwrap();
        assert_eq!(h.wait_terminal(&id).await["status"], status);
    }
}

#[tokio::test]
async fn third_concurrent_download_is_429() {
    let hub = Arc::new(FakeHub::gated(vec![("a.gguf", pattern(100, 7))], 0));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
    let first = h
        .manager
        .start("org/one", None, None)
        .await
        .expect("first starts");
    let second = h
        .manager
        .start("org/two", None, None)
        .await
        .expect("second starts");
    hub.wait_entered().await;

    let error = h.manager.start("org/three", None, None).await;
    assert!(matches!(error, Err(StartError::TooMany)), "{error:?}");

    let router = h.router(None);
    let (status, _, body) = h
        .send(
            router,
            Method::POST,
            "/download",
            Some(r#"{"repo_id":"org/three"}"#),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        body,
        r#"{"detail":"Two downloads are already running. Wait for one to finish, then try again."}"#
    );

    hub.release();
    h.wait_terminal(&first).await;
    h.wait_terminal(&second).await;
}

#[tokio::test]
async fn slot_is_held_through_registration_and_cancel() {
    let hub = Arc::new(FakeHub::gated(vec![("a.gguf", pattern(100, 9))], 0));
    let (registrar, release_reg) = FakeRegistrar::gated("org/name:gated");
    let registrar = Arc::new(registrar);
    let h = Harness::build(hub.clone(), registrar.clone(), test_cfg());

    let first = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("first starts");
    hub.release();
    // The download finishes and the worker sits inside registration.
    registrar.wait_entered().await;
    let view = h.manager.status(&first).expect("first is live");
    assert_eq!(
        view["status"], "registering",
        "poll until registration finishes"
    );
    assert!(matches!(
        h.manager.delete_repo("org/name").await,
        Err(DeleteError::Running)
    ));

    // Re-close the hub gate so the second download blocks mid-stream while
    // the first is still registering.
    hub.entered.send_replace(false);
    hub.released.send_replace(false);
    let second = h
        .manager
        .start("org/other", None, None)
        .await
        .expect("second starts while the first registers");
    hub.wait_entered().await;
    let blocked = h.manager.start("org/third", None, None).await;
    assert!(
        matches!(blocked, Err(StartError::TooMany)),
        "registration still holds its slot: {blocked:?}"
    );

    let _ = release_reg.send(true);
    let view = h.wait_terminal(&first).await;
    assert_eq!(view["ollama_name"], "org/name:gated");

    // Cancelling the second frees its slot once the worker stops.
    h.manager.cancel(&second).await.expect("cancel second");
    let view = h.wait_terminal(&second).await;
    assert_eq!(view["status"], "cancelled");
    let third = h
        .manager
        .start("org/third", None, None)
        .await
        .expect("slot freed");
    hub.release();
    h.wait_terminal(&third).await;
}

#[tokio::test]
async fn four_segments_for_large_files_and_single_stream_for_small() {
    let big = pattern(4096, 11);
    let small = pattern(100, 12);
    let hub = Arc::new(FakeHub::new(vec![
        ("big.gguf", big.clone()),
        ("small.bin", small.clone()),
    ]));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());

    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "done");

    let gets = hub.gets();
    let big_ranges: Vec<Option<(u64, u64)>> = gets
        .iter()
        .filter(|(path, _)| path == "big.gguf")
        .map(|(_, range)| *range)
        .collect();
    assert_eq!(
        big_ranges,
        vec![
            Some((0, 1023)),
            Some((1024, 2047)),
            Some((2048, 3071)),
            Some((3072, 4095)),
        ]
    );
    let small_ranges: Vec<Option<(u64, u64)>> = gets
        .iter()
        .filter(|(path, _)| path == "small.bin")
        .map(|(_, range)| *range)
        .collect();
    assert_eq!(small_ranges, vec![None]);
    assert_eq!(
        std::fs::read(h.final_path("org/name", "big.gguf")).expect("big final"),
        big
    );
    assert_eq!(
        std::fs::read(h.final_path("org/name", "small.bin")).expect("small final"),
        small
    );
}

#[tokio::test]
async fn ignored_range_restarts_as_single_stream() {
    let content = pattern(100, 21);
    let hub = Arc::new(FakeHub::new(vec![("a.gguf", content.clone())]));
    hub.ignore_range.store(true, Ordering::SeqCst);
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
    // A verified 40-byte prefix sits in `.partial` with its sidecar.
    h.seed_partial(
        "org/name",
        "a.gguf",
        &content[..40],
        Some(json!({
            "revision": "rev-seed",
            "etag": sha256_hex(&content),
            "size": 100,
            "segments": [{ "start": 0, "end": 40, "sha256": sha256_hex(&content[..40]) }],
        })),
    );

    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "done");
    assert!(
        hub.gets().iter().any(|(_, range)| *range == Some((40, 99))),
        "the resume asked for the remainder: {:?}",
        hub.gets()
    );
    // Restarted, not stitched: exactly the object, never object-plus-prefix.
    assert_eq!(
        std::fs::read(h.final_path("org/name", "a.gguf")).expect("final"),
        content
    );
}

#[tokio::test]
async fn validator_change_restarts_the_file() {
    let content = pattern(100, 31);
    let hub = Arc::new(FakeHub::new(vec![("a.gguf", content.clone())]));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
    // The seeded sidecar carries a stale etag and garbage bytes.
    h.seed_partial(
        "org/name",
        "a.gguf",
        &[0xEE; 50],
        Some(json!({
            "revision": "rev-seed",
            "etag": "stale-validator",
            "size": 100,
            "segments": [{ "start": 0, "end": 50, "sha256": sha256_hex(&[0xEE; 50]) }],
        })),
    );

    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "done");
    let gets = hub.gets();
    assert_eq!(
        gets.first().map(|(_, range)| *range),
        Some(None),
        "a changed validator re-requests from zero: {gets:?}"
    );
    assert_eq!(
        std::fs::read(h.final_path("org/name", "a.gguf")).expect("final"),
        content
    );
}

#[tokio::test]
async fn transient_failure_retries_four_times_then_errors() {
    let hub = Arc::new(FakeHub::new(vec![("a.gguf", pattern(100, 41))]));
    hub.get_fail_remaining.store(usize::MAX, Ordering::SeqCst);
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());

    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "error");
    let attempts = hub
        .gets()
        .iter()
        .filter(|(path, _)| path == "a.gguf")
        .count();
    assert_eq!(attempts, 4, "four attempts, then the job errors");
}

#[tokio::test]
async fn resume_uses_verified_segments_not_file_length() {
    let content = pattern(4096, 51);
    let hub = Arc::new(FakeHub::new(vec![("big.gguf", content.clone())]));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());

    // The partial is the full length already: segment 0 is intact, segment 1
    // is corrupted in place (same length, wrong bytes), 2 and 3 are unwritten.
    let mut partial = content.clone();
    for byte in &mut partial[1024..2048] {
        *byte ^= 0xFF;
    }
    for byte in &mut partial[2048..] {
        *byte = 0;
    }
    h.seed_partial(
        "org/name",
        "big.gguf",
        &partial,
        Some(json!({
            "revision": "rev-seed",
            "etag": sha256_hex(&content),
            "size": 4096,
            "segments": [
                { "start": 0, "end": 1024, "sha256": sha256_hex(&content[0..1024]) },
                { "start": 1024, "end": 2048, "sha256": sha256_hex(&content[1024..2048]) },
            ],
        })),
    );

    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "done");
    let ranges: Vec<Option<(u64, u64)>> = hub.gets().iter().map(|(_, range)| *range).collect();
    assert_eq!(
        ranges,
        vec![Some((1024, 2047)), Some((2048, 3071)), Some((3072, 4095))],
        "only the unverified segments are re-fetched"
    );
    assert_eq!(
        std::fs::read(h.final_path("org/name", "big.gguf")).expect("final"),
        content
    );
}

#[tokio::test]
async fn killed_worker_leaves_no_final_file() {
    let hub = Arc::new(FakeHub::gated(vec![("a.gguf", pattern(100, 61))], 0));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    hub.wait_entered().await;

    assert!(
        h.manager.shutdown().await,
        "cancelled workers are confirmed"
    );

    let view = h.manager.status(&job).expect("job is still reported");
    assert_eq!(view["status"], "cancelled");
    assert!(
        !h.final_path("org/name", "a.gguf").exists(),
        "a killed worker never lands a final file"
    );
    assert!(h.partial_path("org/name", "a.gguf").exists());
}

#[tokio::test]
async fn disk_reserve_blocks_before_writing() {
    let hub = Arc::new(FakeHub::new(vec![("a.gguf", pattern(100, 71))]));
    let mut cfg = test_cfg();
    cfg.reserve_bytes = 10_000;
    cfg.free_space = Arc::new(|_| 9_999);
    let h = Harness::build(hub.clone(), no_registrar(), cfg);

    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "error");
    let error = view["error"].as_str().unwrap_or("");
    assert!(
        error.to_lowercase().contains("disk") || error.to_lowercase().contains("space"),
        "the error names the reserve: {error}"
    );
    assert!(
        hub.gets().is_empty(),
        "nothing was fetched: {:?}",
        hub.gets()
    );
    assert!(!h.final_path("org/name", "a.gguf").exists());
    assert!(!h.partial_path("org/name", "a.gguf").exists());
}

/// Bytes held by partial files under `dir`. Sidecars are ignored: they are
/// a few hundred bytes and would swamp the small free-space probes below.
fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                dir_bytes(&path)
            } else if path.extension().is_some_and(|ext| ext == "part") {
                // Read through an open handle: directory-entry sizes lag
                // behind writes on Windows.
                std::fs::File::open(&path)
                    .and_then(|file| file.metadata())
                    .map(|m| m.len())
                    .unwrap_or(0)
            } else {
                0
            }
        })
        .sum()
}

#[tokio::test]
async fn unknown_length_chunks_are_not_counted_twice_against_free_space() {
    // Free space falls as bytes land on disk. Each landed chunk must leave
    // the reservation, or the next chunk sees its own bytes counted twice.
    let mut hub = FakeHub::new(vec![("a.bin", pattern(30, 81))]);
    hub.unknown_size = true;
    hub.chunk_len = 10;
    let hub = Arc::new(hub);
    let mut cfg = test_cfg();
    cfg.reserve_bytes = 0;
    cfg.free_space = Arc::new(|dir: &Path| 40u64.saturating_sub(dir_bytes(dir)));
    let h = Harness::build(hub.clone(), no_registrar(), cfg);

    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "done", "error: {}", view["error"]);
    assert_eq!(
        std::fs::read(h.final_path("org/name", "a.bin")).expect("final"),
        pattern(30, 81)
    );
}

#[tokio::test]
async fn remote_change_between_head_and_get_refreshes_and_completes() {
    let old = pattern(100, 91);
    let new = pattern(100, 92);
    let hub = Arc::new(FakeHub::new(vec![("a.gguf", old)]));
    hub.swap_on_get.lock().unwrap().push(new.clone());
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());

    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "done", "error: {}", view["error"]);
    assert_eq!(hub.gets().len(), 2, "one stale GET, one fresh GET");
    assert_eq!(
        std::fs::read(h.final_path("org/name", "a.gguf")).expect("final"),
        new
    );
}

#[tokio::test]
async fn persistent_remote_change_fails_after_bounded_refreshes() {
    let hub = Arc::new(FakeHub::new(vec![("a.gguf", pattern(100, 101))]));
    hub.swap_on_get
        .lock()
        .unwrap()
        .extend((0..10u8).map(|seed| pattern(100, 110 + seed)));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());

    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "error");
    assert_eq!(
        hub.gets().len(),
        4,
        "one attempt plus three refreshes, then stop"
    );
    assert!(!h.final_path("org/name", "a.gguf").exists());
}

#[tokio::test]
async fn range_416_refreshes_metadata_and_completes() {
    let content = pattern(4096, 121);
    let hub = Arc::new(FakeHub::new(vec![("big.gguf", content.clone())]));
    hub.range_416.store(1, Ordering::SeqCst);
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());

    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "done", "error: {}", view["error"]);
    assert_eq!(
        std::fs::read(h.final_path("org/name", "big.gguf")).expect("final"),
        content
    );
}

#[tokio::test]
async fn range_validator_change_refreshes_instead_of_stale_single_stream() {
    let old = pattern(4096, 141);
    let new = pattern(4096, 142);
    let hub = Arc::new(FakeHub::new(vec![("big.gguf", old.clone())]));
    // First ranged GET is answered from the old bytes; the second swaps the
    // remote file, so its etag no longer matches the HEAD metadata.
    hub.swap_on_range
        .lock()
        .unwrap()
        .extend([old.clone(), new.clone()]);
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());

    let job = h
        .manager
        .start("org/name", Some("big.gguf"), None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "done", "error: {}", view["error"]);
    let ranges: Vec<Option<(u64, u64)>> = hub.gets().iter().map(|(_, range)| *range).collect();
    assert_eq!(
        ranges,
        vec![
            Some((0, 1023)),
            Some((1024, 2047)),
            Some((0, 1023)),
            Some((1024, 2047)),
            Some((2048, 3071)),
            Some((3072, 4095)),
        ],
        "a changed range validator re-HEADs and re-fetches ranges; no stale whole GET: {ranges:?}"
    );
    assert_eq!(hub.heads(), 2, "initial HEAD plus one bounded refresh HEAD");
    assert_eq!(
        std::fs::read(h.final_path("org/name", "big.gguf")).expect("final"),
        new
    );
}

/// Bytes actually landed in `.part` files: a sparse `set_len` hole reads as
/// zeros, so this probe does not fall until writes land.
fn nonzero_part_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                nonzero_part_bytes(&path)
            } else if path.extension().is_some_and(|ext| ext == "part") {
                std::fs::read(&path)
                    .map(|bytes| bytes.iter().filter(|b| **b != 0).count() as u64)
                    .unwrap_or(0)
            } else {
                0
            }
        })
        .sum()
}

#[tokio::test]
async fn sparse_preallocation_does_not_release_reservation_to_competing_worker() {
    // Reservation leg: free probe (7000 - landed bytes) with a 1000 floor.
    // A 4096-byte ranged file holds 4096 of reservation; a competing
    // 3000-byte download needs held + 3000 + 1000 <= free, so it must be
    // refused until the first file's rejects are actually written.
    for resumed in [false, true] {
        let content = pattern(4096, 151);
        let hub = Arc::new(FakeHub::gated(
            vec![
                ("big.bin", content.clone()),
                ("other.bin", pattern(3000, 152)),
            ],
            0,
        ));
        let mut cfg = test_cfg();
        cfg.reserve_bytes = 1000;
        cfg.free_space = Arc::new(|dir: &Path| 7000u64.saturating_sub(nonzero_part_bytes(dir)));
        let h = Harness::build(hub.clone(), no_registrar(), cfg);
        if resumed {
            // Sparse partial: one verified segment written, the rest is a
            // preallocated hole with the full logical length.
            let (partial, _) = h.seed_partial(
                "org/name",
                "big.bin",
                &content[..1024],
                Some(json!({
                    "revision": "rev-seed",
                    "etag": sha256_hex(&content),
                    "size": 4096,
                    "segments": [{ "start": 0, "end": 1024, "sha256": sha256_hex(&content[..1024]) }],
                })),
            );
            std::fs::OpenOptions::new()
                .write(true)
                .open(&partial)
                .expect("open sparse partial")
                .set_len(4096)
                .expect("preallocate sparse partial");
        }

        let first = h
            .manager
            .start("org/name", Some("big.bin"), None)
            .await
            .expect("first starts");
        hub.wait_entered().await;

        let second = h
            .manager
            .start("org/second", Some("other.bin"), None)
            .await
            .expect("second starts");
        let deadline = Instant::now() + Duration::from_secs(5);
        let second_view = loop {
            let view = h.manager.status(&second).expect("second job");
            if matches!(
                view["status"].as_str(),
                Some("done" | "error" | "cancelled")
            ) {
                break view;
            }
            assert!(
                Instant::now() < deadline,
                "competing download was admitted before writes landed (resumed={resumed}): {view:?} gets={:?}",
                hub.gets()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!(second_view["status"], "error", "resumed={resumed}");
        assert!(
            hub.gets().iter().all(|(path, _)| path == "big.bin"),
            "refused worker fetched nothing (resumed={resumed}): {:?}",
            hub.gets()
        );

        hub.release();
        let view = h.wait_terminal(&first).await;
        assert_eq!(
            view["status"], "done",
            "resumed={resumed}: {}",
            view["error"]
        );
        assert_eq!(
            std::fs::read(h.final_path("org/name", "big.bin")).expect("final"),
            content,
            "resumed={resumed}"
        );
    }
}

#[tokio::test]
async fn delete_matches_history_under_case_variant_repo_ids() {
    let hub = Arc::new(FakeHub::new(vec![("a.gguf", pattern(10, 131))]));
    let h = Harness::build(hub, no_registrar(), test_cfg());
    h.store
        .record_job(json!({"job_id": "cookbook-dl-seed", "repo_id": "Org/Name", "status": "done"}))
        .await
        .expect("seed history");

    let result = h
        .manager
        .delete_repo("org/name")
        .await
        .expect("deletes the repo");
    assert_eq!(result["history_purged"], 1);
    assert!(h.store.jobs_history().await.is_empty());
}

#[tokio::test]
async fn hostile_remote_names_are_rejected() {
    let hub = Arc::new(FakeHub::new(vec![
        ("ok.gguf", pattern(16, 81)),
        ("../evil.gguf", pattern(16, 82)),
        ("sub/../../evil2.gguf", pattern(16, 83)),
    ]));
    let h = Harness::build(hub, no_registrar(), test_cfg());

    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "error");
    assert!(!h.root.join("evil.gguf").exists());
    assert!(!h.paths.downloads_dir().join("evil.gguf").exists());
    assert!(!h.paths.downloads_dir().join("evil2.gguf").exists());
    assert!(
        !h.final_path("org/name", "ok.gguf").exists(),
        "validation happens before any file lands"
    );
}

#[test]
fn redirect_to_foreign_host_is_refused() {
    let current = "https://huggingface.co/org/name/resolve/main/a.gguf";
    for foreign in [
        "https://evil.example/a.gguf",
        "http://huggingface.co/a.gguf",
        "https://huggingface.co.evil.example/a.gguf",
        "https://evil-huggingface.co/a.gguf",
        "ftp://huggingface.co/a.gguf",
    ] {
        assert!(
            redirect_target(current, foreign).is_err(),
            "{foreign} must be refused"
        );
    }
    for allowed in [
        "https://huggingface.co/a.gguf",
        "https://cdn-lfs.huggingface.co/a.gguf",
        "https://cas-bridge.xethub.hf.co/a",
        "/org/name/resolve/main/a.gguf",
    ] {
        assert!(
            redirect_target(current, allowed).is_ok(),
            "{allowed} must be followed"
        );
    }
}

#[test]
fn authorization_not_sent_to_cdn_host() {
    assert!(authorization_allowed("huggingface.co"));
    for host in [
        "cdn-lfs.huggingface.co",
        "cas-bridge.xethub.hf.co",
        "huggingface.co.evil.example",
        "evil.example",
        "",
    ] {
        assert!(!authorization_allowed(host), "{host} gets no Authorization");
    }
    // A followed redirect never gains the header either.
    let target = redirect_target(
        "https://huggingface.co/a",
        "https://cdn-lfs.huggingface.co/b",
    )
    .expect("cdn redirect is followed");
    let url = url::Url::parse(&target).expect("target parses");
    let host = url.host_str().unwrap_or("");
    assert!(!authorization_allowed(host));
}

#[tokio::test]
async fn request_token_overrides_configured_token() {
    let hub = Arc::new(FakeHub::gated(vec![("a.gguf", pattern(32, 91))], 0));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
    let router = h.router(Some("configured-token".to_string()));

    let (status, _, _) = h
        .send(
            router.clone(),
            Method::POST,
            "/download",
            Some(r#"{"repo_id":"org/name","hf_token":"request-token"}"#),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    h.wait_until("request token reached the hub", || {
        hub.list_tokens
            .lock()
            .expect("token lock")
            .iter()
            .any(|token| token.as_deref() == Some("request-token"))
    })
    .await;

    let (status, _, _) = h
        .send(
            router.clone(),
            Method::POST,
            "/download",
            Some(r#"{"repo_id":"org/other"}"#),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    h.wait_until("configured token reached the hub", || {
        hub.list_tokens
            .lock()
            .expect("token lock")
            .iter()
            .any(|token| token.as_deref() == Some("configured-token"))
    })
    .await;
    h.wait_until("both jobs reached GET", || hub.gets().len() == 2)
        .await;
    for (repo, token) in hub.transfer_tokens.lock().unwrap().iter() {
        let expected = if repo == "org/name" {
            "request-token"
        } else {
            "configured-token"
        };
        assert!(token.as_deref() == Some(expected));
    }
    let (_, _, body) = h.send(router, Method::GET, "/downloads", None).await;
    assert!(!body.contains("configured-token") && !body.contains("request-token"));
    h.manager.shutdown().await;
}

#[tokio::test]
async fn delete_while_running_is_409() {
    let hub = Arc::new(FakeHub::gated(vec![("a.gguf", pattern(100, 101))], 0));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    hub.wait_entered().await;

    let error = h.manager.delete_repo("org/name").await;
    assert!(matches!(error, Err(DeleteError::Running)), "{error:?}");

    let router = h.router(None);
    let (status, _, body) = h
        .send(router.clone(), Method::DELETE, "/downloaded/org/name", None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body,
        r#"{"detail":"A download for org/name is still running. Cancel it, wait for it to stop, then delete this repo again."}"#
    );

    h.manager.cancel(&job).await.expect("cancel");
    h.wait_terminal(&job).await;
    let (status, _, body) = h
        .send(router, Method::DELETE, "/downloaded/org/name", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn delete_removes_files_and_history_only() {
    let hub = Arc::new(FakeHub::new(vec![("a.gguf", pattern(64, 111))]));
    let registrar = Arc::new(FakeRegistrar::ok("org/name:q8_0"));
    let h = Harness::build(hub, registrar, test_cfg());
    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "done");
    assert!(h.final_path("org/name", "a.gguf").exists());

    // An unrelated repo's history row must survive the purge.
    let mut other = Map::new();
    other.insert("job_id".into(), Value::from("cookbook-dl-other0001"));
    other.insert("repo_id".into(), Value::from("org/other"));
    other.insert("status".into(), Value::from("done"));
    other.insert("kind".into(), Value::from("download"));
    h.store
        .record_job(Value::Object(other))
        .await
        .expect("seed row");

    let removed = h.manager.delete_repo("org/name").await.expect("delete");
    assert_eq!(removed["ok"], true);
    assert_eq!(removed["ollama_purged"], json!([]));
    assert_eq!(removed["history_purged"], 1);
    assert!(
        !h.final_path("org/name", "a.gguf").exists(),
        "the repo folder is gone"
    );
    let history = h.store.jobs_history().await;
    assert!(
        history.iter().all(|row| row["repo_id"] != "org/name"),
        "its history rows are purged, others kept: {history:?}"
    );
    assert_eq!(
        h.ollama.deletes.load(Ordering::SeqCst),
        0,
        "delete never touches Ollama (task 11 owns that cascade)"
    );

    // Idempotent: a missing repo is still ok, with nothing removed.
    let again = h
        .manager
        .delete_repo("org/name")
        .await
        .expect("delete again");
    assert_eq!(again["ok"], true);
    assert_eq!(again["removed"], json!([]));
    assert_eq!(again["history_purged"], 0);
}

#[tokio::test]
async fn cancel_keeps_partials_and_reports_cancelled() {
    let hub = Arc::new(FakeHub::gated(vec![("a.gguf", pattern(100, 121))], 1));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    hub.wait_entered().await;

    let answer = h.manager.cancel(&job).await.expect("cancel answers");
    assert_eq!(answer["ok"], true);

    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "cancelled");
    let partial = std::fs::read(h.partial_path("org/name", "a.gguf")).expect("partial kept");
    assert_eq!(partial.len(), 10, "the first chunk stays for resume");
    assert!(!h.final_path("org/name", "a.gguf").exists());
    let history = h.store.jobs_history().await;
    assert_eq!(
        history.first().map(|row| row["status"].clone()),
        Some(json!("cancelled"))
    );
}

#[tokio::test]
async fn interrupted_job_after_restart_is_listed_error() {
    let hub = Arc::new(FakeHub::gated(vec![("a.gguf", pattern(100, 131))], 0));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
    // A persisted non-terminal row: the previous service died mid-download.
    let mut row = Map::new();
    row.insert("job_id".into(), Value::from("cookbook-dl-deadbeef"));
    row.insert("repo_id".into(), Value::from("org/name"));
    row.insert("status".into(), Value::from("downloading"));
    row.insert("kind".into(), Value::from("download"));
    h.store
        .record_job(Value::Object(row))
        .await
        .expect("seed row");

    let router = h.router(None);
    let (status, _, body) = h
        .send(router.clone(), Method::GET, "/downloads", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("downloads body");
    assert_eq!(parsed["jobs"][0]["status"], "error");
    assert_eq!(parsed["jobs"][0]["error"], ORPHAN_ERROR);

    // A live job in the new process is listed as itself, never flipped.
    let job = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("starts");
    hub.wait_entered().await;
    let (status, _, body) = h.send(router, Method::GET, "/downloads", None).await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("downloads body");
    let live = parsed["jobs"]
        .as_array()
        .expect("jobs array")
        .iter()
        .find(|entry| entry["job_id"] == job)
        .expect("live job listed");
    assert_ne!(live["status"], "error", "live progress is not an orphan");
    hub.release();
    h.wait_terminal(&job).await;
}

#[tokio::test]
async fn secrets_never_appear_in_job_or_error_text() {
    let hub = Arc::new(FakeHub::new(vec![("a.gguf", pattern(32, 141))]));
    let sentinel = "sentinel-token-xyz";
    *hub.list_error.lock().expect("list error lock") = Some(HubError::Transient(format!(
        "upstream blew up with {sentinel}"
    )));
    let mut cfg = test_cfg();
    cfg.attempts = 1;
    let h = Harness::build(hub, no_registrar(), cfg);

    // The route echo path first: a bad body carrying the token must not
    // bounce it back in a validation detail.
    let router = h.router(Some(sentinel.to_string()));
    let (status, _, body) = h
        .send(
            router.clone(),
            Method::POST,
            "/download",
            Some(&format!(r#"{{"hf_token":"{sentinel}"}}"#)),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        !body.contains(sentinel),
        "422 must not echo hf_token: {body}"
    );
    let (status, _, body) = h
        .send(
            router,
            Method::POST,
            "/download",
            Some(&format!(r#"{{"repo_id":"bad","hf_token":"{sentinel}"}}"#)),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        !body.contains(sentinel),
        "400 must not echo hf_token: {body}"
    );

    let job = h
        .manager
        .start("org/name", None, Some(sentinel))
        .await
        .expect("starts");
    let view = h.wait_terminal(&job).await;
    assert_eq!(view["status"], "error");
    let rendered = serde_json::to_string(&view).expect("job renders");
    assert!(
        !rendered.contains(sentinel),
        "the live job never carries the token: {rendered}"
    );
    let history = h.store.jobs_history().await;
    let rendered = serde_json::to_string(&history).expect("history renders");
    assert!(
        !rendered.contains(sentinel),
        "history never carries the token: {rendered}"
    );
}

#[tokio::test]
async fn two_operations_on_one_repo_serialize() {
    let content = pattern(100, 151);
    let hub = Arc::new(FakeHub::gated(vec![("a.gguf", content.clone())], 0));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
    let first = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("first starts");
    hub.wait_entered().await;

    let second = h
        .manager
        .start("org/name", None, None)
        .await
        .expect("second starts (its slot is free)");
    h.wait_until("second queued behind first", || {
        h.manager.status(&second).unwrap()["status"] == "waiting"
    })
    .await;
    let fetches = hub
        .gets()
        .iter()
        .filter(|(path, _)| path == "a.gguf")
        .count();
    assert_eq!(fetches, 1, "the second worker waits for the repo lock");

    hub.release();
    assert_eq!(h.wait_terminal(&first).await["status"], "done");
    assert_eq!(h.wait_terminal(&second).await["status"], "done");
    assert_eq!(
        std::fs::read(h.final_path("org/name", "a.gguf")).expect("final"),
        content
    );
}

#[tokio::test]
async fn delete_route_removes_org_slash_name_files() {
    let hub = Arc::new(FakeHub::new(vec![]));
    let h = Harness::build(hub, no_registrar(), test_cfg());
    let sealed = h.final_path("org/name", "a.gguf");
    std::fs::create_dir_all(sealed.parent().expect("repo dir")).expect("repo dir");
    std::fs::write(&sealed, pattern(64, 161)).expect("seed file");
    let mut row = Map::new();
    row.insert("job_id".into(), Value::from("cookbook-dl-seeded001"));
    row.insert("repo_id".into(), Value::from("org/name"));
    row.insert("status".into(), Value::from("done"));
    row.insert("kind".into(), Value::from("download"));
    h.store
        .record_job(Value::Object(row))
        .await
        .expect("seed row");

    let router = h.router(None);
    let (status, _, body) = h
        .send(router.clone(), Method::DELETE, "/downloaded/org/name", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let parsed: Value = serde_json::from_str(&body).expect("delete body");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["history_purged"], 1);
    assert!(!sealed.exists());

    // The percent-encoded spelling reaches the same handler.
    std::fs::create_dir_all(sealed.parent().expect("repo dir")).expect("repo dir again");
    std::fs::write(&sealed, pattern(64, 162)).expect("seed file again");
    let (status, _, body) = h
        .send(router, Method::DELETE, "/downloaded/org%2Fname", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!sealed.exists());
    assert!(matches!(
        h.manager.cancel("../bad").await,
        Err(CancelError::Unknown)
    ));
}

#[tokio::test]
async fn router_poll_cancel_and_history_are_consistent() {
    let hub = Arc::new(FakeHub::gated(vec![("a.gguf", pattern(4096, 1))], 0));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
    let router = h.router(None);
    let (code, _, body) = h
        .send(
            router.clone(),
            Method::POST,
            "/download",
            Some(r#"{"repo_id":"org/name"}"#),
        )
        .await;
    assert_eq!(code, StatusCode::OK);
    let start: Value = serde_json::from_str(&body).unwrap();
    let id = start["job_id"].as_str().unwrap();
    let url = format!("/download/{id}");
    h.wait_until("all four requests concurrent", || hub.gets().len() == 4)
        .await;
    let (code, _, body) = h.send(router.clone(), Method::GET, &url, None).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["status"],
        "downloading"
    );
    let (_, _, body) = h
        .send(router.clone(), Method::GET, "/downloads", None)
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["jobs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (_, _, body) = h.send(router.clone(), Method::GET, "/cached", None).await;
    assert!(!body.contains("org/name"));
    for expected in ["cancelling", "cancelled"] {
        let (code, _, body) = h
            .send(router.clone(), Method::POST, &format!("{url}/cancel"), None)
            .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"ok":true,"status":expected})
        );
        assert_eq!(h.wait_terminal(id).await["status"], "cancelled");
    }
    h.manager.shutdown().await;
    assert!(h.manager.start("org/late", None, None).await.is_err());
    assert!(!h.final_path("org/name", "a.gguf").exists());
}

#[tokio::test]
async fn checksum_or_inconsistent_get_never_replaces_a_completed_file() {
    for changed in [true, false] {
        let mut hub = FakeHub::new(vec![("a.gguf", pattern(1024, 1))]);
        if changed {
            hub.get_validator = Some("different".into());
        } else {
            *hub.etag_override.lock().unwrap() = Some("0".repeat(64));
        }
        let h = Harness::build(Arc::new(hub), no_registrar(), test_cfg());
        let path = h.final_path("org/name", "a.gguf");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"old").unwrap();
        let id = h.manager.start("org/name", None, None).await.unwrap();
        assert_eq!(h.wait_terminal(&id).await["status"], "error");
        assert_eq!(std::fs::read(path).unwrap(), b"old");
    }
}

#[tokio::test]
async fn stale_revision_with_same_validator_cannot_resume() {
    let bytes = pattern(100, 4);
    let hub = Arc::new(FakeHub::new(vec![("a.gguf", bytes.clone())]));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
    h.seed_partial(
        "org/name",
        "a.gguf",
        &bytes,
        Some(json!({"revision":"older","etag":sha256_hex(&bytes),
        "size":100,"segments":[{"start":0,"end":100,"sha256":sha256_hex(&bytes)}]})),
    );
    let id = h.manager.start("org/name", None, None).await.unwrap();
    assert_eq!(h.wait_terminal(&id).await["status"], "done");
    assert_eq!(hub.gets(), vec![("a.gguf".into(), None)]);
}

#[tokio::test]
async fn reserve_covers_staging_concurrent_and_unknown_length_downloads() {
    let mut cfg = test_cfg();
    cfg.reserve_bytes = 100;
    cfg.free_space = Arc::new(|_| 400);
    let hub = Arc::new(FakeHub::gated(vec![("a.gguf", pattern(100, 3))], 0));
    let h = Harness::build(hub.clone(), no_registrar(), cfg);
    let first = h.manager.start("org/name", None, None).await.unwrap();
    hub.wait_entered().await;
    let second = h.manager.start("org/second", None, None).await.unwrap();
    assert_eq!(h.wait_terminal(&second).await["status"], "error");
    assert_eq!(hub.gets().len(), 1);
    h.manager.shutdown().await;
    assert_eq!(h.wait_terminal(&first).await["status"], "cancelled");
    let mut hub = FakeHub::new(vec![("a.gguf", pattern(200, 3))]);
    hub.unknown_size = true;
    hub.chunk_len = 50;
    let mut cfg = test_cfg();
    // Free space falls with the partial. Each 50-byte chunk must leave 100
    // bytes free for its 2x staging margin: the first two chunks fit (free
    // 150 then 100), the third does not (free 50).
    cfg.free_space = Arc::new(|dir: &Path| 150u64.saturating_sub(dir_bytes(dir)));
    let h = Harness::build(Arc::new(hub), no_registrar(), cfg);
    let id = h.manager.start("org/name", None, None).await.unwrap();
    assert_eq!(h.wait_terminal(&id).await["status"], "error");
    assert_eq!(
        h.partial_path("org/name", "a.gguf")
            .metadata()
            .unwrap()
            .len(),
        100
    );
    assert!(!h.final_path("org/name", "a.gguf").exists());
}

#[tokio::test]
async fn reserved_windows_names_and_aliases_fail_before_get() {
    for name in [
        "a/CON",
        "x:y",
        "/abs",
        "a/aux.gguf",
        "a/COM¹.txt",
        "a.",
        "a ",
        ".partial/a",
        "a.parts.json",
        "A.GGUF",
        "A.gguf/sub",
    ] {
        let hub = Arc::new(FakeHub::new(vec![("a.gguf", vec![1]), (name, vec![2])]));
        let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
        let id = h.manager.start("org/name", None, None).await.unwrap();
        assert_eq!(h.wait_terminal(&id).await["status"], "error", "{name}");
        assert!(hub.gets().is_empty());
    }
}

#[tokio::test]
async fn partial_hard_link_is_never_written_or_deleted() {
    let hub = Arc::new(FakeHub::new(vec![("a.gguf", pattern(100, 3))]));
    let h = Harness::build(hub, no_registrar(), test_cfg());
    let outside = h.root.join("outside");
    std::fs::write(&outside, b"original").unwrap();
    let partial = h.partial_path("org/name", "a.gguf");
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::hard_link(&outside, &partial).unwrap();
    let id = h.manager.start("org/name", None, None).await.unwrap();
    assert_eq!(h.wait_terminal(&id).await["status"], "error");
    assert!(h.manager.delete_repo("org/name").await.is_err());
    assert_eq!(std::fs::read(outside).unwrap(), b"original");
}

#[cfg(windows)]
#[tokio::test]
async fn checked_parents_and_partial_cannot_be_replaced_during_a_transfer() {
    let hub = Arc::new(FakeHub::gated(vec![("nested/a.gguf", pattern(100, 3))], 1));
    let h = Harness::build(hub.clone(), no_registrar(), test_cfg());
    let id = h.manager.start("org/name", None, None).await.unwrap();
    hub.wait_entered().await;
    let partial = h.partial_path("org/name", "nested/a.gguf");
    for path in partial.ancestors().take(5) {
        assert!(std::fs::rename(path, h.root.join("moved")).is_err());
    }
    hub.release();
    assert_eq!(h.wait_terminal(&id).await["status"], "done");
}

#[tokio::test]
async fn validation_and_registration_failures_do_not_disclose_credentials() {
    let hub = Arc::new(FakeHub::new(vec![
        ("b.gguf", vec![1]),
        ("a.gguf", vec![1, 2]),
    ]));
    let secret = "synthetic-private-123";
    let mut registrar = FakeRegistrar::unavailable();
    registrar.mode = RegMode::Failed(format!("https://example.invalid/?sig={secret}"));
    let registrar = Arc::new(registrar);
    let h = Harness::build(hub, registrar.clone(), test_cfg());
    let router = h.router(Some(secret.into()));
    for invalid in [
        json!({"repo_id":true,"hf_token":secret}),
        json!({"repo_id":"a/b","hf_token":[secret]}),
        json!([{"hf_token":secret}]),
        json!({"include":{"hf_token":secret}}),
    ] {
        let (status, _, body) = h
            .send(
                router.clone(),
                Method::POST,
                "/download",
                Some(&invalid.to_string()),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!body.contains(secret));
    }
    let id = h
        .manager
        .start("org/name", None, Some(secret))
        .await
        .unwrap();
    let view = h.wait_terminal(&id).await;
    assert_eq!(view["status"], "done");
    assert!(view["run_note"].is_string());
    assert!(registrar.calls.lock().unwrap()[0].1.ends_with("a.gguf"));
    for url in [format!("/download/{id}"), "/downloads".to_owned()] {
        let (_, _, body) = h.send(router.clone(), Method::GET, &url, None).await;
        assert!(!body.contains(secret) && !body.contains("sig="));
    }
    assert!(
        !std::fs::read_to_string(h.paths.jobs_file())
            .unwrap()
            .contains(secret)
    );
}
