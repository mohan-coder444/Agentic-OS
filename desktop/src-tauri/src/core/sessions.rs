// Revocable sessions (RC3 `backend/shared/redis/sessions.js` +
// `config/sessionToken.js`): sign-in writes `session:<sid>` =
// `{"userId","createdAt"}` to the session store with a 7-day TTL, then issues an
// HS256 JWT naming the sid with claims in the order
// userId,name,email,avatar,sid,iat,exp. Logout verifies the signature
// (expiry ignored) before deleting, so a forged token cannot end
// someone else's session. `/me` verification mirrors jsonwebtoken's
// default options for a string secret (HS256/HS384/HS512, `nbf`/`exp`
// type-checked when present, no clock tolerance).

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde_json::{Map, Value, json};
use sha2::{Sha256, Sha384, Sha512};

use super::session_store::{SessionStore, StoreError};
use crate::gateway::config::Secret;
use crate::gateway::session::{js_string, js_truthy};

pub const SESSION_TTL_SECONDS: u64 = 7 * 24 * 60 * 60;

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `new Date().toISOString()`: UTC with millisecond precision.
pub fn iso_millis(time: SystemTime) -> String {
    let dur = time
        .duration_since(UNIX_EPOCH)
        .expect("time is after the epoch");
    let secs = dur.as_secs() as i64;
    let millis = dur.subsec_millis();
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (y + i64::from(month <= 2), month, day)
}

/// `crypto.randomUUID()`: version-4 UUID from `getrandom`.
fn uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("system randomness");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = |slice: &[u8]| slice.iter().map(|b| format!("{b:02x}")).collect::<String>();
    format!(
        "{}-{}-{}-{}-{}",
        hex(&bytes[0..4]),
        hex(&bytes[4..6]),
        hex(&bytes[6..8]),
        hex(&bytes[8..10]),
        hex(&bytes[10..16])
    )
}

/// Node's `store.create(userId)`: throws on a falsy userId (mapped to
/// `StoreError` here so the router answers its session-store 503).
pub async fn create(store: &SessionStore, user_id: &str) -> Result<String, StoreError> {
    if user_id.is_empty() {
        return Err(StoreError);
    }
    let sid = uuid_v4();
    let record = serde_json::to_string(&json!({
        "userId": user_id,
        "createdAt": iso_millis(SystemTime::now()),
    }))
    .expect("session record serializes");
    store
        .set_ex(&format!("session:{sid}"), &record, SESSION_TTL_SECONDS)
        .await?;
    Ok(sid)
}

/// Node's `store.remove(sid)`: a falsy sid deletes nothing.
pub async fn remove(store: &SessionStore, sid: &str) -> Result<(), StoreError> {
    if sid.is_empty() {
        return Ok(());
    }
    store.del(&format!("session:{sid}")).await
}

fn b64url_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn b64url_decode(segment: &str) -> Option<Vec<u8>> {
    let unpadded = segment.trim_end_matches('=');
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(unpadded)
        .ok()
}

