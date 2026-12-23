// The Rust gateway against RC3's Node gateway, over real loopback HTTP.
//
// Stubs: four axum upstreams that record what arrived and answer with a
// configurable status/headers/body, and a tiny RESP responder for Redis.
// Tokens are HS256-signed here with synthetic secrets only.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Uri};
use axum::response::Response;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use nexus_desktop::core::CoreHandle;
use nexus_desktop::core::auth::{AuthState, InMemoryUserStore, UserStore, auth_router};
use nexus_desktop::core::chat::{ChatState, ChatStore, FakeChatStore, chat_router};
use nexus_desktop::core::firebase::{IdTokenVerifier, VerifiedToken, VerifyError};
use nexus_desktop::gateway::session::RedisClient;
use nexus_desktop::gateway::{
    Gateway, GatewayConfig, RedisTarget, Secret, Upstreams, serve_gateway,
};
use nexus_desktop::server::Server;
use nexus_desktop::services::DesktopConfigs;
use sha2::Sha256;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

const JWT_SECRET: &str = "test-jwt-secret";
const SERVICE_KEY: &str = "test-service-key";
const REDIS_PASSWORD: &str = "test-redis-password";

const BODY_API: &str = r#"{"msg":"gateway"}"#;
const BODY_401: &str =
    r#"{"message":"Not authenticated","code":"NOT_AUTHENTICATED","retryable":false}"#;
const BODY_503_DEFAULT: &str = r#"{"message":"The service is unavailable right now.","code":"SERVICE_UNAVAILABLE","retryable":true}"#;
const BODY_503_SESSION: &str =
    r#"{"message":"Session store unavailable","code":"SERVICE_UNAVAILABLE","retryable":true}"#;
const ETAG_API: &str = r#"W/"11-dbzlQJJWFNR7QcSXSt54A6svpXo""#;

const PAGE_404_HEAD: &str = "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
<title>Error</title>\n</head>\n<body>\n<pre>";
const PAGE_404_TAIL: &str = "</pre>\n</body>\n</html>\n";

// ---- raw HTTP client -------------------------------------------------

#[derive(Debug)]
struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Resp {
    fn get(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .next()
    }
    fn all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }
    fn has(&self, name: &str) -> bool {
        self.headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(name))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn read_response<R: tokio::io::AsyncRead + Unpin>(
    mut reader: BufReader<R>,
    method: &str,
) -> Resp {
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .await
        .expect("read status");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap_or_else(|| panic!("bad status line: {status_line:?}"))
        .parse()
        .expect("status code");
    let mut hdrs: Vec<(String, String)> = Vec::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.expect("read header");
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some((k, v)) = line.split_once(':') {
            hdrs.push((k.trim().to_lowercase(), v.trim().to_string()));
        }
    }
    let resp = Resp {
        status,
        headers: hdrs,
        body: Vec::new(),
    };
    if method == "HEAD" || status == 204 || status == 304 || (100..200).contains(&status) {
        return resp;
    }
    let body_bytes = if resp
        .all("transfer-encoding")
        .iter()
        .any(|v| v.contains("chunked"))
    {
        let mut out = Vec::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).await.expect("chunk size");
            let size_str = line.trim().split(';').next().unwrap_or("0");
            let size = usize::from_str_radix(size_str, 16).unwrap_or(0);
            if size == 0 {
                // trailers until empty line
                loop {
                    let mut t = String::new();
                    let n = reader.read_line(&mut t).await.expect("trailer");
                    if n == 0 || t == "\r\n" || t == "\n" {
                        break;
                    }
                }
                break;
            }
            let start = out.len();
            out.resize(start + size, 0);
            reader.read_exact(&mut out[start..]).await.expect("chunk");
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf).await.expect("chunk crlf");
        }
        out
    } else if let Some(len) = resp
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        let mut out = vec![0u8; len];
        reader.read_exact(&mut out).await.expect("body");
        out
    } else {
        let mut out = Vec::new();
        reader.read_to_end(&mut out).await.expect("body to eof");
        out
    };
    Resp {
        status: resp.status,
        headers: resp.headers,
        body: body_bytes,
    }
}

