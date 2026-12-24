// The Cookbook's read routes, exercised against the recorded HTTP cases
// 100-124 (`rust/app-cases/http/*-cookbook-*`) and against the fastapi
// validation answers those recordings do not pin.
//
// The router is built in-process over a temp `Store`, the pinned case-103
// hardware profile and a stub Ollama, so every answer is deterministic: no
// PowerShell, no network, no Ollama, no Docker. Case 102/103 carry a `[..]`
// wildcard where their recording elides `available_ram_gb`; the pinned profile
// says 6.2, and the tests fill the wildcard with exactly that.
//
// The 400/404/405/422 bodies are FastAPI's (Starlette's), not RC3's: a
// `{"detail": ...}` shape, a bare `application/json` content type, and
// `{"detail":[<pydantic error>, ...]}` for validation. The 403 is the service
// key's, answered before any route or body is touched.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tower::ServiceExt;

use nexus_desktop::core::cookbook::fit::System;
use nexus_desktop::core::cookbook::hardware::{
    CACHE_TTL, FixedProbe, HardwareCache, HardwareProbe, PROBE_TIMEOUT,
};
use nexus_desktop::core::cookbook::ollama::{
    HttpOllama, Loaded, OllamaApi, OllamaError, OllamaModel,
};
use nexus_desktop::core::cookbook::paths::CookbookPaths;
use nexus_desktop::core::cookbook::routes::{CookbookContext, cookbook_router};
use nexus_desktop::core::cookbook::state::Store;
use nexus_desktop::core::cookbook::{BoxFut, CookbookDeps, build_cookbook_context};
use nexus_desktop::gateway::config::Secret;

const SERVICE_KEY: &str = "test-service-key-0123456789abcdef01";
const FORBIDDEN: &str =
    r#"{"message":"You are not allowed to do that.","code":"FORBIDDEN","retryable":false}"#;
const PROFILE: &str = include_str!("../../../rust/stage4/profiles/case-103.json");

const CASE_100: &str = include_str!("../../../rust/app-cases/http/100-cookbook-api.body");
const CASE_101: &str =
    include_str!("../../../rust/app-cases/http/101-cookbook-system-signed-out.body");
const CASE_102: &str = include_str!("../../../rust/app-cases/http/102-cookbook-system.body");
const CASE_103: &str = include_str!("../../../rust/app-cases/http/103-cookbook-models.body");
const CASE_104: &str =
    include_str!("../../../rust/app-cases/http/104-cookbook-models-bad-gpu-count.body");
const CASE_105: &str =
    include_str!("../../../rust/app-cases/http/105-cookbook-models-bad-limit.body");
const CASE_106: &str = include_str!("../../../rust/app-cases/http/106-cookbook-cached.body");
const CASE_107: &str = include_str!("../../../rust/app-cases/http/107-cookbook-downloads.body");
const CASE_108: &str =
    include_str!("../../../rust/app-cases/http/108-cookbook-download-status-unknown.body");
const CASE_109: &str =
    include_str!("../../../rust/app-cases/http/109-cookbook-download-cancel-unknown.body");
const CASE_110: &str =
    include_str!("../../../rust/app-cases/http/110-cookbook-download-invalid-repo-id.body");
const CASE_111: &str =
    include_str!("../../../rust/app-cases/http/111-cookbook-download-missing-repo-id.body");
const CASE_112: &str =
    include_str!("../../../rust/app-cases/http/112-cookbook-downloaded-delete-invalid.body");
const CASE_113: &str = include_str!("../../../rust/app-cases/http/113-cookbook-serve-models.body");
const CASE_114: &str = include_str!("../../../rust/app-cases/http/114-cookbook-serve-active.body");
const CASE_115: &str =
    include_str!("../../../rust/app-cases/http/115-cookbook-serve-active-set-invalid.body");
const CASE_116: &str =
    include_str!("../../../rust/app-cases/http/116-cookbook-serve-options-schema.body");
const CASE_117: &str = include_str!("../../../rust/app-cases/http/117-cookbook-serve-config.body");
const CASE_118: &str =
    include_str!("../../../rust/app-cases/http/118-cookbook-serve-config-set-invalid.body");
const CASE_119: &str = include_str!("../../../rust/app-cases/http/119-cookbook-serve-command.body");
const CASE_120: &str =
    include_str!("../../../rust/app-cases/http/120-cookbook-serve-command-ollama.body");
const CASE_121: &str = include_str!("../../../rust/app-cases/http/121-cookbook-serve-running.body");
const CASE_122: &str =
    include_str!("../../../rust/app-cases/http/122-cookbook-serve-invalid-repo-id.body");
const CASE_123: &str =
    include_str!("../../../rust/app-cases/http/123-cookbook-serve-delete-invalid-name.body");
const CASE_124: &str = include_str!("../../../rust/app-cases/http/124-cookbook-unknown.body");

/// The recorded body with its `[..]` wildcard replaced by the case-103
/// profile's `available_ram_gb` reading (the one value the recording elides).
fn filled(recorded: &str) -> String {
    recorded.replace("[..]", r#""available_ram_gb":6.2"#)
}

/// One stubbed Ollama: the tags and ps answers plus how often each was asked.
struct StubOllama {
    tags: Mutex<Result<Vec<OllamaModel>, OllamaError>>,
    ps: Mutex<Result<Vec<Loaded>, OllamaError>>,
    tags_calls: AtomicUsize,
    ps_calls: AtomicUsize,
    deleted: Mutex<Vec<String>>,
}

impl StubOllama {
    fn new() -> Self {
        Self::build(Ok(Vec::new()), Ok(Vec::new()))
    }

    fn build(
        tags: Result<Vec<OllamaModel>, OllamaError>,
        ps: Result<Vec<Loaded>, OllamaError>,
    ) -> Self {
        Self {
            tags: Mutex::new(tags),
            ps: Mutex::new(ps),
            tags_calls: AtomicUsize::new(0),
            ps_calls: AtomicUsize::new(0),
            deleted: Mutex::new(Vec::new()),
        }
    }

    /// `(name, size)` pairs as Ollama's `/api/tags` reports them.
    fn with_tags(tags: &[(&str, u64)]) -> Self {
        let models = tags
            .iter()
            .map(|(name, size)| OllamaModel {
                name: (*name).to_string(),
                size: *size,
                digest: None,
            })
            .collect();
        Self::build(Ok(models), Ok(Vec::new()))
    }

    fn with_ps(tags: &[(&str, u64)], loaded: Vec<Loaded>) -> Self {
        let models = tags
            .iter()
            .map(|(name, size)| OllamaModel {
                name: (*name).to_string(),
                size: *size,
                digest: None,
            })
            .collect();
        Self::build(Ok(models), Ok(loaded))
    }

    /// Loaded models with a failing `/api/tags`, for the name fallback.
    fn with_ps_only(loaded: Vec<Loaded>) -> Self {
        Self::build(Err(OllamaError::Unreachable), Ok(loaded))
    }

    fn offline() -> Self {
        Self::build(Err(OllamaError::Unreachable), Err(OllamaError::Unreachable))
    }

    fn tags_calls(&self) -> usize {
        self.tags_calls.load(Ordering::SeqCst)
    }

    fn ps_calls(&self) -> usize {
        self.ps_calls.load(Ordering::SeqCst)
    }

    fn deleted(&self) -> Vec<String> {
        self.deleted.lock().expect("deleted lock").clone()
    }
}

impl OllamaApi for StubOllama {
    fn tags(&self) -> BoxFut<'_, Result<Vec<OllamaModel>, OllamaError>> {
        self.tags_calls.fetch_add(1, Ordering::SeqCst);
        let answer = self.tags.lock().expect("tags lock").clone();
        Box::pin(async move { answer })
    }

    fn ps(&self) -> BoxFut<'_, Result<Vec<Loaded>, OllamaError>> {
        self.ps_calls.fetch_add(1, Ordering::SeqCst);
        let answer = self.ps.lock().expect("ps lock").clone();
        Box::pin(async move { answer })
    }

    fn reachable(&self) -> BoxFut<'_, bool> {
        let reachable = self.tags.lock().expect("tags lock").is_ok();
        Box::pin(async move { reachable })
    }

    // Deletes are recorded (not acted on); Task 9's fuller write tests use
    // their own recording stub in `cookbook_serve.rs`.
    fn delete(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        self.deleted
            .lock()
            .expect("deleted lock")
            .push(name.to_string());
        Box::pin(async { Ok(()) })
    }

    fn unload(&self, _name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        Box::pin(async { Ok(()) })
    }

    fn load(&self, _name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        Box::pin(async { Ok(()) })
    }
}

/// One router over a fresh temp state root, the pinned profile and a stub
/// Ollama.
struct App {
    root: PathBuf,
    store: Arc<Store>,
    ollama: Arc<StubOllama>,
    router: Router,
}

impl App {
    fn new() -> Self {
        Self::build(StubOllama::new(), None, true)
    }

