// The chat service (RC3 `backend/services/chat`) in the Rust core:
// conversations (list, create, delete with their messages), messages
// (list; add, agent-only) and build sessions (list without files,
// create, get, delete). Paths, statuses, bodies (including key
// order) and the service-key rule match RC3; identity comes only from
// the gateway's `x-user-id` header. Persistence sits behind
// `ChatStore` so handler logic tests run without MongoDB; the replay
// (Task 7) exercises `MongoChatStore` against the real driver.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::SystemTime;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{delete, get, post};
use bson::doc;
use futures_util::TryStreamExt;
use serde_json::{Value, json};

use super::builds::{
    BuildRecord, build_created_body_with_js_title, build_created_json, build_document,
    build_list_json, build_stored_json, files_from_value, new_build, record_from_build_document,
    resolve_model_used, resolve_title,
};
use super::conversations::{
    ConversationRecord, bson_datetime, conversation_created_json, conversation_document,
    conversation_stored_json, parse_object_id, record_from_conversation_document, retitled_title,
};
use super::db::{Db, DbError};
use super::errors::{Code, fail, invalid_input};
use super::http::{CHAT_JSON_LIMIT, json_response, json_response_bytes, read_body};
use super::key;
use super::messages::{
    ArtifactRecord, FileRecord, MessageRecord, artifacts_from_value, message_created_json,
    message_document, message_stored_json, new_message, record_from_message_document,
};
use super::validate;
use crate::gateway::config::Secret;

/// Every route this router serves, as (method, path). The router is
/// built from this table, and the no-key test iterates the same table.
pub const ROUTES: [(&str, &str); 10] = [
    ("GET", "/api"),
    ("GET", "/conversations"),
    ("POST", "/conversations"),
    ("DELETE", "/conversations/{id}"),
    ("GET", "/conversations/{id}/messages"),
    ("POST", "/conversations/{id}/messages"),
    ("GET", "/builds"),
    ("POST", "/builds"),
    ("GET", "/builds/{id}"),
    ("DELETE", "/builds/{id}"),
];

pub struct ChatState {
    pub store: Arc<dyn ChatStore>,
    pub service_key: Secret,
}

/// The boxed future a message read resolves to: Ok(None) when the user does not own the conversation.
type MessagesFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Vec<MessageRecord>>, DbError>> + Send + 'a>>;

/// The chat persistence contract. Every method takes the owning
/// user and verifies ownership inside the call, so a build or
/// conversation belonging to someone else is indistinguishable from
/// one that does not exist.
pub trait ChatStore: Send + Sync {
    fn list_conversations<'a>(
        &'a self,
        user: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ConversationRecord>, DbError>> + Send + 'a>>;

    fn create_conversation<'a>(
        &'a self,
        user: &'a str,
        title: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<ConversationRecord, DbError>> + Send + 'a>>;

    fn find_conversation<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<ConversationRecord>, DbError>> + Send + 'a>>;

    /// Delete the conversation's messages first, then the conversation
    /// itself (RC3's order), returning the deleted record so the
    /// handler answers with its canonical id. `Ok(None)` when no such
    /// conversation belongs to the user.
    fn delete_conversation<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<ConversationRecord>, DbError>> + Send + 'a>>;

    /// The conversation's messages in order. Ownership is checked in
    /// the same call: `Ok(None)` when no such conversation belongs to
    /// the user, and nothing is read in that case.
    fn list_messages<'a>(&'a self, user: &'a str, conversation_id: &'a str) -> MessagesFuture<'a>;

    /// Insert the message, then touch the conversation: `updatedAt`
    /// moves to now and the retitle rule applies. `Ok(None)` when no
    /// such conversation belongs to the user, and nothing is written.
    fn add_message<'a>(
        &'a self,
        user: &'a str,
        conversation_id: &'a str,
        role: &'a str,
        content: &'a str,
        artifacts: &'a [ArtifactRecord],
    ) -> Pin<Box<dyn Future<Output = Result<Option<MessageRecord>, DbError>> + Send + 'a>>;

    /// The user's builds, most recently updated first, with `files`
    /// projected out (`select("-files")`): the returned records
    /// carry no files.
    fn list_builds<'a>(
        &'a self,
        user: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<BuildRecord>, DbError>> + Send + 'a>>;

    /// Insert a build with the caller's already-defaulted fields.
    fn create_build<'a>(
        &'a self,
        user: &'a str,
        prompt: &'a str,
        files: &'a [FileRecord],
        model_used: &'a str,
        title: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<BuildRecord, DbError>> + Send + 'a>>;

    /// The build with this id, only when it belongs to the user:
    /// `Ok(None)` for another user's build or an unknown id.
    fn find_build<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<BuildRecord>, DbError>> + Send + 'a>>;

    /// Delete the user's build, returning the deleted record so the
    /// handler answers with its canonical id. `Ok(None)` when no such
    /// build belongs to the user, and nothing is deleted.
    fn delete_build<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<BuildRecord>, DbError>> + Send + 'a>>;
}

