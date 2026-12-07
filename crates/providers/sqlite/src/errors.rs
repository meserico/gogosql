//! Turns SQLite failures that GoGoSql raised on purpose into localized messages.
//!
//! **Chain of Responsibility** (GoF): this link answers only for the foreign-key guard of a table
//! rebuild (`GGS-SQLITE-0001`, see [`gogosql_sql::ddl::sqlite_foreign_key_guard`]) and passes
//! everything else on to the generic database translator.

use gogosql_abstractions::{
    CorrelationId, ErrorDetail, ErrorSeverity, ExceptionTranslator, GgsError,
};
use gogosql_sql::ddl::{SQLITE_FOREIGN_KEY_VIOLATION, sqlite_foreign_key_violations};
use std::sync::Arc;

/// The engine's link of the error-translation chain.
pub fn translator() -> Arc<dyn ExceptionTranslator> {
    Arc::new(RebuildGuardTranslator)
}

struct RebuildGuardTranslator;

impl ExceptionTranslator for RebuildGuardTranslator {
    fn order(&self) -> i32 {
        10
    }

    fn try_translate(&self, error: &GgsError, correlation: CorrelationId) -> Option<ErrorDetail> {
        let GgsError::Database { message, .. } = error else {
            return None;
        };
        let (count, rows) = sqlite_foreign_key_violations(message)?;
        let mut detail = ErrorDetail::new("Error_SqliteRebuildForeignKeys")
            .arg(count)
            .arg(rows)
            .code(SQLITE_FOREIGN_KEY_VIOLATION)
            .severity(ErrorSeverity::Error)
            .remediation("Remediation_SqliteFixOrphanRows")
            .technical(message.clone());
        detail.correlation_id = correlation;
        Some(detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_rebuild_guard_is_answered() {
        let guard = GgsError::Database {
            message: "GGS-SQLITE-0001|2|child (rowid 1) -> parent; child (rowid 2) -> parent"
                .into(),
            sql_state: None,
            engine_code: Some("19".into()),
            position: None,
        };
        let detail = translator()
            .try_translate(&guard, CorrelationId::new())
            .unwrap();
        assert_eq!(detail.code.as_deref(), Some("GGS-SQLITE-0001"));
        assert_eq!(detail.message_key, "Error_SqliteRebuildForeignKeys");
        assert_eq!(detail.message_arguments[0], "2");
        assert!(detail.message_arguments[1].contains("child (rowid 2) -> parent"));
        let other = GgsError::database("no such table: x");
        assert!(
            translator()
                .try_translate(&other, CorrelationId::new())
                .is_none()
        );
    }
}
