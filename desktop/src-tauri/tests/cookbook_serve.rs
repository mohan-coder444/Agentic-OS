// The Cookbook's write routes: selection, configuration, load/unload and
// removal of a registration, with model identity resolved against the live
// Ollama tags (spec "Model identity").
//
// The router is built in-process over a temp `Store`, the pinned case-103
// hardware profile and a stub Ollama, so nothing here needs Docker, a real
// Ollama or the network.
//
// Contract these tests pin (Task 9, Step 1):
//   - a name resolves exact tag first, then a unique live base-name match;
//     several live matches are `409` with the candidate tags in
//     `detail.candidates`; nothing live is `404`; offline, only a name already
//     in the registry is accepted;
//   - the full resolved tag is what active and configuration store;
//   - a mutation rechecks the live tags first and answers `409` when the
//     resolved target disappeared in between;
//   - removal is the Ollama API delete plus the registry entry and a matching
//     active selection: it never claims blob or manifest-file removals, and
//     touches nothing outside the state store;
//   - operations on one `model:<tag>` key never overlap; another model's
//     operation is not blocked.
//
// These tests are RED until the writes land: the routes currently answer the
// 501 build-step stub after validation.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tower::ServiceExt;

use nexus_desktop::core::cookbook::BoxFut;
use nexus_desktop::core::cookbook::fit::System;
use nexus_desktop::core::cookbook::hardware::{
    CACHE_TTL, FixedProbe, HardwareCache, PROBE_TIMEOUT,
};
use nexus_desktop::core::cookbook::ollama::{Loaded, OllamaApi, OllamaError, OllamaModel};
use nexus_desktop::core::cookbook::paths::CookbookPaths;
use nexus_desktop::core::cookbook::routes::{CookbookContext, cookbook_router};
use nexus_desktop::core::cookbook::state::Store;
use nexus_desktop::gateway::config::Secret;

const SERVICE_KEY: &str = "test-service-key-0123456789abcdef01";
const PROFILE: &str = include_str!("../../../rust/stage4/profiles/case-103.json");

fn model(name: &str) -> OllamaModel {
    OllamaModel {
        name: name.to_string(),
        size: 0,
        digest: None,
    }
}

fn model_with_digest(name: &str, digest: &str) -> OllamaModel {
    OllamaModel {
        name: name.to_string(),
        size: 0,
        digest: Some(digest.to_string()),
    }
}

/// One request the stub was asked to make, recorded in order.
#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    path: String,
    body: Option<Value>,
}

/// A stub Ollama with mutable tags, a per-instance loaded set and a parking
/// hook the concurrency test uses.
///
/// Task 9, Step 4 adds the `OllamaApi::delete`, `unload` and `load` methods to
/// this stub; until then the only calls the routes make are the reads, and
/// every write test below fails on the 501 stub instead.
struct StubOllama {
    /// Answers for the next `tags` calls, in order; once empty, `live` answers.
    scripted: Mutex<VecDeque<Result<Vec<OllamaModel>, OllamaError>>>,
    live: Mutex<Vec<OllamaModel>>,
    reachable: bool,
    loaded: Mutex<Vec<String>>,
    requests: Mutex<Vec<Recorded>>,
    /// The model whose next mutating Ollama call parks until `unpark`.
    park_for: Mutex<Option<String>>,
    entered: AtomicUsize,
    released: AtomicBool,
    release: Notify,
}

impl StubOllama {
    fn build(live: Vec<OllamaModel>, reachable: bool) -> Self {
        Self {
            scripted: Mutex::new(VecDeque::new()),
            live: Mutex::new(live),
            reachable,
            loaded: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
            park_for: Mutex::new(None),
            entered: AtomicUsize::new(0),
            released: AtomicBool::new(false),
            release: Notify::new(),
        }
    }

    fn with_tags(tags: &[(&str, u64)]) -> Self {
        Self::build(tags.iter().map(|(name, _)| model(name)).collect(), true)
    }

    /// One scripted answer per `tags` call, for a test that changes the live
    /// set between two reads.
    fn scripted_tags(answers: Vec<Result<Vec<OllamaModel>, OllamaError>>) -> Self {
        let stub = Self::build(Vec::new(), true);
        *stub.scripted.lock().expect("scripted lock") = answers.into();
        stub
    }

    fn offline() -> Self {
        Self::build(Vec::new(), false)
    }

    fn park_on(&self, name: &str) {
        *self.park_for.lock().expect("park lock") = Some(name.to_string());
        self.released.store(false, Ordering::SeqCst);
    }

