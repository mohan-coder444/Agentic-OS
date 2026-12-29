// Proxying to the four services, mirroring `express-http-proxy` 2.1.2
// with `parseReqBody: false` and RC3's `sanitizeProxyHeaders` decorator
// (backend/gateway/index.js, utils/proxySanitize.js): client-supplied
// internal headers are removed, then the verified identity and the
// configured service key are injected, the mount prefix is stripped, and
// the body streams through untouched — never buffered, never capped.
// Responses copy the upstream's status and headers (replacing same-named
// gateway headers, as `res.set` does); only `transfer-encoding` is
// dropped by RC3, and `connection`/`keep-alive` are dropped here too
// because hyper owns the client connection. Express 5's `res.set` also
// expands Content-Type through `mime.contentType`, appending
// `; charset=utf-8` to a textual type that carries no charset — the
// cookbook's bare `application/json` reaches clients with a charset
// through RC3, and so it must here.

use std::error::Error as StdError;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderName, HeaderValue, Uri, header};
use axum::response::Response;
use futures_core::Stream;
use futures_util::StreamExt as _;
use http_body::{Frame, SizeHint};
use hyper::body::Incoming;
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::TcpStream;

use super::config::GatewayConfig;
use super::cors;
use super::errors;

// No timeout on waiting for upstream response headers, exactly as RC3:
// express-http-proxy sets none, and long agent runs (whose own local-model
// abort is the services' business, at 300 s) can legitimately take minutes
// to produce headers. A client disconnect still cancels the upstream
// request: dropping this future drops the hyper request with it.

type BoxError = Box<dyn StdError + Send + Sync>;
pub type GatewayClient = Client<HttpConnector, LockedStreamBody>;

/// How a request reaches its upstream.
pub enum Link<'a> {
    /// Over a pooled connection: nothing guards the upstream.
    Pooled(&'a GatewayClient),
    /// Over a connection of its own, asked for after it is open: a pooled
    /// one could lead to an earlier owner of the port. Nothing is sent when
    /// the answer is no, and nothing is retried.
    Fresh(&'a (dyn Fn() -> bool + Send + Sync)),
}

/// The client request body. axum's incoming-body stream is `Send` but
/// not `Sync` (it is an unsync box), while hyper's client wants both;
/// the mutex serializes polling, which hyper only ever drives from one
/// task, and makes the wrapper honestly `Sync`. `exact` is `Some(0)`
/// for the empty-body case so no chunked framing is invented for a
/// plain GET; a streamed client body reports an unknown length.
type FrameStream = Pin<Box<dyn Stream<Item = Result<Frame<Bytes>, BoxError>> + Send>>;

pub struct LockedStreamBody {
    stream: std::sync::Mutex<FrameStream>,
    exact: Option<u64>,
}

impl LockedStreamBody {
    fn streamed(body: Body) -> Self {
        let frames = body.into_data_stream().map(|result| {
            result
                .map(Frame::data)
                .map_err(|error| -> BoxError { Box::new(io::Error::other(error)) })
        });
        Self {
            stream: std::sync::Mutex::new(Box::pin(frames)),
            exact: None,
        }
    }

    fn empty() -> Self {
        let frames = futures_util::stream::empty::<Result<Frame<Bytes>, BoxError>>();
        Self {
            stream: std::sync::Mutex::new(Box::pin(frames)),
            exact: Some(0),
        }
    }
}

impl http_body::Body for LockedStreamBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let mut guard = self.stream.lock().expect("body stream mutex");
        guard.as_mut().poll_next(cx)
    }

    fn size_hint(&self) -> SizeHint {
        match self.exact {
            Some(len) => SizeHint::with_exact(len),
            None => SizeHint::default(),
        }
    }
}

pub fn build_client() -> GatewayClient {
    Client::builder(TokioExecutor::new()).build(HttpConnector::new())
}

// Headers a browser must never be able to set toward a service: RC3's
// INTERNAL_HEADERS strip list, plus the hop-by-hop framing headers hyper
// regenerates for the upstream leg.
const STRIPPED: [&str; 12] = [
    "expect",
    "x-user-id",
    "x-from-agent",
    "x-role",
    "x-nexus-service-key",
    "host",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "te",
    "trailer",
    "proxy-authorization",
];

