// The loopback server that hands the bundled frontend to the WebView.
//
// It reproduces desktop/static-server.js from RC3. The UI is served over
// http://localhost:4321 rather than a custom protocol: the session cookie is
// SameSite=lax and host-only for localhost, so any other origin would make
// every API call drop it.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::signin::MAX_HANDOFF_BYTES;

pub const DEFAULT_PORT: u16 = 4321;
pub const SIGN_IN_PAGE: &str = "/desktop-sign-in.html";
pub const SIGN_IN_CALLBACK: &str = "/desktop-sign-in/complete";

pub const SIGN_IN_CSP: &str = "default-src 'none'; script-src 'self' https://apis.google.com; style-src 'self'; \
connect-src 'self' https://identitytoolkit.googleapis.com https://securetoken.googleapis.com https://www.googleapis.com; \
frame-src https:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// The policy on the app document. Model output and fetched content render
/// there (Markdown, and `srcdoc` previews, which inherit it), and the session
/// cookie is for `localhost` on every port. So nothing may be fetched over
/// plain http or ws except the gateway and Tauri's IPC. The rest stays open:
/// previews need inline, eval and https sources. `https:` on localhost is
/// another site to an http page, so subresources there get no cookie; a
/// top-level navigation would, and only `on_navigation` (window.rs) stops it.
/// This header covers no other window, so the app opens none.
pub const APP_CSP: &str = "default-src 'self' https: data: blob: 'unsafe-inline' 'unsafe-eval'; \
connect-src 'self' http://localhost:8005 https: wss: data: blob: ipc: http://ipc.localhost; \
form-action 'self' https:";

const MISSING_DIST: &str = "frontend/dist not found — run the frontend build first";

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
    pub(crate) fn new(host: IpAddr, port: u16, source: io::Error) -> Self {
        Self { host, port, source }
    }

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
    scheme: &'static str,
    stop: watch::Sender<()>,
    tasks: Vec<JoinHandle<()>>,
}

impl Server {
    pub fn port(&self) -> u16 {
        self.port
    }

