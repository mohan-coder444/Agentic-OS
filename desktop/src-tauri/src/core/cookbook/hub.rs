// The Hugging Face hub surface the download manager needs: list a repo at a
// pinned revision, head a file for its size/validators, and stream a byte
// range of it. Everything here is HTTPS to `huggingface.co` (redirects may
// land on `*.huggingface.co` / `*.hf.co` CDNs), ring TLS with webpki roots —
// the same stack `core::firebase` already uses, so no new crypto enters the
// tree. The `Authorization` header is sent only to `huggingface.co` itself,
// never to a CDN redirect target.

use std::pin::Pin;
use std::sync::Arc;

use axum::body::Bytes;
use axum::http::{HeaderMap, Request, header};
use futures_core::Stream;
use futures_util::{StreamExt, stream};
use http_body_util::{BodyExt, Empty};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use url::Url;

use super::BoxFut;

/// One repo listing at one pinned revision.
pub struct Listing {
    pub revision: String,
    pub files: Vec<String>,
}

/// What a HEAD on a resolved file reports.
pub struct Head {
    pub length: Option<u64>,
    pub accepts_ranges: bool,
    pub etag: Option<String>,
}

/// The failure classes the download manager acts on: `NotFound` and
/// `Unauthorized` are terminal for the job, `Transient` retries, `Invalid`
/// is a malformed answer no retry will fix. Messages never carry a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubError {
    NotFound,
    Unauthorized,
    Transient(String),
    Invalid,
    /// HTTP 416: the requested span no longer exists upstream, so the file
    /// changed since its metadata was read. Retrying the same span cannot help.
    RangeUnsatisfiable,
}

impl std::fmt::Display for HubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HubError::NotFound => f.write_str("not found"),
            HubError::Unauthorized => f.write_str("unauthorized"),
            HubError::Transient(_) => f.write_str("Hub temporarily unavailable"),
            HubError::Invalid => f.write_str("invalid Hub response"),
            HubError::RangeUnsatisfiable => f.write_str("Hub file changed during download"),
        }
    }
}

impl std::error::Error for HubError {}

/// One `get` response: the bytes still to come as a stream, how many there
/// should be and the object validator. Ranges are checked before returning.
pub struct HubBody {
    pub length: Option<u64>,
    pub etag: Option<String>,
    pub stream: Pin<Box<dyn Stream<Item = Result<Bytes, HubError>> + Send>>,
}

/// The hub operations the download manager drives.
pub trait HubApi: Send + Sync {
    fn list(&self, repo_id: &str, token: Option<&str>) -> BoxFut<'_, Result<Listing, HubError>>;
    fn head(
        &self,
        repo_id: &str,
        revision: &str,
        file: &str,
        token: Option<&str>,
    ) -> BoxFut<'_, Result<Head, HubError>>;
    /// `range` is an inclusive `(first, last)` byte range.
    fn get(
        &self,
        repo_id: &str,
        revision: &str,
        file: &str,
        range: Option<(u64, u64)>,
        token: Option<&str>,
    ) -> BoxFut<'_, Result<HubBody, HubError>>;

    /// A ranged GET must return the exact requested interval. `None` means
    /// HTTP 200 (range ignored); discard all segments and start from zero.
    /// In-memory hubs with no HTTP framing can serve exact slices directly.
    fn range(
        &self,
        repo: &str,
        revision: &str,
        file: &str,
        span: (u64, u64),
        _total: u64,
        token: Option<&str>,
    ) -> BoxFut<'_, Result<Option<HubBody>, HubError>> {
        let response = self.get(repo, revision, file, Some(span), token);
        Box::pin(async move { response.await.map(Some) })
    }
}

/// Whether a redirect target host may be followed at all: the hub itself or
/// one of its CDN suffixes, over HTTPS (the scheme check lives in
/// [`redirect_target`]).
pub fn host_allowed(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "huggingface.co" || host.ends_with(".huggingface.co") || host.ends_with(".hf.co")
}