    fn unpark(&self) {
        self.released.store(true, Ordering::SeqCst);
        *self.park_for.lock().expect("park lock") = None;
        self.release.notify_one();
    }

    fn entered_calls(&self) -> usize {
        self.entered.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().expect("requests lock").clone()
    }

    fn note(&self, method: &str, path: &str, body: Option<Value>) {
        self.requests.lock().expect("requests lock").push(Recorded {
            method: method.to_string(),
            path: path.to_string(),
            body,
        });
    }

    /// What every mutating call does first: count the entry, park when this
    /// model was chosen, and record the request with its body.
    async fn enter(&self, method: &str, path: &str, name: &str, body: Value) {
        self.entered.fetch_add(1, Ordering::SeqCst);
        let parked = self
            .park_for
            .lock()
            .expect("park lock")
            .as_deref()
            .is_some_and(|target| target == name);
        while parked && !self.released.load(Ordering::SeqCst) {
            self.release.notified().await;
        }
        self.note(method, path, Some(body));
    }
}

impl OllamaApi for StubOllama {
    fn tags(&self) -> BoxFut<'_, Result<Vec<OllamaModel>, OllamaError>> {
        let answer = {
            let mut scripted = self.scripted.lock().expect("scripted lock");
            match scripted.pop_front() {
                Some(answer) => answer,
                None if !self.reachable => Err(OllamaError::Unreachable),
                None => Ok(self.live.lock().expect("live lock").clone()),
            }
        };
        self.note("GET", "/api/tags", None);
        Box::pin(async move { answer })
    }

    fn ps(&self) -> BoxFut<'_, Result<Vec<Loaded>, OllamaError>> {
        let loaded: Vec<Loaded> = self
            .loaded
            .lock()
            .expect("loaded lock")
            .iter()
            .map(|name| Loaded {
                name: name.clone(),
                size_vram: 0,
                size: 0,
                context_length: 0,
                expires_at: String::new(),
            })
            .collect();
        self.note("GET", "/api/ps", None);
        let reachable = self.reachable;
        Box::pin(async move {
            if reachable {
                Ok(loaded)
            } else {
                Err(OllamaError::Unreachable)
            }
        })
    }

    fn reachable(&self) -> BoxFut<'_, bool> {
        let reachable = self.reachable;
        Box::pin(async move { reachable })
    }

    fn delete(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        let name = name.to_string();
        Box::pin(async move {
            self.enter("DELETE", "/api/delete", &name, json!({"model": name}))
                .await;
            self.live
                .lock()
                .expect("live lock")
                .retain(|model| model.name != name);
            self.loaded
                .lock()
                .expect("loaded lock")
                .retain(|loaded| loaded != &name);
            Ok(())
        })
    }

    fn unload(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        let name = name.to_string();
        Box::pin(async move {
            self.enter(
                "POST",
                "/api/generate",
                &name,
                json!({"model": name, "keep_alive": 0}),
            )
            .await;
            self.loaded
                .lock()
                .expect("loaded lock")
                .retain(|loaded| loaded != &name);
            Ok(())
        })
    }

    fn load(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        let name = name.to_string();
        Box::pin(async move {
            self.enter(
                "POST",
                "/api/generate",
                &name,
                json!({"model": name, "keep_alive": "30m"}),
            )
            .await;
            let mut loaded = self.loaded.lock().expect("loaded lock");
            if !loaded.contains(&name) {
                loaded.push(name);
            }
            Ok(())
        })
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
    fn with_stub(stub: StubOllama) -> Self {
        let profile: System = serde_json::from_str(PROFILE).expect("case-103 profile parses");
        let root = temp_root();
        let paths = CookbookPaths::new(root.clone()).expect("temp paths");
        let store = Arc::new(Store::open(paths).expect("temp store"));
        let hardware = Arc::new(HardwareCache::new(
            Arc::new(FixedProbe(profile)),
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
            catalog_loaded: true,
            hf_token: None,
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
    ) -> (StatusCode, HeaderMap, String) {
        let mut request = Request::builder().method(method).uri(path);
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        request = request.header("x-nexus-service-key", SERVICE_KEY);
        let request = request
            .body(Body::from(body.unwrap_or("").as_bytes().to_vec()))
            .expect("request");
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
        let (status, _, body) = self.send(Method::GET, path, None).await;
        (status, body)
    }

    async fn post(&self, path: &str, payload: &str) -> (StatusCode, String) {
        let (status, _, body) = self.send(Method::POST, path, Some(payload)).await;
        (status, body)
    }

    async fn delete(&self, path: &str) -> (StatusCode, String) {
        let (status, _, body) = self.send(Method::DELETE, path, None).await;
        (status, body)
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
    let root =
        std::env::temp_dir().join(format!("nexus-cookbook-serve-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&root).expect("temp root");
    root
}

fn json_body(body: &str) -> Value {
    serde_json::from_str(body).expect("the answer is JSON")
}

async fn wait_for(condition: impl Fn() -> bool, label: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !condition() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {label}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// ── Selection ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn set_active_stores_the_full_tag() {
    let app = App::with_stub(StubOllama::with_tags(&[("qwen2.5-coder:3b", 0)]));

    // The short name the UI shows resolves to the one live tag, and the full
    // tag is what is stored and echoed.
    let (status, body) = app
        .post("/serve/active", r#"{"name":"qwen2.5-coder"}"#)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body),
        json!({"ok": true, "name": "qwen2.5-coder:3b"})
    );
    assert_eq!(
        app.store.active().await.as_deref(),
        Some("qwen2.5-coder:3b")
    );

    // An explicit tag is kept exactly as given.
    let (status, body) = app
        .post("/serve/active", r#"{"name":"qwen2.5-coder:3b"}"#)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body),
        json!({"ok": true, "name": "qwen2.5-coder:3b"})
    );
    assert_eq!(
        app.store.active().await.as_deref(),
        Some("qwen2.5-coder:3b")
    );
}

#[tokio::test]
async fn short_name_with_two_tags_is_409_with_candidates() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0), ("m:14b", 0)]));

    let (status, body) = app.post("/serve/active", r#"{"name":"m"}"#).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let value = json_body(&body);
    assert_eq!(value["detail"]["candidates"], json!(["m:7b", "m:14b"]));
    assert!(
        value["detail"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("ambiguous"),
        "the detail explains the ambiguity: {value}"
    );
    assert_eq!(
        app.store.active().await,
        None,
        "nothing is guessed or written"
    );
}

#[tokio::test]
async fn unknown_name_with_live_ollama_is_404() {
    let app = App::with_stub(StubOllama::with_tags(&[("qwen2.5-coder:3b", 0)]));

    let (status, _) = app.post("/serve/active", r#"{"name":"absent:1b"}"#).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(app.store.active().await, None);
}

#[tokio::test]
async fn offline_ollama_keeps_registered_selection_readable() {
    let app = App::with_stub(StubOllama::offline());
    app.seed_registry("nomic-embed-text:latest", json!({"repo_id": "x/y"}))
        .await;
    app.store
        .set_active(Some("qwen2.5-coder:3b"))
        .await
        .expect("seed active");

    // The stored selection stays readable with Ollama down.
    let (status, body) = app.get("/serve/active").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body), json!({"name": "qwen2.5-coder:3b"}));

    // A name already in the registry is accepted offline...
    let (status, body) = app
        .post("/serve/active", r#"{"name":"nomic-embed-text:latest"}"#)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body),
        json!({"ok": true, "name": "nomic-embed-text:latest"})
    );

    // ...and an unregistered one is not, because nothing can resolve it.
    let (status, _) = app.post("/serve/active", r#"{"name":"absent:1b"}"#).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        app.store.active().await.as_deref(),
        Some("nomic-embed-text:latest")
    );

    // Saved configuration remains readable offline too.
    let (status, body) = app.get("/serve/nomic-embed-text/config").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["backend"], "ollama");
}

