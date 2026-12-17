use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use futures_util::stream;
use serde_json::{Value, json};
use tower_service::Service;

use nexus_desktop::core::builds::BuildRecord;
use nexus_desktop::core::chat::{ChatState, ChatStore, FakeChatStore, chat_router};
use nexus_desktop::core::conversations::ConversationRecord;
use nexus_desktop::core::errors;
use nexus_desktop::core::messages::{ArtifactRecord, FileRecord, MessageRecord};
use nexus_desktop::core::validate;
use nexus_desktop::gateway::config::Secret;

const SERVICE_KEY: &str = "test-service-key-0123456789abcdef01";
const FIXTURES: &str = include_str!("../../../rust/stage3/oracle/fixtures.json");
const FORBIDDEN: &str =
    r#"{"message":"You are not allowed to do that.","code":"FORBIDDEN","retryable":false}"#;
const NOT_AUTHENTICATED: &str =
    r#"{"message":"Not authenticated","code":"NOT_AUTHENTICATED","retryable":false}"#;
const CONVERSATION_NOT_FOUND: &str =
    r#"{"message":"Conversation not found","code":"NOT_FOUND","retryable":false}"#;
const BUILD_NOT_FOUND: &str =
    r#"{"message":"Build session not found","code":"NOT_FOUND","retryable":false}"#;
const BAD_ID_ISSUE: &str = r#"{"message":"Invalid input","code":"INVALID_INPUT","retryable":false,"issues":[{"path":"id","message":"must be a 24-character hex id"}]}"#;
const INTERNAL: &str =
    r#"{"message":"Something went wrong on the server.","code":"INTERNAL","retryable":false}"#;
const XROLE_INVALID: &str = r#"{"message":"x-role must be user or assistant","code":"INVALID_INPUT","retryable":false,"issues":[{"path":"x-role","message":"must be user or assistant"}]}"#;
const PARSE_FAILED: &str = r#"{"message":"Invalid input","code":"INVALID_INPUT","retryable":false,"issues":[{"path":"","message":"Body is not valid JSON"}]}"#;
const TOO_LARGE: &str =
    r#"{"message":"Request body is too large","code":"PAYLOAD_TOO_LARGE","retryable":false}"#;

fn oid(n: u64) -> String {
    format!("{n:024x}")
}

fn at(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis)
}

fn conv_record(
    id: &str,
    user: &str,
    title: &str,
    created_ms: u64,
    updated_ms: u64,
) -> ConversationRecord {
    ConversationRecord {
        id: id.to_string(),
        user_id: user.to_string(),
        title: title.to_string(),
        created_at: at(created_ms),
        updated_at: at(updated_ms),
        version: 0,
    }
}

fn file_record(name: &str, content: &str) -> FileRecord {
    FileRecord {
        name: name.to_string(),
        content: content.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_record(
    id: &str,
    user: &str,
    title: &str,
    prompt: &str,
    model_used: &str,
    files: Vec<FileRecord>,
    created_ms: u64,
    updated_ms: u64,
) -> BuildRecord {
    BuildRecord {
        id: id.to_string(),
        user_id: user.to_string(),
        title: title.to_string(),
        prompt: prompt.to_string(),
        model_used: model_used.to_string(),
        files,
        created_at: at(created_ms),
        updated_at: at(updated_ms),
        version: 0,
    }
}

fn msg_record(
    id: &str,
    conv: &str,
    role: &str,
    content: &str,
    artifacts: Vec<ArtifactRecord>,
    created_ms: u64,
) -> MessageRecord {
    MessageRecord {
        id: id.to_string(),
        conversation_id: conv.to_string(),
        role: role.to_string(),
        content: content.to_string(),
        artifacts,
        created_at: at(created_ms),
        updated_at: at(created_ms),
        version: 0,
    }
}

struct Harness {
    app: Router,
    store: Arc<FakeChatStore>,
}

fn harness() -> Harness {
    let store = Arc::new(FakeChatStore::new());
    let state = ChatState {
        store: store.clone() as Arc<dyn ChatStore>,
        service_key: Secret::new(SERVICE_KEY),
    };
    Harness {
        app: chat_router(state),
        store,
    }
}

async fn send(
    app: &mut Router,
    method: Method,
    path: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
) -> (StatusCode, HeaderMap, String) {
    let mut builder = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    if !body.is_empty() {
        builder = builder.header(header::CONTENT_LENGTH, body.len());
    }
    let response = app
        .call(builder.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let hdrs = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, hdrs, String::from_utf8(bytes.to_vec()).unwrap())
}

fn key_headers() -> Vec<(String, String)> {
    vec![("x-nexus-service-key".into(), SERVICE_KEY.into())]
}

fn user_headers(user: &str) -> Vec<(String, String)> {
    let mut h = key_headers();
    h.push(("x-user-id".into(), user.into()));
    h
}

fn json_user_headers(user: &str) -> Vec<(String, String)> {
    let mut h = user_headers(user);
    h.push(("content-type".into(), "application/json".into()));
    h
}

fn agent_headers(user: &str, role: Option<&str>) -> Vec<(String, String)> {
    let mut h = json_user_headers(user);
    h.push(("x-from-agent".into(), "true".into()));
    if let Some(role) = role {
        h.push(("x-role".into(), role.into()));
    }
    h
}

fn recorded(path: &str) -> String {
    let full = format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(full)
        .unwrap()
        .trim_end()
        .to_string()
}

fn positions(body: &str, keys: &[&str]) -> Vec<usize> {
    keys.iter()
        .map(|k| {
            body.find(&format!("\"{k}\":"))
                .unwrap_or_else(|| panic!("{k} missing in {body}"))
        })
        .collect()
}

fn assert_increasing(pos: &[usize]) {
    assert!(
        pos.windows(2).all(|w| w[0] < w[1]),
        "key order wrong: {pos:?}"
    );
}

fn titles(body: &str) -> Vec<String> {
    let parsed: Value = serde_json::from_str(body).unwrap();
    parsed["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["title"].as_str().unwrap().to_string())
        .collect()
}

// ---- GET /api, create, list, isolation (030/031/035/036/038) ----------------

#[tokio::test]
async fn api_list_create_and_user_isolation() {
    let h = harness();
    let mut app = h.app.clone();

    // GET /api (030): open without the key, exact recorded text.
    let (status, _, body) = send(&mut app, Method::GET, "/api", &[], vec![]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, recorded("rust/app-cases/http/030-chat-api.body"));
    assert_eq!(body, r#"{"message":"Hello from Chat"}"#);

    // Empty list for A (031).
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/conversations",
        &user_headers("record-a"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/031-chat-conversations-list-empty.body")
    );

    // No x-user-id (key present): 401 NOT_AUTHENTICATED.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/conversations",
        &key_headers(),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, NOT_AUTHENTICATED);

    // Create with {} (035): 201, created key order userId,title,_id,...
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &json_user_headers("record-a"),
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_increasing(&positions(
        &body,
        &["userId", "title", "_id", "createdAt", "updatedAt", "__v"],
    ));
    let parsed: Value = serde_json::from_str(&body).unwrap();
    let conv = &parsed["conversation"];
    assert_eq!(conv["userId"], "record-a");
    assert_eq!(conv["title"], "New chat");
    assert_eq!(conv["__v"], 0);
    let conv_id = conv["_id"].as_str().unwrap().to_string();
    assert_eq!(conv_id.len(), 24);
    assert!(conv_id.bytes().all(|b| b.is_ascii_hexdigit()));
    for key in ["createdAt", "updatedAt"] {
        let text = conv[key].as_str().unwrap();
        assert_eq!(text.len(), 24, "{key}={text}");
        assert_eq!(text.as_bytes()[19], b'.', "{key}={text}");
        assert!(text.ends_with('Z'));
    }

    // List (036): stored/read-back key order _id,userId,title,... same doc.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/conversations",
        &user_headers("record-a"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_increasing(&positions(
        &body,
        &["_id", "userId", "title", "createdAt", "updatedAt", "__v"],
    ));
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["conversations"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["conversations"][0]["_id"], conv_id);
    assert_eq!(parsed["conversations"][0]["title"], "New chat");

    // B's list is empty (038); a forged B header with the key only ever
    // returns B's own data (037 direct-service semantics).
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/conversations",
        &user_headers("record-b"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/038-chat-conversations-list-as-b-empty.body")
    );

    // Empty-string title falls back to "New chat" (`title || "New chat"`).
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &json_user_headers("record-a"),
        br#"{"title":""}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["conversation"]["title"], "New chat");

    // Unknown fields stripped: a forged userId in the body is dropped.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &json_user_headers("record-a"),
        br#"{"title":"t","userId":"attacker"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["conversation"]["userId"], "record-a");
    assert_eq!(parsed["conversation"]["title"], "t");
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/conversations",
        &user_headers("attacker"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, r#"{"conversations":[]}"#);
}

// ---- create validation (033/034/205/206/207/208/209/210) ---------------------

#[tokio::test]
async fn create_conversation_validation_matches_recordings() {
    let h = harness();
    let mut app = h.app.clone();
    let user = "record-a";

    // No body at all (033): expected object, received undefined.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/033-chat-conversations-create-no-body.body")
    );

    // Title of wrong type (034).
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &json_user_headers(user),
        br#"{"title":5}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/034-chat-conversations-create-invalid-title.body")
    );

    // Title of 201 code points (210).
    let long_title = "x".repeat(201);
    let payload = serde_json::to_vec(&json!({"title": long_title})).unwrap();
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &json_user_headers(user),
        payload,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases-stage3/http/210-chat-conversations-create-title-201.body")
    );

    // 101 code points but 201 UTF-16 units (100 emoji + x): valid (209).
    let emoji_title = format!("{}x", "😀".repeat(100));
    assert_eq!(emoji_title.chars().count(), 101);
    let payload = serde_json::to_vec(&json!({"title": emoji_title})).unwrap();
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &json_user_headers(user),
        payload,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["conversation"]["title"], emoji_title);

    // 201 emoji code points: too big.
    let payload = serde_json::to_vec(&json!({"title": "😀".repeat(201)})).unwrap();
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &json_user_headers(user),
        payload,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("Too big: expected string to have <=200 characters"));

    // Wrong content type (206): body is undefined.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("x-user-id".into(), user.into()),
            ("content-type".into(), "text/plain".into()),
        ],
        br#"{"title":"stage3 plain text"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded(
            "rust/app-cases-stage3/http/206-chat-conversations-create-wrong-content-type.body"
        )
    );

    // `null` JSON root (207): strict parser refuses before validation.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &json_user_headers(user),
        b"null".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases-stage3/http/207-chat-conversations-create-null-body.body")
    );

    // Malformed JSON: same parse-failed body.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &json_user_headers(user),
        b"{oops".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, PARSE_FAILED);

    // URL-encoded body (205): parsed as form fields.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("x-user-id".into(), user.into()),
            (
                "content-type".into(),
                "application/x-www-form-urlencoded".into(),
            ),
        ],
        b"title=stage3+urlencoded".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["conversation"]["title"], "stage3 urlencoded");

    // Unicode title round-trips (208).
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &json_user_headers(user),
        serde_json::to_vec(&json!({"title": "café ☕ stage3"})).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["conversation"]["title"], "café ☕ stage3");

    // Declared length over the 5 MB chat limit: 413 before the body is read.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("x-user-id".into(), user.into()),
            ("content-type".into(), "application/json".into()),
            ("content-length".into(), "5242881".into()),
        ],
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(body, TOO_LARGE);
}

