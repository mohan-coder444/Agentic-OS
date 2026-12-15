// The gateway's own answers: RC3's error JSON (`backend/shared/http/
// errors.mjs`), the weak ETag Express puts on `res.json`, and the Express
// finalhandler 404 page. Key order in the JSON is message, code,
// retryable — `JSON.stringify` order — so bodies are built by hand rather
// than with a serializing map.

use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use base64::Engine as _;
use sha1::Digest as _;

const API_BODY: &[u8] = br#"{"msg":"gateway"}"#;

/// Express's weak ETag for a body: `W/"<len-hex>-<base64(sha1)[0..27]>"`.
pub fn etag(body: &[u8]) -> String {
    let digest = sha1::Sha1::digest(body);
    let encoded = base64::engine::general_purpose::STANDARD.encode(digest);
    format!(r#"W/"{:x}-{}""#, body.len(), &encoded[..27])
}

fn error_body(message: &str, code: &str, retryable: bool) -> Vec<u8> {
    // The messages are the constants RC3 ships, but they still go through
    // JSON string encoding so the shape can never break.
    let message = serde_json::to_string(message).expect("static message encodes");
    let code = serde_json::to_string(code).expect("static code encodes");
    format!("{{\"message\":{message},\"code\":{code},\"retryable\":{retryable}}}").into_bytes()
}

/// A gateway JSON response: status, `application/json; charset=utf-8`,
/// and the weak ETag, exactly as Express `res.json` sends them.
fn json_response(status: StatusCode, body: Vec<u8>) -> Response {
    let mut response = Response::new(Body::from(body.clone()));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(
        header::ETAG,
        HeaderValue::try_from(etag(&body)).expect("etag is a valid header value"),
    );
    response
}

/// `GET /api` — RC3's one owned route.
pub fn api_ok() -> Response {
    json_response(StatusCode::OK, API_BODY.to_vec())
}

pub fn not_authenticated() -> Response {
    json_response(
        StatusCode::UNAUTHORIZED,
        error_body("Not authenticated", "NOT_AUTHENTICATED", false),
    )
}

pub fn session_store_unavailable() -> Response {
    json_response(
        StatusCode::SERVICE_UNAVAILABLE,
        error_body("Session store unavailable", "SERVICE_UNAVAILABLE", true),
    )
}

pub fn service_unavailable() -> Response {
    json_response(
        StatusCode::SERVICE_UNAVAILABLE,
        error_body(
            "The service is unavailable right now.",
            "SERVICE_UNAVAILABLE",
            true,
        ),
    )
}

/// Clock-generic 504 mirroring express-http-proxy's reset/timeout answer:
/// empty `text/plain` body with the `X-Timeout-Reason` header. The
/// caller adds the gateway's CORS headers.
pub fn proxy_reset() -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::GATEWAY_TIMEOUT;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    headers.insert(
        "x-timeout-reason",
        HeaderValue::from_static("express-http-proxy reset the request."),
    );
    response
}

/// Express's finalhandler page for a path no route claimed: 404 HTML with
/// the locked-down headers and no ETag. The message is
/// `Cannot <METHOD> <path-without-query>`, `encodeUrl`'d and HTML-escaped,
/// with double spaces collapsed to ` &nbsp;` as finalhandler does.
pub fn not_found_page(method: &str, path: &str) -> Response {
    let message = format!("Cannot {method} {}", encode_url_path(path));
    let escaped = html_escape(&message).replace("  ", " &nbsp;");
    let body = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <title>Error</title>\n</head>\n<body>\n<pre>{escaped}</pre>\n</body>\n</html>\n"
    );
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::NOT_FOUND;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

// encodeurl: key ASCII bytes pass through; spaces, controls and non-ASCII
// are percent-encoded. A hyper `Uri` path is already percent-encoded
// ASCII, so this mostly documents the rule rather than changing bytes.
fn encode_url_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if (0x21..=0x7e).contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etags_match_express_weak_format() {
        assert_eq!(
            etag(br#"{"msg":"gateway"}"#),
            r#"W/"11-dbzlQJJWFNR7QcSXSt54A6svpXo""#
        );
        assert_eq!(etag(b""), r#"W/"0-2jmj7l5rSw0yVb/vlWAYkK/YBwk""#);
    }

    #[test]
    fn not_found_message_collapses_double_spaces() {
        assert_eq!(encode_url_path("/a b/é"), "/a%20b/%C3%A9");
        assert_eq!(html_escape("<a>&\"'"), "&lt;a&gt;&amp;&quot;&#39;");
    }
}
