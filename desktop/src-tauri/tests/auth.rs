use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use base64::Engine as _;
use futures_util::stream;
use hmac::{Hmac, Mac};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tower_service::Service;

use nexus_desktop::core::DbError;
use nexus_desktop::core::auth::{self, AuthState, InMemoryUserStore, UserStore};
use nexus_desktop::core::db::Db;
use nexus_desktop::core::firebase::{
    CertFetch, CertSource, GoogleVerifier, IdTokenVerifier, VerifiedToken, VerifyError,
};
use nexus_desktop::core::{errors, sessions, validate};
use nexus_desktop::gateway::config::{RedisTarget, Secret};
use nexus_desktop::gateway::session::RedisClient;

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

// Synthetic 2048-bit RSA keypair + self-signed test certificate, generated
// locally for this task only (Node crypto). Never a real credential.
const TEST_PKCS8_B64: &str = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQDbZuzZP3sZSNT0wsPdZHzKu6OSHnqTcVI1aeMP02bx/W38lj+M2MfykvJitvhOx4uoJ1XFLTsIYllgkOc6D0e7kNbtO/+sWVskfIa5PMigMKEKgwOfl3acW+fUmQFKJLlVxQRg/oGaWamp40wpAVAXJgFG7rWfoWIkM8ElJSTSPkKbVblaUMD9Y4DxMx2Nl5iaKQBQUwTSCGeagAmYBqWi4+R228aL3bhrrceWpaZQYM7Ar8S32BybHB6xuFu0g3j1VZ2tChI31IEArmrIxr7bas3PumQ6iiUd6KSrHwDyF+MeLjmaFbODEUbRLneXM7LTV4CCHJMoMPtHMW2+GMYVAgMBAAECggEANVra11weMgBptVoV6qWQyXaHKTYbRfblcJLfAo689rVURXw+WSCwwzdkFYh8ayAQwORL8eb1d6z/IkIq0Q49OgpXkhqoqv+R8BYOZ0a2XWpmB1nkDC/3yr946dUJoL+8iHSgg3vxBZmvbl6Vu1UT5oU6A0dyyK6k4LvrSP627R9+exFmuI8+hQS6sRwKOe9DI9a5tQJ41JAIhXaILRzMNfHT5SRUhoe6IE8cpCgaD4/sX1RmEwqwd6YP80m59fjJgQV1/mqJnUTTn7ZUIX9xoSSYvo33AtgPxadVJMFY7om3uImd/wVuRuJz6LjK5kcJZmtAP+dqAOpvXY63TSqgEwKBgQD69X57WcC8Ut2FjqK8YEpCIofvjocBCMxFrfrCnaY9Xzqsvc9VUAf42HoLjIyCUYxx1+xgjYYwdRI7Lt4veAmSXwRF2mG4JnS2GgOUCRnM/hvqvCYZ71rtZXdEt2XKTyfoIZAYDfmz3KruMfkgaYSgTCfmZGCGslmLUdZwkRmwhwKBgQDfzyfz7fJH4mz+NOTVBZpr8xj9Op425a0Zt0WR9vKW0Xp2KtFBpmxbsDEHXIMimnY0RDQ/6aOeD+lmdQDZD2Zu3diAtms3boHGaS+Zl7XTT87L5UA9p8bngfjwihhTcmS2VqsFVsIVJyeyXqQTPW0n8s3NIQI8f6o3WGvNB5JHgwKBgQDlbU3GYxVKlc8i7HVmFfmNYJg5r2lIzsxA338iMJHsBYVUqupDKjk/jFh2+nTyJq9o3GejFX8aCc0zAfPqHalSgT8cxTsU6UNFv56J1ZAa0iyfeoayqxnLcjmJPsj2HUt0ckqTUyN3BUPXIySINy8ihLztadK9EYu/TH/oxR5hPQKBgCvaIiDoaYVuNx7j7EZU77nhCu9rEd79x5n3T/lWopesecs3foLXgfnBHworNUKNc0Wwa3BubfGlenzpxf3Bx7dHXolxtLZKv8DJkVsN38GErKdExv6NpipsTAONe1C2ZEdZ2e6U3jhY0K1hX9KpQX8HUw2zPwXtmcN4Xr7wkdfTAoGAFTVMENv5h98Vj2YPYgRGl4EeHeKuawfs+zXQcdnhl0si7mAUe/kIc1/+Ea/rbM8cC6zzWGoiDXEwZHLmz/qmmVixApcfibHlhQNwxAU4RCAdbSGaPapTpDi+x1J2/lk8+y/4NPRDazxuFehk0SoqRb+kTE8MdncaKrnd8JEwNiY=";
const TEST_CERT_B64: &str = "MIIBsTCCAYugAwIBAgIBATANBgkqhkiG9w0BAQsFADAVMRMwEQYDVQQDDApuZXh1cy10ZXN0MB4XDTI2MDEwMTAwMDAwMFoXDTM2MDEwMTAwMDAwMFowFTETMBEGA1UEAwwKbmV4dXMtdGVzdDCCASIwDQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBANtm7Nk/exlI1PTCw91kfMq7o5IeepNxUjVp4w/TZvH9bfyWP4zYx/KS8mK2+E7Hi6gnVcUtOwhiWWCQ5zoPR7uQ1u07/6xZWyR8hrk8yKAwoQqDA5+Xdpxb59SZAUokuVXFBGD+gZpZqanjTCkBUBcmAUbutZ+hYiQzwSUlJNI+QptVuVpQwP1jgPEzHY2XmJopAFBTBNIIZ5qACZgGpaLj5HbbxovduGutx5alplBgzsCvxLfYHJscHrG4W7SDePVVna0KEjfUgQCuasjGvttqzc+6ZDqKJR3opKsfAPIX4x4uOZoVs4MRRtEud5czstNXgIIckygw+0cxbb4YxhUCAwEAATANBgkqhkiG9w0BAQsFAAMRAAAAAAAAAAAAAAAAAAAAAAA=";
const TEST_SPKI_B64: &str = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA22bs2T97GUjU9MLD3WR8yrujkh56k3FSNWnjD9Nm8f1t/JY/jNjH8pLyYrb4TseLqCdVxS07CGJZYJDnOg9Hu5DW7Tv/rFlbJHyGuTzIoDChCoMDn5d2nFvn1JkBSiS5VcUEYP6BmlmpqeNMKQFQFyYBRu61n6FiJDPBJSUk0j5Cm1W5WlDA/WOA8TMdjZeYmikAUFME0ghnmoAJmAalouPkdtvGi924a63HlqWmUGDOwK/Et9gcmxwesbhbtIN49VWdrQoSN9SBAK5qyMa+22rNz7pkOoolHeikqx8A8hfjHi45mhWzgxFG0S53lzOy01eAghyTKDD7RzFtvhjGFQIDAQAB";

