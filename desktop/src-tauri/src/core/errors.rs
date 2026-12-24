// RC3's error vocabulary (`backend/shared/http/errors.mjs`) for the Rust
// services. Each `Code` owns its status and retry flag; the body keeps
// RC3's key order: message, code, retryable, then any extra fields.

use axum::http::StatusCode;
use axum::response::Response;
use serde_json::{Map, Value, json};

use super::http::json_response;
use super::validate::Issue;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    NotAuthenticated,
    Forbidden,
    NotFound,
    FileNotFound,
    InvalidInput,
    Conflict,
    PayloadTooLarge,
    RateLimited,
    ModelUnavailable,
    LocalModelNotRunning,
    VectorUnavailable,
    ServiceUnavailable,
    Internal,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::NotAuthenticated => "NOT_AUTHENTICATED",
            Code::Forbidden => "FORBIDDEN",
            Code::NotFound => "NOT_FOUND",
            Code::FileNotFound => "FILE_NOT_FOUND",
            Code::InvalidInput => "INVALID_INPUT",
            Code::Conflict => "CONFLICT",
            Code::PayloadTooLarge => "PAYLOAD_TOO_LARGE",
            Code::RateLimited => "RATE_LIMITED",
            Code::ModelUnavailable => "MODEL_UNAVAILABLE",
            Code::LocalModelNotRunning => "LOCAL_MODEL_NOT_RUNNING",
            Code::VectorUnavailable => "VECTOR_UNAVAILABLE",
            Code::ServiceUnavailable => "SERVICE_UNAVAILABLE",
            Code::Internal => "INTERNAL",
        }
    }

    pub fn status(self) -> StatusCode {
        match self {
            Code::NotAuthenticated => StatusCode::UNAUTHORIZED,
            Code::Forbidden => StatusCode::FORBIDDEN,
            Code::NotFound | Code::FileNotFound => StatusCode::NOT_FOUND,
            Code::InvalidInput => StatusCode::BAD_REQUEST,
            Code::Conflict => StatusCode::CONFLICT,
            Code::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Code::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            Code::ModelUnavailable
            | Code::LocalModelNotRunning
            | Code::VectorUnavailable
            | Code::ServiceUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Code::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn retryable(self) -> bool {
        matches!(
            self,
            Code::RateLimited
                | Code::ModelUnavailable
                | Code::VectorUnavailable
                | Code::ServiceUnavailable
        )
    }

    pub fn default_message(self) -> &'static str {
        match self {
            Code::NotAuthenticated => "Not authenticated",
            Code::Forbidden => "You are not allowed to do that.",
            Code::NotFound => "That item no longer exists.",
            Code::FileNotFound => "The uploaded file no longer exists.",
            Code::InvalidInput => "Invalid input",
            Code::Conflict => "That item already exists.",
            Code::PayloadTooLarge => "That request was too large.",
            Code::RateLimited => "Too many requests. Wait a moment and try again.",
            Code::ModelUnavailable => "No model is available right now.",
            Code::LocalModelNotRunning => "The local model is not running.",
            Code::VectorUnavailable => "The vector store is unavailable.",
            Code::ServiceUnavailable => "The service is unavailable right now.",
            Code::Internal => "Something went wrong on the server.",
        }
    }
}

pub fn fail(code: Code, message: Option<&str>, extra: Option<Value>) -> Response {
    let mut body = Map::new();
    body.insert(
        "message".into(),
        Value::String(message.unwrap_or(code.default_message()).into()),
    );
    body.insert("code".into(), Value::String(code.as_str().into()));
    body.insert("retryable".into(), Value::Bool(code.retryable()));
    if let Some(Value::Object(extra)) = extra {
        for (key, value) in extra {
            body.insert(key, value);
        }
    }
    json_response(code.status(), &Value::Object(body))
}

pub fn invalid_input(issues: Vec<Issue>) -> Response {
    let issues: Vec<Value> = issues
        .into_iter()
        .map(|issue| json!({"path": issue.path, "message": issue.message}))
        .collect();
    fail(Code::InvalidInput, None, Some(json!({"issues": issues})))
}

/// body-parser's `entity.parse.failed`, answered as RC3's
/// `errorHandler` does.
pub fn parse_failed() -> Response {
    invalid_input(vec![Issue {
        path: String::new(),
        message: "Body is not valid JSON".into(),
    }])
}

/// body-parser's `entity.too.large`, answered as RC3's `errorHandler` does.
pub fn payload_too_large() -> Response {
    fail(
        Code::PayloadTooLarge,
        Some("Request body is too large"),
        None,
    )
}
