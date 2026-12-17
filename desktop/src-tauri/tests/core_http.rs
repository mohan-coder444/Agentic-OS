use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::Poll;
use std::time::{Duration, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{MethodRouter, get, post};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tower_service::Service;

use nexus_desktop::core::validate::{Issue, Parsed};
use nexus_desktop::core::{cookies, errors, http, key, validate};
use nexus_desktop::gateway::config::Secret;

const FIXTURES: &str = include_str!("../../../rust/stage3/oracle/fixtures.json");
const PARSE_FAILED: &str = r#"{"message":"Invalid input","code":"INVALID_INPUT","retryable":false,"issues":[{"path":"","message":"Body is not valid JSON"}]}"#;
const FORBIDDEN: &str =
    r#"{"message":"You are not allowed to do that.","code":"FORBIDDEN","retryable":false}"#;

type Validator = fn(Option<&Value>) -> Parsed;

#[derive(Debug, PartialEq)]
enum Outcome {
    Valid(Value),
    Failed(u16, String),
}

fn service_key() -> String {
    "k".repeat(43)
}

fn route_spec(method: &str, path: &str) -> (Option<Validator>, bool, usize) {
    match (method, path) {
        ("POST", "/auth/google") => (
            Some(validate::auth_google_login),
            false,
            http::AUTH_JSON_LIMIT,
        ),
        ("POST", "/chat/conversations") => (
            Some(validate::create_conversation),
            false,
            http::CHAT_JSON_LIMIT,
        ),
        ("POST", "/chat/conversations/:id/messages") => {
            (Some(validate::add_message), true, http::CHAT_JSON_LIMIT)
        }
        ("GET", "/chat/conversations/:id/messages") | ("GET", "/chat/builds/:id") => {
            (None, true, http::CHAT_JSON_LIMIT)
        }
        ("POST", "/chat/builds") => (Some(validate::create_build), false, http::CHAT_JSON_LIMIT),
        other => panic!("unknown route {other:?}"),
    }
}

async fn failed(response: axum::response::Response) -> Outcome {
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Outcome::Failed(status, String::from_utf8(bytes.to_vec()).unwrap())
}

/// The pipeline a route runs: read the body under the service's limit,
/// validate the body, then the params, stopping at the first failing part.
async fn run(
    method: &str,
    path: &str,
    body: Option<Vec<u8>>,
    content_type: Option<&str>,
    params: Option<&Value>,
) -> Outcome {
    let (body_check, has_params, limit) = route_spec(method, path);
    let mut headers = HeaderMap::new();
    if let Some(ct) = content_type {
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(ct).unwrap());
    }
    if let Some(bytes) = &body {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(bytes.len()));
    }
    let mut valid = serde_json::Map::new();
    if let Some(check) = body_check {
        let raw = Body::from(body.unwrap_or_default());
        let parsed = match http::read_body(raw, limit, &headers).await {
            Ok(parsed) => parsed,
            Err(response) => return failed(response).await,
        };
        match check(parsed.as_ref()) {
            Ok(value) => {
                valid.insert("body".into(), value);
            }
            Err(issues) => return failed(errors::invalid_input(issues)).await,
        }
    }
    if has_params {
        match validate::params_id(params) {
            Ok(value) => {
                valid.insert("params".into(), value);
            }
            Err(issues) => return failed(errors::invalid_input(issues)).await,
        }
    }
    Outcome::Valid(Value::Object(valid))
}

fn text(value: &Value) -> String {
    serde_json::to_string(value).unwrap()
}

fn request_body(value: &Value) -> Vec<u8> {
    match value.get("__entityTooLargeBytes__").and_then(Value::as_u64) {
        Some(len) => {
            let len = len as usize;
            let mut bytes = b"{".to_vec();
            bytes.resize(len - 1, b' ');
            bytes.push(b'}');
            bytes
        }
        None => serde_json::to_vec(value).unwrap(),
    }
}

