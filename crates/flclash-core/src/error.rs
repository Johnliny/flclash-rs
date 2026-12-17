//! Error type shared by the core crate.

use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("yaml error: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("http error: {0}")]
    Http(String),
    #[error("ipc error: {0}")]
    Ipc(String),
    #[error("rpc error {code}: {message}")]
    Rpc { code: i64, message: String },
    #[error("core error: {0}")]
    Core(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid config: {0}")]
    InvalidConfig(String),
    #[error("{0}")]
    Other(String),
}

impl CoreError {
    pub fn other(msg: impl Into<String>) -> Self {
        CoreError::Other(msg.into())
    }

    pub fn ipc(msg: impl Into<String>) -> Self {
        CoreError::Ipc(msg.into())
    }

    pub fn rpc(code: i64, message: impl Into<String>) -> Self {
        CoreError::Rpc {
            code,
            message: message.into(),
        }
    }
}

impl From<reqwest::Error> for CoreError {
    fn from(e: reqwest::Error) -> Self {
        CoreError::Http(e.to_string())
    }
}

/// Extract a human readable message from a value that may be a plain string
/// or an object with `message` / `error` fields.
pub fn message_of(value: &Value) -> String {
    if let Some(s) = value.as_str() {
        return s.to_string();
    }
    if let Some(obj) = value.as_object() {
        for key in ["message", "error", "msg"] {
            if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
                return s.to_string();
            }
        }
    }
    value.to_string()
}

pub type Result<T, E = CoreError> = std::result::Result<T, E>;
