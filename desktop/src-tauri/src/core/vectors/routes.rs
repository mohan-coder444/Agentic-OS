// The keyed HTTP surface over the embedded vector store (port 8007). The Node
// agent sidecar adds, queries and counts embeddings here with the service key;
// the Rust core replaces ChromaDB.
//
// Every route needs `x-nexus-service-key` (the core's `key::protect`, so an
// unkeyed request is refused before its body is read). Bodies are JSON only.
// Error answers carry fixed text: never document text, embeddings, the key or
// a parser's message (serde's can quote the offending value).

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{NewRecord, VectorError, VectorStore};
use crate::core::errors::{Code, fail};
use crate::core::http::{json_response, read_body};
use crate::core::key;
use crate::gateway::config::Secret;

/// The one collection the agent uses.
pub const COLLECTION: &str = "cortex_docs";

/// The most a request body may be: a batch of chunked documents with their
/// embeddings.
const MAX_BODY: usize = 8 * 1024 * 1024;
const MAX_K: u64 = 20;

const ADD_PATH: &str = "/vectors/cortex_docs/add";
const QUERY_PATH: &str = "/vectors/cortex_docs/query";
const COUNT_PATH: &str = "/vectors/cortex_docs/count";

/// The router, wrapped in the service-key check. `GET /api` is the only open
/// route, as on the other services.
pub fn router(store: Arc<VectorStore>, key: Secret) -> Router {
    let router = Router::new()
        .route("/api", get(api))
        .route(ADD_PATH, post(add))
        .route(QUERY_PATH, post(query))
        .route(COUNT_PATH, get(count))
        .with_state(store)
        .fallback(not_found);
    key::protect(router, &key)
}

