// Task 11: Ollama registration and the explicit Run path, against a fully
// in-memory FakeOllama and synthetic GGUF bytes only. No Ollama server, no
// network, no Docker: the fake records blobs, creates and modelfiles the way
// the host would, so collision/reuse decisions are pinned deterministically.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use futures_util::stream;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use nexus_desktop::core::cookbook::BoxFut;
use nexus_desktop::core::cookbook::downloads::{
    DownloadConfig, DownloadManager, JobHandle, RegisterError,
};
use nexus_desktop::core::cookbook::fit::System;
use nexus_desktop::core::cookbook::hardware::{
    CACHE_TTL, FixedProbe, HardwareCache, PROBE_TIMEOUT,
};
use nexus_desktop::core::cookbook::hub::{Head, HubApi, HubBody, HubError, Listing};
use nexus_desktop::core::cookbook::ollama::{Loaded, OllamaApi, OllamaError, OllamaModel};
use nexus_desktop::core::cookbook::paths::CookbookPaths;
use nexus_desktop::core::cookbook::register::{
    RegisterMode, Registrar, ollama_name, suffixed_name,
};
use nexus_desktop::core::cookbook::routes::{CookbookContext, cookbook_router};
use nexus_desktop::core::cookbook::state::Store;
use nexus_desktop::gateway::config::Secret;

const SERVICE_KEY: &str = "test-service-key-0123456789abcdef01";
const PROFILE: &str = include_str!("../../../rust/stage4/profiles/case-103.json");

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn blob_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", sha256_hex(bytes))
}

// ── FakeOllama ───────────────────────────────────────────────────────────────

#[derive(Clone, PartialEq)]
enum CreateMode {
    Ok,
    FailAfterCreating,
    Park,
}

#[derive(Clone)]
struct CreateCall {
    name: String,
    files: Vec<(String, String)>,
    parameters: Map<String, Value>,
}

struct FakeState {
    reachable: bool,
    tags: Vec<OllamaModel>,
    blobs: HashSet<String>,
    // Bare model name (no `:latest`) → modelfile text.
    modelfiles: HashMap<String, String>,
    parameters: HashMap<String, String>,
    show_responses: VecDeque<(String, String)>,
    show_calls: usize,
    created: Vec<CreateCall>,
    push_calls: usize,
    create_calls: usize,
    fail_push: bool,
    appear_on_push: Option<(String, String)>,
    sibling_on_push: bool,
    create_mode: CreateMode,
}

struct FakeOllama {
    state: Mutex<FakeState>,
    parked: AtomicBool,
    release: Arc<tokio::sync::watch::Sender<bool>>,
}

fn full_tag(name: &str) -> String {
    if name.contains(':') {
        name.to_string()
    } else {
        format!("{name}:latest")
    }
}

fn bare(name: &str) -> String {
    name.strip_suffix(":latest").unwrap_or(name).to_string()
}

fn modelfile_for(digest: &str, parameters: &Map<String, Value>) -> String {
    let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
    let mut text = format!("FROM /models/blobs/sha256-{hex}\n");
    for (key, value) in parameters {
        text.push_str(&format!("PARAMETER {key} {value}\n"));
    }
    text
}

fn test_defaults() -> Map<String, Value> {
    Map::from_iter([
        ("temperature".into(), json!(0.6)),
        ("top_p".into(), json!(0.95)),
        ("top_k".into(), json!(20)),
        ("min_p".into(), json!(0.05)),
        ("repeat_penalty".into(), json!(1.05)),
        ("presence_penalty".into(), json!(0.0)),
        ("frequency_penalty".into(), json!(0.0)),
        ("seed".into(), json!(-1)),
        ("num_predict".into(), json!(-1)),
        ("num_ctx".into(), json!(4096)),
        ("num_batch".into(), json!(512)),
        ("num_keep".into(), json!(4)),
        ("use_mmap".into(), json!(true)),
        ("num_gpu".into(), json!(999)),
        ("num_thread".into(), json!(8)),
        ("main_gpu".into(), json!(0)),
        ("repeat_last_n".into(), json!(64)),
    ])
}