/// Whether the `Authorization` header may be sent to `host`: exactly the hub,
/// never a CDN.
pub fn authorization_allowed(host: &str) -> bool {
    host.eq_ignore_ascii_case("huggingface.co")
}

/// Resolves a redirect `Location` against `current`, refusing anything that
/// is not HTTPS on an allowed host. Relative locations stay on the hub.
pub fn redirect_target(current: &str, location: &str) -> Result<String, HubError> {
    let base = Url::parse(current).map_err(|_| HubError::Invalid)?;
    let joined = base.join(location).map_err(|_| HubError::Invalid)?;
    if joined.scheme() != "https"
        || !joined.username().is_empty()
        || joined.password().is_some()
        || joined.port().is_some()
    {
        return Err(HubError::Invalid);
    }
    let host = joined.host_str().ok_or(HubError::Invalid)?;
    if !host_allowed(host) {
        return Err(HubError::Invalid);
    }
    Ok(joined.to_string())
}

const HUB_HOST: &str = "huggingface.co";
const MAX_REDIRECTS: usize = 5;
const MAX_HEADERS: usize = 64 * 1024;
const MAX_LISTING: u64 = 8 * 1024 * 1024;

/// Any transport a request can run over. Tests substitute an in-memory duplex.
pub trait DuplexIo: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> DuplexIo for T {}

pub struct Socket(Pin<Box<dyn DuplexIo>>);

impl Socket {
    pub fn new<T: DuplexIo + 'static>(io: T) -> Self {
        Self(Box::pin(io))
    }
}

impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.0.as_mut().poll_read(cx, buf)
    }
}

impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.0.as_mut().poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.0.as_mut().poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.0.as_mut().poll_shutdown(cx)
    }
}

/// Opens the transport for one request to an already-allowed host.
pub trait Dialer: Send + Sync {
    fn dial(&self, host: &str) -> BoxFut<'_, Result<Socket, HubError>>;
}

/// Production transport: TCP to port 443 with a rustls handshake.
struct TlsDialer {
    config: Arc<rustls::ClientConfig>,
}

impl Dialer for TlsDialer {
    fn dial(&self, host: &str) -> BoxFut<'_, Result<Socket, HubError>> {
        let config = self.config.clone();
        let host = host.to_owned();
        Box::pin(async move {
            let name = rustls::pki_types::ServerName::try_from(host.clone())
                .map_err(|_| HubError::Invalid)?;
            let tcp = TcpStream::connect((host.as_str(), 443))
                .await
                .map_err(|_| transient())?;
            let tls = tokio_rustls::TlsConnector::from(config)
                .connect(name, tcp)
                .await
                .map_err(|_| transient())?;
            Ok(Socket::new(tls))
        })
    }
}

/// Hyper handles framing; redirect and credential policy stay local.
pub struct HttpHub {
    dialer: Option<Arc<dyn Dialer>>,
}

impl HttpHub {
    /// Replay and fixture routers have no TLS client and fail before DNS.
    pub fn offline() -> Self {
        Self { dialer: None }
    }
    /// Builds the ring + webpki-roots client config. A build failure leaves
    /// the client disabled, as for replay.
    #[allow(deprecated)] // ring's provider is the non-PQ default rustls 0.23 builds with
    pub fn production() -> Self {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .ok()
        .map(|builder| builder.with_root_certificates(roots))
        .map(|config| config.with_no_client_auth())
        .map(Arc::new);
        Self {
            dialer: config.map(|config| Arc::new(TlsDialer { config }) as Arc<dyn Dialer>),
        }
    }
}

fn status_error(status: u16) -> HubError {
    match status {
        404 => HubError::NotFound,
        401 | 403 => HubError::Unauthorized,
        429 => HubError::Transient(format!("upstream HTTP {status}")),
        500..=599 => HubError::Transient(format!("upstream HTTP {status}")),
        416 => HubError::RangeUnsatisfiable,
        _ => HubError::Invalid,
    }
}

