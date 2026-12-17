// The session rule from RC3's `middleware/requireSession.js`, minus the
// HTTP plumbing: HS256 JWT verification (hand-written — `jsonwebtoken`'s
// current releases pull in backends this crate does not want), the
// `sessionId` cookie, and the Redis `session:<sid>` record. One shared
// Redis connection, bounded so a dead store answers 503 inside ~4 s and
// never hangs the request. Secrets and tokens are never logged here.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, header};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::Mutex;

use super::config::{RedisTarget, Secret};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
// ioredis allows `connectTimeout: 3000` plus up to two retries per
// request; a single 3.5 s envelope keeps the gateway's answer inside the
// ~4 s RC3 shows while never hanging (detail §5).
const COMMAND_ENVELOPE: Duration = Duration::from_millis(3500);
const MAX_REDIS_BULK: i64 = 1_048_576;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claims {
    /// `String(payload.sid)` — the Redis key suffix, exactly as RC3 uses it.
    pub sid: String,
    /// `String(payload.userId)` — handed to services as `x-user-id`.
    pub user_id: String,
}

fn b64url_decode(segment: &str) -> Option<Vec<u8>> {
    // Tokens are unpadded base64url; padded forms are accepted too.
    let unpadded = segment.trim_end_matches('=');
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(unpadded)
        .ok()
}

/// jsonwebtoken's `clockTimestamp = Math.floor(Date.now() / 1000)`:
/// whole seconds, so a token cannot pass on a fractional-second edge.
fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Verifies an HS256 JWT the way `jsonwebtoken.verify(token, secret,
/// { algorithms: ["HS256"] })` does for the claims the gateway reads:
/// header `alg` exactly `HS256`, constant-time HMAC-SHA256 signature,
/// present-but-non-numeric `exp`/`nbf` rejected (verify.js), numeric
/// ones compared against whole-second now, and truthy `sid`/`userId`.
pub fn verify_token(token: &str, secret: &Secret) -> Option<Claims> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let header_bytes = b64url_decode(parts[0])?;
    let header: Value = serde_json::from_slice(&header_bytes).ok()?;
    if header.get("alg").and_then(Value::as_str) != Some("HS256") {
        return None;
    }
    let signature = b64url_decode(parts[2])?;
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_str().as_bytes()).ok()?;
    mac.update(signing_input.as_bytes());
    if mac.verify_slice(&signature).is_err() {
        return None;
    }
    let payload_bytes = b64url_decode(parts[1])?;
    let payload: Value = serde_json::from_slice(&payload_bytes).ok()?;
    let object = payload.as_object()?;
    // jsonwebtoken verify.js: a present-but-non-numeric `nbf`/`exp`
    // (JSON null counts as present) is invalid, exactly like an expired
    // or not-yet-valid numeric one.
    let now = now_seconds() as f64;
    if let Some(nbf) = object.get("nbf") {
        let nbf = nbf.as_f64()?;
        if nbf > now {
            return None;
        }
    }
    if let Some(exp) = object.get("exp") {
        let exp = exp.as_f64()?;
        if now >= exp {
            return None;
        }
    }
    let sid = object.get("sid")?;
    let user_id = object.get("userId")?;
    if !js_truthy(sid) || !js_truthy(user_id) {
        return None;
    }
    Some(Claims {
        sid: js_string(sid),
        user_id: js_string(user_id),
    })
}

/// The `sessionId` cookie: first occurrence wins, quoted values unquoted,
/// `%`-escapes decoded when they decode cleanly (cookie-parser rules).
/// Nothing else — no other header — is ever consulted.
pub fn session_cookie(headers: &HeaderMap) -> Option<String> {
    for raw in headers.get_all(header::COOKIE).iter() {
        let Ok(text) = raw.to_str() else {
            continue;
        };
        for part in text.split(';') {
            let Some((name, value)) = part.trim().split_once('=') else {
                continue;
            };
            if name.trim() != "sessionId" {
                continue;
            }
            return Some(decode_cookie_value(value.trim()));
        }
    }
    None
}

fn decode_cookie_value(value: &str) -> String {
    let unquoted = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        &value[1..value.len() - 1]
    } else {
        value
    };
    match percent_decode(unquoted) {
        Some(decoded) => String::from_utf8_lossy(&decoded).into_owned(),
        None => unquoted.to_string(),
    }
}