// ---- MongoDB store -------------------------------------------------------------

/// The MongoDB store: the same documents Mongoose writes (`_id`
/// ObjectId, millisecond BSON datetimes, `__v: 0`, stored field
/// order), and the same queries RC3 runs. Every driver failure
/// collapses to `DbError::Unavailable` without its source, so no URI
/// or driver text can reach a log line.
pub struct MongoChatStore {
    db: Db,
}

impl MongoChatStore {
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

fn unavailable<T>(result: Result<T, mongodb::error::Error>) -> Result<T, DbError> {
    result.map_err(|_| DbError::Unavailable)
}

async fn collect_sorted(
    collection: &mongodb::Collection<bson::Document>,
    filter: bson::Document,
    sort: bson::Document,
) -> Result<Vec<bson::Document>, DbError> {
    let mut cursor = unavailable(collection.find(filter).sort(sort).await)?;
    let mut documents = Vec::new();
    loop {
        match cursor.try_next().await {
            Ok(Some(document)) => documents.push(document),
            Ok(None) => return Ok(documents),
            Err(_) => return Err(DbError::Unavailable),
        }
    }
}

impl ChatStore for MongoChatStore {
    fn list_conversations<'a>(
        &'a self,
        user: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ConversationRecord>, DbError>> + Send + 'a>> {
        Box::pin(async move {
            // Ties on `updatedAt` come back in natural order, as
            // Mongoose returns them for a sort with no secondary key.
            // Task 7's replay seeds equal timestamps to compare with Node.
            let documents = collect_sorted(
                &self.db.conversations(),
                doc! { "userId": user },
                doc! { "updatedAt": -1 },
            )
            .await?;
            Ok(documents
                .iter()
                .map(record_from_conversation_document)
                .collect())
        })
    }