    fn with_stub(stub: StubOllama) -> Self {
        Self::build(stub, None, true)
    }

    fn build(stub: StubOllama, hf_token: Option<&str>, catalog_loaded: bool) -> Self {
        let profile: System = serde_json::from_str(PROFILE).expect("case-103 profile parses");
        Self::build_with(
            stub,
            hf_token,
            catalog_loaded,
            Arc::new(FixedProbe(profile)),
        )
    }

    fn build_with(
        stub: StubOllama,
        hf_token: Option<&str>,
        catalog_loaded: bool,
        probe: Arc<dyn HardwareProbe>,
    ) -> Self {
        let root = temp_root();
        let paths = CookbookPaths::new(root.clone()).expect("temp paths");
        let store = Arc::new(Store::open(paths).expect("temp store"));
        let hardware = Arc::new(HardwareCache::new(
            probe,
            CACHE_TTL,
            PROBE_TIMEOUT,
            Arc::new(Instant::now),
        ));
        let ollama = Arc::new(stub);
        let context = CookbookContext {
            downloads: Arc::new(
                nexus_desktop::core::cookbook::downloads::DownloadManager::offline(
                    store.clone(),
                    ollama.clone(),
                ),
            ),
            store: Arc::clone(&store),
            hardware,
            ollama: ollama.clone(),
            catalog_loaded,
            hf_token: hf_token.map(Secret::new),
            registrar: Arc::new(nexus_desktop::core::cookbook::register::Registrar::new(
                store.clone(),
                ollama.clone(),
            )),
        };
        let router = cookbook_router(context, &Secret::new(SERVICE_KEY));
        Self {
            root,
            store,
            ollama,
            router,
        }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&str>,
        key: Option<&str>,
    ) -> (StatusCode, HeaderMap, String) {
        let content_type = body.map(|_| "application/json");
        let bytes = body.map(str::as_bytes).unwrap_or_default();
        self.send_raw(method, path, bytes, content_type, key).await
    }

    async fn send_raw(
        &self,
        method: Method,
        path: &str,
        body: &[u8],
        content_type: Option<&str>,
        key: Option<&str>,
    ) -> (StatusCode, HeaderMap, String) {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(content_type) = content_type {
            request = request.header(header::CONTENT_TYPE, content_type);
        }
        if let Some(key) = key {
            request = request.header("x-nexus-service-key", key);
        }
        let request = request.body(Body::from(body.to_vec())).expect("request");
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("the router is infallible");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        (
            status,
            headers,
            String::from_utf8(bytes.to_vec()).expect("utf-8 response"),
        )
    }

    async fn get(&self, path: &str) -> (StatusCode, String) {
        let (status, _, body) = self.send(Method::GET, path, None, Some(SERVICE_KEY)).await;
        (status, body)
    }

    async fn post(&self, path: &str, payload: &str) -> (StatusCode, String) {
        let (status, _, body) = self
            .send(Method::POST, path, Some(payload), Some(SERVICE_KEY))
            .await;
        (status, body)
    }

    async fn delete(&self, path: &str) -> (StatusCode, String) {
        let (status, _, body) = self
            .send(Method::DELETE, path, None, Some(SERVICE_KEY))
            .await;
        (status, body)
    }

    /// Writes one file below a managed repo folder.
    fn write_file(&self, repo_id: &str, relative: &str, bytes: &[u8]) {
        let path = self
            .store
            .paths()
            .file_path(repo_id, relative)
            .expect("managed file path");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("repo folder");
        }
        std::fs::write(path, bytes).expect("repo file");
    }

    fn repo_folder(&self, repo_id: &str) -> PathBuf {
        self.store.paths().repo_dir(repo_id).expect("repo folder")
    }

    async fn seed_registry(&self, name: &str, entry: Value) {
        self.store
            .update_registry(|registry| {
                registry.0.insert(name.to_string(), entry);
            })
            .await
            .expect("registry write");
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn temp_root() -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "nexus-cookbook-routes-{}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("temp root");
    root
}

fn content_type(headers: &HeaderMap) -> String {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn tracked_body(polled: Arc<AtomicBool>, bytes: &'static [u8]) -> Body {
    let stream = futures_util::stream::once(async move {
        polled.store(true, Ordering::SeqCst);
        Ok::<_, std::io::Error>(Bytes::from_static(bytes))
    });
    Body::from_stream(stream)
}

/// `/serve/active`'s default: the stored selection, else `LOCAL_LLM_MODEL`,
/// else the empty name (case 114).
fn active_default() -> String {
    match std::env::var("LOCAL_LLM_MODEL") {
        Ok(name) => json!({"name": name}).to_string(),
        Err(_) => CASE_114.to_string(),
    }
}

fn path_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

// ── Recorded cases, one per recording ──────────────────────────────────────

#[tokio::test]
async fn case_100_api_matches_recording() {
    let app = App::new();
    let (status, _, body) = app.send(Method::GET, "/api", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_100);
}

#[tokio::test]
async fn case_101_unkeyed_system_is_the_service_key_403_not_the_gateway_401() {
    // The recording's 401 is the gateway's session check, which runs before
    // the Cookbook service sees the request. At the service itself the same
    // request is the key's 403, and this is that answer.
    let app = App::new();
    let (status, _, body) = app.send(Method::GET, "/system", None, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, FORBIDDEN);
    assert_ne!(body, CASE_101);
}

#[tokio::test]
async fn case_102_system_matches_recording() {
    let app = App::new();
    let (status, body) = app.get("/system").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, filled(CASE_102));
}

#[tokio::test]
async fn case_103_models_match_recording() {
    let app = App::new();
    let (status, body) = app.get("/models?limit=5&gpu_count=0").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, filled(CASE_103));
}

#[tokio::test]
async fn case_104_models_bad_gpu_count_matches_recording() {
    let app = App::new();
    let (status, body) = app.get("/models?gpu_count=abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, CASE_104);
}

#[tokio::test]
async fn case_105_models_bad_limit_matches_recording() {
    let app = App::new();
    let (status, body) = app.get("/models?limit=abc").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body, CASE_105);
}

#[tokio::test]
async fn case_106_cached_empty_matches_recording() {
    let app = App::new();
    let (status, body) = app.get("/cached").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_106);
}

#[tokio::test]
async fn case_107_downloads_empty_matches_recording() {
    let app = App::new();
    let (status, body) = app.get("/downloads").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_107);
}

#[tokio::test]
async fn case_108_download_status_unknown_matches_recording() {
    let app = App::new();
    let (status, body) = app.get("/download/cookbook-dl-00000000").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, CASE_108);
}

#[tokio::test]
async fn case_109_download_cancel_unknown_matches_recording() {
    let app = App::new();
    let (status, body) = app.post("/download/cookbook-dl-00000000/cancel", "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, CASE_109);
}

#[tokio::test]
async fn case_110_download_invalid_repo_id_matches_recording() {
    let app = App::new();
    let (status, body) = app.post("/download", r#"{"repo_id":"bad"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, CASE_110);
}

#[tokio::test]
async fn case_111_download_missing_repo_id_matches_recording() {
    let app = App::new();
    let (status, body) = app.post("/download", "{}").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body, CASE_111);
}

#[tokio::test]
async fn case_112_downloaded_delete_invalid_matches_recording() {
    let app = App::new();
    let (status, body) = app.delete("/downloaded/bad").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, CASE_112);
}

#[tokio::test]
async fn case_113_serve_models_matches_recording() {
    let app = App::with_stub(StubOllama::with_tags(&[
        ("qwen2.5-coder:3b", 0),
        ("nomic-embed-text:latest", 0),
    ]));
    let (status, body) = app.get("/serve/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_113);
}

#[tokio::test]
async fn case_114_serve_active_matches_recording() {
    let app = App::new();
    let (status, body) = app.get("/serve/active").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, active_default());
}

#[tokio::test]
async fn case_115_serve_active_set_invalid_matches_recording() {
    let app = App::new();
    let (status, body) = app.post("/serve/active", "{}").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body, CASE_115);
}

#[tokio::test]
async fn case_116_serve_options_schema_matches_recording() {
    let app = App::new();
    let (status, body) = app.get("/serve/options/schema").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_116);
}

#[tokio::test]
async fn case_117_serve_config_matches_recording() {
    let app = App::new();
    let (status, body) = app.get("/serve/qwen2.5-coder/config").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_117);
}

#[tokio::test]
async fn case_118_serve_config_set_invalid_matches_recording() {
    let app = App::new();
    let (status, body) = app
        .post("/serve/qwen2.5-coder/config", r#"{"backend":"x"}"#)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body, CASE_118);
}

#[tokio::test]
async fn case_119_serve_command_vllm_matches_recording() {
    let app = App::new();
    let (status, body) = app
        .get("/serve/qwen2.5-coder/command?backend=vllm&port=8000")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_119);
}

#[tokio::test]
async fn case_120_serve_command_ollama_matches_recording() {
    let app = App::new();
    let (status, body) = app
        .get("/serve/qwen2.5-coder/command?backend=ollama&port=8000")
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, CASE_120);
}