/// One path segment, percent-encoded: unreserved and sub-delim characters
/// pass through, everything else (spaces included) is `%XX`.
fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        let plain = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
            );
        if plain {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn resolve_url(repo_id: &str, revision: &str, file: &str) -> String {
    format!(
        "https://{HUB_HOST}/{}/resolve/{}/{}",
        encode_path(repo_id),
        encode_segment(revision),
        encode_path(file)
    )
}

fn normalize_etag(value: &str) -> Option<String> {
    let value = value.trim();
    let value = value.strip_prefix("W/").unwrap_or(value);
    let value = value.trim().trim_matches('"');
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// A 64-hex tag is the file's SHA-256 (the hub's LFS pointer), so a body that
/// carries one is checked against it before it is published.
fn is_sha256_hex(tag: &str) -> bool {
    tag.len() == 64 && tag.bytes().all(|b| b.is_ascii_hexdigit())
}

impl HubApi for HttpHub {
    fn list(&self, repo_id: &str, token: Option<&str>) -> BoxFut<'_, Result<Listing, HubError>> {
        let url = format!("https://{HUB_HOST}/api/models/{}", encode_path(repo_id));
        Box::pin(self.list_boxed(url, token.map(str::to_string)))
    }

    fn head(
        &self,
        repo_id: &str,
        revision: &str,
        file: &str,
        token: Option<&str>,
    ) -> BoxFut<'_, Result<Head, HubError>> {
        let url = resolve_url(repo_id, revision, file);
        Box::pin(self.head_boxed(url, revision.to_owned(), token.map(str::to_string)))
    }

    fn get(
        &self,
        repo_id: &str,
        revision: &str,
        file: &str,
        range: Option<(u64, u64)>,
        token: Option<&str>,
    ) -> BoxFut<'_, Result<HubBody, HubError>> {
        let url = resolve_url(repo_id, revision, file);
        let result = self.execute(
            "GET",
            url,
            Some(revision.to_owned()),
            range,
            None,
            token.map(str::to_owned),
        );
        Box::pin(async move { result.await?.ok_or(HubError::Invalid) })
    }

    fn range(
        &self,
        repo: &str,
        revision: &str,
        file: &str,
        span: (u64, u64),
        total: u64,
        token: Option<&str>,
    ) -> BoxFut<'_, Result<Option<HubBody>, HubError>> {
        Box::pin(self.execute(
            "GET",
            resolve_url(repo, revision, file),
            Some(revision.to_owned()),
            Some(span),
            Some(total),
            token.map(str::to_owned),
        ))
    }
}

fn transient() -> HubError {
    HubError::Transient("connection interrupted".into())
}

fn field<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, HubError> {
    let mut values = headers.get_all(name).iter();
    let first = values.next();
    if values.next().is_some() {
        return Err(HubError::Invalid);
    }
    first
        .map(|v| v.to_str().map_err(|_| HubError::Invalid))
        .transpose()
}

fn checked_length(
    status: u16,
    headers: &HeaderMap,
    range: Option<(u64, u64)>,
    expected: Option<u64>,
) -> Result<Option<u64>, HubError> {
    let length = field(headers, "content-length")?
        .map(str::parse::<u64>)
        .transpose()
        .map_err(|_| HubError::Invalid)?;
    let content_range = field(headers, "content-range")?;
    match (status, range, content_range) {
        (200, None, None) => Ok(length),
        (206, Some((start, end)), Some(value)) if start <= end => {
            let (prefix, total) = value.split_once('/').ok_or(HubError::Invalid)?;
            let total = total.parse::<u64>().map_err(|_| HubError::Invalid)?;
            if prefix != format!("bytes {start}-{end}")
                || total <= end
                || expected.is_some_and(|n| n != total)
                || length.is_some_and(|n| n != end - start + 1)
            {
                return Err(HubError::Invalid);
            }
            Ok(Some(end - start + 1))
        }
        _ => Err(status_error(status)),
    }
}

type BodyStream = Pin<Box<dyn Stream<Item = Result<Bytes, HubError>> + Send>>;
struct Response {
    status: u16,
    headers: HeaderMap,
    stream: BodyStream,
}