// ---- messages list (039/040/041) ---------------------------------------------

#[tokio::test]
async fn messages_list_order_and_id_validation() {
    let h = harness();
    let mut app = h.app.clone();
    let conv_id = oid(0xa1);
    h.store.insert_conversation(conv_record(
        &conv_id,
        "record-a",
        "New chat",
        1_700_000_000_000,
        1_700_000_000_000,
    ));
    // Inserted out of order; the route sorts by createdAt ascending.
    h.store.insert_message(msg_record(
        &oid(0xb2),
        &conv_id,
        "assistant",
        "second",
        vec![],
        1_700_000_002_000,
    ));
    h.store.insert_message(msg_record(
        &oid(0xb1),
        &conv_id,
        "user",
        "first",
        vec![],
        1_700_000_001_000,
    ));

    let path = format!("/conversations/{conv_id}/messages");
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        &path,
        &user_headers("record-a"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_increasing(&positions(
        &body,
        &[
            "_id",
            "conversationId",
            "role",
            "content",
            "artifacts",
            "createdAt",
            "updatedAt",
            "__v",
        ],
    ));
    let parsed: Value = serde_json::from_str(&body).unwrap();
    let contents: Vec<&str> = parsed["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(contents, vec!["first", "second"]);
    assert_eq!(parsed["messages"][0]["role"], "user");
    assert_eq!(parsed["messages"][0]["artifacts"], json!([]));
    assert_eq!(parsed["messages"][0]["conversationId"], conv_id);

    // Uppercase hex id resolves to the same conversation.
    let upper = format!("/conversations/{}/messages", conv_id.to_uppercase());
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        &upper,
        &user_headers("record-a"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Empty conversation (039).
    let empty_id = oid(0xa9);
    h.store.insert_conversation(conv_record(
        &empty_id,
        "record-a",
        "New chat",
        1_700_000_000_000,
        1_700_000_000_000,
    ));
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        &format!("/conversations/{empty_id}/messages"),
        &user_headers("record-a"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/039-chat-messages-list.body")
    );

    // Bad id (040).
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/conversations/abc/messages",
        &user_headers("record-a"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/040-chat-messages-list-bad-id.body")
    );

    // Unknown id (041) and another user's id: both 404 with the same body.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/conversations/000000000000000000000000/messages",
        &user_headers("record-a"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/041-chat-messages-list-not-found.body")
    );
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        &path,
        &user_headers("record-b"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, CONVERSATION_NOT_FOUND);

    // No x-user-id: 401 (after params validation).
    let (status, _, body) = send(&mut app, Method::GET, &path, &key_headers(), vec![]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, NOT_AUTHENTICATED);
}

// ---- add message: gates and validation (042/043/044) --------------------------

#[tokio::test]
async fn add_message_agent_gate_role_and_validation() {
    let h = harness();
    let mut app = h.app.clone();
    let conv_id = oid(0xa1);
    h.store.insert_conversation(conv_record(
        &conv_id,
        "record-a",
        "New chat",
        1_700_000_000_000,
        1_700_000_000_000,
    ));
    let path = format!("/conversations/{conv_id}/messages");

    // From a browser (no x-from-agent) (042).
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        &path,
        &json_user_headers("record-a"),
        br#"{"content":"hi"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/042-chat-messages-add-from-browser.body")
    );
    assert!(h.store.messages_of(&conv_id).is_empty());

    // Invalid body (043): validation runs before the agent/user checks.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        &path,
        &json_user_headers("record-a"),
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/043-chat-messages-add-invalid.body")
    );

    // Bad id with a valid body (044).
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations/abc/messages",
        &agent_headers("record-a", None),
        br#"{"content":"hi"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/044-chat-messages-add-bad-id.body")
    );

    // Both bad: the body's issue wins (validate checks body before params).
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations/abc/messages",
        &agent_headers("record-a", None),
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        r#"{"message":"Invalid input","code":"INVALID_INPUT","retryable":false,"issues":[{"path":"content","message":"Invalid input: expected string, received undefined"}]}"#
    );

    // x-role other than user/assistant: RC3's custom 400 body.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        &path,
        &agent_headers("record-a", Some("system")),
        br#"{"content":"hi"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, XROLE_INVALID);
    assert!(h.store.messages_of(&conv_id).is_empty());

    // No x-user-id: 401 even for the agent.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        &path,
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("content-type".into(), "application/json".into()),
            ("x-from-agent".into(), "true".into()),
        ],
        br#"{"content":"hi"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, NOT_AUTHENTICATED);

    // Unknown conversation for the agent: 404.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/conversations/000000000000000000000000/messages",
        &agent_headers("record-a", None),
        br#"{"content":"hi"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, CONVERSATION_NOT_FOUND);

    // Another user's conversation: 404, nothing written.
    let (status, _, _body) = send(
        &mut app,
        Method::POST,
        &path,
        &agent_headers("record-b", None),
        br#"{"content":"hi"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(h.store.messages_of(&conv_id).is_empty());
}

