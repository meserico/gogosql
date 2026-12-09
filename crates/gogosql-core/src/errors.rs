//! The single funnel every failure passes through ([`ErrorReporter`] and
//! [`FallbackExceptionTranslator`]).
//!
//! **Chain of Responsibility** (GoF): translators are consulted in ascending
//! [`ExceptionTranslator::order`]; the first that recognises the error describes it, and the
//! [`FallbackExceptionTranslator`] (order `i32::MAX`) is always the last link. When nobody
//! answers, the caller's fallback key is used, so no failure reaches the user without a message.

use std::sync::Arc;
use std::time::Duration;

use gogosql_abstractions::{
    CorrelationId, ErrorDetail, ErrorSeverity, ExceptionTranslator, GgsError, Notification,
    NotificationSeverity,
};
use parking_lot::RwLock;

use crate::NotificationService;

/// Last link of the chain: maps the common framework failures to actionable messages so the user
/// never sees a bare technical message for them.
#[derive(Debug, Default, Clone, Copy)]
pub struct FallbackExceptionTranslator;

impl ExceptionTranslator for FallbackExceptionTranslator {
    fn order(&self) -> i32 {
        i32::MAX
    }

    fn try_translate(&self, error: &GgsError, correlation: CorrelationId) -> Option<ErrorDetail> {
        // Timeouts, denied access and exhausted memory get their own descriptions; any other I/O
        // failure is left to the caller's fallback key, which says what was being done. The
        // decision is made on the error's kind, never on its (localized) text.
        let GgsError::Io { kind, message, .. } = error else {
            return None;
        };
        let (key, code, severity) = match kind {
            std::io::ErrorKind::TimedOut => (
                "Error_OperationTimedOut",
                "GGS-GEN-0001",
                ErrorSeverity::Error,
            ),
            std::io::ErrorKind::PermissionDenied => {
                ("Error_AccessDenied", "GGS-GEN-0002", ErrorSeverity::Error)
            }
            std::io::ErrorKind::OutOfMemory => {
                ("Error_OutOfMemory", "GGS-GEN-0004", ErrorSeverity::Fatal)
            }
            _ => return None,
        };
        let mut detail = ErrorDetail::new(key)
            .code(code)
            .severity(severity)
            .technical(message.clone());
        detail.correlation_id = correlation;
        Some(detail)
    }
}

/// The code of an I/O failure no translator describes.
pub const FALLBACK_IO_CODE: &str = "GGS-GEN-0003";
/// The code of any other failure no translator describes.
pub const FALLBACK_CODE: &str = "GGS-GEN-0000";

/// Logs every failure and, above `Information`, raises a user-visible notification — which is
/// what makes silent errors impossible by construction.
pub struct ErrorReporter {
    translators: RwLock<Vec<Arc<dyn ExceptionTranslator>>>,
    notifications: Arc<NotificationService>,
}

impl ErrorReporter {
    /// A reporter whose chain holds only the fallback translator.
    pub fn new(notifications: Arc<NotificationService>) -> Self {
        Self {
            translators: RwLock::new(vec![Arc::new(FallbackExceptionTranslator)]),
            notifications,
        }
    }

    /// Adds a translator, keeping the chain sorted by ascending order.
    pub fn add_translator(&self, translator: Box<dyn ExceptionTranslator>) {
        let mut translators = self.translators.write();
        translators.push(Arc::from(translator));
        // Stable: translators of equal order keep the order they were added in.
        translators.sort_by_key(|translator| translator.order());
    }

    /// Asks the chain only; `None` when no translator recognises the error.
    pub fn try_translate(
        &self,
        error: &GgsError,
        correlation: CorrelationId,
    ) -> Option<ErrorDetail> {
        if let GgsError::Detailed(detail) = error {
            return Some((**detail).clone());
        }
        // Snapshot first: a translator that itself reports or adds a translator must not deadlock
        // on the chain's lock.
        let chain: Vec<Arc<dyn ExceptionTranslator>> = self.translators.read().clone();
        chain
            .iter()
            .find_map(|translator| translator.try_translate(error, correlation))
    }

