// The shared HTTP pieces for the Rust auth and chat services: one body
// reader with the service's size limit, the JSON answer shape of
// Express's `res.json`, and the UTF-16 helpers that match JavaScript
// string lengths for derived titles.

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use serde_json::{Map, Value};

use super::errors;
use crate::gateway::errors::etag;

pub const AUTH_JSON_LIMIT: usize = 64 * 1024;
pub const CHAT_JSON_LIMIT: usize = 5 * 1024 * 1024;

pub fn json_response(status: StatusCode, value: &Value) -> Response {
    let body = serde_json::to_vec(value).expect("json value serializes");
    json_response_bytes(status, body)
}

/// [`json_response`] for a body already serialized by hand (the build
/// create response, whose derived title needs JavaScript's escaping
/// of a lone surrogate). Same content type and etag rule.
pub fn json_response_bytes(status: StatusCode, body: Vec<u8>) -> Response {
    let etag = etag(&body);
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(
        header::ETAG,
        HeaderValue::try_from(etag).expect("etag is a valid header value"),
    );
    response
}

enum Kind {
    Json,
    Form,
}

/// Reads a request body the way Express 5's body-parser does for the
/// JSON and urlencoded parsers. `Ok(None)` is `req.body === undefined`:
/// no body, or a content type neither parser claims.
pub async fn read_body(
    body: Body,
    limit: usize,
    headers: &HeaderMap,
) -> Result<Option<Value>, Response> {
    let media = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    let kind = match media.as_str() {
        "application/json" => Kind::Json,
        "application/x-www-form-urlencoded" => Kind::Form,
        _ => return Ok(None),
    };
    let has_body = headers.contains_key(header::CONTENT_LENGTH)
        || headers.contains_key(header::TRANSFER_ENCODING);
    if !has_body {
        return Ok(None);
    }
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if declared.is_some_and(|len| len > limit) {
        return Err(errors::payload_too_large());
    }
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| errors::payload_too_large())?;
    if bytes.is_empty() {
        return Ok(Some(Value::Object(Map::new())));
    }
    match kind {
        Kind::Json => parse_json(&bytes).map(Some),
        Kind::Form => Ok(Some(parse_form(&bytes))),
    }
}

/// body-parser's strict mode: the first non-whitespace byte must open an
/// object or an array, so `null`, strings and numbers are refused before
/// `JSON.parse` runs.
fn parse_json(bytes: &[u8]) -> Result<Value, Response> {
    let first = bytes
        .iter()
        .copied()
        .find(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r'));
    if !matches!(first, Some(b'{') | Some(b'[')) {
        return Err(errors::parse_failed());
    }
    serde_json::from_slice(bytes).map_err(|_| errors::parse_failed())
}

/// Flat `key=value` pairs. A repeated key becomes an array, as `qs` does.
/// Bracket syntax (`a[b]=c`) is not expanded; see the report.
fn parse_form(bytes: &[u8]) -> Value {
    let mut map = Map::new();
    for (key, value) in url::form_urlencoded::parse(bytes) {
        let value = Value::String(value.into_owned());
        match map.get_mut(key.as_ref()) {
            None => {
                map.insert(key.into_owned(), value);
            }
            Some(Value::Array(items)) => items.push(value),
            Some(existing) => {
                let first = std::mem::take(existing);
                *existing = Value::Array(vec![first, value]);
            }
        }
    }
    Value::Object(map)
}

/// Length in UTF-16 code units, as JavaScript's `String.length` counts.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// JavaScript's `s.slice(0, end)` measured in UTF-16 code units. The cut
/// may split a surrogate pair.
pub fn js_slice_units(text: &str, end: usize) -> Vec<u16> {
    text.encode_utf16().take(end).collect()
}

/// `js_slice_units` as a Rust string. A lone surrogate cannot live in a
/// `String`, so it becomes U+FFFD here; use `js_json_string` on the units
/// to keep the surrogate exactly as JSON.stringify writes it.
pub fn js_slice(text: &str, end: usize) -> String {
    String::from_utf16_lossy(&js_slice_units(text, end))
}

/// `JSON.stringify` of a UTF-16 string: escapes as JavaScript does and
/// writes a lone surrogate as `\udxxx`.
pub fn js_json_string(units: &[u16]) -> String {
    let mut out = String::from("\"");
    for unit in char::decode_utf16(units.iter().copied()) {
        match unit {
            Ok(ch) => match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\u{8}' => out.push_str("\\b"),
                '\u{c}' => out.push_str("\\f"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
                ch => out.push(ch),
            },
            Err(err) => out.push_str(&format!("\\u{:04x}", err.unpaired_surrogate())),
        }
    }
    out.push('"');
    out
}
