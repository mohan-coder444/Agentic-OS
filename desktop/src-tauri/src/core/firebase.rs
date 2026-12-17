// Firebase ID-token verification without the service account's private
// key (Decision 6): Google's public certificates are fetched from the
// same URL firebase-admin uses, cached by `Cache-Control: max-age`
// (1 h default when absent), and RS256 signatures verified with `ring`.
// Everything — including certificate fetch/parse failure, which
// firebase-admin surfaces as KEY_FETCH_ERROR -> INVALID_ARGUMENT ->
// `auth/argument-error` — maps to RC3's rejected-token 401. Claims
// follow firebase-admin 13.10 exactly (`token-verifier.js`
// verifyContent, then jsonwebtoken verify): RS256, kid in the cert
// set, signature, `nbf`/`exp` temporal checks inside jsonwebtoken,
// `aud`, `iss`, `sub`. There are deliberately no `iat`/`auth_time`
// checks (firebase-admin performs none). `sub` length counts UTF-16
// units, as JS `.length` does.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex;

use super::http::utf16_len;

/// firebase-admin's `CLIENT_CERT_URL`.
pub const GOOGLE_CERT_URL: &str =
    "https://www.googleapis.com/robot/v1/metadata/x509/securetoken@system.gserviceaccount.com";
const DEFAULT_MAX_AGE: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedToken {
    pub uid: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub picture: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyError {
    /// The token is rejected: structure, algorithm, signature, claims —
    /// or certificates that could not be obtained or parsed (which
    /// firebase-admin likewise turns into `auth/argument-error`).
    Rejected,
}

pub trait IdTokenVerifier: Send + Sync {
    fn verify<'a>(
        &'a self,
        id_token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<VerifiedToken, VerifyError>> + Send + 'a>>;
}

/// One certificate fetch: the raw JSON body (kid -> PEM) and its
/// `Cache-Control: max-age`.
#[derive(Clone, Debug)]
pub struct CertFetch {
    pub body: String,
    pub max_age: Option<Duration>,
}

pub trait CertSource: Send + Sync {
    fn fetch<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<CertFetch, ()>> + Send + 'a>>;
}

/// The real source: Google's certs over HTTPS (rustls, Mozilla roots).
pub struct GoogleCertSource;

impl GoogleCertSource {
    pub fn new() -> Self {
        Self
    }
}

impl Default for GoogleCertSource {
    fn default() -> Self {
        Self::new()
    }
}

impl CertSource for GoogleCertSource {
    fn fetch<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<CertFetch, ()>> + Send + 'a>> {
        Box::pin(async move {
            tokio::time::timeout(Duration::from_secs(15), fetch_google_certs())
                .await
                .map_err(|_| ())?
        })
    }
}

/// A certificate source that always fails, without touching the
/// network. The standalone `nexus-core --replay` binary uses it: real
/// Google tokens cannot be recorded, so the replay only exercises
/// rejected tokens, and those must be rejected without contacting
/// Google. Every verification through this source ends as RC3's 401
/// "Invalid or expired token".
pub struct UnavailableCertSource;

impl CertSource for UnavailableCertSource {
    fn fetch<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<CertFetch, ()>> + Send + 'a>> {
        Box::pin(async move { Err(()) })
    }
}

/// kid -> (modulus, exponent), leading zero bytes trimmed: `ring`'s
/// SPKI verifier rejects a modulus INTEGER carrying the DER sign byte,
/// while its components verifier accepts the same key trimmed (found
/// by test; see the task report).
type RsaKey = (Vec<u8>, Vec<u8>);

struct CacheEntry {
    keys: HashMap<String, RsaKey>,
    expires_at: Instant,
}

pub struct GoogleVerifier {
    project_id: String,
    certs: Arc<dyn CertSource>,
    cache: Mutex<Option<CacheEntry>>,
    /// Serializes certificate refreshes so concurrent verifications
    /// share one in-flight fetch. Never held together with `cache`
    /// during the fetch itself; a still-valid cache is served without
    /// touching it, and a failed refresh leaves the cache untouched.
    refresh: Mutex<()>,
}

impl GoogleVerifier {
    pub fn new(project_id: impl Into<String>, certs: Arc<dyn CertSource>) -> Self {
        Self {
            project_id: project_id.into(),
            certs,
            cache: Mutex::new(None),
            refresh: Mutex::new(()),
        }
    }

    /// The production verifier: certificates from Google over HTTPS.
    pub fn with_google_certs(project_id: impl Into<String>) -> Self {
        Self::new(project_id, Arc::new(GoogleCertSource::new()))
    }

    async fn fresh_keys(&self) -> Option<HashMap<String, RsaKey>> {
        let guard = self.cache.lock().await;
        match guard.as_ref() {
            Some(entry) if entry.expires_at > Instant::now() => Some(entry.keys.clone()),
            _ => None,
        }
    }

    async fn store_keys(&self, keys: HashMap<String, RsaKey>, max_age: Duration) {
        let expires_at = Instant::now()
            .checked_add(max_age)
            .unwrap_or_else(|| Instant::now() + DEFAULT_MAX_AGE);
        *self.cache.lock().await = Some(CacheEntry { keys, expires_at });
    }