fn recorded(path: &str) -> String {
    let full = format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(full)
        .unwrap()
        .trim_end()
        .to_string()
}

fn fixture(name: &str) -> Value {
    let entries: Vec<Value> = serde_json::from_str(FIXTURES).unwrap();
    entries
        .into_iter()
        .find(|entry| entry["name"] == name)
        .unwrap_or_else(|| panic!("fixture {name} missing"))
}

/// The fixture's `response` as compact JSON text. Key order is Node's because
/// the parsed `Value` keeps insertion order: this relies on serde_json's
/// `preserve_order` feature, which mongodb's bson turns on for the crate.
fn fixture_response_text(name: &str) -> String {
    text(&fixture(name)["response"])
}

#[tokio::test]
async fn every_oracle_entry_matches_rc3() {
    let entries: Vec<Value> = serde_json::from_str(FIXTURES).unwrap();
    let mut passed = 0;
    for entry in &entries {
        let name = entry["name"].as_str().unwrap();
        let method = entry["method"].as_str().unwrap();
        let route = entry["route"].as_str().unwrap();
        let request = &entry["request"];
        let params = request.get("params");
        let expected_status = entry["status"].as_u64().unwrap() as u16;

        if entry["reachable"] == Value::Bool(false) {
            // Express's strict parser never hands these values to a route, so
            // the request path answers the parse-failure body. Separately, the
            // validator applied to the value directly must give the fixture's
            // own status and body, because the fixture is Zod's real answer.
            let raw = match &request["body"] {
                Value::Null => b"null".to_vec(),
                Value::String(s) => s.clone().into_bytes(),
                other => panic!("{name}: unexpected unreachable body {other}"),
            };
            let outcome = run(method, route, Some(raw), Some("application/json"), params).await;
            assert_eq!(outcome, Outcome::Failed(400, PARSE_FAILED.into()), "{name}");

            let check = route_spec(method, route).0.expect("body route");
            let issues = check(Some(&request["body"])).expect_err(name);
            let direct = failed(errors::invalid_input(issues)).await;
            assert_eq!(
                direct,
                Outcome::Failed(expected_status, fixture_response_text(name)),
                "{name}"
            );
            passed += 1;
            continue;
        }

        let body = request.get("body").map(request_body);
        let content_type = body.as_ref().map(|_| "application/json");
        match run(method, route, body, content_type, params).await {
            Outcome::Valid(got) => {
                assert_eq!(expected_status, 200, "{name}");
                assert_eq!(text(&got), text(&entry["response"]["valid"]), "{name}");
            }
            Outcome::Failed(status, body) => {
                assert_eq!(status, expected_status, "{name}");
                assert_eq!(body, text(&entry["response"]), "{name}");
            }
        }
        passed += 1;
    }
    println!("oracle entries passing: {passed}/{}", entries.len());
    assert_eq!(passed, entries.len());
}

#[tokio::test]
async fn oracle_chat_body_limit_is_enforced_through_build_too_large() {
    let entry = fixture("build-too-large");
    let raw = request_body(&entry["request"]["body"]);
    assert!(raw.len() > http::CHAT_JSON_LIMIT);
    let outcome = run(
        "POST",
        "/chat/builds",
        Some(raw),
        Some("application/json"),
        None,
    )
    .await;
    assert_eq!(outcome, Outcome::Failed(413, text(&entry["response"])));
}

/// A fixture error body survives parse and serialize byte-identical. This
/// relies on serde_json's `preserve_order` feature (enabled through mongodb's
/// bson): without it, `Value` objects sort their keys and this would
/// serialize as code, issues, message, retryable.
#[test]
fn fixture_error_body_round_trips_byte_identical() {
    let expected = r#"{"message":"Invalid input","code":"INVALID_INPUT","retryable":false,"issues":[{"path":"idToken","message":"Invalid input: expected string, received undefined"}]}"#;
    let parsed: Value = serde_json::from_str(expected).unwrap();
    assert_eq!(serde_json::to_string(&parsed).unwrap(), expected);
    assert_eq!(
        text(&fixture("auth-google-missing-idtoken")["response"]),
        expected
    );
}

