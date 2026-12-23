// The host Ollama's read-only API, over loopback only.
//
// RC3 reached Ollama through `OLLAMA_URL` (a compose-provided Docker host
// name). In the desktop app there is no container hop: the server runs on the
// same machine, so the base is always `127.0.0.1` and the constructor takes a
// port, never a host. A client-supplied destination would let a hosted page
// point the app at any address it liked.
//
// Two calls serve the read routes, each with the same timeout Python gave
// httpx: `/api/tags` (registered models) and `/api/ps` (loaded models), plus
// `reachable()` for the `ollama_reachable` field. The three writes are the
// whole of Cookbook's mutation of Ollama — `/api/delete`, and `/api/generate`
// with `keep_alive` 0 (unload) or `"30m"` (load) — over the same loopback
// client, with Python's 30 s / 120 s / 600 s bounds.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::http::Uri;
use futures_util::StreamExt as _;
use http_body_util::{BodyExt as _, Empty, Full};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use serde_json::{Map, Value, json};

use super::BoxFut;

/// `httpx.get(..., timeout=15)` for `/api/tags` and `/api/ps`.
const READ_TIMEOUT: Duration = Duration::from_secs(15);
/// `_ollama_ok`'s shorter probe (`app.py:708`).
const REACHABLE_TIMEOUT: Duration = Duration::from_secs(8);
/// RC3's write bounds: 30 s for a delete, 120 s for an unload (stop) and 600 s
/// for a load (start), which may pull a model from disk into memory.
const DELETE_TIMEOUT: Duration = Duration::from_secs(30);
const UNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const LOAD_TIMEOUT: Duration = Duration::from_secs(600);
/// Blob upload, create and show: RC3's `httpx` calls in `_register_gguf` ran
/// with `timeout=600` (`app.py`), the bound a multi-GB upload needs.
const CREATE_TIMEOUT: Duration = Duration::from_secs(600);
/// The upload chunk size, RC3's 4 MiB (`_CHUNK` in `_register_gguf`).
const UPLOAD_CHUNK: usize = 4 * 1024 * 1024;
/// The largest body we will read. Ollama's answers are a few KiB; a runaway or
/// hostile one is refused at 4 MiB instead of growing without bound.
pub const MAX_BODY: usize = 4 * 1024 * 1024;

/// One model as `/api/tags` reports it: the tag (`model`, else `name`), the
/// size Ollama reports for the tag, and the digest when Ollama includes one.
/// The digest is internal evidence for "same tag, same model"; the public list
/// shapes (`/serve/models`) do not expose it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OllamaModel {
    pub name: String,
    pub size: u64,
    pub digest: Option<String>,
}

/// One loaded model as `/api/ps` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loaded {
    pub name: String,
    pub size_vram: u64,
    pub size: u64,
    pub context_length: u64,
    pub expires_at: String,
}

/// Why an Ollama call did not answer. The read routes treat every variant the
/// same way (offline), but the distinction keeps a bad JSON body from being
/// reported as an unreachable server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OllamaError {
    /// The connection failed or the call timed out.
    Unreachable,
    /// A non-200 answer, with the status.
    Status(u16),
    /// A 200 whose body is not the JSON shape expected.
    Invalid,
}

impl std::fmt::Display for OllamaError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable => formatter.write_str("Ollama is unreachable"),
            Self::Status(status) => write!(formatter, "Ollama answered HTTP {status}"),
            Self::Invalid => formatter.write_str("Ollama answered an unexpected body"),
        }
    }
}

impl std::error::Error for OllamaError {}

