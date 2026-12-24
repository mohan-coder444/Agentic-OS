// The auth service (RC3 `backend/services/auth`) in the Rust core:
// `POST /google` (Firebase ID token in, session cookie + user out),
// `POST /logout`, `GET /me`, `GET /api`. Paths, statuses, bodies
// (including key order), cookies and the service-key rule match RC3,
// local cookie mode only (Decision 17). User find-or-create sits behind
// `UserStore` so logic tests run without MongoDB; the replay (Task 7)
// exercises `MongoUserStore` against the real driver.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use bson::oid::ObjectId;
use bson::{DateTime, Document, doc};
use serde_json::{Map, Value, json};

use super::cookies;
use super::db::{Db, DbError};
use super::errors::{Code, fail};
use super::firebase::IdTokenVerifier;
use super::http::{AUTH_JSON_LIMIT, json_response, read_body};
use super::key;
use super::session_store::SessionStore;
use super::sessions;
use super::validate;
use crate::gateway::config::Secret;
use crate::gateway::session::session_cookie;

/// Every route this router serves, as (method, path). The router is
/// built from this table, and the no-key test iterates the same table.
pub const ROUTES: [(&str, &str); 4] = [
    ("GET", "/api"),
    ("POST", "/google"),
    ("POST", "/logout"),
    ("GET", "/me"),
];

#[derive(Clone, Debug, PartialEq)]
pub struct UserRecord {
    pub id: String,
    pub firebase_uid: String,
    pub email: String,
    pub name: String,
    pub avatar: String,
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
    pub version: i64,
}

/// A user plus the store's answer about how this call obtained it: a
/// created document is serialized in Mongoose's schema order, a found
/// one in the order its stored BSON document carries.
#[derive(Clone, Debug)]
pub struct UserEntry {
    pub user: UserRecord,
    /// `true` when this call inserted the document.
    pub created: bool,
    /// The stored document's field order for a found user; empty when
    /// `created`, where the schema order applies.
    pub stored_order: Vec<String>,
}

/// The key order Mongoose uses for a document it creates: the schema
/// fields in `models/User.js` order, then `_id`, the timestamps and
/// `__v` (verified offline against RC3's Mongoose 9.13.1).
const CREATED_ORDER: [&str; 8] = [
    "name",
    "email",
    "firebaseUID",
    "avatar",
    "_id",
    "createdAt",
    "updatedAt",
    "__v",
];

/// One user field, converted as `toJSON` would: ObjectId hex, ISO
/// milliseconds, `__v` as a number.
fn field_json(user: &UserRecord, key: &str) -> Option<Value> {
    Some(match key {
        "name" => Value::String(user.name.clone()),
        "email" => Value::String(user.email.clone()),
        "firebaseUID" => Value::String(user.firebase_uid.clone()),
        "avatar" => Value::String(user.avatar.clone()),
        "_id" => Value::String(user.id.clone()),
        "createdAt" => Value::String(sessions::iso_millis(user.created_at)),
        "updatedAt" => Value::String(sessions::iso_millis(user.updated_at)),
        "__v" => Value::Number(user.version.into()),
        _ => return None,
    })
}

/// The user JSON exactly as `res.json({user})` serializes a Mongoose
/// document. A created document comes out in schema order; a found one
/// in its stored document's key order (`User.hydrate(doc).toJSON()`).
pub fn user_json(entry: &UserEntry) -> Value {
    let mut order: Vec<&str> = Vec::with_capacity(CREATED_ORDER.len());
    if entry.created {
        order.extend(CREATED_ORDER);
    } else {
        for key in &entry.stored_order {
            let key = key.as_str();
            if CREATED_ORDER.contains(&key) && !order.contains(&key) {
                order.push(key);
            }
        }
        // A stored document that predates a schema field still reports
        // it, in schema order, as today's conversion fills it in.
        for key in CREATED_ORDER {
            if !order.contains(&key) {
                order.push(key);
            }
        }
    }
    let mut map = Map::new();
    for key in order {
        if let Some(value) = field_json(&entry.user, key) {
            map.insert(key.to_string(), value);
        }
    }
    Value::Object(map)
}

pub trait UserStore: Send + Sync {
    fn find_or_create<'a>(
        &'a self,
        firebase_uid: &'a str,
        email: &'a str,
        name: &'a str,
        avatar: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<UserEntry, DbError>> + Send + 'a>>;
}