async fn http(
    addr: SocketAddr,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Resp {
    let mut stream = TcpStream::connect(addr).await.expect("connect to gateway");
    let mut req = format!("{method} {target} HTTP/1.1\r\nhost: {addr}\r\n");
    for (name, value) in headers {
        req.push_str(&format!("{name}: {value}\r\n"));
    }
    req.push_str(&format!("content-length: {}\r\n\r\n", body.len()));
    stream.write_all(req.as_bytes()).await.expect("write head");
    if !body.is_empty() {
        stream.write_all(body).await.expect("write body");
    }
    read_response(BufReader::new(stream), method).await
}

// A request with a hand-written chunked body and no Content-Length.
async fn http_chunked(
    addr: SocketAddr,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    chunks: &[&[u8]],
) -> Resp {
    let mut stream = TcpStream::connect(addr).await.expect("connect to gateway");
    let mut req =
        format!("{method} {target} HTTP/1.1\r\nhost: {addr}\r\ntransfer-encoding: chunked\r\n");
    for (name, value) in headers {
        req.push_str(&format!("{name}: {value}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write head");
    for chunk in chunks {
        stream
            .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
            .await
            .expect("write chunk size");
        stream.write_all(chunk).await.expect("write chunk");
        stream.write_all(b"\r\n").await.expect("write chunk crlf");
    }
    stream
        .write_all(b"0\r\n\r\n")
        .await
        .expect("write final chunk");
    read_response(BufReader::new(stream), method).await
}

async fn call_chunked(
    addr: SocketAddr,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    chunks: &[&[u8]],
) -> Resp {
    tokio::time::timeout(
        Duration::from_secs(20),
        http_chunked(addr, method, target, headers, chunks),
    )
    .await
    .expect("gateway answered in time")
}

async fn call(
    addr: SocketAddr,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Resp {
    tokio::time::timeout(
        Duration::from_secs(20),
        http(addr, method, target, headers, body),
    )
    .await
    .expect("gateway answered in time")
}

// ---- tokens ----------------------------------------------------------

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn sign(secret: &str, header: &str, payload: &str) -> String {
    let input = format!(
        "{}.{}",
        b64url(header.as_bytes()),
        b64url(payload.as_bytes())
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(input.as_bytes());
    format!("{input}.{}", b64url(&mac.finalize().into_bytes()))
}

fn token(payload: serde_json::Value) -> String {
    sign(
        JWT_SECRET,
        r#"{"alg":"HS256","typ":"JWT"}"#,
        &payload.to_string(),
    )
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_secs()
}

fn valid_token() -> String {
    token(serde_json::json!({"userId": "user-1", "sid": "sid-1"}))
}

fn cookie(t: &str) -> String {
    format!("sessionId={t}")
}

fn expected_etag(body: &[u8]) -> String {
    use sha1::Digest as _;
    let digest = sha1::Sha1::digest(body);
    let b64 = base64::engine::general_purpose::STANDARD.encode(digest);
    format!(r#"W/"{:x}-{}""#, body.len(), &b64[..27])
}

// ---- stub upstream ---------------------------------------------------

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Recorded {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn has(&self, name: &str) -> bool {
        self.header(name).is_some()
    }
}

struct Stub {
    recorded: Arc<StdMutex<Vec<Recorded>>>,
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    delay: Duration,
}

async fn stub_handler(State(stub): State<Arc<Stub>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX)
        .await
        .unwrap_or_default();
    let headers = parts
        .headers
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    stub.recorded.lock().expect("record lock").push(Recorded {
        method: parts.method.as_str().to_string(),
        target: parts
            .uri
            .path_and_query()
            .map_or("/", |pq| pq.as_str())
            .to_string(),
        headers,
        body: bytes.to_vec(),
    });
    if !stub.delay.is_zero() {
        tokio::time::sleep(stub.delay).await;
    }
    let mut response = Response::new(axum::body::Body::from(stub.body.clone()));
    *response.status_mut() = axum::http::StatusCode::from_u16(stub.status).expect("stub status");
    for (name, value) in &stub.headers {
        let header_name: axum::http::HeaderName = name
            .parse()
            .unwrap_or_else(|_| panic!("stub header name {name}"));
        let header_value =
            HeaderValue::try_from(value.as_str()).unwrap_or_else(|_| panic!("stub header value"));
        response.headers_mut().append(header_name, header_value);
    }
    response
}

async fn start_stub(
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
) -> (SocketAddr, Arc<StdMutex<Vec<Recorded>>>) {
    start_stub_delayed(status, headers, body, Duration::ZERO).await
}

async fn start_stub_delayed(
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    delay: Duration,
) -> (SocketAddr, Arc<StdMutex<Vec<Recorded>>>) {
    let recorded = Arc::new(StdMutex::new(Vec::new()));
    let stub = Arc::new(Stub {
        recorded: recorded.clone(),
        status,
        headers,
        body,
        delay,
    });
    let app = Router::new().fallback(stub_handler).with_state(stub);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
    let addr = listener.local_addr().expect("stub addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, recorded)
}

// ---- stub Redis (RESP) -----------------------------------------------

#[derive(Clone)]
enum RedisMode {
    Map(Arc<StdMutex<HashMap<String, String>>>),
    Hang,
    // Answers AUTH with an error, like a wrong password.
    RejectAuth,
    // Answers GET with a bulk header claiming 2 MiB, then stalls.
    Oversized,
}

async fn read_command<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Option<Vec<Vec<u8>>> {
    let mut line = String::new();
    if reader.read_line(&mut line).await.ok()? == 0 {
        return None;
    }
    let count: usize = line.trim().trim_start_matches('*').parse().ok()?;
    let mut parts = Vec::new();
    for _ in 0..count {
        let mut len_line = String::new();
        reader.read_line(&mut len_line).await.ok()?;
        let len: i64 = len_line.trim().trim_start_matches('$').parse().ok()?;
        if len < 0 {
            parts.push(Vec::new());
            continue;
        }
        let mut buf = vec![0u8; len as usize + 2];
        reader.read_exact(&mut buf).await.ok()?;
        buf.truncate(len as usize);
        parts.push(buf);
    }
    Some(parts)
}

fn resp_bulk(value: &str) -> Vec<u8> {
    format!("${}\r\n{}\r\n", value.len(), value).into_bytes()
}

type CommandLog = Arc<StdMutex<Vec<Vec<Vec<u8>>>>>;

async fn start_redis(mode: RedisMode) -> SocketAddr {
    start_redis_inner(mode, None).await.0
}

// Like start_redis, but records every parsed command for assertions.
async fn start_redis_logged(mode: RedisMode) -> (SocketAddr, CommandLog) {
    let log: CommandLog = Arc::new(StdMutex::new(Vec::new()));
    let addr = start_redis_inner(mode, Some(log.clone())).await.0;
    (addr, log)
}

async fn start_redis_inner(
    mode: RedisMode,
    log: Option<CommandLog>,
) -> (SocketAddr, Option<CommandLog>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind redis");
    let addr = listener.local_addr().expect("redis addr");
    let task_log = log.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let mode = mode.clone();
            let log = task_log.clone();
            tokio::spawn(async move {
                let (read_half, mut write_half) = stream.into_split();
                let mut reader = BufReader::new(read_half);
                match mode {
                    RedisMode::Hang => {
                        // Swallow every command, answer nothing.
                        loop {
                            if read_command(&mut reader).await.is_none() {
                                break;
                            }
                        }
                    }
                    RedisMode::RejectAuth | RedisMode::Oversized => {
                        while let Some(parts) = read_command(&mut reader).await {
                            if let Some(log) = &log {
                                log.lock().expect("command log").push(parts.clone());
                            }
                            let cmd = parts.first().map(|p| p.to_ascii_uppercase());
                            match (mode.clone(), cmd.as_deref()) {
                                (RedisMode::RejectAuth, Some(b"AUTH")) => {
                                    let _ = write_half
                                        .write_all(b"-WRONGPASS invalid password\r\n")
                                        .await;
                                }
                                (RedisMode::Oversized, Some(b"GET")) => {
                                    // Claim 2 MiB, send a few bytes, then stall:
                                    // an uncapped client blocks allocating/reading.
                                    let _ = write_half.write_all(b"$2097152\r\nabc").await;
                                    loop {
                                        if read_command(&mut reader).await.is_none() {
                                            break;
                                        }
                                    }
                                    break;
                                }
                                _ => {
                                    let _ = write_half.write_all(b"+OK\r\n").await;
                                }
                            }
                        }
                    }
                    RedisMode::Map(map) => {
                        while let Some(parts) = read_command(&mut reader).await {
                            if let Some(log) = &log {
                                log.lock().expect("command log").push(parts.clone());
                            }
                            let cmd = parts.first().map(|p| p.to_ascii_uppercase());
                            let reply: Vec<u8> = match cmd.as_deref() {
                                Some(b"AUTH") => b"+OK\r\n".to_vec(),
                                Some(b"GET") if parts.len() > 1 => {
                                    let key = String::from_utf8_lossy(&parts[1]).into_owned();
                                    match map.lock().expect("redis map").get(&key) {
                                        Some(v) => resp_bulk(v),
                                        None => b"$-1\r\n".to_vec(),
                                    }
                                }
                                _ => b"-ERR unknown command\r\n".to_vec(),
                            };
                            if write_half.write_all(&reply).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
    (addr, log)
}

fn session_map(entries: &[(&str, &str)]) -> Arc<StdMutex<HashMap<String, String>>> {
    Arc::new(StdMutex::new(
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    ))
}

// ---- harness ---------------------------------------------------------

struct Harness {
    server: Server,
    addr: SocketAddr,
    auth: Arc<StdMutex<Vec<Recorded>>>,
    chat: Arc<StdMutex<Vec<Recorded>>>,
    agent: Arc<StdMutex<Vec<Recorded>>>,
    cookbook: Arc<StdMutex<Vec<Recorded>>>,
}

fn uri_for(addr: SocketAddr) -> Uri {
    format!("http://{addr}").parse().expect("upstream uri")
}

async fn harness(redis: SocketAddr, origins: Vec<String>) -> Harness {
    let (auth_addr, auth) = start_stub(
        200,
        vec![("content-type".into(), "application/json".into())],
        br#"{"from":"auth"}"#.to_vec(),
    )
    .await;
    let (chat_addr, chat) = start_stub(
        200,
        vec![("content-type".into(), "application/json".into())],
        br#"{"from":"chat"}"#.to_vec(),
    )
    .await;
    let (agent_addr, agent) = start_stub(
        200,
        vec![("content-type".into(), "application/json".into())],
        br#"{"from":"agent"}"#.to_vec(),
    )
    .await;
    let (cook_addr, cookbook) = start_stub(
        200,
        vec![("content-type".into(), "application/json".into())],
        br#"{"from":"cookbook"}"#.to_vec(),
    )
    .await;
    let cfg = GatewayConfig {
        jwt_secret: Secret::new(JWT_SECRET),
        redis: RedisTarget {
            host: "127.0.0.1".into(),
            port: redis.port(),
            password: Some(Secret::new(REDIS_PASSWORD)),
        },
        service_key: Secret::new(SERVICE_KEY),
        upstreams: Upstreams {
            auth: uri_for(auth_addr),
            chat: uri_for(chat_addr),
            agent: uri_for(agent_addr),
            cookbook: uri_for(cook_addr),
        },
        allowed_origins: origins,
    };
    let gateway = Gateway::new();
    gateway.configure(cfg);
    let server = serve_gateway(gateway.clone(), 0)
        .await
        .expect("serve gateway");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));
    Harness {
        server,
        addr,
        auth,
        chat,
        agent,
        cookbook,
    }
}

async fn default_harness() -> (Harness, SocketAddr) {
    let redis = start_redis(RedisMode::Map(session_map(&[(
        "session:sid-1",
        r#"{"userId":"user-1"}"#,
    )])))
    .await;
    let h = harness(
        redis,
        vec![
            "http://localhost:5173".into(),
            "http://localhost:4321".into(),
        ],
    )
    .await;
    (h, redis)
}

fn last(recorded: &Arc<StdMutex<Vec<Recorded>>>) -> Recorded {
    recorded
        .lock()
        .expect("record lock")
        .last()
        .expect("a recorded request")
        .clone()
}

fn count(recorded: &Arc<StdMutex<Vec<Recorded>>>) -> usize {
    recorded.lock().expect("record lock").len()
}

async fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    port
}

// ---- tests -----------------------------------------------------------

#[tokio::test]
async fn api_ok_with_exact_etag_and_cors() {
    let (h, _redis) = default_harness().await;
    let resp = call(h.addr, "GET", "/api", &[], &[]).await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), BODY_API);
    assert_eq!(
        resp.get("content-type"),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(resp.get("etag"), Some(ETAG_API));
    assert_eq!(expected_etag(BODY_API.as_bytes()), ETAG_API);
    assert_eq!(resp.get("vary"), Some("Origin"));
    assert_eq!(resp.get("access-control-allow-credentials"), Some("true"));
    assert!(
        !resp.has("access-control-allow-origin"),
        "no Origin sent, no ACAO"
    );
    h.server.shutdown().await;
}

#[tokio::test]
async fn unknown_signed_out_is_401() {
    let (h, _redis) = default_harness().await;
    let resp = call(h.addr, "GET", "/nope", &[], &[]).await;
    assert_eq!(resp.status, 401);
    assert_eq!(resp.text(), BODY_401);
    assert_eq!(
        resp.get("content-type"),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(
        resp.get("etag"),
        Some(expected_etag(BODY_401.as_bytes()).as_str())
    );
    assert_eq!(resp.get("vary"), Some("Origin"));
    assert_eq!(resp.get("access-control-allow-credentials"), Some("true"));
    h.server.shutdown().await;
}

#[tokio::test]
async fn public_routes_forward_without_cookie() {
    let (h, _redis) = default_harness().await;
    // POST /auth/google
    let resp = call(
        h.addr,
        "POST",
        "/auth/google",
        &[("content-type", "application/json")],
        b"{}",
    )
    .await;
    assert_eq!(resp.status, 200);
    let rec = last(&h.auth);
    assert_eq!(rec.method, "POST");
    assert_eq!(rec.target, "/google");
    assert!(
        !rec.has("x-user-id"),
        "public route sets no caller identity"
    );
    assert_eq!(rec.header("x-nexus-service-key"), Some(SERVICE_KEY));
    // POST /auth/logout
    let resp = call(h.addr, "POST", "/auth/logout", &[], b"").await;
    assert_eq!(resp.status, 200);
    assert_eq!(last(&h.auth).target, "/logout");
    // The four service /api probes.
    for (path, recorded) in [
        ("/auth/api", &h.auth),
        ("/chat/api", &h.chat),
        ("/agent/api", &h.agent),
        ("/cookbook/api", &h.cookbook),
    ] {
        let resp = call(h.addr, "GET", path, &[], &[]).await;
        assert_eq!(resp.status, 200, "{path}");
        let rec = last(recorded);
        assert_eq!(rec.target, "/api", "{path} prefix stripped");
        assert!(!rec.has("x-user-id"), "{path}");
        assert_eq!(
            rec.header("x-nexus-service-key"),
            Some(SERVICE_KEY),
            "{path}"
        );
    }
    h.server.shutdown().await;
}

#[tokio::test]
async fn valid_session_forwarded_with_identity_and_clean_headers() {
    let (h, _redis) = default_harness().await;
    let tok = valid_token();
    let cookie_hdr = cookie(&tok);
    let resp = call(
        h.addr,
        "GET",
        "/chat/conversations?x=1",
        &[
            ("cookie", cookie_hdr.as_str()),
            ("x-user-id", "evil-user"),
            ("x-from-agent", "1"),
            ("x-role", "admin"),
            ("x-nexus-service-key", "evil-key"),
            ("expect", "100-continue"),
        ],
        &[],
    )
    .await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), r#"{"from":"chat"}"#);
    let rec = last(&h.chat);
    assert_eq!(rec.target, "/conversations?x=1");
    assert_eq!(rec.header("x-user-id"), Some("user-1"));
    assert_eq!(rec.header("x-nexus-service-key"), Some(SERVICE_KEY));
    for forbidden in ["x-from-agent", "x-role", "expect"] {
        assert!(!rec.has(forbidden), "forged {forbidden} reached upstream");
    }
    h.server.shutdown().await;
}

#[tokio::test]
async fn prefix_stripping_edge_paths() {
    let (h, _redis) = default_harness().await;
    let tok = valid_token();
    let ck = cookie(&tok);
    for (target, _want) in [
        ("/auth", "/"),
        ("/auth/", "/"),
        ("/auth?x=1", "/?x=1"),
        ("/chat", "/"),
    ] {
        let resp = call(h.addr, "GET", target, &[("cookie", ck.as_str())], &[]).await;
        assert_eq!(resp.status, 200, "{target}");
    }
    // auth recorded the three auth ones in order
    let recs = h.auth.lock().expect("lock").clone();
    assert_eq!(recs[0].target, "/");
    assert_eq!(recs[1].target, "/");
    assert_eq!(recs[2].target, "/?x=1");
    assert_eq!(last(&h.chat).target, "/");
    h.server.shutdown().await;
}

#[tokio::test]
async fn auth_failures_are_401() {
    let (h, _redis) = default_harness().await;
    let now = now_secs();
    let cases: Vec<(String, String)> = vec![
        (
            "bad-signature".into(),
            sign(
                "wrong-secret",
                r#"{"alg":"HS256","typ":"JWT"}"#,
                r#"{"userId":"user-1","sid":"sid-1"}"#,
            ),
        ),
        (
            "alg-none".into(),
            format!(
                "{}.{}.",
                b64url(br#"{"alg":"none","typ":"JWT"}"#),
                b64url(br#"{"userId":"user-1","sid":"sid-1"}"#)
            ),
        ),
        (
            "missing-sid".into(),
            token(serde_json::json!({"userId": "user-1"})),
        ),
        (
            "missing-userid".into(),
            token(serde_json::json!({"sid": "sid-1"})),
        ),
        (
            "empty-userid".into(),
            token(serde_json::json!({"userId": "", "sid": "sid-1"})),
        ),
        (
            "zero-userid".into(),
            token(serde_json::json!({"userId": 0, "sid": "sid-1"})),
        ),
        (
            "expired".into(),
            token(serde_json::json!({"userId": "user-1", "sid": "sid-1", "exp": now - 10})),
        ),
        (
            "future-nbf".into(),
            token(serde_json::json!({"userId": "user-1", "sid": "sid-1", "nbf": now + 3600})),
        ),
        (
            "redis-miss".into(),
            token(serde_json::json!({"userId": "user-1", "sid": "no-such"})),
        ),
        ("garbage".into(), "not-a-token".into()),
    ];
    for (name, tok) in &cases {
        let ck = cookie(tok);
        let resp = call(
            h.addr,
            "GET",
            "/chat/conversations",
            &[("cookie", ck.as_str())],
            &[],
        )
        .await;
        assert_eq!(resp.status, 401, "{name}");
        assert_eq!(resp.text(), BODY_401, "{name}");
    }
    // Redis record belongs to someone else.
    let other = token(serde_json::json!({"userId": "someone-else", "sid": "sid-1"}));
    let ck = cookie(&other);
    let resp = call(
        h.addr,
        "GET",
        "/chat/conversations",
        &[("cookie", ck.as_str())],
        &[],
    )
    .await;
    assert_eq!(resp.status, 401, "redis userId mismatch");
    h.server.shutdown().await;
}

#[tokio::test]
async fn hs512_token_is_401() {
    use sha2::Sha512;
    let (h, _redis) = default_harness().await;
    let input = format!(
        "{}.{}",
        b64url(br#"{"alg":"HS512","typ":"JWT"}"#),
        b64url(br#"{"userId":"user-1","sid":"sid-1"}"#)
    );
    let mut mac = Hmac::<Sha512>::new_from_slice(JWT_SECRET.as_bytes()).expect("hmac");
    mac.update(input.as_bytes());
    let tok = format!("{input}.{}", b64url(&mac.finalize().into_bytes()));
    let ck = cookie(&tok);
    let resp = call(
        h.addr,
        "GET",
        "/chat/conversations",
        &[("cookie", ck.as_str())],
        &[],
    )
    .await;
    assert_eq!(resp.status, 401);
    h.server.shutdown().await;
}

#[tokio::test]
async fn redis_down_is_503_within_4s() {
    let redis_port = closed_port().await;
    let redis = SocketAddr::from(([127, 0, 0, 1], redis_port));
    let h = harness(redis, vec!["http://localhost:5173".into()]).await;
    let ck = cookie(&valid_token());
    let start = Instant::now();
    let resp = call(
        h.addr,
        "GET",
        "/chat/conversations",
        &[("cookie", ck.as_str())],
        &[],
    )
    .await;
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "took {:?}",
        start.elapsed()
    );
    assert_eq!(resp.status, 503);
    assert_eq!(resp.text(), BODY_503_SESSION);
    assert_eq!(
        resp.get("etag"),
        Some(expected_etag(BODY_503_SESSION.as_bytes()).as_str())
    );
    h.server.shutdown().await;
}

#[tokio::test]
async fn redis_hang_is_503_within_4s() {
    let redis = start_redis(RedisMode::Hang).await;
    let h = harness(redis, vec!["http://localhost:5173".into()]).await;
    let ck = cookie(&valid_token());
    let start = Instant::now();
    let resp = call(
        h.addr,
        "GET",
        "/chat/conversations",
        &[("cookie", ck.as_str())],
        &[],
    )
    .await;
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "took {:?}",
        start.elapsed()
    );
    assert_eq!(resp.status, 503);
    assert_eq!(resp.text(), BODY_503_SESSION);
    h.server.shutdown().await;
}

#[tokio::test]
async fn redis_bad_json_is_503() {
    let redis = start_redis(RedisMode::Map(session_map(&[(
        "session:sid-1",
        "<not-json>",
    )])))
    .await;
    let h = harness(redis, vec!["http://localhost:5173".into()]).await;
    let ck = cookie(&valid_token());
    let resp = call(
        h.addr,
        "GET",
        "/chat/conversations",
        &[("cookie", ck.as_str())],
        &[],
    )
    .await;
    assert_eq!(resp.status, 503);
    assert_eq!(resp.text(), BODY_503_SESSION);
    h.server.shutdown().await;
}

#[tokio::test]
async fn cors_allowed_unknown_and_absent_origins() {
    let (h, _redis) = default_harness().await;
    // Allowed origin echoed.
    let resp = call(
        h.addr,
        "GET",
        "/api",
        &[("origin", "http://localhost:4321")],
        &[],
    )
    .await;
    assert_eq!(resp.status, 200);
    assert_eq!(
        resp.get("access-control-allow-origin"),
        Some("http://localhost:4321")
    );
    assert_eq!(resp.get("access-control-allow-credentials"), Some("true"));
    assert_eq!(resp.get("vary"), Some("Origin"));
    // Disallowed origin: cors 2.8 calls next() applying NO headers at
    // all (verified against RC3's cors package) — no ACAO, no
    // credentials, no Vary from the gateway — and the request proceeds.
    let resp = call(
        h.addr,
        "GET",
        "/api",
        &[("origin", "http://evil.example")],
        &[],
    )
    .await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), BODY_API);
    assert!(!resp.has("access-control-allow-origin"));
    assert!(!resp.has("access-control-allow-credentials"));
    assert!(!resp.has("vary"));
    // An empty Origin value counts as no Origin (JS `!origin`).
    let resp = call(h.addr, "GET", "/api", &[("origin", "")], &[]).await;
    assert_eq!(resp.status, 200);
    assert!(!resp.has("access-control-allow-origin"));
    assert_eq!(resp.get("access-control-allow-credentials"), Some("true"));
    assert_eq!(resp.get("vary"), Some("Origin"));
    // No origin at all.
    let resp = call(h.addr, "GET", "/api", &[], &[]).await;
    assert!(!resp.has("access-control-allow-origin"));
    assert_eq!(resp.get("vary"), Some("Origin"));
    assert_eq!(resp.get("access-control-allow-credentials"), Some("true"));
    h.server.shutdown().await;
}

#[tokio::test]
async fn cors_preflight_exact() {
    let (h, _redis) = default_harness().await;
    let resp = call(
        h.addr,
        "OPTIONS",
        "/chat/conversations",
        &[
            ("origin", "http://localhost:4321"),
            ("access-control-request-method", "POST"),
            ("access-control-request-headers", "content-type"),
        ],
        &[],
    )
    .await;
    assert_eq!(resp.status, 204);
    assert_eq!(
        resp.get("access-control-allow-origin"),
        Some("http://localhost:4321")
    );
    assert_eq!(resp.get("access-control-allow-credentials"), Some("true"));
    assert_eq!(
        resp.get("access-control-allow-methods"),
        Some("GET,HEAD,PUT,PATCH,POST,DELETE")
    );
    assert_eq!(
        resp.get("access-control-allow-headers"),
        Some("content-type")
    );
    assert_eq!(
        resp.get("vary"),
        Some("Origin, Access-Control-Request-Headers")
    );
    // RC3/Node sends `Content-Length: 0` here; hyper strips CL on 204
    // by design (RFC 7230), and recorded case 004 does not pin CL.
    assert!(resp.get("content-length").is_none_or(|v| v == "0"));
    assert!(resp.body.is_empty());
    assert_eq!(count(&h.chat), 0, "preflight never reaches the proxy");
    // Unknown path preflights too.
    let resp = call(
        h.addr,
        "OPTIONS",
        "/nope?x=1",
        &[
            ("origin", "http://localhost:5173"),
            ("access-control-request-method", "GET"),
        ],
        &[],
    )
    .await;
    assert_eq!(resp.status, 204);
    assert!(!resp.has("access-control-allow-headers"));
    h.server.shutdown().await;
}

#[tokio::test]
async fn cors_preflight_disallowed_origin_bare_204() {
    let (h, _redis) = default_harness().await;
    // Controller ruling (deviation): RC3's cors calls next() here and the
    // request reached the proxy unauthenticated; the Rust gateway answers
    // a bare 204 with no CORS headers and forwards nothing.
    let resp = call(
        h.addr,
        "OPTIONS",
        "/chat/conversations",
        &[
            ("origin", "http://evil.example"),
            ("access-control-request-method", "POST"),
            ("access-control-request-headers", "content-type"),
        ],
        &[],
    )
    .await;
    assert_eq!(resp.status, 204);
    assert!(resp.body.is_empty());
    for name in [
        "access-control-allow-origin",
        "access-control-allow-credentials",
        "access-control-allow-methods",
        "access-control-allow-headers",
        "vary",
    ] {
        assert!(!resp.has(name), "disallowed preflight sent {name}");
    }
    assert_eq!(count(&h.chat), 0, "nothing was forwarded upstream");
    h.server.shutdown().await;
}

#[tokio::test]
async fn non_numeric_exp_nbf_rejected() {
    let (h, _redis) = default_harness().await;
    let now = now_secs();
    let cases: Vec<(String, serde_json::Value)> = vec![
        (
            "exp-string".into(),
            serde_json::json!({"userId": "user-1", "sid": "sid-1", "exp": "0"}),
        ),
        (
            "exp-null".into(),
            serde_json::json!({"userId": "user-1", "sid": "sid-1", "exp": null}),
        ),
        (
            "nbf-string".into(),
            serde_json::json!({"userId": "user-1", "sid": "sid-1", "nbf": "0"}),
        ),
        (
            "nbf-true".into(),
            serde_json::json!({"userId": "user-1", "sid": "sid-1", "nbf": true}),
        ),
        (
            "exp-past".into(),
            serde_json::json!({"userId": "user-1", "sid": "sid-1", "exp": now - 10}),
        ),
        (
            "nbf-future".into(),
            serde_json::json!({"userId": "user-1", "sid": "sid-1", "nbf": now + 3600}),
        ),
    ];
    for (name, payload) in &cases {
        let ck = cookie(&token(payload.clone()));
        let resp = call(
            h.addr,
            "GET",
            "/chat/conversations",
            &[("cookie", ck.as_str())],
            &[],
        )
        .await;
        assert_eq!(resp.status, 401, "{name}");
        assert_eq!(resp.text(), BODY_401, "{name}");
    }
    // A numeric exp comfortably in the future is accepted.
    let tok = token(serde_json::json!({"userId": "user-1", "sid": "sid-1", "exp": now + 60}));
    let ck = cookie(&tok);
    let resp = call(
        h.addr,
        "GET",
        "/chat/conversations",
        &[("cookie", ck.as_str())],
        &[],
    )
    .await;
    assert_eq!(resp.status, 200, "exp = now + 60 accepted");
    h.server.shutdown().await;
}

#[tokio::test]
async fn signed_out_lookalike_paths_401() {
    let (h, _redis) = default_harness().await;
    for path in ["/Auth/api", "/auth/%61pi", "//auth/api", "/auth/api/"] {
        let resp = call(h.addr, "GET", path, &[], &[]).await;
        assert_eq!(resp.status, 401, "{path}");
        assert_eq!(resp.text(), BODY_401, "{path}");
    }
    assert_eq!(count(&h.auth), 0, "nothing reached the auth upstream");
    assert_eq!(count(&h.chat), 0);
    assert_eq!(count(&h.agent), 0);
    assert_eq!(count(&h.cookbook), 0);
    h.server.shutdown().await;
}

#[tokio::test]
async fn chunked_request_body_forwarded() {
    let (h, _redis) = default_harness().await;
    let ck = cookie(&valid_token());
    let resp = call_chunked(
        h.addr,
        "POST",
        "/chat/echo",
        &[("cookie", ck.as_str())],
        &[b"hel", b"lo"],
    )
    .await;
    assert_eq!(resp.status, 200);
    let rec = last(&h.chat);
    assert_eq!(rec.body, b"hello".to_vec(), "chunked body dechunked intact");
    h.server.shutdown().await;
}

#[tokio::test]
async fn sid_with_crlf_is_one_redis_command() {
    let (redis, log) = start_redis_logged(RedisMode::Map(session_map(&[]))).await;
    let h = harness(redis, vec!["http://localhost:5173".into()]).await;
    let sid = "a\r\nGET session:victim";
    let tok = token(serde_json::json!({"userId": "user-1", "sid": sid}));
    let ck = cookie(&tok);
    let resp = call(
        h.addr,
        "GET",
        "/chat/conversations",
        &[("cookie", ck.as_str())],
        &[],
    )
    .await;
    assert_eq!(resp.status, 401, "record for that sid does not exist");
    let commands = log.lock().expect("command log").clone();
    let gets: Vec<&Vec<Vec<u8>>> = commands
        .iter()
        .filter(|parts| parts.first().is_some_and(|p| p == b"GET"))
        .collect();
    assert_eq!(gets.len(), 1, "exactly one GET reached Redis: {commands:?}");
    assert_eq!(gets[0].len(), 2, "single argument, no injected command");
    let want = format!("session:{sid}");
    assert_eq!(gets[0][1].as_slice(), want.as_bytes());
    h.server.shutdown().await;
}

#[tokio::test]
async fn redis_auth_rejected_is_503() {
    let redis = start_redis(RedisMode::RejectAuth).await;
    let h = harness(redis, vec!["http://localhost:5173".into()]).await;
    let ck = cookie(&valid_token());
    let resp = call(
        h.addr,
        "GET",
        "/chat/conversations",
        &[("cookie", ck.as_str())],
        &[],
    )
    .await;
    assert_eq!(resp.status, 503);
    assert_eq!(resp.text(), BODY_503_SESSION);
    h.server.shutdown().await;
}

#[tokio::test]
async fn redis_oversized_bulk_is_503_quickly() {
    let redis = start_redis(RedisMode::Oversized).await;
    let h = harness(redis, vec!["http://localhost:5173".into()]).await;
    let ck = cookie(&valid_token());
    let start = Instant::now();
    let resp = call(
        h.addr,
        "GET",
        "/chat/conversations",
        &[("cookie", ck.as_str())],
        &[],
    )
    .await;
    assert_eq!(resp.status, 503);
    assert_eq!(resp.text(), BODY_503_SESSION);
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "oversized bulk rejected without reading it, took {:?}",
        start.elapsed()
    );
    h.server.shutdown().await;
}

#[tokio::test]
async fn configure_refuses_empty_secrets() {
    let redis = start_redis(RedisMode::Map(session_map(&[(
        "session:sid-1",
        r#"{"userId":"user-1"}"#,
    )])))
    .await;
    let (auth_addr, _a) = start_stub(200, vec![], b"a".to_vec()).await;
    let (chat_addr, _c) = start_stub(200, vec![], b"c".to_vec()).await;
    let (agent_addr, _g) = start_stub(200, vec![], b"g".to_vec()).await;
    let (cook_addr, _k) = start_stub(200, vec![], b"k".to_vec()).await;
    let make_cfg = |jwt: &str, key: &str| GatewayConfig {
        jwt_secret: Secret::new(jwt),
        redis: RedisTarget {
            host: "127.0.0.1".into(),
            port: redis.port(),
            password: None,
        },
        service_key: Secret::new(key),
        upstreams: Upstreams {
            auth: uri_for(auth_addr),
            chat: uri_for(chat_addr),
            agent: uri_for(agent_addr),
            cookbook: uri_for(cook_addr),
        },
        allowed_origins: vec!["http://localhost:5173".into()],
    };
    let gateway = Gateway::new();
    // Empty JWT secret: refused, gateway stays unconfigured.
    gateway.configure(make_cfg("", SERVICE_KEY));
    assert!(!gateway.is_configured(), "empty jwt_secret refused");
    // Empty service key: refused too.
    gateway.configure(make_cfg(JWT_SECRET, ""));
    assert!(!gateway.is_configured(), "empty service_key refused");
    // A valid config installs.
    gateway.configure(make_cfg(JWT_SECRET, SERVICE_KEY));
    assert!(gateway.is_configured());
    let server = serve_gateway(gateway.clone(), 0).await.expect("serve");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));
    let resp = call(addr, "GET", "/chat/x", &[], &[]).await;
    assert_eq!(resp.status, 401, "valid config: session check runs");
    // A later empty-secret configure is a no-op: previous config retained.
    gateway.configure(make_cfg("", ""));
    assert!(gateway.is_configured(), "previous valid config retained");
    let resp = call(addr, "GET", "/chat/x", &[], &[]).await;
    assert_eq!(
        resp.status, 401,
        "still the previous config, not unconfigured"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn upstream_response_passes_through() {
    let redis = start_redis(RedisMode::Map(session_map(&[(
        "session:sid-1",
        r#"{"userId":"user-1"}"#,
    )])))
    .await;
    let (chat_addr, _chat) = start_stub(
        201,
        vec![
            ("content-type".into(), "application/vnd.test".into()),
            ("x-custom".into(), "yes".into()),
            ("set-cookie".into(), "a=1; Path=/".into()),
            ("set-cookie".into(), "b=2; Path=/".into()),
        ],
        b"plan-body".to_vec(),
    )
    .await;
    let (auth_addr, _a) = start_stub(200, vec![], b"a".to_vec()).await;
    let (agent_addr, _ag) = start_stub(200, vec![], b"g".to_vec()).await;
    let (cook_addr, _c) = start_stub(200, vec![], b"c".to_vec()).await;
    let cfg = GatewayConfig {
        jwt_secret: Secret::new(JWT_SECRET),
        redis: RedisTarget {
            host: "127.0.0.1".into(),
            port: redis.port(),
            password: None,
        },
        service_key: Secret::new(SERVICE_KEY),
        upstreams: Upstreams {
            auth: uri_for(auth_addr),
            chat: uri_for(chat_addr),
            agent: uri_for(agent_addr),
            cookbook: uri_for(cook_addr),
        },
        allowed_origins: vec!["http://localhost:5173".into()],
    };
    let gateway = Gateway::new();
    gateway.configure(cfg);
    let server = serve_gateway(gateway, 0).await.expect("serve");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));
    let ck = cookie(&valid_token());
    let resp = call(addr, "GET", "/chat/thing", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 201);
    assert_eq!(resp.text(), "plan-body");
    assert_eq!(resp.get("content-type"), Some("application/vnd.test"));
    assert_eq!(resp.get("x-custom"), Some("yes"));
    assert_eq!(resp.all("set-cookie"), vec!["a=1; Path=/", "b=2; Path=/"]);
    assert_eq!(resp.get("vary"), Some("Origin"), "upstream sent no Vary");
    server.shutdown().await;
}

#[tokio::test]
async fn upstream_bare_content_type_gets_express_charset() {
    // Regression (RC3 replay): Express 5 `res.set` expands Content-Type
    // via mime.contentType, so the cookbook's bare `application/json`
    // reaches clients as `application/json; charset=utf-8` through RC3.
    // A content type that already carries a charset passes unchanged.
    for (upstream_type, want) in [
        ("application/json", "application/json; charset=utf-8"),
        ("text/plain", "text/plain; charset=utf-8"),
        (
            "application/json; charset=latin1",
            "application/json; charset=latin1",
        ),
    ] {
        let redis = start_redis(RedisMode::Map(session_map(&[(
            "session:sid-1",
            r#"{"userId":"user-1"}"#,
        )])))
        .await;
        let (chat_addr, _chat) = start_stub(
            200,
            vec![("content-type".into(), upstream_type.into())],
            b"x".to_vec(),
        )
        .await;
        let (auth_addr, _a) = start_stub(200, vec![], b"a".to_vec()).await;
        let (agent_addr, _ag) = start_stub(200, vec![], b"g".to_vec()).await;
        let (cook_addr, _c) = start_stub(200, vec![], b"c".to_vec()).await;
        let cfg = GatewayConfig {
            jwt_secret: Secret::new(JWT_SECRET),
            redis: RedisTarget {
                host: "127.0.0.1".into(),
                port: redis.port(),
                password: None,
            },
            service_key: Secret::new(SERVICE_KEY),
            upstreams: Upstreams {
                auth: uri_for(auth_addr),
                chat: uri_for(chat_addr),
                agent: uri_for(agent_addr),
                cookbook: uri_for(cook_addr),
            },
            allowed_origins: vec!["http://localhost:5173".into()],
        };
        let gateway = Gateway::new();
        gateway.configure(cfg);
        let server = serve_gateway(gateway, 0).await.expect("serve");
        let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));
        let ck = cookie(&valid_token());
        let resp = call(addr, "GET", "/chat/thing", &[("cookie", ck.as_str())], &[]).await;
        assert_eq!(resp.status, 200);
        assert_eq!(
            resp.get("content-type"),
            Some(want),
            "upstream {upstream_type}"
        );
        server.shutdown().await;
    }
}

#[tokio::test]
async fn upstream_vary_replaces_gateway_vary() {
    let redis = start_redis(RedisMode::Map(session_map(&[(
        "session:sid-1",
        r#"{"userId":"user-1"}"#,
    )])))
    .await;
    let (chat_addr, _chat) = start_stub(
        200,
        vec![("vary".into(), "Accept-Encoding".into())],
        b"x".to_vec(),
    )
    .await;
    let (auth_addr, _a) = start_stub(200, vec![], b"a".to_vec()).await;
    let (agent_addr, _ag) = start_stub(200, vec![], b"g".to_vec()).await;
    let (cook_addr, _c) = start_stub(200, vec![], b"c".to_vec()).await;
    let cfg = GatewayConfig {
        jwt_secret: Secret::new(JWT_SECRET),
        redis: RedisTarget {
            host: "127.0.0.1".into(),
            port: redis.port(),
            password: None,
        },
        service_key: Secret::new(SERVICE_KEY),
        upstreams: Upstreams {
            auth: uri_for(auth_addr),
            chat: uri_for(chat_addr),
            agent: uri_for(agent_addr),
            cookbook: uri_for(cook_addr),
        },
        allowed_origins: vec!["http://localhost:5173".into()],
    };
    let gateway = Gateway::new();
    gateway.configure(cfg);
    let server = serve_gateway(gateway, 0).await.expect("serve");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));
    let ck = cookie(&valid_token());
    let resp = call(addr, "GET", "/chat/thing", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.get("vary"), Some("Accept-Encoding"));
    server.shutdown().await;
}