/// The surface the routes depend on. Kept as a trait so the router tests run
/// without an Ollama server. The three writes are the whole of Cookbook's
/// mutation of Ollama: unload and load keep the registration, delete removes
/// it through the API only.
pub trait OllamaApi: Send + Sync {
    fn tags(&self) -> BoxFut<'_, Result<Vec<OllamaModel>, OllamaError>>;
    fn ps(&self) -> BoxFut<'_, Result<Vec<Loaded>, OllamaError>>;
    fn reachable(&self) -> BoxFut<'_, bool>;
    /// `DELETE /api/delete`. A 404 means the model is already gone and counts
    /// as success, exactly as `_ollama_purge_model` treated it.
    fn delete(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>>;
    /// `POST /api/generate` with `keep_alive: 0`: unload, registration kept.
    fn unload(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>>;
    /// `POST /api/generate` with `keep_alive: "30m"`: load, registration kept.
    fn load(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>>;
    /// Whether Ollama already holds the blob `digest` (`HEAD /api/blobs/…`):
    /// the upload skip RC3 made (`_register_gguf`'s existence check).
    fn has_blob(&self, digest: &str) -> BoxFut<'_, Result<bool, OllamaError>> {
        let _ = digest;
        Box::pin(async { Err(OllamaError::Unreachable) })
    }
    /// Streams the already-verified file handle to `POST /api/blobs/<digest>`
    /// in 4 MiB chunks, calling `progress` with bytes sent so far and stopping
    /// when `cancelled` reports the job's flag. The caller bounds the upload.
    fn push_blob<'a>(
        &'a self,
        digest: &'a str,
        file: std::fs::File,
        progress: Arc<dyn Fn(u64) + Send + Sync>,
        cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> BoxFut<'a, Result<(), OllamaError>> {
        let _ = (digest, file, progress, cancelled);
        Box::pin(async { Err(OllamaError::Unreachable) })
    }
    /// `POST /api/create` with the file map and run parameters; succeeds only
    /// when the streamed answer carries a `success` status line, as RC3's
    /// `_register_gguf` required.
    fn create(
        &self,
        name: &str,
        files: &[(String, String)],
        parameters: &Map<String, Value>,
    ) -> BoxFut<'_, Result<(), OllamaError>> {
        let _ = (name, files, parameters);
        Box::pin(async { Err(OllamaError::Unreachable) })
    }
    /// `POST /api/show`: the model's modelfile text, whose `FROM` line is the
    /// only proof of which weights a live tag actually holds.
    fn show_modelfile(&self, name: &str) -> BoxFut<'_, Result<String, OllamaError>> {
        let _ = name;
        Box::pin(async { Err(OllamaError::Status(404)) })
    }
    /// The effective `parameters` table returned by `POST /api/show`.
    fn show_parameters(&self, name: &str) -> BoxFut<'_, Result<String, OllamaError>> {
        let _ = name;
        Box::pin(async { Err(OllamaError::Invalid) })
    }
}

/// The real client: plain HTTP/1.1 to `127.0.0.1:<port>` through
/// hyper-util's legacy client (the same client the gateway proxy builds).
/// Responses are bounded by a timeout on connect, headers and body together,
/// and by [`MAX_BODY`] on the body.
pub struct HttpOllama {
    base: Uri,
    timeout: Duration,
}

type GetClient = Client<HttpConnector, Empty<Bytes>>;
type WriteClient = Client<HttpConnector, Full<Bytes>>;
type UploadClient = Client<HttpConnector, axum::body::Body>;

impl HttpOllama {
    /// The default loopback client: the port the configured Ollama listens
    /// on, a 15 s bound on each read, no host parameter.
    pub fn loopback(port: u16) -> Self {
        Self::with_timeout(port, READ_TIMEOUT)
    }

    /// Loopback with an explicit bound, for tests and for a caller that wants
    /// a shorter wait. The host stays `127.0.0.1`.
    pub fn with_timeout(port: u16, timeout: Duration) -> Self {
        let base = format!("http://127.0.0.1:{port}")
            .parse()
            .expect("a loopback base URI is always valid");
        Self { base, timeout }
    }

    fn uri(&self, path: &str) -> Uri {
        // The base's own path is "/" (an authority-only URI normalizes to
        // that), so the request target is rebuilt from the authority instead
        // of concatenated onto the base text.
        let authority = self
            .base
            .authority()
            .expect("the loopback base names an authority")
            .clone();
        Uri::builder()
            .scheme("http")
            .authority(authority)
            .path_and_query(path)
            .build()
            .expect("an Ollama path is a valid request target")
    }