/// The MongoDB store: `User.findOne({firebaseUID})`, else `User.create`
/// with fields in schema order, so a Rust-written document reads back
/// like a Node-written one. Any failure — including a duplicate-key
/// race on the unique `firebaseUID` index — is a database error,
/// exactly as RC3's catch around find-or-create maps every throw to its
/// 503.
pub struct MongoUserStore {
    db: Db,
}

impl MongoUserStore {
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

impl UserStore for MongoUserStore {
    fn find_or_create<'a>(
        &'a self,
        firebase_uid: &'a str,
        email: &'a str,
        name: &'a str,
        avatar: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<UserEntry, DbError>> + Send + 'a>> {
        Box::pin(async move {
            let users = self.db.users();
            let found = users
                .find_one(doc! { "firebaseUID": firebase_uid })
                .await
                .map_err(|_| DbError::Unavailable)?;
            if let Some(found) = found {
                return Ok(UserEntry {
                    user: record_from_document(&found),
                    created: false,
                    stored_order: found.keys().cloned().collect(),
                });
            }
            let now = SystemTime::now();
            let millis = now
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let document = doc! {
                "name": name,
                "email": email,
                "firebaseUID": firebase_uid,
                "avatar": avatar,
                "_id": ObjectId::new(),
                "createdAt": DateTime::from_millis(millis),
                "updatedAt": DateTime::from_millis(millis),
                "__v": 0i32,
            };
            match users.insert_one(document.clone()).await {
                Ok(_) => Ok(UserEntry {
                    user: record_from_document(&document),
                    created: true,
                    stored_order: Vec::new(),
                }),
                Err(_) => Err(DbError::Unavailable),
            }
        })
    }
}

fn text_field(doc: &Document, key: &str) -> String {
    match doc.get(key) {
        Some(bson::Bson::String(s)) => s.clone(),
        Some(bson::Bson::ObjectId(id)) => id.to_hex(),
        _ => String::new(),
    }
}

fn time_field(doc: &Document, key: &str) -> SystemTime {
    match doc.get(key) {
        Some(bson::Bson::DateTime(dt)) => {
            let millis = dt.timestamp_millis();
            if millis >= 0 {
                UNIX_EPOCH + Duration::from_millis(millis as u64)
            } else {
                UNIX_EPOCH - Duration::from_millis(millis.unsigned_abs())
            }
        }
        _ => SystemTime::now(),
    }
}

fn record_from_document(doc: &Document) -> UserRecord {
    let version = match doc.get("__v") {
        Some(bson::Bson::Int32(v)) => i64::from(*v),
        Some(bson::Bson::Int64(v)) => *v,
        _ => 0,
    };
    UserRecord {
        id: text_field(doc, "_id"),
        firebase_uid: text_field(doc, "firebaseUID"),
        email: text_field(doc, "email"),
        name: text_field(doc, "name"),
        avatar: text_field(doc, "avatar"),
        created_at: time_field(doc, "createdAt"),
        updated_at: time_field(doc, "updatedAt"),
        version,
    }
}

/// In-memory store for tests (and the replay's seeding-free paths): the
/// same find-or-create contract, no database. `set_fail` simulates a
/// database outage, `set_create_fail` only a failing insert (find
/// misses, create errors); `calls` counts handler-driven lookups.
#[derive(Default)]
pub struct InMemoryUserStore {
    records: Mutex<HashMap<String, UserEntry>>,
    fail: AtomicBool,
    create_fail: AtomicBool,
    calls: AtomicUsize,
}

