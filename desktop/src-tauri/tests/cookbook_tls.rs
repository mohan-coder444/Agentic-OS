// The read-only TLS listener the Docker agent talks to (Stage 4), its
// certificate material and the gate in front of it.
//
// Everything runs on loopback with throwaway certificates in temp folders: the
// real `cookbook_router` behind `read_only_router`, a pinned case-103 hardware
// profile and an Ollama client pointed at a closed port, so no test needs
// PowerShell, network, Ollama or Docker.
//
// The client side is the agent: `tokio_rustls` with a root store built from the
// generated `cert.pem`, exactly what `NODE_EXTRA_CA_CERTS` gives Node. A
// handshake that fails means no request was written, so a failed handshake is
// also the proof that the service key never left the process.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tower::ServiceExt as _;

use nexus_desktop::core::cookbook::fit::System;
use nexus_desktop::core::cookbook::hardware::{
    CACHE_TTL, FixedProbe, HardwareCache, PROBE_TIMEOUT,
};
use nexus_desktop::core::cookbook::ollama::{HttpOllama, OllamaApi};
use nexus_desktop::core::cookbook::paths::CookbookPaths;
use nexus_desktop::core::cookbook::routes::{CookbookContext, cookbook_router};
use nexus_desktop::core::cookbook::state::Store;
use nexus_desktop::core::cookbook::tls::{
    RENEW_BEFORE, TlsMaterial, VALIDITY, certificate_der, ensure_material, ensure_material_at,
    read_only_router,
};
use nexus_desktop::gateway::config::Secret;
use nexus_desktop::server::{
    TLS_MAX_CONNECTIONS, TlsServerLimits, serve_tls_router, serve_tls_router_with,
};

const SERVICE_KEY: &str = "test-service-key-0123456789abcdef01";
const PROFILE: &str = include_str!("../../../rust/stage4/profiles/case-103.json");

// ── Temporary folders ──────────────────────────────────────────────────────

/// A folder under the system temp directory that removes itself.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("nexus-tls-{tag}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("temp folder");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ── The router under test ──────────────────────────────────────────────────

/// A port that nothing listens on: the Ollama client fails fast and the route
/// tests never depend on a model being served.
fn closed_port() -> u16 {
    let listener =
        std::net::TcpListener::bind(("127.0.0.1", 0)).expect("an ephemeral port to borrow");
    listener.local_addr().expect("bound address").port()
}

/// The real Cookbook router — the service key checked before any body — with
/// the read-only gate wrapped around it, over a temp store and the pinned
/// case-103 profile.
async fn read_only_cookbook(dir: &Path) -> (Router, Arc<Store>) {
    let paths = CookbookPaths::new(dir.join("state")).expect("state paths");
    let store = Arc::new(Store::open(paths).expect("state store"));
    let profile: System = serde_json::from_str(PROFILE).expect("case-103 profile parses");
    let hardware = Arc::new(HardwareCache::new(
        Arc::new(FixedProbe(profile)),
        CACHE_TTL,
        PROBE_TIMEOUT,
        Arc::new(Instant::now),
    ));
    let ollama: Arc<dyn OllamaApi> = Arc::new(HttpOllama::loopback(closed_port()));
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
    (read_only_router(router), store)
}

// ── The agent's side of the connection ─────────────────────────────────────

/// A root store holding exactly the generated leaf, as `NODE_EXTRA_CA_CERTS`
/// would hand it to Node.
fn roots(material: &TlsMaterial) -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(
            certificate_der(&material.cert_pem).expect("the generated certificate is PEM"),
        ))
        .expect("the generated certificate is a trust anchor");
    roots
}