impl FakeOllama {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeState {
                reachable: true,
                tags: Vec::new(),
                blobs: HashSet::new(),
                modelfiles: HashMap::new(),
                parameters: HashMap::new(),
                show_responses: VecDeque::new(),
                show_calls: 0,
                created: Vec::new(),
                push_calls: 0,
                create_calls: 0,
                fail_push: false,
                appear_on_push: None,
                sibling_on_push: false,
                create_mode: CreateMode::Ok,
            }),
            parked: AtomicBool::new(false),
            release: Arc::new(tokio::sync::watch::channel(false).0),
        })
    }

    fn set_reachable(&self, reachable: bool) {
        self.state.lock().unwrap().reachable = reachable;
    }

    fn set_fail_push(&self, fail: bool) {
        self.state.lock().unwrap().fail_push = fail;
    }

    fn set_parameters_text(&self, name: &str, text: Option<&str>) {
        let mut state = self.state.lock().unwrap();
        if let Some(text) = text {
            state.parameters.insert(bare(name), text.to_string());
        } else {
            state.parameters.remove(&bare(name));
        }
    }

    fn set_show_responses(&self, responses: Vec<(String, String)>) {
        let mut state = self.state.lock().unwrap();
        state.show_responses = responses.into();
        state.show_calls = 0;
    }

    fn show_calls(&self) -> usize {
        self.state.lock().unwrap().show_calls
    }

    fn set_appear_on_push(&self, name: &str, digest: &str) {
        self.state.lock().unwrap().appear_on_push = Some((name.to_string(), digest.to_string()));
    }

    fn set_appear_on_push_with_sibling(&self, name: &str, digest: &str) {
        let mut state = self.state.lock().unwrap();
        state.appear_on_push = Some((name.to_string(), digest.to_string()));
        state.sibling_on_push = true;
    }

    fn add_tag(&self, name: &str) {
        self.state.lock().unwrap().tags.push(OllamaModel {
            name: name.to_string(),
            size: 1,
            digest: None,
        });
    }

    fn set_create_mode(&self, mode: CreateMode) {
        let park = mode == CreateMode::Park;
        self.state.lock().unwrap().create_mode = mode;
        if !park {
            self.release.send_replace(true);
        }
    }

    fn seed_blob(&self, bytes: &[u8]) {
        self.state.lock().unwrap().blobs.insert(blob_digest(bytes));
    }

    /// A live model whose modelfile names `from_bytes` weights.
    fn seed_model(&self, name: &str, from_bytes: &[u8]) {
        self.seed_model_with_parameters(name, from_bytes, &test_defaults());
    }

    fn seed_model_with_parameters(
        &self,
        name: &str,
        from_bytes: &[u8],
        parameters: &Map<String, Value>,
    ) {
        let mut state = self.state.lock().unwrap();
        let tag = full_tag(name);
        if !state.tags.iter().any(|model| model.name == tag) {
            state.tags.push(OllamaModel {
                name: tag,
                size: from_bytes.len() as u64,
                digest: None,
            });
        }
        let mut effective = test_defaults();
        effective.extend(parameters.clone());
        state.modelfiles.insert(
            bare(name),
            modelfile_for(&blob_digest(from_bytes), &effective),
        );
        state.parameters.insert(
            bare(name),
            effective
                .iter()
                .map(|(key, value)| format!("{key} {value}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        state.blobs.insert(blob_digest(from_bytes));
    }

    fn is_parked(&self) -> bool {
        self.parked.load(Ordering::SeqCst)
    }

    fn release_create(&self) {
        self.release.send_replace(true);
    }

    fn create_calls(&self) -> usize {
        self.state.lock().unwrap().create_calls
    }

    fn push_calls(&self) -> usize {
        self.state.lock().unwrap().push_calls
    }

    fn created(&self) -> Vec<CreateCall> {
        self.state.lock().unwrap().created.clone()
    }

    fn tag_names(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .tags
            .iter()
            .map(|model| model.name.clone())
            .collect()
    }

    async fn wait_parked(&self) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !self.is_parked() {
            assert!(Instant::now() < deadline, "create never parked");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

impl OllamaApi for FakeOllama {
    fn tags(&self) -> BoxFut<'_, Result<Vec<OllamaModel>, OllamaError>> {
        let state = self.state.lock().unwrap();
        if !state.reachable {
            return Box::pin(async { Err(OllamaError::Unreachable) });
        }
        let tags = state.tags.clone();
        Box::pin(async move { Ok(tags) })
    }

    fn ps(&self) -> BoxFut<'_, Result<Vec<Loaded>, OllamaError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn reachable(&self) -> BoxFut<'_, bool> {
        let reachable = self.state.lock().unwrap().reachable;
        Box::pin(async move { reachable })
    }

    fn delete(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        let tag = full_tag(name);
        let mut state = self.state.lock().unwrap();
        state.tags.retain(|model| model.name != tag);
        state.modelfiles.remove(&bare(name));
        Box::pin(async { Ok(()) })
    }

    fn unload(&self, _name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        Box::pin(async { Ok(()) })
    }

    fn load(&self, _name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        Box::pin(async { Ok(()) })
    }

    fn has_blob(&self, digest: &str) -> BoxFut<'_, Result<bool, OllamaError>> {
        let state = self.state.lock().unwrap();
        if !state.reachable {
            return Box::pin(async { Err(OllamaError::Unreachable) });
        }
        let present = state.blobs.contains(digest);
        Box::pin(async move { Ok(present) })
    }

    fn push_blob<'a>(
        &'a self,
        digest: &'a str,
        mut file: std::fs::File,
        progress: Arc<dyn Fn(u64) + Send + Sync>,
        cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> BoxFut<'a, Result<(), OllamaError>> {
        // The fake reads the (small, synthetic) file synchronously, in the
        // 4 MiB chunks the real client streams, honouring the same callbacks.
        let outcome = {
            let mut state = self.state.lock().unwrap();
            state.push_calls += 1;
            if !state.reachable {
                Err(OllamaError::Unreachable)
            } else if state.fail_push {
                Err(OllamaError::Status(500))
            } else if cancelled() {
                Err(OllamaError::Unreachable)
            } else {
                let mut bytes = Vec::new();
                match std::io::Read::read_to_end(&mut file, &mut bytes) {
                    Ok(_) => {
                        let mut sent = 0u64;
                        for chunk in bytes.chunks(4 * 1024 * 1024) {
                            if cancelled() {
                                break;
                            }
                            sent += chunk.len() as u64;
                            progress(sent);
                        }
                        if cancelled() {
                            Err(OllamaError::Unreachable)
                        } else {
                            state.blobs.insert(digest.to_string());
                            if let Some((name, digest)) = state.appear_on_push.take() {
                                let tag = full_tag(&name);
                                state.tags.push(OllamaModel {
                                    name: tag,
                                    size: 1,
                                    digest: None,
                                });
                                state.modelfiles.insert(
                                    bare(&name),
                                    format!("FROM /models/blobs/{}\n", digest.replace(':', "-")),
                                );
                                state.parameters.insert(
                                    bare(&name),
                                    test_defaults()
                                        .iter()
                                        .map(|(key, value)| format!("{key} {value}"))
                                        .collect::<Vec<_>>()
                                        .join("\n"),
                                );
                                if std::mem::take(&mut state.sibling_on_push) {
                                    state.tags.push(OllamaModel {
                                        name: format!("{}:7b", bare(&name)),
                                        size: 1,
                                        digest: None,
                                    });
                                }
                            }
                            Ok(())
                        }
                    }
                    Err(_) => Err(OllamaError::Invalid),
                }
            }
        };
        Box::pin(async move { outcome })
    }

    fn create(
        &self,
        name: &str,
        files: &[(String, String)],
        parameters: &Map<String, Value>,
    ) -> BoxFut<'_, Result<(), OllamaError>> {
        let name = name.to_string();
        let files: Vec<(String, String)> = files.to_vec();
        let parameters = parameters.clone();
        let release = self.release.clone();
        let fake = self;
        Box::pin(async move {
            let mode = {
                let mut state = fake.state.lock().unwrap();
                state.create_calls += 1;
                state.create_mode.clone()
            };
            if mode == CreateMode::Park {
                fake.parked.store(true, Ordering::SeqCst);
                let mut rx = release.subscribe();
                let _ = rx.wait_for(|released| *released).await;
                fake.parked.store(false, Ordering::SeqCst);
            }
            if !fake.state.lock().unwrap().reachable {
                return Err(OllamaError::Unreachable);
            }
            // The model exists on the host from here on, whatever the answer.
            {
                let mut state = fake.state.lock().unwrap();
                let tag = full_tag(&name);
                if !state.tags.iter().any(|model| model.name == tag) {
                    state.tags.push(OllamaModel {
                        name: tag,
                        size: 0,
                        digest: None,
                    });
                }
                let from = files
                    .first()
                    .map(|(_, digest)| digest.clone())
                    .unwrap_or_default();
                state
                    .modelfiles
                    .insert(bare(&name), modelfile_for(&from, &parameters));
                state.parameters.insert(
                    bare(&name),
                    parameters
                        .iter()
                        .map(|(key, value)| format!("{key} {value}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                state.created.push(CreateCall {
                    name: name.clone(),
                    files,
                    parameters,
                });
            }
            match mode {
                CreateMode::FailAfterCreating => Err(OllamaError::Unreachable),
                _ => Ok(()),
            }
        })
    }

    fn show_evidence(&self, name: &str) -> BoxFut<'_, Result<(String, String), OllamaError>> {
        let mut state = self.state.lock().unwrap();
        state.show_calls += 1;
        if !state.reachable {
            return Box::pin(async { Err(OllamaError::Unreachable) });
        }
        let evidence = if let Some(evidence) = state.show_responses.pop_front() {
            Some(evidence)
        } else {
            state.modelfiles.get(&bare(name)).and_then(|modelfile| {
                state
                    .parameters
                    .get(&bare(name))
                    .map(|parameters| (modelfile.clone(), parameters.clone()))
            })
        };
        match evidence {
            Some(evidence) => Box::pin(async move { Ok(evidence) }),
            None => Box::pin(async { Err(OllamaError::Invalid) }),
        }
    }
}

// ── MiniHub: one in-memory repo for manager-level tests ─────────────────────

struct MiniHub {
    files: Vec<(String, Vec<u8>)>,
}

