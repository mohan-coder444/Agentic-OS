// Message records for the Rust chat service (RC3
// `backend/services/chat/models/Message.js`): the
// `conversationId`/`role`/`content`/`artifacts` schema (artifact and
// file sub-documents have no `_id`), Mongoose's created- and
// stored-order JSON, the BSON documents it writes, and the array
// default that gives an artifact stored without `files` a `files: []`.

use std::time::SystemTime;

use bson::oid::ObjectId;
use bson::{Bson, Document, doc};
use serde_json::{Map, Number, Value};

use super::conversations::{bson_datetime, doc_text, doc_time, doc_version, parse_object_id};
use super::sessions::iso_millis;

/// One file inside an artifact: `{name, content}`, no `_id`.
#[derive(Clone, Debug, PartialEq)]
pub struct FileRecord {
    pub name: String,
    pub content: String,
}

/// One artifact: optional `id` and `type`, and `files` — which Mongoose
/// defaults to `[]` when the stored artifact carried none.
#[derive(Clone, Debug, PartialEq)]
pub struct ArtifactRecord {
    pub id: Option<Number>,
    pub artifact_type: Option<String>,
    pub files: Vec<FileRecord>,
}

/// One `messages` document.
#[derive(Clone, Debug, PartialEq)]
pub struct MessageRecord {
    pub id: String,
    pub conversation_id: String,
    pub role: String,
    pub content: String,
    pub artifacts: Vec<ArtifactRecord>,
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
    pub version: i64,
}

pub fn file_json(file: &FileRecord) -> Value {
    serde_json::json!({"name": file.name, "content": file.content})
}

/// The artifact JSON: `id` and `type` only when present, `files`
/// always (the Mongoose array default), never an `_id`.
pub fn artifact_json(artifact: &ArtifactRecord) -> Value {
    let mut map = Map::new();
    if let Some(id) = &artifact.id {
        map.insert("id".into(), Value::Number(id.clone()));
    }
    if let Some(kind) = &artifact.artifact_type {
        map.insert("type".into(), Value::String(kind.clone()));
    }
    map.insert(
        "files".into(),
        Value::Array(artifact.files.iter().map(file_json).collect()),
    );
    Value::Object(map)
}

fn artifacts_json(artifacts: &[ArtifactRecord]) -> Value {
    Value::Array(artifacts.iter().map(artifact_json).collect())
}

/// The JSON of a just-created message: schema fields in definition
/// order, then `_id`, timestamps, `__v`.
pub fn message_created_json(msg: &MessageRecord) -> Value {
    let mut map = Map::new();
    map.insert(
        "conversationId".into(),
        Value::String(msg.conversation_id.clone()),
    );
    map.insert("role".into(), Value::String(msg.role.clone()));
    map.insert("content".into(), Value::String(msg.content.clone()));
    map.insert("artifacts".into(), artifacts_json(&msg.artifacts));
    map.insert("_id".into(), Value::String(msg.id.clone()));
    map.insert(
        "createdAt".into(),
        Value::String(iso_millis(msg.created_at)),
    );
    map.insert(
        "updatedAt".into(),
        Value::String(iso_millis(msg.updated_at)),
    );
    map.insert("__v".into(), Value::Number(msg.version.into()));
    Value::Object(map)
}

/// The JSON of a message read back from MongoDB, in stored order:
/// `_id` first, then the schema fields, timestamps, `__v`.
pub fn message_stored_json(msg: &MessageRecord) -> Value {
    let mut map = Map::new();
    map.insert("_id".into(), Value::String(msg.id.clone()));
    map.insert(
        "conversationId".into(),
        Value::String(msg.conversation_id.clone()),
    );
    map.insert("role".into(), Value::String(msg.role.clone()));
    map.insert("content".into(), Value::String(msg.content.clone()));
    map.insert("artifacts".into(), artifacts_json(&msg.artifacts));
    map.insert(
        "createdAt".into(),
        Value::String(iso_millis(msg.created_at)),
    );
    map.insert(
        "updatedAt".into(),
        Value::String(iso_millis(msg.updated_at)),
    );
    map.insert("__v".into(), Value::Number(msg.version.into()));
    Value::Object(map)
}

