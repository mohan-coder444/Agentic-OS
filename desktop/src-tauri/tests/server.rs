// The loopback server that hands the bundled frontend to the WebView.
//
// Every case talks real HTTP/1.1 over a real socket. The client is written by
// hand so a case can send exactly the request target and Host header it means
// to test: an HTTP library would normalize "/%" or "/./x" before it left the
// process, and those spellings are the point.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;

use nexus_desktop::server::{Assets, Callback, DEFAULT_PORT, SIGN_IN_CSP, Server, serve, serve_on};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const INDEX: &str = "<!doctype html><div id=\"root\"></div>";
const SIGN_IN: &str = "<!doctype html><p>finish signing in</p>";

fn fixture() -> Assets {
    Assets::from_files([
        ("/index.html", INDEX),
        ("/desktop-sign-in.html", SIGN_IN),
        ("/assets/app-AbCdEfGh12.js", "console.log(1)"),
        ("/assets/main-CauRcWgv.css", "body{}"),
        ("/assets/codicon-ngg6Pgfi.ttf", "not really a font"),
        ("/favicon.svg", "<svg></svg>"),
        ("/payload.bin", "whatever"),
    ])
}

struct Response {
    status: u16,
    headers: HashMap<String, Vec<String>>,
    body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        let values = self.headers.get(name)?;
        assert_eq!(values.len(), 1, "{name} is sent once");
        Some(values[0].as_str())
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl std::ops::Index<&str> for Response {
    type Output = str;
    fn index(&self, name: &str) -> &str {
        self.header(name)
            .unwrap_or_else(|| panic!("missing header {name}"))
    }
}

// Sends one request and reads until the server closes the connection.
async fn raw(addr: SocketAddr, request: &str) -> Response {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut bytes = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        stream.read_to_end(&mut bytes),
    )
    .await
    .expect("the server answers within 10 s")
    .expect("read");
    parse(&bytes)
}

fn parse(bytes: &[u8]) -> Response {
    let split = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("incomplete response: {:?}", String::from_utf8_lossy(bytes)));
    let head = std::str::from_utf8(&bytes[..split]).expect("ascii head");
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let mut headers: HashMap<String, Vec<String>> = HashMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').expect("header line");
        headers
            .entry(name.trim().to_ascii_lowercase())
            .or_default()
            .push(value.trim().to_string());
    }
    assert!(
        !headers.contains_key("transfer-encoding"),
        "bodies are sent with a length"
    );
    Response {
        status,
        headers,
        body: bytes[split + 4..].to_vec(),
    }
}

fn v4(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

fn v6(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv6Addr::LOCALHOST, port))
}

struct Running {
    server: Server,
}

impl Running {
    fn port(&self) -> u16 {
        self.server.port()
    }

    fn host(&self) -> String {
        format!("localhost:{}", self.port())
    }

    async fn request(&self, method: &str, target: &str, host: Option<&str>) -> Response {
        let host_line = host.map(|h| format!("Host: {h}\r\n")).unwrap_or_default();
        let request = format!("{method} {target} HTTP/1.1\r\n{host_line}Connection: close\r\n\r\n");
        raw(v4(self.port()), &request).await
    }

    async fn get(&self, target: &str) -> Response {
        self.request("GET", target, Some(&self.host())).await
    }

    async fn get_with_host(&self, target: &str, host: Option<&str>) -> Response {
        self.request("GET", target, host).await
    }

    async fn stop(self) {
        self.server.shutdown().await;
    }
}

async fn start(assets: Assets, callback: Callback) -> Running {
    Running {
        server: serve_on(assets, callback, 0).await.expect("serve"),
    }
}

fn handoff() -> Callback {
    Callback::new(|_| true)
}