#[tokio::test]
async fn ten_mb_body_streams_intact() {
    use sha2::Digest as _;
    let (h, _redis) = default_harness().await;
    let mut payload = vec![0u8; 10 * 1024 * 1024];
    for (i, b) in payload.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    let want = sha2::Sha256::digest(&payload);
    let ck = cookie(&valid_token());
    let resp = call(
        h.addr,
        "POST",
        "/chat/echo",
        &[
            ("cookie", ck.as_str()),
            ("content-type", "application/octet-stream"),
        ],
        &payload,
    )
    .await;
    assert_eq!(resp.status, 200);
    let rec = last(&h.chat);
    assert_eq!(rec.body.len(), 10 * 1024 * 1024);
    assert_eq!(sha2::Sha256::digest(&rec.body), want);
    h.server.shutdown().await;
}

#[tokio::test]
async fn not_found_page_exact_bytes() {
    let (h, _redis) = default_harness().await;
    let ck = cookie(&valid_token());
    let resp = call(h.addr, "GET", "/nope", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 404);
    assert_eq!(
        resp.text(),
        format!("{PAGE_404_HEAD}Cannot GET /nope{PAGE_404_TAIL}")
    );
    assert_eq!(resp.get("content-type"), Some("text/html; charset=utf-8"));
    assert_eq!(
        resp.get("content-security-policy"),
        Some("default-src 'none'")
    );
    assert_eq!(resp.get("x-content-type-options"), Some("nosniff"));
    assert!(!resp.has("etag"));
    assert_eq!(resp.get("vary"), Some("Origin"));
    // POST /api falls through to the 404 page once signed in.
    let resp = call(h.addr, "POST", "/api", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 404);
    assert_eq!(
        resp.text(),
        format!("{PAGE_404_HEAD}Cannot POST /api{PAGE_404_TAIL}")
    );
    h.server.shutdown().await;
}

