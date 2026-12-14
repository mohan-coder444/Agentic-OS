// The loopback server that hands the bundled frontend to the WebView.
//
// It reproduces desktop/static-server.js from RC3. The UI is served over
// http://localhost:4321 rather than a custom protocol: the session cookie is
// SameSite=lax and host-only for localhost, so any other origin would make
// every API call drop it.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::signin::MAX_HANDOFF_BYTES;

pub const DEFAULT_PORT: u16 = 4321;
pub const SIGN_IN_PAGE: &str = "/desktop-sign-in.html";
pub const SIGN_IN_CALLBACK: &str = "/desktop-sign-in/complete";

pub const SIGN_IN_CSP: &str = "default-src 'none'; script-src 'self' https://apis.google.com; style-src 'self'; \
connect-src 'self' https://identitytoolkit.googleapis.com https://securetoken.googleapis.com https://www.googleapis.com; \
frame-src https:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

const MISSING_DIST: &str = "frontend/dist not found — run the frontend build first";

// Both loopback addresses are bound because WebView2 may resolve `localhost`
// to either. Binding only one of them makes the app fail on the other.
const LOOPBACK: [IpAddr; 2] = [
    IpAddr::V4(Ipv4Addr::LOCALHOST),
    IpAddr::V6(Ipv6Addr::LOCALHOST),
];

/// The bundled frontend: request paths ("/assets/app-AbCd1234.js") to bytes.
#[derive(Clone, Default)]
pub struct Assets {
    files: Arc<HashMap<String, Bytes>>,
}

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/embedded_dist.rs"));
}

impl Assets {
    /// The frontend/dist that was present when this crate was compiled.
    pub fn embedded() -> Self {
        let files = embedded::FILES
            .iter()
            .map(|(path, bytes)| (path.to_string(), Bytes::from_static(bytes)))
            .collect();
        Self {
            files: Arc::new(files),
        }
    }

    pub fn from_files<I, K, V>(files: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: AsRef<[u8]>,
    {
        let files = files
            .into_iter()
            .map(|(path, bytes)| (path.into(), Bytes::copy_from_slice(bytes.as_ref())))
            .collect();
        Self {
            files: Arc::new(files),
        }
    }

    pub fn get(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(|bytes| bytes.as_ref())
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    fn bytes(&self, path: &str) -> Option<Bytes> {
        self.files.get(path).cloned()
    }
}

type Handoff = dyn Fn(&serde_json::Value) -> bool + Send + Sync;

/// Receives a validated sign-in handoff and reports whether it was accepted.
///
/// The sign-in page is served only while a callback is configured, because
/// without one the capability it carries could never be returned; the
/// callback route likewise refuses every request until one is.
#[derive(Clone, Default)]
pub struct Callback {
    handoff: Option<Arc<Handoff>>,
}

impl Callback {
    pub fn new(handoff: impl Fn(&serde_json::Value) -> bool + Send + Sync + 'static) -> Self {
        Self {
            handoff: Some(Arc::new(handoff)),
        }
    }

    pub fn none() -> Self {
        Self { handoff: None }
    }

    fn is_configured(&self) -> bool {
        self.handoff.is_some()
    }

    fn call(&self, payload: &serde_json::Value) -> bool {
        self.handoff
            .as_ref()
            .is_some_and(|handoff| handoff(payload))
    }
}

#[derive(Debug)]
pub struct Error {
    host: IpAddr,
    port: u16,
    source: io::Error,
}

impl Error {
    pub fn kind(&self) -> io::ErrorKind {
        self.source.kind()
    }
}

impl fmt::Display for Error {
    // The message names the address that failed: "the port is taken" and "the
    // IPv6 address could not be bound" are different faults.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Could not bind {} on port {}: {}",
            self.host, self.port, self.source
        )
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Both listeners. Dropping it stops them; `shutdown` also waits until both
/// sockets are released.
pub struct Server {
    port: u16,
    stop: watch::Sender<()>,
    tasks: Vec<JoinHandle<()>>,
}

impl Server {
    pub fn port(&self) -> u16 {
        self.port
    }

    // The literal hostname matters: `localhost` keeps the UI same-site with
    // the gateway, so the SameSite=lax session cookie is still sent.
    pub fn url(&self) -> String {
        format!("http://localhost:{}", self.port)
    }

    pub async fn shutdown(mut self) {
        let _ = self.stop.send(());
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

pub async fn serve(assets: Assets, callback: Callback) -> Result<Server, Error> {
    serve_on(assets, callback, DEFAULT_PORT).await
}

/// Binds both loopback addresses on `port` (0 picks one) or neither.
pub async fn serve_on(assets: Assets, callback: Callback, port: u16) -> Result<Server, Error> {
    let listeners = bind_both(port)?;
    let port = listeners[0].local_addr().map(|a| a.port()).unwrap_or(port);
    let state = Arc::new(State {
        assets,
        callback,
        host: format!("localhost:{port}"),
    });
    let (stop, _) = watch::channel(());
    let mut tasks = Vec::with_capacity(listeners.len());
    let mut ready = Vec::with_capacity(listeners.len());
    for listener in listeners {
        let host = listener_host(&listener);
        ready.push(
            tokio::net::TcpListener::from_std(listener).map_err(|source| Error {
                host,
                port,
                source,
            })?,
        );
    }
    for listener in ready {
        let state = state.clone();
        let app = Router::new().fallback(move |request: Request| {
            let state = state.clone();
            async move { handle(&state, request).await }
        });
        let mut stopped = stop.subscribe();
        tasks.push(tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stopped.changed().await;
                })
                .await;
        }));
    }
    Ok(Server { port, stop, tasks })
}