/// The agent's client: TLS 1.2 or 1.3 with the ring provider and only the
/// given roots. rustls deprecated the ring constructor for lacking
/// post-quantum algorithms; ring is the only provider this build has.
fn connector(roots: rustls::RootCertStore) -> TlsConnector {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS 1.2 and 1.3 are available")
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

async fn connect(
    host: &str,
    port: u16,
    roots: &rustls::RootCertStore,
) -> std::io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
    let stream = TcpStream::connect((host, port)).await?;
    let name = rustls::pki_types::ServerName::try_from("localhost")
        .expect("localhost is a server name")
        .to_owned();
    connector(roots.clone()).connect(name, stream).await
}

/// One HTTP/1.1 request over an established TLS stream, read to EOF.
async fn get(
    mut stream: tokio_rustls::client::TlsStream<TcpStream>,
    port: u16,
    path: &str,
    key: Option<&str>,
) -> String {
    let mut request =
        format!("GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n");
    if let Some(key) = key {
        request.push_str(&format!("x-nexus-service-key: {key}\r\n"));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .expect("the request is written");
    let mut response = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut response)).await;
    String::from_utf8_lossy(&response).into_owned()
}

fn status_line(response: &str) -> &str {
    response.lines().next().unwrap_or_default()
}

/// Reads until the response head ends, or the deadline passes. Used where the
/// request declares a body that is deliberately never sent: a server that read
/// the body first could not answer in time.
async fn read_head(
    stream: &mut tokio_rustls::client::TlsStream<TcpStream>,
    deadline: Duration,
) -> String {
    let mut response = Vec::new();
    let mut buffer = [0u8; 512];
    let _ = tokio::time::timeout(deadline, async {
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    response.extend_from_slice(&buffer[..read]);
                    if response.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
            }
        }
    })
    .await;
    String::from_utf8_lossy(&response).into_owned()
}

fn response_body(response: &str) -> &str {
    response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or_default()
}

async fn got(host: &str, port: u16, material: &TlsMaterial, path: &str) -> String {
    let stream = connect(host, port, &roots(material))
        .await
        .unwrap_or_else(|error| panic!("{host} handshake: {error}"));
    get(stream, port, path, Some(SERVICE_KEY)).await
}

// ── Certificate material ───────────────────────────────────────────────────

#[tokio::test]
async fn material_is_generated_once_and_reused() {
    let dir = TempDir::new("reuse");
    let first = ensure_material(dir.path()).expect("the first call generates");
    let cert = std::fs::read(dir.path().join("cert.pem")).expect("cert.pem");
    let key = std::fs::read(dir.path().join("key.pem")).expect("key.pem");
    assert_eq!(cert, first.cert_pem.as_bytes());
    assert!(
        key.starts_with(b"-----BEGIN PRIVATE KEY-----"),
        "the key is PEM"
    );

    // A long time later, still well inside ten years: the files are reused
    // byte for byte, not regenerated.
    let later = ensure_material_at(
        dir.path(),
        SystemTime::now() + Duration::from_secs(9 * 365 * 24 * 60 * 60),
    )
    .expect("the second call reuses");
    assert_eq!(later.cert_pem, first.cert_pem);
    assert_eq!(later.key_der, first.key_der);
    assert_eq!(
        std::fs::read(dir.path().join("cert.pem")).expect("cert.pem"),
        cert.as_slice()
    );
    assert_eq!(
        std::fs::read(dir.path().join("key.pem")).expect("key.pem"),
        key.as_slice()
    );
}

#[tokio::test]
async fn material_regenerates_when_near_expiry() {
    let dir = TempDir::new("renew");
    let now = SystemTime::now();
    let first = ensure_material_at(dir.path(), now).expect("the first call generates");

    // Ten days before the leaf expires it is inside the renewal window.
    let late = now + VALIDITY - Duration::from_secs(10 * 24 * 60 * 60);
    assert!(RENEW_BEFORE > Duration::from_secs(10 * 24 * 60 * 60));
    let renewed = ensure_material_at(dir.path(), late).expect("the near-expiry call renews");
    assert_ne!(renewed.cert_pem, first.cert_pem);
    assert_ne!(renewed.key_der, first.key_der);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("cert.pem")).expect("cert.pem"),
        renewed.cert_pem
    );

    // The renewed material is fresh for another ten years and is reused.
    let again = ensure_material_at(dir.path(), late + Duration::from_secs(24 * 60 * 60))
        .expect("the renewed material is reused");
    assert_eq!(again.cert_pem, renewed.cert_pem);
    assert_eq!(again.key_der, renewed.key_der);
}

