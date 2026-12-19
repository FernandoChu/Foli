use serde::Serialize;
use serde_json::Value;

pub type Result<T> = std::result::Result<T, Error>;

/// Broad failure class. It determines the process exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Failure,
    Invalid,
    NotFound,
    Conflict,
    Partial,
}

impl Kind {
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Failure => 1,
            Self::Invalid => 2,
            Self::NotFound => 3,
            Self::Conflict => 4,
            Self::Partial => 5,
        }
    }
}

/// `code` is part of the CLI contract; `message` is for people and may change.
#[derive(Debug, Clone, Serialize)]
pub struct Error {
    #[serde(skip)]
    pub kind: Kind,
    pub code: &'static str,
    pub message: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl Error {
    pub fn new(kind: Kind, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            code,
            message: message.into(),
            retryable: false,
            details: None,
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(Kind::Invalid, "invalid_input", message)
    }

    pub fn config(message: impl Into<String>) -> Self {
        Self::new(Kind::Invalid, "invalid_config", message)
    }

    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(Kind::Conflict, code, message)
    }

    pub fn not_found(selector: &str) -> Self {
        Self::new(
            Kind::NotFound,
            "item_not_found",
            format!("no item has the UUID or citation key '{selector}'"),
        )
    }

    pub fn busy() -> Self {
        Self::conflict("library_busy", "another process is changing the library").retryable(true)
    }

    pub fn io(context: impl std::fmt::Display, error: &std::io::Error) -> Self {
        Self::new(Kind::Failure, "io_error", format!("{context}: {error}")).retryable(true)
    }

    pub fn retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} [{}]", self.message, self.code)
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
        match error.sqlite_error_code() {
            Some(DatabaseBusy | DatabaseLocked) => Self::busy(),
            _ => Self::new(Kind::Failure, "database_error", error.to_string()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Warning {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
}

impl Warning {
    pub fn new(code: &'static str, message: impl Into<String>, item_id: &str) -> Self {
        Self {
            code,
            message: message.into(),
            item_id: Some(item_id.to_string()),
        }
    }
}
