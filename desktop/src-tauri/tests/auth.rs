use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::Poll;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use base64::Engine as _;
use futures_util::stream;
use hmac::{Hmac, Mac};
use rsa::rand_core::OsRng;
use rsa::traits::PublicKeyParts;
use rsa::{Pkcs1v15Sign, RsaPrivateKey};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tower_service::Service;

use nexus_desktop::core::DbError;
use nexus_desktop::core::auth::{self, AuthState, InMemoryUserStore, UserStore};
use nexus_desktop::core::db::Db;
use nexus_desktop::core::firebase::{
    CertFetch, CertSource, GoogleVerifier, IdTokenVerifier, VerifiedToken, VerifyError,
};
use nexus_desktop::core::session_store::SessionStore;
use nexus_desktop::core::{errors, sessions, validate};
use nexus_desktop::gateway::config::Secret;

const SERVICE_KEY: &str = "test-service-key-0123456789abcdef01";
const JWT_SECRET: &str = "test-jwt-secret-0123456789abcdef";
const PROJECT_ID: &str = "nexus-test-project";
const KID: &str = "test-kid-1";
const FIXTURES: &str = include_str!("../../../rust/stage3/oracle/fixtures.json");
const FORBIDDEN: &str =
    r#"{"message":"You are not allowed to do that.","code":"FORBIDDEN","retryable":false}"#;
const INVALID_TOKEN: &str =
    r#"{"message":"Invalid or expired token","code":"NOT_AUTHENTICATED","retryable":false}"#;
const NOT_AUTHENTICATED: &str =
    r#"{"message":"Not authenticated","code":"NOT_AUTHENTICATED","retryable":false}"#;
const LOGGED_OUT: &str = r#"{"message":"Logged out"}"#;
const CLEAR_COOKIE: &str =
    "sessionId=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT; HttpOnly; SameSite=Lax";

// The RSA test key is generated at test time with the dev-only `rsa`
// crate; no private key material is committed anywhere. The test
// certificate is a minimal self-signed DER built around the generated
// public key (the verifier only extracts the SPKI from it).
struct TestKey {
    private: RsaPrivateKey,
    cert_pem: String,
    spki_pem: String,
}

static TEST_KEY: OnceLock<TestKey> = OnceLock::new();

fn test_key() -> &'static TestKey {
    TEST_KEY.get_or_init(generate_test_key)
}

fn generate_test_key() -> TestKey {
    let private = RsaPrivateKey::new(&mut OsRng, 2048).expect("test RSA key generation");
    let public = private.to_public_key();
    let spki = build_spki(&public.n().to_bytes_be(), &public.e().to_bytes_be());
    let cert = build_test_cert(&spki);
    TestKey {
        cert_pem: pem_wrap(
            "CERTIFICATE",
            &base64::engine::general_purpose::STANDARD.encode(&cert),
        ),
        spki_pem: pem_wrap(
            "PUBLIC KEY",
            &base64::engine::general_purpose::STANDARD.encode(&spki),
        ),
        private,
    }
}

const RSA_ENCRYPTION_OID: [u8; 9] = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const SHA256_WITH_RSA_OID: [u8; 9] = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];

fn der_len(len: usize) -> Vec<u8> {
    if len < 128 {
        return vec![len as u8];
    }
    let mut bytes = Vec::new();
    let mut n = len;
    while n > 0 {
        bytes.insert(0, (n & 0xff) as u8);
        n >>= 8;
    }
    let mut out = vec![0x80 | bytes.len() as u8];
    out.extend(bytes);
    out
}

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend(der_len(content.len()));
    out.extend_from_slice(content);
    out
}