// ---- add message: success, artifacts, retitle --------------------------------

#[tokio::test]
async fn add_message_success_artifacts_and_retitle() {
    let h = harness();
    let mut app = h.app.clone();
    let conv_id = oid(0xa1);
    h.store.insert_conversation(conv_record(
        &conv_id,
        "record-a",
        "New chat",
        1_700_000_000_000,
        1_700_000_000_000,
    ));
    let path = format!("/conversations/{conv_id}/messages");

    // Default role is user; short content retitles a "New chat".
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        &path,
        &agent_headers("record-a", None),
        br#"{"content":"hello short"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_increasing(&positions(
        &body,
        &[
            "conversationId",
            "role",
            "content",
            "artifacts",
            "_id",
            "createdAt",
            "updatedAt",
            "__v",
        ],
    ));
    let parsed: Value = serde_json::from_str(&body).unwrap();
    let msg = &parsed["userMsg"];
    assert_eq!(msg["role"], "user");
    assert_eq!(msg["content"], "hello short");
    assert_eq!(msg["artifacts"], json!([]));
    assert_eq!(msg["conversationId"], conv_id);
    assert_eq!(msg["__v"], 0);
    let stored = h.store.conversation(&conv_id).unwrap();
    assert_eq!(stored.title, "hello short");
    assert!(
        stored.updated_at > at(1_700_000_000_000),
        "updatedAt must move"
    );

    // Assistant messages keep artifacts; an artifact without files gets
    // files: [] (Mongoose default, Task 1 ruling) and no _id/id keys appear.
    let payload = json!({
        "content": "here is your site",
        "artifacts": [
            {"id": 1, "type": "project", "files": [{"name": "index.html", "content": "<p>x</p>"}]},
            {"type": "project"}
        ]
    });
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        &path,
        &agent_headers("record-a", Some("assistant")),
        serde_json::to_vec(&payload).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    let artifacts = parsed["userMsg"]["artifacts"].as_array().unwrap();
    assert_eq!(artifacts[0]["id"], 1);
    assert_eq!(artifacts[0]["type"], "project");
    assert_eq!(artifacts[0]["files"][0]["name"], "index.html");
    assert_eq!(artifacts[0]["files"][0]["content"], "<p>x</p>");
    assert_eq!(artifacts[1]["files"], json!([]));
    assert!(artifacts[1].get("id").is_none());
    assert!(artifacts[0].get("_id").is_none());
    assert!(artifacts[1].get("_id").is_none());
    // The second (assistant) message must not retitle again to its content:
    // the title was already moved by the first message and stays put.
    let stored = h.store.conversation(&conv_id).unwrap();
    assert_eq!(stored.title, "hello short");

    // Read back: same artifacts, files present everywhere.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        &path,
        &user_headers("record-a"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["messages"].as_array().unwrap().len(), 2);
    assert_eq!(parsed["messages"][1]["artifacts"][1]["files"], json!([]));

    // Retitle rules on fresh "New chat" conversations.
    let fresh = |n: u64| {
        let id = oid(0xc0 + n);
        h.store.insert_conversation(conv_record(
            &id,
            "record-a",
            "New chat",
            1_700_000_000_000,
            1_700_000_000_000,
        ));
        id
    };

    // Assistant role never retitles.
    let id = fresh(1);
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        &format!("/conversations/{id}/messages"),
        &agent_headers("record-a", Some("assistant")),
        br#"{"content":"short reply"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(h.store.conversation(&id).unwrap().title, "New chat");

    // Exactly 50 UTF-16 units: not < 50, no retitle.
    let id = fresh(2);
    let fifty = "x".repeat(50);
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        &format!("/conversations/{id}/messages"),
        &agent_headers("record-a", None),
        serde_json::to_vec(&json!({"content": fifty})).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(h.store.conversation(&id).unwrap().title, "New chat");

    // 49 units (24 emoji = 48 units + x): retitles to the whole content.
    let id = fresh(3);
    let content49 = format!("{}x", "😀".repeat(24));
    assert_eq!(content49.encode_utf16().count(), 49);
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        &format!("/conversations/{id}/messages"),
        &agent_headers("record-a", None),
        serde_json::to_vec(&json!({"content": content49})).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(h.store.conversation(&id).unwrap().title, content49);

    // 25 emoji = 50 units: no retitle.
    let id = fresh(4);
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        &format!("/conversations/{id}/messages"),
        &agent_headers("record-a", None),
        serde_json::to_vec(&json!({"content": "😀".repeat(25)})).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(h.store.conversation(&id).unwrap().title, "New chat");

    // An already-titled conversation keeps its title.
    let id = oid(0xd1);
    h.store.insert_conversation(conv_record(
        &id,
        "record-a",
        "stage3 alpha",
        1_700_000_000_000,
        1_700_000_000_000,
    ));
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        &format!("/conversations/{id}/messages"),
        &agent_headers("record-a", None),
        br#"{"content":"another prompt"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let stored = h.store.conversation(&id).unwrap();
    assert_eq!(stored.title, "stage3 alpha");
    assert!(stored.updated_at > at(1_700_000_000_000));
}

// ---- delete (045/046/047/048) --------------------------------------------------