    /// One GET, bounded by `timeout`: the status and the body bytes.
    async fn get(&self, path: &str, timeout: Duration) -> Result<(u16, Vec<u8>), OllamaError> {
        let client: GetClient = Client::builder(TokioExecutor::new()).build(HttpConnector::new());
        let request = hyper::Request::builder()
            .method("GET")
            .uri(self.uri(path))
            .body(Empty::new())
            .map_err(|_| OllamaError::Invalid)?;
        let exchange = async {
            let response = client
                .request(request)
                .await
                .map_err(|_| OllamaError::Unreachable)?;
            let status = response.status().as_u16();
            // Collected by hand so an oversized body is refused while it is
            // read, not after it already sits in memory.
            let mut stream = response.into_body().into_data_stream();
            let mut bytes = Vec::new();
            while let Some(frame) = stream.next().await {
                let frame = frame.map_err(|_| OllamaError::Invalid)?;
                if bytes.len() + frame.len() > MAX_BODY {
                    return Err(OllamaError::Invalid);
                }
                bytes.extend_from_slice(&frame);
            }
            Ok::<_, OllamaError>((status, bytes))
        };
        tokio::time::timeout(timeout, exchange)
            .await
            .map_err(|_| OllamaError::Unreachable)?
    }

    async fn read_json(&self, path: &str) -> Result<Value, OllamaError> {
        let (status, bytes) = self.get(path, self.timeout).await?;
        if status != 200 {
            return Err(OllamaError::Status(status));
        }
        serde_json::from_slice(&bytes).map_err(|_| OllamaError::Invalid)
    }

