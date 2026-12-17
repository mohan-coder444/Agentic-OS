// Build-session records for the Rust chat service (RC3
// `backend/services/chat/models/BuildSession.js`): the
// `userId`/`title`/`prompt`/`modelUsed`/`files` schema (file
// sub-documents have no `_id`), Mongoose's created, stored and
// list (no `files`) JSON orders, the BSON documents it writes, and
// the controller's defaults (`title || prompt.slice(0, 60)`,
// `modelUsed || "auto"`, `files || []`).

use std::time::SystemTime;

use bson::oid::ObjectId;
use bson::{Bson, Document, doc};
use serde_json::{Map, Value};

use super::conversations::{bson_datetime, doc_text, doc_time, doc_version, parse_object_id};
use super::http::{js_json_string, js_slice, js_slice_units};
use super::messages::{FileRecord, file_json};
use super::sessions::iso_millis;

/// One `buildsessions` document. `title` is the stored form: when it
/// was derived by slicing the prompt it may hold U+FFFD where the
/// slice cut a surrogate pair (see `resolve_title`).
#[derive(Clone, Debug, PartialEq)]
pub struct BuildRecord {
    pub id: String,
    pub user_id: String,
    pub title: String,
    pub prompt: String,
    pub model_used: String,
    pub files: Vec<FileRecord>,
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
    pub version: i64,
}

fn files_json(files: &[FileRecord]) -> Value {
    Value::Array(files.iter().map(file_json).collect())
}

/// The JSON of a just-created build, as `res.json({build})`
/// serializes a Mongoose document: schema fields in definition
/// order, then `_id`, timestamps (ISO milliseconds), `__v`.
/// Recorded bodies 052/211/214 pin this order.
pub fn build_created_json(build: &BuildRecord) -> Value {
    let mut map = Map::new();
    map.insert("userId".into(), Value::String(build.user_id.clone()));
    map.insert("title".into(), Value::String(build.title.clone()));
    map.insert("prompt".into(), Value::String(build.prompt.clone()));
    map.insert("modelUsed".into(), Value::String(build.model_used.clone()));
    map.insert("files".into(), files_json(&build.files));
    map.insert("_id".into(), Value::String(build.id.clone()));
    map.insert(
        "createdAt".into(),
        Value::String(iso_millis(build.created_at)),
    );
    map.insert(
        "updatedAt".into(),
        Value::String(iso_millis(build.updated_at)),
    );
    map.insert("__v".into(), Value::Number(build.version.into()));
    Value::Object(map)
}

/// The JSON of a build read back from MongoDB: the stored order
/// Mongoose writes — `_id` first, then the schema fields, timestamps,
/// `__v` (recorded body 054).
pub fn build_stored_json(build: &BuildRecord) -> Value {
    let mut map = Map::new();
    map.insert("_id".into(), Value::String(build.id.clone()));
    map.insert("userId".into(), Value::String(build.user_id.clone()));
    map.insert("title".into(), Value::String(build.title.clone()));
    map.insert("prompt".into(), Value::String(build.prompt.clone()));
    map.insert("modelUsed".into(), Value::String(build.model_used.clone()));
    map.insert("files".into(), files_json(&build.files));
    map.insert(
        "createdAt".into(),
        Value::String(iso_millis(build.created_at)),
    );
    map.insert(
        "updatedAt".into(),
        Value::String(iso_millis(build.updated_at)),
    );
    map.insert("__v".into(), Value::Number(build.version.into()));
    Value::Object(map)
}

/// The list JSON: `select("-files")` drops the key entirely
/// (recorded body 053).
pub fn build_list_json(build: &BuildRecord) -> Value {
    let mut map = Map::new();
    map.insert("_id".into(), Value::String(build.id.clone()));
    map.insert("userId".into(), Value::String(build.user_id.clone()));
    map.insert("title".into(), Value::String(build.title.clone()));
    map.insert("prompt".into(), Value::String(build.prompt.clone()));
    map.insert("modelUsed".into(), Value::String(build.model_used.clone()));
    map.insert(
        "createdAt".into(),
        Value::String(iso_millis(build.created_at)),
    );
    map.insert(
        "updatedAt".into(),
        Value::String(iso_millis(build.updated_at)),
    );
    map.insert("__v".into(), Value::Number(build.version.into()));
    Value::Object(map)
}

/// `modelUsed || "auto"`: an absent or empty value takes the default.
pub fn resolve_model_used(explicit: Option<&str>) -> &str {
    explicit.filter(|model| !model.is_empty()).unwrap_or("auto")
}

/// `title || prompt.slice(0, 60)`, split into its two forms. Returns
/// the stored title and, when the title was derived, the UTF-16
/// units the in-memory JavaScript string holds. A slice that cuts a
/// surrogate pair: MongoDB (and so the stored title here) keeps
/// U+FFFD, while `JSON.stringify` of the create response writes the
/// lone surrogate as `\ud83d` — see
/// `build_created_body_with_js_title`.
pub fn resolve_title(prompt: &str, explicit: Option<&str>) -> (String, Option<Vec<u16>>) {
    match explicit.filter(|title| !title.is_empty()) {
        Some(title) => (title.to_string(), None),
        None => (js_slice(prompt, 60), Some(js_slice_units(prompt, 60))),
    }
}

