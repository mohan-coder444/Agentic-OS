// The read-only TLS endpoint the Docker agent talks to.
//
// The agent cannot benefit from the desktop gateway's ownership check: it
// reaches the host from its container, so it gets a second listener on loopback
// 8006 that answers only the three reads it needs (`/serve/models`,
// `/serve/active`, `/serve/{name}/config`) and 404s everything else in
// FastAPI's shape. This module holds the two halves that do not depend on
// serving: the certificate material (`cert.pem`/`key.pem` under the runtime's
// `tls` folder) and the gate in front of the Cookbook router.
//
// The material is one per-runtime self-signed certificate for
// `host.docker.internal`, `localhost` and `127.0.0.1`, and it is its own trust
// anchor: the agent's `NODE_EXTRA_CA_CERTS` points at `cert.pem`, so Node and
// OpenSSL verify the listener before the service key is sent, with no bypass
// and no second CA file. Ten years of validity; a certificate inside the last
// 30 days, unreadable, or not matching its key is replaced.
//
// The generated certificate carries no BasicConstraints extension at all:
// rcgen's default `IsCa::NoCa` writes none, and `openssl x509 -text` shows only
// Subject Alternative Name, Key Usage and Extended Key Usage. It is therefore a
// plain end-entity certificate that is trusted directly. OpenSSL accepts a
// self-signed certificate taken from its trust store that way (see
// `backend/services/agent/utils/cookbookClient.test.mjs`), while a CA-flagged
// server certificate is rejected by rustls/webpki (`CaUsedAsEndEntity`), which
// would leave the listener unusable by any Rust client.
//
// The private key file is written into the user's own `%LOCALAPPDATA%` tree.
// Rust's standard library cannot set a Windows DACL, so the key inherits that
// folder's ACL (the signed-in user's profile) instead of being narrowed to a
// single principal; `write_atomic` at least refuses links, so the bytes cannot
// be redirected elsewhere.

use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use base64::Engine as _;
use rcgen::{
    CertificateParams, DnType, ExtendedKeyUsagePurpose, KeyPair, KeyUsagePurpose, PublicKeyData,
};
use x509_parser::extensions::GeneralName;

use super::state::write_atomic;

/// The public half, served to the agent's trust store through Compose.
pub const CERT_FILE: &str = "cert.pem";
/// The private half, kept inside this Windows profile's folder (see above).
pub const KEY_FILE: &str = "key.pem";
/// What the agent resolves the host as from inside its container.
pub const HOST_NAME: &str = "host.docker.internal";
/// Ten years, in seconds.
pub const VALIDITY: Duration = Duration::from_secs(10 * 365 * 24 * 60 * 60);
/// A certificate this close to expiry is replaced at startup.
pub const RENEW_BEFORE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// The subject the leaf carries; nothing reads it, it only has to be stable.
const COMMON_NAME: &str = "Nexus AI Cookbook";
/// Names the certificate is valid for: the container's view of the host, the
/// host itself, and the literal loopback address.
const SUBJECT_ALT_NAMES: [&str; 3] = [HOST_NAME, "localhost", "127.0.0.1"];
/// The DNS and IP names a reused certificate must still cover.
const REQUIRED_DNS: [&str; 2] = [HOST_NAME, "localhost"];
const REQUIRED_IP: [u8; 4] = [127, 0, 0, 1];
/// Enough clock skew for a certificate minted just before a clock reset.
const BACKDATE: Duration = Duration::from_secs(24 * 60 * 60);

/// What the TLS listener needs: the chain to present and the key to sign with.
/// The key is never printed; `Debug` redacts it.
#[derive(Clone)]
pub struct TlsMaterial {
    pub cert_pem: String,
    pub key_der: Vec<u8>,
}

impl std::fmt::Debug for TlsMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsMaterial")
            .field("cert_pem", &format_args!("{} bytes", self.cert_pem.len()))
            .field("key_der", &format_args!("[redacted]"))
            .finish()
    }
}

