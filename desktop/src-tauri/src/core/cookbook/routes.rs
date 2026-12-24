// The Cookbook service's HTTP surface, moved from `backend/services/cookbook`
// (FastAPI/uvicorn) into the desktop core.
//
// The paths are the service root: the gateway strips `/cookbook` before
// forwarding, exactly as it stripped it toward the container. Bodies, statuses
// and validation details are FastAPI's, not RC3's: a bare `application/json`
// content type (the gateway's proxy adds the charset), `{"detail": ...}` for
// HTTPException and the framework's own 404/405, and `{"detail": [<pydantic
// error>, ...]}` for anything it validates before the handler runs. The one
// non-FastAPI answer is the 403, which is `core::key::protect`'s and happens
// before the route (or the body) is reached.
//
// The read paths, the validation of the write paths, the serve writes
// (`serve.rs`: selection, configuration, load/unload, removal) and the
// download manager (`downloads.rs`: start/cancel/status live in-process,
// `/downloads` merges live jobs ahead of the persisted history). `POST
// /serve` is the explicit Run: it checks Ollama is reachable (502
// otherwise), then starts a `kind: "serve"` job that registers the largest
// managed GGUF (or the requested `filename`) through `register.rs`.
//
// `/cached` lists only complete managed files: a repo folder holding a
// `.partial` directory or a `*.parts.json` sidecar is still downloading and is
// not offered. `/downloads` flips a persisted non-terminal row to `error` (no
// live worker can still own it after a restart) and reports `local_files` for
// finished downloads. Ollama names go through `identity::display_names`, so a
// single tag keeps RC3's short name and two tags of one base are always shown
// in full.

use std::path::Path as FsPath;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::{delete, get, post};
use serde_json::{Map, Value, json};

use super::downloads::{CancelError, DeleteError, DownloadManager, SAFETENSORS_NOTE, StartError};
use super::fit::{RankOptions, rank_models};
use super::hardware::HardwareCache;
use super::identity;
use super::ollama::OllamaApi;
use super::paths::{valid_include, valid_repo_id};
use super::serve::{self, ServeError};
use super::state::Store;
use crate::core::key;
use crate::gateway::config::Secret;

/// Every route this router serves, as (method, path). The router is built from
/// this table, and the key test walks the same paths with concrete values.
pub const ROUTES: [(&str, &str); 21] = [
    ("GET", "/api"),
    ("GET", "/system"),
    ("GET", "/models"),
    ("GET", "/cached"),
    ("GET", "/downloads"),
    ("GET", "/download/{job_id}"),
    ("POST", "/download"),
    ("POST", "/download/{job_id}/cancel"),
    ("DELETE", "/downloaded/{*repo_id}"),
    ("GET", "/serve/models"),
    ("GET", "/serve/running"),
    ("GET", "/serve/active"),
    ("POST", "/serve/active"),
    ("GET", "/serve/options/schema"),
    ("GET", "/serve/{name}/config"),
    ("POST", "/serve/{name}/config"),
    ("GET", "/serve/{name}/command"),
    ("POST", "/serve/{name}/stop"),
    ("POST", "/serve/{name}/start"),
    ("POST", "/serve"),
    ("DELETE", "/serve/{name}"),
];

/// `app.py:1130`: the status and text an orphaned history row is repaired to.
const ORPHAN_ERROR: &str = "interrupted (service restarted?) — safe to retry, partial files resume";
/// The one backend that runs without a generated command.
const BACKENDS: [&str; 3] = ["ollama", "vllm", "sglang"];
/// The most a body may be before it is refused; FastAPI has no limit of its
/// own, but every Cookbook body is a small JSON object.
const MAX_BODY: usize = 1024 * 1024;

/// Everything the routes read. Built only by `build_cookbook_context`
/// (`cookbook::mod`), so the cache's TTL, timeout and clock have one home.
#[derive(Clone)]
pub struct CookbookContext {
    pub store: Arc<Store>,
    pub hardware: Arc<HardwareCache>,
    pub ollama: Arc<dyn OllamaApi>,
    pub catalog_loaded: bool,
    pub hf_token: Option<Secret>,
    pub downloads: Arc<DownloadManager>,
    pub registrar: Arc<super::register::Registrar>,
}

impl CookbookContext {
    /// Stops admission and cancels every live download worker (bounded
    /// wait), for the stop/folder-switch paths that own this context:
    /// workers must not outlive the state root they write into.
    pub async fn shutdown(&self) -> bool {
        self.downloads.shutdown().await
    }
}

/// The router, wrapped in the service-key check. `GET /api` is the only open
/// route; everything else needs `x-nexus-service-key` before its body is read.
pub fn cookbook_router(context: CookbookContext, key: &Secret) -> Router {
    let mut router: Router<CookbookContext> = Router::new();
    for (method, path) in ROUTES {
        router = mount(router, method, path);
    }
    let router = router
        .with_state(context)
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed);
    key::protect(router, key)
}

/// Add one `ROUTES` entry. An entry without a handler arm is a programming
/// error and fails loudly instead of silently mounting nothing behind the key.
fn mount(router: Router<CookbookContext>, method: &str, path: &str) -> Router<CookbookContext> {
    match (method, path) {
        ("GET", "/api") => router.route(path, get(api)),
        ("GET", "/system") => router.route(path, get(get_system)),
        ("GET", "/models") => router.route(path, get(get_models)),
        ("GET", "/cached") => router.route(path, get(get_cached)),
        ("GET", "/downloads") => router.route(path, get(get_downloads)),
        ("GET", "/download/{job_id}") => router.route(path, get(download_status)),
        ("POST", "/download") => router.route(path, post(start_download)),
        ("POST", "/download/{job_id}/cancel") => router.route(path, post(cancel_download)),
        ("DELETE", "/downloaded/{*repo_id}") => router.route(path, delete(delete_downloaded)),
        ("GET", "/serve/models") => router.route(path, get(serve_models)),
        ("GET", "/serve/running") => router.route(path, get(serve_running)),
        ("GET", "/serve/active") => router.route(path, get(get_active)),
        ("POST", "/serve/active") => router.route(path, post(set_active)),
        ("GET", "/serve/options/schema") => router.route(path, get(options_schema)),
        ("GET", "/serve/{name}/config") => router.route(path, get(get_run_config)),
        ("POST", "/serve/{name}/config") => router.route(path, post(set_run_config)),
        ("GET", "/serve/{name}/command") => router.route(path, get(serve_command)),
        ("POST", "/serve/{name}/stop") => router.route(path, post(stop_served)),
        ("POST", "/serve/{name}/start") => router.route(path, post(start_served)),
        ("POST", "/serve") => router.route(path, post(start_serve)),
        ("DELETE", "/serve/{name}") => router.route(path, delete(delete_served)),
        other => panic!("cookbook route {other:?} has no handler"),
    }
}

// ── Answers ────────────────────────────────────────────────────────────────