/// One validated file value → record. Only `name` and `content`
/// survive, as the schema allows; the file sub-document has no `_id`.
pub fn file_from_value(value: &Value) -> FileRecord {
    FileRecord {
        name: value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        content: value
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    }
}

/// The validated `files` array (or `[]` when absent) → records.
pub fn files_from_value(value: Option<&Value>) -> Vec<FileRecord> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().map(file_from_value).collect())
        .unwrap_or_default()
}

fn fragment(value: &Value) -> String {
    serde_json::to_string(value).expect("json value serializes")
}

/// The create response body `{"build":{...}}` with the title written
/// the way `JSON.stringify` writes the in-memory string: a lone
/// surrogate from the 60-unit slice appears as `\udxxx`. Every other
/// field goes through the normal serializer, in created order.
pub fn build_created_body_with_js_title(build: &BuildRecord, title_units: &[u16]) -> String {
    format!(
        "{{\"build\":{{\"userId\":{},\"title\":{},\"prompt\":{},\"modelUsed\":{},\"files\":{},\"_id\":{},\"createdAt\":{},\"updatedAt\":{},\"__v\":{}}}}}",
        fragment(&Value::String(build.user_id.clone())),
        js_json_string(title_units),
        fragment(&Value::String(build.prompt.clone())),
        fragment(&Value::String(build.model_used.clone())),
        fragment(&files_json(&build.files)),
        fragment(&Value::String(build.id.clone())),
        fragment(&Value::String(iso_millis(build.created_at))),
        fragment(&Value::String(iso_millis(build.updated_at))),
        build.version,
    )
}

fn file_document(file: &FileRecord) -> Document {
    doc! {"name": file.name.clone(), "content": file.content.clone()}
}

/// The BSON document Mongoose stores for a build, in stored order:
/// `_id`, schema fields, timestamps, `__v` (Int32 0 on create).
pub fn build_document(build: &BuildRecord) -> Document {
    let oid = parse_object_id(&build.id)
        .expect("build id must be a 24-hex ObjectId; new_build always sets one");
    doc! {
        "_id": oid,
        "userId": build.user_id.clone(),
        "title": build.title.clone(),
        "prompt": build.prompt.clone(),
        "modelUsed": build.model_used.clone(),
        "files": Bson::Array(
            build.files.iter().map(|f| Bson::Document(file_document(f))).collect(),
        ),
        "createdAt": bson_datetime(build.created_at),
        "updatedAt": bson_datetime(build.updated_at),
        "__v": i32::try_from(build.version).unwrap_or(0),
    }
}