    /// One request with a JSON body, bounded by `timeout`. Only 200 is success;
    /// every other status is `Status`. The answer body is drained under the
    /// same cap as a read, so a hostile answer cannot grow without bound even
    /// though its content is unused.
    async fn write_json(
        &self,
        method: &str,
        path: &str,
        body: &Value,
        timeout: Duration,
    ) -> Result<(), OllamaError> {
        let client: WriteClient = Client::builder(TokioExecutor::new()).build(HttpConnector::new());
        let payload = serde_json::to_vec(body).map_err(|_| OllamaError::Invalid)?;
        let request = hyper::Request::builder()
            .method(method)
            .uri(self.uri(path))
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(payload)))
            .map_err(|_| OllamaError::Invalid)?;
        let exchange = async {
            let response = client
                .request(request)
                .await
                .map_err(|_| OllamaError::Unreachable)?;
            let status = response.status().as_u16();
            let mut stream = response.into_body().into_data_stream();
            let mut bytes = 0usize;
            while let Some(frame) = stream.next().await {
                let frame = frame.map_err(|_| OllamaError::Invalid)?;
                bytes += frame.len();
                if bytes > MAX_BODY {
                    return Err(OllamaError::Invalid);
                }
            }
            Ok::<_, OllamaError>(status)
        };
        let status = tokio::time::timeout(timeout, exchange)
            .await
            .map_err(|_| OllamaError::Unreachable)??;
        if status != 200 {
            return Err(OllamaError::Status(status));
        }
        Ok(())
    }

    async fn delete_model(&self, name: &str) -> Result<(), OllamaError> {
        let result = self
            .write_json(
                "DELETE",
                "/api/delete",
                &json!({"model": name}),
                DELETE_TIMEOUT,
            )
            .await;
        // `_ollama_purge_model` accepted 404: the model is already gone.
        match result {
            Err(OllamaError::Status(404)) => Ok(()),
            other => other,
        }
    }

    async fn unload_model(&self, name: &str) -> Result<(), OllamaError> {
        self.write_json(
            "POST",
            "/api/generate",
            &json!({"model": name, "keep_alive": 0}),
            UNLOAD_TIMEOUT,
        )
        .await
    }

    async fn load_model(&self, name: &str) -> Result<(), OllamaError> {
        self.write_json(
            "POST",
            "/api/generate",
            &json!({"model": name, "keep_alive": "30m"}),
            LOAD_TIMEOUT,
        )
        .await
    }

    async fn blob_present(&self, digest: &str) -> Result<bool, OllamaError> {
        let client: GetClient = Client::builder(TokioExecutor::new()).build(HttpConnector::new());
        let request = hyper::Request::builder()
            .method("HEAD")
            .uri(self.uri(&format!("/api/blobs/{digest}")))
            .body(Empty::new())
            .map_err(|_| OllamaError::Invalid)?;
        let exchange = async {
            let response = client
                .request(request)
                .await
                .map_err(|_| OllamaError::Unreachable)?;
            Ok::<_, OllamaError>(response.status().as_u16())
        };
        let status = tokio::time::timeout(self.timeout, exchange)
            .await
            .map_err(|_| OllamaError::Unreachable)??;
        match status {
            200 => Ok(true),
            404 => Ok(false),
            other => Err(OllamaError::Status(other)),
        }
    }

    async fn push_blob_file(
        &self,
        digest: &str,
        file: std::fs::File,
        progress: Arc<dyn Fn(u64) + Send + Sync>,
        cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<(), OllamaError> {
        use tokio::io::AsyncReadExt as _;

        struct Upload {
            file: tokio::fs::File,
            buffer: Vec<u8>,
            sent: u64,
            progress: Arc<dyn Fn(u64) + Send + Sync>,
            cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
        }
        let file = tokio::fs::File::from_std(file);
        let state = Upload {
            file,
            buffer: vec![0u8; UPLOAD_CHUNK],
            sent: 0,
            progress,
            cancelled,
        };
        let stream = futures_util::stream::unfold(state, |mut state| async move {
            if (state.cancelled)() {
                return Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "cancelled",
                    )),
                    state,
                ));
            }
            match state.file.read(&mut state.buffer).await {
                Ok(0) => None,
                Ok(read) => {
                    state.sent += read as u64;
                    (state.progress)(state.sent);
                    Some((Ok(Bytes::copy_from_slice(&state.buffer[..read])), state))
                }
                Err(error) => Some((Err(error), state)),
            }
        });
        let client: UploadClient =
            Client::builder(TokioExecutor::new()).build(HttpConnector::new());
        let request = hyper::Request::builder()
            .method("POST")
            .uri(self.uri(&format!("/api/blobs/{digest}")))
            .body(axum::body::Body::from_stream(stream))
            .map_err(|_| OllamaError::Invalid)?;
        let exchange = async {
            let response = client
                .request(request)
                .await
                .map_err(|_| OllamaError::Unreachable)?;
            let status = response.status().as_u16();
            let mut stream = response.into_body().into_data_stream();
            let mut bytes = 0usize;
            while let Some(frame) = stream.next().await {
                let frame = frame.map_err(|_| OllamaError::Invalid)?;
                bytes += frame.len();
                if bytes > MAX_BODY {
                    return Err(OllamaError::Invalid);
                }
            }
            Ok::<_, OllamaError>(status)
        };
        let status = tokio::time::timeout(CREATE_TIMEOUT, exchange)
            .await
            .map_err(|_| OllamaError::Unreachable)??;
        if status != 200 {
            return Err(OllamaError::Status(status));
        }
        Ok(())
    }

    async fn create_model(
        &self,
        name: &str,
        files: &[(String, String)],
        parameters: &Map<String, Value>,
    ) -> Result<(), OllamaError> {
        let mut file_map = Map::new();
        for (filename, digest) in files {
            file_map.insert(filename.clone(), Value::String(digest.clone()));
        }
        let body = json!({
            "model": name,
            "files": Value::Object(file_map),
            "parameters": Value::Object(parameters.clone()),
        });
        let client: WriteClient = Client::builder(TokioExecutor::new()).build(HttpConnector::new());
        let payload = serde_json::to_vec(&body).map_err(|_| OllamaError::Invalid)?;
        let request = hyper::Request::builder()
            .method("POST")
            .uri(self.uri("/api/create"))
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(payload)))
            .map_err(|_| OllamaError::Invalid)?;
        let exchange = async {
            let response = client
                .request(request)
                .await
                .map_err(|_| OllamaError::Unreachable)?;
            let status = response.status().as_u16();
            let mut stream = response.into_body().into_data_stream();
            let mut bytes = Vec::new();
            while let Some(frame) = stream.next().await {
                let frame = frame.map_err(|_| OllamaError::Invalid)?;
                if bytes.len() + frame.len() > MAX_BODY {
                    return Err(OllamaError::Invalid);
                }
                bytes.extend_from_slice(&frame);
            }
            Ok::<_, OllamaError>((status, bytes))
        };
        let (status, bytes) = tokio::time::timeout(CREATE_TIMEOUT, exchange)
            .await
            .map_err(|_| OllamaError::Unreachable)??;
        if status != 200 {
            return Err(OllamaError::Status(status));
        }
        // `/api/create` streams progress lines; only a `success` line counts
        // as created, exactly as RC3's reader required.
        let text = String::from_utf8_lossy(&bytes);
        let succeeded = text.lines().any(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|value| {
                    value
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .as_deref()
                == Some("success")
        });
        if succeeded {
            Ok(())
        } else {
            Err(OllamaError::Invalid)
        }
    }

    async fn show_modelfile_text(&self, name: &str) -> Result<String, OllamaError> {
        Ok(self.show_model(name).await?.0)
    }

    async fn show_model(&self, name: &str) -> Result<(String, String), OllamaError> {
        let client: WriteClient = Client::builder(TokioExecutor::new()).build(HttpConnector::new());
        let payload =
            serde_json::to_vec(&json!({"model": name})).map_err(|_| OllamaError::Invalid)?;
        let request = hyper::Request::builder()
            .method("POST")
            .uri(self.uri("/api/show"))
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(payload)))
            .map_err(|_| OllamaError::Invalid)?;
        let exchange = async {
            let response = client
                .request(request)
                .await
                .map_err(|_| OllamaError::Unreachable)?;
            let status = response.status().as_u16();
            let mut stream = response.into_body().into_data_stream();
            let mut bytes = Vec::new();
            while let Some(frame) = stream.next().await {
                let frame = frame.map_err(|_| OllamaError::Invalid)?;
                if bytes.len() + frame.len() > MAX_BODY {
                    return Err(OllamaError::Invalid);
                }
                bytes.extend_from_slice(&frame);
            }
            Ok::<_, OllamaError>((status, bytes))
        };
        let (status, bytes) = tokio::time::timeout(LOAD_TIMEOUT, exchange)
            .await
            .map_err(|_| OllamaError::Unreachable)??;
        if status != 200 {
            return Err(OllamaError::Status(status));
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| OllamaError::Invalid)?;
        Ok((
            value
                .get("modelfile")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or(OllamaError::Invalid)?,
            value
                .get("parameters")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or(OllamaError::Invalid)?,
        ))
    }

    async fn read_tags(&self) -> Result<Vec<OllamaModel>, OllamaError> {
        let value = self.read_json("/api/tags").await?;
        Ok(entries(&value)
            .iter()
            .filter_map(|entry| {
                Some(OllamaModel {
                    name: model_name(entry)?,
                    size: unsigned(entry.get("size")),
                    digest: entry
                        .get("digest")
                        .and_then(Value::as_str)
                        .filter(|digest| !digest.is_empty())
                        .map(str::to_string),
                })
            })
            .collect())
    }

    async fn read_ps(&self) -> Result<Vec<Loaded>, OllamaError> {
        let value = self.read_json("/api/ps").await?;
        Ok(entries(&value)
            .iter()
            .filter_map(|entry| {
                Some(Loaded {
                    name: model_name(entry)?,
                    size_vram: unsigned(entry.get("size_vram")),
                    size: unsigned(entry.get("size")),
                    context_length: unsigned(entry.get("context_length")),
                    expires_at: entry
                        .get("expires_at")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                })
            })
            .collect())
    }

    async fn is_reachable(&self) -> bool {
        let timeout = REACHABLE_TIMEOUT.min(self.timeout);
        matches!(self.get("/api/tags", timeout).await, Ok((200, _)))
    }
}