    // The literal hostname matters: `localhost` keeps the UI same-site with
    // the gateway, so the SameSite=lax session cookie is still sent. The scheme
    // is the one the listeners actually speak (`http` for the UI and gateway,
    // `https` for the read-only Cookbook listener), so a caller can never build
    // an http:// URL for a TLS port.
    pub fn url(&self) -> String {
        format!("{}://localhost:{}", self.scheme, self.port)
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
    let listeners = crate::net::bind_both(port)?;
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
    Ok(Server {
        port,
        scheme: "http",
        stop,
        tasks,
    })
}

fn listener_host(listener: &std::net::TcpListener) -> IpAddr {
    listener
        .local_addr()
        .map(|a| a.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

/// How long a client may take to finish the TLS handshake before its socket is
/// dropped: a silent or stalled client cannot pin a task.
pub const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a client may take to deliver a complete request head after the
/// handshake. Without it a socket that never sends a request line would hold its
/// connection permit forever.
pub const TLS_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// The most connections one TLS listener keeps open at once; beyond this a new
/// connection is closed immediately instead of queued without bound.
pub const TLS_MAX_CONNECTIONS: usize = 32;
/// How long live connections may take to finish once shutdown starts.
const TLS_SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// The bounds a TLS listener runs under. `Default` is what the app uses; the
/// tests shorten the timeouts and the cap so a bound is observable in
/// milliseconds.
#[derive(Clone, Copy, Debug)]
pub struct TlsServerLimits {
    /// From accept to a finished TLS handshake.
    pub handshake_timeout: Duration,
    /// From a finished handshake to a complete request head, and again for each
    /// kept-alive request. hyper needs a timer for this to take effect.
    pub header_read_timeout: Duration,
    /// Sockets open at once; a new one beyond this is closed immediately.
    pub max_connections: usize,
    /// How long a live connection may hold up shutdown.
    pub shutdown_grace: Duration,
}

impl Default for TlsServerLimits {
    fn default() -> Self {
        Self {
            handshake_timeout: TLS_HANDSHAKE_TIMEOUT,
            header_read_timeout: TLS_HEADER_READ_TIMEOUT,
            max_connections: TLS_MAX_CONNECTIONS,
            shutdown_grace: TLS_SHUTDOWN_GRACE,
        }
    }
}

/// Serves `app` over TLS under the app's [`TlsServerLimits::default`].
pub async fn serve_tls_router(
    app: Router,
    port: u16,
    material: &crate::core::cookbook::tls::TlsMaterial,
) -> Result<Server, Error> {
    serve_tls_router_with(app, port, material, TlsServerLimits::default()).await
}

/// Serves `app` over TLS on both loopback addresses on `port` (0 picks one) or
/// neither, returning the same `Server` handle `serve_router` does (whose `url()`
/// is then `https://localhost:<port>`).
///
/// TLS 1.2 and 1.3 with the one crypto provider compiled in (ring: no aws-lc
/// or OpenSSL is in the graph), HTTP/1.1 only — the Docker agent's fetch is the
/// only client. Mirrors `serve_router`'s all-or-nothing bind and bounded,
/// graceful shutdown: on stop the listeners close, handshakes in flight are
/// abandoned, and live connections get `limits.shutdown_grace` to finish before
/// their sockets are closed.
///
/// Every connection is bounded three ways: the handshake deadline, the request
/// head deadline (hyper's `header_read_timeout` with a real timer, which also
/// closes a connection that stays idle between requests), and the connection
/// count. Without the header deadline the cap would be enough to hold every
/// permit with sockets that never send anything.
pub async fn serve_tls_router_with(
    app: Router,
    port: u16,
    material: &crate::core::cookbook::tls::TlsMaterial,
    limits: TlsServerLimits,
) -> Result<Server, Error> {
    let bound = bind_tls_router(port, material)?;
    Ok(serve_tls_router_on(bound, app, limits))
}

/// Both loopback listeners and the TLS acceptor for one TLS endpoint,
/// bound and configured but not yet serving. Pairing
/// [`bind_tls_router`] with [`serve_tls_router_on`] lets a caller bind
/// every endpoint of a pair before exposing any of them.
pub struct BoundTlsRouter {
    listeners: Vec<tokio::net::TcpListener>,
    acceptor: tokio_rustls::TlsAcceptor,
    port: u16,
}

/// Binds both loopback addresses on `port` (0 picks one) or neither,
/// and builds the TLS acceptor, without serving anything yet.
pub fn bind_tls_router(
    port: u16,
    material: &crate::core::cookbook::tls::TlsMaterial,
) -> Result<BoundTlsRouter, Error> {
    let listeners = crate::net::bind_both(port)?;
    let port = listeners[0].local_addr().map(|a| a.port()).unwrap_or(port);
    let config = tls_server_config(material)
        .map_err(|source| Error::new(listener_host(&listeners[0]), port, source))?;
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let mut ready = Vec::with_capacity(listeners.len());
    for listener in listeners {
        let host = listener_host(&listener);
        ready.push(
            tokio::net::TcpListener::from_std(listener)
                .map_err(|source| Error::new(host, port, source))?,
        );
    }
    Ok(BoundTlsRouter {
        listeners: ready,
        acceptor,
        port,
    })
}

/// Serves `app` over TLS on listeners already bound by
/// [`bind_tls_router`], under `limits`.
pub fn serve_tls_router_on(bound: BoundTlsRouter, app: Router, limits: TlsServerLimits) -> Server {
    let BoundTlsRouter {
        listeners,
        acceptor,
        port,
    } = bound;
    let permits = Arc::new(tokio::sync::Semaphore::new(limits.max_connections));

    let (stop, _) = watch::channel(());
    let mut tasks = Vec::with_capacity(listeners.len());
    for listener in listeners {
        let acceptor = acceptor.clone();
        let app = app.clone();
        let permits = Arc::clone(&permits);
        let mut stopped = stop.subscribe();
        tasks.push(tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                let (stream, _peer) = tokio::select! {
                    _ = stopped.changed() => break,
                    accepted = listener.accept() => match accepted {
                        Ok(accepted) => accepted,
                        // A borrowed socket that went away is not the end of
                        // the listener; anything else is.
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    },
                };
                let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                    // At the cap: close now rather than hold an unbounded
                    // backlog of clients the listener will never reach.
                    drop(stream);
                    continue;
                };
                let acceptor = acceptor.clone();
                let app = app.clone();
                let mut closed = stopped.clone();
                connections.spawn(async move {
                    let _permit = permit;
                    let handshake = tokio::select! {
                        outcome = tokio::time::timeout(limits.handshake_timeout, acceptor.accept(stream)) => outcome,
                        _ = closed.changed() => return,
                    };
                    let Ok(Ok(stream)) = handshake else {
                        return;
                    };
                    // The timer is what makes `header_read_timeout` effective;
                    // hyper panics if the timeout is configured without one.
                    let mut builder = hyper::server::conn::http1::Builder::new();
                    builder
                        .timer(hyper_util::rt::TokioTimer::new())
                        .header_read_timeout(limits.header_read_timeout)
                        .keep_alive(true);
                    let connection = builder.serve_connection(
                        hyper_util::rt::TokioIo::new(stream),
                        hyper_util::service::TowerToHyperService::new(app),
                    );
                    tokio::pin!(connection);
                    tokio::select! {
                        _ = connection.as_mut() => {}
                        _ = closed.changed() => {
                            connection.as_mut().graceful_shutdown();
                            let _ = tokio::time::timeout(limits.shutdown_grace, connection.as_mut()).await;
                        }
                    }
                });
            }
            while connections.join_next().await.is_some() {}
        }));
    }
    Server {
        port,
        scheme: "https",
        stop,
        tasks,
    }
}