impl MiniHub {
    fn new(files: Vec<(&str, &[u8])>) -> Self {
        Self {
            files: files
                .into_iter()
                .map(|(name, bytes)| (name.to_string(), bytes.to_vec()))
                .collect(),
        }
    }

    fn find(&self, file: &str) -> Option<&Vec<u8>> {
        self.files
            .iter()
            .find(|(name, _)| name == file)
            .map(|(_, bytes)| bytes)
    }
}

impl HubApi for MiniHub {
    fn list(&self, _repo_id: &str, _token: Option<&str>) -> BoxFut<'_, Result<Listing, HubError>> {
        let files = self.files.iter().map(|(name, _)| name.clone()).collect();
        Box::pin(async move {
            Ok(Listing {
                revision: "rev1".to_string(),
                files,
            })
        })
    }

    fn head(
        &self,
        _repo_id: &str,
        _revision: &str,
        file: &str,
        _token: Option<&str>,
    ) -> BoxFut<'_, Result<Head, HubError>> {
        match self.find(file) {
            Some(bytes) => {
                let head = Head {
                    length: Some(bytes.len() as u64),
                    accepts_ranges: true,
                    etag: Some(sha256_hex(bytes)),
                };
                Box::pin(async move { Ok(head) })
            }
            None => Box::pin(async { Err(HubError::NotFound) }),
        }
    }

    fn get(
        &self,
        _repo_id: &str,
        _revision: &str,
        file: &str,
        range: Option<(u64, u64)>,
        _token: Option<&str>,
    ) -> BoxFut<'_, Result<HubBody, HubError>> {
        match self.find(file) {
            Some(bytes) => {
                let slice: Vec<u8> = match range {
                    Some((first, last)) => {
                        bytes[first as usize..=(last as usize).min(bytes.len() - 1)].to_vec()
                    }
                    None => bytes.clone(),
                };
                let body = HubBody {
                    length: Some(slice.len() as u64),
                    etag: Some(sha256_hex(bytes)),
                    stream: Box::pin(stream::iter(vec![Ok(axum::body::Bytes::copy_from_slice(
                        &slice,
                    ))])),
                };
                Box::pin(async move { Ok(body) })
            }
            None => Box::pin(async { Err(HubError::NotFound) }),
        }
    }
}

// ── Harness ──────────────────────────────────────────────────────────────────

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("nexus-task11-{label}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("temp root");
        Self { path }
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn job_handle(repo_id: &str) -> JobHandle {
    JobHandle::new(
        format!("test-job-{}", COUNTER.fetch_add(1, Ordering::SeqCst)),
        repo_id.to_string(),
        Map::new(),
    )
}

struct Harness {
    _root: TempRoot,
    store: Arc<Store>,
    paths: CookbookPaths,
    fake: Arc<FakeOllama>,
    registrar: Arc<Registrar>,
}

impl Harness {
    fn new(label: &str) -> Self {
        let root = TempRoot::new(label);
        let paths = CookbookPaths::new(root.path.join("state")).expect("paths");
        let store = Arc::new(Store::open(paths.clone()).expect("store"));
        let fake = FakeOllama::new();
        let registrar = Arc::new(Registrar::new(store.clone(), fake.clone()));
        Self {
            _root: root,
            store,
            paths,
            fake,
            registrar,
        }
    }

    fn write_file(&self, repo_id: &str, relative: &str, bytes: &[u8]) -> PathBuf {
        let dir = self.paths.repo_dir(repo_id).expect("repo dir");
        let path = dir.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).expect("parent");
        std::fs::write(&path, bytes).expect("write file");
        path
    }

    async fn seed_registry(&self, entries: Value) {
        let Value::Object(map) = entries else {
            panic!("registry seed must be an object");
        };
        self.store
            .update_registry(|registry| {
                for (key, value) in map {
                    registry.0.insert(key, value);
                }
            })
            .await
            .expect("seed registry");
    }

    async fn registry(&self) -> serde_json::Map<String, Value> {
        self.store.registry().await.0
    }

    fn manager(&self, hub: Arc<MiniHub>) -> Arc<DownloadManager> {
        let cfg = DownloadConfig {
            shutdown_timeout: Duration::from_millis(600),
            free_space: Arc::new(|_| u64::MAX),
            ..DownloadConfig::default()
        };
        Arc::new(DownloadManager::new(
            self.store.clone(),
            hub,
            self.fake.clone(),
            self.registrar.clone(),
            cfg,
        ))
    }

    fn context(&self, manager: Arc<DownloadManager>) -> CookbookContext {
        let profile: System = serde_json::from_str(PROFILE).expect("profile parses");
        CookbookContext {
            store: self.store.clone(),
            hardware: Arc::new(HardwareCache::new(
                Arc::new(FixedProbe(profile)),
                CACHE_TTL,
                PROBE_TIMEOUT,
                Arc::new(Instant::now),
            )),
            ollama: self.fake.clone(),
            catalog_loaded: true,
            hf_token: None,
            downloads: manager,
            registrar: self.registrar.clone(),
        }
    }

    async fn router(&self, manager: Arc<DownloadManager>) -> Router {
        cookbook_router(self.context(manager), &Secret::new(SERVICE_KEY))
    }
}

async fn post(router: &Router, path: &str, body: &str) -> (StatusCode, String) {
    let request = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-nexus-service-key", SERVICE_KEY)
        .body(Body::from(body.as_bytes().to_vec()))
        .expect("request");
    let response = router.clone().oneshot(request).await.expect("router");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8(bytes.to_vec()).expect("utf-8"))
}