fn listener_host(listener: &std::net::TcpListener) -> IpAddr {
    listener
        .local_addr()
        .map(|a| a.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

// Every socket is bound before any is served, so a failure on the second
// address drops the first one before it ever accepted a connection.
fn bind_both(port: u16) -> Result<Vec<std::net::TcpListener>, Error> {
    // An ephemeral IPv4 port can happen to be taken on IPv6. Only then is it
    // worth trying another one; a fixed port fails at once.
    let attempts = if port == 0 { 8 } else { 1 };
    let mut last = None;
    for _ in 0..attempts {
        let first = bind_one(LOOPBACK[0], port)?;
        let bound = first
            .local_addr()
            .map(|a| a.port())
            .map_err(|source| Error {
                host: LOOPBACK[0],
                port,
                source,
            })?;
        match bind_one(LOOPBACK[1], bound) {
            Ok(second) => return Ok(vec![first, second]),
            Err(error) => {
                drop(first);
                let retry = port == 0 && error.kind() == io::ErrorKind::AddrInUse;
                last = Some(error);
                if !retry {
                    break;
                }
            }
        }
    }
    Err(last.expect("at least one attempt"))
}

fn bind_one(host: IpAddr, port: u16) -> Result<std::net::TcpListener, Error> {
    let fail = |source| Error { host, port, source };
    let addr = SocketAddr::new(host, port);
    let socket =
        Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP)).map_err(fail)?;
    if host.is_ipv6() {
        socket.set_only_v6(true).map_err(fail)?;
    }
    exclusive(&socket).map_err(fail)?;
    socket.bind(&addr.into()).map_err(fail)?;
    socket.listen(1024).map_err(fail)?;
    socket.set_nonblocking(true).map_err(fail)?;
    Ok(socket.into())
}

// Without SO_EXCLUSIVEADDRUSE, Windows lets another process bind the same
// address with SO_REUSEADDR and take over connections meant for the app.
#[cfg(windows)]
fn exclusive(socket: &Socket) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{SO_EXCLUSIVEADDRUSE, SOL_SOCKET, setsockopt};
    let on: i32 = 1;
    // SAFETY: the socket is open for the duration of the call, and optval
    // points to a live i32 whose size is passed as optlen.
    let result = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&on as *const i32).cast(),
            size_of::<i32>() as i32,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(windows))]
fn exclusive(_socket: &Socket) -> io::Result<()> {
    Ok(())
}

struct State {
    assets: Assets,
    callback: Callback,
    host: String,
}

