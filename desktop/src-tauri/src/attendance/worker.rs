// The pinned local coding worker: a Rust port of RC3's
// `assertPinnedWorker`, `attendancePrompt` and `proposeAttendanceEdit`
// (desktop/main.js).
//
// Only qwen2.5-coder:3b with the full pinned digest on 127.0.0.1:11434 may
// propose an edit. The listing check (5 s) runs before every generation
// request (60 s); there is no second provider and no fallback. The model
// only ever selects one of the two reviewed operations from the schema —
// the raw reply is returned as JSON and validated by edit.rs. Briefs,
// prompts and replies are never logged.
//
// Transport is the same minimal loopback HTTP client session.rs uses for
// the gateway: plain HTTP, redirects never followed, Connection: close.

use std::future::Future;
use std::net::{SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const WORKER_ORIGIN: &str = "http://127.0.0.1:11434";
pub const WORKER_NAME: &str = "qwen2.5-coder:3b";
pub const WORKER_DIGEST: &str = "f72c60cabf6237b07f6e632b2c48d533cef25eda2efbd34bed21c5e9c01e6225";
pub const LISTING_TIMEOUT: Duration = Duration::from_secs(5);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const ATTENDANCE_SYSTEM_PROMPT: &str = concat!(
    "Choose the requested attendance view as JSON. Set operation to \"add-status-filter\" ",
    "and status to the attendance status the teacher wants to see when the filter is selected."
);

/// A boxed future returned by the async trait surface of this module.
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The pinned worker could not answer as required. Carries no detail: the
/// caller reports `verification-unavailable` and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkerError;

impl std::fmt::Display for WorkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("pinned local coding worker unavailable")
    }
}

impl std::error::Error for WorkerError {}

/// Asks the pinned worker for one reviewed operation.
pub trait Propose: Send + Sync {
    fn propose(
        &self,
        brief: String,
        feedback: Option<Vec<String>>,
    ) -> BoxFut<'_, Result<Value, WorkerError>>;
}

/// The proposal schema RC3 sends as Ollama's `format`: exactly the two
/// reviewed fields, so a reply outside it is refused rather than staged.
pub fn proposal_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "operation": { "type": "string", "enum": ["add-status-filter"] },
            "status": { "type": "string", "enum": ["absent", "present"] }
        },
        "required": ["operation", "status"],
        "additionalProperties": false
    })
}

/// RC3's ChatML framing, byte for byte: the task carries the brief and the
/// trusted failure identifiers only — never records, snapshot ids or source.
pub fn attendance_prompt(brief: &str, feedback: Option<&[String]>) -> String {
    let identifiers = match feedback {
        Some(ids) if !ids.is_empty() => ids.join("\n"),
        _ => "(none)".to_string(),
    };
    let task = format!("Teacher request:\n{brief}\n\nTrusted failure identifiers:\n{identifiers}");
    format!(
        "<|im_start|>system\n{ATTENDANCE_SYSTEM_PROMPT}<|im_end|>\n\
         <|im_start|>user\n{task}<|im_end|>\n<|im_start|>assistant\n"
    )
}

/// The pinned Ollama worker at `WORKER_ORIGIN` (tests point it at a stub).
#[derive(Clone)]
pub struct PinnedWorker {
    origin: String,
}

impl PinnedWorker {
    pub fn new() -> Self {
        Self {
            origin: WORKER_ORIGIN.to_string(),
        }
    }

    pub fn with_origin(origin: impl Into<String>) -> Self {
        Self {
            origin: origin.into(),
        }
    }

    /// The installed model must be the pinned one, byte for byte. A tag
    /// that merely has the same name is not the reviewed model.
    pub async fn assert_pinned_worker(&self) -> Result<(), WorkerError> {
        let (status, body) =
            exchange(&self.origin, "GET", "/api/tags", None, LISTING_TIMEOUT).await?;
        if !(200..300).contains(&status) {
            return Err(WorkerError);
        }
        let listing: Value = serde_json::from_slice(&body).map_err(|_| WorkerError)?;
        let installed = listing
            .get("models")
            .and_then(Value::as_array)
            .and_then(|models| {
                models
                    .iter()
                    .find(|model| model.get("name").and_then(Value::as_str) == Some(WORKER_NAME))
            });
        if installed
            .and_then(|model| model.get("digest"))
            .and_then(Value::as_str)
            != Some(WORKER_DIGEST)
        {
            return Err(WorkerError);
        }
        Ok(())
    }

    async fn propose_now(
        &self,
        brief: &str,
        feedback: Option<&[String]>,
    ) -> Result<Value, WorkerError> {
        self.assert_pinned_worker().await?;
        let body = json!({
            "model": WORKER_NAME,
            "stream": false,
            "keep_alive": 0,
            "raw": true,
            "prompt": attendance_prompt(brief, feedback),
            "format": proposal_schema(),
            "options": {
                "temperature": 0,
                "seed": 842,
                "num_ctx": 8192,
                "num_predict": 96,
                "stop": ["<|im_end|>"]
            }
        });
        let body = serde_json::to_string(&body).map_err(|_| WorkerError)?;
        let (status, response) = exchange(
            &self.origin,
            "POST",
            "/api/generate",
            Some(&body),
            REQUEST_TIMEOUT,
        )
        .await?;
        if !(200..300).contains(&status) {
            return Err(WorkerError);
        }
        let result: Value = serde_json::from_slice(&response).map_err(|_| WorkerError)?;
        let text = result
            .get("response")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .ok_or(WorkerError)?;
        serde_json::from_str(text).map_err(|_| WorkerError)
    }
}

impl Default for PinnedWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl Propose for PinnedWorker {
    fn propose(
        &self,
        brief: String,
        feedback: Option<Vec<String>>,
    ) -> BoxFut<'_, Result<Value, WorkerError>> {
        let this = self.clone();
        Box::pin(async move { this.propose_now(&brief, feedback.as_deref()).await })
    }
}

struct Target {
    addr: SocketAddr,
    authority: String,
}

fn target(origin: &str) -> Option<Target> {
    let rest = origin.strip_prefix("http://")?;
    let authority = rest.split('/').next()?;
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
        authority: authority.to_string(),
    })
}

/// One plain-HTTP request on loopback and the (status, body) it came back
/// with. No redirect is followed. Any failure is a `WorkerError`.
async fn exchange(
    origin: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), WorkerError> {
    tokio::time::timeout(timeout, exchange_inner(origin, method, path, body))
        .await
        .map_err(|_| WorkerError)?
}

async fn exchange_inner(
    origin: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<(u16, Vec<u8>), WorkerError> {
    let target = target(origin).ok_or(WorkerError)?;
    let mut stream = tokio::net::TcpStream::connect(target.addr)
        .await
        .map_err(|_| WorkerError)?;
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\n",
        target.authority
    );
    if let Some(body) = body {
        request.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    request.push_str("Connection: close\r\n\r\n");
    if let Some(body) = body {
        request.push_str(body);
    }
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|_| WorkerError)?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = stream.read(&mut buf).await.map_err(|_| WorkerError)?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() > MAX_BODY_BYTES + 8192 {
            return Err(WorkerError);
        }
    }
    parse_response(&raw).ok_or(WorkerError)
}

fn parse_response(raw: &[u8]) -> Option<(u16, Vec<u8>)> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?;
    let mut lines = head.split("\r\n");
    let mut parts = lines.next()?.split(' ');
    if !parts.next()?.starts_with("HTTP/1.") {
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