/// The rustls server configuration for `material`: TLS 1.2 and 1.3 only.
///
/// rustls 0.23.48 deprecated the ring provider constructor because ring has no
/// post-quantum algorithms. Stage 4 may not add a second TLS stack, and ring is
/// the only provider in the graph (`cargo tree` shows no aws-lc or OpenSSL), so
/// the constructor is used on purpose; `with_safe_default_protocol_versions`
/// keeps TLS 1.2 and 1.3 (the `tls12` feature) and nothing older.
fn tls_server_config(
    material: &crate::core::cookbook::tls::TlsMaterial,
) -> Result<rustls::ServerConfig, io::Error> {
    let certificate = rustls::pki_types::CertificateDer::from(
        crate::core::cookbook::tls::certificate_der(&material.cert_pem)?,
    );
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
        material.key_der.clone(),
    ));
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Binds both loopback addresses on `port` (0 picks one) or neither,
/// without serving anything yet. Pairing this with
/// [`serve_router_on`] lets a caller bind every endpoint of a pair
/// before exposing any of them: a failed bind drops the bound
/// listeners unserved. The gateway shares this bind so both servers
/// fail the same way when a port is taken.
pub(crate) fn bind_router_listeners(
    port: u16,
) -> Result<(Vec<tokio::net::TcpListener>, u16), Error> {
    let listeners = crate::net::bind_both(port)?;
    let port = listeners[0].local_addr().map(|a| a.port()).unwrap_or(port);
    let mut ready = Vec::with_capacity(listeners.len());
    for listener in listeners {
        let host = listener_host(&listener);
        ready.push(
            tokio::net::TcpListener::from_std(listener)
                .map_err(|source| Error::new(host, port, source))?,
        );
    }
    Ok((ready, port))
}

/// Serves `app` on listeners already bound by [`bind_router_listeners`].
pub(crate) fn serve_router_on(
    listeners: Vec<tokio::net::TcpListener>,
    port: u16,
    app: Router,
) -> Server {
    let (stop, _) = watch::channel(());
    let mut tasks = Vec::with_capacity(listeners.len());
    for listener in listeners {
        let app = app.clone();
        let mut stopped = stop.subscribe();
        tasks.push(tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stopped.changed().await;
                })
                .await;
        }));
    }
    Server {
        port,
        scheme: "http",
        stop,
        tasks,
    }
}

/// Serves `app` on both loopback addresses on `port` (0 picks one) or
/// neither, returning the Stage 1 `Server` handle.
pub(crate) async fn serve_router(app: Router, port: u16) -> Result<Server, Error> {
    let (listeners, port) = bind_router_listeners(port)?;
    Ok(serve_router_on(listeners, port, app))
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
        if is_document {
            let policy = if is_sign_in { SIGN_IN_CSP } else { APP_CSP };
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(policy),
            );
        }
        if is_sign_in {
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
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(APP_CSP),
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