async fn handle(state: &State, request: Request) -> Response {
    let uri = request.uri();
    let decoded = decode_path(uri.path());

    if decoded.as_deref() == Some(SIGN_IN_CALLBACK) {
        return receive_sign_in(state, request).await;
    }
    let method = request.method();
    if method != Method::GET && method != Method::HEAD {
        return handoff_response(StatusCode::METHOD_NOT_ALLOWED);
    }
    let Some(decoded) = decoded else {
        return text(StatusCode::BAD_REQUEST, "Bad request");
    };

    let resolved = resolve_path(&decoded);
    let is_sign_in = resolved
        .as_deref()
        .is_some_and(|path| path.eq_ignore_ascii_case(SIGN_IN_PAGE))
        && state.assets.get(SIGN_IN_PAGE).is_some();
    if is_sign_in || decoded == SIGN_IN_PAGE {
        // Served only on its literal path and Host: no query, no encoded or
        // dot-segment alias, no absolute-form target, exactly one Host.
        let exact_target = uri.scheme().is_none()
            && uri.authority().is_none()
            && uri.path_and_query().map(|pq| pq.as_str()) == Some(SIGN_IN_PAGE);
        if !is_sign_in
            || !state.callback.is_configured()
            || !exact_target
            || !single_header_is(request.headers(), header::HOST, &state.host)
        {
            return handoff_response(StatusCode::NOT_FOUND);
        }
    }

    if let Some((path, bytes)) = resolved
        .as_deref()
        .and_then(|path| state.assets.bytes(path).map(|bytes| (path, bytes)))
    {
        let name = path.rsplit('/').next().unwrap_or(path);
        let extension = name
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .unwrap_or_default();
        let is_document = extension == "html";
        let mut response = Response::new(Body::from(bytes));
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(mime(&extension)),
        );
        // An unknown type is served as a download and never sniffed, so a
        // stray file under dist/ cannot be run as HTML by the renderer.
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        // Hashed assets are immutable; the document never is, and an unhashed
        // file may change with the next build.
        let cache = if is_document {
            "no-store"
        } else if is_hashed(name) {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
        if is_document {
            // Firebase's popup flow needs a live window.opener.
            headers.insert(
                "cross-origin-opener-policy",
                HeaderValue::from_static("same-origin-allow-popups"),
            );
        }
        if is_sign_in {
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(SIGN_IN_CSP),
            );
            headers.insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            );
        }
        return response;
    }

    // SPA fallback.
    let Some(index) = state.assets.bytes("/index.html") else {
        return text(StatusCode::NOT_FOUND, MISSING_DIST);
    };
    let mut response = Response::new(Body::from(index));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime("html")));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin-allow-popups"),
    );
    response
}

// RC3's receiveSignIn (static-server.js): the handoff is accepted only as a
// POST to the exact raw callback path, with exactly one Host naming this
// server, exactly one Origin of this server, exactly one application/json
// Content-Type, no content or transfer encoding, and a declared length of
// 1..=8192 bytes that arrives whole within 5 s. Anything else is a refused
// handoff with the no-store handoff response and no CORS headers; a JSON
// payload the configured callback accepts is a 204, exactly once.
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(5);

async fn receive_sign_in(state: &State, request: Request) -> Response {
    let bad = || handoff_response(StatusCode::BAD_REQUEST);
    let (parts, body) = request.into_parts();
    let exact_target = parts.method == Method::POST
        && parts.uri.scheme().is_none()
        && parts.uri.authority().is_none()
        && parts.uri.path_and_query().map(|pq| pq.as_str()) == Some(SIGN_IN_CALLBACK);
    if !exact_target || !state.callback.is_configured() {
        return bad();
    }
    let headers = &parts.headers;
    let expected_origin = format!("http://{}", state.host);
    if !single_header_is(headers, header::HOST, &state.host)
        || !single_header_is(headers, header::ORIGIN, &expected_origin)
        || !single_header_is(headers, header::CONTENT_TYPE, "application/json")
        || headers.contains_key(header::CONTENT_ENCODING)
        || headers.contains_key(header::TRANSFER_ENCODING)
    {
        return bad();
    }
    let Some(length) = content_length(headers) else {
        return bad();
    };
    let body = match tokio::time::timeout(HANDOFF_TIMEOUT, axum::body::to_bytes(body, length)).await
    {
        Err(_) => return handoff_response(StatusCode::REQUEST_TIMEOUT),
        Ok(Err(_)) => return bad(),
        Ok(Ok(body)) => body,
    };
    if body.len() != length {
        return bad();
    }
    match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(payload) if state.callback.call(&payload) => handoff_response(StatusCode::NO_CONTENT),
        _ => bad(),
    }
}