// ── Configuration ──────────────────────────────────────────────────────────

#[tokio::test]
async fn config_roundtrip_drops_unknown_keys_and_reports_them() {
    let app = App::with_stub(StubOllama::with_tags(&[("qwen2.5-coder:3b", 0)]));

    let (status, body) = app
        .post(
            "/serve/qwen2.5-coder/config",
            r#"{"backend":"ollama","port":8000,"options":{"temperature":0.3,"not_a_flag":true}}"#,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let value = json_body(&body);
    assert_eq!(value["ok"], true);
    assert_eq!(value["rejected"], json!(["not_a_flag"]));
    let config = value["config"].clone();
    assert_eq!(config["backend"], "ollama");
    assert_eq!(config["port"], 8000);
    assert_eq!(config["options"]["temperature"], 0.3);
    assert_eq!(config["options"]["top_p"], 0.95, "defaults are kept");
    assert!(
        config["options"].get("not_a_flag").is_none(),
        "an unknown flag is dropped, not stored: {config}"
    );
    assert_eq!(
        config["options"].as_object().map(serde_json::Map::len),
        Some(17),
        "the seventeen schema flags, no more"
    );

    // The short name reads the same configuration back.
    let (status, body) = app.get("/serve/qwen2.5-coder/config").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body), config);

    // The full resolved tag is the registry key.
    let registry = app.store.registry().await;
    assert!(registry.0.contains_key("qwen2.5-coder:3b"));
    assert!(
        !registry.0.contains_key("qwen2.5-coder"),
        "the short name is never the stored key"
    );
}