#[tokio::test]
async fn case_121_serve_running_matches_recording() {
    let app = App::new();
    let (status, body) = app.get("/serve/running").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_121);
}

#[tokio::test]
async fn case_122_serve_invalid_repo_id_matches_recording() {
    let app = App::new();
    let (status, body) = app.post("/serve", r#"{"repo_id":"bad"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, CASE_122);
}

#[tokio::test]
async fn case_123_serve_delete_invalid_name_matches_recording() {
    let app = App::new();
    let (status, body) = app.delete("/serve/bad%20name").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, CASE_123);
}

#[tokio::test]
async fn case_124_unknown_route_matches_recording() {
    let app = App::new();
    let (status, body) = app.get("/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, CASE_124);
}

// ── The service key ────────────────────────────────────────────────────────

const CONCRETE_ROUTES: [(Method, &str); 20] = [
    (Method::GET, "/system"),
    (Method::GET, "/models"),
    (Method::GET, "/cached"),
    (Method::GET, "/downloads"),
    (Method::GET, "/download/cookbook-dl-00000000"),
    (Method::POST, "/download"),
    (Method::POST, "/download/cookbook-dl-00000000/cancel"),
    (Method::DELETE, "/downloaded/org/name"),
    (Method::GET, "/serve/models"),
    (Method::GET, "/serve/running"),
    (Method::GET, "/serve/active"),
    (Method::POST, "/serve/active"),
    (Method::GET, "/serve/options/schema"),
    (Method::GET, "/serve/m/config"),
    (Method::POST, "/serve/m/config"),
    (Method::GET, "/serve/m/command"),
    (Method::POST, "/serve/m/stop"),
    (Method::POST, "/serve/m/start"),
    (Method::POST, "/serve"),
    (Method::DELETE, "/serve/m"),
];

#[tokio::test]
async fn health_needs_no_key_and_everything_else_does() {
    let app = App::new();
    let (status, _, body) = app.send(Method::GET, "/api", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_100);

    for (method, path) in CONCRETE_ROUTES {
        let body = matches!(method, Method::POST).then_some("{}");
        let (status, _, body) = app.send(method.clone(), path, body, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(body, FORBIDDEN, "{method} {path}");
    }
}

#[tokio::test]
async fn unkeyed_request_is_403_before_body_is_read() {
    let app = App::new();
    let polled = Arc::new(AtomicBool::new(false));
    let request = Request::builder()
        .method(Method::POST)
        .uri("/download")
        .header(header::CONTENT_TYPE, "application/json")
        .body(tracked_body(
            Arc::clone(&polled),
            br#"{"repo_id":"org/name"}"#,
        ))
        .expect("request");
    let response = app
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("the router is infallible");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("response body");
    assert_eq!(String::from_utf8(bytes.to_vec()).expect("utf-8"), FORBIDDEN);
    assert!(
        !polled.load(Ordering::SeqCst),
        "the body was polled before the key was checked"
    );
}

// ── The routes the brief names ─────────────────────────────────────────────

#[tokio::test]
async fn system_returns_pinned_profile() {
    let app = App::new();
    let (status, headers, body) = app
        .send(Method::GET, "/system", None, Some(SERVICE_KEY))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type(&headers), "application/json");
    assert_eq!(body, filled(CASE_102));
}

#[tokio::test]
async fn models_match_case_103_body() {
    let app = App::new();
    let (status, headers, body) = app
        .send(
            Method::GET,
            "/models?limit=5&gpu_count=0",
            None,
            Some(SERVICE_KEY),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type(&headers), "application/json");
    assert_eq!(body, filled(CASE_103));
}

#[tokio::test]
async fn models_bad_gpu_count_matches_case_104() {
    let app = App::new();
    let (status, body) = app.get("/models?gpu_count=abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, CASE_104);
}

#[tokio::test]
async fn models_bad_limit_matches_case_105_422_shape() {
    let app = App::new();
    let (status, headers, body) = app
        .send(Method::GET, "/models?limit=abc", None, Some(SERVICE_KEY))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(content_type(&headers), "application/json");
    assert_eq!(body, CASE_105);
}

#[tokio::test]
async fn serve_models_use_short_names_for_single_tags() {
    let app = App::with_stub(StubOllama::with_tags(&[
        ("qwen2.5-coder:3b", 0),
        ("nomic-embed-text:latest", 0),
    ]));
    let (status, body) = app.get("/serve/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_113);
    assert_eq!(app.ollama.tags_calls(), 1);
}

#[tokio::test]
async fn serve_models_show_full_tags_when_two_tags_exist() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 11), ("m:14b", 22)]));
    let (status, body) = app.get("/serve/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "models": [
                {"name": "m:7b", "size_bytes": 11, "repo_id": "", "gguf": "", "managed": false},
                {"name": "m:14b", "size_bytes": 22, "repo_id": "", "gguf": "", "managed": false},
            ],
            "ollama_reachable": true,
        })
        .to_string()
    );
}

#[tokio::test]
async fn serve_models_offline_ollama_returns_registry_only_and_reachable_false() {
    let app = App::with_stub(StubOllama::offline());
    app.seed_registry(
        "cb-demo-q4",
        json!({
            "repo_id": "org/demo",
            "gguf": "demo.Q4_K_M.gguf",
            "size_bytes": 1234,
            "blob_digest": "sha256:00",
        }),
    )
    .await;

    let (status, body) = app.get("/serve/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "models": [{
                "name": "cb-demo-q4",
                "size_bytes": 1234,
                "repo_id": "org/demo",
                "gguf": "demo.Q4_K_M.gguf",
                "managed": true,
            }],
            "ollama_reachable": false,
        })
        .to_string()
    );
}

#[tokio::test]
async fn serve_models_map_registry_repo_and_gguf() {
    let app = App::with_stub(StubOllama::with_tags(&[("qwen2.5-coder:3b", 0)]));
    app.seed_registry(
        "qwen2.5-coder:3b",
        json!({
            "repo_id": "org/qwen-gguf",
            "gguf": "qwen.Q4_K_M.gguf",
            "size_bytes": 5,
            "blob_digest": "sha256:11",
        }),
    )
    .await;

    let (status, body) = app.get("/serve/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "models": [{
                "name": "qwen2.5-coder",
                "size_bytes": 0,
                "repo_id": "org/qwen-gguf",
                "gguf": "qwen.Q4_K_M.gguf",
                "managed": true,
            }],
            "ollama_reachable": true,
        })
        .to_string()
    );
}

#[tokio::test]
async fn active_defaults_to_empty_name() {
    let app = App::new();
    let (status, body) = app.get("/serve/active").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, active_default());
    let parsed: Value = serde_json::from_str(&body).expect("active body");
    assert_eq!(parsed.as_object().expect("object").len(), 1);
    assert!(parsed.get("name").is_some());
}

#[tokio::test]
async fn active_reads_the_stored_selection() {
    let app = App::new();
    app.store.set_active(Some("m:7b")).await.expect("active");
    let (status, body) = app.get("/serve/active").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, r#"{"name":"m:7b"}"#);
}

#[tokio::test]
async fn schema_matches_case_116() {
    let app = App::new();
    let (status, headers, body) = app
        .send(
            Method::GET,
            "/serve/options/schema",
            None,
            Some(SERVICE_KEY),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type(&headers), "application/json");
    assert_eq!(body, CASE_116);
}

#[tokio::test]
async fn config_default_matches_case_117() {
    let app = App::new();
    let (status, headers, body) = app
        .send(
            Method::GET,
            "/serve/qwen2.5-coder/config",
            None,
            Some(SERVICE_KEY),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type(&headers), "application/json");
    assert_eq!(body, CASE_117);
}

#[tokio::test]
async fn config_merges_stored_values_over_defaults() {
    let app = App::new();
    app.seed_registry(
        "cb-demo",
        json!({
            "repo_id": "org/demo",
            "gguf": "demo.gguf",
            "size_bytes": 7,
            "blob_digest": "sha256:22",
            "config": {"backend": "vllm", "port": 8080, "options": {"temperature": 0.1}},
        }),
    )
    .await;

    let (status, body) = app.get("/serve/cb-demo/config").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("config body");
    assert_eq!(parsed["backend"], "vllm");
    assert_eq!(parsed["port"], 8080);
    assert_eq!(parsed["options"]["temperature"], 0.1);
    // The unnamed flags keep their schema defaults.
    assert_eq!(parsed["options"]["top_p"], 0.95);
    assert_eq!(parsed["options"]["use_mmap"], true);
}

#[tokio::test]
async fn command_matches_cases_119_and_120() {
    let app = App::new();
    let (status, body) = app
        .get("/serve/qwen2.5-coder/command?backend=vllm&port=8000")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_119);

    let (status, body) = app
        .get("/serve/qwen2.5-coder/command?backend=ollama&port=8000")
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, CASE_120);
}

