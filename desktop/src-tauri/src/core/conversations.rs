// Conversation records for the Rust chat service (RC3
// `backend/services/chat/models/Conversation.js`): the `userId`/`title`
// schema, Mongoose's created-document JSON order, the stored order
// documents read back with, the BSON document Mongoose writes, and the
// retitle rule `addMessage` applies. See `messages.rs` for the shared
// document helpers and `chat.rs` for the store and handlers.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bson::oid::ObjectId;
use bson::{Bson, DateTime, Document, doc};
use serde_json::{Map, Value};

use super::http::{js_slice, utf16_len};
use super::sessions::iso_millis;

/// One `conversations` document.
#[derive(Clone, Debug, PartialEq)]
pub struct ConversationRecord {
    pub id: String,
    pub user_id: String,
    pub title: String,
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
    pub version: i64,
}

/// The JSON of a just-created document, as `res.json({conversation})`
/// serializes a Mongoose document: schema fields in definition order,
/// then `_id`, timestamps (ISO milliseconds), `__v`.
pub fn conversation_created_json(conv: &ConversationRecord) -> Value {
    let mut map = Map::new();
    map.insert("userId".into(), Value::String(conv.user_id.clone()));
    map.insert("title".into(), Value::String(conv.title.clone()));
    map.insert("_id".into(), Value::String(conv.id.clone()));
    map.insert(
        "createdAt".into(),
        Value::String(iso_millis(conv.created_at)),
    );
    map.insert(
        "updatedAt".into(),
        Value::String(iso_millis(conv.updated_at)),
    );
    map.insert("__v".into(), Value::Number(conv.version.into()));
    Value::Object(map)
}

/// The JSON of a document read back from MongoDB: the stored order
/// Mongoose writes — `_id` first, then the schema fields, timestamps,
/// `__v` (recorded bodies 036/217 and their effects).
pub fn conversation_stored_json(conv: &ConversationRecord) -> Value {
    let mut map = Map::new();
    map.insert("_id".into(), Value::String(conv.id.clone()));
    map.insert("userId".into(), Value::String(conv.user_id.clone()));
    map.insert("title".into(), Value::String(conv.title.clone()));
    map.insert(
        "createdAt".into(),
        Value::String(iso_millis(conv.created_at)),
    );
    map.insert(
        "updatedAt".into(),
        Value::String(iso_millis(conv.updated_at)),
    );
    map.insert("__v".into(), Value::Number(conv.version.into()));
    Value::Object(map)
}

/// Parse a validated 24-hex id. `ObjectId` parsing is case-insensitive,
/// as the schema's `/i` flag is; anything else is `None`.
pub fn parse_object_id(text: &str) -> Option<ObjectId> {
    ObjectId::parse_str(text).ok()
}

/// The title after `addMessage`'s touch: the conversation is retitled
/// to `content.slice(0, 50)` only while it is still the default
/// "New chat", the content is under 50 UTF-16 units, and the role is
/// user. Lengths count UTF-16 units, as JavaScript strings do.
///
/// The `< 50` guard means the slice is always the whole content here,
/// so it can never cut an emoji in half on this route (the 60-unit
/// prompt slice on the build route, Task 6, can). `js_slice` converts a
/// cut pair to U+FFFD, which is exactly the bytes the Node BSON driver
/// writes for a lone surrogate — verified against the installed `bson`
/// package: `BSON.serialize` stores the trailing high surrogate of
/// `"😀".slice(0, 1)` as `ef bf bd`, while `JSON.stringify` of the
/// in-memory string is the `\ud83d` escape. Rust `String`s hold the
/// stored form, so titles written and read back here match Node's
/// stored bytes and read-back echo.
pub fn retitled_title(current: &str, content: &str, role: &str) -> String {
    if current == "New chat" && utf16_len(content) < 50 && role == "user" {
        js_slice(content, 50)
    } else {
        current.to_string()
    }
}

// ---- shared BSON mapping helpers (also used by messages.rs) -------------------