#[test]
fn concurrent_material_provisioning_agrees_on_one_pair() {
    let dir = TempDir::new("concurrent");
    const CALLERS: usize = 8;
    let barrier = Arc::new(std::sync::Barrier::new(CALLERS));
    let materials: Vec<TlsMaterial> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..CALLERS)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                let path = dir.path();
                scope.spawn(move || {
                    barrier.wait();
                    ensure_material(path).expect("concurrent provisioning")
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("caller thread"))
            .collect()
    });

    let first = &materials[0];
    assert!(
        materials.iter().all(
            |material| material.cert_pem == first.cert_pem && material.key_der == first.key_der
        ),
        "every concurrent caller must receive the same pair"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("cert.pem")).expect("cert.pem"),
        first.cert_pem
    );

    // The pair left on disk is the agreed pair: a later call reuses it
    // instead of replacing a mismatched cert/key left by racing writers.
    let after = ensure_material(dir.path()).expect("the settled material is reused");
    assert_eq!(after.cert_pem, first.cert_pem);
    assert_eq!(after.key_der, first.key_der);
}

// ── The listener ───────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn tls_listener_serves_on_both_loopbacks() {
    let dir = TempDir::new("both");
    let material = ensure_material(dir.path()).expect("material");
    let (router, store) = read_only_cookbook(dir.path()).await;
    store
        .set_active(Some("qwen2.5-coder:3b"))
        .await
        .expect("active selection");
    let server = serve_tls_router(router, 0, &material)
        .await
        .expect("the TLS listener binds both loopbacks");
    let port = server.port();

    for host in ["127.0.0.1", "::1"] {
        let response = got(host, port, &material, "/serve/active").await;
        assert!(status_line(&response).contains("200"), "{host}: {response}");
        assert_eq!(
            response_body(&response),
            r#"{"name":"qwen2.5-coder:3b"}"#,
            "{host}"
        );
    }
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tls_rejects_plain_http() {
    let dir = TempDir::new("plaintext");
    let material = ensure_material(dir.path()).expect("material");
    let (router, _store) = read_only_cookbook(dir.path()).await;
    let server = serve_tls_router(router, 0, &material)
        .await
        .expect("the TLS listener binds");
    let port = server.port();

    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("the port is open");
    stream
        .write_all(b"GET /serve/active HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .expect("the plaintext request is written");
    // The listener must either close the socket or answer with a TLS alert /
    // garbage; the one thing it must never do is speak HTTP. A zero-byte read is
    // a close, and only counts as a failure if it never arrives within 2 s.
    let mut buffer = [0u8; 256];
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buffer)).await;
    match read {
        Err(_) => panic!("a plaintext client was neither answered nor closed within 2 s"),
        Ok(Ok(0)) => {}
        Ok(Ok(read)) => {
            let text = String::from_utf8_lossy(&buffer[..read]);
            assert!(
                !text.contains("HTTP/1.1"),
                "plaintext must never be served: {text:?}"
            );
        }
        // A reset is a rejection as well.
        Ok(Err(_)) => {}
    }
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tls_rejects_a_client_that_trusts_a_different_cert() {
    let dir = TempDir::new("wrong-root");
    let material = ensure_material(dir.path()).expect("material");
    let other_dir = TempDir::new("wrong-root-other");
    let other = ensure_material(other_dir.path()).expect("other material");
    let (router, _store) = read_only_cookbook(dir.path()).await;
    let server = serve_tls_router(router, 0, &material)
        .await
        .expect("the TLS listener binds");

    let attempt = connect("127.0.0.1", server.port(), &roots(&other)).await;
    assert!(
        attempt.is_err(),
        "a client that trusts another certificate must fail the handshake"
    );
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn key_still_required_on_tls() {
    let dir = TempDir::new("key");
    let material = ensure_material(dir.path()).expect("material");
    let (router, _store) = read_only_cookbook(dir.path()).await;
    let server = serve_tls_router(router, 0, &material)
        .await
        .expect("the TLS listener binds");
    let port = server.port();

    let stream = connect("127.0.0.1", port, &roots(&material))
        .await
        .expect("handshake");
    let response = get(stream, port, "/serve/active", None).await;
    assert!(status_line(&response).contains("403"), "{response}");
    assert!(response_body(&response).contains("FORBIDDEN"), "{response}");

    let response = got("127.0.0.1", port, &material, "/serve/active").await;
    assert!(status_line(&response).contains("200"), "{response}");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn blocked_path_without_key_over_tls_is_404() {
    let dir = TempDir::new("blocked-over-tls");
    let material = ensure_material(dir.path()).expect("material");
    let (router, _store) = read_only_cookbook(dir.path()).await;
    let server = serve_tls_router(router, 0, &material)
        .await
        .expect("the TLS listener binds");
    let port = server.port();

    // A blocked path answers the gate's 404 whether or not the key is there:
    // the read-only decision comes before the key check.
    for key in [None, Some(SERVICE_KEY)] {
        let stream = connect("127.0.0.1", port, &roots(&material))
            .await
            .expect("handshake");
        let response = get(stream, port, "/system", key).await;
        assert!(status_line(&response).contains("404"), "{response}");
        assert_eq!(response_body(&response), r#"{"detail":"Not Found"}"#);
    }
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn allowed_path_without_key_over_tls_is_403_without_reading_a_body() {
    let dir = TempDir::new("no-key-body");
    let material = ensure_material(dir.path()).expect("material");
    let (router, _store) = read_only_cookbook(dir.path()).await;
    let server = serve_tls_router(router, 0, &material)
        .await
        .expect("the TLS listener binds");
    let port = server.port();

    let mut stream = connect("127.0.0.1", port, &roots(&material))
        .await
        .expect("handshake");
    // The head declares a body that is never sent. The key check runs before
    // any body is read, so the 403 still arrives within the deadline.
    stream
        .write_all(
            format!(
                "GET /serve/active HTTP/1.1\r\nHost: localhost:{port}\r\nContent-Length: 10\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .expect("the request head is written");
    let response = read_head(&mut stream, Duration::from_secs(2)).await;
    assert!(status_line(&response).contains("403"), "{response}");
    assert!(response_body(&response).contains("FORBIDDEN"), "{response}");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tls_server_url_is_https() {
    let dir = TempDir::new("url");
    let material = ensure_material(dir.path()).expect("material");
    let (router, _store) = read_only_cookbook(dir.path()).await;
    let server = serve_tls_router(router, 0, &material)
        .await
        .expect("the TLS listener binds");
    assert_eq!(server.url(), format!("https://localhost:{}", server.port()));
    server.shutdown().await;
}

// ── The read-only gate ─────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn read_only_router_blocks_mutations_and_downloads() {
    let dir = TempDir::new("gate");
    let (router, store) = read_only_cookbook(dir.path()).await;
    store
        .set_active(Some("qwen2.5-coder:3b"))
        .await
        .expect("active selection");

    for (method, path) in [
        (Method::POST, "/serve/active"),
        (Method::POST, "/serve/models"),
        (Method::POST, "/serve/qwen2.5-coder:3b/config"),
        (Method::DELETE, "/serve/qwen2.5-coder:3b"),
        (Method::DELETE, "/downloaded/library%2Fqwen"),
        (Method::GET, "/system"),
        (Method::GET, "/models"),
        (Method::GET, "/cached"),
        (Method::GET, "/downloads"),
        (Method::GET, "/serve/options/schema"),
        (Method::GET, "/serve/running"),
        (Method::GET, "/serve/qwen2.5-coder:3b/command"),
        (Method::GET, "/serve"),
        (Method::GET, "/api"),
        (Method::GET, "/unknown"),
    ] {
        let request = Request::builder()
            .method(method.clone())
            .uri(path)
            .header("x-nexus-service-key", SERVICE_KEY)
            .body(Body::empty())
            .expect("request");
        let response = router.clone().oneshot(request).await.expect("infallible");
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "{method} {path} must be refused"
        );
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json"),
            "{method} {path}"
        );
        let body = to_bytes(response.into_body(), 4096).await.expect("body");
        assert_eq!(
            body.as_ref(),
            br#"{"detail":"Not Found"}"#,
            "{method} {path}"
        );
    }

    // The three reads the agent needs pass through, with the key.
    for path in [
        "/serve/models",
        "/serve/active",
        "/serve/qwen2.5-coder%3A3b/config",
    ] {
        let request = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header("x-nexus-service-key", SERVICE_KEY)
            .body(Body::empty())
            .expect("request");
        let response = router.clone().oneshot(request).await.expect("infallible");
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }
}

// ── Port ownership and pinned material ─────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_listener_taking_over_the_port_after_close_is_refused_by_the_old_pin() {
    let dir = TempDir::new("takeover");
    let first_material = ensure_material(dir.path()).expect("first material");
    let other_dir = TempDir::new("takeover-other");
    let second_material = ensure_material(other_dir.path()).expect("second material");
    let (router, store) = read_only_cookbook(dir.path()).await;
    store
        .set_active(Some("qwen2.5-coder:3b"))
        .await
        .expect("active selection");

    let first = serve_tls_router(router.clone(), 0, &first_material)
        .await
        .expect("first listener");
    let port = first.port();
    let response = got("127.0.0.1", port, &first_material, "/serve/active").await;
    assert!(status_line(&response).contains("200"), "{response}");
    first.shutdown().await;

    let replacement = serve_tls_router(router, port, &second_material)
        .await
        .expect("the port is free once the first listener closed");
    assert_eq!(replacement.port(), port);

    // The pinned client refuses the substitute's identity, so the service key
    // is never sent to it.
    let attempt = connect("127.0.0.1", port, &roots(&first_material)).await;
    assert!(
        attempt.is_err(),
        "a client pinned to the old certificate must reject the substitute"
    );
    replacement.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn regenerated_material_fails_a_client_pinned_to_the_old_cert_until_it_reloads() {
    let dir = TempDir::new("pinned");
    let now = SystemTime::now();
    // Issued almost ten years ago: still valid, but inside the renewal window.
    let issued = now - (VALIDITY - Duration::from_secs(10 * 24 * 60 * 60));
    let old = ensure_material_at(dir.path(), issued).expect("first material");
    let (router, _store) = read_only_cookbook(dir.path()).await;

    let first = serve_tls_router(router.clone(), 0, &old)
        .await
        .expect("first listener");
    let port = first.port();
    let response = got("127.0.0.1", port, &old, "/serve/active").await;
    assert!(status_line(&response).contains("200"), "{response}");
    first.shutdown().await;

    // At the present the folder's certificate is inside the renewal window, so
    // the next call replaces it.
    let renewed = ensure_material_at(dir.path(), now).expect("renewed material");
    assert_ne!(renewed.cert_pem, old.cert_pem);
    let second = serve_tls_router(router, port, &renewed)
        .await
        .expect("second listener");
    assert!(connect("127.0.0.1", port, &roots(&old)).await.is_err());
    let response = got("127.0.0.1", port, &renewed, "/serve/active").await;
    assert!(status_line(&response).contains("200"), "{response}");
    second.shutdown().await;
}

// ── Bounds: silence and connection count ───────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn handshake_timeout_drops_a_silent_client() {
    let dir = TempDir::new("silent");
    let material = ensure_material(dir.path()).expect("material");
    let (router, _store) = read_only_cookbook(dir.path()).await;
    let server = serve_tls_router(router, 0, &material)
        .await
        .expect("the TLS listener binds");
    let port = server.port();

    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("the port is open");
    let started = Instant::now();
    let mut buffer = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(9), stream.read(&mut buffer))
        .await
        .expect("the silent client is dropped instead of pinning a task forever")
        .unwrap_or(0);
    assert_eq!(
        read, 0,
        "the server closes a handshake that never completes"
    );
    assert!(
        started.elapsed() >= Duration::from_secs(4),
        "the handshake deadline is not immediate: {:?}",
        started.elapsed()
    );
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_cap_refuses_extra_clients() {
    let dir = TempDir::new("cap");
    let material = ensure_material(dir.path()).expect("material");
    let (router, _store) = read_only_cookbook(dir.path()).await;
    let server = serve_tls_router(router, 0, &material)
        .await
        .expect("the TLS listener binds");
    let port = server.port();
    let roots = roots(&material);

    // Every completed handshake is one connection the listener holds open.
    let mut held = Vec::with_capacity(TLS_MAX_CONNECTIONS);
    for index in 0..TLS_MAX_CONNECTIONS {
        let stream = connect("127.0.0.1", port, &roots)
            .await
            .unwrap_or_else(|error| panic!("handshake {index}: {error}"));
        held.push(stream);
    }

    let extra = tokio::time::timeout(Duration::from_secs(3), connect("127.0.0.1", port, &roots))
        .await
        .expect("the capped connection is refused within 3 s, not left waiting");
    assert!(
        extra.is_err(),
        "connection {} over the cap of {TLS_MAX_CONNECTIONS} must be dropped",
        TLS_MAX_CONNECTIONS + 1
    );

    drop(held);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_connection_after_handshake_is_dropped() {
    let dir = TempDir::new("idle");
    let material = ensure_material(dir.path()).expect("material");
    let (router, _store) = read_only_cookbook(dir.path()).await;
    let limits = TlsServerLimits {
        header_read_timeout: Duration::from_millis(300),
        ..TlsServerLimits::default()
    };
    let server = serve_tls_router_with(router, 0, &material, limits)
        .await
        .expect("the TLS listener binds");

    // A completed handshake with no request line: the connection is held by the
    // request-header deadline, not forever.
    let mut stream = connect("127.0.0.1", server.port(), &roots(&material))
        .await
        .expect("handshake");
    let started = Instant::now();
    let mut buffer = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut buffer))
        .await
        .expect("the idle connection is closed by the header-read timeout");
    assert_eq!(
        read.unwrap_or(0),
        0,
        "the server closes an idle connection instead of writing to it"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(250),
        "the header deadline is what closed it: {:?}",
        started.elapsed()
    );
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_clients_cannot_exhaust_the_cap() {
    let dir = TempDir::new("slow");
    let material = ensure_material(dir.path()).expect("material");
    let (router, _store) = read_only_cookbook(dir.path()).await;
    let limits = TlsServerLimits {
        header_read_timeout: Duration::from_millis(300),
        max_connections: 4,
        ..TlsServerLimits::default()
    };
    let server = serve_tls_router_with(router, 0, &material, limits)
        .await
        .expect("the TLS listener binds");
    let port = server.port();
    let roots = roots(&material);

    // Fill every permit with a handshaken connection that never sends a request.
    let mut slow = Vec::with_capacity(limits.max_connections);
    for index in 0..limits.max_connections {
        slow.push(
            connect("127.0.0.1", port, &roots)
                .await
                .unwrap_or_else(|error| panic!("slow handshake {index}: {error}")),
        );
    }

    // Past the header deadline the permits are back, so a real agent request
    // still succeeds while the slow sockets are still open on this side.
    tokio::time::sleep(Duration::from_millis(900)).await;
    let response = got("127.0.0.1", port, &material, "/serve/active").await;
    assert!(status_line(&response).contains("200"), "{response}");

    drop(slow);
    server.shutdown().await;
}