#[tokio::test]
async fn delete_conversation_flow() {
    let h = harness();
    let mut app = h.app.clone();
    let conv_id = oid(0xa1);
    h.store.insert_conversation(conv_record(
        &conv_id,
        "record-a",
        "New chat",
        1_700_000_000_000,
        1_700_000_000_000,
    ));
    h.store.insert_message(msg_record(
        &oid(0xb1),
        &conv_id,
        "user",
        "hi",
        vec![],
        1_700_000_001_000,
    ));
    let path = format!("/conversations/{conv_id}");

    // Bad id (046).
    let (status, _, body) = send(
        &mut app,
        Method::DELETE,
        "/conversations/abc",
        &user_headers("record-a"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/046-chat-conversations-delete-bad-id.body")
    );

    // Another user (045): 404 and nothing is removed.
    let (status, _, body) = send(
        &mut app,
        Method::DELETE,
        &path,
        &user_headers("record-b"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/045-chat-conversations-delete-as-b.body")
    );
    assert!(h.store.conversation(&conv_id).is_some());
    assert_eq!(h.store.messages_of(&conv_id).len(), 1);

    // Own delete (047): exact body, messages first then the conversation.
    let (status, _, body) = send(
        &mut app,
        Method::DELETE,
        &path,
        &user_headers("record-a"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        format!(r#"{{"message":"Deleted","conversationId":"{conv_id}"}}"#)
    );
    assert!(h.store.conversation(&conv_id).is_none());
    assert!(h.store.messages_of(&conv_id).is_empty());

    // Again (048): 404.
    let (status, _, body) = send(
        &mut app,
        Method::DELETE,
        &path,
        &user_headers("record-a"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/048-chat-conversations-delete-again.body")
    );

    // An uppercase id deletes too, and the answer carries the canonical
    // (lowercase) id from the stored document, as RC3's `conv._id` does.
    let other_id = oid(0xa5);
    h.store.insert_conversation(conv_record(
        &other_id,
        "record-a",
        "New chat",
        1_700_000_000_000,
        1_700_000_000_000,
    ));
    let (status, _, body) = send(
        &mut app,
        Method::DELETE,
        &format!("/conversations/{}", other_id.to_uppercase()),
        &user_headers("record-a"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        format!(r#"{{"message":"Deleted","conversationId":"{other_id}"}}"#)
    );
}

// ---- list ordering after touch/retitle (217/219/220/221/222/223/224) ----------

#[tokio::test]
async fn list_ordering_after_touch_and_retitle() {
    let h = harness();
    let mut app = h.app.clone();
    let user = "record-b";
    let alpha = oid(0xa1);
    let beta = oid(0xa2);
    let third = oid(0xa3);
    let fourth = oid(0xa4);
    h.store.insert_conversation(conv_record(
        &alpha,
        user,
        "stage3 alpha",
        1_700_000_000_000,
        1_700_000_001_000,
    ));
    h.store.insert_conversation(conv_record(
        &beta,
        user,
        "stage3 beta",
        1_700_000_000_000,
        1_700_000_002_000,
    ));
    h.store.insert_conversation(conv_record(
        &third,
        user,
        "New chat",
        1_700_000_000_000,
        1_700_000_003_000,
    ));
    h.store.insert_conversation(conv_record(
        &fourth,
        user,
        "New chat",
        1_700_000_000_000,
        1_700_000_004_000,
    ));

    // Seeded list (217): updatedAt descending.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/conversations",
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        titles(&body),
        vec!["New chat", "New chat", "stage3 beta", "stage3 alpha"]
    );

    // Touch alpha with a user message (218): it jumps to the front (219).
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        &format!("/conversations/{alpha}/messages"),
        &agent_headers(user, None),
        br#"{"content":"stage3 alpha touch"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/conversations",
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        titles(&body),
        vec!["stage3 alpha", "New chat", "New chat", "stage3 beta"]
    );

    // Retitle the third conversation (220), then list its messages (221).
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        &format!("/conversations/{third}/messages"),
        &agent_headers(user, None),
        br#"{"content":"stage3 retitle please"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        &format!("/conversations/{third}/messages"),
        &agent_headers(user, Some("assistant")),
        br#"{"content":"stub:83c7017aa4b3"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        &format!("/conversations/{third}/messages"),
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    let pairs: Vec<(&str, &str)> = parsed["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["role"].as_str().unwrap(), m["content"].as_str().unwrap()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("user", "stage3 retitle please"),
            ("assistant", "stub:83c7017aa4b3")
        ]
    );

    // Exactly-50-unit prompt on the fourth conversation (222/223): no retitle.
    let fifty_prompt = "stage3 fifty-unit prompt that must not retitle!xxx";
    assert_eq!(fifty_prompt.encode_utf16().count(), 50);
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        &format!("/conversations/{fourth}/messages"),
        &agent_headers(user, None),
        serde_json::to_vec(&json!({"content": fifty_prompt})).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(h.store.conversation(&fourth).unwrap().title, "New chat");

    // Final list (224): fourth touched last, then the retitled third.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/conversations",
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        titles(&body),
        vec![
            "New chat",
            "stage3 retitle please",
            "stage3 alpha",
            "stage3 beta"
        ]
    );
}

// ---- store failure: 500 INTERNAL on every handler ------------------------------

#[tokio::test]
async fn store_failure_answers_internal_on_every_route() {
    let h = harness();
    let mut app = h.app.clone();
    let conv_id = oid(0xa1);
    h.store.insert_conversation(conv_record(
        &conv_id,
        "record-a",
        "New chat",
        1_700_000_000_000,
        1_700_000_000_000,
    ));
    let build_id = oid(0xe6);
    h.store.insert_build(build_record(
        &build_id,
        "record-a",
        "b",
        "p",
        "auto",
        vec![],
        1_700_000_000_000,
        1_700_000_000_000,
    ));
    h.store.set_fail(true);

    type Case = (Method, String, Vec<(String, String)>, Vec<u8>);
    let cases: Vec<Case> = vec![
        (
            Method::GET,
            "/conversations".into(),
            user_headers("record-a"),
            vec![],
        ),
        (
            Method::POST,
            "/conversations".into(),
            json_user_headers("record-a"),
            b"{}".to_vec(),
        ),
        (
            Method::GET,
            format!("/conversations/{conv_id}/messages"),
            user_headers("record-a"),
            vec![],
        ),
        (
            Method::POST,
            format!("/conversations/{conv_id}/messages"),
            agent_headers("record-a", None),
            br#"{"content":"hi"}"#.to_vec(),
        ),
        (
            Method::DELETE,
            format!("/conversations/{conv_id}"),
            user_headers("record-a"),
            vec![],
        ),
        (
            Method::GET,
            "/builds".into(),
            user_headers("record-a"),
            vec![],
        ),
        (
            Method::POST,
            "/builds".into(),
            json_user_headers("record-a"),
            br#"{"prompt":"p"}"#.to_vec(),
        ),
        (
            Method::GET,
            format!("/builds/{build_id}"),
            user_headers("record-a"),
            vec![],
        ),
        (
            Method::DELETE,
            format!("/builds/{build_id}"),
            user_headers("record-a"),
            vec![],
        ),
    ];
    for (method, path, headers, body) in cases {
        let (status, _, text) = send(&mut app, method.clone(), &path, &headers, body).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{method} {path}");
        assert_eq!(text, INTERNAL, "{method} {path}");
    }
    assert_eq!(h.store.messages_of(&conv_id).len(), 0);
}

// ---- service key on every route ------------------------------------------------

fn tracked_body(polled: Arc<AtomicBool>, payload: &'static [u8]) -> Body {
    let mut sent = false;
    Body::from_stream(stream::poll_fn(move |_cx| {
        polled.store(true, Ordering::SeqCst);
        if sent {
            return Poll::Ready(None);
        }
        sent = true;
        Poll::Ready(Some(Ok::<Bytes, std::io::Error>(Bytes::from_static(
            payload,
        ))))
    }))
}

#[tokio::test]
async fn every_route_without_the_key_is_403_and_the_handler_never_runs() {
    use nexus_desktop::core::chat::ROUTES;

    let h = harness();
    let mut app = h.app.clone();
    let sample_id = oid(0xa1);

    for (method, path) in ROUTES {
        let concrete = path.replace("{id}", &sample_id);
        let m = Method::from_bytes(method.as_bytes()).unwrap();
        if (method, path) == ("GET", "/api") {
            let (status, _, text) = send(&mut app, m, &concrete, &[], vec![]).await;
            assert_eq!(status, StatusCode::OK, "{method} {path}");
            assert_eq!(text, r#"{"message":"Hello from Chat"}"#);
            continue;
        }
        let polled = Arc::new(AtomicBool::new(false));
        let body = tracked_body(polled.clone(), b"{}");
        let mut builder = Request::builder().method(m.clone()).uri(&concrete);
        builder = builder.header(header::CONTENT_LENGTH, "2");
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        builder = builder.header("x-user-id", "record-a");
        let response = app.call(builder.body(body).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(
            String::from_utf8(bytes.to_vec()).unwrap(),
            FORBIDDEN,
            "{method} {path}"
        );
        assert!(!polled.load(Ordering::SeqCst), "{method} {path}: body read");
    }
    assert_eq!(h.store.calls(), 0, "store ran without the key");

    // A forged x-user-id without the key is refused the same way (032's
    // direct-service half); the handler never runs.
    let (status, _, text) = send(
        &mut app,
        Method::GET,
        "/conversations",
        &[
            ("x-user-id".into(), "record-a".into()),
            ("content-type".into(), "application/json".into()),
        ],
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(text, FORBIDDEN);
    assert_eq!(h.store.calls(), 0);

    // Wrong key on a POST route is refused before the body is read.
    let polled = Arc::new(AtomicBool::new(false));
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri("/conversations");
    builder = builder.header(header::CONTENT_LENGTH, "2");
    builder = builder.header(header::CONTENT_TYPE, "application/json");
    builder = builder.header("x-nexus-service-key", "wrong-key");
    builder = builder.header("x-user-id", "record-a");
    let response = app
        .call(builder.body(tracked_body(polled.clone(), b"{}")).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!polled.load(Ordering::SeqCst));
    assert_eq!(h.store.calls(), 0);
}

// ---- oracle entries through the real router -------------------------------------

fn oracle_request_body(value: &Value) -> Vec<u8> {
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

fn expected_stored_artifacts(valid_body: &Value) -> Value {
    match valid_body.get("artifacts") {
        None => json!([]),
        Some(Value::Array(items)) => Value::Array(
            items
                .iter()
                .map(|item| {
                    let mut out = serde_json::Map::new();
                    if let Some(id) = item.get("id") {
                        out.insert("id".into(), id.clone());
                    }
                    if let Some(kind) = item.get("type") {
                        out.insert("type".into(), kind.clone());
                    }
                    let files = item.get("files").cloned().unwrap_or_else(|| json!([]));
                    out.insert("files".into(), files);
                    Value::Object(out)
                })
                .collect(),
        ),
        Some(other) => other.clone(),
    }
}

#[tokio::test]
async fn every_conversation_and_message_oracle_entry_matches() {
    let entries: Vec<Value> = serde_json::from_str(FIXTURES).unwrap();
    let selected: Vec<&Value> = entries
        .iter()
        .filter(|e| {
            e["service"] == "chat"
                && matches!(
                    e["route"].as_str().unwrap(),
                    "/chat/conversations" | "/chat/conversations/:id/messages"
                )
        })
        .collect();
    assert_eq!(selected.len(), 43, "conversation/message oracle entries");

    let mut passed = 0usize;
    let mut router_bytes = 0usize;
    for entry in &selected {
        let name = entry["name"].as_str().unwrap();
        let method = Method::from_bytes(entry["method"].as_str().unwrap().as_bytes()).unwrap();
        let route = entry["route"].as_str().unwrap();
        let request = &entry["request"];
        let expected_status = entry["status"].as_u64().unwrap() as u16;
        let is_messages = route.contains(":id");

        // Params that a URL path segment cannot express (missing, empty, or
        // a JSON number): only the validator can see them, so they are
        // checked directly, exactly as core_http.rs checks Zod fixtures.
        let params_impossible = is_messages
            && method == Method::GET
            && match request.get("params").and_then(|p| p.get("id")) {
                None => true,
                Some(Value::String(s)) => s.is_empty(),
                Some(_) => true,
            };
        if params_impossible {
            let issues = validate::params_id(request.get("params")).expect_err(name);
            let direct = errors::invalid_input(issues);
            assert_eq!(direct.status().as_u16(), expected_status, "{name}");
            let bytes = to_bytes(direct.into_body(), usize::MAX).await.unwrap();
            assert_eq!(
                String::from_utf8(bytes.to_vec()).unwrap(),
                serde_json::to_string(&entry["response"]).unwrap(),
                "{name}"
            );
            passed += 1;
            continue;
        }

        let h = harness();
        let mut app = h.app.clone();

        let mut headers = json_user_headers("record-a");
        if route == "/chat/conversations/:id/messages" && method == Method::POST {
            headers.push(("x-from-agent".into(), "true".into()));
        }

        // Seed the conversation the params name, owned by record-a.
        let param_id = request
            .get("params")
            .and_then(|p| p.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(id) = &param_id {
            h.store.insert_conversation(conv_record(
                id,
                "record-a",
                "New chat",
                1_700_000_000_000,
                1_700_000_000_000,
            ));
        }

        let path = route
            .strip_prefix("/chat")
            .unwrap()
            .replace(":id", param_id.as_deref().unwrap_or(""));
        let raw = request
            .get("body")
            .map(oracle_request_body)
            .unwrap_or_default();

        // Unreachable roots (a JSON null body): Express's strict parser
        // answers parse-failed through the real router; the validator
        // applied directly must still give the fixture's own bytes.
        if entry["reachable"] == Value::Bool(false) {
            let (status, _, text) = send(&mut app, method.clone(), &path, &headers, raw).await;
            assert_eq!(status.as_u16(), 400, "{name}");
            assert_eq!(text, PARSE_FAILED, "{name}");
            assert_eq!(h.store.calls(), 0, "{name}");
            let check = if route == "/chat/conversations" {
                validate::create_conversation(Some(&request["body"]))
            } else {
                validate::add_message(Some(&request["body"]))
            };
            let issues = check.expect_err(name);
            let direct = errors::invalid_input(issues);
            assert_eq!(direct.status().as_u16(), expected_status, "{name}");
            let bytes = to_bytes(direct.into_body(), usize::MAX).await.unwrap();
            assert_eq!(
                String::from_utf8(bytes.to_vec()).unwrap(),
                serde_json::to_string(&entry["response"]).unwrap(),
                "{name}"
            );
            passed += 1;
            continue;
        }

        let (status, _, text) = send(&mut app, method.clone(), &path, &headers, raw).await;

        if let Some(valid) = entry["response"].get("valid") {
            // Validation passed: the real handler ran with exactly the
            // validated values. The fixture's "valid" body is the
            // validator pipeline's synthetic answer, not an HTTP body, so
            // the handler's own response and effects are checked instead.
            let expected_http = match (method.as_str(), route) {
                ("POST", "/chat/conversations") => StatusCode::CREATED,
                ("GET", "/chat/conversations/:id/messages") => StatusCode::OK,
                ("POST", "/chat/conversations/:id/messages") => StatusCode::CREATED,
                other => panic!("{name}: unexpected valid route {other:?}"),
            };
            assert_eq!(status, expected_http, "{name}: {text}");
            match route {
                "/chat/conversations" => {
                    let parsed: Value = serde_json::from_str(&text).unwrap();
                    let expected_title = valid["body"]
                        .get("title")
                        .and_then(Value::as_str)
                        .filter(|t| !t.is_empty())
                        .unwrap_or("New chat");
                    assert_eq!(parsed["conversation"]["title"], expected_title, "{name}");
                    assert_eq!(parsed["conversation"]["userId"], "record-a", "{name}");
                    assert_increasing(&positions(
                        &text,
                        &["userId", "title", "_id", "createdAt", "updatedAt", "__v"],
                    ));
                }
                "/chat/conversations/:id/messages" if method == Method::GET => {
                    assert_eq!(text, r#"{"messages":[]}"#, "{name}");
                }
                _ => {
                    let id = param_id.as_deref().unwrap();
                    let stored = h.store.messages_of(id);
                    assert_eq!(stored.len(), 1, "{name}");
                    assert_eq!(
                        stored[0].content,
                        valid["body"]["content"].as_str().unwrap(),
                        "{name}"
                    );
                    assert_eq!(stored[0].role, "user", "{name}");
                    let parsed: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(
                        parsed["userMsg"]["artifacts"],
                        expected_stored_artifacts(&valid["body"]),
                        "{name}"
                    );
                    assert_increasing(&positions(
                        &text,
                        &[
                            "conversationId",
                            "role",
                            "content",
                            "artifacts",
                            "_id",
                            "createdAt",
                            "updatedAt",
                            "__v",
                        ],
                    ));
                }
            }
        } else {
            assert_eq!(status.as_u16(), expected_status, "{name}: {text}");
            assert_eq!(
                text,
                serde_json::to_string(&entry["response"]).unwrap(),
                "{name}"
            );
            assert_eq!(h.store.calls(), 0, "{name}");
            router_bytes += 1;
        }
        passed += 1;
    }
    println!(
        "chat conversation/message oracle entries passing: {passed}/{} ({} byte-compared through the router)",
        selected.len(),
        router_bytes
    );
    assert_eq!(passed, selected.len());
}

// ---- ownership is part of every message store call -----------------------------

#[tokio::test]
async fn store_message_calls_refuse_another_users_conversation() {
    let h = harness();
    let conv_id = oid(0xa2);
    h.store.insert_conversation(conv_record(
        &conv_id,
        "record-a",
        "New chat",
        1_700_000_000_000,
        1_700_000_000_000,
    ));
    let store = h.store.clone() as Arc<dyn ChatStore>;

    assert!(
        store
            .list_messages("record-b", &conv_id)
            .await
            .unwrap()
            .is_none()
    );
    let added = store
        .add_message("record-b", &conv_id, "user", "hi", &[])
        .await
        .unwrap();
    assert!(added.is_none());
    assert_eq!(h.store.messages_of(&conv_id).len(), 0);
    assert_eq!(h.store.conversation(&conv_id).unwrap().title, "New chat");

    let owned = store
        .list_messages("record-a", &conv_id)
        .await
        .unwrap()
        .unwrap();
    assert!(owned.is_empty());
}

#[tokio::test]
async fn other_users_cannot_read_or_write_messages_through_the_router() {
    let h = harness();
    let mut app = h.app.clone();
    let conv_id = oid(0xa3);
    h.store.insert_conversation(conv_record(
        &conv_id,
        "record-a",
        "New chat",
        1_700_000_000_000,
        1_700_000_000_000,
    ));
    h.store.insert_message(msg_record(
        &oid(0xb1),
        &conv_id,
        "user",
        "secret",
        vec![],
        1_700_000_000_000,
    ));

    let (status, _, text) = send(
        &mut app,
        Method::GET,
        &format!("/conversations/{conv_id}/messages"),
        &user_headers("record-b"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(text, CONVERSATION_NOT_FOUND);

    let (status, _, text) = send(
        &mut app,
        Method::POST,
        &format!("/conversations/{conv_id}/messages"),
        &agent_headers("record-b", None),
        br#"{"content":"injected"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(text, CONVERSATION_NOT_FOUND);
    assert_eq!(h.store.messages_of(&conv_id).len(), 1);
}

// ---- duplicate x-user-id headers join like Node's req.headers ------------------

#[tokio::test]
async fn duplicate_user_headers_join_like_node() {
    let h = harness();
    let mut app = h.app.clone();
    let mut headers = key_headers();
    headers.push(("x-user-id".into(), "record-a".into()));
    headers.push(("x-user-id".into(), "record-b".into()));
    headers.push(("content-type".into(), "application/json".into()));
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/conversations",
        &headers,
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (_, _, text) = send(
        &mut app,
        Method::GET,
        "/conversations",
        &user_headers("record-a, record-b"),
        vec![],
    )
    .await;
    let joined: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(joined["conversations"].as_array().unwrap().len(), 1);

    let (_, _, text) = send(
        &mut app,
        Method::GET,
        "/conversations",
        &user_headers("record-a"),
        vec![],
    )
    .await;
    let first_only: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(first_only["conversations"].as_array().unwrap().len(), 0);
}

// ---- builds: list / create / get / delete (050-060, 211-216) ----------------------

#[tokio::test]
async fn builds_list_create_get_delete_flow() {
    let h = harness();
    let mut app = h.app.clone();
    let user = "record-a";

    // Empty list (050): real recorded response, byte for byte.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/builds",
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/050-chat-builds-list-empty.body")
    );

    // No x-user-id on the list: 401 NOT_AUTHENTICATED.
    let (status, _, body) = send(&mut app, Method::GET, "/builds", &key_headers(), vec![]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, NOT_AUTHENTICATED);

    // Create {} (051): the prompt issue, byte for byte.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/051-chat-builds-create-invalid.body")
    );
    // Only the successful empty list reached the store: the 401 and
    // the validation failure above never did.
    assert_eq!(h.store.calls(), 1);

    // Create with a prompt and one file (052's request): a template in
    // the recording (id/dates are placeholders), so key order, values
    // and the ISO-ms date format are checked on the Rust side.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        br#"{"prompt":"stage0 build","files":[{"name":"index.html","content":"<p>stage0</p>"}]}"#
            .to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_increasing(&positions(
        &body,
        &[
            "userId",
            "title",
            "prompt",
            "modelUsed",
            "files",
            "_id",
            "createdAt",
            "updatedAt",
            "__v",
        ],
    ));
    let parsed: Value = serde_json::from_str(&body).unwrap();
    let build = &parsed["build"];
    assert_eq!(build["userId"], user);
    assert_eq!(build["title"], "stage0 build");
    assert_eq!(build["prompt"], "stage0 build");
    assert_eq!(build["modelUsed"], "auto");
    assert_eq!(build["files"][0]["name"], "index.html");
    assert_eq!(build["files"][0]["content"], "<p>stage0</p>");
    assert!(
        build["files"][0].get("_id").is_none(),
        "file items have no _id"
    );
    assert_eq!(build["__v"], 0);
    let build_id = build["_id"].as_str().unwrap().to_string();
    assert_eq!(build_id.len(), 24);
    assert!(build_id.bytes().all(|b| b.is_ascii_hexdigit()));
    for key in ["createdAt", "updatedAt"] {
        let text = build[key].as_str().unwrap();
        assert_eq!(text.len(), 24, "{key}={text}");
        assert_eq!(text.as_bytes()[19], b'.', "{key}={text}");
        assert!(text.ends_with('Z'));
    }

    // List (053's template): stored order, files excluded.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/builds",
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("\"files\""), "list omits files: {body}");
    assert_increasing(&positions(
        &body,
        &[
            "_id",
            "userId",
            "title",
            "prompt",
            "modelUsed",
            "createdAt",
            "updatedAt",
            "__v",
        ],
    ));
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["builds"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["builds"][0]["_id"], build_id);
    assert!(parsed["builds"][0].get("files").is_none());

    // Get own build (054's template): stored order, files present.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        &format!("/builds/{build_id}"),
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_increasing(&positions(
        &body,
        &[
            "_id",
            "userId",
            "title",
            "prompt",
            "modelUsed",
            "files",
            "createdAt",
            "updatedAt",
            "__v",
        ],
    ));
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["build"]["_id"], build_id);
    assert_eq!(parsed["build"]["files"][0]["name"], "index.html");
    assert!(parsed["build"]["files"][0].get("_id").is_none());

    // An uppercase hex id resolves to the same build, and the answer
    // carries the canonical (lowercase) id from the stored document.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        &format!("/builds/{}", build_id.to_uppercase()),
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["build"]["_id"], build_id);

    // Get as B (055): real recorded response, byte for byte.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        &format!("/builds/{build_id}"),
        &user_headers("record-b"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/055-chat-builds-get-as-b.body")
    );
    assert_eq!(body, BUILD_NOT_FOUND);

    // Bad id (056) and unknown id (057).
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/builds/abc",
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/056-chat-builds-get-bad-id.body")
    );
    assert_eq!(body, BAD_ID_ISSUE);
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/builds/000000000000000000000000",
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/057-chat-builds-get-not-found.body")
    );

    // Bad id beats a missing user (params validation runs first).
    let (status, _, body) =
        send(&mut app, Method::GET, "/builds/abc", &key_headers(), vec![]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, BAD_ID_ISSUE);
    // A good id without a user is 401.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        &format!("/builds/{build_id}"),
        &key_headers(),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, NOT_AUTHENTICATED);

    // Delete bad id (058).
    let (status, _, body) = send(
        &mut app,
        Method::DELETE,
        "/builds/abc",
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/058-chat-builds-delete-bad-id.body")
    );

    // Delete as B: 404, and the build survives.
    let (status, _, body) = send(
        &mut app,
        Method::DELETE,
        &format!("/builds/{build_id}"),
        &user_headers("record-b"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, BUILD_NOT_FOUND);
    assert!(h.store.build(&build_id).is_some());

    // Delete own (059's template: the id is a flow binding there).
    let (status, _, body) = send(
        &mut app,
        Method::DELETE,
        &format!("/builds/{build_id}"),
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        format!(r#"{{"message":"Deleted","buildId":"{build_id}"}}"#)
    );
    assert!(h.store.build(&build_id).is_none());

    // Delete again (060): real recorded response, byte for byte.
    let (status, _, body) = send(
        &mut app,
        Method::DELETE,
        &format!("/builds/{build_id}"),
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        recorded("rust/app-cases/http/060-chat-builds-delete-again.body")
    );
}

#[tokio::test]
async fn builds_create_defaults_limits_and_forgery() {
    let h = harness();
    let mut app = h.app.clone();
    let user = "record-a";

    // Prompt only (214's request): defaults files [], modelUsed "auto",
    // title = prompt.slice(0, 60). The recording is a template for the
    // id/dates, so the fields are compared on the Rust side.
    let prompt = "stage3 build me a landing page with a hero, cards and a footer section";
    let payload = serde_json::to_vec(&json!({"prompt": prompt})).unwrap();
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        payload,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    let build = &parsed["build"];
    assert_eq!(
        build["title"],
        "stage3 build me a landing page with a hero, cards and a foot"
    );
    assert_eq!(build["title"].as_str().unwrap().encode_utf16().count(), 60);
    assert_eq!(build["modelUsed"], "auto");
    assert_eq!(build["files"], json!([]));

    // Explicit title and modelUsed win; an empty title derives again
    // and an empty modelUsed falls back to "auto" (`title || ...`).
    let payload = json!({"prompt": "a prompt here", "title": "Explicit", "modelUsed": "claude-x"});
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        serde_json::to_vec(&payload).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["build"]["title"], "Explicit");
    assert_eq!(parsed["build"]["modelUsed"], "claude-x");

    let payload = json!({"prompt": "derived please", "title": "", "modelUsed": ""});
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        serde_json::to_vec(&payload).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["build"]["title"], "derived please");
    assert_eq!(parsed["build"]["modelUsed"], "auto");

    // Forged body fields are stripped (211): userId comes from the header.
    let payload =
        json!({"prompt": "stage3 unknown field build", "userId": "record-b", "extra": true});
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        serde_json::to_vec(&payload).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["build"]["userId"], user);
    assert_eq!(parsed["build"]["title"], "stage3 unknown field build");
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/builds",
        &user_headers("record-b"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, r#"{"builds":[]}"#);

    // 50 files accepted (212), 51 rejected with the recorded body (213).
    let fifty: Vec<Value> = (0..50)
        .map(|i| json!({"name": format!("f{i}.html"), "content": "x"}))
        .collect();
    let payload = json!({"prompt": "stage3 fifty files build", "files": fifty});
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        serde_json::to_vec(&payload).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["build"]["files"].as_array().unwrap().len(), 50);

    let fifty_one: Vec<Value> = (0..51)
        .map(|i| json!({"name": format!("f{i}.html"), "content": "x"}))
        .collect();
    let payload = json!({"prompt": "stage3 fifty one files build", "files": fifty_one});
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        serde_json::to_vec(&payload).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases-stage3/http/213-chat-builds-create-51-files.body")
    );

    // Empty file name rejected; empty content accepted.
    let payload = json!({"prompt": "p", "files": [{"name": "", "content": "x"}]});
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        serde_json::to_vec(&payload).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        r#"{"message":"Invalid input","code":"INVALID_INPUT","retryable":false,"issues":[{"path":"files.0.name","message":"Too small: expected string to have >=1 characters"}]}"#
    );
    let payload = json!({"prompt": "p", "files": [{"name": "a.html", "content": ""}]});
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        serde_json::to_vec(&payload).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // Content limit counts code points: 1,000,001 emoji code points is
    // too big even though ... and 500,001 emoji (1,000,002 UTF-16 units
    // but 500,001 code points) fits.
    let payload =
        json!({"prompt": "p", "files": [{"name": "a.html", "content": "😀".repeat(1_000_001)}]});
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        serde_json::to_vec(&payload).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("Too big: expected string to have <=1000000 characters"));
    let payload =
        json!({"prompt": "p", "files": [{"name": "a.html", "content": "😀".repeat(500_001)}]});
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        serde_json::to_vec(&payload).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // Prompt of 20,001 characters (215): the recorded body.
    let payload = json!({"prompt": "x".repeat(20_001)});
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        serde_json::to_vec(&payload).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        recorded("rust/app-cases-stage3/http/215-chat-builds-create-prompt-20001.body")
    );

    // Declared length over the 5 MB chat limit (216): 413.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("x-user-id".into(), user.into()),
            ("content-type".into(), "application/json".into()),
            ("content-length".into(), "5242881".into()),
        ],
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(
        body,
        recorded("rust/app-cases-stage3/http/216-chat-builds-oversized-body.body")
    );
    assert_eq!(body, TOO_LARGE);

    // No x-user-id with a valid body: validation passes, then 401.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &[
            ("x-nexus-service-key".into(), SERVICE_KEY.into()),
            ("content-type".into(), "application/json".into()),
        ],
        br#"{"prompt":"p"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, NOT_AUTHENTICATED);
}