#[tokio::test]
async fn authx_is_not_proxied() {
    let (h, _redis) = default_harness().await;
    let ck = cookie(&valid_token());
    let resp = call(h.addr, "GET", "/authx", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 404);
    assert_eq!(
        resp.text(),
        format!("{PAGE_404_HEAD}Cannot GET /authx{PAGE_404_TAIL}")
    );
    assert_eq!(count(&h.auth), 0);
    h.server.shutdown().await;
}

#[tokio::test]
async fn trailing_slash_public_lookalike_is_401() {
    let (h, _redis) = default_harness().await;
    let resp = call(h.addr, "GET", "/auth/api/", &[], &[]).await;
    assert_eq!(resp.status, 401);
    assert_eq!(resp.text(), BODY_401);
    // Signed in, Express non-strict routing answers /api/ and /api alike.
    let ck = cookie(&valid_token());
    let resp = call(h.addr, "GET", "/api/", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), BODY_API);
    let resp = call(h.addr, "GET", "/api/", &[], &[]).await;
    assert_eq!(resp.status, 401, "GET /api/ is not in the exact public set");
    // HEAD /api needs a session (public set is exact), then routes.
    let resp = call(h.addr, "HEAD", "/api", &[], &[]).await;
    assert_eq!(resp.status, 401);
    let resp = call(h.addr, "HEAD", "/api", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 200);
    assert!(resp.body.is_empty());
    assert_eq!(resp.get("etag"), Some(ETAG_API));
    h.server.shutdown().await;
}