fn der_seq(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

fn der_int(bytes: &[u8]) -> Vec<u8> {
    let mut content = Vec::new();
    if bytes.is_empty() || bytes[0] & 0x80 != 0 {
        content.push(0);
    }
    content.extend_from_slice(bytes);
    tlv(0x02, &content)
}

fn der_oid(bytes: &[u8]) -> Vec<u8> {
    tlv(0x06, bytes)
}

fn build_spki(modulus: &[u8], exponent: &[u8]) -> Vec<u8> {
    let alg = der_seq(&[der_oid(&RSA_ENCRYPTION_OID), tlv(0x05, &[])]);
    let key = der_seq(&[der_int(modulus), der_int(exponent)]);
    let mut bit_string = vec![0u8];
    bit_string.extend(key);
    der_seq(&[alg, tlv(0x03, &bit_string)])
}

fn build_test_cert(spki: &[u8]) -> Vec<u8> {
    let alg = der_seq(&[der_oid(&SHA256_WITH_RSA_OID), tlv(0x05, &[])]);
    let name = der_seq(&[tlv(
        0x31,
        &der_seq(&[der_oid(&[0x55, 0x04, 0x03]), tlv(0x0c, b"nexus-test")]),
    )]);
    let validity = der_seq(&[tlv(0x17, b"260101000000Z"), tlv(0x17, b"360101000000Z")]);
    let tbs = der_seq(&[
        tlv(0xa0, &der_int(&[2])),
        der_int(&[1]),
        alg.clone(),
        name.clone(),
        validity,
        name,
        spki.to_vec(),
    ]);
    der_seq(&[tbs, alg, tlv(0x03, &[0u8; 17])])
}

fn pem_wrap(label: &str, b64: &str) -> String {
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----"));
    out
}

fn test_cert_pem() -> String {
    test_key().cert_pem.clone()
}

fn test_spki_pem() -> String {
    test_key().spki_pem.clone()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn sign_rs256(header: &Value, payload: &Value) -> String {
    sign_rs256_with(&test_key().private, header, payload)
}

fn sign_rs256_with(private: &RsaPrivateKey, header: &Value, payload: &Value) -> String {
    let input = format!(
        "{}.{}",
        b64url(serde_json::to_string(header).unwrap().as_bytes()),
        b64url(serde_json::to_string(payload).unwrap().as_bytes())
    );
    let hashed = Sha256::digest(input.as_bytes());
    // Built directly (public fields) to avoid Pkcs1v15Sign::new::<D>'s
    // AssociatedOid bound, which the sha2/const-oid versions in this
    // graph do not satisfy for the main crate's Sha256.
    const SHA256_DIGEST_INFO_PREFIX: [u8; 19] = [
        0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
        0x05, 0x00, 0x04, 0x20,
    ];
    let scheme = Pkcs1v15Sign {
        hash_len: Some(32),
        prefix: SHA256_DIGEST_INFO_PREFIX.to_vec().into_boxed_slice(),
    };
    let sig = private.sign(scheme, &hashed).expect("test RSA signing");
    format!("{input}.{}", b64url(&sig))
}

fn header_json() -> Value {
    json!({"alg": "RS256", "typ": "JWT", "kid": KID})
}

fn claims_json() -> Value {
    let now = now_secs();
    json!({
        "iss": format!("https://securetoken.google.com/{PROJECT_ID}"),
        "aud": PROJECT_ID,
        "sub": "google-uid-1",
        "exp": now + 3600,
        "iat": now,
        "auth_time": now,
        "email": "ada@example.com",
        "name": "Ada Lovelace",
        "picture": "https://example.com/ada.png",
    })
}

fn google_token() -> String {
    sign_rs256(&header_json(), &claims_json())
}

fn hs256_token(header: &Value, payload: &Value, secret: &[u8]) -> String {
    let input = format!(
        "{}.{}",
        b64url(serde_json::to_string(header).unwrap().as_bytes()),
        b64url(serde_json::to_string(payload).unwrap().as_bytes())
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
    mac.update(input.as_bytes());
    format!("{input}.{}", b64url(&mac.finalize().into_bytes()))
}

fn session_token(user_id: &str, sid: &str, expires_delta: i64) -> String {
    let now = now_secs() as i64;
    hs256_token(
        &json!({"alg": "HS256", "typ": "JWT"}),
        &json!({
            "userId": user_id,
            "name": "Record A",
            "email": "a@record.local",
            "avatar": "",
            "sid": sid,
            "iat": now - 60,
            "exp": now + expires_delta,
        }),
        JWT_SECRET.as_bytes(),
    )
}

// ---- session store in a temp dir ------------------------------------------

// The shared session store over a private temp dir; `entries` reads the file
// the way the replay starter writes it.
struct StubSessions {
    store: Arc<SessionStore>,
    file: PathBuf,
    dir: PathBuf,
}

impl Drop for StubSessions {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn new_sessions_dir() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "nexus-auth-sessions-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start_stub_sessions() -> StubSessions {
    let dir = new_sessions_dir();
    let file = dir.join("sessions.json");
    let store = Arc::new(SessionStore::open(file.clone()));
    StubSessions { store, file, dir }
}

// A store whose file sits under a regular file, so every write fails.
fn failing_stub_sessions() -> StubSessions {
    let dir = new_sessions_dir();
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, b"not a directory").unwrap();
    let file = blocker.join("sessions.json");
    let store = Arc::new(SessionStore::open(file.clone()));
    StubSessions { store, file, dir }
}

impl StubSessions {
    // Every entry in the file as key -> (value, expires_at); empty when
    // nothing was ever written.
    fn entries(&self) -> std::collections::BTreeMap<String, (String, u64)> {
        let Ok(bytes) = std::fs::read(&self.file) else {
            return Default::default();
        };
        let parsed: Value = serde_json::from_slice(&bytes).unwrap();
        parsed["entries"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, entry)| {
                (
                    key.clone(),
                    (
                        entry["value"].as_str().unwrap().to_string(),
                        entry["expires_at"].as_u64().unwrap(),
                    ),
                )
            })
            .collect()
    }

    fn has(&self, key: &str) -> bool {
        self.entries().contains_key(key)
    }

    async fn seed(&self, key: &str, value: &str) {
        self.store.set_ex(key, value, 3600).await.unwrap();
    }
}

fn assert_ttl(expires_at: u64, seconds: u64) {
    let now = now_secs();
    assert!(
        expires_at <= now + seconds && expires_at + 30 >= now + seconds,
        "expires_at {expires_at} is not about {seconds}s from {now}"
    );
}

async fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

// ---- fake cert source + recording verifier ------------------------------

struct FakeCerts {
    body: String,
    max_age: Option<Duration>,
    fail: Arc<AtomicBool>,
    delay: Duration,
    calls: Arc<AtomicUsize>,
}

impl FakeCerts {
    fn good(calls: Arc<AtomicUsize>) -> Self {
        Self {
            body: json!({KID: test_cert_pem()}).to_string(),
            max_age: Some(Duration::from_secs(3600)),
            fail: Arc::new(AtomicBool::new(false)),
            delay: Duration::ZERO,
            calls,
        }
    }

    fn set_fail(&self, fail: bool) {
        self.fail.store(fail, Ordering::SeqCst);
    }
}

impl CertSource for FakeCerts {
    fn fetch<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<CertFetch, ()>> + Send + 'a>> {
        let body = self.body.clone();
        let max_age = self.max_age;
        let fail = self.fail.clone();
        let delay = self.delay;
        let calls = self.calls.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if fail.load(Ordering::SeqCst) {
                Err(())
            } else {
                Ok(CertFetch { body, max_age })
            }
        })
    }
}

struct RecordingVerifier {
    calls: Arc<AtomicUsize>,
    last_token: Arc<Mutex<String>>,
    result: Result<VerifiedToken, VerifyError>,
}

impl RecordingVerifier {
    fn ok(calls: Arc<AtomicUsize>, last: Arc<Mutex<String>>) -> Self {
        Self {
            calls,
            last_token: last,
            result: Ok(VerifiedToken {
                uid: "oracle-uid".into(),
                email: Some("oracle@example.com".into()),
                name: Some("Oracle User".into()),
                picture: Some(String::new()),
            }),
        }
    }
}

impl IdTokenVerifier for RecordingVerifier {
    fn verify<'a>(
        &'a self,
        id_token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<VerifiedToken, VerifyError>> + Send + 'a>> {
        let token = id_token.to_string();
        let result = match &self.result {
            Ok(v) => Ok(VerifiedToken {
                uid: v.uid.clone(),
                email: v.email.clone(),
                name: v.name.clone(),
                picture: v.picture.clone(),
            }),
            Err(e) => Err(*e),
        };
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_token.lock().unwrap() = token;
        Box::pin(async move { result })
    }
}

// ---- harness --------------------------------------------------------------

struct Harness {
    app: Router,
    users: Arc<InMemoryUserStore>,
    sessions: StubSessions,
}

async fn harness() -> Harness {
    let stub = start_stub_sessions();
    let cert_calls = Arc::new(AtomicUsize::new(0));
    let verifier: Arc<dyn IdTokenVerifier> = Arc::new(GoogleVerifier::new(
        PROJECT_ID,
        Arc::new(FakeCerts::good(cert_calls.clone())),
    ));
    harness_with(verifier, stub).await
}

async fn harness_with(verifier: Arc<dyn IdTokenVerifier>, sessions: StubSessions) -> Harness {
    let users = Arc::new(InMemoryUserStore::new());
    let state = AuthState::new(
        users.clone(),
        sessions.store.clone(),
        Secret::new(JWT_SECRET),
        Secret::new(SERVICE_KEY),
        verifier,
        PROJECT_ID.to_string(),
    );
    Harness {
        app: auth::auth_router(state),
        users,
        sessions,
    }
}

async fn send(
    app: &mut Router,
    method: Method,
    path: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
) -> (StatusCode, HeaderMap, String) {
    let mut builder = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    if !body.is_empty() {
        builder = builder.header(header::CONTENT_LENGTH, body.len());
    }
    let response = app
        .call(builder.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let hdrs = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, hdrs, String::from_utf8(bytes.to_vec()).unwrap())
}

fn key_headers() -> Vec<(String, String)> {
    vec![("x-nexus-service-key".into(), SERVICE_KEY.into())]
}

fn json_headers() -> Vec<(String, String)> {
    let mut h = key_headers();
    h.push(("content-type".into(), "application/json".into()));
    h
}

fn recorded(path: &str) -> String {
    let full = format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(full)
        .unwrap()
        .trim_end()
        .to_string()
}