// ── Removal ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn remove_registration_calls_api_delete_only() {
    let app = App::with_stub(StubOllama::with_tags(&[("nomic-embed-text:latest", 0)]));
    app.seed_registry(
        "nomic-embed-text:latest",
        json!({
            "repo_id": "x/y",
            "gguf": "m.gguf",
            "size_bytes": 1,
            "blob_digest": "sha256:abc",
            "local_sha256": "def",
        }),
    )
    .await;

    let (status, body) = app.delete("/serve/nomic-embed-text").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body),
        json!({"ok": true, "freed_bytes": 0, "removed": ["manifest(api)"]})
    );

    // Exactly one Ollama call mutates anything: the API delete for the full
    // resolved tag. No blob read, no manifest file, no other model.
    let deletes: Vec<Recorded> = app
        .ollama
        .requests()
        .into_iter()
        .filter(|request| request.method == "DELETE")
        .collect();
    assert_eq!(deletes.len(), 1, "one delete, against Ollama's API");
    assert_eq!(deletes[0].path, "/api/delete");
    assert_eq!(
        deletes[0]
            .body
            .as_ref()
            .and_then(|body| body["model"].as_str()),
        Some("nomic-embed-text:latest")
    );
    assert!(
        app.ollama.requests().iter().all(|request| {
            !request.path.starts_with("/api/blobs") && !request.path.contains("manifest")
        }),
        "Ollama's files are never touched directly"
    );

    // Nothing outside the state store: no freed bytes and no file-level
    // removal is ever claimed, and the registry entry is gone.
    assert_eq!(app.store.registry().await.0.len(), 0);
}

#[tokio::test]
async fn remove_clears_matching_active_but_not_others() {
    let app = App::with_stub(StubOllama::with_tags(&[("nomic-embed-text:latest", 0)]));
    app.seed_registry("nomic-embed-text:latest", json!({}))
        .await;
    app.store
        .set_active(Some("nomic-embed-text:latest"))
        .await
        .expect("seed active");

    let (status, _) = app.delete("/serve/nomic-embed-text").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        app.store.active().await,
        None,
        "the selection named the removed model"
    );

    let other = App::with_stub(StubOllama::with_tags(&[
        ("nomic-embed-text:latest", 0),
        ("qwen2.5-coder:3b", 0),
    ]));
    other
        .seed_registry("nomic-embed-text:latest", json!({}))
        .await;
    other.seed_registry("qwen2.5-coder:3b", json!({})).await;
    other
        .store
        .set_active(Some("qwen2.5-coder:3b"))
        .await
        .expect("seed active");

    let (status, _) = other.delete("/serve/nomic-embed-text").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        other.store.active().await.as_deref(),
        Some("qwen2.5-coder:3b"),
        "another model's selection is untouched"
    );
    assert_eq!(other.store.registry().await.0.len(), 1);
}

#[tokio::test]
async fn changed_target_between_resolve_and_remove_is_409() {
    // The first read sees the requested tag; the recheck before the mutation
    // sees it gone.
    let app = App::with_stub(StubOllama::scripted_tags(vec![
        Ok(vec![model("m:7b")]),
        Ok(vec![model("m:14b")]),
    ]));
    app.seed_registry("m:7b", json!({})).await;

    let (status, body) = app.delete("/serve/m:7b").await;
    assert_eq!(status, StatusCode::CONFLICT);
    let value = json_body(&body);
    assert!(
        value["detail"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("changed"),
        "the detail says the target changed: {value}"
    );
    assert!(
        app.ollama
            .requests()
            .iter()
            .all(|request| request.method != "DELETE"),
        "nothing is removed after the target changed"
    );
    assert!(
        app.store.registry().await.0.contains_key("m:7b"),
        "the registration is retained"
    );
}

// ── Load, unload and serialization ─────────────────────────────────────────

#[tokio::test]
async fn stop_and_start_preserve_registration() {
    let app = App::with_stub(StubOllama::with_tags(&[("qwen2.5-coder:3b", 0)]));
    app.seed_registry(
        "qwen2.5-coder:3b",
        json!({"repo_id": "x/y", "gguf": "m.gguf"}),
    )
    .await;
    let before = app.store.registry().await;

    let (status, body) = app.post("/serve/qwen2.5-coder/stop", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body), json!({"ok": true, "loaded": false}));

    let (status, body) = app.post("/serve/qwen2.5-coder/start", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body), json!({"ok": true, "loaded": true}));

    assert_eq!(
        app.store.registry().await,
        before,
        "start and stop never change the registration"
    );

    // Both operations act on the full resolved tag, with Ollama's keep_alive.
    let generates: Vec<Value> = app
        .ollama
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST" && request.path == "/api/generate")
        .filter_map(|request| request.body)
        .collect();
    assert_eq!(generates.len(), 2);
    assert_eq!(generates[0]["model"], "qwen2.5-coder:3b");
    assert_eq!(generates[0]["keep_alive"], json!(0));
    assert_eq!(generates[1]["model"], "qwen2.5-coder:3b");
    assert_eq!(generates[1]["keep_alive"], "30m");
}