impl HttpHub {
    async fn send(
        &self,
        url: &Url,
        method: &str,
        range: Option<(u64, u64)>,
        token: Option<&str>,
    ) -> Result<Response, HubError> {
        let dialer = self.dialer.clone().ok_or(HubError::Invalid)?;
        let host = url
            .host_str()
            .filter(|h| host_allowed(h))
            .ok_or(HubError::Invalid)?;
        let mut request = Request::builder()
            .method(method)
            .uri(&url[url::Position::BeforePath..url::Position::AfterQuery])
            .header(header::HOST, host)
            .header(header::CONNECTION, "close")
            .header(header::ACCEPT_ENCODING, "identity");
        if let Some(token) = token.filter(|_| authorization_allowed(host)) {
            let mut value = header::HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| HubError::Invalid)?;
            value.set_sensitive(true);
            request = request.header(header::AUTHORIZATION, value);
        }
        if let Some((first, last)) = range {
            request = request.header(header::RANGE, format!("bytes={first}-{last}"));
        }
        let request = request
            .body(Empty::<Bytes>::new())
            .map_err(|_| HubError::Invalid)?;
        let io = dialer.dial(host).await?;
        let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
            .max_buf_size(MAX_HEADERS)
            .handshake(TokioIo::new(io))
            .await
            .map_err(|_| transient())?;
        // Drive the connection in the caller's future. Dropping a timed-out
        // request, a redirect or a cancelled segment drops its socket too.
        let mut driver = Box::pin(connection);
        let mut response = Box::pin(sender.send_request(request));
        let mut ended = false;
        let response = tokio::select! {
            result = &mut response => result,
            result = &mut driver => {
                result.map_err(|_|transient())?;
                ended = true;
                response.await
            }
        }
        .map_err(|_| transient())?;
        let (parts, body) = response.into_parts();
        let mut data = body.into_data_stream();
        let stream = stream::poll_fn(move |cx| {
            if !ended && let std::task::Poll::Ready(result) = driver.as_mut().poll(cx) {
                ended = true;
                if result.is_err() {
                    return std::task::Poll::Ready(Some(Err(transient())));
                }
            }
            data.poll_next_unpin(cx)
                .map(|item| item.map(|r| r.map_err(|_| transient())))
        });
        Ok(Response {
            status: parts.status.as_u16(),
            headers: parts.headers,
            stream: Box::pin(stream),
        })
    }

    async fn request(
        &self,
        method: &str,
        mut url: String,
        revision: Option<&str>,
        range: Option<(u64, u64)>,
        mut token: Option<String>,
    ) -> Result<(Response, Option<String>), HubError> {
        let mut linked = None;
        for _ in 0..=MAX_REDIRECTS {
            let parsed = Url::parse(&url).map_err(|_| HubError::Invalid)?;
            if parsed.host_str() != Some(HUB_HOST) {
                token = None;
            }
            let response = self.send(&parsed, method, range, token.as_deref()).await?;
            let headers = &response.headers;
            if let (Some(pin), Some(actual)) = (revision, field(headers, "x-repo-commit")?)
                && actual != pin
            {
                return Err(HubError::Invalid);
            }
            if let Some(tag) = field(headers, "x-linked-etag")?.and_then(normalize_etag) {
                if linked.as_ref().is_some_and(|prev| prev != &tag) {
                    return Err(HubError::Invalid);
                }
                linked = Some(tag);
            }
            if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
                url = redirect_target(&url, field(headers, "location")?.ok_or(HubError::Invalid)?)?;
                continue;
            }
            if field(headers, "content-encoding")?
                .is_some_and(|s| !s.eq_ignore_ascii_case("identity"))
            {
                return Err(HubError::Invalid);
            }
            let etag = linked.or(field(headers, "etag")?.and_then(normalize_etag));
            return Ok((response, etag));
        }
        Err(HubError::Invalid)
    }

    async fn execute(
        &self,
        method: &str,
        url: String,
        revision: Option<String>,
        range: Option<(u64, u64)>,
        total: Option<u64>,
        token: Option<String>,
    ) -> Result<Option<HubBody>, HubError> {
        let (response, etag) = self
            .request(method, url, revision.as_deref(), range, token)
            .await?;
        if range.is_some() && response.status == 200 {
            return Ok(None);
        }
        let length = checked_length(response.status, &response.headers, range, total)?;
        let chunked = field(&response.headers, "transfer-encoding")?
            .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
        let verified = etag.as_deref().is_some_and(is_sha256_hex);
        // A body read to connection close looks the same whether it was cut
        // short or complete. Only a digest can tell, so without one the stream
        // ends in an error and the bytes are never published.
        let stream = if length.is_some() || chunked || verified {
            response.stream
        } else {
            Box::pin(
                response
                    .stream
                    .chain(stream::once(std::future::ready(Err(transient())))),
            )
        };
        Ok(Some(HubBody {
            length,
            etag,
            stream,
        }))
    }

    async fn list_boxed(&self, url: String, token: Option<String>) -> Result<Listing, HubError> {
        let mut body = self
            .execute("GET", url, None, None, None, token)
            .await?
            .ok_or(HubError::Invalid)?;
        let mut data = Vec::new();
        while let Some(chunk) = body.stream.next().await {
            let chunk = chunk?;
            if data.len() + chunk.len() > MAX_LISTING as usize {
                return Err(HubError::Invalid);
            }
            data.extend_from_slice(&chunk);
        }
        let parsed: Value = serde_json::from_slice(&data).map_err(|_| HubError::Invalid)?;
        let revision = parsed["sha"]
            .as_str()
            .filter(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or(HubError::Invalid)?
            .to_owned();
        let files = parsed["siblings"]
            .as_array()
            .ok_or(HubError::Invalid)?
            .iter()
            .map(|f| {
                f["rfilename"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or(HubError::Invalid)
            })
            .collect::<Result<_, _>>()?;
        Ok(Listing { revision, files })
    }

    async fn head_boxed(
        &self,
        url: String,
        revision: String,
        token: Option<String>,
    ) -> Result<Head, HubError> {
        let (response, etag) = self
            .request("HEAD", url, Some(&revision), None, token)
            .await?;
        let length = checked_length(response.status, &response.headers, None, None)?;
        let accepts_ranges = field(&response.headers, "accept-ranges")?
            .is_some_and(|s| s.eq_ignore_ascii_case("bytes"));
        Ok(Head {
            length,
            accepts_ranges,
            etag,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_exact_status_span_total_and_length() {
        let mut h = HeaderMap::new();
        h.insert("content-length", "10".parse().unwrap());
        let check =
            |status, headers: &HeaderMap| checked_length(status, headers, Some((10, 19)), Some(40));
        assert!(check(206, &h).is_err());
        for bad in [
            "bytes 0-9/40",
            "bytes 10-19/41",
            "bytes 10-19/*",
            "bytes 10-18/40",
        ] {
            h.insert("content-range", bad.parse().unwrap());
            assert!(check(206, &h).is_err());
        }
        h.insert("content-range", "bytes 10-19/40".parse().unwrap());
        assert_eq!(check(206, &h), Ok(Some(10)));
        assert!(check(200, &h).is_err());
        h.insert("content-length", "9".parse().unwrap());
        assert!(check(206, &h).is_err());
    }

    use std::collections::VecDeque;
    use std::sync::Mutex as StdMutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const REV: &str = "0123456789abcdef0123456789abcdef01234567";
    const DIGEST: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";

    /// Scripted peers: each dial pops one response and records the request head.
    #[derive(Default)]
    struct Script {
        responses: StdMutex<VecDeque<Vec<u8>>>,
        requests: Arc<StdMutex<Vec<(String, String)>>>,
    }

    struct MemoryDialer(Arc<Script>);

    impl Dialer for MemoryDialer {
        fn dial(&self, host: &str) -> BoxFut<'_, Result<Socket, HubError>> {
            let script = self.0.clone();
            let host = host.to_owned();
            Box::pin(async move {
                let response = script
                    .responses
                    .lock()
                    .unwrap()
                    .pop_front()
                    .ok_or(HubError::Invalid)?;
                let (client, mut server) = tokio::io::duplex(64 * 1024);
                let requests = script.requests.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        match server.read(&mut byte).await {
                            Ok(1) => head.push(byte[0]),
                            _ => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&head).into_owned();
                    requests.lock().unwrap().push((host, text));
                    let _ = server.write_all(&response).await;
                    let _ = server.shutdown().await;
                });
                Ok(Socket::new(client))
            })
        }
    }

    fn http(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {status}\r\nconnection: close\r\n");
        for (name, value) in headers {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
        out.push_str("\r\n");
        let mut bytes = out.into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    type Requests = Arc<StdMutex<Vec<(String, String)>>>;

    fn scripted(responses: Vec<Vec<u8>>) -> (HttpHub, Requests) {
        let script = Arc::new(Script {
            responses: StdMutex::new(responses.into()),
            requests: Arc::default(),
        });
        let requests = script.requests.clone();
        let hub = HttpHub {
            dialer: Some(Arc::new(MemoryDialer(script))),
        };
        (hub, requests)
    }

    async fn collect(body: HubBody) -> Result<Vec<u8>, HubError> {
        let mut stream = body.stream;
        let mut out = Vec::new();
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }

    fn header_lines(head: &str) -> String {
        head.to_ascii_lowercase()
    }

    #[tokio::test]
    async fn range_request_sends_exact_span_and_hub_auth_only() {
        let body = b"0123456789";
        let (hub, requests) = scripted(vec![http(
            "206 Partial Content",
            &[
                ("content-length", "10"),
                ("content-range", "bytes 10-19/40"),
                ("etag", "\"abc\""),
            ],
            body,
        )]);
        let got = hub
            .range(
                "org/name",
                REV,
                "model.gguf",
                (10, 19),
                40,
                Some("hf_SYNTH"),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.length, Some(10));
        assert_eq!(collect(got).await.unwrap(), body);
        let requests = requests.lock().unwrap();
        let (host, head) = &requests[0];
        let lines = header_lines(head);
        assert_eq!(host, "huggingface.co");
        assert!(lines.contains("range: bytes=10-19\r\n"), "{head}");
        assert!(
            lines.contains("authorization: bearer hf_synth\r\n"),
            "{head}"
        );
        assert!(lines.contains(&format!("/{REV}/model.gguf")), "{head}");
    }

    #[tokio::test]
    async fn authorization_is_dropped_on_cdn_redirect_and_never_returns() {
        let (hub, requests) = scripted(vec![
            http(
                "302 Found",
                &[("location", "https://cdn-lfs.hf.co/blob/1")],
                b"",
            ),
            http(
                "302 Found",
                &[("location", "https://huggingface.co/back/2")],
                b"",
            ),
            http("200 OK", &[("content-length", "3")], b"abc"),
        ]);
        let body = hub
            .get("org/name", REV, "model.gguf", None, Some("hf_SYNTH"))
            .await
            .unwrap();
        assert_eq!(collect(body).await.unwrap(), b"abc");
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(
            requests[0]
                .1
                .to_ascii_lowercase()
                .contains("authorization: bearer hf_synth")
        );
        assert_eq!(requests[1].0, "cdn-lfs.hf.co");
        assert!(!requests[1].1.to_ascii_lowercase().contains("authorization"));
        assert!(!requests[2].1.to_ascii_lowercase().contains("authorization"));
    }

    #[tokio::test]
    async fn foreign_redirect_is_refused_before_dialing() {
        let (hub, requests) = scripted(vec![http(
            "302 Found",
            &[("location", "https://example.com/steal")],
            b"",
        )]);
        let result = hub
            .get("org/name", REV, "model.gguf", None, Some("hf_SYNTH"))
            .await;
        assert!(matches!(result, Err(HubError::Invalid)));
        assert_eq!(requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn redirect_loop_gives_up_after_five_hops() {
        let hop = || {
            http(
                "302 Found",
                &[("location", "https://huggingface.co/loop")],
                b"",
            )
        };
        let (hub, requests) = scripted((0..7).map(|_| hop()).collect());
        let result = hub.get("org/name", REV, "model.gguf", None, None).await;
        assert!(matches!(result, Err(HubError::Invalid)));
        assert_eq!(requests.lock().unwrap().len(), 6);
    }

    #[tokio::test]
    async fn commit_mismatch_is_invalid() {
        let (hub, _) = scripted(vec![http(
            "200 OK",
            &[
                ("content-length", "3"),
                ("x-repo-commit", "ffffffffffffffffffffffffffffffffffffffff"),
            ],
            b"abc",
        )]);
        let result = hub.get("org/name", REV, "model.gguf", None, None).await;
        assert!(matches!(result, Err(HubError::Invalid)));
    }

    #[tokio::test]
    async fn linked_etag_is_the_validator() {
        let linked = format!("\"{DIGEST}\"");
        let (hub, _) = scripted(vec![http(
            "200 OK",
            &[
                ("content-length", "3"),
                ("etag", "\"unrelated\""),
                ("x-linked-etag", linked.as_str()),
            ],
            b"abc",
        )]);
        let got = hub
            .get("org/name", REV, "model.gguf", None, None)
            .await
            .unwrap();
        assert_eq!(got.etag.as_deref(), Some(DIGEST));
    }

    #[tokio::test]
    async fn ignored_range_is_reported_as_none() {
        let (hub, _) = scripted(vec![http(
            "200 OK",
            &[("content-length", "40")],
            &[0u8; 40],
        )]);
        let got = hub
            .range("org/name", REV, "model.gguf", (10, 19), 40, None)
            .await
            .unwrap();
        assert!(got.is_none());
    }

    #[tokio::test]
    async fn content_range_must_match_the_request_exactly() {
        let bad = http(
            "206 Partial Content",
            &[("content-length", "10"), ("content-range", "bytes 0-9/40")],
            b"0123456789",
        );
        let good = http(
            "206 Partial Content",
            &[
                ("content-length", "10"),
                ("content-range", "bytes 10-19/40"),
            ],
            b"0123456789",
        );
        let (hub, _) = scripted(vec![bad, good]);
        let result = hub
            .range("org/name", REV, "m.gguf", (10, 19), 40, None)
            .await;
        assert!(matches!(result, Err(HubError::Invalid)));
        let got = hub
            .range("org/name", REV, "m.gguf", (10, 19), 40, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(collect(got).await.unwrap(), b"0123456789");
    }

    #[tokio::test]
    async fn chunked_unknown_length_stream_is_kept() {
        let chunked = b"3\r\nabc\r\n0\r\n\r\n";
        let (hub, _) = scripted(vec![http(
            "200 OK",
            &[("transfer-encoding", "chunked")],
            chunked,
        )]);
        let got = hub
            .get("org/name", REV, "model.gguf", None, None)
            .await
            .unwrap();
        assert_eq!(collect(got).await.unwrap(), b"abc");
    }

    #[tokio::test]
    async fn eof_delimited_body_without_length_or_digest_is_not_published() {
        let (hub, _) = scripted(vec![http("200 OK", &[], b"abc")]);
        let got = hub
            .get("org/name", REV, "model.gguf", None, None)
            .await
            .unwrap();
        assert!(collect(got).await.is_err());
    }

    #[tokio::test]
    async fn eof_delimited_body_with_sha256_validator_is_left_to_digest_check() {
        let sha = format!("\"{DIGEST}\"");
        let (hub, _) = scripted(vec![http("200 OK", &[("etag", sha.as_str())], b"abc")]);
        let got = hub
            .get("org/name", REV, "model.gguf", None, None)
            .await
            .unwrap();
        assert_eq!(collect(got).await.unwrap(), b"abc");
    }
}