impl OllamaApi for HttpOllama {
    fn tags(&self) -> BoxFut<'_, Result<Vec<OllamaModel>, OllamaError>> {
        Box::pin(self.read_tags())
    }

    fn ps(&self) -> BoxFut<'_, Result<Vec<Loaded>, OllamaError>> {
        Box::pin(self.read_ps())
    }

    fn reachable(&self) -> BoxFut<'_, bool> {
        Box::pin(self.is_reachable())
    }

    fn delete(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        let name = name.to_string();
        Box::pin(async move { self.delete_model(&name).await })
    }

    fn unload(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        let name = name.to_string();
        Box::pin(async move { self.unload_model(&name).await })
    }

    fn load(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>> {
        let name = name.to_string();
        Box::pin(async move { self.load_model(&name).await })
    }

    fn has_blob(&self, digest: &str) -> BoxFut<'_, Result<bool, OllamaError>> {
        let digest = digest.to_string();
        Box::pin(async move { self.blob_present(&digest).await })
    }

    fn push_blob<'a>(
        &'a self,
        digest: &'a str,
        file: std::fs::File,
        progress: Arc<dyn Fn(u64) + Send + Sync>,
        cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> BoxFut<'a, Result<(), OllamaError>> {
        let digest = digest.to_string();
        Box::pin(async move {
            self.push_blob_file(&digest, file, progress, cancelled)
                .await
        })
    }

    fn create(
        &self,
        name: &str,
        files: &[(String, String)],
        parameters: &Map<String, Value>,
    ) -> BoxFut<'_, Result<(), OllamaError>> {
        let name = name.to_string();
        let files = files.to_vec();
        let parameters = parameters.clone();
        Box::pin(async move { self.create_model(&name, &files, &parameters).await })
    }

    fn show_modelfile(&self, name: &str) -> BoxFut<'_, Result<String, OllamaError>> {
        let name = name.to_string();
        Box::pin(async move { self.show_modelfile_text(&name).await })
    }

    fn show_parameters(&self, name: &str) -> BoxFut<'_, Result<String, OllamaError>> {
        let name = name.to_string();
        Box::pin(async move {
            self.show_model(&name)
                .await
                .map(|(_, parameters)| parameters)
        })
    }
}

