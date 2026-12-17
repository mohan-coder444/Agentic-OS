use std::time::{Duration, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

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
            // Express's strict parser never hands these values to a route:
            // the body reader answers the parse failure body instead, and
            // the validator's own answer for the value is checked directly.
            let raw = match &request["body"] {
                Value::Null => b"null".to_vec(),
                Value::String(s) => s.clone().into_bytes(),
                other => panic!("{name}: unexpected unreachable body {other}"),
            };
            let outcome = run(method, route, Some(raw), Some("application/json"), params).await;
            assert_eq!(outcome, Outcome::Failed(400, PARSE_FAILED.into()), "{name}");

            let check = route_spec(method, route).0.expect("body route");
            let issues = check(Some(&request["body"])).expect_err(name);
            let want = &entry["response"]["issues"][0];
            assert_eq!(issues[0].path, want["path"].as_str().unwrap(), "{name}");
            assert_eq!(
                issues[0].message,
                want["message"].as_str().unwrap(),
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
        Outcome::Failed(413, r#"{"message":"Request body is too large","code":"PAYLOAD_TOO_LARGE","retryable":false}"#.into())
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
    Router::new()
        .route("/api", get(|| async { "ok" }))
        .route("/x", post(|| async { "ok" }))
        .layer(key::require_service_key(&Secret::new(secret)))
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