#[tokio::test]
async fn one_model_operations_never_overlap() {
    let app = Arc::new(App::with_stub(StubOllama::with_tags(&[
        ("m:7b", 0),
        ("n:1b", 0),
    ])));
    app.ollama.park_on("m:7b");

    let first_app = Arc::clone(&app);
    let first = tokio::spawn(async move { first_app.post("/serve/m:7b/stop", "").await });
    wait_for(
        || app.ollama.entered_calls() == 1,
        "the first stop to reach Ollama",
    )
    .await;

    // Same model: must wait for the first operation's key.
    let second_app = Arc::clone(&app);
    let second = tokio::spawn(async move { second_app.post("/serve/m:7b/start", "").await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        app.ollama.entered_calls(),
        1,
        "a second operation for the same model entered while the first held it"
    );

    // A different model is not behind that key.
    let other_app = Arc::clone(&app);
    let other = tokio::spawn(async move { other_app.post("/serve/n:1b/stop", "").await });
    wait_for(
        || app.ollama.entered_calls() == 2,
        "a different model to enter immediately",
    )
    .await;

    app.ollama.unpark();
    assert_eq!(first.await.expect("task").0, StatusCode::OK);
    assert_eq!(second.await.expect("task").0, StatusCode::OK);
    assert_eq!(other.await.expect("task").0, StatusCode::OK);
    assert_eq!(
        app.ollama.entered_calls(),
        3,
        "the waiting operation ran once the key was released"
    );
}

// ── The ten recorded Python extras (125–134) ────────────────────────────────

const EXTRA_125: &str =
    include_str!("../../../rust/app-cases-stage4/http/125-cookbook-serve-active-set-full-tag.body");
const EXTRA_126: &str =
    include_str!("../../../rust/app-cases-stage4/http/126-cookbook-serve-active-get.body");
const EXTRA_127: &str =
    include_str!("../../../rust/app-cases-stage4/http/127-cookbook-serve-config-set-filtered.body");
const EXTRA_128: &str =
    include_str!("../../../rust/app-cases-stage4/http/128-cookbook-serve-config-get.body");
const EXTRA_129: &str =
    include_str!("../../../rust/app-cases-stage4/http/129-cookbook-serve-stop.body");
const EXTRA_130: &str =
    include_str!("../../../rust/app-cases-stage4/http/130-cookbook-serve-start.body");
const EXTRA_131: &str =
    include_str!("../../../rust/app-cases-stage4/http/131-cookbook-serve-running-loaded.body");
const EXTRA_132: &str =
    include_str!("../../../rust/app-cases-stage4/http/132-cookbook-serve-delete-removes-api.body");
const EXTRA_133: &str =
    include_str!("../../../rust/app-cases-stage4/http/133-cookbook-serve-command-sglang.body");
const EXTRA_134: &str =
    include_str!("../../../rust/app-cases-stage4/http/134-cookbook-download-invalid-include.body");

/// The recordings were made in one flow order against the stub with both
/// models listed and empty state, so this test runs them the same way and
/// compares each answer byte for byte (compact JSON, Python's key order).
#[tokio::test]
async fn recorded_extras_match_python_bodies() {
    let app = App::with_stub(StubOllama::with_tags(&[
        ("qwen2.5-coder:3b", 0),
        ("nomic-embed-text:latest", 0),
    ]));

    let (status, body) = app
        .post("/serve/active", r#"{"name":"qwen2.5-coder:3b"}"#)
        .await;
    assert_eq!(status, StatusCode::OK, "125");
    assert_eq!(body, EXTRA_125, "125");

    let (status, body) = app.get("/serve/active").await;
    assert_eq!(status, StatusCode::OK, "126");
    assert_eq!(body, EXTRA_126, "126");

    let (status, body) = app
        .post(
            "/serve/qwen2.5-coder/config",
            r#"{"backend":"ollama","port":8000,"options":{"temperature":0.3,"not_a_flag":true}}"#,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "127");
    assert_eq!(body, EXTRA_127, "127");

    let (status, body) = app.get("/serve/qwen2.5-coder/config").await;
    assert_eq!(status, StatusCode::OK, "128");
    assert_eq!(body, EXTRA_128, "128");

    let (status, body) = app.post("/serve/qwen2.5-coder/stop", "").await;
    assert_eq!(status, StatusCode::OK, "129");
    assert_eq!(body, EXTRA_129, "129");

    let (status, body) = app.post("/serve/qwen2.5-coder/start", "").await;
    assert_eq!(status, StatusCode::OK, "130");
    assert_eq!(body, EXTRA_130, "130");

    let (status, body) = app.get("/serve/running").await;
    assert_eq!(status, StatusCode::OK, "131");
    assert_eq!(body, EXTRA_131, "131");

    let (status, body) = app.delete("/serve/nomic-embed-text").await;
    assert_eq!(status, StatusCode::OK, "132");
    assert_eq!(body, EXTRA_132, "132");

    let (status, body) = app
        .get("/serve/qwen2.5-coder/command?backend=sglang&port=8080")
        .await;
    assert_eq!(status, StatusCode::OK, "133");
    assert_eq!(body, EXTRA_133, "133");

    let (status, body) = app
        .post("/download", r#"{"repo_id":"a/b","include":"bad include"}"#)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "134");
    assert_eq!(body, EXTRA_134, "134");
}

// ── Configuration resolution and offline reads ─────────────────────────────

fn config_with(temperature: Value) -> Value {
    json!({"config": {"backend": "ollama", "port": 8000, "options": {"temperature": temperature}}})
}

#[tokio::test]
async fn unique_live_tag_reads_the_full_saved_config_over_a_legacy_short_key() {
    let app = App::with_stub(StubOllama::with_tags(&[("qwen2.5-coder:3b", 0)]));
    app.seed_registry("qwen2.5-coder:3b", config_with(json!(0.4)))
        .await;
    app.seed_registry("qwen2.5-coder", config_with(json!(0.2)))
        .await;

    let (status, body) = app.get("/serve/qwen2.5-coder/config").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body)["options"]["temperature"],
        json!(0.4),
        "the one live tag's entry wins over a legacy short key"
    );
}

#[tokio::test]
async fn legacy_short_key_is_used_only_for_a_unique_live_tag() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0)]));
    app.seed_registry("m", config_with(json!(0.2))).await;

    let (status, body) = app.get("/serve/m/config").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body)["options"]["temperature"],
        json!(0.2),
        "the legacy short entry is the one tag it can mean now"
    );
}