#[tokio::test]
async fn builds_list_is_ordered_by_updated_at_descending() {
    let h = harness();
    let mut app = h.app.clone();
    let user = "record-a";
    let oldest = oid(0xe1);
    let newest = oid(0xe2);
    let middle = oid(0xe3);
    h.store.insert_build(build_record(
        &oldest,
        user,
        "oldest",
        "p1",
        "auto",
        vec![file_record("a.html", "x")],
        1_700_000_000_000,
        1_700_000_001_000,
    ));
    h.store.insert_build(build_record(
        &newest,
        user,
        "newest",
        "p2",
        "auto",
        vec![],
        1_700_000_000_000,
        1_700_000_003_000,
    ));
    h.store.insert_build(build_record(
        &middle,
        user,
        "middle",
        "p3",
        "auto",
        vec![],
        1_700_000_000_000,
        1_700_000_002_000,
    ));
    // Another user's newer build never appears.
    h.store.insert_build(build_record(
        &oid(0xe4),
        "record-b",
        "theirs",
        "p4",
        "auto",
        vec![],
        1_700_000_000_000,
        1_700_000_004_000,
    ));

    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/builds",
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("\"files\""), "list omits files: {body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    let titles: Vec<&str> = parsed["builds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, vec!["newest", "middle", "oldest"]);
}