#[tokio::test]
async fn command_uses_the_registered_repo_and_keeps_the_preview_inert() {
    let app = App::new();
    app.seed_registry(
        "cb-demo",
        json!({"repo_id": "org/demo", "gguf": "demo.gguf", "size_bytes": 7}),
    )
    .await;
    let (status, body) = app
        .get("/serve/cb-demo/command?backend=sglang&port=9000")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "backend": "sglang",
            "port": 9000,
            "repo_id": "org/demo",
            "command": "pip install sglang[all]  # once, on the CUDA host\npython -m sglang.launch_server --model-path org/demo --port 9000 --mem-fraction-static 0.85 --context-length 8192",
        })
        .to_string()
    );
}

#[tokio::test]
async fn running_matches_case_121() {
    let app = App::new();
    let (status, body) = app.get("/serve/running").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_121);
}

#[tokio::test]
async fn unknown_route_matches_case_124() {
    let app = App::new();
    let (status, headers, body) = app
        .send(Method::GET, "/nope", None, Some(SERVICE_KEY))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(content_type(&headers), "application/json");
    assert_eq!(body, CASE_124);
}

#[tokio::test]
async fn delete_downloaded_route_accepts_org_slash_name_and_percent_encoded_slash() {
    let app = App::new();

    let (status, body) = app.delete("/downloaded/bad/..").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, r#"{"detail":"Invalid repo_id"}"#);

    let (status, body) = app.delete("/downloaded/org/name").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["removed"],
        json!([])
    );

    let (status, body) = app.delete("/downloaded/org%2Fname").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["removed"],
        json!([])
    );

    // A single segment is still the handler's 400, never a 404.
    let (status, body) = app.delete("/downloaded/nope").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, r#"{"detail":"Invalid repo_id"}"#);
}

#[tokio::test]
async fn running_uses_full_tags_for_ambiguous_models() {
    let loaded = |name: &str, vram: u64| Loaded {
        name: name.to_string(),
        size_vram: vram,
        size: vram * 2,
        context_length: 4096,
        expires_at: "2026-12-20T10:00:00Z".to_string(),
    };
    let app = App::with_stub(StubOllama::with_ps(
        &[("m:7b", 11), ("m:14b", 22)],
        vec![loaded("m:7b", 100), loaded("m:14b", 200)],
    ));

    let (status, body) = app.get("/serve/running").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "models": [
                {"name": "m:7b", "size_vram": 100, "size": 200, "context_length": 4096, "expires_at": "2026-12-20T10:00:00Z"},
                {"name": "m:14b", "size_vram": 200, "size": 400, "context_length": 4096, "expires_at": "2026-12-20T10:00:00Z"},
            ],
        })
        .to_string()
    );
}

#[tokio::test]
async fn running_uses_short_names_for_unique_tags() {
    let app = App::with_stub(StubOllama::with_ps(
        &[("qwen2.5-coder:3b", 11)],
        vec![Loaded {
            name: "qwen2.5-coder:3b".to_string(),
            size_vram: 1,
            size: 2,
            context_length: 8192,
            expires_at: "2026-12-20T11:00:00Z".to_string(),
        }],
    ));
    let (status, body) = app.get("/serve/running").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "models": [{
                "name": "qwen2.5-coder",
                "size_vram": 1,
                "size": 2,
                "context_length": 8192,
                "expires_at": "2026-12-20T11:00:00Z",
            }],
        })
        .to_string()
    );
}

#[tokio::test]
async fn running_answers_empty_models_when_ps_fails() {
    let app = App::with_stub(StubOllama::offline());
    let (status, body) = app.get("/serve/running").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_121);
    assert_eq!(app.ollama.ps_calls(), 1);
    assert_eq!(
        app.ollama.tags_calls(),
        0,
        "a failed ps must not be followed by a tags call"
    );
}

#[tokio::test]
async fn running_falls_back_to_base_names_when_tags_fail() {
    let app = App::with_stub(StubOllama::with_ps_only(vec![Loaded {
        name: "m:7b".to_string(),
        size_vram: 3,
        size: 4,
        context_length: 2048,
        expires_at: "2026-12-20T12:00:00Z".to_string(),
    }]));
    let (status, body) = app.get("/serve/running").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "models": [{
                "name": "m",
                "size_vram": 3,
                "size": 4,
                "context_length": 2048,
                "expires_at": "2026-12-20T12:00:00Z",
            }],
        })
        .to_string()
    );
    assert_eq!(app.ollama.tags_calls(), 1);
}

#[tokio::test]
async fn running_skips_tags_when_nothing_is_loaded() {
    let app = App::new();
    let (status, body) = app.get("/serve/running").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, CASE_121);
    assert_eq!(app.ollama.ps_calls(), 1);
    assert_eq!(
        app.ollama.tags_calls(),
        0,
        "an empty ps answer needs no name mapping"
    );
}

#[tokio::test]
async fn downloads_marks_orphans_interrupted() {
    let app = App::new();
    app.store
        .record_job(json!({
            "job_id": "cookbook-dl-orphan01",
            "repo_id": "org/name",
            "status": "downloading",
            "kind": "download",
        }))
        .await
        .expect("history row");

    let (status, body) = app.get("/downloads").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("downloads body");
    assert_eq!(parsed["hf_token_configured"], false);
    let row = &parsed["jobs"][0];
    assert_eq!(row["job_id"], "cookbook-dl-orphan01");
    assert_eq!(
        row["error"],
        "interrupted (service restarted?) — safe to retry, partial files resume"
    );
    assert_eq!(row["status"], "error");
    assert!(
        row.get("local_files").is_none(),
        "local_files belongs to done download rows only"
    );
}

#[tokio::test]
async fn downloads_backfills_done_rows_and_marks_local_files() {
    let app = App::new();
    app.write_file("org/done", "model.gguf", &[0u8; 7]);
    app.store
        .record_job(json!({
            "job_id": "cookbook-dl-done0001",
            "repo_id": "org/done",
            "status": "done",
            "kind": "download",
            "bytes_done": 0,
            "bytes_total": 0,
        }))
        .await
        .expect("history row");

    let (status, body) = app.get("/downloads").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("downloads body");
    let row = &parsed["jobs"][0];
    assert_eq!(row["bytes_done"], 7);
    assert_eq!(row["bytes_total"], 7);
    assert_eq!(row["local_files"], true);
}

#[tokio::test]
async fn downloads_local_files_distinguishes_partial_folders() {
    let app = App::new();
    app.write_file("org/complete", "model.gguf", &[0u8; 7]);
    app.write_file("org/partialonly", "model.gguf", &[0u8; 9]);
    app.write_file("org/partialonly", "model.gguf.parts.json", b"{}");
    for (job_id, repo_id) in [
        ("cookbook-dl-complete1", "org/complete"),
        ("cookbook-dl-partial01", "org/partialonly"),
    ] {
        app.store
            .record_job(json!({
                "job_id": job_id,
                "repo_id": repo_id,
                "status": "done",
                "kind": "download",
            }))
            .await
            .expect("history row");
    }

    let (status, body) = app.get("/downloads").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("downloads body");
    let rows = parsed["jobs"].as_array().expect("jobs");
    let row = |job_id: &str| {
        rows.iter()
            .find(|row| row["job_id"] == job_id)
            .unwrap_or_else(|| panic!("row {job_id}"))
    };
    assert_eq!(row("cookbook-dl-complete1")["local_files"], true);
    assert_eq!(
        row("cookbook-dl-partial01")["local_files"],
        false,
        "a file with a parts sidecar is not a local file"
    );
}

#[tokio::test]
async fn downloads_report_token_configured_without_the_token() {
    let app = App::build(StubOllama::new(), Some("hf-secret-token"), true);
    let (status, body) = app.get("/downloads").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("downloads body");
    assert_eq!(parsed["hf_token_configured"], true);
    assert!(
        !body.contains("hf-secret-token"),
        "the token must never reach a response"
    );
}

#[tokio::test]
async fn cached_excludes_files_with_parts_sidecars() {
    let app = App::new();
    app.write_file("org/complete", "model.gguf", &[0u8; 10]);
    app.write_file("org/complete", "notes/readme.txt", &[0u8; 5]);
    app.write_file("org/partial", "model.gguf", &[0u8; 10]);
    app.write_file("org/partial", "model.gguf.parts.json", b"{}");
    app.write_file("org/dotpartial", "model.gguf", &[0u8; 3]);
    app.write_file("org/dotpartial", ".partial/model.gguf.part", &[0u8; 4]);
    // A folder whose name does not round-trip is not a managed repo.
    std::fs::create_dir_all(app.store.paths().downloads_dir().join("nodashes")).expect("folder");
    std::fs::write(
        app.store.paths().downloads_dir().join("loose.txt"),
        b"stray",
    )
    .expect("stray file");
    assert!(path_exists(&app.repo_folder("org/complete")));

    let (status, body) = app.get("/cached").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "models": [{
                "repo_id": "org/complete",
                "size_bytes": 15,
                "gguf_files": ["model.gguf"],
                "location": "cookbook",
            }],
        })
        .to_string()
    );
}