#[tokio::test]
async fn root_serves_the_app_with_popup_friendly_coop() {
    let s = start(fixture(), Callback::none()).await;
    let response = s.get("/").await;
    assert_eq!(response.status, 200);
    assert_eq!(
        response["cross-origin-opener-policy"],
        *"same-origin-allow-popups"
    );
    assert_eq!(response["content-type"], *"text/html; charset=utf-8");
    assert_eq!(response["cache-control"], *"no-store");
    assert_eq!(response["x-content-type-options"], *"nosniff");
    assert_eq!(response.header("referrer-policy"), None);
    assert_eq!(response.text(), INDEX);
    s.stop().await;
}

// The session cookie is host-only for "localhost" and ignores ports, so the
// app document may name no loopback port but the gateway's and Tauri's IPC
// host, and no scheme that would reach any of them (`http:`, `ws:`, `*`).
#[tokio::test]
async fn the_app_document_only_reaches_the_gateway_on_loopback() {
    let s = start(fixture(), Callback::none()).await;
    for target in ["/", "/index.html", "/some/route"] {
        let response = s.get(target).await;
        let policy: HashMap<&str, Vec<&str>> = response["content-security-policy"]
            .split(';')
            .map(|directive| {
                let mut words = directive.split_whitespace();
                (words.next().expect("a directive name"), words.collect())
            })
            .collect();
        // Whatever a directive does not name falls back to default-src.
        assert!(policy.contains_key("default-src"), "{target}");
        for (name, sources) in &policy {
            for source in sources {
                let remote_or_local = matches!(
                    *source,
                    "'self'" | "'none'" | "'unsafe-inline'" | "'unsafe-eval'"
                );
                let no_cleartext = matches!(*source, "https:" | "wss:" | "data:" | "blob:");
                let named = *name == "connect-src"
                    && matches!(
                        *source,
                        "http://localhost:8005" | "ipc:" | "http://ipc.localhost"
                    );
                assert!(
                    remote_or_local || no_cleartext || named,
                    "{target}: {name} must not allow {source}"
                );
            }
        }
        // The app's own calls: the gateway and Tauri's IPC.
        for source in ["'self'", "http://localhost:8005", "http://ipc.localhost"] {
            assert!(
                policy["connect-src"].contains(&source),
                "{target}: {source}"
            );
        }
        // form-action does not fall back to default-src.
        assert!(policy.contains_key("form-action"), "{target}");
    }
    s.stop().await;
}

#[tokio::test]
async fn unknown_paths_fall_back_to_the_app() {
    let s = start(fixture(), Callback::none()).await;
    for target in [
        "/some/route",
        "/assets",
        "/assets/",
        "/index.htm",
        "/assets/missing-AbCdEfGh12.js",
    ] {
        let response = s.get(target).await;
        assert_eq!(response.status, 200, "{target}");
        assert_eq!(response.text(), INDEX, "{target}");
        assert_eq!(response["cache-control"], *"no-store", "{target}");
        assert_eq!(
            response["cross-origin-opener-policy"], *"same-origin-allow-popups",
            "{target}"
        );
        assert_eq!(response["x-content-type-options"], *"nosniff", "{target}");
    }
    s.stop().await;
}

#[tokio::test]
async fn assets_are_typed_and_hashed_ones_are_cached_forever() {
    let s = start(fixture(), Callback::none()).await;

    let script = s.get("/assets/app-AbCdEfGh12.js").await;
    assert_eq!(script.status, 200);
    assert_eq!(script["content-type"], *"text/javascript; charset=utf-8");
    assert_eq!(
        script["cache-control"],
        *"public, max-age=31536000, immutable"
    );
    assert_eq!(script["x-content-type-options"], *"nosniff");
    assert_eq!(
        script.header("cross-origin-opener-policy"),
        None,
        "COOP is for documents"
    );
    assert_eq!(script.text(), "console.log(1)");

    let style = s.get("/assets/main-CauRcWgv.css").await;
    assert_eq!(style["content-type"], *"text/css; charset=utf-8");
    assert_eq!(
        style["cache-control"],
        *"public, max-age=31536000, immutable"
    );

    let font = s.get("/assets/codicon-ngg6Pgfi.ttf").await;
    assert_eq!(font["content-type"], *"font/ttf");

    let icon = s.get("/favicon.svg").await;
    assert_eq!(icon["content-type"], *"image/svg+xml");
    assert_eq!(
        icon["cache-control"], *"no-cache",
        "an unhashed file is revalidated"
    );

    let unknown = s.get("/payload.bin").await;
    assert_eq!(unknown["content-type"], *"application/octet-stream");
    assert_eq!(unknown["x-content-type-options"], *"nosniff");
    assert_eq!(unknown["cache-control"], *"no-cache");

    let document = s.get("/index.html").await;
    assert_eq!(document["cache-control"], *"no-store");
    s.stop().await;
}