    async fn cached_keys(&self) -> Result<HashMap<String, RsaKey>, VerifyError> {
        if let Some(keys) = self.fresh_keys().await {
            return Ok(keys);
        }
        let _refresh_guard = self.refresh.lock().await;
        if let Some(keys) = self.fresh_keys().await {
            return Ok(keys);
        }
        let (keys, max_age) = self.fetch_keys().await?;
        self.store_keys(keys.clone(), max_age).await;
        Ok(keys)
    }

    /// One forced refresh (unknown kid): shares the single-flight lock,
    /// and a failure leaves any existing cache in place.
    async fn force_refresh_keys(&self) -> Result<HashMap<String, RsaKey>, VerifyError> {
        let _refresh_guard = self.refresh.lock().await;
        let (keys, max_age) = self.fetch_keys().await?;
        self.store_keys(keys.clone(), max_age).await;
        Ok(keys)
    }

    async fn fetch_keys(&self) -> Result<(HashMap<String, RsaKey>, Duration), VerifyError> {
        let fetched = self
            .certs
            .fetch()
            .await
            .map_err(|_| VerifyError::Rejected)?;
        let keys = parse_certificates(&fetched.body).map_err(|_| VerifyError::Rejected)?;
        Ok((keys, fetched.max_age.unwrap_or(DEFAULT_MAX_AGE)))
    }
}

impl IdTokenVerifier for GoogleVerifier {
    fn verify<'a>(
        &'a self,
        id_token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<VerifiedToken, VerifyError>> + Send + 'a>> {
        Box::pin(async move { self.verify_inner(id_token).await })
    }
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn b64url_decode(segment: &str) -> Option<Vec<u8>> {
    let unpadded = segment.trim_end_matches('=');
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(unpadded)
        .ok()
}

impl GoogleVerifier {
    async fn verify_inner(&self, id_token: &str) -> Result<VerifiedToken, VerifyError> {
        let rejected = || VerifyError::Rejected;
        let parts: Vec<&str> = id_token.split('.').collect();
        if parts.len() != 3 {
            return Err(rejected());
        }
        let header_bytes = b64url_decode(parts[0]).ok_or_else(rejected)?;
        let header: Value = serde_json::from_slice(&header_bytes).map_err(|_| rejected())?;
        if header.get("alg").and_then(Value::as_str) != Some("RS256") {
            return Err(rejected());
        }
        let kid = header
            .get("kid")
            .and_then(Value::as_str)
            .filter(|kid| !kid.is_empty())
            .ok_or_else(rejected)?
            .to_string();
        let payload_bytes = b64url_decode(parts[1]).ok_or_else(rejected)?;
        let payload: Value = serde_json::from_slice(&payload_bytes).map_err(|_| rejected())?;
        let claims = payload.as_object().ok_or_else(rejected)?;

        // Claims, in firebase-admin's verifyContent order.
        if claims.get("aud").and_then(Value::as_str) != Some(self.project_id.as_str()) {
            return Err(rejected());
        }
        let expected_iss = format!("https://securetoken.google.com/{}", self.project_id);
        if claims.get("iss").and_then(Value::as_str) != Some(expected_iss.as_str()) {
            return Err(rejected());
        }
        let sub = claims
            .get("sub")
            .and_then(Value::as_str)
            .filter(|sub| !sub.is_empty() && utf16_len(sub) <= 128)
            .ok_or_else(rejected)?
            .to_string();
        let now = now_seconds() as f64;
        // jsonwebtoken verify.js (no clock tolerance): a present
        // non-numeric `nbf` is invalid, as is one in the future.
        if let Some(nbf) = claims.get("nbf") {
            let nbf = nbf.as_f64().ok_or_else(rejected)?;
            if nbf > now {
                return Err(rejected());
            }
        }
        let exp = claims
            .get("exp")
            .and_then(Value::as_f64)
            .ok_or_else(rejected)?;
        if exp <= now {
            return Err(rejected());
        }

        let keys = self.cached_keys().await?;
        let key = match keys.get(&kid) {
            Some(key) => key.clone(),
            None => {
                // Unknown kid: one fresh fetch (rotation), then give up.
                let fresh = self.force_refresh_keys().await?;
                fresh.get(&kid).cloned().ok_or_else(rejected)?
            }
        };
        let signature = b64url_decode(parts[2]).ok_or_else(rejected)?;
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        RsaPublicKeyComponents {
            n: &key.0,
            e: &key.1,
        }
        .verify(
            &RSA_PKCS1_2048_8192_SHA256,
            signing_input.as_bytes(),
            &signature,
        )
        .map_err(|_| rejected())?;

        let text_claim = |key: &str| {
            claims
                .get(key)
                .and_then(Value::as_str)
                .map(ToString::to_string)
        };
        Ok(VerifiedToken {
            uid: sub,
            email: text_claim("email"),
            name: text_claim("name"),
            picture: text_claim("picture"),
        })
    }
}