// ---- builds: a derived title with characters that need escaping -------------------

#[tokio::test]
async fn build_title_with_quote_backslash_newline_echoes_json_stringify() {
    let h = harness();
    let mut app = h.app.clone();
    let user = "record-a";

    // First 60 units: q, ", \, LF, then 56 letters. Node's
    // JSON.stringify({title: prompt.slice(0, 60)}) gives this literal.
    let prompt = format!("q\"\\\n{}tail", "a".repeat(60));
    let payload = serde_json::to_vec(&json!({"prompt": prompt})).unwrap();
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        payload,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let expected = format!("\"title\":\"q\\\"\\\\\\n{}\"", "a".repeat(56));
    assert!(body.contains(&expected), "create body: {body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        parsed["build"]["title"],
        format!("q\"\\\n{}", "a".repeat(56))
    );
}

// ---- builds: an emoji cut by the 60-unit title slice ------------------------------

#[tokio::test]
async fn build_title_cut_mid_emoji_echoes_the_lone_surrogate_only_on_create() {
    let h = harness();
    let mut app = h.app.clone();
    let user = "record-a";

    // 59 ASCII characters + one emoji: units 1..=59 are the letters,
    // unit 60 is the emoji's high surrogate, so prompt.slice(0, 60)
    // cuts the pair in half.
    let prompt = format!("{}😀tail", "a".repeat(59));
    let payload = serde_json::to_vec(&json!({"prompt": prompt})).unwrap();
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        payload,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // The create response is JSON.stringify of the in-memory string:
    // the lone surrogate appears as the literal escape \ud83d.
    let expected_title = format!("\"title\":\"{}\\ud83d\"", "a".repeat(59));
    assert!(body.contains(&expected_title), "create body: {body}");
    assert!(!body.contains('\u{FFFD}'), "create body: {body}");
    assert_increasing(&positions(
        &body,
        &[
            "userId",
            "title",
            "prompt",
            "modelUsed",
            "files",
            "_id",
            "createdAt",
            "updatedAt",
            "__v",
        ],
    ));

    // The stored title is the lossy form MongoDB keeps: U+FFFD.
    let marker = "\"_id\":\"";
    let start = body.find(marker).unwrap() + marker.len();
    let build_id = &body[start..start + 24];
    let stored = h.store.build(build_id).unwrap();
    assert_eq!(stored.title, format!("{}\u{FFFD}", "a".repeat(59)));

    // A later GET reads back the stored U+FFFD, never the escape.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        &format!("/builds/{build_id}"),
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains('\u{FFFD}'), "get body: {body}");
    assert!(!body.contains("\\ud83d"), "get body: {body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        parsed["build"]["title"],
        format!("{}\u{FFFD}", "a".repeat(59))
    );

    // The list reads back the same stored form.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/builds",
        &user_headers(user),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        parsed["builds"][0]["title"],
        format!("{}\u{FFFD}", "a".repeat(59))
    );

    // An explicit emoji title is not sliced at all and round-trips.
    let payload = json!({"prompt": "p", "title": "explicit 😀 title"});
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &json_user_headers(user),
        serde_json::to_vec(&payload).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(body.contains("explicit 😀 title"), "{body}");
    assert!(!body.contains("\\ud83d"), "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["build"]["title"], "explicit 😀 title");
}