// The one declared length, digits only, in the accepted range.
fn content_length(headers: &HeaderMap) -> Option<usize> {
    let mut values = headers.get_all(header::CONTENT_LENGTH).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let length = value.parse::<usize>().ok()?;
    (1..=MAX_HANDOFF_BYTES).contains(&length).then_some(length)
}

fn single_header_is(headers: &HeaderMap, name: header::HeaderName, expected: &str) -> bool {
    let mut values = headers.get_all(name).iter();
    matches!((values.next(), values.next()), (Some(value), None) if value.as_bytes() == expected.as_bytes())
}

fn handoff_response(status: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

fn text(status: StatusCode, body: &'static str) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

// decodeURIComponent: a malformed escape or invalid UTF-8 is a bad request,
// not a reason to take the server down, so it is reported as None.
fn decode_path(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let hex = std::str::from_utf8(hex).ok()?;
            out.push(
                u8::from_str_radix(hex, 16)
                    .ok()
                    .filter(|_| hex.bytes().all(|b| b.is_ascii_hexdigit()))?,
            );
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

// Resolves a decoded path inside the bundle the way RC3's
// resolve(root, "." + normalize(path)) did on Windows: both separators split,
// "." is dropped and ".." never climbs above the root. A segment that Windows
// would read as a drive or that holds a NUL names no bundled file.
fn resolve_path(decoded: &str) -> Option<String> {
    let mut segments: Vec<&str> = Vec::new();
    for segment in decoded.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            _ if segment.contains([':', '\0']) => return None,
            _ => segments.push(segment),
        }
    }
    Some(format!("/{}", segments.join("/")))
}

// Vite writes content-hashed names (app-AbCdEfGh12.js), matched by
// /-[A-Za-z0-9_-]{8,}\.[A-Za-z0-9]+$/. Only those can be cached forever.
fn is_hashed(name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    if extension.is_empty() || !extension.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return false;
    }
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let start = stem.bytes().rposition(|b| !allowed(b)).map_or(0, |i| i + 1);
    let run = &stem[start..];
    run.find('-').is_some_and(|dash| run.len() - dash > 8)
}

fn mime(extension: &str) -> &'static str {
    match extension {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashed_names_follow_the_rc3_pattern() {
        assert!(is_hashed("app-AbCdEfGh12.js"));
        assert!(is_hashed("CodeEditor-B0HFnZ0Y.js"));
        assert!(is_hashed("geist-latin-wght-normal-BgDaEnEv.woff2"));
        assert!(!is_hashed("favicon.svg"));
        assert!(!is_hashed("app-short.js"));
        assert!(!is_hashed("app-AbCdEfGh12.")); // empty extension
        assert!(!is_hashed("app-AbCdEfGh12.j-s"));
    }

    #[test]
    fn decoding_matches_decode_uri_component() {
        assert_eq!(decode_path("/a%20b").as_deref(), Some("/a b"));
        assert_eq!(decode_path("/%2e%2E").as_deref(), Some("/.."));
        assert_eq!(decode_path("/%C3%A9").as_deref(), Some("/é"));
        assert_eq!(decode_path("/%"), None);
        assert_eq!(decode_path("/%+1"), None);
        assert_eq!(decode_path("/%C3"), None);
    }

    #[test]
    fn resolution_is_clamped_to_the_root() {
        assert_eq!(resolve_path("/../../x").as_deref(), Some("/x"));
        assert_eq!(resolve_path("/a\\..\\b/./c/").as_deref(), Some("/b/c"));
        assert_eq!(resolve_path("/").as_deref(), Some("/"));
        assert_eq!(resolve_path("/C:/Windows"), None);
    }
}
