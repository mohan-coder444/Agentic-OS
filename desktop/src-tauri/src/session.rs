// Gateway session identity.
//
// The owner of the desktop app is never the renderer's opinion: it is the
// user the gateway names for the `sessionId` cookie in this process's own
// WebView2 cookie store. RC3 asked Electron's session (which attaches that
// cookie itself) for `GET http://localhost:8005/auth/me`; here the cookie
// value is read natively (window.rs) and sent explicitly, so nothing in the
// renderer can influence the answer.
//
// Only a 200 whose JSON carries a non-empty `user._id` authenticates, and
// only while the caller's document lease is still current — checked both
// before the request and after the response, so a logout, account switch or
// reload during verification cannot promote the old answer. Redirects are
// never followed: a 302 is not a 200. The cookie goes only to a port the app
// holds, asked before connecting and again before it is sent.
//
// Task 6 (attendance) is the first caller. Nothing here is reachable from
// the renderer.

use std::net::{SocketAddr, ToSocketAddrs};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::policy::WindowLease;

pub const GATEWAY_ORIGIN: &str = "http://localhost:8005";
pub const SESSION_ENDPOINT: &str = "http://localhost:8005/auth/me";
pub const SESSION_COOKIE: &str = "sessionId";
/// How long the gateway may take to answer `/auth/me`, as in RC3.
pub const SESSION_TIMEOUT: Duration = Duration::from_secs(4);

const MAX_BODY_BYTES: usize = 1024 * 1024;

/// The owner id a gateway response proves, if it proves one: status 200 and
/// a non-empty string `user._id`, and nothing else.
pub fn owner_from_response(status: u16, body: &[u8]) -> Option<String> {
    if status != 200 {
        return None;
    }
    let payload: serde_json::Value = serde_json::from_slice(body).ok()?;
    let id = payload.get("user")?.get("_id")?.as_str()?;
    (!id.is_empty()).then(|| id.to_string())
}

/// Resolves the signed-in owner for `lease` from the gateway `sessionId`
/// cookie value. `None` when the lease is stale, the cookie is absent or
/// unusable, the app does not hold the gateway port (`owned`), the gateway
/// does not answer a clean 200 in time, or the lease went stale while the
/// request was in flight.
pub async fn resolve_owner(
    lease: &WindowLease,
    cookie: Option<String>,
    owned: &(dyn Fn() -> bool + Send + Sync),
) -> Option<String> {
    resolve_owner_at(lease, cookie, SESSION_ENDPOINT, SESSION_TIMEOUT, owned).await
}

/// `resolve_owner` against an explicit endpoint and deadline — the same
/// request and checks with the target a test (or a future gateway move) can
/// choose. The cookie is sent only as this one `sessionId` cookie.
pub async fn resolve_owner_at(
    lease: &WindowLease,
    cookie: Option<String>,
    endpoint: &str,
    timeout: Duration,
    owned: &(dyn Fn() -> bool + Send + Sync),
) -> Option<String> {
    if !lease.current() {
        return None;
    }
    let cookie = cookie.filter(|value| usable_cookie(value))?;
    let (status, body) = tokio::time::timeout(timeout, exchange(endpoint, &cookie, owned))
        .await
        .ok()??;
    let owner = owner_from_response(status, &body)?;
    // The document may have been replaced while the gateway answered.
    lease.current().then_some(owner)
}

/// A cookie value that can be sent verbatim in one header: non-empty visible
/// ASCII with no separators. Anything else is refused before a request is
/// made, so a stored value can never smuggle headers into the request.
fn usable_cookie(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b';' && b != b'"' && b != b',')
}

struct Target {
    addr: SocketAddr,
    host_header: String,
    path: String,
}

/// Parses an `http://host[:port]/path` loopback endpoint. `localhost` is
/// dialled at 127.0.0.1 (the gateway's published address) while the Host
/// header keeps the literal name, as RC3's fetch sent it.
fn target(endpoint: &str) -> Option<Target> {
    let rest = endpoint.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') || host.starts_with('[') => {
            (host, port.parse::<u16>().ok()?)
        }
        _ => (authority, 80),
    };
    let dial_host = if host.eq_ignore_ascii_case("localhost") {
        "127.0.0.1"
    } else {
        host.trim_matches(|c| c == '[' || c == ']')
    };
    let addr = (dial_host, port)
        .to_socket_addrs()
        .ok()?
        .next()
        .or_else(|| format!("{dial_host}:{port}").parse().ok())?;
    Some(Target {
        addr,
        host_header: authority.to_string(),
        path: path.to_string(),
    })
}

/// One plain-HTTP GET on loopback and the (status, body) it came back with.
/// No redirect is followed and no TLS is involved: the gateway is HTTP on
/// this machine only. Chunked bodies are decoded; anything malformed is
/// simply no answer.
async fn exchange(
    endpoint: &str,
    cookie: &str,
    owned: &(dyn Fn() -> bool + Send + Sync),
) -> Option<(u16, Vec<u8>)> {
    let target = target(endpoint)?;
    if !owned() {
        return None;
    }
    let mut stream = tokio::net::TcpStream::connect(target.addr).await.ok()?;
    if !owned() {
        return None;
    }
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nCookie: {SESSION_COOKIE}={cookie}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
        target.path, target.host_header
    );
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() > MAX_BODY_BYTES + 8192 {
            return None;
        }
    }
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> Option<(u16, Vec<u8>)> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?;
    let mut lines = head.split("\r\n");
    let mut parts = lines.next()?.split(' ');
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    let status: u16 = parts.next()?.parse().ok()?;
    let chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.trim().eq_ignore_ascii_case("chunked")
        })
    });
    let body = &raw[split + 4..];
    let body = if chunked {
        decode_chunked(body)?
    } else {
        body.to_vec()
    };
    (body.len() <= MAX_BODY_BYTES).then_some((status, body))
}

fn decode_chunked(mut body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = body.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&body[..line_end]).ok()?;
        let size = usize::from_str_radix(size_text.trim().split(';').next()?, 16).ok()?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        // A chunk size near usize::MAX must not overflow the bounds checks
        // below: checked arithmetic, and a size larger than what remains of
        // the body is malformed, never a slice.
        let end = size.checked_add(2)?;
        if body.len() < end || body.get(size..end) != Some(b"\r\n" as &[u8]) {
            return None;
        }
        out.extend_from_slice(&body[..size]);
        if out.len() > MAX_BODY_BYTES {
            return None;
        }
        body = &body[end..];
    }
}

#[cfg(test)]
mod tests {
    use super::decode_chunked;

    #[test]
    fn an_overflowing_chunk_size_is_none_not_a_panic() {
        assert_eq!(
            decode_chunked(b"ffffffffffffffff\r\nabc\r\n0\r\n\r\n"),
            None
        );
        assert_eq!(decode_chunked(b"ffffffff\r\nabc\r\n"), None);
        // One past what the body holds is malformed too.
        assert_eq!(decode_chunked(b"4\r\nabc\r\n0\r\n\r\n"), None);
    }

    #[test]
    fn a_well_formed_chunked_body_decodes() {
        assert_eq!(
            decode_chunked(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"),
            Some(b"abcde".to_vec())
        );
        assert_eq!(decode_chunked(b"0\r\n\r\n"), Some(Vec::new()));
    }
}