/// Parse Google's `{kid: PEM}` JSON into kid -> RSA (modulus, exponent)
/// with DER sign bytes trimmed. Any malformed entry fails the whole
/// set (the caller maps it to `Rejected`, as firebase-admin does).
fn parse_certificates(body: &str) -> Result<HashMap<String, RsaKey>, ()> {
    let parsed: Value = serde_json::from_str(body).map_err(|_| ())?;
    let object = parsed.as_object().ok_or(())?;
    let mut keys = HashMap::new();
    for (kid, value) in object {
        let pem = value.as_str().ok_or(())?;
        let der = pem_to_der(pem)?;
        let (_, cert) = x509_parser::parse_x509_certificate(&der).map_err(|_| ())?;
        let rsa = match cert.tbs_certificate.subject_pki.parsed().map_err(|_| ())? {
            x509_parser::public_key::PublicKey::RSA(rsa) => rsa,
            _ => return Err(()),
        };
        keys.insert(
            kid.clone(),
            (
                trim_leading_zeroes(rsa.modulus),
                trim_leading_zeroes(rsa.exponent),
            ),
        );
    }
    Ok(keys)
}

fn trim_leading_zeroes(bytes: &[u8]) -> Vec<u8> {
    let start = bytes
        .iter()
        .position(|b| *b != 0)
        .unwrap_or(bytes.len().saturating_sub(1));
    bytes[start..].to_vec()
}

fn pem_to_der(pem: &str) -> Result<Vec<u8>, ()> {
    let begin = pem.find("-----BEGIN CERTIFICATE-----").ok_or(())?;
    let after_begin = &pem[begin + "-----BEGIN CERTIFICATE-----".len()..];
    let end = after_begin.find("-----END CERTIFICATE-----").ok_or(())?;
    let b64: String = after_begin[..end]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| ())
}

/// GET the Google certs endpoint over rustls and read the whole body
/// (a few KB of JSON). Handles content-length and chunked framing;
/// redirects and non-200 statuses are fetch failures.
const CERT_HOST: &str = "www.googleapis.com";
const CERT_PATH: &str = "/robot/v1/metadata/x509/securetoken@system.gserviceaccount.com";
const MAX_CERT_RESPONSE: usize = 1024 * 1024;

#[allow(deprecated)] // ring's provider is the non-PQ default rustls 0.23 builds with
async fn fetch_google_certs() -> Result<CertFetch, ()> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| ())?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let server_name =
        rustls::pki_types::ServerName::try_from(CERT_HOST.to_string()).map_err(|_| ())?;
    let tcp = TcpStream::connect((CERT_HOST, 443)).await.map_err(|_| ())?;
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(server_name, tcp)
        .await
        .map_err(|_| ())?;
    let request = format!(
        "GET {CERT_PATH} HTTP/1.1\r\nHost: {CERT_HOST}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    tls.write_all(request.as_bytes()).await.map_err(|_| ())?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match tls.read(&mut chunk).await {
            Ok(0) => break,
            Ok(read) => {
                raw.extend_from_slice(&chunk[..read]);
                if raw.len() > MAX_CERT_RESPONSE {
                    return Err(());
                }
            }
            // With `Connection: close` the server may drop the TCP
            // connection without a TLS close_notify; rustls surfaces
            // that as UnexpectedEof on the final read. The response
            // parser still requires a complete body, so treating it
            // as end-of-stream is safe.
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(_) => return Err(()),
        }
    }
    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> Result<CertFetch, ()> {
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or(())?;
    let head = std::str::from_utf8(&raw[..header_end]).map_err(|_| ())?;
    let mut lines = head.lines();
    let status_line = lines.next().ok_or(())?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or(())?
        .parse()
        .map_err(|_| ())?;
    if status != 200 {
        return Err(());
    }
    let (mut max_age, mut chunked, mut content_length) = (None, false, None);
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("cache-control") {
            for part in value.split(',') {
                let part = part.trim();
                if let Some(seconds) = part.strip_prefix("max-age=")
                    && let Ok(secs) = seconds.trim().parse::<u64>()
                {
                    // Cap absurd values so `Instant + max_age` cannot overflow.
                    max_age = Some(Duration::from_secs(secs.min(7 * 24 * 3600)));
                }
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse::<usize>().ok();
        }
    }
    let body_bytes = &raw[header_end + 4..];
    let decoded = if chunked {
        decode_chunked(body_bytes)?
    } else {
        body_bytes.to_vec()
    };
    if let Some(expected) = content_length
        && decoded.len() < expected
    {
        return Err(());
    }
    let body = String::from_utf8(decoded).map_err(|_| ())?;
    Ok(CertFetch { body, max_age })
}

fn decode_chunked(bytes: &[u8]) -> Result<Vec<u8>, ()> {
    let mut out = Vec::new();
    let mut rest = bytes;
    loop {
        let line_end = rest.windows(2).position(|w| w == b"\r\n").ok_or(())?;
        let size_text = std::str::from_utf8(&rest[..line_end]).map_err(|_| ())?;
        let size = usize::from_str_radix(size_text.trim().split(';').next().ok_or(())?, 16)
            .map_err(|_| ())?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        let end = size.checked_add(2).ok_or(())?;
        if rest.len() < end {
            return Err(());
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[end..];
    }
}