    fn create_conversation<'a>(
        &'a self,
        user: &'a str,
        title: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<ConversationRecord, DbError>> + Send + 'a>> {
        Box::pin(async move {
            let now = SystemTime::now();
            let record = ConversationRecord {
                id: bson::oid::ObjectId::new().to_hex(),
                user_id: user.to_string(),
                title: title.to_string(),
                created_at: now,
                updated_at: now,
                version: 0,
            };
            unavailable(
                self.db
                    .conversations()
                    .insert_one(conversation_document(&record))
                    .await,
            )?;
            Ok(record)
        })
    }

    fn find_conversation<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<ConversationRecord>, DbError>> + Send + 'a>>
    {
        Box::pin(async move {
            let Some(oid) = parse_object_id(id) else {
                return Ok(None);
            };
            let found = unavailable(
                self.db
                    .conversations()
                    .find_one(doc! { "_id": oid, "userId": user })
                    .await,
            )?;
            Ok(found.as_ref().map(record_from_conversation_document))
        })
    }

    fn delete_conversation<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<ConversationRecord>, DbError>> + Send + 'a>>
    {
        Box::pin(async move {
            let Some(oid) = parse_object_id(id) else {
                return Ok(None);
            };
            let found = unavailable(
                self.db
                    .conversations()
                    .find_one(doc! { "_id": oid, "userId": user })
                    .await,
            )?;
            let Some(found) = found else {
                return Ok(None);
            };
            // Messages first, then the conversation (RC3's order).
            unavailable(
                self.db
                    .messages()
                    .delete_many(doc! { "conversationId": oid })
                    .await,
            )?;
            unavailable(
                self.db
                    .conversations()
                    .delete_one(doc! { "_id": oid })
                    .await,
            )?;
            Ok(Some(record_from_conversation_document(&found)))
        })
    }

    fn list_messages<'a>(&'a self, user: &'a str, conversation_id: &'a str) -> MessagesFuture<'a> {
        Box::pin(async move {
            let Some(oid) = parse_object_id(conversation_id) else {
                return Ok(None);
            };
            let owned = unavailable(
                self.db
                    .conversations()
                    .find_one(doc! { "_id": oid, "userId": user })
                    .await,
            )?;
            if owned.is_none() {
                return Ok(None);
            }
            let documents = collect_sorted(
                &self.db.messages(),
                doc! { "conversationId": oid },
                doc! { "createdAt": 1 },
            )
            .await?;
            Ok(Some(
                documents.iter().map(record_from_message_document).collect(),
            ))
        })
    }

    fn add_message<'a>(
        &'a self,
        user: &'a str,
        conversation_id: &'a str,
        role: &'a str,
        content: &'a str,
        artifacts: &'a [ArtifactRecord],
    ) -> Pin<Box<dyn Future<Output = Result<Option<MessageRecord>, DbError>> + Send + 'a>> {
        Box::pin(async move {
            let Some(oid) = parse_object_id(conversation_id) else {
                return Ok(None);
            };
            let found = unavailable(
                self.db
                    .conversations()
                    .find_one(doc! { "_id": oid, "userId": user })
                    .await,
            )?;
            let Some(found) = found else {
                return Ok(None);
            };
            let conv = record_from_conversation_document(&found);
            let message = new_message(&conv.id, role, content, artifacts.to_vec());
            unavailable(
                self.db
                    .messages()
                    .insert_one(message_document(&message))
                    .await,
            )?;
            let now = SystemTime::now();
            let title = retitled_title(&conv.title, content, role);
            unavailable(
                self.db
                    .conversations()
                    .update_one(
                        doc! { "_id": oid },
                        doc! { "$set": { "updatedAt": bson_datetime(now), "title": title } },
                    )
                    .await,
            )?;
            Ok(Some(message))
        })
    }

    fn list_builds<'a>(
        &'a self,
        user: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<BuildRecord>, DbError>> + Send + 'a>> {
        Box::pin(async move {
            // `select("-files")`: project the key out, as Mongoose does.
            let mut cursor = unavailable(
                self.db
                    .builds()
                    .find(doc! { "userId": user })
                    .projection(doc! { "files": 0 })
                    .sort(doc! { "updatedAt": -1 })
                    .await,
            )?;
            let mut builds = Vec::new();
            loop {
                match cursor.try_next().await {
                    Ok(Some(document)) => builds.push(record_from_build_document(&document)),
                    Ok(None) => return Ok(builds),
                    Err(_) => return Err(DbError::Unavailable),
                }
            }
        })
    }

    fn create_build<'a>(
        &'a self,
        user: &'a str,
        prompt: &'a str,
        files: &'a [FileRecord],
        model_used: &'a str,
        title: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<BuildRecord, DbError>> + Send + 'a>> {
        Box::pin(async move {
            let record = new_build(user, prompt, files.to_vec(), model_used, title);
            unavailable(self.db.builds().insert_one(build_document(&record)).await)?;
            Ok(record)
        })
    }

    fn find_build<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<BuildRecord>, DbError>> + Send + 'a>> {
        Box::pin(async move {
            let Some(oid) = parse_object_id(id) else {
                return Ok(None);
            };
            let found = unavailable(
                self.db
                    .builds()
                    .find_one(doc! { "_id": oid, "userId": user })
                    .await,
            )?;
            Ok(found.as_ref().map(record_from_build_document))
        })
    }

    fn delete_build<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<BuildRecord>, DbError>> + Send + 'a>> {
        Box::pin(async move {
            let Some(oid) = parse_object_id(id) else {
                return Ok(None);
            };
            let found = unavailable(
                self.db
                    .builds()
                    .find_one(doc! { "_id": oid, "userId": user })
                    .await,
            )?;
            let Some(found) = found else {
                return Ok(None);
            };
            unavailable(self.db.builds().delete_one(doc! { "_id": oid }).await)?;
            Ok(Some(record_from_build_document(&found)))
        })
    }
}