#[tokio::test]
async fn cached_lists_ggufs_largest_first() {
    let app = App::new();
    app.write_file("org/multi", "small.gguf", &[0u8; 3]);
    app.write_file("org/multi", "large.gguf", &[0u8; 9]);
    let (status, body) = app.get("/cached").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("cached body");
    assert_eq!(
        parsed["models"][0]["gguf_files"],
        json!(["large.gguf", "small.gguf"])
    );
    assert_eq!(parsed["models"][0]["size_bytes"], 12);
}

// ── FastAPI validation shapes the recordings do not pin ────────────────────

#[tokio::test]
async fn wrong_method_is_405_with_fastapi_body() {
    let app = App::new();
    for (method, path) in [
        (Method::POST, "/system"),
        (Method::DELETE, "/models"),
        (Method::PUT, "/serve/active"),
    ] {
        let (status, _, body) = app
            .send(method.clone(), path, None, Some(SERVICE_KEY))
            .await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {path}");
        assert_eq!(
            body, r#"{"detail":"Method Not Allowed"}"#,
            "{method} {path}"
        );
    }
}

#[tokio::test]
async fn models_query_errors_keep_declaration_order() {
    let app = App::new();
    let (status, body) = app.get("/models?limit=abc&fit_only=nope").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"int_parsing","loc":["query","limit"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"abc"},{"type":"bool_parsing","loc":["query","fit_only"],"msg":"Input should be a valid boolean, unable to interpret input","input":"nope"}]}"#
    );
}

#[tokio::test]
async fn system_bad_fresh_is_422() {
    let app = App::new();
    let (status, body) = app.get("/system?fresh=nope").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"bool_parsing","loc":["query","fresh"],"msg":"Input should be a valid boolean, unable to interpret input","input":"nope"}]}"#
    );
}

#[tokio::test]
async fn models_reads_bool_query_values_as_fastapi_does() {
    let app = App::new();
    let (status, body) = app.get("/models?limit=1&fit_only=on&fresh=0").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("models body");
    assert_eq!(parsed["models"].as_array().expect("models").len(), 1);
}

#[tokio::test]
async fn models_lax_int_parsing_matches_pydantic() {
    let app = App::new();

    // A single underscore between digits is accepted: `1_0` is ten.
    let (status, body) = app
        .get("/models?gpu_count=1_0&limit=1_0&search=zzz-no-such-model")
        .await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("models body");
    assert_eq!(parsed["models"], json!([]));
    // `gpu_count` parsed as 10, not 0: the zeroing block never ran.
    assert!(
        parsed["system"].get("gpu_only").is_none(),
        "gpu_count=1_0 is not the zeroing case"
    );

    // Beyond i64 the value saturates; the ranking outcome is unchanged.
    for limit in ["9223372036854775808", "-9223372036854775809"] {
        let (status, body) = app
            .get(&format!("/models?limit={limit}&search=zzz-no-such-model"))
            .await;
        assert_eq!(status, StatusCode::OK, "limit={limit}: {body}");
        assert!(
            body.contains(r#""models":[]"#),
            "limit={limit} must still rank: {body}"
        );
    }

    // The shapes pydantic refuses keep their exact 422 detail.
    for value in ["_1", "1_", "1__0"] {
        let (status, body) = app.get(&format!("/models?limit={value}")).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "limit={value}");
        assert_eq!(
            body,
            format!(
                r#"{{"detail":[{{"type":"int_parsing","loc":["query","limit"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"{value}"}}]}}"#
            ),
            "limit={value}"
        );
    }
}

#[tokio::test]
async fn models_ctx_underscore_clamps_like_python() {
    let app = App::new();
    let (status, body) = app
        .get("/models?ctx=1_000&limit=1&search=LFM2-8B-A1B")
        .await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("models body");
    assert_eq!(parsed["models"].as_array().expect("models").len(), 1);
    assert_eq!(
        parsed["models"][0]["target_context"], 1024,
        "int('1_000') = 1000 clamps up to 1024"
    );
}

#[tokio::test]
async fn models_bool_aliases_match_pydantic() {
    let app = App::new();
    for query in [
        "fresh=t",
        "fresh=F",
        "fit_only=Y",
        "fit_only=n",
        "fit_only=off",
        "fresh=yes",
    ] {
        let (status, body) = app
            .get(&format!("/models?limit=1&search=zzz-no-such-model&{query}"))
            .await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
    }
    let (status, body) = app.get("/models?fresh=maybe").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"bool_parsing","loc":["query","fresh"],"msg":"Input should be a valid boolean, unable to interpret input","input":"maybe"}]}"#
    );
}

#[tokio::test]
async fn models_reports_a_probe_error_without_ranking() {
    let probe: System =
        serde_json::from_str(r#"{"error":"basic memory detection failed: no RAM reading"}"#)
            .expect("error profile");
    let app = App::build_with(StubOllama::new(), None, true, Arc::new(FixedProbe(probe)));

    let (status, body) = app.get("/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        r#"{"system":{"error":"basic memory detection failed: no RAM reading"},"models":[],"error":"basic memory detection failed: no RAM reading"}"#
    );
}

#[tokio::test]
async fn models_reports_a_missing_catalog() {
    let app = App::build(StubOllama::new(), None, false);
    let (status, body) = app.get("/models?limit=1").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("models body");
    assert_eq!(parsed["models"], json!([]));
    assert_eq!(parsed["error"], "model catalog missing");
    assert!(parsed["system"].is_object());
    assert_eq!(parsed["system"]["total_ram_gb"], 7.4);
}

#[tokio::test]
async fn download_body_shapes_match_fastapi() {
    let app = App::new();

    // No body at all: the whole body is missing.
    let (status, _, body) = app
        .send(Method::POST, "/download", None, Some(SERVICE_KEY))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"missing","loc":["body"],"msg":"Field required","input":null}]}"#
    );

    // A JSON body that is not an object.
    let (status, _, body) = app
        .send(
            Method::POST,
            "/download",
            Some(r#"[1,2]"#),
            Some(SERVICE_KEY),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"model_attributes_type","loc":["body"],"msg":"Input should be a valid dictionary or object to extract fields from","input":[1,2]}]}"#
    );

    // The same bytes without a JSON content type reach pydantic as text.
    let (status, _, body) = app
        .send_raw(
            Method::POST,
            "/download",
            br#"{"repo_id":"org/name"}"#,
            None,
            Some(SERVICE_KEY),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"model_attributes_type","loc":["body"],"msg":"Input should be a valid dictionary or object to extract fields from","input":"{\"repo_id\":\"org/name\"}"}]}"#
    );

    // A wrong field type is a string_type error with the field as input.
    let (status, _, body) = app
        .send(
            Method::POST,
            "/download",
            Some(r#"{"repo_id":123}"#),
            Some(SERVICE_KEY),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"string_type","loc":["body","repo_id"],"msg":"Input should be a valid string","input":123}]}"#
    );

    // A valid body with a valid include starts an offline job.
    let (status, body) = app
        .post("/download", r#"{"repo_id":"org/name","include":"*.gguf"}"#)
        .await;
    assert_started(status, &body);

    let (status, body) = app
        .post("/download", r#"{"repo_id":"org/name","include":"a b"}"#)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, r#"{"detail":"Invalid include pattern"}"#);
}

#[tokio::test]
async fn active_name_constraints_match_fastapi() {
    let app = App::new();
    let long = "x".repeat(201);

    let (status, body) = app.post("/serve/active", r#"{"name":""}"#).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"string_too_short","loc":["body","name"],"msg":"String should have at least 1 character","input":"","ctx":{"min_length":1}}]}"#
    );

    let (status, body) = app
        .post("/serve/active", &json!({"name": long}).to_string())
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        format!(
            r#"{{"detail":[{{"type":"string_too_long","loc":["body","name"],"msg":"String should have at most 200 characters","input":"{long}","ctx":{{"max_length":200}}}}]}}"#
        )
    );

    let (status, body) = app.post("/serve/active", r#"{"name":"   "}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, r#"{"detail":"name is required"}"#);

    let (status, body) = app.post("/serve/active", r#"{"name":" m "}"#).await;
    // No live tags: the trimmed name matches nothing and is not registered.
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, r#"{"detail":"unknown model: m"}"#);
}

#[tokio::test]
async fn config_body_constraints_match_fastapi() {
    let app = App::new();

    let (status, body) = app.post("/serve/m/config", r#"{"port":0}"#).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"greater_than_equal","loc":["body","port"],"msg":"Input should be greater than or equal to 1","input":0,"ctx":{"ge":1}}]}"#
    );

    let (status, body) = app.post("/serve/m/config", r#"{"port":8000.5}"#).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"int_from_float","loc":["body","port"],"msg":"Input should be a valid integer, got a number with a fractional part","input":8000.5}]}"#
    );

    let (status, body) = app.post("/serve/m/config", r#"{"options":"x"}"#).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"dict_type","loc":["body","options"],"msg":"Input should be a valid dictionary","input":"x"}]}"#
    );

    let (status, body) = app.post("/serve/m/config", r#"{"port":"8080"}"#).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, r#"{"detail":"unknown model: m"}"#);

    let (status, _, body) = app
        .send(Method::POST, "/serve/m/config", None, Some(SERVICE_KEY))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"missing","loc":["body"],"msg":"Field required","input":null}]}"#
    );
}