#[tokio::test]
async fn numeric_userid_and_sid_match_string_forms() {
    let redis = start_redis(RedisMode::Map(session_map(&[
        ("session:sid-1", r#"{"userId":"42"}"#),
        ("session:777", r#"{"userId":"user-1"}"#),
    ])))
    .await;
    let h = harness(redis, vec!["http://localhost:5173".into()]).await;
    // Numeric userId in token, string in Redis.
    let tok = token(serde_json::json!({"userId": 42, "sid": "sid-1"}));
    let ck = cookie(&tok);
    let resp = call(h.addr, "GET", "/chat/x", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 200);
    assert_eq!(last(&h.chat).header("x-user-id"), Some("42"));
    // Numeric sid: Redis key is its JS string form.
    let tok = token(serde_json::json!({"userId": "user-1", "sid": 777}));
    let ck = cookie(&tok);
    let resp = call(h.addr, "GET", "/chat/x", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 200);
    h.server.shutdown().await;
}

#[tokio::test]
async fn cookie_first_occurrence_and_quotes() {
    let (h, _redis) = default_harness().await;
    let tok = valid_token();
    // Quoted value.
    let ck = format!(r#"other=1; sessionId="{tok}""#);
    let resp = call(h.addr, "GET", "/chat/x", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 200, "quoted sessionId accepted");
    // First occurrence wins: forged first -> 401.
    let ck = format!("sessionId=forged; sessionId={tok}");
    let resp = call(h.addr, "GET", "/chat/x", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 401, "first sessionId wins");
    // A cookie named differently does not count.
    let ck = format!("notsessionId={tok}");
    let resp = call(h.addr, "GET", "/chat/x", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 401);
    h.server.shutdown().await;
}

#[tokio::test]
async fn unconfigured_gateway_answers_api_and_503() {
    let gateway = Gateway::new();
    assert!(!gateway.is_configured());
    let server = serve_gateway(gateway.clone(), 0).await.expect("serve");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));
    let resp = call(addr, "GET", "/api", &[], &[]).await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), BODY_API);
    let resp = call(addr, "GET", "/api/", &[], &[]).await;
    assert_eq!(resp.status, 200);
    let resp = call(addr, "HEAD", "/api", &[], &[]).await;
    assert_eq!(resp.status, 200);
    for (method, path) in [
        ("GET", "/nope"),
        ("POST", "/auth/google"),
        ("GET", "/chat/x"),
    ] {
        let resp = call(addr, method, path, &[], &[]).await;
        assert_eq!(resp.status, 503, "{method} {path}");
        assert_eq!(resp.text(), BODY_503_DEFAULT, "{method} {path}");
        assert_eq!(
            resp.get("content-type"),
            Some("application/json; charset=utf-8")
        );
    }
    // Preflight still answers.
    let resp = call(
        addr,
        "OPTIONS",
        "/chat/x",
        &[
            ("origin", "http://localhost:5173"),
            ("access-control-request-method", "GET"),
        ],
        &[],
    )
    .await;
    assert_eq!(resp.status, 204);
    assert_eq!(
        resp.get("access-control-allow-origin"),
        Some("http://localhost:5173")
    );
    // Configuring later flips behaviour atomically.
    let redis = start_redis(RedisMode::Map(session_map(&[]))).await;
    let (auth_addr, _a) = start_stub(200, vec![], b"a".to_vec()).await;
    let (chat_addr, _c) = start_stub(200, vec![], b"c".to_vec()).await;
    let (agent_addr, _g) = start_stub(200, vec![], b"g".to_vec()).await;
    let (cook_addr, _k) = start_stub(200, vec![], b"k".to_vec()).await;
    gateway.configure(GatewayConfig {
        jwt_secret: Secret::new(JWT_SECRET),
        redis: RedisTarget {
            host: "127.0.0.1".into(),
            port: redis.port(),
            password: None,
        },
        service_key: Secret::new(SERVICE_KEY),
        upstreams: Upstreams {
            auth: uri_for(auth_addr),
            chat: uri_for(chat_addr),
            agent: uri_for(agent_addr),
            cookbook: uri_for(cook_addr),
        },
        allowed_origins: vec!["http://localhost:5173".into()],
    });
    assert!(gateway.is_configured());
    let resp = call(addr, "GET", "/chat/x", &[], &[]).await;
    assert_eq!(resp.status, 401, "now configured: session check runs");
    server.shutdown().await;
}