#[tokio::test]
async fn ambiguous_legacy_short_config_is_409() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0), ("m:14b", 0)]));
    app.seed_registry("m", config_with(json!(0.2))).await;

    let (status, body) = app.get("/serve/m/config").await;
    assert_eq!(status, StatusCode::CONFLICT);
    let value = json_body(&body);
    assert_eq!(value["detail"]["candidates"], json!(["m:7b", "m:14b"]));
    assert!(
        value.get("options").is_none(),
        "an ambiguous short key never reads a stored config: {value}"
    );
}

#[tokio::test]
async fn exact_tag_wins_over_a_legacy_short_entry() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0)]));
    app.seed_registry("m", config_with(json!(0.2))).await;
    app.seed_registry("m:7b", config_with(json!(0.4))).await;

    for path in ["/serve/m:7b/config", "/serve/m/config"] {
        let (status, body) = app.get(path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(
            json_body(&body)["options"]["temperature"],
            json!(0.4),
            "{path}"
        );
    }
}

#[tokio::test]
async fn offline_reads_saved_config_and_refuses_ollama_writes() {
    let app = App::with_stub(StubOllama::offline());
    app.seed_registry(
        "nomic-embed-text:latest",
        json!({"config": {"backend": "sglang", "port": 8080, "options": {"num_ctx": 8192}}}),
    )
    .await;

    // A stored configuration is readable with Ollama down, by its exact key.
    let (status, body) = app.get("/serve/nomic-embed-text:latest/config").await;
    assert_eq!(status, StatusCode::OK);
    let value = json_body(&body);
    assert_eq!(value["backend"], "sglang");
    assert_eq!(value["options"]["num_ctx"], json!(8192));

    // An unknown name still reads the RC3 defaults, never an error.
    let (status, body) = app.get("/serve/absent:1b/config").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["backend"], "ollama");

    // A registered name may be configured offline (registry only).
    let (status, body) = app
        .post(
            "/serve/nomic-embed-text:latest/config",
            r#"{"options":{"temperature":0.1},"backend":"ollama","port":8000}"#,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body)["config"]["options"]["temperature"],
        json!(0.1)
    );

    // An unregistered name cannot be: nothing can resolve it.
    let (status, _) = app.post("/serve/absent:1b/config", "{}").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Ollama writes are refused offline, and nothing was even attempted.
    let (status, _) = app.post("/serve/nomic-embed-text:latest/stop", "").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let (status, _) = app.post("/serve/nomic-embed-text:latest/start", "").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let (status, _) = app.delete("/serve/nomic-embed-text").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(
        app.ollama
            .requests()
            .iter()
            .all(|request| { request.method != "DELETE" && request.path != "/api/generate" }),
        "an offline write never reaches Ollama"
    );
}