#[tokio::test]
async fn recorded_parse_failure_is_the_express_body() {
    let recorded_body = recorded("rust/app-cases-stage3/http/203-auth-google-null-body.body");
    assert_eq!(recorded_body, PARSE_FAILED);
    let outcome = run(
        "POST",
        "/auth/google",
        Some(b"null".to_vec()),
        Some("application/json"),
        None,
    )
    .await;
    assert_eq!(outcome, Outcome::Failed(400, recorded_body));
    let outcome = run(
        "POST",
        "/chat/conversations",
        Some(b"null".to_vec()),
        Some("application/json"),
        None,
    )
    .await;
    assert_eq!(
        outcome,
        Outcome::Failed(
            400,
            recorded("rust/app-cases-stage3/http/207-chat-conversations-create-null-body.body")
        )
    );
}

#[tokio::test]
async fn wrong_content_type_and_missing_body_leave_body_undefined() {
    let undefined = recorded(
        "rust/app-cases-stage3/http/206-chat-conversations-create-wrong-content-type.body",
    );
    let outcome = run(
        "POST",
        "/chat/conversations",
        Some(br#"{"title":"stage3 plain text"}"#.to_vec()),
        Some("text/plain"),
        None,
    )
    .await;
    assert_eq!(outcome, Outcome::Failed(400, undefined.clone()));

    let no_body = recorded("rust/app-cases/http/033-chat-conversations-create-no-body.body");
    assert_eq!(no_body, undefined);
    let outcome = run("POST", "/chat/conversations", None, None, None).await;
    assert_eq!(outcome, Outcome::Failed(400, no_body));
}

#[tokio::test]
async fn urlencoded_body_is_parsed_as_form_fields() {
    let outcome = run(
        "POST",
        "/chat/conversations",
        Some(b"title=stage3+urlencoded".to_vec()),
        Some("application/x-www-form-urlencoded"),
        None,
    )
    .await;
    assert_eq!(
        outcome,
        Outcome::Valid(json!({"body": {"title": "stage3 urlencoded"}}))
    );
}

#[tokio::test]
async fn body_limits_follow_the_service() {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );

    let mut at_limit = br#"{"idToken":"abc"}"#.to_vec();
    at_limit.resize(http::AUTH_JSON_LIMIT, b' ');
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(at_limit.len()));
    assert!(
        http::read_body(Body::from(at_limit), http::AUTH_JSON_LIMIT, &headers)
            .await
            .is_ok()
    );

    let over = vec![b' '; http::AUTH_JSON_LIMIT + 1];
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(over.len()));
    let response = http::read_body(Body::from(over), http::AUTH_JSON_LIMIT, &headers)
        .await
        .unwrap_err();
    assert_eq!(response.status().as_u16(), 413);
    assert_eq!(
        failed(response).await,
        Outcome::Failed(
            413,
            r#"{"message":"Request body is too large","code":"PAYLOAD_TOO_LARGE","retryable":false}"#
                .into()
        )
    );
    assert_eq!(http::CHAT_JSON_LIMIT, 5 * 1024 * 1024);
}

#[test]
fn titles_count_code_points_and_slices_count_utf16_units() {
    assert_eq!(http::utf16_len("😀"), 2);
    assert_eq!(http::utf16_len("abc"), 3);
    assert!(validate::create_conversation(Some(&json!({"title": "😀".repeat(200)}))).is_ok());
    let issues =
        validate::create_conversation(Some(&json!({"title": "😀".repeat(201)}))).unwrap_err();
    assert_eq!(
        issues[0].message,
        "Too big: expected string to have <=200 characters"
    );

    assert_eq!(http::js_slice("😀", 2), "😀");
    assert_eq!(http::js_slice_units("😀", 2), vec![0xD83D, 0xDE00]);
    assert_eq!(http::js_slice("😀a", 1), "\u{FFFD}");
    assert_eq!(
        http::js_json_string(&http::js_slice_units("😀a", 1)),
        r#""\ud83d""#
    );
    assert_eq!(
        http::js_json_string(&http::js_slice_units("😀a", 2)),
        "\"😀\""
    );
}