#[tokio::test]
async fn config_body_ints_match_pydantic() {
    let app = App::new();

    // Lax mode: a bool is an int, a numeric string may use single underscores,
    // and an integral float is accepted.
    for payload in [
        r#"{"port":true}"#,
        r#"{"port":"8_000"}"#,
        r#"{"port":8000.0}"#,
    ] {
        let (status, body) = app.post("/serve/m/config", payload).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{payload}: {body}");
        assert_eq!(body, r#"{"detail":"unknown model: m"}"#, "{payload}");
    }

    // `false` is 0, which fails the lower bound with the original value shown.
    let (status, body) = app.post("/serve/m/config", r#"{"port":false}"#).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"greater_than_equal","loc":["body","port"],"msg":"Input should be greater than or equal to 1","input":false,"ctx":{"ge":1}}]}"#
    );

    // A numeric string beyond i64 still bound-checks against 65535.
    let (status, body) = app
        .post("/serve/m/config", r#"{"port":"9223372036854775808"}"#)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"less_than_equal","loc":["body","port"],"msg":"Input should be less than or equal to 65535","input":"9223372036854775808","ctx":{"le":65535}}]}"#
    );

    for (payload, input) in [
        (r#"{"port":"_8000"}"#, "_8000"),
        (r#"{"port":"8000_"}"#, "8000_"),
        (r#"{"port":"8__000"}"#, "8__000"),
    ] {
        let (status, body) = app.post("/serve/m/config", payload).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{payload}");
        assert_eq!(
            body,
            format!(
                r#"{{"detail":[{{"type":"int_parsing","loc":["body","port"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"{input}"}}]}}"#
            ),
            "{payload}"
        );
    }
}

#[tokio::test]
async fn download_errors_never_echo_token_shaped_values() {
    const TOKEN: &str = "hf_SyntheticTokenAbcdefghijklmnop0123456789";
    let app = App::new();
    let cases: Vec<(String, Option<&str>)> = vec![
        (TOKEN.to_string(), Some("text/plain")),
        (format!("\"{TOKEN}\""), Some("application/json")),
        (format!("[\"{TOKEN}\"]"), Some("application/json")),
        (
            format!("{{\"repo_id\":{{\"value\":\"{TOKEN}\"}}}}"),
            Some("application/json"),
        ),
        (
            format!("{{\"hf_token\":\"{TOKEN}\",\"include\":5}}"),
            Some("application/json"),
        ),
        (
            format!("{{\"hf_token\":\"{TOKEN}\"}}"),
            Some("application/json"),
        ),
        (
            format!("{{\"repo_id\":\"{TOKEN}\"}}"),
            Some("application/json"),
        ),
        (format!("{{\"repo_id\":\"{TOKEN}\"}}"), Some("text/plain")),
    ];
    for (body, content_type) in cases {
        let (status, _, response) = app
            .send_raw(
                Method::POST,
                "/download",
                body.as_bytes(),
                content_type,
                Some(SERVICE_KEY),
            )
            .await;
        assert!(status.is_client_error(), "{status}: {response}");
        assert!(!response.contains(TOKEN), "{response}");
    }
}

#[tokio::test]
async fn text_plus_json_is_not_a_json_body() {
    let app = App::new();
    let (status, _, body) = app
        .send_raw(
            Method::POST,
            "/download",
            br#"{"repo_id":"org/name"}"#,
            Some("text/x+json"),
            Some(SERVICE_KEY),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"model_attributes_type","loc":["body"],"msg":"Input should be a valid dictionary or object to extract fields from","input":"{\"repo_id\":\"org/name\"}"}]}"#
    );

    // `application/*+json` stays JSON.
    let (status, _, body) = app
        .send_raw(
            Method::POST,
            "/download",
            br#"{"repo_id":"org/name"}"#,
            Some("application/vnd.nexus+json"),
            Some(SERVICE_KEY),
        )
        .await;
    assert_started(status, &body);
}

#[tokio::test]
async fn a_body_over_one_mebibyte_answers_json_invalid() {
    let app = App::new();
    let padding = "a".repeat(1024 * 1024);
    let body = format!(r#"{{"repo_id":"org/name","include":"{padding}"}}"#);
    let (status, _, text) = app
        .send(Method::POST, "/download", Some(&body), Some(SERVICE_KEY))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        text,
        r#"{"detail":[{"type":"json_invalid","loc":["body",0],"msg":"JSON decode error","input":{},"ctx":{"error":"the request body could not be read"}}]}"#
    );
}

#[tokio::test]
async fn an_unkeyed_unknown_path_is_403() {
    let app = App::new();
    let (status, _, body) = app.send(Method::GET, "/nope", None, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, FORBIDDEN);
}

#[tokio::test]
async fn command_port_must_be_an_integer() {
    let app = App::new();
    let (status, body) = app.get("/serve/m/command?port=abc").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        r#"{"detail":[{"type":"int_parsing","loc":["query","port"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"abc"}]}"#
    );
}

fn assert_started(status: StatusCode, body: &str) {
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_str(body).unwrap();
    assert_eq!(value["ok"], true);
    let suffix = value["job_id"]
        .as_str()
        .unwrap()
        .strip_prefix("cookbook-dl-")
        .unwrap();
    assert_eq!(suffix.len(), 8);
    assert!(suffix.bytes().all(|b| b.is_ascii_hexdigit()));
}

#[tokio::test]
async fn validated_download_and_serve_both_start_jobs() {
    let app = App::new();
    let (status, body) = app.post("/download", r#"{"repo_id":"org/name"}"#).await;
    assert_started(status, &body);
    // Task 11: POST /serve is the explicit Run — a valid request starts a
    // `cookbook-run-…` job (the stub Ollama here answers tags, so it is
    // reachable; the worker then errors on the missing GGUF, off-request).
    let (status, body) = app.post("/serve", r#"{"repo_id":"org/name"}"#).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains(r#""ok":true"#), "{body}");
    assert!(body.contains("cookbook-run-"), "{body}");
    for (method, path, body, status, expected) in [(
        Method::POST,
        "/download/cookbook-dl-00000000/cancel",
        None,
        StatusCode::NOT_FOUND,
        CASE_109,
    )] {
        let (got_status, _, text) = app
            .send(method.clone(), path, body, Some(SERVICE_KEY))
            .await;
        assert_eq!(got_status, status, "{method} {path}");
        assert_eq!(text, expected, "{method} {path}");
    }
}

#[tokio::test]
async fn builder_wires_a_context_that_replays_the_pinned_profile() {
    let root = temp_root();
    let paths = CookbookPaths::new(root.clone()).expect("paths");
    let profile: System = serde_json::from_str(PROFILE).expect("case-103 profile");
    let context = build_cookbook_context(CookbookDeps {
        hub: Arc::new(nexus_desktop::core::cookbook::hub::HttpHub::offline()),
        paths,
        probe: Arc::new(FixedProbe(profile)),
        ollama_port: 1,
        hf_token: None,
    })
    .await
    .expect("context");
    let router = cookbook_router(context, &Secret::new(SERVICE_KEY));

    let request = Request::builder()
        .method(Method::GET)
        .uri("/system")
        .header("x-nexus-service-key", SERVICE_KEY)
        .body(Body::empty())
        .expect("request");
    let response = router.oneshot(request).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    assert_eq!(
        String::from_utf8(bytes.to_vec()).expect("utf-8"),
        filled(CASE_102)
    );

    let _ = std::fs::remove_dir_all(&root);
}

// ── The Ollama client on the wire ──────────────────────────────────────────
//
// A tiny loopback listener serves hand-written HTTP/1.1 replies, so the real
// client (hyper's legacy client, the request target, the body collection and
// its cap) is exercised without an Ollama install.

/// Answers one connection with `reply` and closes it.
async fn serve_once(reply: Vec<u8>) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let task = tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        // Read the request head so the client is not writing into a closed
        // socket, then answer.
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            match socket.read(&mut chunk).await {
                Ok(0) => break,
                Ok(read) => {
                    request.extend_from_slice(&chunk[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(_) => return,
            }
        }
        let _ = socket.write_all(&reply).await;
        let _ = socket.shutdown().await;
    });
    (port, task)
}

/// Accepts one connection and never answers, so the client's timeout is what
/// ends the call.
async fn serve_silently() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let task = tokio::spawn(async move {
        if let Ok((socket, _)) = listener.accept().await {
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(socket);
        }
    });
    (port, task)
}