async fn wait_terminal(manager: &DownloadManager, job_id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(view) = manager.status(job_id) {
            if matches!(
                view["status"].as_str(),
                Some("done" | "error" | "cancelled")
            ) {
                return view;
            }
        }
        assert!(Instant::now() < deadline, "job {job_id} never terminated");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ── Names ────────────────────────────────────────────────────────────────────

#[test]
fn name_matches_python_for_known_cases() {
    assert_eq!(
        ollama_name(
            "Qwen/Qwen2.5-0.5B-Instruct-GGUF",
            "qwen2.5-0.5b-instruct-q4_0.gguf"
        ),
        "cb-qwen2.5-0.5b-instruct-q4-0"
    );
    assert_eq!(
        ollama_name(
            "bartowski/arcee-ai_Trinity-Nano-Preview-GGUF",
            "Arcee-Trinity-Nano-Preview-Q4_K_M.gguf"
        ),
        "cb-arcee-ai_trinity-nano-preview-q4-k-m"
    );
    // No quantization marker: the bare repo name only.
    assert_eq!(
        ollama_name("org/plain-model", "weights.gguf"),
        "cb-plain-model"
    );
    // bf16 counts as a quantization marker, underscores become dashes.
    assert_eq!(
        ollama_name("org/model-gguf", "model-bf16.gguf"),
        "cb-model-bf16"
    );
}

#[test]
fn suffixed_name_is_at_most_60_chars() {
    let base = format!("cb-{}", "a".repeat(70));
    let digest = "sha256:abcdef1234567890";
    let name = suffixed_name(&base, digest);
    assert!(name.len() <= 60, "{name} is {} chars", name.len());
    assert!(name.ends_with("-abcdef"), "{name}");
    assert!(name.starts_with("cb-aaa"), "{name}");
    // A short base is suffixed without truncation.
    assert_eq!(suffixed_name("cb-x", digest), "cb-x-abcdef");
}

// ── Manager-level auto-registration ──────────────────────────────────────────

#[tokio::test]
async fn auto_register_after_download_marks_job_done_with_ollama_name() {
    let h = Harness::new("auto-done");
    let content = b"synthetic weights one";
    let hub = Arc::new(MiniHub::new(vec![("model-q4_0.gguf", content.as_slice())]));
    let manager = h.manager(hub);
    let id = manager.start("org/model-GGUF", None, None).await.unwrap();
    let view = wait_terminal(&manager, &id).await;
    assert_eq!(view["status"], "done", "{view}");
    assert_eq!(view["ollama_name"], "cb-model-q4-0", "{view}");
    let registry = h.registry().await;
    let entry = &registry["cb-model-q4-0"];
    assert_eq!(entry["local_sha256"], blob_digest(content), "{registry:?}");
    assert_eq!(h.fake.create_calls(), 1);
    manager.shutdown().await;
}

#[tokio::test]
async fn auto_register_after_segmented_download_sets_ollama_name() {
    let h = Harness::new("auto-segmented");
    let content: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
    let hub = Arc::new(MiniHub::new(vec![("model-q4_0.gguf", content.as_slice())]));
    let cfg = DownloadConfig {
        shutdown_timeout: Duration::from_millis(600),
        free_space: Arc::new(|_| u64::MAX),
        segment_threshold: 1024,
        ..DownloadConfig::default()
    };
    let manager = Arc::new(DownloadManager::new(
        h.store.clone(),
        hub,
        h.fake.clone(),
        h.registrar.clone(),
        cfg,
    ));
    let id = manager.start("org/model-GGUF", None, None).await.unwrap();
    let view = wait_terminal(&manager, &id).await;
    assert_eq!(view["status"], "done", "{view}");
    assert_eq!(view["ollama_name"], "cb-model-q4-0", "{view}");
    manager.shutdown().await;
}

#[tokio::test]
async fn ollama_offline_leaves_download_done_with_retry_note() {
    let h = Harness::new("auto-offline");
    h.fake.set_reachable(false);
    let hub = Arc::new(MiniHub::new(vec![(
        "model-q4_0.gguf",
        b"weights".as_slice(),
    )]));
    let manager = h.manager(hub);
    let id = manager.start("org/model-GGUF", None, None).await.unwrap();
    let view = wait_terminal(&manager, &id).await;
    assert_eq!(view["status"], "done", "{view}");
    let note = view["run_note"].as_str().expect("run_note");
    assert!(note.contains("Ollama offline"), "{note}");
    assert!(h.registry().await.is_empty());
    manager.shutdown().await;
}

// ── Direct registration ──────────────────────────────────────────────────────

#[tokio::test]
async fn existing_blob_is_not_reuploaded() {
    let h = Harness::new("blob-exists");
    let content = b"already on the host";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake.seed_blob(content);
    let job = job_handle("org/model");
    let name = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &job)
        .await
        .expect("register");
    assert_eq!(name, "cb-model-q4-0");
    assert_eq!(h.fake.push_calls(), 0);
    assert_eq!(h.fake.create_calls(), 1);
}

#[cfg(windows)]
#[tokio::test]
async fn register_waits_out_a_transient_writer_on_the_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let h = Harness::new("busy-writer");
    let file = h.write_file("org/model", "model-q4_0.gguf", b"freshly written");
    // A scanner or leftover writer: write access, shares everything.
    let busy = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(7)
        .open(&file)
        .expect("busy handle");
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        drop(busy);
    });
    let job = job_handle("org/model");
    let name = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &job)
        .await
        .expect("register after the writer closes");
    assert_eq!(name, "cb-model-q4-0");
}

#[tokio::test]
async fn partial_upload_failure_changes_nothing() {
    let h = Harness::new("push-fails");
    let file = h.write_file("org/model", "model-q4_0.gguf", b"some weights");
    h.fake.set_fail_push(true);
    let job = job_handle("org/model");
    let result = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &job)
        .await;
    assert!(
        matches!(result, Err(RegisterError::Failed(_))),
        "{result:?}"
    );
    assert_eq!(h.fake.create_calls(), 0);
    assert!(h.registry().await.is_empty());
    assert!(h.fake.tag_names().is_empty());
}

#[tokio::test]
async fn cancel_during_hash_stops_without_registry_write() {
    let h = Harness::new("cancel-hash");
    let file = h.write_file("org/model", "model-q4_0.gguf", b"some weights");
    let job = job_handle("org/model");
    job.cancel();
    let result = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &job)
        .await;
    assert_eq!(result, Err(RegisterError::Cancelled));
    assert_eq!(h.fake.push_calls(), 0);
    assert_eq!(h.fake.create_calls(), 0);
    assert!(h.registry().await.is_empty());
}

#[tokio::test]
async fn registry_has_local_sha256_after_register() {
    let h = Harness::new("local-sha");
    let content = b"fresh synthetic weights";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    let job = job_handle("org/model");
    let name = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &job)
        .await
        .expect("register");
    let registry = h.registry().await;
    let entry = &registry[&name];
    assert_eq!(entry["repo_id"], "org/model");
    assert_eq!(entry["gguf"], "model-q4_0.gguf");
    assert_eq!(entry["size_bytes"], content.len() as u64);
    assert_eq!(entry["blob_digest"], blob_digest(content));
    assert_eq!(entry["local_sha256"], blob_digest(content));
    // The create carried the file map and the merged default parameters.
    let created = h.fake.created();
    assert_eq!(created.len(), 1);
    assert_eq!(
        created[0].files,
        vec![("model-q4_0.gguf".to_string(), blob_digest(content))]
    );
    assert_eq!(created[0].parameters["temperature"], json!(0.6));
}

#[tokio::test]
async fn same_digest_reuses_registration_and_options() {
    let h = Harness::new("reuse");
    let content = b"the same verified bytes";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake.seed_model_with_parameters(
        "cb-model-q4-0",
        content,
        &Map::from_iter([("temperature".into(), json!(0.1))]),
    );
    h.seed_registry(json!({
        "cb-model-q4-0": {
            "repo_id": "org/model",
            "gguf": "model-q4_0.gguf",
            "size_bytes": content.len(),
            "blob_digest": blob_digest(content),
            "local_sha256": blob_digest(content),
            "config": {"backend": "ollama", "port": 8000, "options": {"temperature": 0.1}}
        }
    }))
    .await;
    let job = job_handle("org/model");
    let name = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &job)
        .await
        .expect("register");
    assert_eq!(name, "cb-model-q4-0");
    assert_eq!(h.fake.create_calls(), 0);
    assert_eq!(h.fake.push_calls(), 0);
    let registry = h.registry().await;
    assert_eq!(
        registry["cb-model-q4-0"]["config"]["options"]["temperature"],
        json!(0.1),
        "stored options are kept verbatim"
    );
}

#[tokio::test]
async fn same_bytes_with_different_live_options_are_a_collision() {
    let h = Harness::new("same-bytes-options");
    let content = b"same verified bytes, different options";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake.seed_model_with_parameters(
        "cb-model-q4-0",
        content,
        &Map::from_iter([("temperature".into(), json!(0.1))]),
    );
    h.seed_registry(json!({
        "cb-model-q4-0": {
            "repo_id": "org/model",
            "gguf": "model-q4_0.gguf",
            "local_sha256": blob_digest(content),
            "config": {"options": {"temperature": 0.6}}
        }
    }))
    .await;

    let result = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;

    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(h.fake.create_calls(), 0);
    assert_eq!(
        h.registry().await["cb-model-q4-0"]["config"]["options"]["temperature"],
        json!(0.6)
    );
}