fn pem_wrap(label: &str, b64: &str) -> String {
    let mut out = format!("-----BEGIN {label}-----\n");
    let bytes = b64.as_bytes();
    for chunk in bytes.chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----"));
    out
}

fn test_cert_pem() -> String {
    pem_wrap("CERTIFICATE", TEST_CERT_B64)
}

fn test_spki_pem() -> String {
    pem_wrap("PUBLIC KEY", TEST_SPKI_B64)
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
    let input = format!(
        "{}.{}",
        b64url(serde_json::to_string(header).unwrap().as_bytes()),
        b64url(serde_json::to_string(payload).unwrap().as_bytes())
    );
    let der = base64::engine::general_purpose::STANDARD
        .decode(TEST_PKCS8_B64)
        .unwrap();
    let pair = ring::signature::RsaKeyPair::from_pkcs8(&der).unwrap();
    let mut sig = vec![0u8; 256];
    pair.sign(
        &ring::signature::RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        input.as_bytes(),
        &mut sig,
    )
    .unwrap();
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

// ---- stub RESP Redis ----------------------------------------------------

#[derive(Default)]
struct StubState {
    store: HashMap<String, String>,
    sets: Vec<(String, String, String)>,
    dels: Vec<String>,
    commands: Vec<String>,
    connections: usize,
}

struct StubRedis {
    state: Arc<Mutex<StubState>>,
    port: u16,
}

async fn start_stub_redis() -> StubRedis {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let state = Arc::new(Mutex::new(StubState::default()));
    let shared = state.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let shared = shared.clone();
            tokio::spawn(async move {
                shared.lock().unwrap().connections += 1;
                let _ = serve_conn(stream, shared).await;
            });
        }
    });
    StubRedis { state, port }
}