/// One validated artifact value → record. A missing `files` becomes
/// `[]`, the Mongoose array default the brief pins.
pub fn artifact_from_value(value: &Value) -> ArtifactRecord {
    let object = value.as_object();
    let id = object
        .and_then(|map| map.get("id"))
        .and_then(Value::as_number)
        .cloned();
    let artifact_type = object
        .and_then(|map| map.get("type"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let files = object
        .and_then(|map| map.get("files"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| FileRecord {
                    name: item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    content: item
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    ArtifactRecord {
        id,
        artifact_type,
        files,
    }
}

/// The validated `artifacts` array (or `[]` when absent) → records.
pub fn artifacts_from_value(value: Option<&Value>) -> Vec<ArtifactRecord> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().map(artifact_from_value).collect())
        .unwrap_or_default()
}

/// A JSON number as the Node BSON driver writes it: Int32 when the
/// value is an integer in Int32 range, otherwise Double (verified
/// against the installed `bson` package: 1 → Int32, 2147483648 and
/// `Date.now()`-sized ids → Double).
fn number_to_bson(number: &Number) -> Bson {
    if let Some(int) = number.as_i64() {
        if let Ok(int32) = i32::try_from(int) {
            return Bson::Int32(int32);
        }
    }
    Bson::Double(number.as_f64().unwrap_or(0.0))
}

fn bson_to_number(value: &Bson) -> Option<Number> {
    match value {
        Bson::Int32(v) => Some(Number::from(i64::from(*v))),
        Bson::Int64(v) => Some(Number::from(*v)),
        Bson::Double(v) => Number::from_f64(*v),
        _ => None,
    }
}

fn artifact_document(artifact: &ArtifactRecord) -> Document {
    let mut document = Document::new();
    if let Some(id) = &artifact.id {
        document.insert("id", number_to_bson(id));
    }
    if let Some(kind) = &artifact.artifact_type {
        document.insert("type", kind.clone());
    }
    document.insert(
        "files",
        Bson::Array(
            artifact
                .files
                .iter()
                .map(|file| {
                    Bson::Document(
                        doc! {"name": file.name.clone(), "content": file.content.clone()},
                    )
                })
                .collect(),
        ),
    );
    document
}

fn artifact_from_document(document: &Document) -> ArtifactRecord {
    let id = document.get("id").and_then(bson_to_number);
    let artifact_type = match document.get("type") {
        Some(Bson::String(s)) => Some(s.clone()),
        _ => None,
    };
    // An artifact stored without files reads back with the default [].
    let files = match document.get("files") {
        Some(Bson::Array(items)) => items
            .iter()
            .filter_map(Bson::as_document)
            .map(|file| FileRecord {
                name: doc_text(file, "name"),
                content: doc_text(file, "content"),
            })
            .collect(),
        _ => Vec::new(),
    };
    ArtifactRecord {
        id,
        artifact_type,
        files,
    }
}

/// The BSON document Mongoose stores for a message, in stored order:
/// `_id`, schema fields, timestamps, `__v` (Int32 0 on create).
pub fn message_document(msg: &MessageRecord) -> Document {
    let oid = parse_object_id(&msg.id).unwrap_or_default();
    let conversation_id = parse_object_id(&msg.conversation_id).unwrap_or_default();
    doc! {
        "_id": oid,
        "conversationId": conversation_id,
        "role": msg.role.clone(),
        "content": msg.content.clone(),
        "artifacts": Bson::Array(
            msg.artifacts
                .iter()
                .map(|artifact| Bson::Document(artifact_document(artifact)))
                .collect(),
        ),
        "createdAt": bson_datetime(msg.created_at),
        "updatedAt": bson_datetime(msg.updated_at),
        "__v": i32::try_from(msg.version).unwrap_or(0),
    }
}

pub fn record_from_message_document(doc: &Document) -> MessageRecord {
    let artifacts = match doc.get("artifacts") {
        Some(Bson::Array(items)) => items
            .iter()
            .filter_map(Bson::as_document)
            .map(artifact_from_document)
            .collect(),
        _ => Vec::new(),
    };
    MessageRecord {
        id: doc_text(doc, "_id"),
        conversation_id: doc_text(doc, "conversationId"),
        role: doc_text(doc, "role"),
        content: doc_text(doc, "content"),
        artifacts,
        created_at: doc_time(doc, "createdAt"),
        updated_at: doc_time(doc, "updatedAt"),
        version: doc_version(doc),
    }
}

/// The stored document for a freshly stamped message (its own
/// timestamps, `__v: 0`); shared by the Mongo store's insert path.
pub fn new_message(
    conversation_id: &str,
    role: &str,
    content: &str,
    artifacts: Vec<ArtifactRecord>,
) -> MessageRecord {
    let now = SystemTime::now();
    MessageRecord {
        id: ObjectId::new().to_hex(),
        conversation_id: conversation_id.to_string(),
        role: role.to_string(),
        content: content.to_string(),
        artifacts,
        created_at: now,
        updated_at: now,
        version: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn at_millis(millis: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(millis)
    }

    fn sample() -> MessageRecord {
        MessageRecord {
            id: "0123456789abcdef01234568".into(),
            conversation_id: "0123456789abcdef01234567".into(),
            role: "assistant".into(),
            content: "hi".into(),
            artifacts: vec![ArtifactRecord {
                id: Some(Number::from(1)),
                artifact_type: Some("project".into()),
                files: vec![FileRecord {
                    name: "index.html".into(),
                    content: "<p>x</p>".into(),
                }],
            }],
            created_at: at_millis(1_700_000_000_123),
            updated_at: at_millis(1_700_000_001_456),
            version: 0,
        }
    }

    /// Task 1's ruling, pinned: an artifact stored without `files`
    /// gets `files: []`.
    #[test]
    fn artifact_stored_without_files_gets_an_empty_files_array() {
        let artifact = artifact_from_value(&serde_json::json!({"id": 1, "type": "project"}));
        assert!(artifact.files.is_empty());
        assert_eq!(
            serde_json::to_string(&artifact_json(&artifact)).unwrap(),
            r#"{"id":1,"type":"project","files":[]}"#
        );
        let document = artifact_document(&artifact);
        assert_eq!(document.get("files"), Some(&Bson::Array(vec![])));
        assert!(document.get("_id").is_none());

        // And a stored sub-document with no files key reads back the same.
        let stored = doc! {"type": "project"};
        let read = artifact_from_document(&stored);
        assert!(read.files.is_empty());
        assert_eq!(read.artifact_type.as_deref(), Some("project"));
        assert!(read.id.is_none());
    }

    #[test]
    fn created_and_stored_message_orders() {
        let msg = sample();
        assert_eq!(
            serde_json::to_string(&message_created_json(&msg)).unwrap(),
            r#"{"conversationId":"0123456789abcdef01234567","role":"assistant","content":"hi","artifacts":[{"id":1,"type":"project","files":[{"name":"index.html","content":"<p>x</p>"}]}],"_id":"0123456789abcdef01234568","createdAt":"2023-11-14T22:13:20.123Z","updatedAt":"2023-11-14T22:13:21.456Z","__v":0}"#
        );
        assert_eq!(
            serde_json::to_string(&message_stored_json(&msg)).unwrap(),
            r#"{"_id":"0123456789abcdef01234568","conversationId":"0123456789abcdef01234567","role":"assistant","content":"hi","artifacts":[{"id":1,"type":"project","files":[{"name":"index.html","content":"<p>x</p>"}]}],"createdAt":"2023-11-14T22:13:20.123Z","updatedAt":"2023-11-14T22:13:21.456Z","__v":0}"#
        );
    }

    #[test]
    fn document_round_trips_and_number_encoding_matches_node_bson() {
        let msg = sample();
        let document = message_document(&msg);
        let keys: Vec<&str> = document.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "_id",
                "conversationId",
                "role",
                "content",
                "artifacts",
                "createdAt",
                "updatedAt",
                "__v"
            ]
        );
        assert!(matches!(
            document.get("conversationId"),
            Some(Bson::ObjectId(_))
        ));
        assert_eq!(record_from_message_document(&document), msg);

        // Node's bson writes small integers as Int32 and everything
        // else (2147483648, 1.5, Date.now()-sized ids) as Double.
        assert_eq!(number_to_bson(&Number::from(1)), Bson::Int32(1));
        assert_eq!(
            number_to_bson(&Number::from(2_147_483_648i64)),
            Bson::Double(2_147_483_648.0)
        );
        let frac = Number::from_f64(1.5).unwrap();
        assert_eq!(number_to_bson(&frac), Bson::Double(1.5));
        assert_eq!(bson_to_number(&Bson::Int32(7)), Some(Number::from(7)));
        assert_eq!(bson_to_number(&Bson::Int64(7)), Some(Number::from(7)));
        assert_eq!(bson_to_number(&Bson::Double(1.5)), Number::from_f64(1.5));
    }

    #[test]
    fn artifacts_from_value_defaults_absent_to_empty() {
        assert!(artifacts_from_value(None).is_empty());
        assert!(artifacts_from_value(Some(&serde_json::json!([]))).is_empty());
        let artifacts = artifacts_from_value(Some(&serde_json::json!([{}])));
        assert_eq!(artifacts.len(), 1);
        assert_eq!(
            serde_json::to_string(&artifact_json(&artifacts[0])).unwrap(),
            r#"{"files":[]}"#
        );
    }
}