// ── Selection and removal under concurrency ────────────────────────────────

#[tokio::test]
async fn remove_keeps_another_selection_even_with_the_same_base() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0), ("m:14b", 0)]));
    app.seed_registry("m:7b", json!({})).await;
    app.store
        .set_active(Some("m:14b"))
        .await
        .expect("seed active");

    let (status, _) = app.delete("/serve/m:7b").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        app.store.active().await.as_deref(),
        Some("m:14b"),
        "another tag of the same base is a different selection"
    );

    // The conditional clear is one state-lock decision.
    assert!(
        !app.store
            .clear_active_if(|name| name == "nope")
            .await
            .expect("clear"),
        "a non-matching condition clears nothing"
    );
    assert_eq!(app.store.active().await.as_deref(), Some("m:14b"));

    // A legacy short selection (the label the user saw) does clear.
    let legacy = App::with_stub(StubOllama::with_tags(&[("m:7b", 0)]));
    legacy.seed_registry("m:7b", json!({})).await;
    legacy
        .store
        .set_active(Some("m"))
        .await
        .expect("seed active");
    let (status, _) = legacy.delete("/serve/m:7b").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(legacy.store.active().await, None);
}

#[tokio::test]
async fn concurrent_selections_leave_a_valid_active() {
    let app = Arc::new(App::with_stub(StubOllama::with_tags(&[
        ("m:7b", 0),
        ("n:1b", 0),
    ])));

    let one = {
        let app = Arc::clone(&app);
        tokio::spawn(async move { app.post("/serve/active", r#"{"name":"m:7b"}"#).await })
    };
    let two = {
        let app = Arc::clone(&app);
        tokio::spawn(async move { app.post("/serve/active", r#"{"name":"n:1b"}"#).await })
    };
    assert_eq!(one.await.expect("task").0, StatusCode::OK);
    assert_eq!(two.await.expect("task").0, StatusCode::OK);

    let stored = app.store.active().await;
    assert!(
        matches!(stored.as_deref(), Some("m:7b") | Some("n:1b")),
        "one whole selection wins, never a torn write: {stored:?}"
    );
}

#[tokio::test]
async fn intervening_ambiguity_before_delete_is_409() {
    let app = App::with_stub(StubOllama::scripted_tags(vec![
        Ok(vec![model("m:7b")]),
        Ok(vec![model("m:7b"), model("m:14b")]),
    ]));
    app.seed_registry("m:7b", json!({})).await;

    let (status, body) = app.delete("/serve/m").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        json_body(&body)["detail"]["candidates"],
        json!(["m:7b", "m:14b"])
    );
    assert!(
        app.ollama
            .requests()
            .iter()
            .all(|request| request.method != "DELETE")
    );
    assert!(app.store.registry().await.0.contains_key("m:7b"));
}

// ── Fix round 1: backend case, digests, legacy association ─────────────────

#[tokio::test]
async fn backend_is_stored_and_reported_lowercase() {
    let app = App::with_stub(StubOllama::with_tags(&[("qwen2.5-coder:3b", 0)]));
    for (requested, expected) in [("OLLAMA", "ollama"), ("SgLang", "sglang"), ("vLLM", "vllm")] {
        let payload = json!({"backend": requested, "port": 8080, "options": {}}).to_string();
        let (status, body) = app.post("/serve/qwen2.5-coder/config", &payload).await;
        assert_eq!(status, StatusCode::OK, "{requested}");
        assert_eq!(
            json_body(&body)["config"]["backend"],
            expected,
            "POST {requested}"
        );

        let (status, body) = app.get("/serve/qwen2.5-coder/config").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            json_body(&body)["backend"],
            expected,
            "GET after {requested}"
        );

        let registry = app.store.registry().await;
        let entry = registry
            .0
            .get("qwen2.5-coder:3b")
            .expect("the resolved tag is the stored key");
        assert_eq!(
            entry["config"]["backend"], expected,
            "stored backend after {requested}"
        );
    }
}

#[tokio::test]
async fn same_tag_with_a_different_digest_is_409_before_any_mutation() {
    let app = App::with_stub(StubOllama::scripted_tags(vec![
        Ok(vec![model_with_digest("m:7b", "sha256:aaaa")]),
        Ok(vec![model_with_digest("m:7b", "sha256:bbbb")]),
    ]));
    app.seed_registry("m:7b", json!({"repo_id": "x/y"})).await;

    let (status, body) = app.delete("/serve/m:7b").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        json_body(&body)["detail"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("changed")
    );
    assert!(
        app.ollama
            .requests()
            .iter()
            .all(|request| request.method != "DELETE"),
        "nothing is removed after the digest changed"
    );
    assert_eq!(app.store.registry().await.0.len(), 1);

    // A digest that was known and is now missing is also a replacement.
    let app = App::with_stub(StubOllama::scripted_tags(vec![
        Ok(vec![model_with_digest("m:7b", "sha256:aaaa")]),
        Ok(vec![model("m:7b")]),
    ]));
    app.seed_registry("m:7b", json!({})).await;

    let (status, _) = app.post("/serve/m:7b/stop", "").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        app.ollama
            .requests()
            .iter()
            .all(|request| request.path != "/api/generate"),
        "no load or unload is attempted"
    );
    assert_eq!(app.store.registry().await.0.len(), 1);
}

#[tokio::test]
async fn exact_tag_reads_the_only_legacy_config_for_its_base() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0)]));
    app.seed_registry("m", config_with(json!(0.2))).await;

    for path in ["/serve/m:7b/config", "/serve/m/config"] {
        let (status, body) = app.get(path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(
            json_body(&body)["options"]["temperature"],
            json!(0.2),
            "{path}"
        );
    }
}

