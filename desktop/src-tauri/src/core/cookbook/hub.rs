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
}

impl std::fmt::Display for HubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HubError::NotFound => f.write_str("not found"),
            HubError::Unauthorized => f.write_str("unauthorized"),
            HubError::Transient(_) => f.write_str("Hub temporarily unavailable"),
            HubError::Invalid => f.write_str("invalid Hub response"),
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

/// Hyper handles framing; redirect and credential policy stay local.
pub struct HttpHub {
    config: Option<Arc<rustls::ClientConfig>>,
}

impl HttpHub {
    /// Replay and fixture routers have no TLS client and fail before DNS.
    pub fn offline() -> Self {
        Self { config: None }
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
        Self { config }
    }
}

fn status_error(status: u16) -> HubError {
    match status {
        404 => HubError::NotFound,
        401 | 403 => HubError::Unauthorized,
        429 => HubError::Transient(format!("upstream HTTP {status}")),
        500..=599 => HubError::Transient(format!("upstream HTTP {status}")),
        416 => HubError::Transient("range not satisfiable".to_string()),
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
        let config = self.config.clone().ok_or(HubError::Invalid)?;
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
        let name = rustls::pki_types::ServerName::try_from(host.to_owned())
            .map_err(|_| HubError::Invalid)?;
        let tcp = TcpStream::connect((host, 443))
            .await
            .map_err(|_| transient())?;
        let tls = tokio_rustls::TlsConnector::from(config)
            .connect(name, tcp)
            .await
            .map_err(|_| transient())?;
        let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
            .max_buf_size(MAX_HEADERS)
            .handshake(TokioIo::new(tls))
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
        Ok(Some(HubBody {
            length,
            etag,
            stream: response.stream,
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
}