/// `r.json().get("models", [])`, tolerant of a body without the key: no
/// entries rather than an error, as Python's default did.
fn entries(value: &Value) -> &[Value] {
    value
        .get("models")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// `t.get("model") or t.get("name", "")`: `model` wins when it is a non-empty
/// string, `name` is the fallback, and a nameless entry is dropped.
fn model_name(entry: &Value) -> Option<String> {
    let named = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    named("model").or_else(|| named("name"))
}

/// `t.get(key, 0)` for a byte count: an integer stays, an integral float is
/// accepted, anything else reads as 0.
fn unsigned(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::Number(number)) => number
            .as_u64()
            .or_else(|| {
                number
                    .as_f64()
                    .filter(|float| float.is_finite() && *float >= 0.0 && float.fract() == 0.0)
                    .map(|float| float as u64)
            })
            .unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_uri_takes_only_the_port() {
        let ollama = HttpOllama::loopback(11434);
        assert_eq!(
            ollama.uri("/api/tags").to_string(),
            "http://127.0.0.1:11434/api/tags"
        );
    }

    #[test]
    fn names_prefer_model_and_fall_back_to_name() {
        let entry = serde_json::json!({"model": "m:7b", "name": "ignored"});
        assert_eq!(model_name(&entry).as_deref(), Some("m:7b"));
        let entry = serde_json::json!({"model": "", "name": "m:14b"});
        assert_eq!(model_name(&entry).as_deref(), Some("m:14b"));
        let entry = serde_json::json!({"size": 1});
        assert_eq!(model_name(&entry), None);
    }

    #[test]
    fn sizes_accept_integers_and_integral_floats_only() {
        assert_eq!(
            unsigned(Some(&serde_json::json!(4294967296u64))),
            4294967296
        );
        assert_eq!(unsigned(Some(&serde_json::json!(3.0))), 3);
        assert_eq!(unsigned(Some(&serde_json::json!(3.5))), 0);
        assert_eq!(unsigned(Some(&serde_json::json!(-1))), 0);
        assert_eq!(unsigned(None), 0);
    }

    #[test]
    fn a_body_without_models_reads_as_no_entries() {
        assert!(entries(&serde_json::json!({})).is_empty());
        assert!(entries(&serde_json::json!({"models": 1})).is_empty());
        assert_eq!(
            entries(&serde_json::json!({"models": [{"model": "m"}]})).len(),
            1
        );
    }
}