#[tokio::test]
async fn upstream_refused_is_503_json() {
    let redis = start_redis(RedisMode::Map(session_map(&[(
        "session:sid-1",
        r#"{"userId":"user-1"}"#,
    )])))
    .await;
    let dead = closed_port().await;
    let (auth_addr, _a) = start_stub(200, vec![], b"a".to_vec()).await;
    let (agent_addr, _g) = start_stub(200, vec![], b"g".to_vec()).await;
    let (cook_addr, _k) = start_stub(200, vec![], b"k".to_vec()).await;
    let cfg = GatewayConfig {
        jwt_secret: Secret::new(JWT_SECRET),
        redis: RedisTarget {
            host: "127.0.0.1".into(),
            port: redis.port(),
            password: None,
        },
        service_key: Secret::new(SERVICE_KEY),
        upstreams: Upstreams {
            auth: uri_for(auth_addr),
            chat: uri_for(SocketAddr::from(([127, 0, 0, 1], dead))),
            agent: uri_for(agent_addr),
            cookbook: uri_for(cook_addr),
        },
        allowed_origins: vec!["http://localhost:5173".into()],
    };
    let gateway = Gateway::new();
    gateway.configure(cfg);
    let server = serve_gateway(gateway, 0).await.expect("serve");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));
    let ck = cookie(&valid_token());
    let resp = call(addr, "GET", "/chat/x", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 503);
    assert_eq!(resp.text(), BODY_503_DEFAULT);
    assert_eq!(
        resp.get("etag"),
        Some(expected_etag(BODY_503_DEFAULT.as_bytes()).as_str())
    );
    server.shutdown().await;
}

#[tokio::test]
async fn upstream_reset_is_504() {
    let redis = start_redis(RedisMode::Map(session_map(&[(
        "session:sid-1",
        r#"{"userId":"user-1"}"#,
    )])))
    .await;
    // A raw listener that accepts and immediately drops the connection.
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind resetter");
    let dead_addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            drop(stream);
        }
    });
    let (auth_addr, _a) = start_stub(200, vec![], b"a".to_vec()).await;
    let (agent_addr, _g) = start_stub(200, vec![], b"g".to_vec()).await;
    let (cook_addr, _k) = start_stub(200, vec![], b"k".to_vec()).await;
    let cfg = GatewayConfig {
        jwt_secret: Secret::new(JWT_SECRET),
        redis: RedisTarget {
            host: "127.0.0.1".into(),
            port: redis.port(),
            password: None,
        },
        service_key: Secret::new(SERVICE_KEY),
        upstreams: Upstreams {
            auth: uri_for(auth_addr),
            chat: uri_for(dead_addr),
            agent: uri_for(agent_addr),
            cookbook: uri_for(cook_addr),
        },
        allowed_origins: vec!["http://localhost:5173".into()],
    };
    let gateway = Gateway::new();
    gateway.configure(cfg);
    let server = serve_gateway(gateway, 0).await.expect("serve");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));
    let ck = cookie(&valid_token());
    let resp = call(addr, "GET", "/chat/x", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 504);
    assert_eq!(resp.get("content-type"), Some("text/plain"));
    assert_eq!(
        resp.get("x-timeout-reason"),
        Some("express-http-proxy reset the request.")
    );
    assert!(resp.body.is_empty());
    server.shutdown().await;
}

#[tokio::test]
async fn origin_trailing_slash_normalized() {
    let redis = start_redis(RedisMode::Map(session_map(&[]))).await;
    let h = harness(redis, vec!["http://localhost:5173/".into()]).await;
    let resp = call(
        h.addr,
        "GET",
        "/api",
        &[("origin", "http://localhost:5173")],
        &[],
    )
    .await;
    assert_eq!(
        resp.get("access-control-allow-origin"),
        Some("http://localhost:5173")
    );
    let resp = call(
        h.addr,
        "GET",
        "/api",
        &[("origin", "http://localhost:5173/")],
        &[],
    )
    .await;
    assert_eq!(
        resp.get("access-control-allow-origin"),
        Some("http://localhost:5173/")
    );
    h.server.shutdown().await;
}

#[tokio::test]
async fn host_header_rewritten_to_upstream() {
    let (h, _redis) = default_harness().await;
    let ck = cookie(&valid_token());
    let resp = call(h.addr, "GET", "/chat/x", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 200);
    let rec = last(&h.chat);
    let host = rec.header("host").expect("host rewritten, not dropped");
    assert!(
        host.starts_with("127.0.0.1:"),
        "host is upstream authority: {host}"
    );
    h.server.shutdown().await;
}

#[tokio::test]
async fn config_from_env_files_reads_and_redacts() {
    let dir = std::env::temp_dir().join(format!("nexus-gateway-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let gateway_env = dir.join("gateway.env");
    let root_env = dir.join("root.env");
    std::fs::write(
        &gateway_env,
        "# comment\r\nexport JWT_SECRET=\"synthetic-jwt\"\r\nOTHER=1\r\n",
    )
    .expect("write gateway env");
    std::fs::write(
        &root_env,
        "REDIS_PASSWORD='synthetic-pw'\nNEXUS_SERVICE_KEY=synthetic-key\n",
    )
    .expect("write root env");
    let upstreams = Upstreams {
        auth: "http://127.0.0.1:8001".parse().expect("uri"),
        chat: "http://127.0.0.1:8002".parse().expect("uri"),
        agent: "http://127.0.0.1:8003".parse().expect("uri"),
        cookbook: "http://127.0.0.1:8004".parse().expect("uri"),
    };
    let cfg = GatewayConfig::from_env_files(
        &gateway_env,
        &root_env,
        ("127.0.0.1", 6379),
        upstreams,
        vec!["http://localhost:5173".into()],
    )
    .expect("config loads");
    assert_eq!(cfg.jwt_secret.as_str(), "synthetic-jwt");
    assert_eq!(cfg.service_key.as_str(), "synthetic-key");
    assert_eq!(
        cfg.redis.password.as_ref().map(|p| p.as_str()),
        Some("synthetic-pw")
    );
    assert_eq!(cfg.redis.host, "127.0.0.1");
    assert_eq!(cfg.redis.port, 6379);
    let debug = format!("{cfg:?}");
    for secret in ["synthetic-jwt", "synthetic-key", "synthetic-pw"] {
        assert!(!debug.contains(secret), "Debug must redact secrets");
    }
    // Missing JWT_SECRET: error names the variable and file, never a value.
    std::fs::write(&gateway_env, "OTHER=1\n").expect("rewrite");
    let err = GatewayConfig::from_env_files(
        &gateway_env,
        &root_env,
        ("127.0.0.1", 6379),
        Upstreams {
            auth: "http://127.0.0.1:8001".parse().expect("uri"),
            chat: "http://127.0.0.1:8002".parse().expect("uri"),
            agent: "http://127.0.0.1:8003".parse().expect("uri"),
            cookbook: "http://127.0.0.1:8004".parse().expect("uri"),
        },
        vec![],
    )
    .expect_err("missing JWT_SECRET must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("JWT_SECRET"),
        "error names the variable: {msg}"
    );
    assert!(msg.contains("gateway.env"), "error names the file: {msg}");
    assert!(
        !msg.contains("synthetic"),
        "error must not leak values: {msg}"
    );
    // Empty REDIS_PASSWORD means no AUTH.
    std::fs::write(&gateway_env, "JWT_SECRET=synthetic-jwt\n").expect("rewrite");
    std::fs::write(
        &root_env,
        "REDIS_PASSWORD=\nNEXUS_SERVICE_KEY=synthetic-key\n",
    )
    .expect("rewrite root");
    let cfg = GatewayConfig::from_env_files(
        &gateway_env,
        &root_env,
        ("127.0.0.1", 6379),
        Upstreams {
            auth: "http://127.0.0.1:8001".parse().expect("uri"),
            chat: "http://127.0.0.1:8002".parse().expect("uri"),
            agent: "http://127.0.0.1:8003".parse().expect("uri"),
            cookbook: "http://127.0.0.1:8004".parse().expect("uri"),
        },
        vec![],
    )
    .expect("config loads with empty redis password");
    assert!(cfg.redis.password.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- branch-fix round: folder reload + slow upstreams -------------------

fn gateway_project(name: &str, jwt_secret: &str, service_key: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("nexus-gw-branchfix-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let gateway_dir = dir.join("backend").join("gateway");
    std::fs::create_dir_all(&gateway_dir).expect("project dirs");
    std::fs::write(
        gateway_dir.join(".env"),
        format!("JWT_SECRET={jwt_secret}\n"),
    )
    .expect("gateway env");
    // The coordinated loader also needs the core's auth env: a folder
    // without it publishes neither configuration.
    let auth_dir = dir.join("backend").join("services").join("auth");
    std::fs::create_dir_all(&auth_dir).expect("auth dirs");
    std::fs::write(
        auth_dir.join(".env"),
        "MONGO_URI=mongodb://127.0.0.1:1/gateway-reload-test\nFIREBASE_PROJECT_ID=gateway-reload-project\n",
    )
    .expect("auth env");
    std::fs::write(
        dir.join(".env"),
        format!("REDIS_PASSWORD=synthetic-wrong-password\nNEXUS_SERVICE_KEY={service_key}\n"),
    )
    .expect("root env");
    dir
}

fn signed_token(secret: &str) -> String {
    sign(
        secret,
        r#"{"alg":"HS256","typ":"JWT"}"#,
        &serde_json::json!({"userId": "user-1", "sid": "sid-1"}).to_string(),
    )
}

// Session acceptance is observable without touching any upstream: a token
// the configured JWT secret verifies proceeds to the session store (503
// here — the folder's synthetic Redis password never authenticates),
// while a token from the previous folder's secret is refused at the
// signature check (401) before any store or upstream is reached.
#[tokio::test]
async fn gateway_reloads_config_when_the_project_folder_changes() {
    let folder_a = gateway_project("a", "jwt-a-synthetic", "key-a-synthetic");
    let folder_b = gateway_project("b", "jwt-b-synthetic", "key-b-synthetic");
    let folder_c = gateway_project("c", "jwt-c-synthetic", "key-c-synthetic");
    std::fs::remove_file(folder_c.join("backend").join("gateway").join(".env"))
        .expect("break folder c");

    let loader = DesktopConfigs::with_ttl(Duration::from_secs(60))
        .cookbook_local_app_data(folder_a.with_file_name("local-app-data"));
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    loader.try_configure(&gateway, &core, Some(&folder_a), loader.generation());
    assert!(gateway.is_configured());
    assert_eq!(loader.loaded_folder(), Some(folder_a.clone()));

    let server = serve_gateway(gateway.clone(), 0).await.expect("serve");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));
    let token_a = cookie(&signed_token("jwt-a-synthetic"));
    let token_b = cookie(&signed_token("jwt-b-synthetic"));

    // Configured from A: A's token passes the signature check (503 at the
    // session store), B's is refused outright (401).
    let resp = call(addr, "GET", "/chat/x", &[("cookie", token_a.as_str())], &[]).await;
    assert_eq!(resp.status, 503, "A token reaches the session store");
    let resp = call(addr, "GET", "/chat/x", &[("cookie", token_b.as_str())], &[]).await;
    assert_eq!(resp.status, 401, "B token refused under A's secret");

    // Switching folder reloads: B's token now passes, A's is refused.
    loader.try_configure(
        &gateway,
        &core,
        Some(&folder_b.clone()),
        loader.generation(),
    );
    assert_eq!(
        loader.loaded_folder(),
        Some(folder_b.clone()),
        "B now loaded"
    );
    let resp = call(addr, "GET", "/chat/x", &[("cookie", token_b.as_str())], &[]).await;
    assert_eq!(resp.status, 503, "B token passes under B's secret");
    let resp = call(addr, "GET", "/chat/x", &[("cookie", token_a.as_str())], &[]).await;
    assert_eq!(resp.status, 401, "A token refused under B's secret");

    // Same folder again: no reload, even though the files changed under it.
    let gateway_dir_b = folder_b.join("backend").join("gateway");
    std::fs::write(gateway_dir_b.join(".env"), "JWT_SECRET=jwt-b2-synthetic\n")
        .expect("rewrite B jwt");
    loader.try_configure(
        &gateway,
        &core,
        Some(&folder_b.clone()),
        loader.generation(),
    );
    let resp = call(addr, "GET", "/chat/x", &[("cookie", token_b.as_str())], &[]).await;
    assert_eq!(resp.status, 503, "still B's first secret until a reload");
    let token_b2 = cookie(&signed_token("jwt-b2-synthetic"));
    let resp = call(
        addr,
        "GET",
        "/chat/x",
        &[("cookie", token_b2.as_str())],
        &[],
    )
    .await;
    assert_eq!(resp.status, 401, "B2 not loaded yet");

    // Invalidation (the pick-folder path) reloads at once: B2's token now
    // passes and B's first token is refused.
    loader.invalidate();
    loader.try_configure(
        &gateway,
        &core,
        Some(&folder_b.clone()),
        loader.generation(),
    );
    let token_b2 = cookie(&signed_token("jwt-b2-synthetic"));
    let resp = call(
        addr,
        "GET",
        "/chat/x",
        &[("cookie", token_b2.as_str())],
        &[],
    )
    .await;
    assert_eq!(resp.status, 503, "B2 token passes after reload");
    let resp = call(addr, "GET", "/chat/x", &[("cookie", token_b.as_str())], &[]).await;
    assert_eq!(resp.status, 401, "B's first token refused after reload");

    // A folder that cannot load clears the gateway instead of silently
    // keeping the previous folder's secrets: unconfigured 503s, /api ok.
    loader.invalidate();
    loader.try_configure(&gateway, &core, Some(&folder_c), loader.generation());
    assert!(
        !gateway.is_configured(),
        "bad new folder clears the gateway"
    );
    assert_eq!(loader.loaded_folder(), None);
    let resp = call(addr, "GET", "/api", &[], &[]).await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), BODY_API);
    let resp = call(addr, "GET", "/chat/x", &[], &[]).await;
    assert_eq!(resp.status, 503);
    assert_eq!(resp.text(), BODY_503_DEFAULT);

    server.shutdown().await;
    for folder in [&folder_a, &folder_b, &folder_c] {
        let _ = std::fs::remove_dir_all(folder);
    }
}

#[tokio::test]
async fn slow_upstream_headers_are_not_timed_out_by_the_gateway() {
    let redis = start_redis(RedisMode::Map(session_map(&[(
        "session:sid-1",
        r#"{"userId":"user-1"}"#,
    )])))
    .await;
    let (auth_addr, _a) = start_stub(200, vec![], b"a".to_vec()).await;
    let (chat_addr, _c) = start_stub_delayed(
        200,
        vec![("content-type".into(), "text/plain".into())],
        b"slow-ok".to_vec(),
        Duration::from_millis(1200),
    )
    .await;
    let (agent_addr, _g) = start_stub(200, vec![], b"g".to_vec()).await;
    let (cook_addr, _k) = start_stub(200, vec![], b"k".to_vec()).await;
    let cfg = GatewayConfig {
        jwt_secret: Secret::new(JWT_SECRET),
        redis: RedisTarget {
            host: "127.0.0.1".into(),
            port: redis.port(),
            password: None,
        },
        service_key: Secret::new(SERVICE_KEY),
        upstreams: Upstreams {
            auth: uri_for(auth_addr),
            chat: uri_for(chat_addr),
            agent: uri_for(agent_addr),
            cookbook: uri_for(cook_addr),
        },
        allowed_origins: vec!["http://localhost:5173".into()],
    };
    let gateway = Gateway::new();
    gateway.configure(cfg);
    let server = serve_gateway(gateway, 0).await.expect("serve");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));
    let ck = cookie(&valid_token());
    let started = Instant::now();
    let resp = call(addr, "GET", "/chat/x", &[("cookie", ck.as_str())], &[]).await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), "slow-ok");
    assert!(
        started.elapsed() >= Duration::from_millis(1100),
        "the gateway waited for the slow headers"
    );
    server.shutdown().await;
}