// ---- in-memory store for tests ---------------------------------------------------

/// In-memory `ChatStore` for tests: the same contract (sorting,
/// retitle, touch, messages-first delete), no database. `set_fail`
/// makes every operation fail; `calls` counts handler-driven calls;
/// `insert_*` seed records with chosen ids and timestamps.
#[derive(Default)]
pub struct FakeChatStore {
    inner: Mutex<FakeInner>,
    fail: AtomicBool,
    calls: AtomicUsize,
}

#[derive(Default)]
struct FakeInner {
    conversations: Vec<(u64, ConversationRecord)>,
    messages: Vec<(u64, MessageRecord)>,
    builds: Vec<(u64, BuildRecord)>,
    seq: u64,
}

impl FakeChatStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_fail(&self, fail: bool) {
        self.fail.store(fail, Ordering::SeqCst);
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub fn insert_conversation(&self, record: ConversationRecord) {
        let mut inner = self.inner.lock().unwrap();
        inner.seq += 1;
        let seq = inner.seq;
        inner.conversations.push((seq, record));
    }

    pub fn insert_message(&self, record: MessageRecord) {
        let mut inner = self.inner.lock().unwrap();
        inner.seq += 1;
        let seq = inner.seq;
        inner.messages.push((seq, record));
    }

    pub fn insert_build(&self, record: BuildRecord) {
        let mut inner = self.inner.lock().unwrap();
        inner.seq += 1;
        let seq = inner.seq;
        inner.builds.push((seq, record));
    }

    pub fn build(&self, id: &str) -> Option<BuildRecord> {
        self.inner
            .lock()
            .unwrap()
            .builds
            .iter()
            .find(|(_, build)| build.id.eq_ignore_ascii_case(id))
            .map(|(_, build)| build.clone())
    }

    pub fn conversation(&self, id: &str) -> Option<ConversationRecord> {
        self.inner
            .lock()
            .unwrap()
            .conversations
            .iter()
            .find(|(_, conv)| conv.id.eq_ignore_ascii_case(id))
            .map(|(_, conv)| conv.clone())
    }

    pub fn messages_of(&self, conversation_id: &str) -> Vec<MessageRecord> {
        let inner = self.inner.lock().unwrap();
        let mut messages: Vec<&MessageRecord> = inner
            .messages
            .iter()
            .filter(|(_, msg)| msg.conversation_id.eq_ignore_ascii_case(conversation_id))
            .map(|(_, msg)| msg)
            .collect();
        messages.sort_by_key(|msg| msg.created_at);
        messages.into_iter().cloned().collect()
    }

    fn enter(&self) -> Result<(), DbError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            Err(DbError::Unavailable)
        } else {
            Ok(())
        }
    }
}

