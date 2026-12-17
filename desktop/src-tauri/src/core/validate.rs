// Request validation for the Rust auth and chat services. Each schema is a
// plain rule function that reproduces RC3's Zod 4 schema (`schemas.js`):
// the same fields in the same order, unknown keys stripped, and the same
// issue text the oracle fixtures record. Length limits count Unicode code
// points, as Zod does.

use serde_json::{Map, Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub path: String,
    pub message: String,
}

pub type Parsed = Result<Value, Vec<Issue>>;

const MAX_TITLE: usize = 200;
const MAX_PROMPT: usize = 20_000;
const MAX_CONTENT: usize = 1_000_000;
const MAX_FILES: usize = 50;
const MAX_FILE_NAME: usize = 200;
const MAX_ARTIFACTS: usize = 10;
const MAX_ARTIFACT_TYPE: usize = 50;
const MAX_ID_TOKEN: usize = 8_192;
const OBJECT_ID_MESSAGE: &str = "must be a 24-character hex id";

fn received(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn type_error(expected: &str, value: Option<&Value>, path: &str, issues: &mut Vec<Issue>) {
    issues.push(Issue {
        path: path.to_string(),
        message: format!(
            "Invalid input: expected {expected}, received {}",
            received(value)
        ),
    });
}

fn finish(issues: Vec<Issue>, value: Value) -> Parsed {
    if issues.is_empty() {
        Ok(value)
    } else {
        Err(issues)
    }
}

fn object<'a>(
    value: Option<&'a Value>,
    path: &str,
    issues: &mut Vec<Issue>,
) -> Option<&'a Map<String, Value>> {
    match value {
        Some(Value::Object(map)) => Some(map),
        other => {
            type_error("object", other, path, issues);
            None
        }
    }
}

fn string(
    value: Option<&Value>,
    path: &str,
    min: usize,
    max: usize,
    issues: &mut Vec<Issue>,
) -> Option<Value> {
    match value {
        Some(Value::String(text)) => {
            let len = text.chars().count();
            if len < min {
                issues.push(Issue {
                    path: path.to_string(),
                    message: format!("Too small: expected string to have >={min} characters"),
                });
                None
            } else if len > max {
                issues.push(Issue {
                    path: path.to_string(),
                    message: format!("Too big: expected string to have <={max} characters"),
                });
                None
            } else {
                Some(Value::String(text.clone()))
            }
        }
        other => {
            type_error("string", other, path, issues);
            None
        }
    }
}

fn number(value: Option<&Value>, path: &str, issues: &mut Vec<Issue>) -> Option<Value> {
    match value {
        Some(Value::Number(number)) => Some(Value::Number(number.clone())),
        other => {
            type_error("number", other, path, issues);
            None
        }
    }
}

fn object_id(value: Option<&Value>, path: &str, issues: &mut Vec<Issue>) -> Option<Value> {
    match value {
        Some(Value::String(text))
            if text.len() == 24 && text.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            Some(Value::String(text.clone()))
        }
        Some(Value::String(_)) => {
            issues.push(Issue {
                path: path.to_string(),
                message: OBJECT_ID_MESSAGE.into(),
            });
            None
        }
        other => {
            type_error("string", other, path, issues);
            None
        }
    }
}

fn required_string(
    map: &Map<String, Value>,
    key: &str,
    prefix: &str,
    min: usize,
    max: usize,
    issues: &mut Vec<Issue>,
) -> Option<Value> {
    string(map.get(key), &join(prefix, key), min, max, issues)
}

fn optional_string(
    map: &Map<String, Value>,
    key: &str,
    prefix: &str,
    max: usize,
    issues: &mut Vec<Issue>,
) -> Option<Value> {
    map.get(key)
        .and_then(|value| string(Some(value), &join(prefix, key), 0, max, issues))
}

fn optional_number(
    map: &Map<String, Value>,
    key: &str,
    prefix: &str,
    issues: &mut Vec<Issue>,
) -> Option<Value> {
    map.get(key)
        .and_then(|value| number(Some(value), &join(prefix, key), issues))
}

fn array_max(len: usize, max: usize, path: &str, issues: &mut Vec<Issue>) {
    if len > max {
        issues.push(Issue {
            path: path.to_string(),
            message: format!("Too big: expected array to have <={max} items"),
        });
    }
}

fn build_file(value: &Value, path: &str, issues: &mut Vec<Issue>) -> Option<Value> {
    let map = object(Some(value), path, issues)?;
    let name = required_string(map, "name", path, 1, MAX_FILE_NAME, issues);
    let content = required_string(map, "content", path, 0, MAX_CONTENT, issues);
    Some(json!({"name": name.unwrap_or_default(), "content": content.unwrap_or_default()}))
}