#[tokio::test]
async fn missing_live_option_evidence_is_a_collision() {
    let h = Harness::new("missing-live-options");
    let content = b"same bytes without option proof";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake.seed_model("cb-model-q4-0", content);
    h.fake.set_parameters_text("cb-model-q4-0", None);
    let result = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;
    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(h.fake.create_calls(), 0);
}

#[tokio::test]
async fn unknown_live_option_is_a_collision() {
    let h = Harness::new("unknown-live-option");
    let content = b"unknown option evidence";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake.seed_model("cb-model-q4-0", content);
    h.fake
        .set_parameters_text("cb-model-q4-0", Some("temperature 0.6\nfuture_option 1\n"));
    let result = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;
    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(h.fake.create_calls(), 0);
}

#[tokio::test]
async fn registration_refuses_multi_link_weights_before_upload() {
    let h = Harness::new("multi-link-file");
    let content = b"weights must have one managed path";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    let alias = file.with_file_name("outside-alias.gguf");
    std::fs::hard_link(&file, &alias).expect("create synthetic hard link");

    let result = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;

    assert!(
        matches!(result, Err(RegisterError::Failed(_))),
        "{result:?}"
    );
    assert_eq!(h.fake.push_calls(), 0);
    assert_eq!(h.fake.create_calls(), 0);
}

#[tokio::test]
async fn late_target_appearance_after_upload_is_not_overwritten() {
    let h = Harness::new("late-target");
    let content = b"late target race";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake
        .set_appear_on_push("cb-model-q4-0", &blob_digest(b"other bytes"));
    let result = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;
    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(h.fake.create_calls(), 0);
    assert!(h.registry().await.is_empty());
}

#[tokio::test]
async fn late_sibling_appearance_after_upload_is_not_retargeted() {
    let h = Harness::new("late-sibling");
    let file = h.write_file("org/model", "model-q4_0.gguf", b"late sibling race");
    h.fake
        .set_appear_on_push("cb-model-q4-0:custom", &blob_digest(b"other"));
    let result = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;
    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(h.fake.create_calls(), 0);
}

#[tokio::test]
async fn matching_latest_with_initial_sibling_is_not_adopted() {
    let h = Harness::new("initial-latest-with-sibling");
    let content = b"matching latest with sibling";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake.seed_model("cb-model-q4-0", content);
    h.fake.add_tag("cb-model-q4-0:7b");
    h.seed_registry(json!({
        "cb-model-q4-0": {
            "repo_id": "org/model",
            "gguf": "model-q4_0.gguf",
            "blob_digest": "sha256:older",
            "config": {"options": {"temperature": 0.6}}
        }
    }))
    .await;
    h.store
        .set_active(Some("cb-model-q4-0:latest"))
        .await
        .expect("set active");
    let before = h.registry().await;

    let result = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;

    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(h.fake.create_calls(), 0);
    assert_eq!(h.registry().await, before);
    assert_eq!(
        h.store.active().await.as_deref(),
        Some("cb-model-q4-0:latest")
    );
}

#[tokio::test]
async fn matching_late_latest_with_sibling_is_not_adopted() {
    let h = Harness::new("late-latest-with-sibling");
    let content = b"matching late latest with sibling";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake
        .set_appear_on_push_with_sibling("cb-model-q4-0", &blob_digest(content));

    let result = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;

    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(h.fake.create_calls(), 0);
    assert!(h.registry().await.is_empty());
}

#[tokio::test]
async fn explicit_suffix_with_matching_latest_and_sibling_is_refused() {
    let q = ImportedQwen::new("suffix-latest-with-sibling").await;
    let suffixed = suffixed_name(&q.base, &blob_digest(&q.fresh));
    q.harness.fake.seed_model_with_parameters(
        &suffixed,
        &q.fresh,
        &Map::from_iter([("temperature".into(), json!(0.2))]),
    );
    q.harness.fake.add_tag(&format!("{suffixed}:8b"));
    let before = q.harness.registry().await;

    let result = q
        .harness
        .registrar
        .register(
            q.repo_id(),
            &q.file,
            RegisterMode::Explicit,
            &job_handle(q.repo_id()),
        )
        .await;

    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(q.harness.fake.create_calls(), 0);
    assert_eq!(q.harness.registry().await, before);
    q.assert_original_preserved().await;
}