#[tokio::test]
async fn head_sends_the_headers_without_a_body() {
    let s = start(fixture(), Callback::none()).await;
    let response = s
        .request("HEAD", "/assets/app-AbCdEfGh12.js", Some(&s.host()))
        .await;
    assert_eq!(response.status, 200);
    assert_eq!(response["content-type"], *"text/javascript; charset=utf-8");
    assert_eq!(
        response["cache-control"],
        *"public, max-age=31536000, immutable"
    );
    assert!(response.body.is_empty(), "HEAD has no body");

    let document = s.request("HEAD", "/", Some(&s.host())).await;
    assert_eq!(document.status, 200);
    assert_eq!(
        document["cross-origin-opener-policy"],
        *"same-origin-allow-popups"
    );
    assert!(document.body.is_empty());
    s.stop().await;
}

#[tokio::test]
async fn other_methods_are_refused() {
    let s = start(fixture(), Callback::none()).await;
    for method in ["POST", "PUT", "DELETE", "OPTIONS", "PATCH"] {
        let response = s.request(method, "/", Some(&s.host())).await;
        assert_eq!(response.status, 405, "{method}");
        assert_eq!(response["cache-control"], *"no-store", "{method}");
        assert!(response.body.is_empty(), "{method}");
    }
    s.stop().await;
}

#[tokio::test]
async fn malformed_paths_are_bad_requests_and_the_server_survives() {
    let s = start(fixture(), Callback::none()).await;
    for target in ["/%", "/%zz", "/%C3", "/assets/%E0%A4", "/a%2"] {
        let response = s.get(target).await;
        assert_eq!(response.status, 400, "{target}");
        assert_eq!(
            response["content-type"], *"text/plain; charset=utf-8",
            "{target}"
        );
        assert_eq!(response.text(), "Bad request", "{target}");
    }
    assert_eq!(
        s.get("/").await.status,
        200,
        "still serving after malformed URLs"
    );
    s.stop().await;
}

#[tokio::test]
async fn traversal_stays_inside_the_bundle() {
    let s = start(fixture(), Callback::none()).await;
    for target in [
        "/../../Cargo.toml",
        "/..%2f..%2fCargo.toml",
        "/%2e%2e/%2e%2e/Cargo.toml",
        "/..%5c..%5cCargo.toml",
        "/assets/../../../../Windows/win.ini",
        "/C:/Windows/win.ini",
        "/%00index.html",
    ] {
        let response = s.get(target).await;
        assert_eq!(response.status, 200, "{target}");
        assert_eq!(response.text(), INDEX, "{target} falls back to the app");
    }
    // Dot segments resolve inside the bundle, as RC3's normalize() did.
    let icon = s.get("/assets/../favicon.svg").await;
    assert_eq!(icon.text(), "<svg></svg>");
    let icon = s.get("/assets%5c..%5cfavicon.svg").await;
    assert_eq!(icon.text(), "<svg></svg>");
    let clamped = s.get("/../../favicon.svg").await;
    assert_eq!(
        clamped.text(),
        "<svg></svg>",
        "traversal above the root is clamped to it"
    );
    s.stop().await;
}

#[tokio::test]
async fn sign_in_page_is_closed_without_a_handoff() {
    let s = start(fixture(), Callback::none()).await;
    let response = s.get("/desktop-sign-in.html").await;
    assert_eq!(response.status, 404);
    assert_eq!(response["cache-control"], *"no-store");
    assert!(response.body.is_empty());
    s.stop().await;
}