    /// Describes an error: an already-described failure as it is, else the first translator that
    /// answers, else the fallback key with the technical message attached.
    pub fn translate(
        &self,
        error: &GgsError,
        fallback_key: &str,
        correlation: CorrelationId,
    ) -> ErrorDetail {
        self.translate_with_args(error, fallback_key, &[], correlation)
    }

    /// [`Self::translate`] whose fallback message takes `fallback_args` (already formatted as
    /// arguments, key arguments marked with `gogosql_localization::key_argument`).
    pub fn translate_with_args(
        &self,
        error: &GgsError,
        fallback_key: &str,
        fallback_args: &[String],
        correlation: CorrelationId,
    ) -> ErrorDetail {
        if let Some(detail) = self.try_translate(error, correlation) {
            return detail;
        }
        // The fallback path still carries a code: I/O failures their own, anything else the
        // generic one.
        let code = match error {
            GgsError::Io { .. } => FALLBACK_IO_CODE,
            _ => FALLBACK_CODE,
        };
        let mut detail = ErrorDetail::new(fallback_key);
        detail.message_arguments = fallback_args.to_vec();
        let mut detail = detail
            .code(code)
            .severity(ErrorSeverity::Error)
            .technical(error.to_string());
        detail.correlation_id = correlation;
        if let GgsError::Database {
            sql_state,
            engine_code,
            ..
        } = error
        {
            detail.sql_state = sql_state.clone();
            detail.engine_error_code = engine_code.clone();
        }
        detail
    }

    /// Translates, logs and surfaces an error; returns the detail that was reported.
    pub fn report(
        &self,
        error: &GgsError,
        fallback_key: &str,
        correlation: CorrelationId,
    ) -> ErrorDetail {
        let detail = self.translate(error, fallback_key, correlation);
        self.report_detail(detail.clone());
        detail
    }

    /// Logs and surfaces an already-built detail.
    pub fn report_detail(&self, detail: ErrorDetail) {
        log(&detail);
        self.surface(detail);
    }

    fn surface(&self, detail: ErrorDetail) {
        if detail.severity == ErrorSeverity::Information {
            return;
        }
        let warning = detail.severity == ErrorSeverity::Warning;
        self.notifications.notify(Notification {
            title_key: if warning {
                "Notification_Warning"
            } else {
                "Notification_Error"
            }
            .to_owned(),
            title_arguments: Vec::new(),
            message_key: Some(detail.message_key.clone()),
            message_arguments: detail.message_arguments.clone(),
            severity: if warning {
                NotificationSeverity::Warning
            } else {
                NotificationSeverity::Error
            },
            auto_dismiss_after: warning.then(|| Duration::from_secs(8)),
            correlation_id: detail.correlation_id,
            error: Some(detail),
        });
    }
}