// ---- oversized bodies: gateway -> real chat/auth over real sockets --------
// Recorded case 216 streams a real 5,242,881-byte body to POST /chat/builds
// through the gateway and expects 413 on an open connection. The client
// below writes the body from a spawned task while reading the response on
// the split read half, like a real HTTP client: a sequential write-then-read
// would deadlock against an early upstream answer.

const BODY_413: &str =
    r#"{"message":"Request body is too large","code":"PAYLOAD_TOO_LARGE","retryable":false}"#;

struct RejectingVerifier;

impl IdTokenVerifier for RejectingVerifier {
    fn verify<'a>(
        &'a self,
        _id_token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<VerifiedToken, VerifyError>> + Send + 'a>> {
        Box::pin(async move { Err(VerifyError::Rejected) })
    }
}

async fn serve_on_loopback(app: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind real service");
    let addr = listener.local_addr().expect("real service addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

async fn start_real_chat() -> SocketAddr {
    let store = Arc::new(FakeChatStore::new());
    let app = chat_router(ChatState {
        store: store as Arc<dyn ChatStore>,
        service_key: Secret::new(SERVICE_KEY),
    });
    serve_on_loopback(app).await
}

async fn start_real_auth(redis_port: u16) -> SocketAddr {
    let users = Arc::new(InMemoryUserStore::new());
    let state = AuthState::new(
        users as Arc<dyn UserStore>,
        RedisClient::new(RedisTarget {
            host: "127.0.0.1".into(),
            port: redis_port,
            password: None,
        }),
        Secret::new("test-auth-jwt-secret"),
        Secret::new(SERVICE_KEY),
        Arc::new(RejectingVerifier),
        "test-project".to_string(),
    );
    serve_on_loopback(auth_router(state)).await
}

async fn real_gateway() -> (Server, SocketAddr) {
    let redis = start_redis(RedisMode::Map(session_map(&[(
        "session:sid-1",
        r#"{"userId":"user-1"}"#,
    )])))
    .await;
    let chat_addr = start_real_chat().await;
    let auth_addr = start_real_auth(redis.port()).await;
    let (agent_addr, _g) = start_stub(200, vec![], b"g".to_vec()).await;
    let (cook_addr, _c) = start_stub(200, vec![], b"c".to_vec()).await;
    let cfg = GatewayConfig {
        jwt_secret: Secret::new(JWT_SECRET),
        redis: RedisTarget {
            host: "127.0.0.1".into(),
            port: redis.port(),
            password: Some(Secret::new(REDIS_PASSWORD)),
        },
        service_key: Secret::new(SERVICE_KEY),
        upstreams: Upstreams {
            auth: uri_for(auth_addr),
            chat: uri_for(chat_addr),
            agent: uri_for(agent_addr),
            cookbook: uri_for(cook_addr),
        },
        allowed_origins: vec!["http://localhost:5173".into()],
    };
    let gateway = Gateway::new();
    gateway.configure(cfg);
    let server = serve_gateway(gateway, 0).await.expect("serve real gateway");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));
    (server, addr)
}