/// `res.json` with FastAPI's content type: `application/json`, no charset.
/// uvicorn sends it bare and the gateway's proxy adds `; charset=utf-8` on the
/// way out to a browser, so the answer here must stay bare.
fn json_response(status: StatusCode, value: &Value) -> Response {
    let body = serde_json::to_vec(value).expect("a JSON value serializes");
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

/// `HTTPException(status, detail)`: `{"detail": "<text>"}`.
fn detail_response(status: StatusCode, message: &str) -> Response {
    json_response(status, &json!({"detail": message}))
}

/// A 422 carrying pydantic's error list.
fn validation_response(errors: Vec<Value>) -> Response {
    json_response(StatusCode::UNPROCESSABLE_ENTITY, &json!({"detail": errors}))
}

/// A request body that is not JSON, reported the way FastAPI reports
/// `json.loads` failing. The position is Starlette's byte offset; the parser's
/// own message is kept out of the response body's shape but not out of `ctx`.
fn json_invalid(message: &str) -> Response {
    validation_response(vec![json!({
        "type": "json_invalid",
        "loc": ["body", 0],
        "msg": "JSON decode error",
        "input": {},
        "ctx": {"error": message},
    })])
}

async fn not_found() -> Response {
    detail_response(StatusCode::NOT_FOUND, "Not Found")
}

async fn method_not_allowed() -> Response {
    detail_response(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
}

/// The serve writes' refusals as HTTP: 400 for a request refused outright, 404
/// for an unknown name, 409 with the live candidates when the name is
/// ambiguous or the target moved, 502 when Ollama cannot answer, and 500 only
/// when Cookbook's own state cannot be written.
fn serve_error(error: ServeError) -> Response {
    match error {
        ServeError::BadRequest(message) => detail_response(StatusCode::BAD_REQUEST, &message),
        ServeError::NotFound(requested) => detail_response(
            StatusCode::NOT_FOUND,
            &format!("unknown model: {requested}"),
        ),
        ServeError::Ambiguous {
            requested,
            candidates,
        } => json_response(
            StatusCode::CONFLICT,
            &json!({"detail": {
                "message": format!("ambiguous model name: {requested}"),
                "candidates": candidates,
            }}),
        ),
        ServeError::Changed {
            requested,
            candidates,
        } => json_response(
            StatusCode::CONFLICT,
            &json!({"detail": {
                "message": format!("model changed before the operation: {requested}"),
                "candidates": candidates,
            }}),
        ),
        ServeError::Ollama(error) => detail_response(StatusCode::BAD_GATEWAY, &error.to_string()),
        ServeError::Storage => detail_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not write Cookbook state",
        ),
    }
}

// ── Query strings and FastAPI's scalar parsing ─────────────────────────────

/// The query string as received pairs. FastAPI takes the last occurrence of a
/// repeated key; so does `get`.
struct Query(Vec<(String, String)>);

impl Query {
    fn parse(raw: Option<String>) -> Self {
        Self(
            raw.map(|raw| {
                url::form_urlencoded::parse(raw.as_bytes())
                    .into_owned()
                    .collect()
            })
            .unwrap_or_default(),
        )
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn text(&self, name: &str) -> String {
        self.get(name).unwrap_or("").to_string()
    }
}

/// Python's `int(text)` for the shapes FastAPI's lax int parser accepts:
/// surrounding whitespace, one optional sign, ASCII digits, and single
/// underscores only between digits (`1_0` is ten; `_1`, `1_` and `1__0` are
/// not). A magnitude beyond `i64` saturates to `i64::MIN`/`i64::MAX` instead of
/// failing: every caller only slices or clamps with the value, so the ranking
/// outcome is the same as Python's arbitrary-precision int.
///
/// Non-ASCII digits are refused. The FastAPI/pydantic 2.14 oracle rejects
/// them for query ints too (verified with `?limit=١٠` -> 422), so this is not
/// a divergence in practice; Python's own `int()` would accept them.
fn py_int(text: &str) -> Option<i64> {
    let text = text.trim();
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty() {
        return None;
    }
    let bytes = digits.as_bytes();
    let mut clean = String::with_capacity(bytes.len());
    for (index, byte) in bytes.iter().enumerate() {
        match byte {
            b'0'..=b'9' => clean.push(char::from(*byte)),
            b'_' => {
                let before = index > 0 && bytes[index - 1].is_ascii_digit();
                let after = bytes
                    .get(index + 1)
                    .is_some_and(|next| next.is_ascii_digit());
                if !(before && after) {
                    return None;
                }
            }
            _ => return None,
        }
    }
    // `clean` is ASCII digits only; a parse failure means the magnitude is
    // beyond u128 as well, which saturates the same way.
    let magnitude = clean.parse::<u128>().unwrap_or(u128::MAX);
    if negative {
        if magnitude >= 1u128 << 63 {
            Some(i64::MIN)
        } else {
            Some(-(magnitude as i64))
        }
    } else if magnitude > i64::MAX as u128 {
        Some(i64::MAX)
    } else {
        Some(magnitude as i64)
    }
}

/// Pydantic's bool from a string: `1/true/t/yes/y/on` and
/// `0/false/f/no/n/off`, case-insensitive.
fn py_bool(text: &str) -> Option<bool> {
    match text.to_ascii_lowercase().as_str() {
        "1" | "true" | "t" | "yes" | "y" | "on" => Some(true),
        "0" | "false" | "f" | "no" | "n" | "off" => Some(false),
        _ => None,
    }
}

fn int_parsing(name: &str, input: &str) -> Value {
    json!({
        "type": "int_parsing",
        "loc": ["query", name],
        "msg": "Input should be a valid integer, unable to parse string as an integer",
        "input": input,
    })
}

fn bool_parsing(name: &str, input: &str) -> Value {
    json!({
        "type": "bool_parsing",
        "loc": ["query", name],
        "msg": "Input should be a valid boolean, unable to interpret input",
        "input": input,
    })
}

fn int_param(query: &Query, name: &str) -> Result<Option<i64>, Value> {
    match query.get(name) {
        None => Ok(None),
        Some(text) => py_int(text)
            .map(Some)
            .ok_or_else(|| int_parsing(name, text)),
    }
}

fn bool_param(query: &Query, name: &str) -> Result<Option<bool>, Value> {
    match query.get(name) {
        None => Ok(None),
        Some(text) => py_bool(text)
            .map(Some)
            .ok_or_else(|| bool_parsing(name, text)),
    }
}

fn non_empty(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_string())
}

// ── Request bodies and pydantic's field errors ─────────────────────────────

/// Reads the body the way FastAPI does: empty means "no body"; JSON content
/// types are parsed (a parse failure is the framework's `json_invalid`); any
/// other content type reaches pydantic as text, which then fails the
/// object check.
async fn read_request_body(headers: &HeaderMap, body: Body) -> Result<Option<Value>, Response> {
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
    let bytes = axum::body::to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| json_invalid("the request body could not be read"))?;
    if bytes.is_empty() {
        return Ok(None);
    }
    // FastAPI hands a non-JSON body to pydantic as text, which then fails the
    // object check. `+json` is JSON only under an `application` main type, as
    // Starlette decides it.
    let is_json = media == "application/json"
        || (media.starts_with("application/") && media.ends_with("+json"));
    if is_json {
        return serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| json_invalid(&error.to_string()));
    }
    Ok(Some(Value::String(
        String::from_utf8_lossy(&bytes).into_owned(),
    )))
}