pub fn record_from_build_document(doc: &Document) -> BuildRecord {
    // A list query projects `files` out, so the key may be absent.
    let files = match doc.get("files") {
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
    BuildRecord {
        id: doc_text(doc, "_id"),
        user_id: doc_text(doc, "userId"),
        title: doc_text(doc, "title"),
        prompt: doc_text(doc, "prompt"),
        model_used: doc_text(doc, "modelUsed"),
        files,
        created_at: doc_time(doc, "createdAt"),
        updated_at: doc_time(doc, "updatedAt"),
        version: doc_version(doc),
    }
}

/// The stored document for a freshly stamped build (its own
/// timestamps, `__v: 0`); shared by both stores' insert paths.
pub fn new_build(
    user_id: &str,
    prompt: &str,
    files: Vec<FileRecord>,
    model_used: &str,
    title: &str,
) -> BuildRecord {
    let now = SystemTime::now();
    BuildRecord {
        id: ObjectId::new().to_hex(),
        user_id: user_id.to_string(),
        title: title.to_string(),
        prompt: prompt.to_string(),
        model_used: model_used.to_string(),
        files,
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

    fn sample() -> BuildRecord {
        BuildRecord {
            id: "0123456789abcdef01234567".into(),
            user_id: "record-a".into(),
            title: "stage0 build".into(),
            prompt: "stage0 build".into(),
            model_used: "auto".into(),
            files: vec![FileRecord {
                name: "index.html".into(),
                content: "<p>stage0</p>".into(),
            }],
            created_at: at_millis(1_700_000_000_123),
            updated_at: at_millis(1_700_000_001_456),
            version: 0,
        }
    }

    #[test]
    fn created_stored_and_list_json_orders_match_the_recordings() {
        let build = sample();
        assert_eq!(
            serde_json::to_string(&build_created_json(&build)).unwrap(),
            r#"{"userId":"record-a","title":"stage0 build","prompt":"stage0 build","modelUsed":"auto","files":[{"name":"index.html","content":"<p>stage0</p>"}],"_id":"0123456789abcdef01234567","createdAt":"2023-11-14T22:13:20.123Z","updatedAt":"2023-11-14T22:13:21.456Z","__v":0}"#
        );
        assert_eq!(
            serde_json::to_string(&build_stored_json(&build)).unwrap(),
            r#"{"_id":"0123456789abcdef01234567","userId":"record-a","title":"stage0 build","prompt":"stage0 build","modelUsed":"auto","files":[{"name":"index.html","content":"<p>stage0</p>"}],"createdAt":"2023-11-14T22:13:20.123Z","updatedAt":"2023-11-14T22:13:21.456Z","__v":0}"#
        );
        // 053: the list form drops `files` entirely.
        assert_eq!(
            serde_json::to_string(&build_list_json(&build)).unwrap(),
            r#"{"_id":"0123456789abcdef01234567","userId":"record-a","title":"stage0 build","prompt":"stage0 build","modelUsed":"auto","createdAt":"2023-11-14T22:13:20.123Z","updatedAt":"2023-11-14T22:13:21.456Z","__v":0}"#
        );
    }

    #[test]
    fn document_round_trips_in_stored_order_without_file_ids() {
        let build = sample();
        let document = build_document(&build);
        let keys: Vec<&str> = document.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "_id",
                "userId",
                "title",
                "prompt",
                "modelUsed",
                "files",
                "createdAt",
                "updatedAt",
                "__v"
            ]
        );
        assert!(matches!(document.get("_id"), Some(Bson::ObjectId(_))));
        assert_eq!(document.get("__v"), Some(&Bson::Int32(0)));
        let files = document.get_array("files").unwrap();
        let file = files[0].as_document().unwrap();
        assert_eq!(file.keys().collect::<Vec<_>>(), vec!["name", "content"]);
        assert!(file.get("_id").is_none());
        assert_eq!(record_from_build_document(&document), build);

        // A projected list document (no `files`) reads back with none.
        let mut projected = document.clone();
        projected.remove("files");
        let listed = record_from_build_document(&projected);
        assert!(listed.files.is_empty());
        assert_eq!(listed.title, build.title);
    }

    #[test]
    fn title_and_model_defaults_match_the_controller() {
        // Explicit values win, including an emoji title left unsliced.
        let (title, units) = resolve_title("a prompt", Some("Explicit"));
        assert_eq!(title, "Explicit");
        assert!(units.is_none());
        let (title, units) = resolve_title("p", Some("explicit 😀 title"));
        assert_eq!(title, "explicit 😀 title");
        assert!(units.is_none());

        // Absent or empty derives prompt.slice(0, 60) in UTF-16 units
        // (recorded 214).
        let prompt = "stage3 build me a landing page with a hero, cards and a footer section";
        for explicit in [None, Some("")] {
            let (title, units) = resolve_title(prompt, explicit);
            assert_eq!(
                title,
                "stage3 build me a landing page with a hero, cards and a foot"
            );
            assert_eq!(units.unwrap().len(), 60);
        }
        // A short prompt derives whole.
        let (title, _) = resolve_title("short", None);
        assert_eq!(title, "short");

        assert_eq!(resolve_model_used(None), "auto");
        assert_eq!(resolve_model_used(Some("")), "auto");
        assert_eq!(resolve_model_used(Some("claude-x")), "claude-x");
    }

    #[test]
    fn title_cut_mid_emoji_stores_fffd_but_echoes_the_lone_surrogate() {
        // 59 ASCII units + one emoji: unit 60 is the high surrogate.
        let prompt = format!("{}😀tail", "a".repeat(59));
        let (stored, units) = resolve_title(&prompt, None);
        let units = units.unwrap();
        assert_eq!(units.len(), 60);
        assert_eq!(units[59], 0xD83D);
        // Stored (MongoDB) form: U+FFFD in place of the cut pair.
        assert_eq!(stored, format!("{}\u{FFFD}", "a".repeat(59)));

        // The create response echoes the in-memory JS string.
        let mut build = sample();
        build.title = stored;
        build.prompt = prompt;
        let body = build_created_body_with_js_title(&build, &units);
        assert!(
            body.contains(&format!("\"title\":\"{}\\ud83d\"", "a".repeat(59))),
            "{body}"
        );
        assert!(!body.contains('\u{FFFD}'), "{body}");
        // The normal created JSON carries the stored form instead.
        let normal = serde_json::to_string(&build_created_json(&build)).unwrap();
        assert!(normal.contains('\u{FFFD}'), "{normal}");
    }

    #[test]
    #[should_panic(expected = "build id")]
    fn document_refuses_a_build_id_that_is_not_an_object_id() {
        let mut build = sample();
        build.id = "not-an-object-id".into();
        build_document(&build);
    }

    #[test]
    fn files_from_value_keeps_only_name_and_content() {
        assert!(files_from_value(None).is_empty());
        assert!(files_from_value(Some(&serde_json::json!([]))).is_empty());
        let files = files_from_value(Some(&serde_json::json!([
            {"name": "a.html", "content": "x", "_id": "drop me", "extra": 1}
        ])));
        assert_eq!(
            files,
            vec![FileRecord {
                name: "a.html".into(),
                content: "x".into(),
            }]
        );
        assert_eq!(
            serde_json::to_string(&files_json(&files)).unwrap(),
            r#"[{"name":"a.html","content":"x"}]"#
        );
    }
}