impl ChatStore for FakeChatStore {
    fn list_conversations<'a>(
        &'a self,
        user: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ConversationRecord>, DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.enter()?;
            let inner = self.inner.lock().unwrap();
            let mut conversations: Vec<&(u64, ConversationRecord)> = inner
                .conversations
                .iter()
                .filter(|(_, conv)| conv.user_id == user)
                .collect();
            conversations.sort_by(|a, b| b.1.updated_at.cmp(&a.1.updated_at).then(b.0.cmp(&a.0)));
            Ok(conversations
                .into_iter()
                .map(|(_, conv)| conv.clone())
                .collect())
        })
    }

    fn create_conversation<'a>(
        &'a self,
        user: &'a str,
        title: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<ConversationRecord, DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.enter()?;
            let now = SystemTime::now();
            let record = ConversationRecord {
                id: bson::oid::ObjectId::new().to_hex(),
                user_id: user.to_string(),
                title: title.to_string(),
                created_at: now,
                updated_at: now,
                version: 0,
            };
            let mut inner = self.inner.lock().unwrap();
            inner.seq += 1;
            let seq = inner.seq;
            inner.conversations.push((seq, record.clone()));
            Ok(record)
        })
    }

    fn find_conversation<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<ConversationRecord>, DbError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.enter()?;
            let inner = self.inner.lock().unwrap();
            Ok(inner
                .conversations
                .iter()
                .find(|(_, conv)| conv.user_id == user && conv.id.eq_ignore_ascii_case(id))
                .map(|(_, conv)| conv.clone()))
        })
    }

    fn delete_conversation<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<ConversationRecord>, DbError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.enter()?;
            let mut inner = self.inner.lock().unwrap();
            let owned = inner
                .conversations
                .iter()
                .find(|(_, conv)| conv.user_id == user && conv.id.eq_ignore_ascii_case(id))
                .map(|(_, conv)| conv.clone());
            let Some(owned) = owned else {
                return Ok(None);
            };
            inner
                .messages
                .retain(|(_, msg)| !msg.conversation_id.eq_ignore_ascii_case(id));
            inner
                .conversations
                .retain(|(_, conv)| !conv.id.eq_ignore_ascii_case(id));
            Ok(Some(owned))
        })
    }

    fn list_messages<'a>(&'a self, user: &'a str, conversation_id: &'a str) -> MessagesFuture<'a> {
        Box::pin(async move {
            self.enter()?;
            let inner = self.inner.lock().unwrap();
            let owned = inner.conversations.iter().any(|(_, conv)| {
                conv.user_id == user && conv.id.eq_ignore_ascii_case(conversation_id)
            });
            if !owned {
                return Ok(None);
            }
            let mut messages: Vec<&(u64, MessageRecord)> = inner
                .messages
                .iter()
                .filter(|(_, msg)| msg.conversation_id.eq_ignore_ascii_case(conversation_id))
                .collect();
            messages.sort_by(|a, b| a.1.created_at.cmp(&b.1.created_at).then(a.0.cmp(&b.0)));
            Ok(Some(
                messages.into_iter().map(|(_, msg)| msg.clone()).collect(),
            ))
        })
    }

    fn add_message<'a>(
        &'a self,
        user: &'a str,
        conversation_id: &'a str,
        role: &'a str,
        content: &'a str,
        artifacts: &'a [ArtifactRecord],
    ) -> Pin<Box<dyn Future<Output = Result<Option<MessageRecord>, DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.enter()?;
            let mut inner = self.inner.lock().unwrap();
            let Some(index) = inner.conversations.iter().position(|(_, conv)| {
                conv.user_id == user && conv.id.eq_ignore_ascii_case(conversation_id)
            }) else {
                return Ok(None);
            };
            let message = new_message(
                &inner.conversations[index].1.id,
                role,
                content,
                artifacts.to_vec(),
            );
            inner.seq += 1;
            let seq = inner.seq;
            inner.messages.push((seq, message.clone()));
            let stored = &mut inner.conversations[index].1;
            stored.updated_at = SystemTime::now();
            stored.title = retitled_title(&stored.title, content, role);
            Ok(Some(message))
        })
    }

    fn list_builds<'a>(
        &'a self,
        user: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<BuildRecord>, DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.enter()?;
            let inner = self.inner.lock().unwrap();
            let mut builds: Vec<&(u64, BuildRecord)> = inner
                .builds
                .iter()
                .filter(|(_, build)| build.user_id == user)
                .collect();
            builds.sort_by(|a, b| b.1.updated_at.cmp(&a.1.updated_at).then(b.0.cmp(&a.0)));
            // The projection drops files, as the Mongo query does.
            Ok(builds
                .into_iter()
                .map(|(_, build)| BuildRecord {
                    files: Vec::new(),
                    ..build.clone()
                })
                .collect())
        })
    }

    fn create_build<'a>(
        &'a self,
        user: &'a str,
        prompt: &'a str,
        files: &'a [FileRecord],
        model_used: &'a str,
        title: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<BuildRecord, DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.enter()?;
            let record = new_build(user, prompt, files.to_vec(), model_used, title);
            let mut inner = self.inner.lock().unwrap();
            inner.seq += 1;
            let seq = inner.seq;
            inner.builds.push((seq, record.clone()));
            Ok(record)
        })
    }

    fn find_build<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<BuildRecord>, DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.enter()?;
            let inner = self.inner.lock().unwrap();
            Ok(inner
                .builds
                .iter()
                .find(|(_, build)| build.user_id == user && build.id.eq_ignore_ascii_case(id))
                .map(|(_, build)| build.clone()))
        })
    }

    fn delete_build<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<BuildRecord>, DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.enter()?;
            let mut inner = self.inner.lock().unwrap();
            let owned = inner
                .builds
                .iter()
                .find(|(_, build)| build.user_id == user && build.id.eq_ignore_ascii_case(id))
                .map(|(_, build)| build.clone());
            let Some(owned) = owned else {
                return Ok(None);
            };
            inner
                .builds
                .retain(|(_, build)| !build.id.eq_ignore_ascii_case(id));
            Ok(Some(owned))
        })
    }
}