fn missing_body() -> Value {
    json!({"type": "missing", "loc": ["body"], "msg": "Field required", "input": null})
}

fn missing_field(field: &str, input: &Value) -> Value {
    json!({
        "type": "missing",
        "loc": ["body", field],
        "msg": "Field required",
        "input": input,
    })
}

fn string_type(field: &str, input: &Value) -> Value {
    json!({
        "type": "string_type",
        "loc": ["body", field],
        "msg": "Input should be a valid string",
        "input": input,
    })
}

/// The parsed body as an object, or the framework's answer for a missing or
/// non-object body.
fn body_object(parsed: Option<Value>) -> Result<Map<String, Value>, Response> {
    match parsed {
        None => Err(validation_response(vec![missing_body()])),
        Some(Value::Object(map)) => Ok(map),
        Some(other) => Err(validation_response(vec![json!({
            "type": "model_attributes_type",
            "loc": ["body"],
            "msg": "Input should be a valid dictionary or object to extract fields from",
            "input": other,
        })])),
    }
}

fn take_string(
    map: &Map<String, Value>,
    field: &str,
    input: &Value,
    errors: &mut Vec<Value>,
) -> Option<String> {
    match map.get(field) {
        None => {
            errors.push(missing_field(field, input));
            None
        }
        Some(Value::String(text)) => Some(text.clone()),
        Some(other) => {
            errors.push(string_type(field, other));
            None
        }
    }
}

fn take_optional_string(
    map: &Map<String, Value>,
    field: &str,
    errors: &mut Vec<Value>,
) -> Option<String> {
    match map.get(field) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(other) => {
            errors.push(string_type(field, other));
            None
        }
    }
}

/// `port: int` from a JSON value, with pydantic's lax-mode answers: a bool is
/// 0/1, a numeric string follows [`py_int`]'s rules, an integral float is
/// accepted, and the shapes it refuses are `int_type`, `int_parsing` and
/// `int_from_float`.
fn json_int(field: &str, value: &Value) -> Result<i64, Value> {
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => number.as_i64().map_or_else(
            || {
                number
                    .as_f64()
                    .filter(|float| float.is_finite() && float.fract() == 0.0)
                    .map(|float| float as i64)
                    .ok_or_else(|| {
                        json!({
                            "type": "int_from_float",
                            "loc": ["body", field],
                            "msg": "Input should be a valid integer, got a number with a fractional part",
                            "input": number,
                        })
                    })
            },
            Ok,
        ),
        Value::String(text) => py_int(text).ok_or_else(|| {
            json!({
                "type": "int_parsing",
                "loc": ["body", field],
                "msg": "Input should be a valid integer, unable to parse string as an integer",
                "input": text,
            })
        }),
        other => Err(json!({
            "type": "int_type",
            "loc": ["body", field],
            "msg": "Input should be a valid integer",
            "input": other,
        })),
    }
}

// ── Health, hardware, ranking ──────────────────────────────────────────────

async fn api(State(_context): State<CookbookContext>) -> Response {
    json_response(StatusCode::OK, &json!({"msg": "cookbook"}))
}

async fn get_system(State(context): State<CookbookContext>, RawQuery(raw): RawQuery) -> Response {
    let query = Query::parse(raw);
    let fresh = match bool_param(&query, "fresh") {
        Ok(fresh) => fresh.unwrap_or(false),
        Err(error) => return validation_response(vec![error]),
    };
    let system = context.hardware.system(fresh).await;
    json_response(StatusCode::OK, &Value::Object(system))
}

/// The `/models` query, after FastAPI's validation and defaults.
struct ModelsQuery {
    use_case: String,
    sort: String,
    limit: i64,
    search: String,
    quant: String,
    ctx: String,
    gpu_count: String,
    fresh: bool,
    fit_only: bool,
}

/// Parses `/models`' query in the handler's declaration order, so a request
/// with several bad values reports its errors in FastAPI's order.
fn models_query(query: &Query) -> Result<ModelsQuery, Vec<Value>> {
    let mut errors = Vec::new();
    let limit = match int_param(query, "limit") {
        Ok(limit) => limit.unwrap_or(50),
        Err(error) => {
            errors.push(error);
            50
        }
    };
    let fresh = match bool_param(query, "fresh") {
        Ok(fresh) => fresh.unwrap_or(false),
        Err(error) => {
            errors.push(error);
            false
        }
    };
    let fit_only = match bool_param(query, "fit_only") {
        Ok(fit_only) => fit_only.unwrap_or(false),
        Err(error) => {
            errors.push(error);
            false
        }
    };
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(ModelsQuery {
        use_case: query.text("use_case"),
        sort: query.get("sort").unwrap_or("score").to_string(),
        limit,
        search: query.text("search"),
        quant: query.text("quant"),
        ctx: query.text("ctx"),
        gpu_count: query.text("gpu_count"),
        fresh,
        fit_only,
    })
}

async fn get_models(State(context): State<CookbookContext>, RawQuery(raw): RawQuery) -> Response {
    let parsed = match models_query(&Query::parse(raw)) {
        Ok(parsed) => parsed,
        Err(errors) => return validation_response(errors),
    };

    let mut system = context.hardware.system(parsed.fresh).await;
    if let Some(error) = system.get("error").cloned() {
        return json_response(
            StatusCode::OK,
            &json!({"system": system, "models": [], "error": error}),
        );
    }
    if !context.catalog_loaded {
        return json_response(
            StatusCode::OK,
            &json!({"system": system, "models": [], "error": "model catalog missing"}),
        );
    }

    // `gpu_count=0` means "score as if there were no card": the same shape the
    // Windows probe uses for a CPU-only machine (`app.py:401-411`).
    if !parsed.gpu_count.is_empty() {
        let Some(count) = py_int(&parsed.gpu_count) else {
            return detail_response(StatusCode::BAD_REQUEST, "gpu_count must be an integer");
        };
        if count == 0 {
            system.insert("has_gpu".into(), Value::from(false));
            system.insert("gpu_vram_gb".into(), Value::from(0));
            system.insert("gpu_count".into(), Value::from(0));
            system.insert("gpu_only".into(), Value::from(false));
            system.remove("active_group");
        }
    }

    // `ctx` stays a string in the signature, so anything unparsable silently
    // means "no target context" and a parsed value is clamped.
    let target_context = if parsed.ctx.is_empty() {
        None
    } else {
        py_int(&parsed.ctx).map(|value| value.clamp(1024, 1_000_000))
    };

    // Python's `results[:limit]`: a negative limit drops from the end, which a
    // usize cannot express, so the truncation happens after ranking.
    let (rank_limit, drop_tail) = if parsed.limit < 0 {
        (usize::MAX, Some(parsed.limit.unsigned_abs() as usize))
    } else {
        (parsed.limit as usize, None)
    };

    let options = RankOptions {
        use_case: non_empty(&parsed.use_case),
        limit: rank_limit,
        search: non_empty(&parsed.search),
        sort: parsed.sort,
        quant: non_empty(&parsed.quant),
        target_context,
        fit_only: parsed.fit_only,
    };
    let mut rows = rank_models(&system, &options);
    if let Some(tail) = drop_tail {
        rows.truncate(rows.len().saturating_sub(tail));
    }
    json_response(StatusCode::OK, &json!({"system": system, "models": rows}))
}