fn positions(body: &str, keys: &[&str]) -> Vec<usize> {
    keys.iter()
        .map(|k| {
            body.find(&format!("\"{k}\":"))
                .unwrap_or_else(|| panic!("{k} in {body}"))
        })
        .collect()
}

fn assert_increasing(pos: &[usize]) {
    assert!(
        pos.windows(2).all(|w| w[0] < w[1]),
        "key order wrong: {pos:?}"
    );
}

// ---- recorded shapes + /me + logout ---------------------------------------

#[tokio::test]
async fn recorded_shapes_and_me_and_logout() {
    let h = harness().await;
    let mut app = h.app.clone();

    // GET /api (010)
    let (status, _, body) = send(&mut app, Method::GET, "/api", &[], vec![]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, recorded("rust/app-cases/http/010-auth-api.body"));

    // GET /me signed out (011)
    let (status, _, body) = send(&mut app, Method::GET, "/me", &key_headers(), vec![]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/011-auth-me-signed-out.body")
    );

    // GET /me garbage cookie (014)
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/me",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("cookie".into(), "sessionId=not-a-jwt".into()),
        ],
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, NOT_AUTHENTICATED);

    // GET /me valid cookie (012 shape): JWT only, no session store access.
    let token = session_token("record-a", "rec-session-a", 3600);
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/me",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("cookie".into(), format!("sessionId={token}")),
        ],
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        r#"{"user":{"_id":"record-a","name":"Record A","email":"a@record.local","avatar":""}}"#
    );
    assert!(
        h.sessions.entries().is_empty(),
        "/me must not touch the session store"
    );

    // Expired token -> 401.
    let expired = session_token("record-a", "rec-session-a", -3600);
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/me",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("cookie".into(), format!("sessionId={expired}")),
        ],
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, NOT_AUTHENTICATED);

    // Tampered signature -> 401.
    let mut parts: Vec<&str> = token.split('.').collect();
    let forged_sig = hs256_token(
        &json!({"alg": "HS256", "typ": "JWT"}),
        &json!({"userId": "record-a", "name": "Record A", "email": "a@record.local", "avatar": "", "sid": "rec-session-a", "exp": 9999999999u64}),
        b"wrong-secret",
    );
    parts[2] = forged_sig.split('.').nth(2).unwrap();
    let tampered = parts.join(".");
    let (status, _, _) = send(
        &mut app,
        Method::GET,
        "/me",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("cookie".into(), format!("sessionId={tampered}")),
        ],
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Direct-service semantics of case 013's token: the gateway rejects a
    // sid-less token, but auth's own /me (Node authController.me) only
    // verifies the JWT, so a valid sid-less token answers 200 here.
    let sidless = hs256_token(
        &json!({"alg": "HS256", "typ": "JWT"}),
        &json!({"userId": "record-a", "name": "Record A", "email": "a@record.local", "avatar": "", "exp": now_secs() + 3600}),
        JWT_SECRET.as_bytes(),
    );
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/me",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("cookie".into(), format!("sessionId={sidless}")),
        ],
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // POST /logout no cookie (019): 200 + clear cookie.
    let (status, hdrs, body) =
        send(&mut app, Method::POST, "/logout", &key_headers(), vec![]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, LOGGED_OUT);
    assert_eq!(
        hdrs.get(header::SET_COOKIE).unwrap().to_str().unwrap(),
        CLEAR_COOKIE
    );

    // Logout with a genuine cookie removes the session record (021 shape).
    let live = session_token("record-logout", "rec-session-logout", 3600);
    h.sessions
        .seed(
            "session:rec-session-logout",
            r#"{"userId":"record-logout","createdAt":"2026-01-01T00:00:00.000Z"}"#,
        )
        .await;
    let (status, hdrs, body) = send(
        &mut app,
        Method::POST,
        "/logout",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("cookie".into(), format!("sessionId={live}")),
        ],
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, LOGGED_OUT);
    assert_eq!(
        hdrs.get(header::SET_COOKIE).unwrap().to_str().unwrap(),
        CLEAR_COOKIE
    );
    assert!(!h.sessions.has("session:rec-session-logout"));

    // Forged-signature cookie removes nothing.
    let forged = hs256_token(
        &json!({"alg": "HS256", "typ": "JWT"}),
        &json!({"userId": "victim", "sid": "victim-sid", "exp": now_secs() + 3600}),
        b"attacker-secret",
    );
    h.sessions
        .seed("session:victim-sid", r#"{"userId":"victim"}"#)
        .await;
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/logout",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("cookie".into(), format!("sessionId={forged}")),
        ],
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, LOGGED_OUT);
    assert!(h.sessions.has("session:victim-sid"));

    // Expired-but-genuine cookie still ends its session.
    let expired_genuine = session_token("record-a", "old-sid", -3600);
    h.sessions
        .seed("session:old-sid", r#"{"userId":"record-a"}"#)
        .await;
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/logout",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("cookie".into(), format!("sessionId={expired_genuine}")),
        ],
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!h.sessions.has("session:old-sid"));
}

// ---- POST /google happy paths ----------------------------------------------