// ---- router and handlers -----------------------------------------------------------

struct Inner {
    store: Arc<dyn ChatStore>,
}

pub fn chat_router(state: ChatState) -> Router {
    let ChatState { store, service_key } = state;
    let inner = Arc::new(Inner { store });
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
        ("GET", "/conversations") => router.route(path, get(list_conversations)),
        ("POST", "/conversations") => router.route(path, post(create_conversation)),
        ("DELETE", "/conversations/{id}") => router.route(path, delete(delete_conversation)),
        ("GET", "/conversations/{id}/messages") => router.route(path, get(get_messages)),
        ("POST", "/conversations/{id}/messages") => router.route(path, post(add_message)),
        ("GET", "/builds") => router.route(path, get(list_builds)),
        ("POST", "/builds") => router.route(path, post(create_build)),
        ("GET", "/builds/{id}") => router.route(path, get(get_build)),
        ("DELETE", "/builds/{id}") => router.route(path, delete(delete_build)),
        other => panic!("chat route {other:?} has no handler"),
    }
}

/// RC3's global body parsers run before every route; draining through
/// the shared reader here keeps their 400/413 answers on every route.
/// Known difference: serde_json rejects a lone surrogate escape such as
/// `\ud83d` that `JSON.parse` accepts (Node then stores U+FFFD). The
/// build create response is the other side of that case — a title
/// sliced mid-emoji — and writes the escape by hand; see
/// `create_build`.
async fn drain_body(headers: &HeaderMap, body: Body) -> Result<(), Response> {
    read_body(body, CHAT_JSON_LIMIT, headers).await.map(|_| ())
}

/// Identity comes only from the gateway's `x-user-id` header; an
/// absent or empty value is unauthenticated, as RC3's falsy check is.
/// Repeated headers join with ", " in order, as Node's `req.headers`
/// does, so duplicates name a different user, never the first value.
/// Known difference: Node reads header bytes as latin-1, so a non-UTF-8
/// value is accepted there. Here it is unauthenticated.
fn session_user(headers: &HeaderMap) -> Option<String> {
    let mut values = Vec::new();
    for value in headers.get_all("x-user-id") {
        values.push(value.to_str().ok()?);
    }
    let joined = values.join(", ");
    (!joined.is_empty()).then_some(joined)
}

/// A store failure in any handler: RC3's handlers do not catch, so
/// Express's error handler answers 500 INTERNAL. Only the error kind
/// is logged, never a URI or driver text.
fn store_failed(error: DbError) -> Response {
    eprintln!("nexus-core: chat store error: {error}");
    fail(Code::Internal, None, None)
}

fn not_authenticated() -> Response {
    fail(Code::NotAuthenticated, None, None)
}

fn conversation_not_found() -> Response {
    fail(Code::NotFound, Some("Conversation not found"), None)
}

fn build_not_found() -> Response {
    fail(Code::NotFound, Some("Build session not found"), None)
}

/// Validate the `:id` path parameter the way RC3's `validate`
/// middleware does for the `conversationId` schema.
fn validated_id(id: &str) -> Result<String, Response> {
    let params = json!({"id": id});
    match validate::params_id(Some(&params)) {
        Ok(valid) => Ok(valid["id"].as_str().unwrap_or_default().to_string()),
        Err(issues) => Err(invalid_input(issues)),
    }
}