/// Serializes provisioning within this process: the check in `reusable`,
/// the generation and the two separate file writes must be one step, or
/// concurrent callers for one directory can each mint a pair and leave a
/// mismatched cert/key (or a returned pair unlike the files) behind.
static PROVISIONING_LOCK: Mutex<()> = Mutex::new(());

/// Ensures `dir` holds a usable `cert.pem`/`key.pem` pair and returns it.
///
/// The files are reused when they still parse, still match each other, still
/// cover the required names and stay valid for more than [`RENEW_BEFORE`];
/// otherwise a fresh pair is written with [`write_atomic`] and returned.
/// Concurrent callers in this process are serialized and agree on one pair.
pub fn ensure_material(dir: &Path) -> io::Result<TlsMaterial> {
    ensure_material_at(dir, SystemTime::now())
}

/// [`ensure_material`] with the clock supplied, so tests can move it.
pub fn ensure_material_at(dir: &Path, now: SystemTime) -> io::Result<TlsMaterial> {
    // Poison-safe: a panicked caller must not block later provisioning.
    let _provisioning = PROVISIONING_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::fs::create_dir_all(dir)?;
    let now = i64::try_from(
        now.duration_since(UNIX_EPOCH)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the clock is before 1970"))?
            .as_secs(),
    )
    .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the clock is too far ahead"))?;
    if let Some(material) = reusable(dir, now) {
        return Ok(material);
    }
    generate(dir, now)
}

/// The certificate's DER bytes, decoded from its PEM text.
///
/// The reader is public because the listener and the TLS tests both start from
/// `cert.pem`; it accepts exactly one `CERTIFICATE` block.
pub fn certificate_der(cert_pem: &str) -> io::Result<Vec<u8>> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let start = cert_pem.find(BEGIN).ok_or_else(bad_pem)? + BEGIN.len();
    let rest = &cert_pem[start..];
    let stop = rest.find(END).ok_or_else(bad_pem)?;
    let body: String = rest[..stop]
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn bad_pem() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "cert.pem holds no certificate")
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

/// The pair on disk, when it can still be trusted for another 30 days.
fn reusable(dir: &Path, now: i64) -> Option<TlsMaterial> {
    let cert_pem = std::fs::read_to_string(dir.join(CERT_FILE)).ok()?;
    let key_pem = std::fs::read_to_string(dir.join(KEY_FILE)).ok()?;
    let der = certificate_der(&cert_pem).ok()?;
    let (_, certificate) = x509_parser::parse_x509_certificate(&der).ok()?;

    let validity = certificate.validity();
    if validity.not_after.timestamp() <= now + RENEW_BEFORE.as_secs() as i64 {
        return None;
    }
    if validity.not_before.timestamp() > now {
        return None;
    }
    if !covers_the_names(&certificate) {
        return None;
    }

    // A key that does not belong to the certificate cannot serve it. The
    // certificate's SubjectPublicKeyInfo must be exactly this key's.
    let key_pair = KeyPair::from_pem(&key_pem).ok()?;
    if certificate.public_key().raw != key_pair.subject_public_key_info() {
        return None;
    }
    Some(TlsMaterial {
        cert_pem,
        key_der: key_pair.serialize_der(),
    })
}

/// Whether the certificate still names `host.docker.internal`, `localhost` and
/// `127.0.0.1`, so a replaced file cannot silently stop matching the agent.
fn covers_the_names(certificate: &x509_parser::certificate::X509Certificate<'_>) -> bool {
    let Ok(Some(names)) = certificate.subject_alternative_name() else {
        return false;
    };
    let mut dns: Vec<String> = Vec::new();
    let mut ips: Vec<Vec<u8>> = Vec::new();
    for name in &names.value.general_names {
        match name {
            GeneralName::DNSName(name) => dns.push(name.to_ascii_lowercase()),
            GeneralName::IPAddress(bytes) => ips.push(bytes.to_vec()),
            _ => {}
        }
    }
    REQUIRED_DNS
        .iter()
        .all(|required| dns.iter().any(|found| found.eq_ignore_ascii_case(required)))
        && ips.iter().any(|ip| ip.as_slice() == REQUIRED_IP)
}