// ── Managed files and download history ─────────────────────────────────────

/// One managed repo folder as `/cached` and `/downloads` read it: its complete
/// files (with sizes) and whether anything in it proves an unfinished
/// download.
struct FolderScan {
    files: Vec<(std::path::PathBuf, u64)>,
    sidecar: bool,
}

/// Walks a repo folder without following links. `.partial` holds in-progress
/// ranges and `*.parts.json` is a segment sidecar; neither is ever offered as
/// a cached model nor counted as a complete file.
fn scan_folder(dir: &FsPath) -> FolderScan {
    let mut scan = FolderScan {
        files: Vec::new(),
        sidecar: false,
    };
    scan_into(dir, &mut scan);
    scan
}

fn scan_into(dir: &FsPath, scan: &mut FolderScan) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // `DirEntry::file_type` is the entry itself: a junction or symlink is
        // neither a directory nor a file here, so it is skipped.
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if file_type.is_dir() {
            if name.eq_ignore_ascii_case(".partial") {
                scan.sidecar = true;
                continue;
            }
            scan_into(&entry.path(), scan);
        } else if file_type.is_file() {
            if name.to_ascii_lowercase().ends_with(".parts.json") {
                scan.sidecar = true;
                continue;
            }
            // The data file itself is incomplete while its sidecar exists.
            let sidecar = entry.path().with_file_name(format!("{name}.parts.json"));
            if std::fs::symlink_metadata(&sidecar).is_ok() {
                scan.sidecar = true;
                continue;
            }
            let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            scan.files.push((entry.path(), size));
        }
    }
}

fn managed_size(context: &CookbookContext, repo_id: &str) -> u64 {
    match context.store.paths().repo_dir(repo_id) {
        Ok(dir) => scan_folder(&dir).files.iter().map(|(_, size)| size).sum(),
        Err(_) => 0,
    }
}

