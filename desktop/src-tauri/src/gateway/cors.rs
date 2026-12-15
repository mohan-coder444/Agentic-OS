// CORS exactly as RC3's `cors` middleware behaves with an origin
// allowlist function and `credentials: true` (backend/gateway/index.js):
// every request gets `Vary: Origin` and
// `Access-Control-Allow-Credentials: true`; an allowed origin is echoed
// in `Access-Control-Allow-Origin`; anything else — including a missing
// Origin — simply omits that header and the request proceeds. OPTIONS
// preflights are answered here with 204 and never reach the session
// check or the proxy.

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::Response;

const ALLOW_METHODS: &str = "GET,HEAD,PUT,PATCH,POST,DELETE";

fn normalize(value: &str) -> &str {
    value.strip_suffix('/').unwrap_or(value)
}

/// The origin to echo in `Access-Control-Allow-Origin`, if the request
/// origin is allowlisted. The echoed value is the request's own spelling;
/// only the comparison normalizes (trimmed allowlist entries with a
/// trailing `/` removed, request origin's trailing `/` removed).
pub fn allowed_echo(origin: Option<&str>, allowed: &[String]) -> Option<String> {
    let origin = origin?;
    let normalized = normalize(origin);
    allowed
        .iter()
        .any(|entry| normalize(entry.trim()) == normalized)
        .then(|| origin.to_string())
}

/// The simple-request CORS headers, in insertion order.
pub fn simple_headers(origin: Option<&str>, allowed: &[String]) -> Vec<(HeaderName, HeaderValue)> {
    let mut headers = Vec::with_capacity(3);
    if let Some(echo) = allowed_echo(origin, allowed)
        && let Ok(value) = HeaderValue::try_from(echo)
    {
        headers.push((header::ACCESS_CONTROL_ALLOW_ORIGIN, value));
    }
    headers.push((
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    ));
    headers.push((header::VARY, HeaderValue::from_static("Origin")));
    headers
}

/// Appends one's `Vary` value to a header map the way the `vary` package
/// does: `, `-joined, never duplicated.
pub fn append_vary(headers: &mut HeaderMap, value: &str) {
    let existing = headers.get(header::VARY).and_then(|v| v.to_str().ok());
    match existing {
        Some(existing) => {
            let present = existing
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case(value));
            if !present {
                let merged = format!("{existing}, {value}");
                if let Ok(merged) = HeaderValue::try_from(merged) {
                    headers.insert(header::VARY, merged);
                }
            }
        }
        None => {
            if let Ok(value) = HeaderValue::try_from(value) {
                headers.insert(header::VARY, value);
            }
        }
    }
}

/// Applies the simple CORS headers to a response the gateway owns. For
/// proxied responses the caller starts from these headers and then lets
/// the upstream's headers replace same-named ones (proxy.rs).
pub fn apply(headers: &mut HeaderMap, simple: &[(HeaderName, HeaderValue)]) {
    for (name, value) in simple {
        if *name == header::VARY {
            if let Ok(text) = value.to_str() {
                append_vary(headers, text);
            }
        } else {
            headers.insert(name.clone(), value.clone());
        }
    }
}

/// The 204 preflight answer: echoed origin when allowed, credentials,
/// the fixed methods list, the request's headers echoed back when it
/// sent any, both Vary tokens, and an empty body.
pub fn preflight(
    origin: Option<&str>,
    request_headers: Option<&str>,
    allowed: &[String],
) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::NO_CONTENT;
    let headers = response.headers_mut();
    if let Some(echo) = allowed_echo(origin, allowed)
        && let Ok(value) = HeaderValue::try_from(echo)
    {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static(ALLOW_METHODS),
    );
    if let Some(requested) = request_headers
        && !requested.trim().is_empty()
        && let Ok(value) = HeaderValue::try_from(requested)
    {
        headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, value);
    }
    headers.insert(
        header::VARY,
        HeaderValue::from_static("Origin, Access-Control-Request-Headers"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    response
}