/// Writes a fresh pair for `now`: one ECDSA P-256 key and a self-signed
/// end-entity certificate for the three names, with the agent's trust store
/// taking that certificate directly (see the module note).
fn generate(dir: &Path, now: i64) -> io::Result<TlsMaterial> {
    let key_pair = KeyPair::generate().map_err(invalid)?;
    let names: Vec<String> = SUBJECT_ALT_NAMES
        .iter()
        .map(|name| name.to_string())
        .collect();
    let mut params = CertificateParams::new(names).map_err(invalid)?;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params
        .distinguished_name
        .push(DnType::CommonName, COMMON_NAME);
    params.not_before = timestamp(now - BACKDATE.as_secs() as i64)?;
    params.not_after = timestamp(now + VALIDITY.as_secs() as i64)?;

    let certificate = params.self_signed(&key_pair).map_err(invalid)?;
    let cert_pem = certificate.pem();
    let key_pem = key_pair.serialize_pem();
    let key_der = key_pair.serialize_der();

    write_atomic(&dir.join(CERT_FILE), cert_pem.as_bytes())?;
    // See the module note: std cannot narrow the ACL, so the file is protected
    // by living inside the user's `%LOCALAPPDATA%` tree, not by a DACL here.
    write_atomic(&dir.join(KEY_FILE), key_pem.as_bytes())?;
    Ok(TlsMaterial { cert_pem, key_der })
}

fn timestamp(seconds: i64) -> io::Result<time::OffsetDateTime> {
    time::OffsetDateTime::from_unix_timestamp(seconds)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

/// Wraps `inner` so only the three reads the agent needs (`GET /serve/models`,
/// `GET /serve/active`, `GET /serve/{name}/config`) reach it; every other
/// request — other methods on those paths included — answers the FastAPI 404.
///
/// The decision is made on the raw path segments, the same strings axum routes
/// on, so `%2F` inside a model name cannot turn one segment into two. What
/// reaches the inner router is therefore already one of its read routes.
pub fn read_only_router(inner: Router) -> Router {
    inner.layer(middleware::from_fn(
        |request: Request, next: Next| async move {
            if request.method() == axum::http::Method::GET
                && is_read_only_path(request.uri().path())
            {
                next.run(request).await
            } else {
                not_found()
            }
        },
    ))
}

/// The three read routes, matched segment by segment.
fn is_read_only_path(path: &str) -> bool {
    let mut segments = path.split('/');
    if segments.next() != Some("") {
        return false;
    }
    match (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) {
        (Some("serve"), Some("models" | "active"), None, None) => true,
        // `/serve/{name}/config`, one non-empty name segment.
        (Some("serve"), Some(name), Some("config"), None) => !name.is_empty(),
        _ => false,
    }
}

/// FastAPI's `{"detail": "Not Found"}`: bare `application/json`, no charset.
fn not_found() -> Response {
    let mut response = Response::new(Body::from(r#"{"detail":"Not Found"}"#));
    *response.status_mut() = StatusCode::NOT_FOUND;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_three_reads_are_let_through() {
        assert!(is_read_only_path("/serve/models"));
        assert!(is_read_only_path("/serve/active"));
        assert!(is_read_only_path("/serve/qwen2.5-coder%3A3b/config"));
        assert!(is_read_only_path("/serve/library%2Fmodel:q4/config"));
        assert!(!is_read_only_path("/serve"));
        assert!(!is_read_only_path("/serve/"));
        assert!(!is_read_only_path("/serve/models/extra"));
        assert!(!is_read_only_path("/serve/options/schema"));
        assert!(!is_read_only_path("/serve//config"));
        assert!(!is_read_only_path("/serve/a/b/config"));
        assert!(!is_read_only_path("/models"));
        assert!(!is_read_only_path("/system"));
        assert!(!is_read_only_path("//serve/models"));
        assert!(!is_read_only_path("/servex/models"));
    }
}