/// Forwards one request. `user_id` is present only after a successful
/// session check; the service key is always injected when configured.
pub async fn forward(
    link: Link<'_>,
    config: &GatewayConfig,
    request: Request<Body>,
    upstream: &Uri,
    prefix: &str,
    user_id: Option<String>,
    cors_headers: &[(HeaderName, HeaderValue)],
) -> Response {
    let (parts, body) = request.into_parts();
    let Some(uri) = upstream_uri(&parts, upstream, prefix) else {
        return with_cors(errors::proxy_reset(), cors_headers);
    };
    let hyper_body = if has_streamed_body(&parts.headers) {
        LockedStreamBody::streamed(body)
    } else {
        LockedStreamBody::empty()
    };
    let mut builder = hyper::http::Request::builder()
        .method(parts.method.clone())
        .uri(uri);
    for (name, value) in parts.headers.iter() {
        if STRIPPED.contains(&name.as_str()) {
            continue;
        }
        builder = builder.header(name.clone(), value.clone());
    }
    // Identity: stripped above, re-injected only from the verified
    // session — a forged client copy can never survive the trip.
    if let Some(user_id) = &user_id
        && let Ok(value) = HeaderValue::try_from(user_id.as_str())
    {
        builder = builder.header("x-user-id", value);
    }
    if !config.service_key.is_empty()
        && let Ok(value) = HeaderValue::try_from(config.service_key.as_str())
    {
        builder = builder.header("x-nexus-service-key", value);
    }
    if let Some(authority) = upstream.authority()
        && let Ok(value) = HeaderValue::try_from(authority.as_str())
    {
        builder = builder.header(header::HOST, value);
    }
    let hyper_request = match builder.body(hyper_body) {
        Ok(request) => request,
        Err(_) => return with_cors(errors::proxy_reset(), cors_headers),
    };
    let answered = match link {
        Link::Pooled(client) => client.request(hyper_request).await.map_err(|error| {
            if is_refused(&error) {
                errors::service_unavailable()
            } else {
                errors::proxy_reset()
            }
        }),
        Link::Fresh(may_send) => send_fresh(hyper_request, may_send).await,
    };
    match answered {
        Ok(upstream_response) => {
            let (parts, upstream_body) = upstream_response.into_parts();
            let mut response = Response::new(Body::new(upstream_body));
            *response.status_mut() = parts.status;
            cors::apply(response.headers_mut(), cors_headers);
            let mut seen: Vec<HeaderName> = Vec::new();
            for (name, value) in parts.headers.iter() {
                if matches!(
                    name.as_str(),
                    "transfer-encoding" | "connection" | "keep-alive"
                ) {
                    continue;
                }
                if !seen.contains(name) {
                    seen.push(name.clone());
                    response.headers_mut().remove(name);
                }
                let value = if name.as_str().eq_ignore_ascii_case("content-type") {
                    express_content_type(value)
                } else {
                    value.clone()
                };
                response.headers_mut().append(name.clone(), value);
            }
            response
        }
        Err(refusal) => with_cors(refusal, cors_headers),
    }
}

async fn send_fresh(
    mut request: hyper::Request<LockedStreamBody>,
    may_send: &(dyn Fn() -> bool + Send + Sync),
) -> Result<hyper::Response<Incoming>, Response> {
    let uri = request.uri();
    let (Some(host), port) = (uri.host(), uri.port_u16().unwrap_or(80)) else {
        return Err(errors::proxy_reset());
    };
    // Uri keeps the brackets of an IPv6 literal.
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let stream = match TcpStream::connect((host, port)).await {
        Ok(stream) => stream,
        Err(error) if is_refused(&error) => return Err(errors::service_unavailable()),
        Err(_) => return Err(errors::proxy_reset()),
    };
    if !may_send() {
        return Err(errors::service_unavailable());
    }
    let origin_form = uri.path_and_query().map_or("/", |pq| pq.as_str()).parse();
    *request.uri_mut() = origin_form.map_err(|_| errors::proxy_reset())?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| errors::proxy_reset())?;
    tokio::spawn(connection);
    sender
        .send_request(request)
        .await
        .map_err(|_| errors::proxy_reset())
}

/// Express 5 `res.set("content-type", value)` runs the value through
/// `mime.contentType()`: a textual media type with no charset parameter
/// gains `; charset=utf-8`; anything else (a charset already present, a
/// binary or unknown type) passes through unchanged. The textual set is
/// mime-db's UTF-8-charset types as the services here can produce them:
/// every `text/*`, plus `application/json`, `application/javascript` and
/// `application/manifest+json`.
fn express_content_type(value: &HeaderValue) -> HeaderValue {
    let Ok(text) = value.to_str() else {
        return value.clone();
    };
    let mut segments = text.split(';');
    let media = segments.next().unwrap_or("").trim().to_ascii_lowercase();
    let has_charset = segments.any(|param| {
        let param = param.trim();
        let name = param.split('=').next().unwrap_or("").trim();
        name.eq_ignore_ascii_case("charset")
    });
    if has_charset
        || !(media.starts_with("text/")
            || matches!(
                media.as_str(),
                "application/json" | "application/javascript" | "application/manifest+json"
            ))
    {
        return value.clone();
    }
    HeaderValue::try_from(format!("{text}; charset=utf-8")).unwrap_or_else(|_| value.clone())
}

fn with_cors(mut response: Response, cors_headers: &[(HeaderName, HeaderValue)]) -> Response {
    cors::apply(response.headers_mut(), cors_headers);
    response
}

// Original URL minus the mount prefix (`^/auth` in RC3), empty becoming
// `/` and a bare query becoming `/?…` — express-http-proxy's joining.
fn upstream_uri(parts: &axum::http::request::Parts, upstream: &Uri, prefix: &str) -> Option<Uri> {
    let original = parts
        .uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let stripped = original.strip_prefix(prefix).unwrap_or(original);
    let path_and_query = if stripped.is_empty() {
        "/".to_string()
    } else if let Some(query) = stripped.strip_prefix('?') {
        format!("/?{query}")
    } else {
        stripped.to_string()
    };
    let scheme = upstream.scheme_str().unwrap_or("http");
    let authority = upstream.authority().map(|a| a.as_str()).unwrap_or("");
    format!("{scheme}://{authority}{path_and_query}")
        .parse()
        .ok()
}

// A request carries a streamable body when the client framed one:
// chunked, or a positive Content-Length. Anything else forwards empty,
// so a plain GET never acquires a chunked body on the upstream leg.
fn has_streamed_body(headers: &axum::http::HeaderMap) -> bool {
    if headers.contains_key(header::TRANSFER_ENCODING) {
        return true;
    }
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .is_some_and(|len| len > 0)
}

fn is_refused(error: &(dyn StdError + 'static)) -> bool {
    let mut current: Option<&(dyn StdError + 'static)> = Some(error);
    while let Some(err) = current {
        if let Some(io_error) = err.downcast_ref::<io::Error>()
            && io_error.kind() == io::ErrorKind::ConnectionRefused
        {
            return true;
        }
        current = err.source();
    }
    false
}