fn ok_reply(body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// A loopback port with nothing listening on it.
async fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    port
}

#[tokio::test]
async fn ollama_wire_tags_parses_models() {
    let (port, task) = serve_once(ok_reply(
        r#"{"models":[{"model":"qwen2.5-coder:3b","name":"ignored","size":123,"digest":"sha256:1111"},{"model":"m:14b"}]}"#,
    ))
    .await;
    let models = HttpOllama::loopback(port).tags().await.expect("tags");
    assert_eq!(
        models,
        vec![
            OllamaModel {
                name: "qwen2.5-coder:3b".to_string(),
                size: 123,
                digest: Some("sha256:1111".to_string()),
            },
            OllamaModel {
                name: "m:14b".to_string(),
                size: 0,
                digest: None,
            },
        ]
    );
    task.await.expect("server task");
}

#[tokio::test]
async fn ollama_wire_ps_parses_loaded_models() {
    let (port, task) = serve_once(ok_reply(
        r#"{"models":[{"name":"m:7b","size_vram":100,"size":200,"context_length":4096,"expires_at":"2026-12-20T10:00:00Z"}]}"#,
    ))
    .await;
    let loaded = HttpOllama::loopback(port).ps().await.expect("ps");
    assert_eq!(
        loaded,
        vec![Loaded {
            name: "m:7b".to_string(),
            size_vram: 100,
            size: 200,
            context_length: 4096,
            expires_at: "2026-12-20T10:00:00Z".to_string(),
        }]
    );
    task.await.expect("server task");
}

#[tokio::test]
async fn ollama_wire_error_status_is_status() {
    let (port, task) = serve_once(
        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec(),
    )
    .await;
    let error = HttpOllama::loopback(port)
        .tags()
        .await
        .expect_err("a 500 is not a model list");
    assert_eq!(error, OllamaError::Status(500));
    task.await.expect("server task");
}

#[tokio::test]
async fn ollama_wire_non_json_is_invalid() {
    let (port, task) = serve_once(ok_reply("not json")).await;
    let error = HttpOllama::loopback(port)
        .tags()
        .await
        .expect_err("a non-JSON body is not a model list");
    assert_eq!(error, OllamaError::Invalid);
    task.await.expect("server task");
}

#[tokio::test]
async fn ollama_wire_closed_port_is_unreachable() {
    let port = closed_port().await;
    let error = HttpOllama::loopback(port)
        .tags()
        .await
        .expect_err("nothing listens there");
    assert_eq!(error, OllamaError::Unreachable);
}

#[tokio::test]
async fn ollama_wire_silent_socket_times_out() {
    let (port, task) = serve_silently().await;
    let client = HttpOllama::with_timeout(port, Duration::from_millis(200));
    let error = client.tags().await.expect_err("no answer arrives");
    assert_eq!(error, OllamaError::Unreachable);
    task.abort();
}

#[tokio::test]
async fn ollama_wire_oversize_body_is_invalid() {
    // Valid JSON, over the 4 MiB cap: without the cap this would parse.
    let mut body = String::from(r#"{"models":[],"pad":""#);
    body.push_str(&"a".repeat(4 * 1024 * 1024));
    body.push_str(r#""}"#);
    let payload = body.len();
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {payload}\r\nConnection: close\r\n\r\n{body}"
    )
    .into_bytes();
    let (port, task) = serve_once(reply).await;
    let error = HttpOllama::loopback(port)
        .tags()
        .await
        .expect_err("a body over the cap is refused");
    assert_eq!(error, OllamaError::Invalid);
    task.abort();
}

#[tokio::test]
async fn ollama_wire_redirect_is_not_followed() {
    let (port, task) = serve_once(
        b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/api/tags\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec(),
    )
    .await;
    let error = HttpOllama::loopback(port)
        .tags()
        .await
        .expect_err("redirects are not followed");
    assert_eq!(error, OllamaError::Status(302));
    task.await.expect("server task");
}

/// Like `serve_once`, but reads the whole request (head and declared body) and
/// hands its bytes back, so a write can be checked on the wire.
async fn serve_once_capturing(reply: Vec<u8>) -> (u16, tokio::task::JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let task = tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return Vec::new();
        };
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        let mut wanted: Option<usize> = None;
        loop {
            match socket.read(&mut chunk).await {
                Ok(0) => break,
                Ok(read) => {
                    request.extend_from_slice(&chunk[..read]);
                    if wanted.is_none() {
                        if let Some(head_end) =
                            request.windows(4).position(|window| window == b"\r\n\r\n")
                        {
                            let head = String::from_utf8_lossy(&request[..head_end]).to_lowercase();
                            let length = head
                                .split("\r\n")
                                .find_map(|line| line.strip_prefix("content-length:"))
                                .and_then(|value| value.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            wanted = Some(head_end + 4 + length);
                        }
                    }
                    if wanted.is_some_and(|total| request.len() >= total) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = socket.write_all(&reply).await;
        let _ = socket.shutdown().await;
        request
    });
    (port, task)
}

fn captured_body(request: &[u8]) -> Value {
    let text = String::from_utf8_lossy(request);
    let (_, body) = text.split_once("\r\n\r\n").expect("head and body");
    serde_json::from_str(body).expect("JSON body")
}

#[tokio::test]
async fn ollama_wire_delete_sends_the_api_delete_for_the_tag() {
    let (port, task) = serve_once_capturing(ok_reply("{}")).await;
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        HttpOllama::loopback(port).delete("nomic-embed-text:latest"),
    )
    .await
    .expect("bounded call");
    assert_eq!(result, Ok(()));
    let request = task.await.expect("server task");
    let text = String::from_utf8_lossy(&request);
    assert!(
        text.starts_with("DELETE /api/delete HTTP/1.1\r\n"),
        "the API delete is the only call: {text}"
    );
    assert_eq!(
        captured_body(&request),
        json!({"model": "nomic-embed-text:latest"})
    );
}

#[tokio::test]
async fn ollama_wire_preserves_colon_digest_and_reads_atomic_show_evidence() {
    let (port, task) = serve_once_capturing(ok_reply(
        r#"{"modelfile":"FROM /models/blobs/sha256-abcdef\n","parameters":"temperature 0.6\nnum_ctx 4096\n"}"#,
    ))
    .await;
    let client = HttpOllama::loopback(port);
    assert_eq!(
        client.show_evidence("cb-model-q4-0").await,
        Ok((
            "FROM /models/blobs/sha256-abcdef\n".into(),
            "temperature 0.6\nnum_ctx 4096\n".into()
        ))
    );
    let request = task.await.expect("server task");
    let text = String::from_utf8_lossy(&request);
    assert!(text.starts_with("POST /api/show HTTP/1.1\r\n"), "{text}");

    let (port, task) = serve_once_capturing(ok_reply("{}")).await;
    let client = HttpOllama::loopback(port);
    assert_eq!(client.has_blob("sha256:abcdef").await, Ok(true));
    let request = task.await.expect("server task");
    let text = String::from_utf8_lossy(&request);
    assert!(
        text.starts_with("HEAD /api/blobs/sha256:abcdef HTTP/1.1\r\n"),
        "wire path must retain the colon digest: {text}"
    );
}

#[tokio::test]
async fn ollama_wire_delete_treats_404_as_already_removed() {
    let (port, task) = serve_once_capturing(
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    )
    .await;
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        HttpOllama::loopback(port).delete("m:7b"),
    )
    .await
    .expect("bounded call");
    assert_eq!(result, Ok(()));
    task.await.expect("server task");
}

#[tokio::test]
async fn ollama_wire_unload_and_load_post_generate_with_keep_alive() {
    let (port, task) = serve_once_capturing(ok_reply(r#"{"done":true}"#)).await;
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        HttpOllama::loopback(port).unload("qwen2.5-coder:3b"),
    )
    .await
    .expect("bounded call");
    assert_eq!(result, Ok(()));
    let request = task.await.expect("server task");
    assert!(
        String::from_utf8_lossy(&request).starts_with("POST /api/generate HTTP/1.1\r\n"),
        "unload is a generate with keep_alive 0"
    );
    assert_eq!(
        captured_body(&request),
        json!({"model": "qwen2.5-coder:3b", "keep_alive": 0})
    );

    let (port, task) = serve_once_capturing(ok_reply(r#"{"done":true}"#)).await;
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        HttpOllama::loopback(port).load("qwen2.5-coder:3b"),
    )
    .await
    .expect("bounded call");
    assert_eq!(result, Ok(()));
    let request = task.await.expect("server task");
    assert!(String::from_utf8_lossy(&request).starts_with("POST /api/generate HTTP/1.1\r\n"));
    assert_eq!(
        captured_body(&request),
        json!({"model": "qwen2.5-coder:3b", "keep_alive": "30m"})
    );
}

#[tokio::test]
async fn ollama_wire_write_status_and_closed_port_are_errors() {
    let (port, task) = serve_once_capturing(
        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec(),
    )
    .await;
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        HttpOllama::loopback(port).unload("m:7b"),
    )
    .await
    .expect("bounded call");
    assert_eq!(result, Err(OllamaError::Status(500)));
    task.await.expect("server task");

    let (port, task) = serve_once_capturing(
        b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    )
    .await;
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        HttpOllama::loopback(port).delete("m:7b"),
    )
    .await
    .expect("bounded call");
    assert_eq!(result, Err(OllamaError::Status(400)));
    task.await.expect("server task");

    let port = closed_port().await;
    for call in ["delete", "unload", "load"] {
        let client = HttpOllama::loopback(port);
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            match call {
                "delete" => client.delete("m:7b").await,
                "unload" => client.unload("m:7b").await,
                _ => client.load("m:7b").await,
            }
        })
        .await
        .expect("bounded call");
        assert_eq!(result, Err(OllamaError::Unreachable), "{call}");
    }
}