fn sign(secret: &[u8], signing_input: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("hmac key");
    mac.update(signing_input.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// `jwt.sign({userId,name,email,avatar,sid}, secret, {expiresIn: TTL})`:
/// header `{"alg":"HS256","typ":"JWT"}`, claims in that order, then
/// `iat`/`exp` appended by the signer. `iat` is whole seconds.
pub fn issue_session_token(
    user_id: &str,
    name: &str,
    email: &str,
    avatar: &str,
    sid: &str,
    secret: &Secret,
) -> String {
    issue_at(user_id, name, email, avatar, sid, secret, now_seconds())
}

fn issue_at(
    user_id: &str,
    name: &str,
    email: &str,
    avatar: &str,
    sid: &str,
    secret: &Secret,
    now: u64,
) -> String {
    let mut payload = Map::new();
    payload.insert("userId".into(), Value::String(user_id.into()));
    payload.insert("name".into(), Value::String(name.into()));
    payload.insert("email".into(), Value::String(email.into()));
    payload.insert("avatar".into(), Value::String(avatar.into()));
    payload.insert("sid".into(), Value::String(sid.into()));
    payload.insert("iat".into(), Value::Number(now.into()));
    payload.insert(
        "exp".into(),
        Value::Number((now + SESSION_TTL_SECONDS).into()),
    );
    let input = format!(
        "{}.{}",
        b64url_encode(br#"{"alg":"HS256","typ":"JWT"}"#),
        b64url_encode(
            serde_json::to_string(&Value::Object(payload))
                .expect("claims serialize")
                .as_bytes()
        )
    );
    format!(
        "{input}.{}",
        b64url_encode(&sign(secret.as_str().as_bytes(), &input))
    )
}

/// The claims `/me` and logout read. Values keep their JSON type: Node
/// copies them into the response (or drops `undefined`), never coerces.
#[derive(Clone, Debug, Default)]
pub struct SessionClaims {
    pub user_id: Option<Value>,
    pub name: Option<Value>,
    pub email: Option<Value>,
    pub avatar: Option<Value>,
    pub sid: Option<Value>,
}

fn hmac_valid(alg: &str, secret: &[u8], input: &str, signature: &[u8]) -> bool {
    match alg {
        "HS256" => {
            let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("hmac key");
            mac.update(input.as_bytes());
            mac.verify_slice(signature).is_ok()
        }
        "HS384" => {
            let mut mac = Hmac::<Sha384>::new_from_slice(secret).expect("hmac key");
            mac.update(input.as_bytes());
            mac.verify_slice(signature).is_ok()
        }
        "HS512" => {
            let mut mac = Hmac::<Sha512>::new_from_slice(secret).expect("hmac key");
            mac.update(input.as_bytes());
            mac.verify_slice(signature).is_ok()
        }
        _ => false,
    }
}

/// `jwt.verify(token, secret)` (plus `ignoreExpiration` for logout):
/// jsonwebtoken's string-secret defaults. A present non-numeric `nbf`
/// is always invalid; a present non-numeric `exp` is invalid unless
/// expiration is ignored; `now >= exp` is expired. A payload that is
/// not an object reads every claim as `undefined`, as in JS.
pub fn verify_token(
    token: &str,
    secret: &Secret,
    ignore_expiration: bool,
) -> Option<SessionClaims> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let header_bytes = b64url_decode(parts[0])?;
    let header: Value = serde_json::from_slice(&header_bytes).ok()?;
    let alg = header.get("alg").and_then(Value::as_str)?;
    if !matches!(alg, "HS256" | "HS384" | "HS512") {
        return None;
    }
    let signature = b64url_decode(parts[2])?;
    let input = format!("{}.{}", parts[0], parts[1]);
    if !hmac_valid(alg, secret.as_str().as_bytes(), &input, &signature) {
        return None;
    }
    let payload_bytes = b64url_decode(parts[1])?;
    let payload: Value = serde_json::from_slice(&payload_bytes).ok()?;
    let now = now_seconds() as f64;
    let object = payload.as_object();
    if let Some(map) = object {
        if let Some(nbf) = map.get("nbf") {
            let nbf = nbf.as_f64()?;
            if nbf > now {
                return None;
            }
        }
        if !ignore_expiration {
            if let Some(exp) = map.get("exp") {
                let exp = exp.as_f64()?;
                if now >= exp {
                    return None;
                }
            }
        }
    }
    let get = |key: &str| object.and_then(|map| map.get(key)).cloned();
    Some(SessionClaims {
        user_id: get("userId"),
        name: get("name"),
        email: get("email"),
        avatar: get("avatar"),
        sid: get("sid"),
    })
}

/// Node's `endSession`: no token, bad signature, not-yet-valid, or a
/// falsy `sid` ends nothing (`Ok(false)`); a genuine (even expired)
/// token deletes its record. A store failure propagates as `Err`.
pub async fn end_session(
    store: &SessionStore,
    token: Option<&str>,
    secret: &Secret,
) -> Result<bool, StoreError> {
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return Ok(false);
    };
    let Some(claims) = verify_token(token, secret, true) else {
        return Ok(false);
    };
    let Some(sid) = claims.sid.as_ref().filter(|v| js_truthy(v)) else {
        return Ok(false);
    };
    remove(store, &js_string(sid)).await?;
    Ok(true)
}
