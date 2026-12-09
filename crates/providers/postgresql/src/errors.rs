//! Turns PostgreSQL failures into actionable messages.
//! The engine reports a precise position inside the failing statement, which the driver already
//! turned into a zero-based offset so the editor can highlight it.
//!
//! Chain of Responsibility: the engine's link ([`translator`]) stamps `GGS-PG-0001` and the
//! remediation below, ahead of the generic database translator.

use gogosql_abstractions::{ErrorDetail, ExceptionTranslator, GgsError};
use gogosql_data::diagnostics::DbExceptionTranslator;
use std::sync::Arc;

/// The refusal of the pg_cron guard (creating or renaming a job onto a name another job has),
/// recognised by the driver from the guard's HINT
/// ([`gogosql_data::jobs::PG_CRON_NAME_TAKEN_HINT`]) with the job name in its DETAIL.
pub fn pg_cron_name_taken(name: &str, message: &str) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_PgCronJobNameTaken")
            .arg(name)
            .code("GGS-PG-0003")
            .technical(message.to_string()),
    )
}

/// A statement that would lift a read-only connection's guard, refused before it is sent.
pub fn read_only_refused() -> GgsError {
    let mut detail = ErrorDetail::new("Error_PgReadOnlyRefused")
        .code("GGS-PG-0004")
        .technical("a statement that would allow writes on a read-only connection was refused");
    detail.sql_state = Some("25006".into());
    GgsError::detailed(detail)
}

/// The server answered `server_version_num` with something that is not a version.
pub fn unreadable_server_version(text: &str) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_PgServerVersionUnreadable")
            .arg(text)
            .code("GGS-PG-0005")
            .technical(format!("unreadable server_version_num ({text:?})")),
    )
}

/// The port of the connection form is not a number between 1 and 65535.
pub fn invalid_port(text: &str) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_InvalidPort")
            .arg(text)
            .code("GGS-PG-0006")
            .technical(format!("invalid port {text:?}")),
    )
}

/// What went wrong while setting up TLS from the connection's files, each with its own code and
/// localization key; the library's text stays as the technical detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsFailure {
    /// A TLS file (the argument is its path) cannot be read.
    FileUnreadable,
    /// The CA certificate is not valid PEM.
    CaInvalid,
    /// The client certificate or key was refused.
    IdentityRefused,
    /// The TLS library could not be initialized.
    InitFailed,
    /// A PEM file cannot be parsed.
    PemUnreadable,
    /// The client certificate file holds no certificate.
    NoCertificate,
    /// No unencrypted private key was found.
    NoKey,
    /// An EC private key names no curve.
    EcKeyInvalid,
}

impl TlsFailure {
    fn key_and_code(self) -> (&'static str, &'static str) {
        match self {
            Self::FileUnreadable => ("Error_PgTlsFileUnreadable", "GGS-PG-0007"),
            Self::CaInvalid => ("Error_PgTlsCaInvalid", "GGS-PG-0008"),
            Self::IdentityRefused => ("Error_PgTlsIdentityRefused", "GGS-PG-0009"),
            Self::InitFailed => ("Error_PgTlsInitFailed", "GGS-PG-0010"),
            Self::PemUnreadable => ("Error_PgTlsPemUnreadable", "GGS-PG-0011"),
            Self::NoCertificate => ("Error_PgTlsNoCertificate", "GGS-PG-0012"),
            Self::NoKey => ("Error_PgTlsNoKey", "GGS-PG-0013"),
            Self::EcKeyInvalid => ("Error_PgTlsEcKeyInvalid", "GGS-PG-0014"),
        }
    }
}

/// A TLS setup failure: `arg` fills the message's `{0}` (a path, or empty), `technical` is the
/// library's own text.
pub fn tls_failure(failure: TlsFailure, arg: &str, technical: impl Into<String>) -> GgsError {
    let (key, code) = failure.key_and_code();
    GgsError::detailed(
        ErrorDetail::new(key)
            .arg(arg)
            .code(code)
            .technical(technical.into()),
    )
}

/// The note that ends a command's messages when some were only counted.
pub fn more_messages_note(dropped: u64) -> String {
    gogosql_localization::trf("Messages_MoreNotKept", &[dropped.to_string()])
}

/// The engine's link of the error-translation chain.
pub fn translator() -> Arc<dyn ExceptionTranslator> {
    Arc::new(DbExceptionTranslator::engine("GGS-PG-0001", remediation))
}

/// What to suggest for a SQLSTATE (PostgreSQL reports its SQLSTATE as its own code as well).
pub fn remediation(sql_state: Option<&str>, _engine_code: Option<&str>) -> Vec<&'static str> {
    match sql_state.unwrap_or_default() {
        "42P01" => vec!["Remediation_CheckObjectName"],
        "42703" => vec!["Remediation_CheckColumnName"],
        "28P01" | "28000" => vec!["Remediation_CheckCredentials"],
        "3D000" => vec!["Remediation_CheckDatabaseName"],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{CorrelationId, GgsError};

    #[test]
    fn the_pg_cron_guard_becomes_a_coded_message() {
        let GgsError::Detailed(detail) =
            pg_cron_name_taken("nightly", "a pg_cron job named nightly already exists")
        else {
            panic!("not a detailed error");
        };
        assert_eq!(detail.message_key, "Error_PgCronJobNameTaken");
        assert_eq!(detail.code.as_deref(), Some("GGS-PG-0003"));
        assert_eq!(detail.message_arguments, vec!["nightly".to_string()]);
    }

    #[test]
    fn a_missing_table_points_at_the_name() {
        let error = GgsError::Database {
            message: "relation \"nope\" does not exist".into(),
            sql_state: Some("42P01".into()),
            engine_code: Some("42P01".into()),
            position: Some(14),
        };
        let detail = translator()
            .try_translate(&error, CorrelationId::new())
            .unwrap();
        assert_eq!(detail.message_key, "Error_DatabaseFailure");
        assert_eq!(detail.code.as_deref(), Some("GGS-PG-0001"));
        assert_eq!(detail.statement_offset, Some(14));
        assert_eq!(detail.sql_state.as_deref(), Some("42P01"));
        assert_eq!(detail.remediation_keys, vec!["Remediation_CheckObjectName"]);
        assert_eq!(translator().order(), 10);
        assert!(
            translator()
                .try_translate(&GgsError::other("x"), CorrelationId::new())
                .is_none()
        );
    }
}