#[tokio::test]
async fn integral_live_float_options_match_without_accepting_changed_values() {
    let h = Harness::new("integral-float-option");
    let content = b"integral float option evidence";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake.seed_model("cb-model-q4-0", content);
    let parameters_text = |presence_penalty: &str| {
        test_defaults()
            .iter()
            .map(|(key, value)| {
                if key == "presence_penalty" {
                    format!("{key} {presence_penalty}")
                } else {
                    format!("{key} {value}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    h.fake
        .set_parameters_text("cb-model-q4-0", Some(&parameters_text("0")));
    h.seed_registry(json!({
        "cb-model-q4-0": {
            "repo_id": "org/model",
            "gguf": "model-q4_0.gguf",
            "local_sha256": blob_digest(content),
            "config": {"options": {"temperature": 0.6}}
        }
    }))
    .await;

    let result = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;

    assert_eq!(result, Ok("cb-model-q4-0".into()));
    assert_eq!(h.fake.create_calls(), 0);

    h.fake
        .set_parameters_text("cb-model-q4-0", Some(&parameters_text("0.1")));
    let changed = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;
    assert_eq!(changed, Err(RegisterError::Collision));
    assert_eq!(h.fake.create_calls(), 0);
}

#[tokio::test]
async fn duplicate_live_parameter_is_uncertain_evidence() {
    let h = Harness::new("duplicate-live-parameter");
    let content = b"duplicate parameter evidence";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake.seed_model("cb-model-q4-0", content);
    let mut parameters_text = test_defaults()
        .iter()
        .map(|(key, value)| format!("{key} {value}"))
        .collect::<Vec<_>>()
        .join("\n");
    parameters_text.push_str("\ntemperature 0.6");
    h.fake
        .set_parameters_text("cb-model-q4-0", Some(&parameters_text));

    let result = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;

    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(h.fake.create_calls(), 0);
}

#[tokio::test]
async fn unparseable_live_parameter_is_uncertain_evidence() {
    let h = Harness::new("unparseable-live-parameter");
    let content = b"unparseable parameter evidence";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake.seed_model("cb-model-q4-0", content);
    let parameters_text = test_defaults()
        .iter()
        .map(|(key, value)| {
            if key == "temperature" {
                format!("{key} warm")
            } else {
                format!("{key} {value}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    h.fake
        .set_parameters_text("cb-model-q4-0", Some(&parameters_text));
    h.seed_registry(json!({
        "cb-model-q4-0": {
            "repo_id": "org/model",
            "gguf": "model-q4_0.gguf",
            "local_sha256": blob_digest(content),
            "config": {"options": {"temperature": "warm"}}
        }
    }))
    .await;

    let result = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;

    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(h.fake.create_calls(), 0);
}

#[tokio::test]
async fn adoption_never_combines_weights_and_options_from_two_show_responses() {
    let h = Harness::new("changing-show-response");
    let content = b"show evidence must be atomic";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake.seed_model("cb-model-q4-0", content);
    let matching_modelfile = modelfile_for(&blob_digest(content), &test_defaults());
    let different_modelfile = modelfile_for("sha256:different", &test_defaults());
    let matching_parameters = test_defaults()
        .iter()
        .map(|(key, value)| format!("{key} {value}"))
        .collect::<Vec<_>>()
        .join("\n");
    h.fake.set_show_responses(vec![
        (matching_modelfile, "temperature 0.1".into()),
        (different_modelfile, matching_parameters),
    ]);

    let result = h
        .registrar
        .register(
            "org/model",
            &file,
            RegisterMode::Auto,
            &job_handle("org/model"),
        )
        .await;

    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(h.fake.show_calls(), 1);
    assert_eq!(h.fake.create_calls(), 0);
}

/// The imported-Qwen shape from the controller notes: a live model and a
/// registry entry for older bytes, no `local_sha256`, a saved option and an
/// active selection. Fresh verified bytes must never overwrite any of it.
struct ImportedQwen {
    harness: Harness,
    file: PathBuf,
    older: Vec<u8>,
    fresh: Vec<u8>,
    base: String,
}

impl ImportedQwen {
    async fn new(label: &str) -> Self {
        let harness = Harness::new(label);
        let older = b"older imported qwen weights".to_vec();
        let fresh = b"fresh verified qwen weights".to_vec();
        let repo_id = "Qwen/Qwen2.5-0.5B-Instruct-GGUF";
        let file = harness.write_file(repo_id, "qwen2.5-0.5b-instruct-q4_0.gguf", &fresh);
        let base = "cb-qwen2.5-0.5b-instruct-q4-0".to_string();
        harness.fake.seed_model(&base, &older);
        harness
            .seed_registry(json!({
                base.clone(): {
                    "repo_id": repo_id,
                    "gguf": "qwen2.5-0.5b-instruct-q4_0.gguf",
                    "size_bytes": older.len(),
                    "blob_digest": blob_digest(&older),
                    "config": {"backend": "ollama", "port": 8000, "options": {"temperature": 0.2}}
                }
            }))
            .await;
        harness
            .store
            .set_active(Some(&format!("{base}:latest")))
            .await
            .expect("set active");
        Self {
            harness,
            file,
            older,
            fresh,
            base,
        }
    }

    fn repo_id(&self) -> &'static str {
        "Qwen/Qwen2.5-0.5B-Instruct-GGUF"
    }

    async fn assert_original_preserved(&self) {
        let registry = self.harness.registry().await;
        let entry = &registry[&self.base];
        assert_eq!(entry["blob_digest"], blob_digest(&self.older));
        assert!(entry.get("local_sha256").is_none(), "{registry:?}");
        assert_eq!(entry["config"]["options"]["temperature"], json!(0.2));
        assert_eq!(
            self.harness.store.active().await.as_deref(),
            Some(format!("{}:latest", self.base).as_str())
        );
    }
}

#[tokio::test]
async fn different_digest_same_name_auto_collides() {
    let q = ImportedQwen::new("auto-collides").await;
    let job = job_handle(q.repo_id());
    let result = q
        .harness
        .registrar
        .register(q.repo_id(), &q.file, RegisterMode::Auto, &job)
        .await;
    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(q.harness.fake.create_calls(), 0);
    q.assert_original_preserved().await;
}

#[tokio::test]
async fn explicit_run_with_different_digest_uses_suffix_and_keeps_original_and_active() {
    let q = ImportedQwen::new("explicit-suffix").await;
    let job = job_handle(q.repo_id());
    let name = q
        .harness
        .registrar
        .register(q.repo_id(), &q.file, RegisterMode::Explicit, &job)
        .await
        .expect("explicit register");
    let suffixed = suffixed_name(&q.base, &blob_digest(&q.fresh));
    assert_eq!(name, suffixed);
    // Both registrations live on the host; the original was not overwritten.
    let tags = q.harness.fake.tag_names();
    assert!(tags.contains(&format!("{}:latest", q.base)), "{tags:?}");
    assert!(tags.contains(&format!("{suffixed}:latest")), "{tags:?}");
    q.assert_original_preserved().await;
    // The suffixed entry carries our verified source and the kept options.
    let registry = q.harness.registry().await;
    let entry = &registry[&suffixed];
    assert_eq!(entry["local_sha256"], blob_digest(&q.fresh));
    assert_eq!(entry["config"]["options"]["temperature"], json!(0.2));
    // And its create used those preserved options.
    let created = q.harness.fake.created();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].name, suffixed);
    assert_eq!(created[0].parameters["temperature"], json!(0.2));
}

#[tokio::test]
async fn second_collision_is_refused() {
    let q = ImportedQwen::new("second-collision").await;
    let suffixed = suffixed_name(&q.base, &blob_digest(&q.fresh));
    let third = b"a third, different suffixed weights";
    q.harness.fake.seed_model(&suffixed, third);
    q.harness
        .seed_registry(json!({
            suffixed.clone(): {
                "repo_id": q.repo_id(),
                "gguf": "qwen2.5-0.5b-instruct-q4_0.gguf",
                "size_bytes": third.len(),
                "blob_digest": blob_digest(third),
                "local_sha256": blob_digest(third)
            }
        }))
        .await;
    let job = job_handle(q.repo_id());
    let result = q
        .harness
        .registrar
        .register(q.repo_id(), &q.file, RegisterMode::Explicit, &job)
        .await;
    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(q.harness.fake.create_calls(), 0);
    q.assert_original_preserved().await;
}

#[tokio::test]
async fn explicit_suffix_with_inherited_option_conflict_is_refused() {
    let q = ImportedQwen::new("suffix-options-collision").await;
    let suffixed = suffixed_name(&q.base, &blob_digest(&q.fresh));
    q.harness.fake.seed_model_with_parameters(
        &suffixed,
        &q.fresh,
        &Map::from_iter([("temperature".into(), json!(0.9))]),
    );
    q.harness
        .seed_registry(json!({
            suffixed.clone(): {
                "repo_id": q.repo_id(),
                "gguf": "qwen2.5-0.5b-instruct-q4_0.gguf",
                "local_sha256": blob_digest(&q.fresh),
                "config": {"options": {"temperature": 0.2}}
            }
        }))
        .await;
    let result = q
        .harness
        .registrar
        .register(
            q.repo_id(),
            &q.file,
            RegisterMode::Explicit,
            &job_handle(q.repo_id()),
        )
        .await;
    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(q.harness.fake.create_calls(), 0);
    q.assert_original_preserved().await;
}

#[tokio::test]
async fn repeat_explicit_run_reuses_suffixed_registration() {
    let q = ImportedQwen::new("explicit-repeat").await;
    let first = job_handle(q.repo_id());
    let name = q
        .harness
        .registrar
        .register(q.repo_id(), &q.file, RegisterMode::Explicit, &first)
        .await
        .expect("first explicit");
    assert_eq!(q.harness.fake.create_calls(), 1);
    let second = job_handle(q.repo_id());
    let again = q
        .harness
        .registrar
        .register(q.repo_id(), &q.file, RegisterMode::Explicit, &second)
        .await
        .expect("repeat explicit");
    assert_eq!(again, name);
    assert_eq!(q.harness.fake.create_calls(), 1, "no second create");
    let registry = q.harness.registry().await;
    assert_eq!(
        registry[&name]["config"]["options"]["temperature"],
        json!(0.2)
    );
    q.assert_original_preserved().await;
}

#[tokio::test]
async fn create_timeout_then_retry_reconciles_with_tags_first() {
    let h = Harness::new("create-timeout");
    let content = b"weights whose create answer is lost";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    // The host creates the model but the answer never arrives usable.
    h.fake.set_create_mode(CreateMode::FailAfterCreating);
    let job = job_handle("org/model");
    let first = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &job)
        .await;
    assert!(matches!(first, Err(RegisterError::Failed(_))), "{first:?}");
    assert!(
        h.registry().await.is_empty(),
        "no registry write on failure"
    );
    // The retry reconciles from tags+show instead of creating again.
    h.fake.set_create_mode(CreateMode::Ok);
    let retry = job_handle("org/model");
    let name = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &retry)
        .await
        .expect("retry adopts");
    assert_eq!(name, "cb-model-q4-0");
    assert_eq!(h.fake.create_calls(), 1);
    assert_eq!(h.fake.push_calls(), 1, "the blob was already there");
    let registry = h.registry().await;
    assert_eq!(registry.len(), 1, "entry written once");
    assert_eq!(
        registry["cb-model-q4-0"]["local_sha256"],
        blob_digest(content)
    );
}

#[tokio::test]
async fn registry_write_failure_after_create_is_repaired_on_next_run() {
    let h = Harness::new("repair");
    let content = b"created but never recorded";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    // Ollama has the model from our bytes; the registry has no entry.
    h.fake.seed_model("cb-model-q4-0", content);
    // The first registry write cannot land: the registry path is a directory.
    let registry_path = h.paths.registry_file();
    std::fs::create_dir_all(&registry_path).expect("block registry path");
    let job = job_handle("org/model");
    let first = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &job)
        .await;
    assert!(matches!(first, Err(RegisterError::Failed(_))), "{first:?}");
    assert_eq!(h.fake.create_calls(), 0, "adoption never re-creates");
    // Repair: clear the blockage and run again — adopt, write the entry once.
    std::fs::remove_dir_all(&registry_path).expect("unblock registry path");
    let retry = job_handle("org/model");
    let name = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &retry)
        .await
        .expect("repair adopts");
    assert_eq!(name, "cb-model-q4-0");
    assert_eq!(h.fake.create_calls(), 0);
    let registry = h.registry().await;
    assert_eq!(registry.len(), 1);
    assert_eq!(
        registry["cb-model-q4-0"]["local_sha256"],
        blob_digest(content)
    );
}

#[tokio::test]
async fn adopt_never_by_name_alone_when_show_digest_differs() {
    let h = Harness::new("no-adopt-diff");
    let file = h.write_file("org/model", "model-q4_0.gguf", b"our verified bytes");
    // Same name live, but FROM other bytes and no registry entry at all.
    h.fake.seed_model("cb-model-q4-0", b"somebody else's bytes");
    let job = job_handle("org/model");
    let result = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &job)
        .await;
    assert_eq!(result, Err(RegisterError::Collision));
    assert_eq!(h.fake.create_calls(), 0);
    assert!(h.registry().await.is_empty());
}

#[tokio::test]
async fn show_failure_with_live_name_is_collision_not_adoption() {
    let h = Harness::new("show-fails");
    let file = h.write_file("org/model", "model-q4_0.gguf", b"our verified bytes");
    // The tag exists but /api/show cannot prove its weights.
    h.fake.state.lock().unwrap().tags.push(OllamaModel {
        name: "cb-model-q4-0:latest".to_string(),
        size: 1,
        digest: None,
    });
    let job = job_handle("org/model");
    let result = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &job)
        .await;
    assert_eq!(result, Err(RegisterError::Collision));
    assert!(h.registry().await.is_empty());
}