#[derive(Deserialize)]
struct AddRequest {
    records: Vec<NewRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueryRequest {
    embedding: Vec<f32>,
    user_id: String,
    k: u64,
    #[serde(default)]
    ids_only: bool,
}

async fn api() -> Response {
    json_response(StatusCode::OK, &json!({"msg": "vectors"}))
}

async fn not_found() -> Response {
    fail(Code::NotFound, None, None)
}

fn invalid_input() -> Response {
    fail(Code::InvalidInput, Some("Invalid request"), None)
}

/// The store's refusals as HTTP, with fixed text only.
fn store_error(error: VectorError) -> Response {
    match error {
        VectorError::Unavailable => fail(
            Code::VectorUnavailable,
            Some("Vector store unavailable"),
            None,
        ),
        VectorError::DimensionMismatch { .. } => fail(
            Code::InvalidInput,
            Some("Embedding size does not match the collection"),
            None,
        ),
        VectorError::InvalidMetadata(reason) => fail(Code::InvalidInput, Some(reason), None),
        VectorError::Conflict => fail(Code::Conflict, Some("Record id already exists"), None),
    }
}

/// Runs a store call off the async threads (it takes a file lock and may
/// write the collection file).
async fn blocking<T, F>(store: Arc<VectorStore>, work: F) -> Result<T, Response>
where
    T: Send + 'static,
    F: FnOnce(&VectorStore) -> Result<T, VectorError> + Send + 'static,
{
    match tokio::task::spawn_blocking(move || work(&store)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(store_error(error)),
        Err(_) => Err(fail(Code::Internal, None, None)),
    }
}

/// The JSON body parsed as `T`. A body that is missing, not JSON or the wrong
/// shape is the same fixed 400: serde's message is never passed on.
async fn parse_body<T: for<'de> Deserialize<'de>>(
    headers: &HeaderMap,
    body: Body,
) -> Result<T, Response> {
    let value: Value = read_body(body, MAX_BODY, headers)
        .await?
        .ok_or_else(invalid_input)?;
    serde_json::from_value(value).map_err(|_| invalid_input())
}

async fn add(State(store): State<Arc<VectorStore>>, headers: HeaderMap, body: Body) -> Response {
    let request: AddRequest = match parse_body(&headers, body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let added = request.records.len();
    match blocking(store, move |store| store.add(request.records)).await {
        Ok(()) => json_response(StatusCode::OK, &json!({"added": added})),
        Err(response) => response,
    }
}

async fn query(State(store): State<Arc<VectorStore>>, headers: HeaderMap, body: Body) -> Response {
    let request: QueryRequest = match parse_body(&headers, body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request.user_id.is_empty() || !(1..=MAX_K).contains(&request.k) {
        return invalid_input();
    }
    let QueryRequest {
        embedding,
        user_id,
        k,
        ids_only,
    } = request;
    let result = blocking(store, move |store| {
        if ids_only {
            store.query_ids(&embedding, &user_id, k as usize)
        } else {
            store.query(&embedding, &user_id, k as usize)
        }
    })
    .await;
    match result {
        Ok(ids) if ids_only => json_response(StatusCode::OK, &json!({"ids": ids})),
        Ok(documents) => json_response(StatusCode::OK, &json!({"documents": documents})),
        Err(response) => response,
    }
}

async fn count(State(store): State<Arc<VectorStore>>, RawQuery(raw): RawQuery) -> Response {
    let user_id = raw.as_deref().and_then(|raw| {
        url::form_urlencoded::parse(raw.as_bytes())
            .find(|(name, _)| name == "userId")
            .map(|(_, value)| value.into_owned())
    });
    let Some(user_id) = user_id.filter(|user_id| !user_id.is_empty()) else {
        return invalid_input();
    };
    match blocking(store, move |store| store.count(&user_id)).await {
        Ok(count) => json_response(StatusCode::OK, &json!({"count": count})),
        Err(response) => response,
    }
}
#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::http::{Method, Request, StatusCode};
    use serde_json::{Value, json};
    use tower_service::Service;

    use super::*;
    use crate::core::vectors::tests::TestDir;

    const KEY: &str = "test-service-key";
    const ADD: &str = "/vectors/cortex_docs/add";
    const QUERY: &str = "/vectors/cortex_docs/query";
    const COUNT: &str = "/vectors/cortex_docs/count";

    fn fixture(name: &str) -> (TestDir, Router) {
        let dir = TestDir::new(name);
        let store = VectorStore::open(dir.path(), COLLECTION).expect("open");
        let router = router(Arc::new(store), Secret::new(KEY));
        (dir, router)
    }

    fn post(path: &str, key: Option<&str>, body: &Value) -> Request<Body> {
        raw_post(path, key, serde_json::to_vec(body).unwrap())
    }

    fn raw_post(path: &str, key: Option<&str>, bytes: Vec<u8>) -> Request<Body> {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header("content-type", "application/json")
            .header("content-length", bytes.len());
        if let Some(key) = key {
            builder = builder.header("x-nexus-service-key", key);
        }
        builder.body(Body::from(bytes)).unwrap()
    }

    fn get(path: &str, key: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder().method(Method::GET).uri(path);
        if let Some(key) = key {
            builder = builder.header("x-nexus-service-key", key);
        }
        builder.body(Body::empty()).unwrap()
    }

    async fn call(router: &Router, request: Request<Body>) -> (StatusCode, Value) {
        let mut router = router.clone();
        let response = router.call(request).await.expect("infallible");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    fn record(id: &str, document: &str, user: &str, embedding: [f32; 2]) -> Value {
        json!({
            "id": id,
            "document": document,
            "metadata": {"userId": user},
            "embedding": embedding,
        })
    }

    #[tokio::test]
    async fn unkeyed_request_is_refused() {
        let (_dir, router) = fixture("unkeyed");
        let body = json!({"records": [record("a", "doc", "u1", [1.0, 0.0])]});
        for key in [None, Some("wrong-key"), Some("")] {
            let (status, answer) = call(&router, post(ADD, key, &body)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "add with {key:?}");
            assert_eq!(answer["code"], "FORBIDDEN");
            let query = json!({"embedding": [1.0, 0.0], "userId": "u1", "k": 1});
            let (status, _) = call(&router, post(QUERY, key, &query)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "query with {key:?}");
            let (status, _) = call(&router, get(&format!("{COUNT}?userId=u1"), key)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "count with {key:?}");
        }
        // Nothing was stored by the refused adds.
        let (status, answer) = call(&router, get(&format!("{COUNT}?userId=u1"), Some(KEY))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer, json!({"count": 0}));
    }

    #[tokio::test]
    async fn add_query_count_round_trip() {
        let (_dir, router) = fixture("round-trip");
        let body = json!({"records": [
            record("far", "far doc", "u1", [3.0, 0.0]),
            record("near", "near doc", "u1", [0.5, 0.0]),
            record("other", "other user's doc", "u2", [0.0, 0.0]),
        ]});
        let (status, answer) = call(&router, post(ADD, Some(KEY), &body)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer, json!({"added": 3}));

        let (status, answer) = call(&router, get(&format!("{COUNT}?userId=u1"), Some(KEY))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer, json!({"count": 2}));
        let (_, answer) = call(&router, get(&format!("{COUNT}?userId=nobody"), Some(KEY))).await;
        assert_eq!(answer, json!({"count": 0}));

        let query = json!({"embedding": [0.0, 0.0], "userId": "u1", "k": 5});
        let (status, answer) = call(&router, post(QUERY, Some(KEY), &query)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer, json!({"documents": ["near doc", "far doc"]}));

        let query = json!({"embedding": [0.0, 0.0], "userId": "u1", "k": 1});
        let (_, answer) = call(&router, post(QUERY, Some(KEY), &query)).await;
        assert_eq!(answer, json!({"documents": ["near doc"]}));
    }

    #[tokio::test]
    async fn ids_only_returns_ids_in_the_same_order_and_default_is_unchanged() {
        let (_dir, router) = fixture("ids-only");
        // Two chunks of one document share the text; only ids tell them apart.
        let body = json!({"records": [
            record("doc#0", "same text", "u1", [3.0, 0.0]),
            record("doc#1", "same text", "u1", [0.5, 0.0]),
            record("mid", "mid doc", "u1", [1.0, 1.0]),
            record("theirs", "same text", "u2", [0.0, 0.0]),
        ]});
        let (status, _) = call(&router, post(ADD, Some(KEY), &body)).await;
        assert_eq!(status, StatusCode::OK);

        let ids = json!({"embedding": [0.0, 0.0], "userId": "u1", "k": 3, "idsOnly": true});
        let (status, answer) = call(&router, post(QUERY, Some(KEY), &ids)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer, json!({"ids": ["doc#1", "mid", "doc#0"]}));

        for documents in [
            json!({"embedding": [0.0, 0.0], "userId": "u1", "k": 3}),
            json!({"embedding": [0.0, 0.0], "userId": "u1", "k": 3, "idsOnly": false}),
        ] {
            let (status, answer) = call(&router, post(QUERY, Some(KEY), &documents)).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                answer,
                json!({"documents": ["same text", "mid doc", "same text"]})
            );
        }

        for bad in [json!("true"), json!(1), Value::Null] {
            let query = json!({"embedding": [0.0, 0.0], "userId": "u1", "k": 3, "idsOnly": bad});
            let (status, answer) = call(&router, post(QUERY, Some(KEY), &query)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "idsOnly = {bad}");
            assert_eq!(answer["code"], "INVALID_INPUT");
        }
        let unkeyed = json!({"embedding": [0.0, 0.0], "userId": "u1", "k": 3, "idsOnly": true});
        let (status, _) = call(&router, post(QUERY, None, &unkeyed)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn unavailable_maps_to_503_body() {
        let dir = TestDir::new("unavailable");
        std::fs::create_dir_all(dir.path()).unwrap();
        std::fs::write(
            dir.path().join(format!("{COLLECTION}.json")),
            b"not json at all",
        )
        .unwrap();
        let store = VectorStore::open(dir.path(), COLLECTION).expect("open");
        let router = router(Arc::new(store), Secret::new(KEY));
        let expected = json!({
            "message": "Vector store unavailable",
            "code": "VECTOR_UNAVAILABLE",
            "retryable": true,
        });
        let add = json!({"records": [record("a", "doc", "u1", [1.0, 0.0])]});
        let (status, answer) = call(&router, post(ADD, Some(KEY), &add)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answer, expected);
        let query = json!({"embedding": [1.0, 0.0], "userId": "u1", "k": 1});
        let (status, answer) = call(&router, post(QUERY, Some(KEY), &query)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answer, expected);
        let (status, answer) = call(&router, get(&format!("{COUNT}?userId=u1"), Some(KEY))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answer, expected);
    }

    #[tokio::test]
    async fn missing_json_beside_a_hash_is_503_not_empty() {
        let dir = TestDir::new("json-gone");
        std::fs::create_dir_all(dir.path()).unwrap();
        std::fs::write(
            dir.path().join(format!("{COLLECTION}.json.sha256")),
            "0".repeat(64),
        )
        .unwrap();
        let store = VectorStore::open(dir.path(), COLLECTION).expect("open");
        let router = router(Arc::new(store), Secret::new(KEY));
        let query = json!({"embedding": [1.0, 0.0], "userId": "u1", "k": 1});
        let (status, answer) = call(&router, post(QUERY, Some(KEY), &query)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answer["code"], "VECTOR_UNAVAILABLE");
        let (status, answer) = call(&router, get(&format!("{COUNT}?userId=u1"), Some(KEY))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answer["code"], "VECTOR_UNAVAILABLE");
    }

    #[tokio::test]
    async fn empty_embedding_is_400_and_a_later_add_still_works() {
        let (_dir, router) = fixture("empty-embedding");
        let empty = json!({"records": [{
            "id": "a",
            "document": "doc",
            "metadata": {"userId": "u1"},
            "embedding": [],
        }]});
        let (status, answer) = call(&router, post(ADD, Some(KEY), &empty)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(answer["code"], "INVALID_INPUT");
        let query = json!({"embedding": [], "userId": "u1", "k": 1});
        let (status, answer) = call(&router, post(QUERY, Some(KEY), &query)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(answer["code"], "INVALID_INPUT");
        let good = json!({"records": [record("b", "doc", "u1", [1.0, 0.0])]});
        let (status, answer) = call(&router, post(ADD, Some(KEY), &good)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer, json!({"added": 1}));
    }

    #[tokio::test]
    async fn k_out_of_range_is_400() {
        let (_dir, router) = fixture("k-range");
        for k in [json!(0), json!(21), json!(-1), json!("3"), json!(1.5)] {
            let query = json!({"embedding": [1.0, 0.0], "userId": "u1", "k": k});
            let (status, answer) = call(&router, post(QUERY, Some(KEY), &query)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "k = {k}");
            assert_eq!(answer["code"], "INVALID_INPUT");
        }
        let missing = json!({"embedding": [1.0, 0.0], "userId": "u1"});
        let (status, _) = call(&router, post(QUERY, Some(KEY), &missing)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        for k in [1, 20] {
            let query = json!({"embedding": [1.0, 0.0], "userId": "u1", "k": k});
            let (status, _) = call(&router, post(QUERY, Some(KEY), &query)).await;
            assert_eq!(status, StatusCode::OK, "k = {k}");
        }
    }

    #[tokio::test]
    async fn body_over_8_mib_is_413() {
        let (_dir, router) = fixture("too-large");
        let mut bytes = br#"{"records":[],"pad":""#.to_vec();
        bytes.resize(8 * 1024 * 1024 + 1, b'x');
        bytes.extend_from_slice(b"\"}");
        let (status, answer) = call(&router, raw_post(ADD, Some(KEY), bytes)).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(answer["code"], "PAYLOAD_TOO_LARGE");
    }

    #[tokio::test]
    async fn duplicate_id_is_409() {
        let (_dir, router) = fixture("duplicate");
        let body = json!({"records": [record("a", "first", "u1", [1.0, 0.0])]});
        let (status, _) = call(&router, post(ADD, Some(KEY), &body)).await;
        assert_eq!(status, StatusCode::OK);
        let again = json!({"records": [record("a", "second", "u1", [0.0, 1.0])]});
        let (status, answer) = call(&router, post(ADD, Some(KEY), &again)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(answer["code"], "CONFLICT");
        assert_eq!(answer["retryable"], false);
        let (_, answer) = call(&router, get(&format!("{COUNT}?userId=u1"), Some(KEY))).await;
        assert_eq!(answer, json!({"count": 1}));
    }

    #[tokio::test]
    async fn dimension_mismatch_and_bad_metadata_are_400() {
        let (_dir, router) = fixture("invalid");
        let body = json!({"records": [record("a", "doc", "u1", [1.0, 0.0])]});
        call(&router, post(ADD, Some(KEY), &body)).await;

        let wrong = json!({"records": [{
            "id": "b", "document": "d", "metadata": {"userId": "u1"}, "embedding": [1.0, 2.0, 3.0],
        }]});
        let (status, answer) = call(&router, post(ADD, Some(KEY), &wrong)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(answer["code"], "INVALID_INPUT");

        let nested = json!({"records": [{
            "id": "c", "document": "d", "metadata": {"userId": "u1", "x": {"y": 1}}, "embedding": [1.0, 2.0],
        }]});
        let (status, answer) = call(&router, post(ADD, Some(KEY), &nested)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(answer["code"], "INVALID_INPUT");

        let query = json!({"embedding": [1.0], "userId": "u1", "k": 1});
        let (status, answer) = call(&router, post(QUERY, Some(KEY), &query)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(answer["code"], "INVALID_INPUT");
    }

    #[tokio::test]
    async fn malformed_bodies_are_400_and_never_echoed() {
        let (_dir, router) = fixture("malformed");
        let secret = "SECRET-DOCUMENT-TEXT";
        let bodies = [
            json!({"records": [{"id": 7, "document": secret, "metadata": {}, "embedding": [1.0]}]}),
            json!({"records": [{"id": "a", "document": secret, "metadata": {}}]}),
            json!({"records": secret}),
            json!({"nothing": secret}),
            json!([secret]),
        ];
        for body in bodies {
            let (status, answer) = call(&router, post(ADD, Some(KEY), &body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(answer["code"], "INVALID_INPUT");
            assert!(!answer.to_string().contains(secret), "{answer}");
        }
        let query = json!({"embedding": [secret], "userId": "u1", "k": 1});
        let (status, answer) = call(&router, post(QUERY, Some(KEY), &query)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!answer.to_string().contains(secret), "{answer}");
        // A body that is not JSON at all, and a non-JSON content type.
        let (status, _) = call(&router, raw_post(ADD, Some(KEY), b"{ not json".to_vec())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let request = Request::builder()
            .method(Method::POST)
            .uri(ADD)
            .header("content-type", "text/plain")
            .header("content-length", 2)
            .header("x-nexus-service-key", KEY)
            .body(Body::from("{}"))
            .unwrap();
        let (status, _) = call(&router, request).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn count_needs_a_user_id() {
        let (_dir, router) = fixture("count-user");
        for path in [COUNT.to_string(), format!("{COUNT}?userId=")] {
            let (status, answer) = call(&router, get(&path, Some(KEY))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
            assert_eq!(answer["code"], "INVALID_INPUT");
        }
        let (_, answer) = call(&router, get(&format!("{COUNT}?userId=a%20b"), Some(KEY))).await;
        assert_eq!(answer, json!({"count": 0}));
    }

    #[tokio::test]
    async fn unknown_routes_and_collections_are_404() {
        let (_dir, router) = fixture("unknown");
        let (status, answer) =
            call(&router, get("/vectors/other/count?userId=u1", Some(KEY))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(answer["code"], "NOT_FOUND");
        let (status, _) = call(&router, get("/nothing", Some(KEY))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // GET /api is the one open route, like the other services.
        let (status, _) = call(&router, get("/api", None)).await;
        assert_eq!(status, StatusCode::OK);
    }
}