#[tokio::test]
async fn sign_in_page_is_served_on_its_exact_path_and_host() {
    let s = start(fixture(), handoff()).await;
    let response = s.get("/desktop-sign-in.html").await;
    assert_eq!(response.status, 200);
    assert_eq!(response.text(), SIGN_IN);
    assert_eq!(response["content-security-policy"], *SIGN_IN_CSP);
    assert_eq!(
        SIGN_IN_CSP,
        "default-src 'none'; script-src 'self' https://apis.google.com; style-src 'self'; \
         connect-src 'self' https://identitytoolkit.googleapis.com https://securetoken.googleapis.com https://www.googleapis.com; \
         frame-src https:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
    );
    assert_eq!(response["referrer-policy"], *"no-referrer");
    assert_eq!(
        response["cross-origin-opener-policy"],
        *"same-origin-allow-popups"
    );
    assert_eq!(response["cache-control"], *"no-store");
    assert_eq!(response["x-content-type-options"], *"nosniff");
    assert_eq!(response["content-type"], *"text/html; charset=utf-8");
    s.stop().await;
}

#[tokio::test]
async fn sign_in_aliases_are_not_served() {
    let s = start(fixture(), handoff()).await;
    for target in [
        "/desktop-sign-in.html?x=1",
        "/desktop-sign-in.html?",
        "/desktop-sign-in%2Ehtml",
        "/desktop-sign-in.htm%6c",
        "//desktop-sign-in.html",
        "/./desktop-sign-in.html",
        "/assets/../desktop-sign-in.html",
        "/assets%2f..%2fdesktop-sign-in.html",
        "/desktop-sign-in.html/",
        "/DESKTOP-SIGN-IN.HTML",
        "/Desktop-Sign-In.html",
        "%2fdesktop-sign-in.html",
    ] {
        let response = s.get(target).await;
        assert_ne!(response.status, 200, "{target}");
        assert!(!response.text().contains("finish signing in"), "{target}");
    }

    let port = s.port();
    for host in [
        Some(format!("127.0.0.1:{port}")),
        Some(format!("[::1]:{port}")),
        Some("localhost".to_string()),
        Some(format!("LOCALHOST:{port}")),
        Some(format!("evil.test:{port}")),
        Some(format!("localhost:{port}.evil.test")),
        None,
    ] {
        let response = s
            .get_with_host("/desktop-sign-in.html", host.as_deref())
            .await;
        assert_eq!(response.status, 404, "{host:?}");
        assert!(!response.text().contains("finish signing in"), "{host:?}");
    }

    let absolute = format!("http://localhost:{port}/desktop-sign-in.html");
    let response = s.get(&absolute).await;
    assert_ne!(response.status, 200, "absolute-form target");
    assert!(!response.text().contains("finish signing in"));

    let duplicated = format!(
        "GET /desktop-sign-in.html HTTP/1.1\r\nHost: localhost:{port}\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"
    );
    let response = raw(v4(port), &duplicated).await;
    assert_ne!(response.status, 200, "duplicate Host");
    assert!(!response.text().contains("finish signing in"));
    s.stop().await;
}