#[tokio::test]
async fn serve_models_use_a_legacy_short_entry_only_for_a_unique_live_tag() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0)]));
    app.seed_registry("m", json!({"repo_id": "x/y", "gguf": "m.gguf"}))
        .await;

    let (status, body) = app.get("/serve/models").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("models body");
    let models = parsed["models"].as_array().expect("models list");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["name"], "m", "the one tag keeps its short label");
    assert_eq!(models[0]["repo_id"], "x/y");
    assert_eq!(models[0]["gguf"], "m.gguf");
    assert_eq!(models[0]["managed"], true);
}

#[tokio::test]
async fn serve_models_do_not_copy_a_legacy_short_entry_onto_siblings() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0), ("m:14b", 0)]));
    app.seed_registry("m", json!({"repo_id": "x/y", "gguf": "m.gguf"}))
        .await;

    let (status, body) = app.get("/serve/models").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("models body");
    for model in parsed["models"].as_array().expect("models list") {
        assert_eq!(model["repo_id"], "", "{model}");
        assert_eq!(model["gguf"], "", "{model}");
        assert_eq!(model["managed"], false, "{model}");
    }
}

#[tokio::test]
async fn serve_models_fall_back_per_field_behind_a_config_only_full_entry() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0)]));
    // A config-only full entry (as `set_config` stores) beside the legacy
    // short entry that carries the download metadata: the full entry must
    // not shadow the short entry's fields.
    app.seed_registry("m:7b", json!({"config": {"backend": "vllm", "port": 8001}}))
        .await;
    app.seed_registry("m", json!({"repo_id": "x/y", "gguf": "m.gguf"}))
        .await;

    let (status, body) = app.get("/serve/models").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("models body");
    let models = parsed["models"].as_array().expect("models list");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["name"], "m", "the one tag keeps its short label");
    assert_eq!(models[0]["repo_id"], "x/y");
    assert_eq!(models[0]["gguf"], "m.gguf");
    assert_eq!(models[0]["managed"], true);
}

#[tokio::test]
async fn serve_models_full_entry_fields_win_and_only_missing_fields_fall_back() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0)]));
    app.seed_registry("m:7b", json!({"repo_id": "full/repo"}))
        .await;
    app.seed_registry("m", json!({"repo_id": "x/y", "gguf": "m.gguf"}))
        .await;

    let (status, body) = app.get("/serve/models").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("models body");
    let models = parsed["models"].as_array().expect("models list");
    assert_eq!(models.len(), 1);
    assert_eq!(
        models[0]["repo_id"], "full/repo",
        "the full entry's own field wins"
    );
    assert_eq!(
        models[0]["gguf"], "m.gguf",
        "only the missing field falls back"
    );
    assert_eq!(models[0]["managed"], true);
}

#[tokio::test]
async fn serve_models_never_fall_back_to_a_short_entry_for_siblings() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0), ("m:14b", 0)]));
    app.seed_registry("m:7b", json!({"config": {"backend": "vllm", "port": 8001}}))
        .await;
    app.seed_registry("m", json!({"repo_id": "x/y", "gguf": "m.gguf"}))
        .await;

    let (status, body) = app.get("/serve/models").await;
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).expect("models body");
    let models = parsed["models"].as_array().expect("models list");
    assert_eq!(models.len(), 2);
    // `m:7b` has its own (config-only) entry, so it is managed, but neither
    // sibling may inherit the ambiguous short entry's metadata.
    assert_eq!(models[0]["name"], "m:7b");
    assert_eq!(models[0]["repo_id"], "", "{models:?}");
    assert_eq!(models[0]["gguf"], "", "{models:?}");
    assert_eq!(models[0]["managed"], true, "{models:?}");
    assert_eq!(models[1]["name"], "m:14b");
    assert_eq!(models[1]["repo_id"], "", "{models:?}");
    assert_eq!(models[1]["gguf"], "", "{models:?}");
    assert_eq!(models[1]["managed"], false, "{models:?}");
}

#[tokio::test]
async fn serve_delete_accepts_a_percent_encoded_namespaced_ollama_name() {
    let app = App::with_stub(StubOllama::with_tags(&[("hf.co/a/b:Q4_K_M", 5)]));
    app.seed_registry(
        "hf.co/a/b:Q4_K_M",
        json!({"repo_id": "a/b", "gguf": "b-q4.gguf"}),
    )
    .await;
    app.store
        .set_active(Some("hf.co/a/b:Q4_K_M"))
        .await
        .expect("seed active");

    // The frontend encodes the whole name (`servePath`): `%2F` and `%3A`.
    let (status, body) = app.delete("/serve/hf.co%2Fa%2Fb%3AQ4_K_M").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let parsed: Value = serde_json::from_str(&body).expect("delete body");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["freed_bytes"], 0);
    assert_eq!(parsed["removed"], json!(["manifest(api)"]));
    assert_eq!(
        app.ollama.deleted(),
        vec!["hf.co/a/b:Q4_K_M".to_string()],
        "the API delete carries the full resolved tag"
    );
    // Strict live resolution reads the tags, then the under-lock recheck
    // reads them again before anything is mutated.
    assert_eq!(app.ollama.tags_calls(), 2);
    assert!(
        !app.store
            .registry()
            .await
            .0
            .contains_key("hf.co/a/b:Q4_K_M"),
        "the registration is removed"
    );
    assert_eq!(
        app.store.active().await,
        None,
        "the active selection clears"
    );
}

#[tokio::test]
async fn serve_delete_rejects_dot_traversal_backslash_and_empty_segment_names() {
    let app = App::with_stub(StubOllama::with_tags(&[("hf.co/a/b:Q4_K_M", 0)]));
    for path in [
        "/serve/bad%20name",
        "/serve/%2E",
        "/serve/%2E%2E",
        "/serve/a%2F.%2Fb",
        "/serve/a%2F..%2Fb",
        "/serve/%2E%2E%2Fb",
        "/serve/a%5Cb",
        "/serve/%2Fa",
        "/serve/a%2F",
        "/serve/a%2F%2Fb",
    ] {
        let (status, body) = app.delete(path).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert_eq!(body, r#"{"detail":"invalid model name"}"#, "{path}");
    }
    assert!(
        app.ollama.deleted().is_empty(),
        "an invalid name never reaches Ollama"
    );
    assert_eq!(
        app.ollama.tags_calls(),
        0,
        "validation answers before any live read"
    );
}

#[tokio::test]
async fn serve_delete_unknown_namespaced_name_is_404_and_deletes_nothing() {
    let app = App::with_stub(StubOllama::with_tags(&[("other:1b", 0)]));
    app.seed_registry("hf.co/a/b:Q4_K_M", json!({"repo_id": "a/b"}))
        .await;

    let (status, body) = app.delete("/serve/hf.co%2Fa%2Fb%3AQ4_K_M").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body, r#"{"detail":"unknown model: hf.co/a/b:Q4_K_M"}"#);
    assert!(app.ollama.deleted().is_empty());
    assert!(
        app.store
            .registry()
            .await
            .0
            .contains_key("hf.co/a/b:Q4_K_M"),
        "a refused delete keeps the registration"
    );
}

#[tokio::test]
async fn serve_delete_ambiguous_namespaced_base_is_409_and_deletes_nothing() {
    let app = App::with_stub(StubOllama::with_tags(&[
        ("hf.co/a/b:Q4_K_M", 0),
        ("hf.co/a/b:Q8_0", 0),
    ]));
    app.seed_registry("hf.co/a/b:Q4_K_M", json!({"repo_id": "a/b"}))
        .await;

    let (status, body) = app.delete("/serve/hf.co%2Fa%2Fb").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let parsed: Value = serde_json::from_str(&body).expect("delete body");
    assert_eq!(
        parsed["detail"]["candidates"],
        json!(["hf.co/a/b:Q4_K_M", "hf.co/a/b:Q8_0"])
    );
    assert!(app.ollama.deleted().is_empty());
    assert!(
        app.store
            .registry()
            .await
            .0
            .contains_key("hf.co/a/b:Q4_K_M"),
        "a refused delete keeps the registration"
    );
}