#[tokio::test]
async fn a_sibling_does_not_inherit_the_legacy_config() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0), ("m:14b", 0)]));
    app.seed_registry("m", config_with(json!(0.2))).await;
    app.seed_registry("m:14b", config_with(json!(0.4))).await;

    // The full-tag entry of the other sibling is read only by its own tag.
    let (status, body) = app.get("/serve/m:14b/config").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["options"]["temperature"], json!(0.4));

    // The sibling without an entry reads the defaults, not the legacy key.
    let (status, body) = app.get("/serve/m:7b/config").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body)["options"]["temperature"],
        json!(0.6),
        "defaults, never the ambiguous legacy options"
    );
}

#[tokio::test]
async fn removing_one_of_two_tags_keeps_the_legacy_metadata_and_selection() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0), ("m:14b", 0)]));
    app.seed_registry("m:7b", json!({})).await;
    app.seed_registry("m", config_with(json!(0.2))).await;
    app.store.set_active(Some("m")).await.expect("seed active");

    let (status, _) = app.delete("/serve/m:7b").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        app.store.active().await.as_deref(),
        Some("m"),
        "the legacy label can still mean the surviving sibling"
    );
    let registry = app.store.registry().await;
    assert!(!registry.0.contains_key("m:7b"));
    assert!(
        registry.0.contains_key("m"),
        "the legacy key is kept while a sibling exists"
    );
}

#[tokio::test]
async fn removing_the_only_tag_clears_its_legacy_metadata_and_selection() {
    let app = App::with_stub(StubOllama::with_tags(&[("m:7b", 0)]));
    app.seed_registry("m:7b", json!({})).await;
    app.seed_registry("m", config_with(json!(0.2))).await;
    app.store.set_active(Some("m")).await.expect("seed active");

    let (status, _) = app.delete("/serve/m:7b").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(app.store.active().await, None);
    assert_eq!(
        app.store.registry().await.0.len(),
        0,
        "no stale legacy metadata is left behind"
    );
}