#[tokio::test]
async fn sign_in_callback_delivers_to_the_configured_handoff() {
    let s = start(fixture(), handoff()).await;
    let port = s.port();
    let body = r#"{"state":"x","token":"a.b.c"}"#;
    let post = format!(
        "POST /desktop-sign-in/complete HTTP/1.1\r\nHost: localhost:{port}\r\nOrigin: http://localhost:{port}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let response = raw(v4(port), &post).await;
    assert_eq!(response.status, 204, "the configured handoff accepted it");
    assert_eq!(response["cache-control"], *"no-store");
    assert!(response.body.is_empty());

    let get = s.get("/desktop-sign-in/complete").await;
    assert_eq!(
        get.status, 400,
        "a GET to the callback is a refused handoff, not the app"
    );
    let encoded = s.get("/desktop-sign-in%2Fcomplete").await;
    assert_eq!(
        encoded.status, 400,
        "the callback is matched on the decoded path"
    );
    s.stop().await;
}

#[tokio::test]
async fn missing_dist_reports_itself() {
    let s = start(
        Assets::from_files(Vec::<(&str, &'static str)>::new()),
        handoff(),
    )
    .await;
    for target in ["/", "/some/route", "/assets/app-AbCdEfGh12.js"] {
        let response = s.get(target).await;
        assert_eq!(response.status, 404, "{target}");
        assert_eq!(response["content-type"], *"text/plain; charset=utf-8");
        assert_eq!(
            response.text(),
            "frontend/dist not found — run the frontend build first"
        );
    }
    assert_eq!(s.get("/desktop-sign-in.html").await.status, 404);
    s.stop().await;
}

#[tokio::test]
async fn both_loopback_addresses_serve_one_port() {
    let s = start(fixture(), Callback::none()).await;
    assert!(s.port() > 0);
    assert_eq!(s.server.url(), format!("http://localhost:{}", s.port()));
    for addr in [v4(s.port()), v6(s.port())] {
        let request = format!(
            "GET / HTTP/1.1\r\nHost: localhost:{}\r\nConnection: close\r\n\r\n",
            s.port()
        );
        let response = raw(addr, &request).await;
        assert_eq!(response.status, 200, "{addr}");
        assert_eq!(response.text(), INDEX, "{addr}");
    }
    s.stop().await;
}

// An IPv6 listener on the port belongs to someone else. The server has to
// refuse to start and must not keep the IPv4 half it may already have bound.
async fn occupied_v6_leaves_ipv4_free() -> bool {
    let foreign = TcpListener::bind(v6(0)).expect("foreign ::1 listener");
    let port = foreign.local_addr().unwrap().port();
    let error = match serve_on(fixture(), Callback::none(), port).await {
        Ok(server) => {
            server.shutdown().await;
            return false;
        }
        Err(error) => error,
    };
    let message = error.to_string();
    assert!(
        message.contains("::1"),
        "the error names the address: {message}"
    );
    assert!(
        message.contains(&port.to_string()),
        "the error names the port: {message}"
    );
    TcpListener::bind(v4(port)).is_ok()
}

#[tokio::test]
async fn occupied_ipv6_port_fails_closed() {
    assert!(occupied_v6_leaves_ipv4_free().await);
}

#[tokio::test]
async fn occupied_ipv4_port_fails_closed() {
    let foreign = TcpListener::bind(v4(0)).expect("foreign 127.0.0.1 listener");
    let port = foreign.local_addr().unwrap().port();
    let error = serve_on(fixture(), Callback::none(), port)
        .await
        .err()
        .expect("refuses to start");
    assert!(error.to_string().contains("127.0.0.1"), "{error}");
    assert!(
        TcpListener::bind(v6(port)).is_ok(),
        "no ::1 listener is left behind"
    );
}

#[tokio::test]
async fn shutdown_releases_both_addresses() {
    let s = start(fixture(), Callback::none()).await;
    let port = s.port();
    s.stop().await;
    let a = TcpListener::bind(v4(port));
    let b = TcpListener::bind(v6(port));
    assert!(
        a.is_ok() && b.is_ok(),
        "both addresses are free after shutdown"
    );
}

#[tokio::test]
async fn serve_uses_the_desktop_port() {
    assert_eq!(DEFAULT_PORT, 4321);
    // The real port may be in use by a running RC3 app, so only the failure
    // shape is asserted then.
    match serve(fixture(), Callback::none()).await {
        Ok(server) => {
            assert_eq!(server.port(), 4321);
            assert_eq!(server.url(), "http://localhost:4321");
            server.shutdown().await;
        }
        Err(error) => assert!(error.to_string().contains("4321"), "{error}"),
    }
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[tokio::test]
async fn the_built_frontend_is_embedded() {
    let dist = manifest_dir().join("../../frontend/dist");
    if !dist.join("index.html").is_file() {
        eprintln!("frontend/dist is absent; run node desktop/build-tauri.mjs --frontend-only");
        assert!(Assets::embedded().is_empty());
        return;
    }
    let assets = Assets::embedded();
    for page in ["index.html", "desktop-sign-in.html"] {
        let on_disk = std::fs::read(dist.join(page)).unwrap();
        assert_eq!(
            assets.get(&format!("/{page}")),
            Some(on_disk.as_slice()),
            "{page}"
        );
    }
    let s = start(assets, Callback::none()).await;
    let index = s.get("/").await;
    let entry = index
        .text()
        .split("src=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .map(str::to_string)
        .expect("index.html references its hashed script");
    let script = s.get(&entry).await;
    assert_eq!(script.status, 200);
    assert_eq!(script["content-type"], *"text/javascript; charset=utf-8");
    assert!(!script.text().contains("<div id=\"root\">"));
    s.stop().await;
}

// --- Build guard ---------------------------------------------------------

fn node(args: &[&str], env: &[(&str, &Path)]) -> std::process::Output {
    let mut command = Command::new("node");
    command
        .arg(manifest_dir().join("../build-tauri.mjs"))
        .args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().expect("node runs")
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nexus-t1-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_dist(dir: &Path, bundle: &str) {
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("index.html"), INDEX).unwrap();
    std::fs::write(dir.join("desktop-sign-in.html"), SIGN_IN).unwrap();
    std::fs::write(dir.join("assets/main-AbCdEfGh12.js"), bundle).unwrap();
}

const CONFIGURED: &str =
    r#"const c={apiKey:"k",authDomain:"d.example",projectId:"p",storageBucket:"",appId:"a"};"#;

#[test]
fn guard_accepts_a_configured_dist() {
    let dir = temp_dir("good");
    write_dist(&dir, CONFIGURED);
    let out = node(&["--check-dist", dir.to_str().unwrap()], &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn guard_rejects_a_dist_without_firebase_configuration() {
    let dir = temp_dir("unconfigured");
    write_dist(
        &dir,
        r#"const c={apiKey:void 0,authDomain:void 0,projectId:void 0,appId:void 0};"#,
    );
    let out = node(&["--check-dist", dir.to_str().unwrap()], &[]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("VITE_FIREBASE_API_KEY"), "{stderr}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn guard_requires_both_entry_pages() {
    for page in ["index.html", "desktop-sign-in.html"] {
        let dir = temp_dir("pages");
        write_dist(&dir, CONFIGURED);
        std::fs::remove_file(dir.join(page)).unwrap();
        let out = node(&["--check-dist", dir.to_str().unwrap()], &[]);
        assert!(!out.status.success(), "{page} missing must fail");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn frontend_build_without_firebase_configuration_fails_before_building() {
    let root = temp_dir("root");
    std::fs::create_dir_all(root.join("frontend")).unwrap();
    std::fs::write(
        root.join("frontend/.env"),
        "VITE_FIREBASE_API_KEY=\nVITE_FIREBASE_PROJECT_ID=p\nOTHER_SECRET=do-not-read\n",
    )
    .unwrap();
    let out = node(&["--frontend-only"], &[("NEXUS_TEST_ROOT", &root)]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    for name in [
        "VITE_FIREBASE_API_KEY",
        "VITE_FIREBASE_AUTH_DOMAIN",
        "VITE_FIREBASE_APP_ID",
    ] {
        assert!(stderr.contains(name), "names {name}: {stderr}");
    }
    assert!(
        !stderr.contains("VITE_FIREBASE_PROJECT_ID,"),
        "a present value is not reported missing"
    );
    assert!(
        !format!("{stdout}{stderr}").contains("do-not-read"),
        "no other env value is echoed"
    );
    assert!(!stdout.contains("vite v"), "vite never ran");

    let empty = temp_dir("empty-root");
    let out = node(&["--frontend-only"], &[("NEXUS_TEST_ROOT", &empty)]);
    assert!(!out.status.success(), "a root without frontend/.env fails");
    std::fs::remove_dir_all(root).unwrap();
    std::fs::remove_dir_all(empty).unwrap();
}