async fn read_command(reader: &mut BufReader<TcpStream>) -> Option<Vec<String>> {
    let mut line = String::new();
    if reader.read_line(&mut line).await.ok()? == 0 {
        return None;
    }
    let count: usize = line.trim().strip_prefix('*')?.parse().ok()?;
    let mut args = Vec::new();
    for _ in 0..count {
        let mut len_line = String::new();
        if reader.read_line(&mut len_line).await.ok()? == 0 {
            return None;
        }
        let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
        let mut buf = vec![0u8; len + 2];
        reader.read_exact(&mut buf).await.ok()?;
        args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
    }
    Some(args)
}

async fn serve_conn(stream: TcpStream, state: Arc<Mutex<StubState>>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    loop {
        let Some(args) = read_command(&mut reader).await else {
            return Ok(());
        };
        let cmd = args
            .first()
            .cloned()
            .unwrap_or_default()
            .to_ascii_uppercase();
        state.lock().unwrap().commands.push(cmd.clone());
        let reply: Vec<u8> = match cmd.as_str() {
            "AUTH" => b"+OK\r\n".to_vec(),
            "PING" => b"+PONG\r\n".to_vec(),
            "SET" => {
                let (key, value, ttl) = (
                    args.get(1).cloned().unwrap_or_default(),
                    args.get(2).cloned().unwrap_or_default(),
                    args.get(4).cloned().unwrap_or_default(),
                );
                let mut st = state.lock().unwrap();
                st.store.insert(key.clone(), value.clone());
                st.sets.push((key, value, ttl));
                b"+OK\r\n".to_vec()
            }
            "GET" => {
                let value = state
                    .lock()
                    .unwrap()
                    .store
                    .get(args.get(1).map(String::as_str).unwrap_or(""))
                    .cloned();
                match value {
                    Some(v) => format!("${}\r\n{}\r\n", v.len(), v).into_bytes(),
                    None => b"$-1\r\n".to_vec(),
                }
            }
            "DEL" => {
                let key = args.get(1).cloned().unwrap_or_default();
                let mut st = state.lock().unwrap();
                st.dels.push(key.clone());
                if st.store.remove(&key).is_some() {
                    b":1\r\n".to_vec()
                } else {
                    b":0\r\n".to_vec()
                }
            }
            _ => b"-ERR unknown command\r\n".to_vec(),
        };
        reader.get_mut().write_all(&reply).await?;
    }
}

fn redis_client(port: u16) -> RedisClient {
    RedisClient::new(RedisTarget {
        host: "127.0.0.1".into(),
        port,
        password: None,
    })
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
    fail: bool,
    calls: Arc<AtomicUsize>,
}

impl FakeCerts {
    fn good(calls: Arc<AtomicUsize>) -> Self {
        Self {
            body: json!({KID: test_cert_pem()}).to_string(),
            max_age: Some(Duration::from_secs(3600)),
            fail: false,
            calls,
        }
    }
}