// Expected strings are `JSON.stringify` output from Node 22.
#[test]
fn js_json_string_matches_json_stringify() {
    let cases = [
        ("a\"b", r#""a\"b""#),
        ("a\\b", r#""a\\b""#),
        ("\n\r\t\u{8}\u{c}", r#""\n\r\t\b\f""#),
        ("\u{1}\u{1f}", r#""\u0001\u001f""#),
        ("\u{2028}\u{2029}", "\"\u{2028}\u{2029}\""),
        ("\u{7f}", "\"\u{7f}\""),
        ("😀", "\"😀\""),
    ];
    for (text, expected) in cases {
        let units: Vec<u16> = text.encode_utf16().collect();
        assert_eq!(http::js_json_string(&units), expected, "{text:?}");
    }
    assert_eq!(http::js_json_string(&[0xD83D]), r#""\ud83d""#);
}

#[test]
fn null_and_string_roots_fail_as_objects() {
    let issues = validate::create_conversation(Some(&Value::Null)).unwrap_err();
    assert_eq!(
        issues,
        vec![Issue {
            path: String::new(),
            message: "Invalid input: expected object, received null".into()
        }]
    );
    let issues = validate::auth_google_login(Some(&json!("hello"))).unwrap_err();
    assert_eq!(
        issues[0].message,
        "Invalid input: expected object, received string"
    );
}

/// A body that counts its polls. The key check must reject the request
/// before the first poll.
fn tracked_body(polled: Arc<AtomicBool>) -> Body {
    let mut sent = false;
    Body::from_stream(futures_util::stream::poll_fn(move |_cx| {
        polled.store(true, Ordering::SeqCst);
        if sent {
            return Poll::Ready(None);
        }
        sent = true;
        Poll::Ready(Some(Ok::<Bytes, std::io::Error>(Bytes::from_static(b"{}"))))
    }))
}

/// A POST route whose handler reads the body with the shared reader and
/// counts its runs.
fn echo_route(hits: Arc<AtomicUsize>) -> MethodRouter {
    post(move |headers: HeaderMap, body: Body| {
        let hits = hits.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            match http::read_body(body, http::CHAT_JSON_LIMIT, &headers).await {
                Ok(_) => (StatusCode::OK, "read").into_response(),
                Err(response) => response,
            }
        }
    })
}

/// The safe shape: every route is added first, then `protect` wraps the
/// finished router.
fn key_app(hits: Arc<AtomicUsize>) -> Router {
    let app = Router::new()
        .route("/api", get(|| async { "ok" }))
        .route("/echo", echo_route(hits));
    key::protect(app, &Secret::new(service_key()))
}

/// The unsafe shape: the layer is applied before `/echo` is added, so the
/// layer does not cover `/echo`.
fn key_app_layer_before_route(hits: Arc<AtomicUsize>) -> Router {
    Router::new()
        .route("/api", get(|| async { "ok" }))
        .layer(key::require_service_key(&Secret::new(service_key())))
        .route("/echo", echo_route(hits))
}

async fn call(app: &mut Router, key: Option<&str>, body: Body) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri("/echo")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, "2");
    if let Some(key) = key {
        builder = builder.header(key::SERVICE_KEY_HEADER, key);
    }
    let response = app.call(builder.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, bytes.to_vec())
}

#[tokio::test]
async fn key_check_runs_before_the_body_is_read() {
    let hits = Arc::new(AtomicUsize::new(0));
    let mut app = key_app(hits.clone());
    let wrong = "j".repeat(43);

    for key in [None, Some(wrong.as_str())] {
        let polled = Arc::new(AtomicBool::new(false));
        let (status, body) = call(&mut app, key, tracked_body(polled.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(String::from_utf8(body).unwrap(), FORBIDDEN);
        assert!(
            !polled.load(Ordering::SeqCst),
            "body polled before the key check"
        );
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "handler ran without the key"
    );

    let polled = Arc::new(AtomicBool::new(false));
    let key = service_key();
    let (status, body) = call(&mut app, Some(&key), tracked_body(polled.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"read");
    assert!(polled.load(Ordering::SeqCst));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

/// RED for the unsafe shape: `/echo` was added after `layer`, so the keyless
/// request reaches the handler. This test passes when the trap is real.
#[tokio::test]
async fn a_route_added_after_the_layer_is_not_protected() {
    let hits = Arc::new(AtomicUsize::new(0));
    let mut app = key_app_layer_before_route(hits.clone());
    let polled = Arc::new(AtomicBool::new(false));
    let (status, _) = call(&mut app, None, tracked_body(polled)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn get_api_is_open_without_a_key() {
    let mut app = key_app(Arc::new(AtomicUsize::new(0)));
    let response = app
        .call(Request::get("/api").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(bytes.as_ref(), b"ok");
}

async fn serve(router: Router) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    port
}

async fn raw(port: u16, method: &str, path: &str, service_key: Option<&str>) -> String {
    let key_header = service_key
        .map(|k| format!("x-nexus-service-key: {k}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\n{key_header}Connection: close\r\n\r\n{{}}"
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

fn gated(secret: &str) -> Router {
    key::protect(
        Router::new()
            .route("/api", get(|| async { "ok" }))
            .route("/x", post(|| async { "ok" })),
        &Secret::new(secret),
    )
}

#[tokio::test]
async fn service_key_gates_everything_but_get_api() {
    let secret = "k".repeat(43);
    let port = serve(gated(&secret)).await;

    let missing = raw(port, "POST", "/x", None).await;
    assert!(missing.starts_with("HTTP/1.1 403"), "{missing}");
    assert!(missing.ends_with(FORBIDDEN), "{missing}");

    let wrong = raw(port, "POST", "/x", Some(&"j".repeat(43))).await;
    assert!(wrong.starts_with("HTTP/1.1 403"), "{wrong}");

    let right = raw(port, "POST", "/x", Some(&secret)).await;
    assert!(right.starts_with("HTTP/1.1 200"), "{right}");

    let open = raw(port, "GET", "/api", None).await;
    assert!(open.starts_with("HTTP/1.1 200"), "{open}");
}

#[tokio::test]
async fn unset_service_key_fails_closed() {
    let port = serve(gated("")).await;
    let attempt = raw(port, "POST", "/x", Some("")).await;
    assert!(attempt.starts_with("HTTP/1.1 403"), "{attempt}");
    let open = raw(port, "GET", "/api", None).await;
    assert!(open.starts_with("HTTP/1.1 200"), "{open}");
}

#[test]
fn cookies_match_express_output() {
    let now = UNIX_EPOCH + Duration::from_secs(1_797_483_558);
    assert_eq!(
        cookies::session_cookie_at("TOKEN", now).to_str().unwrap(),
        "sessionId=TOKEN; Max-Age=604800; Path=/; Expires=Thu, 24 Dec 2026 04:59:18 GMT; HttpOnly; SameSite=Lax"
    );
    let clear = cookies::clear_cookie();
    assert_eq!(
        clear.to_str().unwrap(),
        "sessionId=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT; HttpOnly; SameSite=Lax"
    );
    let recorded_line = recorded("rust/app-cases/http/021-auth-logout-throwaway.toml")
        .lines()
        .find(|line| line.starts_with("set-cookie"))
        .unwrap()
        .to_string();
    assert_eq!(
        recorded_line,
        format!(
            r#"set-cookie = "{}""#,
            clear.to_str().unwrap().replace("00:00:00", "[..]")
        )
    );
}