impl InMemoryUserStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_fail(&self, fail: bool) {
        self.fail.store(fail, Ordering::SeqCst);
    }

    pub fn set_create_fail(&self, fail: bool) {
        self.create_fail.store(fail, Ordering::SeqCst);
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub fn len(&self) -> usize {
        self.records.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get_by_uid(&self, firebase_uid: &str) -> Option<UserRecord> {
        self.records
            .lock()
            .unwrap()
            .get(firebase_uid)
            .map(|entry| entry.user.clone())
    }

    /// Seed a user as an already-stored document whose BSON key order is
    /// `stored_order`, so the next sign-in takes the found path.
    pub fn insert_stored(&self, user: UserRecord, stored_order: &[&str]) {
        let entry = UserEntry {
            user: user.clone(),
            created: false,
            stored_order: stored_order.iter().map(|key| (*key).to_string()).collect(),
        };
        self.records
            .lock()
            .unwrap()
            .insert(user.firebase_uid.clone(), entry);
    }
}

impl UserStore for InMemoryUserStore {
    fn find_or_create<'a>(
        &'a self,
        firebase_uid: &'a str,
        email: &'a str,
        name: &'a str,
        avatar: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<UserEntry, DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                return Err(DbError::Unavailable);
            }
            let mut records = self.records.lock().unwrap();
            if let Some(existing) = records.get(firebase_uid) {
                return Ok(UserEntry {
                    user: existing.user.clone(),
                    created: false,
                    stored_order: existing.stored_order.clone(),
                });
            }
            if self.create_fail.load(Ordering::SeqCst) {
                return Err(DbError::Unavailable);
            }
            let now = SystemTime::now();
            let entry = UserEntry {
                user: UserRecord {
                    id: ObjectId::new().to_hex(),
                    firebase_uid: firebase_uid.to_string(),
                    email: email.to_string(),
                    name: name.to_string(),
                    avatar: avatar.to_string(),
                    created_at: now,
                    updated_at: now,
                    version: 0,
                },
                created: true,
                stored_order: Vec::new(),
            };
            records.insert(firebase_uid.to_string(), entry.clone());
            Ok(entry)
        })
    }
}

/// The auth router's wiring. There is deliberately no `Db` field: the
/// handlers never query one directly (the `UserStore` does), and
/// carrying a client here forced callers that only have stores — the
/// desktop's degraded-startup phase — to fabricate a second pool just
/// to fill a slot nobody read.
pub struct AuthState {
    pub users: Arc<dyn UserStore>,
    pub sessions: Arc<SessionStore>,
    pub jwt_secret: Secret,
    pub service_key: Secret,
    pub verifier: Arc<dyn IdTokenVerifier>,
    pub project_id: String,
}

impl AuthState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        users: Arc<dyn UserStore>,
        sessions: Arc<SessionStore>,
        jwt_secret: Secret,
        service_key: Secret,
        verifier: Arc<dyn IdTokenVerifier>,
        project_id: String,
    ) -> Self {
        Self {
            users,
            sessions,
            jwt_secret,
            service_key,
            verifier,
            project_id,
        }
    }

    /// Production wiring: the Mongo store over the shared `Db` (the one
    /// pool both services share; the client itself is not retained).
    pub fn with_db(
        db: Db,
        sessions: Arc<SessionStore>,
        jwt_secret: Secret,
        service_key: Secret,
        verifier: Arc<dyn IdTokenVerifier>,
        project_id: String,
    ) -> Self {
        let users: Arc<dyn UserStore> = Arc::new(MongoUserStore::new(db));
        Self::new(
            users,
            sessions,
            jwt_secret,
            service_key,
            verifier,
            project_id,
        )
    }
}

struct Inner {
    users: Arc<dyn UserStore>,
    sessions: Arc<SessionStore>,
    jwt_secret: Secret,
    verifier: Arc<dyn IdTokenVerifier>,
}

pub fn auth_router(state: AuthState) -> Router {
    let AuthState {
        users,
        sessions,
        jwt_secret,
        service_key,
        verifier,
        project_id: _project_id,
    } = state;
    let inner = Arc::new(Inner {
        users,
        sessions,
        jwt_secret,
        verifier,
    });
    let mut router: Router<Arc<Inner>> = Router::new();
    for (method, path) in ROUTES {
        router = mount(router, method, path);
    }
    let router = router.with_state(inner);
    key::protect(router, &service_key)
}

/// Add one `ROUTES` entry. An entry without a handler arm is a
/// programming error and fails loudly instead of silently mounting
/// nothing behind the service key.
fn mount(router: Router<Arc<Inner>>, method: &str, path: &str) -> Router<Arc<Inner>> {
    match (method, path) {
        ("GET", "/api") => router.route(path, get(api)),
        ("POST", "/google") => router.route(path, post(google_login)),
        ("POST", "/logout") => router.route(path, post(logout)),
        ("GET", "/me") => router.route(path, get(me)),
        other => panic!("auth route {other:?} has no handler"),
    }
}

