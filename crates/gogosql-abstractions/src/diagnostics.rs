//! Errors: every failure the user can see carries a localization key, never a literal.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Correlates a user action with every log line, notification and task it produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct CorrelationId(pub uuid::Uuid);

impl CorrelationId {
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_nil()
    }
}

impl fmt::Display for CorrelationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.simple())
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum ErrorSeverity {
    Information,
    Warning,
    #[default]
    Error,
    Fatal,
}

/// An argument substituted into a localized message. Text that is itself a localization key is
/// translated when shown, which is how an engine name or a store location reads in the user's
/// language.
pub type MessageArg = String;

/// Everything needed to render, log and diagnose a failure.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ErrorDetail {
    pub message_key: String,
    pub message_arguments: Vec<MessageArg>,
    pub severity: ErrorSeverity,
    pub correlation_id: CorrelationId,
    /// Stable, non-localized code such as `GGS-DB-0001`.
    pub code: Option<String>,
    pub engine_error_code: Option<String>,
    pub sql_state: Option<String>,
    pub statement_text: Option<String>,
    pub statement_offset: Option<usize>,
    pub remediation_keys: Vec<String>,
    /// The technical message, kept for the log and the details view.
    pub technical_message: Option<String>,
    /// The connection itself is gone (dropped, reset, unusable after a timeout): no later
    /// statement on it can succeed until it is reopened.
    pub connection_lost: bool,
}

impl ErrorDetail {
    pub fn new(message_key: impl Into<String>) -> Self {
        Self {
            message_key: message_key.into(),
            ..Default::default()
        }
    }
    pub fn arg(mut self, value: impl ToString) -> Self {
        self.message_arguments.push(value.to_string());
        self
    }
    /// An argument that is a localization key, translated when the message is shown
    /// ([`gogosql_localization::key_argument`]).
    pub fn arg_key(mut self, key: &str) -> Self {
        self.message_arguments
            .push(gogosql_localization::key_argument(key));
        self
    }
    pub fn code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }
    pub fn severity(mut self, severity: ErrorSeverity) -> Self {
        self.severity = severity;
        self
    }
    pub fn remediation(mut self, key: impl Into<String>) -> Self {
        self.remediation_keys.push(key.into());
        self
    }
    /// Marks the failure as a lost connection.
    pub fn connection_lost(mut self) -> Self {
        self.connection_lost = true;
        self
    }
    pub fn technical(mut self, message: impl Into<String>) -> Self {
        self.technical_message = Some(message.into());
        self
    }
}

/// The application's error type. It always carries an [`ErrorDetail`], so no failure reaches
/// the user without a localizable message.
#[derive(Debug, Clone, thiserror::Error)]
pub enum GgsError {
    /// A deliberate, already-described failure.
    #[error("{}", .0.technical_message.as_deref().unwrap_or(&.0.message_key))]
    Detailed(Box<ErrorDetail>),
    /// The driver reported an error.
    #[error("{message}")]
    Database {
        message: String,
        sql_state: Option<String>,
        engine_code: Option<String>,
        position: Option<usize>,
    },
    /// The operation was cancelled.
    #[error("The operation was cancelled.")]
    Cancelled,
    /// An I/O failure. The kind and the operating system's code are kept, so the failure is
    /// classified by what it is, never by its text (which is in the system's language).
    #[error("{message}")]
    Io {
        kind: std::io::ErrorKind,
        os_code: Option<i32>,
        message: String,
    },
    #[error("{0}")]
    Other(String),
}

impl GgsError {
    pub fn detailed(detail: ErrorDetail) -> Self {
        Self::Detailed(Box::new(detail))
    }
    pub fn database(message: impl Into<String>) -> Self {
        Self::Database {
            message: message.into(),
            sql_state: None,
            engine_code: None,
            position: None,
        }
    }
    pub fn other(message: impl Into<String>) -> Self {
        Self::Other(message.into())
    }
    /// An I/O failure known only by its text (a format library's error): its kind is `Other`.
    pub fn io(message: impl Into<String>) -> Self {
        Self::Io {
            kind: std::io::ErrorKind::Other,
            os_code: None,
            message: message.into(),
        }
    }
    /// The kind of an I/O failure; `None` for every other error.
    pub fn io_kind(&self) -> Option<std::io::ErrorKind> {
        match self {
            Self::Io { kind, .. } => Some(*kind),
            _ => None,
        }
    }
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
    /// A driver error meaning the connection is gone: SQLSTATE class 08 ("connection exception"),
    /// the structured way providers report it.
    pub fn connection_lost(message: impl Into<String>) -> Self {
        Self::Database {
            message: message.into(),
            sql_state: Some(CONNECTION_LOST_SQLSTATE.into()),
            engine_code: None,
            position: None,
        }
    }
    /// Whether the failure means the connection itself is gone, as providers report it: a detail
    /// marked [`ErrorDetail::connection_lost`] or a SQLSTATE of class 08.
    pub fn is_connection_lost(&self) -> bool {
        match self {
            Self::Detailed(detail) => {
                detail.connection_lost
                    || detail
                        .sql_state
                        .as_deref()
                        .is_some_and(|s| s.starts_with("08"))
            }
            Self::Database {
                sql_state: Some(state),
                ..
            } => state.starts_with("08"),
            _ => false,
        }
    }
}

impl From<std::io::Error> for GgsError {
    fn from(value: std::io::Error) -> Self {
        Self::Io {
            kind: value.kind(),
            os_code: value.raw_os_error(),
            message: value.to_string(),
        }
    }
}

/// SQLSTATE 08006, "connection failure": what [`GgsError::connection_lost`] carries.
pub const CONNECTION_LOST_SQLSTATE: &str = "08006";

pub type GgsResult<T> = Result<T, GgsError>;

/// Turns an error into a user-facing detail. Translators form a chain of responsibility
/// ordered by [`ExceptionTranslator::order`]; the first that answers wins.
pub trait ExceptionTranslator: Send + Sync {
    fn order(&self) -> i32;
    fn try_translate(&self, error: &GgsError, correlation: CorrelationId) -> Option<ErrorDetail>;
}

#[cfg(test)]
mod connection_lost_tests {
    use super::*;

    #[test]
    fn connection_lost_is_recognised_in_every_form() {
        assert!(GgsError::connection_lost("gone").is_connection_lost());
        assert!(
            GgsError::detailed(ErrorDetail::new("Error_X").connection_lost()).is_connection_lost()
        );
        assert!(!GgsError::database("syntax error").is_connection_lost());
        assert!(!GgsError::Cancelled.is_connection_lost());
    }
}