fn log(detail: &ErrorDetail) {
    let correlation = detail.correlation_id.to_string();
    let code = detail.code.as_deref().unwrap_or(FALLBACK_CODE);
    let sql_state = detail.sql_state.as_deref().unwrap_or("-");
    let engine = detail.engine_error_code.as_deref().unwrap_or("-");
    let technical = detail.technical_message.as_deref().unwrap_or("");
    let key = detail.message_key.as_str();
    match detail.severity {
        ErrorSeverity::Information => tracing::info!(
            target: "gogosql_core::errors",
            "[{correlation}] {code} {key} (sqlstate: {sql_state}, engine: {engine}) {technical}"
        ),
        ErrorSeverity::Warning => tracing::warn!(
            target: "gogosql_core::errors",
            "[{correlation}] {code} {key} (sqlstate: {sql_state}, engine: {engine}) {technical}"
        ),
        ErrorSeverity::Error => tracing::error!(
            target: "gogosql_core::errors",
            "[{correlation}] {code} {key} (sqlstate: {sql_state}, engine: {engine}) {technical}"
        ),
        ErrorSeverity::Fatal => tracing::error!(
            target: "gogosql_core::errors",
            fatal = true,
            "[{correlation}] {code} {key} (sqlstate: {sql_state}, engine: {engine}) {technical}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Recognises(i32, &'static str);

    impl ExceptionTranslator for Recognises {
        fn order(&self) -> i32 {
            self.0
        }
        fn try_translate(&self, error: &GgsError, _: CorrelationId) -> Option<ErrorDetail> {
            matches!(error, GgsError::Database { .. }).then(|| ErrorDetail::new(self.1))
        }
    }

    fn reporter() -> (ErrorReporter, Arc<NotificationService>) {
        let notifications = Arc::new(NotificationService::new());
        (ErrorReporter::new(notifications.clone()), notifications)
    }

    #[test]
    fn the_lowest_order_translator_wins() {
        let (reporter, _) = reporter();
        reporter.add_translator(Box::new(Recognises(20, "Second")));
        reporter.add_translator(Box::new(Recognises(10, "First")));
        let detail = reporter.translate(&GgsError::database("x"), "Fallback", CorrelationId::new());
        assert_eq!(detail.message_key, "First");
    }

    #[test]
    fn an_unrecognised_error_takes_the_fallback_key() {
        let (reporter, _) = reporter();
        let correlation = CorrelationId::new();
        let detail = reporter.translate(&GgsError::other("boom"), "Error_Unexpected", correlation);
        assert_eq!(detail.message_key, "Error_Unexpected");
        assert_eq!(detail.correlation_id, correlation);
        assert_eq!(detail.technical_message.as_deref(), Some("boom"));
        assert_eq!(detail.code.as_deref(), Some(FALLBACK_CODE));
    }

    #[test]
    fn io_errors_are_described_by_the_fallback_translator() {
        let (reporter, _) = reporter();
        let error: GgsError = std::io::Error::from(std::io::ErrorKind::PermissionDenied).into();
        let detail = reporter.translate(&error, "Fallback", CorrelationId::new());
        assert_eq!(detail.code.as_deref(), Some("GGS-GEN-0002"));
        let detail =
            reporter.translate(&GgsError::io("disk full"), "Fallback", CorrelationId::new());
        // A plain I/O failure keeps the caller's key, which says what was being done.
        assert_eq!(detail.message_key, "Fallback");
        assert_eq!(detail.code.as_deref(), Some(FALLBACK_IO_CODE));
    }

    /// The kind decides, not the text: a denied access in another language is still recognised,
    /// and an English word in an unrelated message is not taken for one.
    #[test]
    fn io_errors_are_classified_by_kind_not_text() {
        let (reporter, _) = reporter();
        let denied: GgsError = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Accesso negato. (os error 5)",
        )
        .into();
        let detail = reporter.translate(&denied, "Fallback", CorrelationId::new());
        assert_eq!(detail.message_key, "Error_AccessDenied");
        let timed_out: GgsError =
            std::io::Error::new(std::io::ErrorKind::TimedOut, "Zeitüberschreitung").into();
        let detail = reporter.translate(&timed_out, "Fallback", CorrelationId::new());
        assert_eq!(detail.message_key, "Error_OperationTimedOut");
        let unrelated: GgsError =
            std::io::Error::other("cannot read permissions.csv: timeout denied").into();
        let detail = reporter.translate(&unrelated, "Fallback", CorrelationId::new());
        assert_eq!(detail.message_key, "Fallback");
        let os: GgsError = std::io::Error::from_raw_os_error(2).into();
        assert!(matches!(
            os,
            GgsError::Io {
                os_code: Some(2),
                ..
            }
        ));
    }

    #[test]
    fn a_described_error_is_reported_as_it_is() {
        let (reporter, notifications) = reporter();
        let error = GgsError::detailed(ErrorDetail::new("Known").severity(ErrorSeverity::Warning));
        reporter.report(&error, "Fallback", CorrelationId::new());
        let history = notifications.history();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].notification.title_key, "Notification_Warning");
        assert_eq!(
            history[0].notification.message_key.as_deref(),
            Some("Known")
        );
        assert_eq!(
            history[0].notification.auto_dismiss_after,
            Some(Duration::from_secs(8))
        );
    }

    #[test]
    fn information_is_logged_but_not_surfaced() {
        let (reporter, notifications) = reporter();
        reporter.report_detail(ErrorDetail::new("Info").severity(ErrorSeverity::Information));
        assert!(notifications.history().is_empty());
    }
}