fn percent_decode(value: &str) -> Option<Vec<u8>> {
    if !value.contains('%') {
        return Some(value.as_bytes().to_vec());
    }
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

/// JavaScript truthiness for JSON values (`!value` in requireSession.js).
pub fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// JavaScript `String(value)` for the scalar shapes a session record or
/// token claim can take. Numbers go through their integer form when
/// integral (so `42` and `42.0` both stringify as `"42"`, like JS).
pub fn js_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Number(n) => js_number_string(n),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

fn js_number_string(number: &serde_json::Number) -> String {
    if let Some(i) = number.as_i64() {
        return i.to_string();
    }
    if let Some(u) = number.as_u64() {
        return u.to_string();
    }
    let f = number.as_f64().unwrap_or(0.0);
    if f == 0.0 {
        return "0".to_string();
    }
    if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 {
        return format!("{}", f as i64);
    }
    number.to_string()
}

// ---- Redis: a minimal RESP client for AUTH + GET ----------------------

#[derive(Debug)]
pub struct RedisError;

/// One shared connection (multiplexed behind a mutex — the app is
/// single-user, and RC3's gateway holds one ioredis client too).
/// Failures drop the connection; the next request reconnects lazily.
pub struct RedisClient {
    target: RedisTarget,
    conn: Mutex<Option<Conn>>,
}

struct Conn {
    reader: BufReader<ReadHalf<TcpStream>>,
    writer: WriteHalf<TcpStream>,
}

enum Resp {
    Simple,
    Bulk(Option<String>),
    Int,
}

impl RedisClient {
    pub fn new(target: RedisTarget) -> Self {
        Self {
            target,
            conn: Mutex::new(None),
        }
    }

    /// `GET session:<sid>` — `Ok(None)` is a miss, `Err` is a store that
    /// cannot be called a miss: RC3 answers those 503.
    pub async fn get_session(&self, sid: &str) -> Result<Option<String>, RedisError> {
        let key = format!("session:{sid}");
        match tokio::time::timeout(COMMAND_ENVELOPE, self.get_inner(&key)).await {
            Ok(result) => result,
            Err(_elapsed) => {
                // The future was cancelled mid-exchange; the connection's
                // framing can no longer be trusted.
                *self.conn.lock().await = None;
                Err(RedisError)
            }
        }
    }

    async fn get_inner(&self, key: &str) -> Result<Option<String>, RedisError> {
        let mut guard = self.conn.lock().await;
        if guard.is_none() {
            *guard = Some(self.connect().await?);
        }
        let conn = guard.as_mut().expect("just connected");
        let reply = conn_command(conn, &["GET", key]).await;
        match reply {
            Ok(Resp::Bulk(value)) => Ok(value),
            Ok(Resp::Simple | Resp::Int) | Err(()) => {
                *guard = None;
                Err(RedisError)
            }
        }
    }

    /// `SET <key> <value> EX <seconds>` (Stage 3 sessions). Same writer,
    /// timeouts and connection-drop-on-failure as `get_session`: every
    /// argument is sent as a length-prefixed bulk string, so CR/LF bytes
    /// inside a key or value are data, never a second command.
    pub async fn set_ex(&self, key: &str, value: &str, seconds: u64) -> Result<(), RedisError> {
        let ttl = seconds.to_string();
        match tokio::time::timeout(COMMAND_ENVELOPE, self.set_inner(key, value, &ttl)).await {
            Ok(result) => result,
            Err(_elapsed) => {
                *self.conn.lock().await = None;
                Err(RedisError)
            }
        }
    }

    /// `DEL <key>`. `Ok(())` whether or not the key existed (an integer
    /// reply counts as success, as ioredis resolving `0` does in RC3).
    pub async fn del(&self, key: &str) -> Result<(), RedisError> {
        match tokio::time::timeout(COMMAND_ENVELOPE, self.del_inner(key)).await {
            Ok(result) => result,
            Err(_elapsed) => {
                *self.conn.lock().await = None;
                Err(RedisError)
            }
        }
    }

    async fn set_inner(&self, key: &str, value: &str, ttl: &str) -> Result<(), RedisError> {
        let mut guard = self.conn.lock().await;
        if guard.is_none() {
            *guard = Some(self.connect().await?);
        }
        let conn = guard.as_mut().expect("just connected");
        match conn_command(conn, &["SET", key, value, "EX", ttl]).await {
            Ok(Resp::Simple) => Ok(()),
            Ok(Resp::Bulk(_) | Resp::Int) | Err(()) => {
                *guard = None;
                Err(RedisError)
            }
        }
    }

    async fn del_inner(&self, key: &str) -> Result<(), RedisError> {
        let mut guard = self.conn.lock().await;
        if guard.is_none() {
            *guard = Some(self.connect().await?);
        }
        let conn = guard.as_mut().expect("just connected");
        match conn_command(conn, &["DEL", key]).await {
            Ok(Resp::Int) => Ok(()),
            Ok(Resp::Simple | Resp::Bulk(_)) | Err(()) => {
                *guard = None;
                Err(RedisError)
            }
        }
    }

    async fn connect(&self) -> Result<Conn, RedisError> {
        let stream = tokio::time::timeout(
            CONNECT_TIMEOUT,
            TcpStream::connect((self.target.host.as_str(), self.target.port)),
        )
        .await
        .map_err(|_| RedisError)?
        .map_err(|_| RedisError)?;
        let (read_half, write_half) = tokio::io::split(stream);
        let mut conn = Conn {
            reader: BufReader::new(read_half),
            writer: write_half,
        };
        if let Some(password) = self.target.password.as_ref().filter(|p| !p.is_empty()) {
            match conn_command(&mut conn, &["AUTH", password.as_str()]).await {
                Ok(Resp::Simple) => {}
                _ => return Err(RedisError),
            }
        }
        Ok(conn)
    }
}

async fn conn_command(conn: &mut Conn, args: &[&str]) -> Result<Resp, ()> {
    let mut wire = format!("*{}\r\n", args.len()).into_bytes();
    for arg in args {
        wire.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
        wire.extend_from_slice(arg.as_bytes());
        wire.extend_from_slice(b"\r\n");
    }
    conn.writer.write_all(&wire).await.map_err(|_| ())?;
    read_reply(&mut conn.reader).await
}

async fn read_reply(reader: &mut BufReader<ReadHalf<TcpStream>>) -> Result<Resp, ()> {
    let mut line = String::new();
    let read = reader.read_line(&mut line).await.map_err(|_| ())?;
    if read == 0 {
        return Err(());
    }
    let line = line.trim_end_matches(['\r', '\n']);
    let Some((kind, rest)) = line.split_at_checked(1) else {
        return Err(());
    };
    match kind {
        "+" => Ok(Resp::Simple),
        "-" => Err(()),
        ":" => rest.parse::<i64>().map(|_| Resp::Int).map_err(|_| ()),
        "$" => {
            let len: i64 = rest.parse().map_err(|_| ())?;
            if len < 0 {
                return Ok(Resp::Bulk(None));
            }
            // A session record is a few hundred bytes; refuse an absurd
            // claimed length before allocating for it.
            if len > MAX_REDIS_BULK {
                return Err(());
            }
            let mut buf = vec![0u8; len as usize + 2];
            reader.read_exact(&mut buf).await.map_err(|_| ())?;
            buf.truncate(len as usize);
            Ok(Resp::Bulk(Some(String::from_utf8_lossy(&buf).into_owned())))
        }
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_secret() -> Secret {
        Secret::new("unit-test-secret")
    }

    fn make_token(header: &str, payload: &str, secret: &str) -> String {
        let input = format!(
            "{}.{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(header.as_bytes()),
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.as_bytes())
        );
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
        mac.update(input.as_bytes());
        format!(
            "{input}.{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        )
    }

    #[test]
    fn verifies_hs256_and_reads_claims() {
        let tok = make_token(
            r#"{"alg":"HS256","typ":"JWT"}"#,
            r#"{"userId":"u1","sid":"s1"}"#,
            "unit-test-secret",
        );
        let claims = verify_token(&tok, &test_secret()).expect("valid token");
        assert_eq!(claims.sid, "s1");
        assert_eq!(claims.user_id, "u1");
    }

    #[test]
    fn rejects_bad_alg_signature_and_claims() {
        let secret = "unit-test-secret";
        let good_payload = r#"{"userId":"u1","sid":"s1"}"#;
        // Wrong secret.
        let tok = make_token(r#"{"alg":"HS256"}"#, good_payload, "other");
        assert!(verify_token(&tok, &test_secret()).is_none());
        // alg none.
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"alg":"none"}"#.as_slice());
        let payload =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(good_payload.as_bytes());
        assert!(verify_token(&format!("{header}.{payload}."), &test_secret()).is_none());
        // Missing sid / userId, falsy userId.
        for payload in [
            r#"{"userId":"u1"}"#,
            r#"{"sid":"s1"}"#,
            r#"{"userId":0,"sid":"s1"}"#,
        ] {
            let tok = make_token(r#"{"alg":"HS256"}"#, payload, secret);
            assert!(verify_token(&tok, &test_secret()).is_none(), "{payload}");
        }
        // Present-but-non-numeric exp/nbf (null counts as present).
        for payload in [
            r#"{"userId":"u1","sid":"s1","exp":"0"}"#,
            r#"{"userId":"u1","sid":"s1","exp":null}"#,
            r#"{"userId":"u1","sid":"s1","nbf":"0"}"#,
            r#"{"userId":"u1","sid":"s1","nbf":true}"#,
        ] {
            let tok = make_token(r#"{"alg":"HS256"}"#, payload, secret);
            assert!(verify_token(&tok, &test_secret()).is_none(), "{payload}");
        }
        // Not three segments.
        assert!(verify_token("only.two", &test_secret()).is_none());
    }

    #[test]
    fn js_string_forms_match_javascript() {
        assert_eq!(js_string(&serde_json::json!(42)), "42");
        assert_eq!(js_string(&serde_json::json!(42.0)), "42");
        assert_eq!(js_string(&serde_json::json!("x")), "x");
        assert!(js_truthy(&serde_json::json!("x")));
        assert!(!js_truthy(&serde_json::json!(0)));
        assert!(!js_truthy(&serde_json::json!("")));
        assert!(!js_truthy(&Value::Null));
    }
}