pub(crate) fn millis_of(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn bson_datetime(time: SystemTime) -> DateTime {
    DateTime::from_millis(millis_of(time))
}

pub(crate) fn doc_text(doc: &Document, key: &str) -> String {
    match doc.get(key) {
        Some(Bson::String(s)) => s.clone(),
        Some(Bson::ObjectId(id)) => id.to_hex(),
        _ => String::new(),
    }
}

pub(crate) fn doc_time(doc: &Document, key: &str) -> SystemTime {
    match doc.get(key) {
        Some(Bson::DateTime(dt)) => {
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

pub(crate) fn doc_version(doc: &Document) -> i64 {
    match doc.get("__v") {
        Some(Bson::Int32(v)) => i64::from(*v),
        Some(Bson::Int64(v)) => *v,
        _ => 0,
    }
}

/// The BSON document Mongoose stores for a conversation, in stored
/// order: `_id`, schema fields, timestamps, `__v` (Int32 0 on create).
pub fn conversation_document(conv: &ConversationRecord) -> Document {
    let oid = parse_object_id(&conv.id).unwrap_or_default();
    doc! {
        "_id": oid,
        "userId": conv.user_id.clone(),
        "title": conv.title.clone(),
        "createdAt": bson_datetime(conv.created_at),
        "updatedAt": bson_datetime(conv.updated_at),
        "__v": i32::try_from(conv.version).unwrap_or(0),
    }
}

pub fn record_from_conversation_document(doc: &Document) -> ConversationRecord {
    ConversationRecord {
        id: doc_text(doc, "_id"),
        user_id: doc_text(doc, "userId"),
        title: doc_text(doc, "title"),
        created_at: doc_time(doc, "createdAt"),
        updated_at: doc_time(doc, "updatedAt"),
        version: doc_version(doc),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ConversationRecord {
        ConversationRecord {
            id: "0123456789abcdef01234567".into(),
            user_id: "record-a".into(),
            title: "New chat".into(),
            created_at: at_millis(1_700_000_000_123),
            updated_at: at_millis(1_700_000_001_456),
            version: 0,
        }
    }

    fn at_millis(millis: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(millis)
    }

    #[test]
    fn created_and_stored_json_orders_match_the_recordings() {
        let conv = sample();
        assert_eq!(
            serde_json::to_string(&conversation_created_json(&conv)).unwrap(),
            r#"{"userId":"record-a","title":"New chat","_id":"0123456789abcdef01234567","createdAt":"2023-11-14T22:13:20.123Z","updatedAt":"2023-11-14T22:13:21.456Z","__v":0}"#
        );
        assert_eq!(
            serde_json::to_string(&conversation_stored_json(&conv)).unwrap(),
            r#"{"_id":"0123456789abcdef01234567","userId":"record-a","title":"New chat","createdAt":"2023-11-14T22:13:20.123Z","updatedAt":"2023-11-14T22:13:21.456Z","__v":0}"#
        );
    }

    #[test]
    fn document_round_trips_in_stored_order() {
        let conv = sample();
        let document = conversation_document(&conv);
        let keys: Vec<&str> = document.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec!["_id", "userId", "title", "createdAt", "updatedAt", "__v"]
        );
        assert!(matches!(document.get("_id"), Some(Bson::ObjectId(_))));
        assert_eq!(document.get("__v"), Some(&Bson::Int32(0)));
        assert_eq!(record_from_conversation_document(&document), conv);

        // A document as another writer stored it (same fields) reads back
        // to the same record regardless of key order in the source.
        let foreign = doc! {
            "__v": 0i32,
            "updatedAt": bson_datetime(conv.updated_at),
            "_id": parse_object_id(&conv.id).unwrap(),
            "title": "New chat",
            "createdAt": bson_datetime(conv.created_at),
            "userId": "record-a",
        };
        assert_eq!(record_from_conversation_document(&foreign), conv);
    }

    #[test]
    fn object_id_parsing_accepts_hex_in_any_case_only() {
        assert!(parse_object_id("0123456789abcdef01234567").is_some());
        assert!(parse_object_id("ABCDEF0123456789ABCDEF01").is_some());
        assert_eq!(
            parse_object_id("ABCDEF0123456789abcdef01").unwrap(),
            parse_object_id("abcdef0123456789ABCDEF01").unwrap()
        );
        for bad in [
            "",
            "abc",
            "gggggggggggggggggggggggg",
            "0123456789abcdef0123456",
        ] {
            assert!(parse_object_id(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn retitle_rule_table() {
        // Under 50 units + default title + user: retitles to the content.
        assert_eq!(retitled_title("New chat", "hello", "user"), "hello");
        assert_eq!(retitled_title("New chat", "hello", "assistant"), "New chat");
        assert_eq!(retitled_title("Other", "hello", "user"), "Other");
        assert_eq!(retitled_title("New chats", "hello", "user"), "New chats");

        // Exactly 50 units (ASCII or emoji) is not < 50.
        assert_eq!(
            retitled_title("New chat", &"x".repeat(50), "user"),
            "New chat"
        );
        assert_eq!(
            retitled_title("New chat", &"😀".repeat(25), "user"),
            "New chat"
        );

        // 49 units with emoji at the end retitles to the whole content;
        // the < 50 guard means slice(0, 50) never actually cuts here.
        let content49 = format!("{}x", "😀".repeat(24));
        assert_eq!(utf16_len(&content49), 49);
        assert_eq!(retitled_title("New chat", &content49, "user"), content49);
    }
}