#[tokio::test]
async fn concurrent_runs_for_one_name_serialize() {
    let h = Harness::new("concurrent");
    let content = b"raced synthetic weights";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake.set_create_mode(CreateMode::Park);
    let job1 = job_handle("org/model");
    let registrar1 = h.registrar.clone();
    let file1 = file.clone();
    let first = tokio::spawn(async move {
        registrar1
            .register("org/model", &file1, RegisterMode::Explicit, &job1)
            .await
    });
    h.fake.wait_parked().await;
    let job2 = job_handle("org/model");
    let registrar2 = h.registrar.clone();
    let second = tokio::spawn(async move {
        registrar2
            .register("org/model", &file, RegisterMode::Explicit, &job2)
            .await
    });
    // Give the second run every chance to (wrongly) create as well.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(h.fake.create_calls(), 1, "runs for one name serialize");
    h.fake.release_create();
    let first_name = first.await.expect("first run").expect("first registers");
    let second_name = second.await.expect("second run").expect("second registers");
    assert_eq!(first_name, "cb-model-q4-0");
    assert_eq!(second_name, "cb-model-q4-0");
    assert_eq!(h.fake.create_calls(), 1, "the second run reuses");
}

// ── Sibling tags and same-name repos (controller notes) ──────────────────────

#[tokio::test]
async fn sibling_only_nondefault_tag_collides_instead_of_adding_latest() {
    let h = Harness::new("sibling-only");
    let content = b"our sibling-test weights";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    // Only cb-model-q4-0:7b is live: the short name resolves uniquely to it,
    // so adding :latest would silently retarget legacy selections.
    h.fake.seed_model("cb-model-q4-0:7b", b"the 7b weights");
    let job = job_handle("org/model");
    let auto = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &job)
        .await;
    assert_eq!(auto, Err(RegisterError::Collision));
    assert!(
        !h.fake
            .tag_names()
            .contains(&"cb-model-q4-0:latest".to_string())
    );
    let explicit_job = job_handle("org/model");
    let name = h
        .registrar
        .register("org/model", &file, RegisterMode::Explicit, &explicit_job)
        .await
        .expect("explicit uses the suffix");
    assert_eq!(name, suffixed_name("cb-model-q4-0", &blob_digest(content)));
    let tags = h.fake.tag_names();
    assert!(tags.contains(&"cb-model-q4-0:7b".to_string()), "{tags:?}");
    assert!(
        !tags.contains(&"cb-model-q4-0:latest".to_string()),
        "{tags:?}"
    );
}

#[tokio::test]
async fn multiple_siblings_block_the_base_name() {
    let h = Harness::new("siblings");
    let content = b"our multi-sibling weights";
    let file = h.write_file("org/model", "model-q4_0.gguf", content);
    h.fake.seed_model("cb-model-q4-0:7b", b"seven bee");
    h.fake.seed_model("cb-model-q4-0:latest", b"other latest");
    let job = job_handle("org/model");
    let auto = h
        .registrar
        .register("org/model", &file, RegisterMode::Auto, &job)
        .await;
    assert_eq!(auto, Err(RegisterError::Collision));
    let explicit_job = job_handle("org/model");
    let name = h
        .registrar
        .register("org/model", &file, RegisterMode::Explicit, &explicit_job)
        .await
        .expect("explicit uses the suffix");
    assert_eq!(name, suffixed_name("cb-model-q4-0", &blob_digest(content)));
    let tags = h.fake.tag_names();
    assert!(tags.contains(&"cb-model-q4-0:7b".to_string()), "{tags:?}");
    assert!(
        tags.contains(&"cb-model-q4-0:latest".to_string()),
        "{tags:?}"
    );
}