// ---- builds: ownership inside the store calls --------------------------------------

#[tokio::test]
async fn store_build_calls_refuse_another_users_build() {
    let h = harness();
    let build_id = oid(0xe5);
    h.store.insert_build(build_record(
        &build_id,
        "record-a",
        "mine",
        "p",
        "auto",
        vec![file_record("a.html", "x")],
        1_700_000_000_000,
        1_700_000_000_000,
    ));
    let store = h.store.clone() as Arc<dyn ChatStore>;

    assert!(
        store
            .find_build("record-b", &build_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .delete_build("record-b", &build_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        h.store.build(&build_id).is_some(),
        "B must not delete A's build"
    );
    assert!(store.list_builds("record-b").await.unwrap().is_empty());
    assert_eq!(store.list_builds("record-a").await.unwrap().len(), 1);

    let found = store
        .find_build("record-a", &build_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.id, build_id);
    let removed = store
        .delete_build("record-a", &build_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(removed, build_id);
    assert!(h.store.build(&build_id).is_none());
    assert!(
        store
            .delete_build("record-a", &build_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn duplicate_user_headers_join_like_node_for_builds() {
    let h = harness();
    let mut app = h.app.clone();
    let mut headers = key_headers();
    headers.push(("x-user-id".into(), "record-a".into()));
    headers.push(("x-user-id".into(), "record-b".into()));
    headers.push(("content-type".into(), "application/json".into()));
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/builds",
        &headers,
        br#"{"prompt":"joined build"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["build"]["userId"], "record-a, record-b");

    let (_, _, text) = send(
        &mut app,
        Method::GET,
        "/builds",
        &user_headers("record-a, record-b"),
        vec![],
    )
    .await;
    let joined: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(joined["builds"].as_array().unwrap().len(), 1);

    let (_, _, text) = send(
        &mut app,
        Method::GET,
        "/builds",
        &user_headers("record-a"),
        vec![],
    )
    .await;
    let first_only: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(first_only["builds"].as_array().unwrap().len(), 0);
}

// ---- every build oracle entry through the real router -------------------------------

fn js_slice_lossy(text: &str, end: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(end).collect();
    String::from_utf16_lossy(&units)
}

#[tokio::test]
async fn every_build_oracle_entry_matches() {
    let entries: Vec<Value> = serde_json::from_str(FIXTURES).unwrap();
    let selected: Vec<&Value> = entries
        .iter()
        .filter(|e| {
            e["service"] == "chat"
                && matches!(
                    e["route"].as_str().unwrap(),
                    "/chat/builds" | "/chat/builds/:id"
                )
        })
        .collect();
    assert_eq!(selected.len(), 28, "build oracle entries");

    let mut passed = 0usize;
    let mut router_bytes = 0usize;
    let mut valid_checked = 0usize;
    for entry in &selected {
        let name = entry["name"].as_str().unwrap();
        let method = Method::from_bytes(entry["method"].as_str().unwrap().as_bytes()).unwrap();
        let route = entry["route"].as_str().unwrap();
        let request = &entry["request"];
        let expected_status = entry["status"].as_u64().unwrap() as u16;
        let is_id_route = route.contains(":id");

        // Params a URL path segment cannot express (none occur in the
        // build fixtures, but the check mirrors the message entries):
        // only the validator can see them, so it is checked directly.
        let params_impossible = is_id_route
            && match request.get("params").and_then(|p| p.get("id")) {
                None => true,
                Some(Value::String(s)) => s.is_empty(),
                Some(_) => true,
            };
        if params_impossible {
            let issues = validate::params_id(request.get("params")).expect_err(name);
            let direct = errors::invalid_input(issues);
            assert_eq!(direct.status().as_u16(), expected_status, "{name}");
            let bytes = to_bytes(direct.into_body(), usize::MAX).await.unwrap();
            assert_eq!(
                String::from_utf8(bytes.to_vec()).unwrap(),
                serde_json::to_string(&entry["response"]).unwrap(),
                "{name}"
            );
            passed += 1;
            continue;
        }

        let h = harness();
        let mut app = h.app.clone();
        let headers = json_user_headers("record-a");

        let param_id = request
            .get("params")
            .and_then(|p| p.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(id) = &param_id {
            h.store.insert_build(build_record(
                id,
                "record-a",
                "seeded",
                "seeded prompt",
                "auto",
                vec![],
                1_700_000_000_000,
                1_700_000_000_000,
            ));
        }

        let path = route
            .strip_prefix("/chat")
            .unwrap()
            .replace(":id", param_id.as_deref().unwrap_or(""));
        let raw = request
            .get("body")
            .map(oracle_request_body)
            .unwrap_or_default();

        // Unreachable roots (a JSON null body): Express's strict parser
        // answers parse-failed through the real router; the validator
        // applied directly must still give the fixture's own bytes.
        if entry["reachable"] == Value::Bool(false) {
            let (status, _, text) = send(&mut app, method.clone(), &path, &headers, raw).await;
            assert_eq!(status.as_u16(), 400, "{name}");
            assert_eq!(text, PARSE_FAILED, "{name}");
            assert_eq!(h.store.calls(), 0, "{name}");
            let issues = validate::create_build(Some(&request["body"])).expect_err(name);
            let direct = errors::invalid_input(issues);
            assert_eq!(direct.status().as_u16(), expected_status, "{name}");
            let bytes = to_bytes(direct.into_body(), usize::MAX).await.unwrap();
            assert_eq!(
                String::from_utf8(bytes.to_vec()).unwrap(),
                serde_json::to_string(&entry["response"]).unwrap(),
                "{name}"
            );
            passed += 1;
            continue;
        }

        let (status, _, text) = send(&mut app, method.clone(), &path, &headers, raw).await;

        if let Some(valid) = entry["response"].get("valid") {
            // Validation passed: the real handler ran with exactly the
            // validated values. The fixture's "valid" body is the
            // validator pipeline's synthetic answer, not an HTTP body,
            // so the handler's 201 response and stored effects are
            // checked instead (key order, field values, date format).
            assert_eq!(status, StatusCode::CREATED, "{name}: {text}");
            let parsed: Value = serde_json::from_str(&text).unwrap();
            let build = &parsed["build"];
            assert_increasing(&positions(
                &text,
                &[
                    "userId",
                    "title",
                    "prompt",
                    "modelUsed",
                    "files",
                    "_id",
                    "createdAt",
                    "updatedAt",
                    "__v",
                ],
            ));
            let expected_title = valid["body"]
                .get("title")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| js_slice_lossy(valid["body"]["prompt"].as_str().unwrap(), 60));
            let expected_model = valid["body"]
                .get("modelUsed")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .unwrap_or("auto");
            let expected_files = valid["body"]
                .get("files")
                .cloned()
                .unwrap_or_else(|| json!([]));
            assert_eq!(build["userId"], "record-a", "{name}");
            assert_eq!(build["title"], expected_title, "{name}");
            assert_eq!(build["prompt"], valid["body"]["prompt"], "{name}");
            assert_eq!(build["modelUsed"], expected_model, "{name}");
            assert_eq!(build["files"], expected_files, "{name}");
            assert_eq!(build["__v"], 0, "{name}");
            for key in ["createdAt", "updatedAt"] {
                let date = build[key].as_str().unwrap();
                assert_eq!(date.len(), 24, "{name} {key}={date}");
                assert_eq!(date.as_bytes()[19], b'.', "{name} {key}={date}");
                assert!(date.ends_with('Z'), "{name} {key}={date}");
            }
            let build_id = build["_id"].as_str().unwrap();
            let stored = h.store.build(build_id).expect(name);
            assert_eq!(stored.user_id, "record-a", "{name}");
            assert_eq!(stored.title, expected_title, "{name}");
            assert_eq!(
                stored.prompt,
                valid["body"]["prompt"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(stored.model_used, expected_model, "{name}");
            assert_eq!(
                stored.files.len(),
                expected_files.as_array().unwrap().len(),
                "{name}"
            );
            valid_checked += 1;
        } else {
            // A real HTTP error response: status and bytes, byte for
            // byte against the fixture's compact text, through the
            // real router, with the handler never reaching the store.
            assert_eq!(status.as_u16(), expected_status, "{name}: {text}");
            assert_eq!(
                text,
                serde_json::to_string(&entry["response"]).unwrap(),
                "{name}"
            );
            assert_eq!(h.store.calls(), 0, "{name}");
            router_bytes += 1;
        }
        passed += 1;
    }
    println!(
        "chat build oracle entries passing: {passed}/{} ({} byte-compared through the router, {} valid checked structurally)",
        selected.len(),
        router_bytes,
        valid_checked
    );
    assert_eq!(passed, selected.len());
}