#[tokio::test]
async fn google_login_creates_then_reuses_user_and_sessions() {
    let h = harness().await;
    let mut app = h.app.clone();

    let body_bytes = serde_json::to_vec(&json!({"idToken": google_token()})).unwrap();
    let (status, hdrs, body) = send(
        &mut app,
        Method::POST,
        "/google",
        &json_headers(),
        body_bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Key order: Mongoose serializes a created document's schema fields
    // (models/User.js: name, email, firebaseUID, avatar), then _id, the
    // timestamps and __v.
    assert_increasing(&positions(
        &body,
        &[
            "name",
            "email",
            "firebaseUID",
            "avatar",
            "_id",
            "createdAt",
            "updatedAt",
            "__v",
        ],
    ));
    let parsed: Value = serde_json::from_str(&body).unwrap();
    let user = &parsed["user"];
    assert_eq!(user["firebaseUID"], "google-uid-1");
    assert_eq!(user["email"], "ada@example.com");
    assert_eq!(user["name"], "Ada Lovelace");
    assert_eq!(user["avatar"], "https://example.com/ada.png");
    assert_eq!(user["__v"], 0);
    let id = user["_id"].as_str().unwrap();
    assert_eq!(id.len(), 24);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    for key in ["createdAt", "updatedAt"] {
        let text = user[key].as_str().unwrap();
        assert_eq!(text.len(), 24, "{key}={text}");
        assert!(text.ends_with('Z'), "{key}={text}");
        assert_eq!(text.as_bytes()[19], b'.', "{key}={text}");
    }
    assert_eq!(user["createdAt"], user["updatedAt"]);

    // Session cookie: exact Express attribute shape (local mode).
    let cookie = hdrs
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(cookie.starts_with("sessionId=eyJ"), "{cookie}");
    assert!(
        cookie.contains("; Max-Age=604800; Path=/; Expires="),
        "{cookie}"
    );
    assert!(cookie.ends_with(" GMT; HttpOnly; SameSite=Lax"), "{cookie}");
    let jwt = cookie["sessionId=".len()..cookie.find(';').unwrap()].to_string();

    // JWT: header, claim order, iat/exp.
    let seg: Vec<&str> = jwt.split('.').collect();
    assert_eq!(seg.len(), 3);
    let header_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(seg[0])
        .unwrap();
    assert_eq!(header_bytes, br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(seg[1])
        .unwrap();
    let payload_text = String::from_utf8(payload_bytes).unwrap();
    assert_increasing(&positions(
        &payload_text,
        &["userId", "name", "email", "avatar", "sid", "iat", "exp"],
    ));
    let payload: Value = serde_json::from_str(&payload_text).unwrap();
    assert_eq!(payload["userId"], id);
    assert_eq!(payload["name"], "Ada Lovelace");
    assert_eq!(payload["email"], "ada@example.com");
    assert_eq!(payload["avatar"], "https://example.com/ada.png");
    assert_eq!(
        payload["exp"].as_u64().unwrap() - payload["iat"].as_u64().unwrap(),
        604_800
    );
    let sid = payload["sid"].as_str().unwrap().to_string();
    assert_eq!(sid.len(), 36);
    assert_eq!(sid.as_bytes()[14], b'4');

    // Session record: session:<sid> -> {"userId","createdAt"}, expiring in 604800 s.
    {
        let entries = h.sessions.entries();
        assert_eq!(entries.len(), 1);
        let (value, expires_at) = &entries[&format!("session:{sid}")];
        assert_ttl(*expires_at, 604_800);
        let record: Value = serde_json::from_str(value).unwrap();
        assert_increasing(&positions(value, &["userId", "createdAt"]));
        assert_eq!(record["userId"], id);
        assert!(record["createdAt"].as_str().unwrap().ends_with('Z'));
    }

    // Same uid again: existing user (first record wins), second session.
    let mut claims = claims_json();
    claims["name"] = json!("Changed Name");
    claims["picture"] = json!("https://example.com/other.png");
    let token2 = sign_rs256(&header_json(), &claims);
    let body2 = serde_json::to_vec(&json!({"idToken": token2})).unwrap();
    let (status, hdrs2, body) =
        send(&mut app, Method::POST, "/google", &json_headers(), body2).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let parsed2: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed2["user"]["_id"], id);
    assert_eq!(parsed2["user"]["name"], "Ada Lovelace");
    assert_eq!(parsed2["user"]["avatar"], "https://example.com/ada.png");
    // A found user is serialized in its stored document's order. This
    // store keeps the schema order a Mongoose create writes.
    assert_increasing(&positions(
        &body,
        &[
            "name",
            "email",
            "firebaseUID",
            "avatar",
            "_id",
            "createdAt",
            "updatedAt",
            "__v",
        ],
    ));
    let cookie2 = hdrs2.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    let jwt2 = &cookie2["sessionId=".len()..cookie2.find(';').unwrap()];
    let payload2_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(jwt2.split('.').nth(1).unwrap())
        .unwrap();
    let payload2: Value = serde_json::from_slice(&payload2_bytes).unwrap();
    assert_ne!(payload2["sid"].as_str().unwrap(), sid);
    {
        let entries = h.sessions.entries();
        assert_eq!(entries.len(), 2);
        assert!(entries.contains_key(&format!("session:{sid}")));
        assert!(entries.contains_key(&format!("session:{}", payload2["sid"].as_str().unwrap())));
    }

    // Missing email/name/picture stores "".
    let mut claims3 = claims_json();
    claims3["sub"] = json!("google-uid-2");
    claims3.as_object_mut().unwrap().remove("email");
    claims3.as_object_mut().unwrap().remove("name");
    claims3.as_object_mut().unwrap().remove("picture");
    let token3 = sign_rs256(&header_json(), &claims3);
    let body3 = serde_json::to_vec(&json!({"idToken": token3})).unwrap();
    let (status, _, body) = send(&mut app, Method::POST, "/google", &json_headers(), body3).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let parsed3: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed3["user"]["firebaseUID"], "google-uid-2");
    assert_eq!(parsed3["user"]["email"], "");
    assert_eq!(parsed3["user"]["name"], "");
    assert_eq!(parsed3["user"]["avatar"], "");
    assert_eq!(h.users.len(), 2);
}

fn stored_user(firebase_uid: &str, id: &str) -> auth::UserRecord {
    auth::UserRecord {
        id: id.to_string(),
        firebase_uid: firebase_uid.to_string(),
        email: "stored@example.com".to_string(),
        name: "Stored Name".to_string(),
        avatar: "https://example.com/stored.png".to_string(),
        created_at: UNIX_EPOCH + Duration::from_millis(1_700_000_000_000),
        updated_at: UNIX_EPOCH + Duration::from_millis(1_700_000_001_000),
        version: 3,
    }
}