/// RC3's global body parsers run before every route; draining through
/// the shared reader here keeps their 400/413 answers on every route.
async fn drain_body(headers: &HeaderMap, body: Body) -> Result<(), Response> {
    read_body(body, AUTH_JSON_LIMIT, headers).await.map(|_| ())
}

async fn api(State(_inner): State<Arc<Inner>>, headers: HeaderMap, body: Body) -> Response {
    if let Err(response) = drain_body(&headers, body).await {
        return response;
    }
    json_response(StatusCode::OK, &json!({"message": "Hello from Auth"}))
}

async fn google_login(State(inner): State<Arc<Inner>>, headers: HeaderMap, body: Body) -> Response {
    let parsed = match read_body(body, AUTH_JSON_LIMIT, &headers).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let valid = match validate::auth_google_login(parsed.as_ref()) {
        Ok(valid) => valid,
        Err(issues) => return super::errors::invalid_input(issues),
    };
    let id_token = valid["idToken"].as_str().unwrap_or_default();

    let decoded = match inner.verifier.verify(id_token).await {
        Ok(decoded) => decoded,
        Err(super::firebase::VerifyError::Rejected) => {
            return fail(
                Code::NotAuthenticated,
                Some("Invalid or expired token"),
                None,
            );
        }
    };

    let entry = match inner
        .users
        .find_or_create(
            &decoded.uid,
            decoded.email.as_deref().unwrap_or(""),
            decoded.name.as_deref().unwrap_or(""),
            decoded.picture.as_deref().unwrap_or(""),
        )
        .await
    {
        Ok(entry) => entry,
        Err(_) => {
            return fail(
                Code::ServiceUnavailable,
                Some("Account database unavailable"),
                None,
            );
        }
    };
    let user = &entry.user;

    let sid = match sessions::create(&inner.sessions, &user.id).await {
        Ok(sid) => sid,
        Err(_) => {
            return fail(
                Code::ServiceUnavailable,
                Some("Session store unavailable"),
                None,
            );
        }
    };
    let token = sessions::issue_session_token(
        &user.id,
        &user.name,
        &user.email,
        &user.avatar,
        &sid,
        &inner.jwt_secret,
    );

    let mut response = json_response(StatusCode::OK, &json!({"user": user_json(&entry)}));
    response
        .headers_mut()
        .insert(header::SET_COOKIE, cookies::session_cookie(&token));
    response
}

async fn logout(State(inner): State<Arc<Inner>>, headers: HeaderMap, body: Body) -> Response {
    if let Err(response) = drain_body(&headers, body).await {
        return response;
    }
    // Any failure (store down, bad token) still clears the cookie, as
    // RC3's catch-and-continue does.
    let token = session_cookie(&headers);
    let _ = sessions::end_session(&inner.sessions, token.as_deref(), &inner.jwt_secret).await;

    let mut response = json_response(StatusCode::OK, &json!({"message": "Logged out"}));
    response
        .headers_mut()
        .insert(header::SET_COOKIE, cookies::clear_cookie());
    response
}

async fn me(State(inner): State<Arc<Inner>>, headers: HeaderMap, body: Body) -> Response {
    if let Err(response) = drain_body(&headers, body).await {
        return response;
    }
    let Some(token) = session_cookie(&headers) else {
        return fail(Code::NotAuthenticated, None, None);
    };
    let Some(claims) = sessions::verify_token(&token, &inner.jwt_secret, false) else {
        return fail(Code::NotAuthenticated, None, None);
    };
    let mut user = Map::new();
    if let Some(value) = &claims.user_id {
        user.insert("_id".into(), value.clone());
    }
    if let Some(value) = &claims.name {
        user.insert("name".into(), value.clone());
    }
    if let Some(value) = &claims.email {
        user.insert("email".into(), value.clone());
    }
    if let Some(value) = &claims.avatar {
        user.insert("avatar".into(), value.clone());
    }
    json_response(StatusCode::OK, &json!({"user": Value::Object(user)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "has no handler")]
    fn route_without_handler_arm_fails_loudly() {
        let router: Router<Arc<Inner>> = Router::new();
        let _ = mount(router, "GET", "/nope");
    }
}