async fn call_streaming_cl(
    addr: SocketAddr,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> Resp {
    tokio::time::timeout(Duration::from_secs(30), async move {
        let stream = TcpStream::connect(addr).await.expect("connect to gateway");
        let (read_half, mut write_half) = stream.into_split();
        let mut head = format!("{method} {target} HTTP/1.1\r\nhost: {addr}\r\n");
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str(&format!("content-length: {}\r\n\r\n", body.len()));
        let writer = tokio::spawn(async move {
            let _ = write_half.write_all(head.as_bytes()).await;
            let _ = write_half.write_all(&body).await;
            // Keep the write half open until the response has been read,
            // like a real HTTP client: half-closing sends a FIN the server
            // may treat as a disconnect before answering.
            std::future::pending::<()>().await;
        });
        let resp = read_response(BufReader::new(read_half), method).await;
        writer.abort();
        resp
    })
    .await
    .expect("gateway answered in time")
}

async fn call_streaming_chunked(
    addr: SocketAddr,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> Resp {
    tokio::time::timeout(Duration::from_secs(30), async move {
        let stream = TcpStream::connect(addr).await.expect("connect to gateway");
        let (read_half, mut write_half) = stream.into_split();
        let mut head =
            format!("{method} {target} HTTP/1.1\r\nhost: {addr}\r\ntransfer-encoding: chunked\r\n");
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        let writer = tokio::spawn(async move {
            let _ = write_half.write_all(head.as_bytes()).await;
            for chunk in body.chunks(64 * 1024) {
                if write_half
                    .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
                if write_half.write_all(chunk).await.is_err() {
                    return;
                }
                if write_half.write_all(b"\r\n").await.is_err() {
                    return;
                }
            }
            let _ = write_half.write_all(b"0\r\n\r\n").await;
            std::future::pending::<()>().await;
        });
        let resp = read_response(BufReader::new(read_half), method).await;
        writer.abort();
        resp
    })
    .await
    .expect("gateway answered in time")
}

fn chat_oversized_body() -> Vec<u8> {
    let mut body = br#"{"prompt":""#.to_vec();
    body.resize(5_242_881 - 2, b'x');
    body.extend_from_slice(br#""}"#);
    assert_eq!(body.len(), 5_242_881);
    body
}

fn auth_oversized_body() -> Vec<u8> {
    let mut body = br#"{"idToken":""#.to_vec();
    body.resize(64 * 1024 + 1 - 2, b'x');
    body.extend_from_slice(br#""}"#);
    assert_eq!(body.len(), 64 * 1024 + 1);
    body
}

#[tokio::test]
async fn oversized_chat_body_content_length_answers_413_through_gateway() {
    let (server, addr) = real_gateway().await;
    let ck = cookie(&valid_token());
    let resp = call_streaming_cl(
        addr,
        "POST",
        "/chat/builds",
        &[
            ("cookie", ck.as_str()),
            ("content-type", "application/json"),
        ],
        chat_oversized_body(),
    )
    .await;
    assert_eq!(resp.status, 413, "body: {}", resp.text());
    assert_eq!(resp.text(), BODY_413);
    server.shutdown().await;
}

#[tokio::test]
async fn oversized_chat_body_chunked_answers_413_through_gateway() {
    let (server, addr) = real_gateway().await;
    let ck = cookie(&valid_token());
    let resp = call_streaming_chunked(
        addr,
        "POST",
        "/chat/builds",
        &[
            ("cookie", ck.as_str()),
            ("content-type", "application/json"),
        ],
        chat_oversized_body(),
    )
    .await;
    assert_eq!(resp.status, 413, "body: {}", resp.text());
    assert_eq!(resp.text(), BODY_413);
    // A chunked body well past the limit takes the counted-overflow path:
    // the remainder past the limit is drained before the 413 is answered.
    let mut big = br#"{"prompt":""#.to_vec();
    big.resize(11 * 1024 * 1024 - 2, b'x');
    big.extend_from_slice(br#""}"#);
    let resp = call_streaming_chunked(
        addr,
        "POST",
        "/chat/builds",
        &[
            ("cookie", ck.as_str()),
            ("content-type", "application/json"),
        ],
        big,
    )
    .await;
    assert_eq!(resp.status, 413, "11 MiB chunked body: {}", resp.text());
    assert_eq!(resp.text(), BODY_413);
    server.shutdown().await;
}

#[tokio::test]
async fn oversized_auth_body_answers_413_through_gateway() {
    let (server, addr) = real_gateway().await;
    let resp = call_streaming_cl(
        addr,
        "POST",
        "/auth/google",
        &[("content-type", "application/json")],
        auth_oversized_body(),
    )
    .await;
    assert_eq!(resp.status, 413, "content-length body: {}", resp.text());
    assert_eq!(resp.text(), BODY_413);
    let resp = call_streaming_chunked(
        addr,
        "POST",
        "/auth/google",
        &[("content-type", "application/json")],
        auth_oversized_body(),
    )
    .await;
    assert_eq!(resp.status, 413, "chunked body: {}", resp.text());
    assert_eq!(resp.text(), BODY_413);
    server.shutdown().await;
}

#[tokio::test]
async fn unkeyed_oversized_chat_body_is_refused_before_the_body_is_read() {
    let chat_addr = start_real_chat().await;
    let stream = TcpStream::connect(chat_addr).await.expect("connect chat");
    let (read_half, mut write_half) = stream.into_split();
    let head = format!(
        "POST /chat/builds HTTP/1.1\r\nhost: {chat_addr}\r\ncontent-type: application/json\r\ncontent-length: 2000000000\r\n\r\n"
    );
    write_half
        .write_all(head.as_bytes())
        .await
        .expect("send head");
    let resp = tokio::time::timeout(
        Duration::from_secs(5),
        read_response(BufReader::new(read_half), "POST"),
    )
    .await
    .expect("refused without waiting for the body");
    assert_eq!(resp.status, 403, "body: {}", resp.text());
}

#[tokio::test]
async fn chat_body_at_exactly_the_limit_is_not_too_large() {
    let (server, addr) = real_gateway().await;
    let ck = cookie(&valid_token());
    let limit = 5 * 1024 * 1024;
    let mut body = br#"{"prompt":""#.to_vec();
    body.resize(limit - 2, b'x');
    body.extend_from_slice(br#""}"#);
    assert_eq!(body.len(), limit);
    let resp = call_streaming_cl(
        addr,
        "POST",
        "/chat/builds",
        &[
            ("cookie", ck.as_str()),
            ("content-type", "application/json"),
        ],
        body,
    )
    .await;
    assert_ne!(resp.status, 413, "body: {}", resp.text());
    server.shutdown().await;
}

#[tokio::test]
async fn auth_body_at_exactly_the_limit_is_not_too_large() {
    let (server, addr) = real_gateway().await;
    let mut body = br#"{"idToken":""#.to_vec();
    body.resize(64 * 1024 - 2, b'x');
    body.extend_from_slice(br#""}"#);
    assert_eq!(body.len(), 64 * 1024);
    let resp = call_streaming_cl(
        addr,
        "POST",
        "/auth/google",
        &[("content-type", "application/json")],
        body,
    )
    .await;
    assert_ne!(resp.status, 413, "body: {}", resp.text());
    server.shutdown().await;
}

#[tokio::test]
async fn absurd_declared_length_answers_413_quickly() {
    let (server, addr) = real_gateway().await;
    let ck = cookie(&valid_token());
    let started = Instant::now();
    let stream = TcpStream::connect(addr).await.expect("connect gateway");
    let (read_half, mut write_half) = stream.into_split();
    let head = format!(
        "POST /chat/builds HTTP/1.1\r\nhost: {addr}\r\ncookie: {ck}\r\ncontent-type: application/json\r\ncontent-length: 2000000000\r\n\r\n"
    );
    write_half
        .write_all(head.as_bytes())
        .await
        .expect("send head");
    write_half
        .write_all(&[b'{'; 1024])
        .await
        .expect("send short body");
    let resp = tokio::time::timeout(
        Duration::from_secs(10),
        read_response(BufReader::new(read_half), "POST"),
    )
    .await
    .expect("answered in time");
    assert_eq!(resp.status, 413, "body: {}", resp.text());
    assert!(started.elapsed() < Duration::from_secs(2));
    server.shutdown().await;
}

// ---- fix round: desktop core forwarding gated on port ownership ------------

// The configured gateway must forward auth/chat traffic only while the
// desktop has published known ownership for that port (its own bound
// listener or the confirmed legacy Docker binding, via
// `set_core_ownership`). Revocation is live per request, the upstream
// is not touched while revoked, agent/cookbook are never gated, and
// the default (standalone) gateway forwards freely.
#[tokio::test]
async fn core_forwarding_is_gated_on_known_ownership() {
    let (auth_addr, auth_hits) = start_stub(200, vec![], b"auth".to_vec()).await;
    let (chat_addr, chat_hits) = start_stub(200, vec![], b"chat".to_vec()).await;
    let (agent_addr, agent_hits) = start_stub(200, vec![], b"agent".to_vec()).await;
    let (cook_addr, _cook_hits) = start_stub(200, vec![], b"cook".to_vec()).await;
    let cfg = GatewayConfig {
        jwt_secret: Secret::new(JWT_SECRET),
        redis: RedisTarget {
            host: "127.0.0.1".into(),
            port: 1,
            password: Some(Secret::new(REDIS_PASSWORD)),
        },
        service_key: Secret::new(SERVICE_KEY),
        upstreams: Upstreams {
            auth: uri_for(auth_addr),
            chat: uri_for(chat_addr),
            agent: uri_for(agent_addr),
            cookbook: uri_for(cook_addr),
        },
        allowed_origins: vec!["http://localhost:5173".to_string()],
    };
    let gateway = Gateway::new();
    gateway.configure(cfg);
    let server = serve_gateway(gateway.clone(), 0).await.expect("serve");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));

    // Default ownership (standalone behavior): everything forwards.
    let resp = call(addr, "GET", "/auth/api", &[], &[]).await;
    assert_eq!(resp.status, 200);
    assert_eq!(count(&auth_hits), 1);

    // Auth revoked: 503 without touching the upstream; chat and agent
    // still forward; the gateway's own /api still answers.
    gateway.set_core_ownership(nexus_desktop::core::lifecycle::Ownership {
        auth: false,
        chat: true,
        cookbook: true,
    });
    let resp = call(addr, "GET", "/auth/api", &[], &[]).await;
    assert_eq!(resp.status, 503, "body: {}", resp.text());
    assert!(
        resp.text().contains("SERVICE_UNAVAILABLE"),
        "body: {}",
        resp.text()
    );
    assert_eq!(count(&auth_hits), 1, "revoked upstream not touched");
    let resp = call(addr, "GET", "/chat/api", &[], &[]).await;
    assert_eq!(resp.status, 200);
    assert_eq!(count(&chat_hits), 1);
    let resp = call(addr, "GET", "/agent/api", &[], &[]).await;
    assert_eq!(resp.status, 200, "agent is never gated");
    assert_eq!(count(&agent_hits), 1);
    let resp = call(addr, "GET", "/api", &[], &[]).await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), BODY_API);

    // Swap the revocation: auth forwards again, chat is refused live.
    gateway.set_core_ownership(nexus_desktop::core::lifecycle::Ownership {
        auth: true,
        chat: false,
        cookbook: true,
    });
    let resp = call(addr, "GET", "/auth/api", &[], &[]).await;
    assert_eq!(resp.status, 200);
    assert_eq!(count(&auth_hits), 2);
    let resp = call(addr, "GET", "/chat/api", &[], &[]).await;
    assert_eq!(resp.status, 503, "body: {}", resp.text());
    assert_eq!(count(&chat_hits), 1, "revoked upstream not touched");

    server.shutdown().await;
}

#[tokio::test]
async fn cookbook_is_gated_when_ownership_unknown_and_agent_is_not() {
    // Simulate the desktop's startup state, where Cookbook ownership has
    // not yet been established. Agent remains an external, ungated service.
    let redis = start_redis(RedisMode::Map(session_map(&[]))).await;
    let (agent_addr, agent_hits) = start_stub(200, vec![], b"agent".to_vec()).await;
    let (cook_addr, cook_hits) = start_stub(200, vec![], b"cookbook".to_vec()).await;
    let gateway = Gateway::new();
    gateway.configure(GatewayConfig {
        jwt_secret: Secret::new(JWT_SECRET),
        redis: RedisTarget {
            host: "127.0.0.1".into(),
            port: redis.port(),
            password: None,
        },
        service_key: Secret::new(SERVICE_KEY),
        upstreams: Upstreams {
            auth: "http://127.0.0.1:1".parse().unwrap(),
            chat: "http://127.0.0.1:1".parse().unwrap(),
            agent: uri_for(agent_addr),
            cookbook: uri_for(cook_addr),
        },
        allowed_origins: vec![],
    });
    gateway.set_core_ownership(nexus_desktop::core::lifecycle::Ownership {
        auth: false,
        chat: false,
        cookbook: false,
    });
    let server = serve_gateway(gateway, 0).await.expect("serve");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));

    let resp = call(addr, "GET", "/cookbook/api", &[], &[]).await;
    assert_eq!(resp.status, 503);
    assert_eq!(count(&cook_hits), 0, "refused before forwarding");
    let resp = call(addr, "GET", "/agent/api", &[], &[]).await;
    assert_eq!(resp.status, 200);
    assert_eq!(count(&agent_hits), 1, "agent is not ownership-gated");
    server.shutdown().await;
}