// Mongoose hydrates a found document and keeps the stored BSON key order
// (RC3's `User.hydrate(doc).toJSON()` on Mongoose 9.13.1), so a
// Node-written user reads back `_id` first, a Rust-written one keeps the
// order of its insert, and any other stored order is followed as found.
#[tokio::test]
async fn google_login_emits_the_stored_key_order_of_an_existing_user() {
    let h = harness().await;
    let mut app = h.app.clone();

    h.users.insert_stored(
        stored_user("google-uid-node", "652f1c1e9b1e8a4d2c3b4a5f"),
        &[
            "_id",
            "name",
            "email",
            "firebaseUID",
            "avatar",
            "createdAt",
            "updatedAt",
            "__v",
        ],
    );
    h.users.insert_stored(
        stored_user("google-uid-rust", "652f1c1e9b1e8a4d2c3b4a60"),
        &[
            "email",
            "firebaseUID",
            "createdAt",
            "name",
            "avatar",
            "_id",
            "__v",
            "updatedAt",
        ],
    );

    let cases = [
        (
            "google-uid-node",
            "652f1c1e9b1e8a4d2c3b4a5f",
            [
                "_id",
                "name",
                "email",
                "firebaseUID",
                "avatar",
                "createdAt",
                "updatedAt",
                "__v",
            ],
        ),
        (
            "google-uid-rust",
            "652f1c1e9b1e8a4d2c3b4a60",
            [
                "email",
                "firebaseUID",
                "createdAt",
                "name",
                "avatar",
                "_id",
                "__v",
                "updatedAt",
            ],
        ),
    ];
    for (uid, id, order) in cases {
        let mut claims = claims_json();
        claims["sub"] = json!(uid);
        let token = sign_rs256(&header_json(), &claims);
        let body_bytes = serde_json::to_vec(&json!({"idToken": token})).unwrap();
        let (status, _, body) = send(
            &mut app,
            Method::POST,
            "/google",
            &json_headers(),
            body_bytes,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_increasing(&positions(&body, &order));

        // Values keep today's conversions: ObjectId hex, ISO milliseconds,
        // __v number; the stored document still wins over the token.
        let parsed: Value = serde_json::from_str(&body).unwrap();
        let user = &parsed["user"];
        assert_eq!(user["_id"], id, "{uid}");
        assert_eq!(user["firebaseUID"], uid, "{uid}");
        assert_eq!(user["name"], "Stored Name", "{uid}");
        assert_eq!(user["email"], "stored@example.com", "{uid}");
        assert_eq!(user["avatar"], "https://example.com/stored.png", "{uid}");
        assert_eq!(user["createdAt"], "2023-11-14T22:13:20.000Z", "{uid}");
        assert_eq!(user["updatedAt"], "2023-11-14T22:13:21.000Z", "{uid}");
        assert_eq!(user["__v"], 3, "{uid}");
    }
    assert_eq!(h.users.len(), 2, "a found user must not be re-created");
}

// ---- POST /google rejections + failures ------------------------------------

#[tokio::test]
async fn google_login_rejections_and_outages() {
    let now = now_secs();
    let mut variants: Vec<(String, String)> = Vec::new();

    let good = google_token();
    // Bad signature: flip a signature byte.
    let mut segs: Vec<String> = good.split('.').map(str::to_string).collect();
    let mut sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(segs[2].clone())
        .unwrap();
    sig[10] ^= 0xff;
    segs[2] = b64url(&sig);
    variants.push(("bad-signature".into(), segs.join(".")));

    let with_claim = |f: &dyn Fn(&mut Map<String, Value>)| {
        let mut c = claims_json();
        f(c.as_object_mut().unwrap());
        sign_rs256(&header_json(), &c)
    };
    variants.push((
        "wrong-aud".into(),
        with_claim(&|m| {
            m.insert("aud".into(), json!("other-project"));
        }),
    ));
    variants.push((
        "wrong-iss".into(),
        with_claim(&|m| {
            m.insert("iss".into(), json!("https://securetoken.google.com/other"));
        }),
    ));
    variants.push((
        "expired".into(),
        with_claim(&|m| {
            m.insert("exp".into(), json!(now - 3600));
        }),
    ));
    variants.push((
        "nbf-future".into(),
        with_claim(&|m| {
            m.insert("nbf".into(), json!(now + 3600));
        }),
    ));
    variants.push((
        "nbf-string".into(),
        with_claim(&|m| {
            m.insert("nbf".into(), json!("soon"));
        }),
    ));
    variants.push(("no-kid".into(), {
        let hdr = json!({"alg": "RS256", "typ": "JWT"});
        sign_rs256(&hdr, &claims_json())
    }));
    variants.push(("signed-by-other-key-with-our-kid".into(), {
        let other = RsaPrivateKey::new(&mut OsRng, 2048).expect("second test key");
        sign_rs256_with(&other, &header_json(), &claims_json())
    }));
    variants.push((
        "empty-sub".into(),
        with_claim(&|m| {
            m.insert("sub".into(), json!(""));
        }),
    ));
    variants.push((
        "long-sub".into(),
        with_claim(&|m| {
            m.insert("sub".into(), json!("x".repeat(129)));
        }),
    ));
    variants.push((
        "missing-exp".into(),
        with_claim(&|m| {
            m.remove("exp");
        }),
    ));
    variants.push(("unknown-kid".into(), {
        let mut hdr = header_json();
        hdr["kid"] = json!("no-such-kid");
        sign_rs256(&hdr, &claims_json())
    }));
    variants.push(("malformed".into(), "not-a-jwt".into()));
    variants.push(("alg-none".into(), {
        let hdr = json!({"alg": "none", "typ": "JWT", "kid": KID});
        format!(
            "{}.{}.",
            b64url(serde_json::to_string(&hdr).unwrap().as_bytes()),
            b64url(serde_json::to_string(&claims_json()).unwrap().as_bytes())
        )
    }));
    variants.push((
        "hs256-with-public-key".into(),
        hs256_token(
            &json!({"alg": "HS256", "typ": "JWT", "kid": KID}),
            &claims_json(),
            test_spki_pem().as_bytes(),
        ),
    ));

    for (name, token) in variants {
        let h = harness().await;
        let mut app = h.app.clone();
        let body = serde_json::to_vec(&json!({"idToken": token})).unwrap();
        let (status, hdrs, text) =
            send(&mut app, Method::POST, "/google", &json_headers(), body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{name}: {text}");
        assert_eq!(text, INVALID_TOKEN, "{name}");
        assert!(hdrs.get(header::SET_COOKIE).is_none(), "{name}");
        assert_eq!(h.users.len(), 0, "{name}");
        assert!(h.sessions.entries().is_empty(), "{name}");
    }

    // Accepted despite firebase-admin performing no iat/auth_time
    // checks (a skewed desktop clock must not reject genuine tokens),
    // and with a past nbf. Each signs in successfully.
    for (name, claims) in [
        (
            "future-iat",
            with_claim(&|m| {
                m.insert("iat".into(), json!(now + 3600));
            }),
        ),
        (
            "future-auth-time",
            with_claim(&|m| {
                m.insert("auth_time".into(), json!(now + 3600));
            }),
        ),
        (
            "past-nbf",
            with_claim(&|m| {
                m.insert("nbf".into(), json!(now - 3600));
            }),
        ),
    ] {
        let h = harness().await;
        let mut app = h.app.clone();
        let body = serde_json::to_vec(&json!({"idToken": claims})).unwrap();
        let (status, _, text) =
            send(&mut app, Method::POST, "/google", &json_headers(), body).await;
        assert_eq!(status, StatusCode::OK, "{name}: {text}");
        assert_eq!(h.users.len(), 1, "{name}");
    }

    // Certificate fetch failure -> 401 Invalid or expired token, exactly
    // like firebase-admin's KEY_FETCH_ERROR -> auth/argument-error path.
    {
        let stub = start_stub_sessions();
        let calls = Arc::new(AtomicUsize::new(0));
        let certs = FakeCerts::good(calls);
        certs.set_fail(true);
        let verifier: Arc<dyn IdTokenVerifier> =
            Arc::new(GoogleVerifier::new(PROJECT_ID, Arc::new(certs)));
        let h = harness_with(verifier, stub).await;
        let mut app = h.app.clone();
        let body = serde_json::to_vec(&json!({"idToken": google_token()})).unwrap();
        let (status, hdrs, text) =
            send(&mut app, Method::POST, "/google", &json_headers(), body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
        assert_eq!(text, INVALID_TOKEN);
        assert!(hdrs.get(header::SET_COOKIE).is_none());
        assert_eq!(h.users.len(), 0);
    }

    // Garbage certificate body (parse failure) -> 401 as well.
    {
        let stub = start_stub_sessions();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut certs = FakeCerts::good(calls);
        certs.body = json!({KID: "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----"})
            .to_string();
        let verifier: Arc<dyn IdTokenVerifier> =
            Arc::new(GoogleVerifier::new(PROJECT_ID, Arc::new(certs)));
        let h = harness_with(verifier, stub).await;
        let mut app = h.app.clone();
        let body = serde_json::to_vec(&json!({"idToken": google_token()})).unwrap();
        let (status, _, text) =
            send(&mut app, Method::POST, "/google", &json_headers(), body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
        assert_eq!(text, INVALID_TOKEN);
        assert_eq!(h.users.len(), 0);
    }

    // Database failure -> 503 Account database unavailable.
    {
        let h = harness().await;
        let mut app = h.app.clone();
        h.users.set_fail(true);
        let body = serde_json::to_vec(&json!({"idToken": google_token()})).unwrap();
        let (status, hdrs, text) =
            send(&mut app, Method::POST, "/google", &json_headers(), body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
        assert_eq!(
            text,
            r#"{"message":"Account database unavailable","code":"SERVICE_UNAVAILABLE","retryable":true}"#
        );
        assert!(hdrs.get(header::SET_COOKIE).is_none());
        assert!(h.sessions.entries().is_empty());
    }

    // A failed insert (find misses, create errors — e.g. a duplicate-key
    // race) -> the same 503, no cookie, nothing stored.
    {
        let h = harness().await;
        let mut app = h.app.clone();
        h.users.set_create_fail(true);
        let body = serde_json::to_vec(&json!({"idToken": google_token()})).unwrap();
        let (status, hdrs, text) =
            send(&mut app, Method::POST, "/google", &json_headers(), body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
        assert_eq!(
            text,
            r#"{"message":"Account database unavailable","code":"SERVICE_UNAVAILABLE","retryable":true}"#
        );
        assert!(hdrs.get(header::SET_COOKIE).is_none());
        assert_eq!(h.users.len(), 0);
        assert!(h.sessions.entries().is_empty());
    }

    // Session store write failure -> 503 Session store unavailable, no cookie.
    {
        let stub = failing_stub_sessions();
        let calls = Arc::new(AtomicUsize::new(0));
        let verifier: Arc<dyn IdTokenVerifier> = Arc::new(GoogleVerifier::new(
            PROJECT_ID,
            Arc::new(FakeCerts::good(calls)),
        ));
        let h = harness_with(verifier, stub).await;
        let mut app = h.app.clone();
        let body = serde_json::to_vec(&json!({"idToken": google_token()})).unwrap();
        let (status, hdrs, text) =
            send(&mut app, Method::POST, "/google", &json_headers(), body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
        assert_eq!(
            text,
            r#"{"message":"Session store unavailable","code":"SERVICE_UNAVAILABLE","retryable":true}"#
        );
        assert!(
            hdrs.get(header::SET_COOKIE).is_none(),
            "no cookie on a session store failure"
        );
        // Node creates the user before the session attempt; mirror that.
        assert_eq!(h.users.len(), 1);
    }
}

// ---- oracle entries through the real router --------------------------------

fn oracle_request_body(value: &Value) -> Vec<u8> {
    match value.get("__entityTooLargeBytes__").and_then(Value::as_u64) {
        Some(len) => {
            let len = len as usize;
            let mut bytes = b"{".to_vec();
            bytes.resize(len - 1, b' ');
            bytes.push(b'}');
            bytes
        }
        None => serde_json::to_vec(value).unwrap(),
    }
}

#[tokio::test]
async fn every_auth_oracle_entry_matches_through_the_router() {
    let entries: Vec<Value> = serde_json::from_str(FIXTURES).unwrap();
    let auth_entries: Vec<&Value> = entries.iter().filter(|e| e["service"] == "auth").collect();
    assert!(!auth_entries.is_empty());

    let mut passed = 0usize;
    for entry in &auth_entries {
        let name = entry["name"].as_str().unwrap();
        let method = entry["method"].as_str().unwrap();
        let route = entry["route"].as_str().unwrap();
        let path = route.strip_prefix("/auth").unwrap_or(route);
        let expected_status = entry["status"].as_u64().unwrap() as u16;
        let request = &entry["request"];

        // Recording verifier stands in for Google only so validation-valid
        // entries can complete the handler; it records the token it saw.
        let calls = Arc::new(AtomicUsize::new(0));
        let last = Arc::new(Mutex::new(String::new()));
        let verifier: Arc<dyn IdTokenVerifier> =
            Arc::new(RecordingVerifier::ok(calls.clone(), last.clone()));
        let stub = start_stub_sessions();
        let h = harness_with(verifier, stub).await;
        let mut app = h.app.clone();

        if entry["reachable"] == Value::Bool(false) {
            // Express's strict body parser never delivers these roots to a
            // route: through the real router the answer is the parse-failed
            // body. The validator applied directly must still give the
            // fixture's own bytes (the fixture is Zod's real answer).
            let raw = serde_json::to_vec(&request["body"]).unwrap();
            let (status, _, text) = send(
                &mut app,
                Method::from_bytes(method.as_bytes()).unwrap(),
                path,
                &json_headers(),
                raw,
            )
            .await;
            assert_eq!(status.as_u16(), 400, "{name}");
            assert_eq!(
                text,
                r#"{"message":"Invalid input","code":"INVALID_INPUT","retryable":false,"issues":[{"path":"","message":"Body is not valid JSON"}]}"#,
                "{name}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0, "{name}");
            let issues = validate::auth_google_login(Some(&request["body"])).expect_err(name);
            let direct = errors::invalid_input(issues);
            assert_eq!(direct.status().as_u16(), expected_status, "{name}");
            let bytes = to_bytes(direct.into_body(), usize::MAX).await.unwrap();
            assert_eq!(
                String::from_utf8(bytes.to_vec()).unwrap(),
                serde_json::to_string(&entry["response"]).unwrap(),
                "{name}"
            );
            passed += 1;
            continue;
        }

        let raw = request
            .get("body")
            .map(oracle_request_body)
            .unwrap_or_default();
        let (status, _, text) = send(
            &mut app,
            Method::from_bytes(method.as_bytes()).unwrap(),
            path,
            &json_headers(),
            raw,
        )
        .await;
        assert_eq!(status.as_u16(), expected_status, "{name}: {text}");

        if let Some(valid) = entry["response"].get("valid") {
            // Validation passed: the handler ran with exactly the validated
            // (unknown-field-stripped) idToken.
            assert_eq!(status, StatusCode::OK, "{name}");
            let expected_token = valid["body"]["idToken"].as_str().unwrap();
            assert_eq!(last.lock().unwrap().as_str(), expected_token, "{name}");
            assert_eq!(calls.load(Ordering::SeqCst), 1, "{name}");
        } else {
            assert_eq!(
                text,
                serde_json::to_string(&entry["response"]).unwrap(),
                "{name}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0, "{name}");
        }
        passed += 1;
    }
    println!(
        "auth oracle entries passing: {passed}/{}",
        auth_entries.len()
    );
    assert_eq!(passed, auth_entries.len());
}

// ---- service key on every route ---------------------------------------------

fn tracked_body(polled: Arc<AtomicBool>, payload: &'static [u8]) -> Body {
    let mut sent = false;
    Body::from_stream(stream::poll_fn(move |_cx| {
        polled.store(true, Ordering::SeqCst);
        if sent {
            return Poll::Ready(None);
        }
        sent = true;
        Poll::Ready(Some(Ok::<Bytes, std::io::Error>(Bytes::from_static(
            payload,
        ))))
    }))
}

#[tokio::test]
async fn every_route_without_the_key_is_403_and_the_handler_never_runs() {
    let stub = start_stub_sessions();
    let verifier_calls = Arc::new(AtomicUsize::new(0));
    let last = Arc::new(Mutex::new(String::new()));
    let verifier: Arc<dyn IdTokenVerifier> =
        Arc::new(RecordingVerifier::ok(verifier_calls.clone(), last));
    let h = harness_with(verifier, stub).await;
    let mut app = h.app.clone();

    for (method, path) in auth::ROUTES {
        let m = Method::from_bytes(method.as_bytes()).unwrap();
        if (method, path) == ("GET", "/api") {
            let (status, _, text) = send(&mut app, m, path, &[], vec![]).await;
            assert_eq!(status, StatusCode::OK, "{method} {path}");
            assert_eq!(text, r#"{"message":"Hello from Auth"}"#);
            continue;
        }
        let polled = Arc::new(AtomicBool::new(false));
        let body = if method == "POST" {
            tracked_body(polled.clone(), b"{}")
        } else {
            Body::empty()
        };
        let mut builder = Request::builder().method(m.clone()).uri(path);
        builder = builder.header(header::CONTENT_LENGTH, "2");
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        let response = app.call(builder.body(body).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(
            String::from_utf8(bytes.to_vec()).unwrap(),
            FORBIDDEN,
            "{method} {path}"
        );
        assert!(!polled.load(Ordering::SeqCst), "{method} {path}: body read");
    }
    assert_eq!(verifier_calls.load(Ordering::SeqCst), 0, "verifier ran");
    assert_eq!(h.users.calls(), 0, "user store ran");
    assert!(
        h.sessions.entries().is_empty(),
        "session store written without the key"
    );
    assert_eq!(h.users.len(), 0);

    // Wrong key is refused the same way on /google.
    let (status, _, text) = send(
        &mut app,
        Method::POST,
        "/google",
        &[
            ("x-nexus-service-key".into(), "wrong-key".into()),
            ("content-type".into(), "application/json".into()),
        ],
        serde_json::to_vec(&json!({"idToken": google_token()})).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(text, FORBIDDEN);
    assert_eq!(verifier_calls.load(Ordering::SeqCst), 0);
}

// ---- sessions + verifier units (through public APIs) ------------------------

#[tokio::test]
async fn sessions_create_and_end_with_json_safe_values() {
    let stub = start_stub_sessions();
    let store = stub.store.clone();

    let sid = sessions::create(&store, "user-42").await.unwrap();
    assert_eq!(sid.len(), 36);
    assert_eq!(sid.as_bytes()[14], b'4');
    assert!(matches!(sid.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
    {
        let entries = stub.entries();
        assert_eq!(entries.len(), 1);
        let (value, expires_at) = &entries[&format!("session:{sid}")];
        assert_ttl(*expires_at, 604_800);
        assert_increasing(&positions(value, &["userId", "createdAt"]));
        let record: Value = serde_json::from_str(value).unwrap();
        assert_eq!(record["userId"], "user-42");
    }

    // A userId carrying CRLF and key-like text is stored as one JSON string:
    // exactly one more entry, and the first is untouched.
    let evil = "x\r\nDEL session:user-42";
    let sid2 = sessions::create(&store, evil).await.unwrap();
    {
        let entries = stub.entries();
        assert_eq!(entries.len(), 2);
        assert!(entries.contains_key(&format!("session:{sid}")));
        let record: Value = serde_json::from_str(&entries[&format!("session:{sid2}")].0).unwrap();
        assert_eq!(record["userId"], evil);
    }

    // remove() deletes by key; empty sid is a no-op like Node's store.
    sessions::remove(&store, "").await.unwrap();
    assert_eq!(stub.entries().len(), 2);
    sessions::remove(&store, &sid).await.unwrap();
    assert!(!stub.has(&format!("session:{sid}")));

    // end_session: forged -> false, nothing removed; expired-genuine -> true.
    let secret = Secret::new(JWT_SECRET);
    stub.seed("session:victim", "{}").await;
    let forged = hs256_token(
        &json!({"alg": "HS256", "typ": "JWT"}),
        &json!({"userId": "attacker", "sid": "victim"}),
        b"wrong",
    );
    assert!(
        !sessions::end_session(&store, Some(&forged), &secret)
            .await
            .unwrap()
    );
    assert!(stub.has("session:victim"));

    let expired = session_token("user-42", "victim", -3600);
    assert!(
        sessions::end_session(&store, Some(&expired), &secret)
            .await
            .unwrap()
    );
    assert!(!stub.has("session:victim"));

    assert!(!sessions::end_session(&store, None, &secret).await.unwrap());
    let no_sid = hs256_token(
        &json!({"alg": "HS256", "typ": "JWT"}),
        &json!({"userId": "user-42"}),
        JWT_SECRET.as_bytes(),
    );
    assert!(
        !sessions::end_session(&store, Some(&no_sid), &secret)
            .await
            .unwrap()
    );

    // A store that cannot write -> Err (the router maps this to its 503s).
    let dead = failing_stub_sessions();
    assert!(sessions::create(&dead.store, "user-42").await.is_err());
}

#[tokio::test]
async fn google_verifier_caches_certificates_by_max_age() {
    let calls = Arc::new(AtomicUsize::new(0));
    let verifier = GoogleVerifier::new(PROJECT_ID, Arc::new(FakeCerts::good(calls.clone())));
    let token = google_token();
    let first = verifier.verify(&token).await.unwrap();
    assert_eq!(first.uid, "google-uid-1");
    assert_eq!(first.email.as_deref(), Some("ada@example.com"));
    assert_eq!(first.name.as_deref(), Some("Ada Lovelace"));
    assert_eq!(
        first.picture.as_deref(),
        Some("https://example.com/ada.png")
    );
    verifier.verify(&token).await.unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "second verify must hit cache"
    );

    // Unknown kid is Rejected.
    let mut hdr = header_json();
    hdr["kid"] = json!("unknown");
    let bad_kid = sign_rs256(&hdr, &claims_json());
    assert_eq!(verifier.verify(&bad_kid).await, Err(VerifyError::Rejected));

    // max-age 0: every verify refetches.
    let calls2 = Arc::new(AtomicUsize::new(0));
    let mut certs = FakeCerts::good(calls2.clone());
    certs.max_age = Some(Duration::ZERO);
    let verifier2 = GoogleVerifier::new(PROJECT_ID, Arc::new(certs));
    verifier2.verify(&token).await.unwrap();
    verifier2.verify(&token).await.unwrap();
    assert_eq!(calls2.load(Ordering::SeqCst), 2);

    // Fetch failure is Rejected (401 path), matching firebase-admin's
    // KEY_FETCH_ERROR -> INVALID_ARGUMENT -> auth/argument-error mapping.
    let certs3 = FakeCerts::good(Arc::new(AtomicUsize::new(0)));
    certs3.set_fail(true);
    let verifier3 = GoogleVerifier::new(PROJECT_ID, Arc::new(certs3));
    assert_eq!(verifier3.verify(&token).await, Err(VerifyError::Rejected));
}

#[tokio::test]
async fn concurrent_verifications_share_one_certificate_fetch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut certs = FakeCerts::good(calls.clone());
    certs.delay = Duration::from_millis(250);
    let fail_flag = certs.fail.clone();
    let verifier = Arc::new(GoogleVerifier::new(PROJECT_ID, Arc::new(certs)));
    let token = google_token();

    let (first, second) = tokio::join!(verifier.verify(&token), verifier.verify(&token));
    assert!(first.is_ok(), "{first:?}");
    assert!(second.is_ok(), "{second:?}");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "concurrent verifications must share one in-flight fetch"
    );

    // A failed forced refresh (unknown kid while the source is down)
    // must not wipe the good cache: the known kid still verifies.
    fail_flag.store(true, Ordering::SeqCst);
    let mut hdr = header_json();
    hdr["kid"] = json!("unknown");
    let bad_kid = sign_rs256(&hdr, &claims_json());
    assert_eq!(verifier.verify(&bad_kid).await, Err(VerifyError::Rejected));
    fail_flag.store(false, Ordering::SeqCst);
    assert!(verifier.verify(&token).await.is_ok());
}

/// Live-network probe (ignored: the suite must stay deterministic
/// offline). Fetches Google's real certs over HTTPS and checks the
/// body shape and max-age, exercising the production TLS path.
#[tokio::test]
#[ignore = "requires live access to www.googleapis.com"]
async fn live_google_certs_fetch_and_parse() {
    use nexus_desktop::core::firebase::GoogleCertSource;
    let fetched = GoogleCertSource::new()
        .fetch()
        .await
        .expect("live certificate fetch");
    assert!(fetched.body.contains("-----BEGIN CERTIFICATE-----"));
    assert!(fetched.max_age.is_some());
}

// Mongo-backed store construction compiles against the trait (the replay
// exercises it live in Task 7); DB failures surface as DbError::Unavailable.
#[tokio::test]
async fn mongo_user_store_is_a_user_store() {
    // A port nothing listens on: server selection must fail fast with
    // Unavailable (a live local mongod on 27017 would answer instead).
    let port = closed_port().await;
    let db = Db::connect(
        &Secret::new(format!("mongodb://127.0.0.1:{port}/test")),
        false,
    )
    .await
    .expect("lazy db handle");
    let store = auth::MongoUserStore::new(db);
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        store.find_or_create("uid-x", "", "", ""),
    )
    .await;
    match result {
        Ok(Err(DbError::Unavailable)) => {}
        Ok(Err(DbError::InvalidConfiguration)) => {
            panic!("a well-formed local URI must not be refused as configuration")
        }
        Ok(Ok(_)) => panic!("unreachable database must not invent a user"),
        Err(_) => panic!("mongo store hung against an unreachable database"),
    }
}

// ---- StoreError through the router (RC3 behaviour kept) --------------------

const BODY_503_SESSION: &str =
    r#"{"message":"Session store unavailable","code":"SERVICE_UNAVAILABLE","retryable":true}"#;

// A store with no file behind it: every operation is a `StoreError`.
fn unavailable_stub_sessions() -> StubSessions {
    let dir = new_sessions_dir();
    let file = dir.join("sessions.json");
    let store = Arc::new(SessionStore::unavailable());
    StubSessions { store, file, dir }
}

// Every write fails: a directory sits where the temp file goes.
fn block_writes(stub: &StubSessions) -> PathBuf {
    let blocker = stub.dir.join("sessions.json.tmp");
    std::fs::create_dir_all(&blocker).unwrap();
    blocker
}

async fn good_harness_over(stub: StubSessions) -> Harness {
    let verifier: Arc<dyn IdTokenVerifier> = Arc::new(GoogleVerifier::new(
        PROJECT_ID,
        Arc::new(FakeCerts::good(Arc::new(AtomicUsize::new(0)))),
    ));
    harness_with(verifier, stub).await
}

fn logout_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("x-nexus-service-key".into(), SERVICE_KEY.into()),
        ("cookie".into(), format!("sessionId={token}")),
    ]
}

#[tokio::test]
async fn google_login_on_an_unavailable_store_is_503_with_no_cookie() {
    let h = good_harness_over(unavailable_stub_sessions()).await;
    let mut app = h.app.clone();
    let body = serde_json::to_vec(&json!({"idToken": google_token()})).unwrap();
    let (status, hdrs, text) = send(&mut app, Method::POST, "/google", &json_headers(), body).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
    assert_eq!(text, BODY_503_SESSION);
    assert!(hdrs.get(header::SET_COOKIE).is_none());
}

#[tokio::test]
async fn logout_on_an_unavailable_store_still_answers_200_and_clears_the_cookie() {
    let h = good_harness_over(unavailable_stub_sessions()).await;
    let mut app = h.app.clone();
    let live = session_token("user-42", "some-sid", 3600);
    let (status, hdrs, body) = send(
        &mut app,
        Method::POST,
        "/logout",
        &logout_headers(&live),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, LOGGED_OUT);
    assert_eq!(
        hdrs.get(header::SET_COOKIE).unwrap().to_str().unwrap(),
        CLEAR_COOKIE
    );
}

#[tokio::test]
async fn a_failed_removal_is_a_store_error_but_logout_still_clears_the_cookie() {
    let stub = start_stub_sessions();
    let store = stub.store.clone();
    stub.seed("session:victim", "{}").await;
    let blocker = block_writes(&stub);
    let secret = Secret::new(JWT_SECRET);
    let live = session_token("user-42", "victim", 3600);

    assert!(sessions::remove(&store, "victim").await.is_err());
    assert!(
        sessions::remove(&store, "victim").await.is_err(),
        "a retry is not success while the file still holds the record"
    );
    assert!(
        sessions::end_session(&store, Some(&live), &secret)
            .await
            .is_err(),
        "end_session propagates the StoreError"
    );

    let h = good_harness_over(StubSessions {
        store: store.clone(),
        file: stub.file.clone(),
        dir: new_sessions_dir(),
    })
    .await;
    let mut app = h.app.clone();
    let (status, hdrs, body) = send(
        &mut app,
        Method::POST,
        "/logout",
        &logout_headers(&live),
        vec![],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "RC3 catches the failure and carries on"
    );
    assert_eq!(body, LOGGED_OUT);
    assert_eq!(
        hdrs.get(header::SET_COOKIE).unwrap().to_str().unwrap(),
        CLEAR_COOKIE
    );

    std::fs::remove_dir_all(&blocker).unwrap();
    sessions::remove(&store, "victim")
        .await
        .expect("persists now");
    assert!(!stub.has("session:victim"), "gone from the file as well");
}

#[tokio::test]
async fn create_and_end_session_on_an_unavailable_store_are_store_errors() {
    let stub = unavailable_stub_sessions();
    let secret = Secret::new(JWT_SECRET);
    assert!(sessions::create(&stub.store, "user-42").await.is_err());
    assert!(sessions::remove(&stub.store, "sid").await.is_err());
    let live = session_token("user-42", "sid", 3600);
    assert!(
        sessions::end_session(&stub.store, Some(&live), &secret)
            .await
            .is_err()
    );
}