async fn api(State(_inner): State<Arc<Inner>>, headers: HeaderMap, body: Body) -> Response {
    if let Err(response) = drain_body(&headers, body).await {
        return response;
    }
    json_response(StatusCode::OK, &json!({"message": "Hello from Chat"}))
}

async fn list_conversations(
    State(inner): State<Arc<Inner>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Err(response) = drain_body(&headers, body).await {
        return response;
    }
    let Some(user) = session_user(&headers) else {
        return not_authenticated();
    };
    match inner.store.list_conversations(&user).await {
        Ok(conversations) => {
            let values: Vec<Value> = conversations.iter().map(conversation_stored_json).collect();
            json_response(StatusCode::OK, &json!({"conversations": values}))
        }
        Err(error) => store_failed(error),
    }
}

async fn create_conversation(
    State(inner): State<Arc<Inner>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let parsed = match read_body(body, CHAT_JSON_LIMIT, &headers).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let valid = match validate::create_conversation(parsed.as_ref()) {
        Ok(valid) => valid,
        Err(issues) => return invalid_input(issues),
    };
    let Some(user) = session_user(&headers) else {
        return not_authenticated();
    };
    // `title || "New chat"`: an absent or empty title takes the default.
    let title = valid
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.is_empty())
        .unwrap_or("New chat");
    match inner.store.create_conversation(&user, title).await {
        Ok(conv) => json_response(
            StatusCode::CREATED,
            &json!({"conversation": conversation_created_json(&conv)}),
        ),
        Err(error) => store_failed(error),
    }
}