fn build_files(
    map: &Map<String, Value>,
    key: &str,
    prefix: &str,
    issues: &mut Vec<Issue>,
) -> Option<Value> {
    let path = join(prefix, key);
    match map.get(key) {
        None => None,
        Some(Value::Array(items)) => {
            let files: Vec<Value> = items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    build_file(item, &join(&path, &index.to_string()), issues)
                })
                .collect();
            array_max(items.len(), MAX_FILES, &path, issues);
            Some(Value::Array(files))
        }
        other => {
            type_error("array", other, &path, issues);
            None
        }
    }
}

fn artifact(value: &Value, path: &str, issues: &mut Vec<Issue>) -> Option<Value> {
    let map = object(Some(value), path, issues)?;
    let mut out = Map::new();
    if let Some(id) = optional_number(map, "id", path, issues) {
        out.insert("id".into(), id);
    }
    if let Some(kind) = optional_string(map, "type", path, MAX_ARTIFACT_TYPE, issues) {
        out.insert("type".into(), kind);
    }
    if let Some(files) = build_files(map, "files", path, issues) {
        out.insert("files".into(), files);
    }
    Some(Value::Object(out))
}

fn artifacts(map: &Map<String, Value>, key: &str, issues: &mut Vec<Issue>) -> Option<Value> {
    match map.get(key) {
        None => None,
        Some(Value::Array(items)) => {
            let out: Vec<Value> = items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| artifact(item, &join(key, &index.to_string()), issues))
                .collect();
            array_max(items.len(), MAX_ARTIFACTS, key, issues);
            Some(Value::Array(out))
        }
        other => {
            type_error("array", other, key, issues);
            None
        }
    }
}

pub fn auth_google_login(value: Option<&Value>) -> Parsed {
    let mut issues = Vec::new();
    let Some(map) = object(value, "", &mut issues) else {
        return Err(issues);
    };
    let id_token = required_string(map, "idToken", "", 1, MAX_ID_TOKEN, &mut issues);
    finish(issues, json!({"idToken": id_token.unwrap_or_default()}))
}

pub fn create_conversation(value: Option<&Value>) -> Parsed {
    let mut issues = Vec::new();
    let Some(map) = object(value, "", &mut issues) else {
        return Err(issues);
    };
    let mut out = Map::new();
    if let Some(title) = optional_string(map, "title", "", MAX_TITLE, &mut issues) {
        out.insert("title".into(), title);
    }
    finish(issues, Value::Object(out))
}

pub fn create_build(value: Option<&Value>) -> Parsed {
    let mut issues = Vec::new();
    let Some(map) = object(value, "", &mut issues) else {
        return Err(issues);
    };
    let prompt = required_string(map, "prompt", "", 1, MAX_PROMPT, &mut issues);
    let files = build_files(map, "files", "", &mut issues);
    let model_used = optional_string(map, "modelUsed", "", MAX_TITLE, &mut issues);
    let title = optional_string(map, "title", "", MAX_TITLE, &mut issues);
    let mut out = Map::new();
    out.insert("prompt".into(), prompt.unwrap_or_default());
    if let Some(files) = files {
        out.insert("files".into(), files);
    }
    if let Some(model_used) = model_used {
        out.insert("modelUsed".into(), model_used);
    }
    if let Some(title) = title {
        out.insert("title".into(), title);
    }
    finish(issues, Value::Object(out))
}

pub fn add_message(value: Option<&Value>) -> Parsed {
    let mut issues = Vec::new();
    let Some(map) = object(value, "", &mut issues) else {
        return Err(issues);
    };
    let content = required_string(map, "content", "", 1, MAX_CONTENT, &mut issues);
    let artifacts = artifacts(map, "artifacts", &mut issues);
    let mut out = Map::new();
    out.insert("content".into(), content.unwrap_or_default());
    if let Some(artifacts) = artifacts {
        out.insert("artifacts".into(), artifacts);
    }
    finish(issues, Value::Object(out))
}

/// The `:id` route parameter shared by the message, list and build routes.
pub fn params_id(value: Option<&Value>) -> Parsed {
    let mut issues = Vec::new();
    let Some(map) = object(value, "", &mut issues) else {
        return Err(issues);
    };
    let id = object_id(map.get("id"), "id", &mut issues);
    finish(issues, json!({"id": id.unwrap_or_default()}))
}
