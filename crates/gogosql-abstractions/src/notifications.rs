//! User-visible messages: toasts plus the notification centre's history.

use crate::{CorrelationId, ErrorDetail};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NotificationSeverity {
    #[default]
    Information,
    Success,
    Warning,
    Error,
}

/// Titles and bodies are localization keys, never literals.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Notification {
    pub title_key: String,
    pub title_arguments: Vec<String>,
    pub message_key: Option<String>,
    pub message_arguments: Vec<String>,
    pub severity: NotificationSeverity,
    /// `None` means sticky.
    pub auto_dismiss_after: Option<Duration>,
    pub error: Option<ErrorDetail>,
    pub correlation_id: CorrelationId,
}

impl Notification {
    pub fn new(title_key: impl Into<String>, severity: NotificationSeverity) -> Self {
        Self {
            title_key: title_key.into(),
            severity,
            ..Default::default()
        }
    }
    pub fn message(mut self, key: impl Into<String>, args: &[&dyn ToString]) -> Self {
        self.message_key = Some(key.into());
        self.message_arguments = args.iter().map(|a| a.to_string()).collect();
        self
    }
    pub fn title_args(mut self, args: &[&dyn ToString]) -> Self {
        self.title_arguments = args.iter().map(|a| a.to_string()).collect();
        self
    }
    pub fn dismiss_after(mut self, d: Duration) -> Self {
        self.auto_dismiss_after = Some(d);
        self
    }
}

/// A notification as kept by the centre.
#[derive(Debug, Clone, PartialEq)]
pub struct NotificationEntry {
    pub id: uuid::Uuid,
    pub notification: Notification,
    pub timestamp: chrono::DateTime<chrono::Local>,
    pub is_read: bool,
}