fn managed_has_complete_file(context: &CookbookContext, repo_id: &str) -> bool {
    match context.store.paths().repo_dir(repo_id) {
        Ok(dir) => !scan_folder(&dir).files.is_empty(),
        Err(_) => false,
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

async fn get_cached(State(context): State<CookbookContext>) -> Response {
    let downloads = context.store.paths().downloads_dir();
    let mut folders: Vec<String> = match std::fs::read_dir(&downloads) {
        Ok(entries) => entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    };
    folders.sort();

    let mut models = Vec::new();
    for folder in folders {
        // `org--name` -> `org/name`, at the FIRST `--` (the mapping task 5
        // made reversible). A folder that does not map back to exactly its own
        // name is not one this code created and is left alone.
        let Some((org, rest)) = folder.split_once("--") else {
            continue;
        };
        let repo_id = format!("{org}/{rest}");
        let Ok(dir) = context.store.paths().repo_dir(&repo_id) else {
            continue;
        };
        if dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            != Some(folder)
        {
            continue;
        }
        let scan = scan_folder(&dir);
        if dir.join(".partial").is_dir() || scan.sidecar {
            continue;
        }
        let size: u64 = scan.files.iter().map(|(_, size)| size).sum();
        let mut ggufs: Vec<(u64, String)> = scan
            .files
            .iter()
            .filter(|(path, _)| is_gguf(path))
            .map(|(path, size)| {
                (
                    *size,
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
            })
            .collect();
        // Python's `sorted(..., key=size, reverse=True)`: stable, largest
        // first.
        ggufs.sort_by_key(|(size, _)| std::cmp::Reverse(*size));
        let gguf_files: Vec<Value> = ggufs
            .into_iter()
            .map(|(_, name)| Value::from(name))
            .collect();
        models.push(json!({
            "repo_id": repo_id,
            "size_bytes": size,
            "gguf_files": gguf_files,
            "location": "cookbook",
        }));
    }
    json_response(StatusCode::OK, &json!({"models": models}))
}

fn is_gguf(path: &FsPath) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("gguf"))
}

async fn get_downloads(State(context): State<CookbookContext>) -> Response {
    let history = context.store.jobs_history().await;
    let mut jobs = context.downloads.snapshots();
    for row in history {
        if row["job_id"].is_string() && jobs.iter().any(|j| j["job_id"] == row["job_id"]) {
            continue;
        }
        let Value::Object(mut job) = row else {
            continue;
        };
        let repo_id = job
            .get("repo_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let kind = job
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        // A persisted non-terminal row cannot still have a worker: no live job
        // carries it, so a restart (or a killed thread) left it behind.
        let status = job
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !matches!(status.as_str(), "done" | "error" | "cancelled") {
            job.insert("status".into(), Value::from("error"));
            job.insert("error".into(), Value::from(ORPHAN_ERROR));
        }
        if kind == "download" && job.get("status").and_then(Value::as_str) == Some("done") {
            // Rows recorded before byte tracking report what is on disk.
            if !truthy(job.get("bytes_total")) {
                let size = managed_size(&context, &repo_id);
                job.insert("bytes_done".into(), Value::from(size));
                job.insert("bytes_total".into(), Value::from(size));
            }
            if !truthy(job.get("ollama_name")) && !truthy(job.get("run_note")) {
                let has_gguf = context
                    .store
                    .paths()
                    .repo_dir(&repo_id)
                    .map(|dir| scan_folder(&dir))
                    .is_ok_and(|scan| scan.files.iter().any(|(path, _)| is_gguf(path)));
                if !has_gguf {
                    job.insert("run_note".into(), Value::from(SAFETENSORS_NOTE));
                }
            }
            let local_files = managed_has_complete_file(&context, &repo_id);
            job.insert("local_files".into(), Value::from(local_files));
        }
        jobs.push(Value::Object(job));
    }
    json_response(
        StatusCode::OK,
        &json!({
            "jobs": jobs,
            "hf_token_configured": context.hf_token.is_some(),
        }),
    )
}

// ── Serve: Ollama models, selection, configuration, commands ───────────────

fn base_name(tag: &str) -> &str {
    tag.split_once(':').map_or(tag, |(base, _)| base)
}

fn entry_text(entry: Option<&Value>, field: &str) -> Value {
    entry
        .and_then(|entry| entry.get(field))
        .filter(|value| value.is_string())
        .cloned()
        .unwrap_or_else(|| Value::from(""))
}

/// One registry field, read from `entry` first and from `fallback` only when
/// `entry` carries no (string) value for it. A config-only full-tag entry
/// therefore does not shadow a uniquely associated legacy short entry's
/// `repo_id`/`gguf`, while a field the full entry does carry still wins.
fn entry_field(entry: Option<&Value>, fallback: Option<&Value>, field: &str) -> Value {
    let value = entry_text(entry, field);
    if value.as_str() == Some("") {
        entry_text(fallback, field)
    } else {
        value
    }
}

async fn serve_models(State(context): State<CookbookContext>) -> Response {
    let registry = context.store.registry().await;
    match context.ollama.tags().await {
        Ok(models) => {
            let names: Vec<String> = models.iter().map(|model| model.name.clone()).collect();
            let mut list = Vec::with_capacity(models.len());
            for (model, (_, shown)) in models.iter().zip(identity::display_names(&names)) {
                let base = base_name(&model.name);
                // A legacy short registry key is attributed only while exactly
                // one live tag has that base: with siblings it must not be
                // copied onto each of them. The attribution is per field: a
                // config-only full entry falls back to the short entry for
                // the fields it does not carry, never the other way round.
                let unique = shown == base;
                let entry = registry.0.get(&model.name);
                let short = if unique { registry.0.get(base) } else { None };
                list.push(json!({
                    "name": shown,
                    "size_bytes": model.size,
                    "repo_id": entry_field(entry, short, "repo_id"),
                    "gguf": entry_field(entry, short, "gguf"),
                    "managed": registry.0.contains_key(&model.name)
                        || (unique && registry.0.contains_key(base)),
                }));
            }
            let reachable = context.ollama.reachable().await;
            json_response(
                StatusCode::OK,
                &json!({"models": list, "ollama_reachable": reachable}),
            )
        }
        Err(_) => {
            // Offline: the registry is still readable state, so it is shown
            // rather than an empty list that hides what is registered.
            let list: Vec<Value> = registry
                .0
                .iter()
                .map(|(name, entry)| {
                    json!({
                        "name": name,
                        "size_bytes": entry.get("size_bytes").and_then(Value::as_u64).unwrap_or(0),
                        "repo_id": entry_text(Some(entry), "repo_id"),
                        "gguf": entry_text(Some(entry), "gguf"),
                        "managed": true,
                    })
                })
                .collect();
            json_response(
                StatusCode::OK,
                &json!({"models": list, "ollama_reachable": false}),
            )
        }
    }
}

async fn serve_running(State(context): State<CookbookContext>) -> Response {
    let loaded = match context.ollama.ps().await {
        Ok(loaded) => loaded,
        // RC3 answered an empty list when the call failed; the UI shows
        // nothing loaded instead of an error banner.
        Err(_) => return json_response(StatusCode::OK, &json!({"models": []})),
    };
    // The same mapping as `/serve/models`: a loaded full tag is shown as the
    // name the list offered. When the tags call fails, RC3's plain split is
    // the fallback. Nothing loaded needs no mapping, so no tags call is made.
    let mapping = if loaded.is_empty() {
        None
    } else {
        match context.ollama.tags().await {
            Ok(tags) => {
                let names: Vec<String> = tags.iter().map(|model| model.name.clone()).collect();
                Some(identity::display_names(&names))
            }
            Err(_) => None,
        }
    };
    let models: Vec<Value> = loaded
        .iter()
        .map(|item| {
            let name = mapping
                .as_ref()
                .and_then(|pairs| {
                    pairs
                        .iter()
                        .find(|(tag, _)| tag == &item.name)
                        .map(|(_, shown)| shown.clone())
                })
                .unwrap_or_else(|| base_name(&item.name).to_string());
            json!({
                "name": name,
                "size_vram": item.size_vram,
                "size": item.size,
                "context_length": item.context_length,
                "expires_at": item.expires_at,
            })
        })
        .collect();
    json_response(StatusCode::OK, &json!({"models": models}))
}

async fn get_active(State(context): State<CookbookContext>) -> Response {
    // `active_model.json` wins; without it the environment's model is the
    // default, and without that the name is empty (case 114).
    let name = context
        .store
        .active()
        .await
        .or_else(|| std::env::var("LOCAL_LLM_MODEL").ok())
        .unwrap_or_default();
    json_response(StatusCode::OK, &json!({"name": name}))
}

async fn set_active(
    State(context): State<CookbookContext>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let parsed = match read_request_body(&headers, body).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let request = match active_request(parsed) {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request.trim().is_empty() {
        return detail_response(StatusCode::BAD_REQUEST, "name is required");
    }
    match serve::set_active(&context, &request).await {
        Ok(name) => json_response(StatusCode::OK, &json!({"ok": true, "name": name})),
        Err(error) => serve_error(error),
    }
}

/// `SetActiveRequest`: one required string, 1 to 200 characters.
fn active_request(parsed: Option<Value>) -> Result<String, Response> {
    let map = body_object(parsed)?;
    let input = Value::Object(map.clone());
    let mut errors = Vec::new();
    let name = take_string(&map, "name", &input, &mut errors);
    if let Some(name) = &name {
        let length = name.chars().count();
        if length < 1 {
            errors.push(json!({
                "type": "string_too_short",
                "loc": ["body", "name"],
                "msg": "String should have at least 1 character",
                "input": name,
                "ctx": {"min_length": 1},
            }));
        } else if length > 200 {
            errors.push(json!({
                "type": "string_too_long",
                "loc": ["body", "name"],
                "msg": "String should have at most 200 characters",
                "input": name,
                "ctx": {"max_length": 200},
            }));
        }
    }
    if !errors.is_empty() {
        return Err(validation_response(errors));
    }
    Ok(name.unwrap_or_default())
}

/// The Run-config UI's flag catalog (`app.py:943-961`). Order, defaults,
/// recommended values and descriptions are the recording's.
fn options_schema_flags() -> Vec<Value> {
    vec![
        json!({"group": "Sampling", "key": "temperature", "type": "number", "default": 0.6, "recommended": 0.6, "llama_flag": "--temp", "desc": "Creativity. Lower = deterministic."}),
        json!({"group": "Sampling", "key": "top_p", "type": "number", "default": 0.95, "recommended": 0.95, "llama_flag": "--top-p", "desc": "Nucleus sampling cutoff."}),
        json!({"group": "Sampling", "key": "top_k", "type": "number", "default": 20, "recommended": 20, "llama_flag": "--top-k", "desc": "Top-K sampling."}),
        json!({"group": "Sampling", "key": "min_p", "type": "number", "default": 0.05, "recommended": 0.05, "llama_flag": "--min-p", "desc": "Minimum token probability."}),
        json!({"group": "Sampling", "key": "repeat_penalty", "type": "number", "default": 1.05, "recommended": 1.05, "llama_flag": "--repeat-penalty", "desc": "Repetition penalty."}),
        json!({"group": "Sampling", "key": "presence_penalty", "type": "number", "default": 0.0, "recommended": 0.0, "llama_flag": "--presence-penalty", "desc": "Presence penalty (0 = off)."}),
        json!({"group": "Sampling", "key": "frequency_penalty", "type": "number", "default": 0.0, "recommended": 0.0, "llama_flag": "--frequency-penalty", "desc": "Frequency penalty (0 = off)."}),
        json!({"group": "Sampling", "key": "seed", "type": "number", "default": -1, "recommended": -1, "llama_flag": "--seed", "desc": "-1 = random each run."}),
        json!({"group": "Sampling", "key": "num_predict", "type": "number", "default": -1, "recommended": -1, "llama_flag": "-n", "desc": "Max tokens to generate (-1 = unlimited)."}),
        json!({"group": "Context & Memory", "key": "num_ctx", "type": "number", "default": 4096, "recommended": 32768, "llama_flag": "--ctx-size", "desc": "Context window. Reloads model on change."}),
        json!({"group": "Context & Memory", "key": "num_batch", "type": "number", "default": 512, "recommended": 512, "llama_flag": "--batch-size", "desc": "Prompt batch size."}),
        json!({"group": "Context & Memory", "key": "num_keep", "type": "number", "default": 4, "recommended": 4, "llama_flag": "--keep", "desc": "Tokens to keep on context shift."}),
        json!({"group": "Context & Memory", "key": "use_mmap", "type": "bool", "default": true, "recommended": true, "llama_flag": "--no-mmap off", "desc": "Memory-map weights (faster load)."}),
        json!({"group": "GPU & Compute", "key": "num_gpu", "type": "number", "default": 999, "recommended": 999, "llama_flag": "--n-gpu-layers", "desc": "Layers on GPU (999 = all)."}),
        json!({"group": "GPU & Compute", "key": "num_thread", "type": "number", "default": 8, "recommended": 8, "llama_flag": "--threads", "desc": "CPU threads."}),
        json!({"group": "GPU & Compute", "key": "main_gpu", "type": "number", "default": 0, "recommended": 0, "llama_flag": "--main-gpu", "desc": "Primary GPU index."}),
        json!({"group": "GPU & Compute", "key": "repeat_last_n", "type": "number", "default": 64, "recommended": 64, "llama_flag": "--repeat-last-n", "desc": "Lookback window for repeat penalty."}),
    ]
}

fn options_schema_backends() -> Vec<Value> {
    vec![
        json!({"id": "ollama", "label": "Ollama (GPU, one-click Run)", "ready": true}),
        json!({"id": "vllm", "label": "vLLM (command preview)", "ready": false, "note": "Needs safetensors weights + vLLM on a CUDA host. We generate the exact command."}),
        json!({"id": "sglang", "label": "SGLang (command preview)", "ready": false, "note": "Needs safetensors weights + SGLang on a CUDA host. We generate the exact command."}),
    ]
}

pub(crate) fn option_defaults() -> Map<String, Value> {
    let mut defaults = Map::new();
    for flag in options_schema_flags() {
        let key = flag["key"].as_str().unwrap_or("").to_string();
        defaults.insert(key, flag["default"].clone());
    }
    defaults
}

/// The option keys the run-config schema knows; anything else a request sends
/// is dropped and reported back as rejected.
pub(crate) fn option_keys() -> Vec<String> {
    options_schema_flags()
        .iter()
        .map(|flag| flag["key"].as_str().unwrap_or("").to_string())
        .collect()
}

async fn options_schema(State(_context): State<CookbookContext>) -> Response {
    json_response(
        StatusCode::OK,
        &json!({
            "flags": options_schema_flags(),
            "backends": options_schema_backends(),
            "port_presets": [8000, 8001, 8080, 11434, 30000],
            "auto_managed": [
                "flash-attn (Ollama: auto → enabled on CUDA)",
                "KV cache q8_0 (Ollama default)",
                "ubatch 512 (Ollama default)",
            ],
        }),
    )
}

/// `_run_config` (`app.py:988-996`): the stored entry's configuration over the
/// schema defaults, resolved by `serve::config` (a short name reads the full
/// saved entry when exactly one live tag matches it).
async fn get_run_config(
    State(context): State<CookbookContext>,
    Path(name): Path<String>,
) -> Response {
    match serve::config(&context, &name).await {
        Ok(config) => json_response(StatusCode::OK, &config),
        Err(error) => serve_error(error),
    }
}

/// `SetRunConfigRequest` (`app.py:731-750`): the backend, the port and the
/// option map, validated before the handler sees them; `serve::set_config`
/// then writes the entry under the full resolved tag.
struct RunConfigRequest {
    backend: String,
    port: i64,
    options: Map<String, Value>,
}

fn run_config_request(parsed: Option<Value>) -> Result<RunConfigRequest, Response> {
    let map = body_object(parsed)?;
    let mut errors = Vec::new();

    let mut backend = "ollama".to_string();
    match map.get("backend") {
        None => {}
        Some(Value::String(text)) => {
            if text.chars().count() > 32 {
                errors.push(json!({
                    "type": "string_too_long",
                    "loc": ["body", "backend"],
                    "msg": "String should have at most 32 characters",
                    "input": text,
                    "ctx": {"max_length": 32},
                }));
            } else if !BACKENDS.contains(&text.to_ascii_lowercase().as_str()) {
                errors.push(json!({
                    "type": "value_error",
                    "loc": ["body", "backend"],
                    "msg": "Value error, backend must be one of ['ollama', 'vllm', 'sglang']",
                    "input": text,
                    "ctx": {"error": {}},
                }));
            } else {
                // RC3 lowercased the backend before storing it (`app.py:1006`).
                backend = text.to_ascii_lowercase();
            }
        }
        Some(other) => errors.push(string_type("backend", other)),
    }

    let mut port = 8000i64;
    match map.get("port") {
        None => {}
        Some(value) => match json_int("port", value) {
            Ok(number) if number < 1 => errors.push(json!({
                "type": "greater_than_equal",
                "loc": ["body", "port"],
                "msg": "Input should be greater than or equal to 1",
                "input": value,
                "ctx": {"ge": 1},
            })),
            Ok(number) if number > 65535 => errors.push(json!({
                "type": "less_than_equal",
                "loc": ["body", "port"],
                "msg": "Input should be less than or equal to 65535",
                "input": value,
                "ctx": {"le": 65535},
            })),
            Ok(number) => port = number,
            Err(error) => errors.push(error),
        },
    }

    let mut options = Map::new();
    match map.get("options") {
        None => {}
        Some(Value::Object(stored)) => options = stored.clone(),
        Some(other) => errors.push(json!({
            "type": "dict_type",
            "loc": ["body", "options"],
            "msg": "Input should be a valid dictionary",
            "input": other,
        })),
    }

    if !errors.is_empty() {
        return Err(validation_response(errors));
    }
    Ok(RunConfigRequest {
        backend,
        port,
        options,
    })
}

async fn set_run_config(
    State(context): State<CookbookContext>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let parsed = match read_request_body(&headers, body).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let request = match run_config_request(parsed) {
        Ok(request) => request,
        Err(response) => return response,
    };
    // The port was validated into 1..=65535 above, so the cast is exact.
    let port = u16::try_from(request.port).unwrap_or(8000);
    match serve::set_config(&context, &name, &request.backend, port, request.options).await {
        Ok((config, rejected)) => json_response(
            StatusCode::OK,
            &json!({"ok": true, "config": config, "rejected": rejected}),
        ),
        Err(error) => serve_error(error),
    }
}

async fn serve_command(
    State(context): State<CookbookContext>,
    Path(name): Path<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let query = Query::parse(raw);
    let port = match int_param(&query, "port") {
        Ok(port) => port.unwrap_or(8000),
        Err(error) => return validation_response(vec![error]),
    };
    // FastAPI lowercases nothing; the handler does (`app.py:1027`).
    let backend = query.get("backend").unwrap_or("vllm").to_ascii_lowercase();
    if backend != "vllm" && backend != "sglang" {
        return detail_response(
            StatusCode::BAD_REQUEST,
            "command preview is for vllm/sglang (ollama runs one-click)",
        );
    }
    let registry = context.store.registry().await;
    let repo_id = registry
        .0
        .get(&name)
        .and_then(|entry| entry.get("repo_id"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| name.clone());
    // The string is inert: nothing runs it, it is only shown and copied.
    let command = if backend == "vllm" {
        format!(
            "pip install vllm  # once, on the CUDA host\nvllm serve {repo_id} --port {port} --gpu-memory-utilization 0.85 --max-model-len 8192 --enforce-eager"
        )
    } else {
        format!(
            "pip install sglang[all]  # once, on the CUDA host\npython -m sglang.launch_server --model-path {repo_id} --port {port} --mem-fraction-static 0.85 --context-length 8192"
        )
    };
    json_response(
        StatusCode::OK,
        &json!({
            "backend": backend,
            "port": port,
            "repo_id": repo_id,
            "command": command,
        }),
    )
}

/// A model name is one or more `/`-separated segments (a namespaced Ollama
/// name such as `hf.co/a/b:Q4_K_M`, percent-encoded by the client) over the
/// registry alphabet. Empty segments (a leading, trailing or doubled `/`),
/// `.`/`..` segments, backslashes and any other character refuse the name
/// before live resolution is attempted.
fn valid_model_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('/').all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
        })
}

async fn delete_served(
    State(context): State<CookbookContext>,
    Path(name): Path<String>,
) -> Response {
    if !valid_model_name(&name) {
        return detail_response(StatusCode::BAD_REQUEST, "invalid model name");
    }
    match serve::remove_registration(&context, &name).await {
        Ok(removed) => {
            let mut body = Map::new();
            body.insert("ok".to_string(), Value::Bool(true));
            if let Value::Object(fields) = removed {
                body.extend(fields);
            }
            json_response(StatusCode::OK, &Value::Object(body))
        }
        Err(error) => serve_error(error),
    }
}

async fn stop_served(State(context): State<CookbookContext>, Path(name): Path<String>) -> Response {
    match serve::stop(&context, &name).await {
        Ok(()) => json_response(StatusCode::OK, &json!({"ok": true, "loaded": false})),
        Err(error) => serve_error(error),
    }
}

async fn start_served(
    State(context): State<CookbookContext>,
    Path(name): Path<String>,
) -> Response {
    match serve::start(&context, &name).await {
        Ok(()) => json_response(StatusCode::OK, &json!({"ok": true, "loaded": true})),
        Err(error) => serve_error(error),
    }
}

// ── Downloads and serve requests ──────────────────────────────────────────

/// `DownloadRequest` (`app.py:76-79`).
struct DownloadRequest {
    repo_id: String,
    include: Option<String>,
    token: Option<String>,
}

// Validation includes the offending object, including for a missing sibling.
// Preserve harmless RC3 inputs while withholding credentials even in nested
// objects and JSON sent as plain text.
// A string is echoed only as the value of its own field, so a bare or array
// string that is not part of a known field never reaches the response.
fn safe_input(value: &Value, field: Option<&str>) -> bool {
    match value {
        Value::Object(map) => map
            .iter()
            .all(|(k, v)| matches!(k.as_str(), "repo_id" | "include") && safe_input(v, Some(k))),
        Value::Array(items) => items.iter().all(|item| safe_input(item, None)),
        Value::String(text) => match field {
            Some("repo_id") => valid_repo_id(text),
            Some("include") => valid_include(text),
            _ => false,
        },
        _ => true,
    }
}

fn download_request(mut parsed: Option<Value>) -> Result<DownloadRequest, Response> {
    if let Some(value) = &mut parsed
        && !value.is_object()
        && !safe_input(value, None)
        && !value
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .is_some_and(|v| v.is_object() && safe_input(&v, None))
    {
        *value = Value::Null;
    }
    let map = body_object(parsed)?;
    let input = Value::Object(map.clone());
    let mut errors = Vec::new();
    let repo_id = take_string(&map, "repo_id", &input, &mut errors);
    let include = take_optional_string(&map, "include", &mut errors);
    let token = take_optional_string(&map, "hf_token", &mut errors);
    if !errors.is_empty() {
        if !safe_input(&input, None) {
            for error in &mut errors {
                error["input"] = Value::Null;
            }
        }
        return Err(validation_response(errors));
    }
    Ok(DownloadRequest {
        repo_id: repo_id.unwrap_or_default(),
        include,
        token,
    })
}

async fn start_download(
    State(context): State<CookbookContext>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let parsed = match read_request_body(&headers, body).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let request = match download_request(parsed) {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request.repo_id.is_empty() || !valid_repo_id(&request.repo_id) {
        return detail_response(
            StatusCode::BAD_REQUEST,
            "Invalid repo_id — must be <org>/<name>",
        );
    }
    if let Some(include) = &request.include
        && !include.is_empty()
        && !valid_include(include)
    {
        return detail_response(StatusCode::BAD_REQUEST, "Invalid include pattern");
    }
    let configured = context.hf_token.as_ref().map(Secret::as_str);
    let token = request
        .token
        .as_deref()
        .filter(|s| !s.is_empty())
        .or(configured);
    match context
        .downloads
        .start(&request.repo_id, request.include.as_deref(), token)
        .await
    {
        Ok(id) => json_response(StatusCode::OK, &json!({"ok":true,"job_id":id})),
        Err(StartError::Invalid(_)) => {
            detail_response(StatusCode::BAD_REQUEST, "Invalid download request")
        }
        Err(StartError::TooMany) => detail_response(
            StatusCode::TOO_MANY_REQUESTS,
            super::downloads::TOO_MANY_DETAIL,
        ),
    }
}

async fn download_status(
    State(context): State<CookbookContext>,
    Path(job_id): Path<String>,
) -> Response {
    match context.downloads.status(&job_id) {
        Some(job) => json_response(StatusCode::OK, &job),
        None => detail_response(StatusCode::NOT_FOUND, "unknown job id"),
    }
}

async fn cancel_download(
    State(context): State<CookbookContext>,
    Path(job_id): Path<String>,
) -> Response {
    match context.downloads.cancel(&job_id).await {
        Ok(value) => json_response(StatusCode::OK, &value),
        Err(CancelError::Unknown) => detail_response(StatusCode::NOT_FOUND, "unknown job id"),
    }
}

async fn delete_downloaded(
    State(context): State<CookbookContext>,
    Path(repo_id): Path<String>,
) -> Response {
    if repo_id.is_empty() || !valid_repo_id(&repo_id) {
        return detail_response(StatusCode::BAD_REQUEST, "Invalid repo_id");
    }
    match context.downloads.delete_repo(&repo_id).await {
        Ok(value) => json_response(StatusCode::OK, &value),
        Err(DeleteError::Running) => detail_response(
            StatusCode::CONFLICT,
            &format!(
                "A download for {repo_id} is still running. Cancel it, wait for it to stop, then delete this repo again."
            ),
        ),
        Err(DeleteError::Invalid) => detail_response(StatusCode::BAD_REQUEST, "Invalid repo_id"),
        Err(DeleteError::Io(_)) => detail_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not remove download",
        ),
    }
}

/// `ServeRequest` (`app.py:721-723`).
struct ServeRequest {
    repo_id: String,
    filename: Option<String>,
}

fn serve_request(parsed: Option<Value>) -> Result<ServeRequest, Response> {
    let map = body_object(parsed)?;
    let input = Value::Object(map.clone());
    let mut errors = Vec::new();
    let repo_id = take_string(&map, "repo_id", &input, &mut errors);
    let filename = take_optional_string(&map, "filename", &mut errors);
    if !errors.is_empty() {
        return Err(validation_response(errors));
    }
    Ok(ServeRequest {
        repo_id: repo_id.unwrap_or_default(),
        filename,
    })
}

async fn start_serve(
    State(context): State<CookbookContext>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let parsed = match read_request_body(&headers, body).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let request = match serve_request(parsed) {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request.repo_id.is_empty() || !valid_repo_id(&request.repo_id) {
        return detail_response(
            StatusCode::BAD_REQUEST,
            "Invalid repo_id — must be <org>/<name>",
        );
    }
    // `_run_serve` refused an unreachable Ollama before any job started.
    if !context.ollama.reachable().await {
        return detail_response(
            StatusCode::BAD_GATEWAY,
            "Ollama not reachable at the configured Ollama address",
        );
    }
    match context
        .downloads
        .start_run(&request.repo_id, request.filename)
        .await
    {
        Ok(job_id) => json_response(StatusCode::OK, &json!({"ok": true, "job_id": job_id})),
        Err(StartError::TooMany) => detail_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many jobs are already running",
        ),
        Err(StartError::Invalid(message)) => detail_response(StatusCode::BAD_REQUEST, &message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "has no handler")]
    fn route_without_handler_arm_fails_loudly() {
        let router: Router<CookbookContext> = Router::new();
        let _ = mount(router, "GET", "/nope");
    }

    #[test]
    fn model_names_allow_namespaced_segments_over_the_registry_alphabet_only() {
        assert!(valid_model_name("qwen2.5-coder:3b"));
        assert!(valid_model_name("cb-demo_q4"));
        assert!(valid_model_name("hf.co/a/b:Q4_K_M"));
        assert!(valid_model_name("hf.co/a/b"));
        assert!(!valid_model_name("bad name"));
        assert!(!valid_model_name(""));
        assert!(!valid_model_name("."));
        assert!(!valid_model_name(".."));
        assert!(!valid_model_name("a/./b"));
        assert!(!valid_model_name("a/../b"));
        assert!(!valid_model_name("a\\b"));
        assert!(!valid_model_name("/a"));
        assert!(!valid_model_name("a/"));
        assert!(!valid_model_name("a//b"));
    }

    #[test]
    fn a_base_name_is_the_part_before_the_tag() {
        assert_eq!(base_name("m:7b"), "m");
        assert_eq!(base_name("m"), "m");
        assert_eq!(base_name("a:b:c"), "a");
    }

    #[test]
    fn py_int_matches_pydantic_lax_strings() {
        assert_eq!(py_int("1_0"), Some(10));
        assert_eq!(py_int("1_000"), Some(1000));
        assert_eq!(py_int("  +7 "), Some(7));
        assert_eq!(py_int("-0"), Some(0));
        assert_eq!(py_int("0002"), Some(2));
        for rejected in ["_1", "1_", "1__0", "", " ", "+", "-", "1.5", "abc", "١٠"] {
            assert_eq!(py_int(rejected), None, "{rejected:?}");
        }
        // Out-of-range values saturate; the ranking outcome is unchanged.
        assert_eq!(py_int("9223372036854775808"), Some(i64::MAX));
        assert_eq!(py_int("-9223372036854775809"), Some(i64::MIN));
        assert_eq!(
            py_int("99999999999999999999999999999999999999999999999999"),
            Some(i64::MAX)
        );
        assert_eq!(
            py_int("-99999999999999999999999999999999999999999999999999"),
            Some(i64::MIN)
        );
    }

    #[test]
    fn py_bool_accepts_every_pydantic_alias() {
        for accepted in ["1", "true", "t", "yes", "y", "on", "TRUE", "Yes", "oN"] {
            assert_eq!(py_bool(accepted), Some(true), "{accepted}");
        }
        for accepted in ["0", "false", "f", "no", "n", "off", "FALSE", "No", "Off"] {
            assert_eq!(py_bool(accepted), Some(false), "{accepted}");
        }
        for rejected in ["maybe", "", "2", "trueish", "۰"] {
            assert_eq!(py_bool(rejected), None, "{rejected}");
        }
    }

    #[test]
    fn json_int_matches_pydantic_lax_numbers() {
        let kind = |value: Value| {
            json_int("port", &value)
                .map_err(|error| error["type"].as_str().expect("an error type").to_string())
        };
        assert_eq!(kind(json!(true)), Ok(1));
        assert_eq!(kind(json!(false)), Ok(0));
        assert_eq!(kind(json!(8000.0)), Ok(8000));
        assert_eq!(kind(json!("8_000")), Ok(8000));
        assert_eq!(kind(json!(" 8080 ")), Ok(8080));
        assert_eq!(kind(json!("9223372036854775808")), Ok(i64::MAX));
        assert_eq!(kind(json!("-9223372036854775809")), Ok(i64::MIN));
        assert_eq!(kind(json!(8000.5)), Err("int_from_float".to_string()));
        assert_eq!(kind(json!("_8000")), Err("int_parsing".to_string()));
        assert_eq!(kind(Value::Null), Err("int_type".to_string()));
        assert_eq!(kind(json!([])), Err("int_type".to_string()));
    }
}