async fn get_messages(
    State(inner): State<Arc<Inner>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Err(response) = drain_body(&headers, body).await {
        return response;
    }
    let id = match validated_id(&id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(user) = session_user(&headers) else {
        return not_authenticated();
    };
    match inner.store.list_messages(&user, &id).await {
        Ok(Some(messages)) => {
            let values: Vec<Value> = messages.iter().map(message_stored_json).collect();
            json_response(StatusCode::OK, &json!({"messages": values}))
        }
        Ok(None) => conversation_not_found(),
        Err(error) => store_failed(error),
    }
}

async fn delete_conversation(
    State(inner): State<Arc<Inner>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Err(response) = drain_body(&headers, body).await {
        return response;
    }
    let id = match validated_id(&id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(user) = session_user(&headers) else {
        return not_authenticated();
    };
    match inner.store.delete_conversation(&user, &id).await {
        // RC3 answers with the deleted document's `_id` — canonical
        // lowercase hex even when the request id was uppercase.
        Ok(Some(deleted)) => json_response(
            StatusCode::OK,
            &json!({"message": "Deleted", "conversationId": deleted.id}),
        ),
        Ok(None) => conversation_not_found(),
        Err(error) => store_failed(error),
    }
}

async fn add_message(
    State(inner): State<Arc<Inner>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let parsed = match read_body(body, CHAT_JSON_LIMIT, &headers).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    // `validate` checks body before params (its fixed part order), so a
    // bad body is reported even when the id is also bad.
    let valid = match validate::add_message(parsed.as_ref()) {
        Ok(valid) => valid,
        Err(issues) => return invalid_input(issues),
    };
    let id = match validated_id(&id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(user) = session_user(&headers) else {
        return not_authenticated();
    };
    // Only the agent service may write a message: the gateway strips
    // `x-from-agent` from browser requests, so a present, non-empty
    // header is the agent's credential here (RC3's `Boolean(...)`).
    let from_agent = headers
        .get("x-from-agent")
        .is_some_and(|value| !value.is_empty());
    if !from_agent {
        return fail(
            Code::Forbidden,
            Some("Messages are sent through /agent/run."),
            None,
        );
    }
    let role = match headers.get("x-role") {
        None => "user",
        // A non-UTF8 header value can never equal user/assistant.
        Some(value) => value.to_str().unwrap_or(""),
    };
    if role != "user" && role != "assistant" {
        // RC3's hand-built body in `addMessage`, byte for byte.
        return json_response(
            StatusCode::BAD_REQUEST,
            &Value::Object({
                let mut body = serde_json::Map::new();
                body.insert(
                    "message".into(),
                    Value::String("x-role must be user or assistant".into()),
                );
                body.insert("code".into(), Value::String("INVALID_INPUT".into()));
                body.insert("retryable".into(), Value::Bool(false));
                body.insert(
                    "issues".into(),
                    json!([{"path": "x-role", "message": "must be user or assistant"}]),
                );
                body
            }),
        );
    }
    let content = valid["content"].as_str().unwrap_or_default();
    let artifacts = artifacts_from_value(valid.get("artifacts"));
    match inner
        .store
        .add_message(&user, &id, role, content, &artifacts)
        .await
    {
        Ok(Some(message)) => json_response(
            StatusCode::CREATED,
            &json!({"userMsg": message_created_json(&message)}),
        ),
        Ok(None) => conversation_not_found(),
        Err(error) => store_failed(error),
    }
}

async fn list_builds(State(inner): State<Arc<Inner>>, headers: HeaderMap, body: Body) -> Response {
    if let Err(response) = drain_body(&headers, body).await {
        return response;
    }
    let Some(user) = session_user(&headers) else {
        return not_authenticated();
    };
    match inner.store.list_builds(&user).await {
        Ok(builds) => {
            let values: Vec<Value> = builds.iter().map(build_list_json).collect();
            json_response(StatusCode::OK, &json!({"builds": values}))
        }
        Err(error) => store_failed(error),
    }
}

async fn create_build(State(inner): State<Arc<Inner>>, headers: HeaderMap, body: Body) -> Response {
    let parsed = match read_body(body, CHAT_JSON_LIMIT, &headers).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let valid = match validate::create_build(parsed.as_ref()) {
        Ok(valid) => valid,
        Err(issues) => return invalid_input(issues),
    };
    let Some(user) = session_user(&headers) else {
        return not_authenticated();
    };
    let prompt = valid["prompt"].as_str().unwrap_or_default();
    // `files || []`, `modelUsed || "auto"`, `title || prompt.slice(0, 60)`.
    let (title, derived_units) = resolve_title(prompt, valid.get("title").and_then(Value::as_str));
    let model_used = resolve_model_used(valid.get("modelUsed").and_then(Value::as_str));
    let files = files_from_value(valid.get("files"));
    match inner
        .store
        .create_build(&user, prompt, &files, model_used, &title)
        .await
    {
        Ok(build) => match derived_units {
            // The stored title is the lossy U+FFFD form; this response
            // echoes the in-memory JS string, lone surrogate and all.
            Some(units) => json_response_bytes(
                StatusCode::CREATED,
                build_created_body_with_js_title(&build, &units).into_bytes(),
            ),
            None => json_response(
                StatusCode::CREATED,
                &json!({"build": build_created_json(&build)}),
            ),
        },
        Err(error) => store_failed(error),
    }
}

async fn get_build(
    State(inner): State<Arc<Inner>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Err(response) = drain_body(&headers, body).await {
        return response;
    }
    let id = match validated_id(&id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(user) = session_user(&headers) else {
        return not_authenticated();
    };
    match inner.store.find_build(&user, &id).await {
        Ok(Some(build)) => {
            json_response(StatusCode::OK, &json!({"build": build_stored_json(&build)}))
        }
        Ok(None) => build_not_found(),
        Err(error) => store_failed(error),
    }
}

async fn delete_build(
    State(inner): State<Arc<Inner>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Err(response) = drain_body(&headers, body).await {
        return response;
    }
    let id = match validated_id(&id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(user) = session_user(&headers) else {
        return not_authenticated();
    };
    match inner.store.delete_build(&user, &id).await {
        // RC3 answers with the deleted document's `_id` — canonical
        // lowercase hex even when the request id was uppercase.
        Ok(Some(deleted)) => json_response(
            StatusCode::OK,
            &json!({"message": "Deleted", "buildId": deleted.id}),
        ),
        Ok(None) => build_not_found(),
        Err(error) => store_failed(error),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::Router;

    #[test]
    #[should_panic(expected = "has no handler")]
    fn route_without_handler_arm_fails_loudly() {
        let router: Router<Arc<super::Inner>> = Router::new();
        let _ = super::mount(router, "GET", "/nope");
    }
}