#[tokio::test]
async fn two_repos_with_the_same_base_name_collide() {
    let h = Harness::new("two-repos");
    let first_file = h.write_file("alice/model", "model-q4_0.gguf", b"alice weights");
    let second_file = h.write_file("bob/model", "model-q4_0.gguf", b"bob weights differ");
    let job = job_handle("alice/model");
    let name = h
        .registrar
        .register("alice/model", &first_file, RegisterMode::Auto, &job)
        .await
        .expect("first registers");
    assert_eq!(name, "cb-model-q4-0");
    let job2 = job_handle("bob/model");
    let second = h
        .registrar
        .register("bob/model", &second_file, RegisterMode::Auto, &job2)
        .await;
    assert_eq!(second, Err(RegisterError::Collision));
    let registry = h.registry().await;
    assert_eq!(registry["cb-model-q4-0"]["repo_id"], "alice/model");
    let job3 = job_handle("bob/model");
    let suffixed = h
        .registrar
        .register("bob/model", &second_file, RegisterMode::Explicit, &job3)
        .await
        .expect("explicit suffixes");
    assert_eq!(
        suffixed,
        suffixed_name("cb-model-q4-0", &blob_digest(b"bob weights differ"))
    );
    let registry = h.registry().await;
    assert_eq!(
        registry["cb-model-q4-0"]["repo_id"], "alice/model",
        "first untouched"
    );
    assert_eq!(registry[&suffixed]["repo_id"], "bob/model");
}

#[tokio::test]
async fn identical_bytes_from_two_repos_reuse_one_registration() {
    let h = Harness::new("two-repos-same");
    let content = b"identical bytes in both repos";
    let first_file = h.write_file("alice/model", "model-q4_0.gguf", content);
    let second_file = h.write_file("bob/model", "model-q4_0.gguf", content);
    let job = job_handle("alice/model");
    h.registrar
        .register("alice/model", &first_file, RegisterMode::Auto, &job)
        .await
        .expect("first registers");
    let job2 = job_handle("bob/model");
    let name = h
        .registrar
        .register("bob/model", &second_file, RegisterMode::Auto, &job2)
        .await
        .expect("same bytes reuse");
    assert_eq!(name, "cb-model-q4-0");
    assert_eq!(h.fake.create_calls(), 1);
}

// ── POST /serve (explicit Run over the router) ───────────────────────────────

#[tokio::test]
async fn serve_route_ollama_unreachable_is_502() {
    let h = Harness::new("route-502");
    h.fake.set_reachable(false);
    let manager = h.manager(Arc::new(MiniHub::new(vec![])));
    let router = h.router(manager.clone()).await;
    let (status, body) = post(&router, "/serve", r#"{"repo_id":"org/model"}"#).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    let value: Value = serde_json::from_str(&body).expect("json");
    assert!(
        value["detail"]
            .as_str()
            .expect("detail")
            .contains("Ollama not reachable at"),
        "{body}"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn serve_route_runs_largest_gguf_and_finishes_done() {
    let h = Harness::new("route-largest");
    h.write_file("org/model", "small-q8_0.gguf", b"tiny");
    h.write_file("org/model", "model-q4_0.gguf", b"the largest weights here");
    let manager = h.manager(Arc::new(MiniHub::new(vec![])));
    let router = h.router(manager.clone()).await;
    let (status, body) = post(&router, "/serve", r#"{"repo_id":"org/model"}"#).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let value: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(value["ok"], true);
    let job_id = value["job_id"].as_str().expect("job_id").to_string();
    let suffix = job_id.strip_prefix("cookbook-run-").expect("run prefix");
    assert_eq!(suffix.len(), 8);
    assert!(suffix.bytes().all(|b| b.is_ascii_hexdigit()));
    let view = wait_terminal(&manager, &job_id).await;
    assert_eq!(view["status"], "done", "{view}");
    assert_eq!(view["kind"], "serve");
    assert_eq!(view["path"], "cb-model-q4-0", "{view}");
    let registry = h.registry().await;
    assert_eq!(registry["cb-model-q4-0"]["gguf"], "model-q4_0.gguf");
    manager.shutdown().await;
}

#[tokio::test]
async fn serve_route_filename_selects_the_requested_file() {
    let h = Harness::new("route-filename");
    h.write_file("org/model", "small-q8_0.gguf", b"tiny");
    h.write_file("org/model", "model-q4_0.gguf", b"the largest weights here");
    let manager = h.manager(Arc::new(MiniHub::new(vec![])));
    let router = h.router(manager.clone()).await;
    let (status, body) = post(
        &router,
        "/serve",
        r#"{"repo_id":"org/model","filename":"small-q8_0.gguf"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let value: Value = serde_json::from_str(&body).expect("json");
    let job_id = value["job_id"].as_str().expect("job_id");
    let view = wait_terminal(&manager, job_id).await;
    assert_eq!(view["status"], "done", "{view}");
    assert_eq!(view["path"], "cb-model-q8-0", "{view}");
    manager.shutdown().await;
}

#[tokio::test]
async fn serve_route_no_gguf_job_errors() {
    let h = Harness::new("route-noguf");
    h.write_file("org/model", "notes.txt", b"not a model");
    let manager = h.manager(Arc::new(MiniHub::new(vec![])));
    let router = h.router(manager.clone()).await;
    let (status, body) = post(&router, "/serve", r#"{"repo_id":"org/model"}"#).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let value: Value = serde_json::from_str(&body).expect("json");
    let job_id = value["job_id"].as_str().expect("job_id");
    let view = wait_terminal(&manager, job_id).await;
    assert_eq!(view["status"], "error", "{view}");
    assert!(
        view["error"].as_str().expect("error").contains("no .gguf"),
        "{view}"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn shutdown_during_in_flight_registration_stops_the_worker() {
    let h = Harness::new("route-shutdown");
    h.write_file("org/model", "model-q4_0.gguf", b"parked weights");
    h.fake.set_create_mode(CreateMode::Park);
    let manager = h.manager(Arc::new(MiniHub::new(vec![])));
    let router = h.router(manager.clone()).await;
    let (status, body) = post(&router, "/serve", r#"{"repo_id":"org/model"}"#).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let value: Value = serde_json::from_str(&body).expect("json");
    let job_id = value["job_id"].as_str().expect("job_id").to_string();
    h.fake.wait_parked().await;
    // Shutdown must bound the in-flight registration, not hang on it, and the
    // worker must not outlive the store it was writing to.
    let stopped = tokio::time::timeout(Duration::from_secs(10), manager.shutdown())
        .await
        .expect("shutdown bounded");
    assert!(stopped, "the cancelled worker was confirmed stopped");
    assert!(h.registry().await.is_empty(), "no registry write landed");
    let view = manager.status(&job_id).expect("job still visible");
    assert_eq!(view["status"], "cancelled", "{view}");
    h.fake.release_create();
}