impl CertSource for FakeCerts {
    fn fetch<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<CertFetch, ()>> + Send + 'a>> {
        let body = self.body.clone();
        let max_age = self.max_age;
        let fail = self.fail;
        let calls = self.calls.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            if fail {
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
    redis: StubRedis,
}

async fn lazy_db() -> Db {
    Db::connect(&Secret::new("mongodb://127.0.0.1:27017/test"), false)
        .await
        .expect("lazy db handle")
}

async fn harness() -> Harness {
    let stub = start_stub_redis().await;
    let cert_calls = Arc::new(AtomicUsize::new(0));
    let verifier: Arc<dyn IdTokenVerifier> = Arc::new(GoogleVerifier::new(
        PROJECT_ID,
        Arc::new(FakeCerts::good(cert_calls.clone())),
    ));
    harness_with(verifier, redis_client(stub.port), stub).await
}

async fn harness_with(
    verifier: Arc<dyn IdTokenVerifier>,
    redis: RedisClient,
    stub: StubRedis,
) -> Harness {
    let users = Arc::new(InMemoryUserStore::new());
    let db = lazy_db().await;
    let state = AuthState::new(
        db,
        users.clone(),
        redis,
        Secret::new(JWT_SECRET),
        Secret::new(SERVICE_KEY),
        verifier,
        PROJECT_ID.to_string(),
    );
    Harness {
        app: auth::auth_router(state),
        users,
        redis: stub,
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

    // GET /me valid cookie (012 shape): JWT only, no Redis access.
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
    {
        let st = h.redis.state.lock().unwrap();
        assert_eq!(st.connections, 0, "/me must not touch Redis");
        assert!(st.commands.is_empty());
    }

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

    // Logout with a genuine cookie removes the Redis record (021 shape).
    let live = session_token("record-logout", "rec-session-logout", 3600);
    h.redis.state.lock().unwrap().store.insert(
        "session:rec-session-logout".into(),
        r#"{"userId":"record-logout","createdAt":"2026-01-01T00:00:00.000Z"}"#.into(),
    );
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
    {
        let st = h.redis.state.lock().unwrap();
        assert!(!st.store.contains_key("session:rec-session-logout"));
        assert_eq!(st.dels, vec!["session:rec-session-logout".to_string()]);
    }

    // Forged-signature cookie removes nothing.
    let forged = hs256_token(
        &json!({"alg": "HS256", "typ": "JWT"}),
        &json!({"userId": "victim", "sid": "victim-sid", "exp": now_secs() + 3600}),
        b"attacker-secret",
    );
    h.redis
        .state
        .lock()
        .unwrap()
        .store
        .insert("session:victim-sid".into(), r#"{"userId":"victim"}"#.into());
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
    {
        let st = h.redis.state.lock().unwrap();
        assert!(st.store.contains_key("session:victim-sid"));
        assert!(!st.dels.iter().any(|k| k == "session:victim-sid"));
    }

    // Expired-but-genuine cookie still ends its session.
    let expired_genuine = session_token("record-a", "old-sid", -3600);
    h.redis
        .state
        .lock()
        .unwrap()
        .store
        .insert("session:old-sid".into(), r#"{"userId":"record-a"}"#.into());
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
    assert!(
        !h.redis
            .state
            .lock()
            .unwrap()
            .store
            .contains_key("session:old-sid")
    );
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

    // Key order: firebaseUID,email,name,avatar,_id,createdAt,updatedAt,__v
    assert_increasing(&positions(
        &body,
        &[
            "firebaseUID",
            "email",
            "name",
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

    // Redis record: session:<sid> -> {"userId","createdAt"} with EX 604800.
    {
        let st = h.redis.state.lock().unwrap();
        assert_eq!(st.sets.len(), 1);
        assert_eq!(st.sets[0].0, format!("session:{sid}"));
        assert_eq!(st.sets[0].2, "604800");
        let record: Value = serde_json::from_str(&st.sets[0].1).unwrap();
        assert_increasing(&positions(&st.sets[0].1, &["userId", "createdAt"]));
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
    let cookie2 = hdrs2.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    let jwt2 = &cookie2["sessionId=".len()..cookie2.find(';').unwrap()];
    let payload2_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(jwt2.split('.').nth(1).unwrap())
        .unwrap();
    let payload2: Value = serde_json::from_slice(&payload2_bytes).unwrap();
    assert_ne!(payload2["sid"].as_str().unwrap(), sid);
    {
        let st = h.redis.state.lock().unwrap();
        assert_eq!(st.sets.len(), 2);
        assert!(st.store.contains_key(&format!("session:{sid}")));
        assert!(
            st.store
                .contains_key(&format!("session:{}", payload2["sid"].as_str().unwrap()))
        );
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
        "future-iat".into(),
        with_claim(&|m| {
            m.insert("iat".into(), json!(now + 3600));
        }),
    ));
    variants.push((
        "future-auth-time".into(),
        with_claim(&|m| {
            m.insert("auth_time".into(), json!(now + 3600));
        }),
    ));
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
        assert!(h.redis.state.lock().unwrap().sets.is_empty(), "{name}");
    }

    // Certificate fetch failure -> 503 Sign-in service unavailable.
    {
        let stub = start_stub_redis().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let mut certs = FakeCerts::good(calls);
        certs.fail = true;
        let verifier: Arc<dyn IdTokenVerifier> =
            Arc::new(GoogleVerifier::new(PROJECT_ID, Arc::new(certs)));
        let h = harness_with(verifier, redis_client(stub.port), stub).await;
        let mut app = h.app.clone();
        let body = serde_json::to_vec(&json!({"idToken": google_token()})).unwrap();
        let (status, hdrs, text) =
            send(&mut app, Method::POST, "/google", &json_headers(), body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
        assert_eq!(
            text,
            r#"{"message":"Sign-in service unavailable","code":"SERVICE_UNAVAILABLE","retryable":true}"#
        );
        assert!(hdrs.get(header::SET_COOKIE).is_none());
        assert_eq!(h.users.len(), 0);
    }

    // Garbage certificate body (parse failure) -> 503 as well.
    {
        let stub = start_stub_redis().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let mut certs = FakeCerts::good(calls);
        certs.body = json!({KID: "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----"})
            .to_string();
        let verifier: Arc<dyn IdTokenVerifier> =
            Arc::new(GoogleVerifier::new(PROJECT_ID, Arc::new(certs)));
        let h = harness_with(verifier, redis_client(stub.port), stub).await;
        let mut app = h.app.clone();
        let body = serde_json::to_vec(&json!({"idToken": google_token()})).unwrap();
        let (status, _, text) =
            send(&mut app, Method::POST, "/google", &json_headers(), body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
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
        assert!(h.redis.state.lock().unwrap().sets.is_empty());
    }

    // Redis failure -> 503 Session store unavailable, no cookie.
    {
        let stub = start_stub_redis().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let verifier: Arc<dyn IdTokenVerifier> = Arc::new(GoogleVerifier::new(
            PROJECT_ID,
            Arc::new(FakeCerts::good(calls)),
        ));
        let h = harness_with(verifier, redis_client(closed_port().await), stub).await;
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
            "no cookie on Redis failure"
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
        let stub = start_stub_redis().await;
        let h = harness_with(verifier, redis_client(stub.port), stub).await;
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
    let stub = start_stub_redis().await;
    let redis_port = stub.port;
    let verifier_calls = Arc::new(AtomicUsize::new(0));
    let last = Arc::new(Mutex::new(String::new()));
    let verifier: Arc<dyn IdTokenVerifier> =
        Arc::new(RecordingVerifier::ok(verifier_calls.clone(), last));
    let h = harness_with(verifier, redis_client(redis_port), stub).await;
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
    {
        let st = h.redis.state.lock().unwrap();
        assert_eq!(st.connections, 0, "redis touched without the key");
        assert!(st.commands.is_empty());
    }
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
async fn sessions_create_and_end_with_crlf_safety() {
    let stub = start_stub_redis().await;
    let redis = redis_client(stub.port);

    let sid = sessions::create(&redis, "user-42").await.unwrap();
    assert_eq!(sid.len(), 36);
    assert_eq!(sid.as_bytes()[14], b'4');
    assert!(matches!(sid.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
    {
        let st = stub.state.lock().unwrap();
        assert_eq!(st.sets.len(), 1);
        assert_eq!(st.sets[0].0, format!("session:{sid}"));
        assert_eq!(st.sets[0].2, "604800");
        assert_increasing(&positions(&st.sets[0].1, &["userId", "createdAt"]));
        let record: Value = serde_json::from_str(&st.sets[0].1).unwrap();
        assert_eq!(record["userId"], "user-42");
    }

    // A userId carrying CRLF cannot inject a second RESP command: the
    // writer is length-prefixed, so the stub sees exactly one SET whose
    // value round-trips the string.
    let evil = "x\r\nDEL session:user-42";
    let sid2 = sessions::create(&redis, evil).await.unwrap();
    {
        let st = stub.state.lock().unwrap();
        assert_eq!(st.sets.len(), 2);
        assert!(st.dels.is_empty(), "injected DEL executed: {:?}", st.dels);
        let record: Value = serde_json::from_str(&st.sets[1].1).unwrap();
        assert_eq!(record["userId"], evil);
        assert!(st.store.contains_key(&format!("session:{sid}")));
        let _ = sid2;
    }

    // remove() deletes by key; empty sid is a no-op like Node's store.
    sessions::remove(&redis, "").await.unwrap();
    {
        let st = stub.state.lock().unwrap();
        assert!(st.dels.is_empty());
    }
    sessions::remove(&redis, &sid).await.unwrap();
    assert!(
        !stub
            .state
            .lock()
            .unwrap()
            .store
            .contains_key(&format!("session:{sid}"))
    );

    // end_session: forged -> false, nothing removed; expired-genuine -> true.
    let secret = Secret::new(JWT_SECRET);
    stub.state
        .lock()
        .unwrap()
        .store
        .insert("session:victim".into(), "{}".into());
    let forged = hs256_token(
        &json!({"alg": "HS256", "typ": "JWT"}),
        &json!({"userId": "attacker", "sid": "victim"}),
        b"wrong",
    );
    assert!(
        !sessions::end_session(&redis, Some(&forged), &secret)
            .await
            .unwrap()
    );
    assert!(
        stub.state
            .lock()
            .unwrap()
            .store
            .contains_key("session:victim")
    );

    let expired = session_token("user-42", "victim", -3600);
    assert!(
        sessions::end_session(&redis, Some(&expired), &secret)
            .await
            .unwrap()
    );
    assert!(
        !stub
            .state
            .lock()
            .unwrap()
            .store
            .contains_key("session:victim")
    );

    assert!(!sessions::end_session(&redis, None, &secret).await.unwrap());
    let no_sid = hs256_token(
        &json!({"alg": "HS256", "typ": "JWT"}),
        &json!({"userId": "user-42"}),
        JWT_SECRET.as_bytes(),
    );
    assert!(
        !sessions::end_session(&redis, Some(&no_sid), &secret)
            .await
            .unwrap()
    );

    // Closed store -> Err (the router maps this to its 503s).
    let dead = redis_client(closed_port().await);
    assert!(sessions::create(&dead, "user-42").await.is_err());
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

    // Unknown kid is Rejected (and does not masquerade as Unavailable).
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

    // Fetch failure is Unavailable, never Rejected.
    let mut certs3 = FakeCerts::good(Arc::new(AtomicUsize::new(0)));
    certs3.fail = true;
    let verifier3 = GoogleVerifier::new(PROJECT_ID, Arc::new(certs3));
    assert_eq!(
        verifier3.verify(&token).await,
        Err(VerifyError::Unavailable)
    );
}

/// Live-network probe (ignored: the suite must stay deterministic
/// offline). A structurally valid token with an unknown kid must come
/// back Rejected, which proves the real HTTPS fetch + certificate
/// parse succeeded — a fetch failure would be Unavailable instead.
#[tokio::test]
#[ignore = "requires live access to www.googleapis.com"]
async fn live_google_certs_fetch_and_parse() {
    let verifier = GoogleVerifier::with_google_certs(PROJECT_ID);
    assert_eq!(
        verifier.verify(&google_token()).await,
        Err(VerifyError::Rejected)
    );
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
