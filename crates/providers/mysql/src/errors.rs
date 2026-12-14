//! Turns MySQL failures into actionable messages.
//!
//! Chain of Responsibility: the engine's link stamps `GGS-MYSQL-0001` and the remediation chosen
//! from MySQL's own error number, ahead of the generic database translator.

use gogosql_abstractions::ExceptionTranslator;
use gogosql_data::DbExceptionTranslator;
use std::sync::Arc;

/// The engine's link of the error-translation chain.
pub fn translator() -> Arc<dyn ExceptionTranslator> {
    Arc::new(DbExceptionTranslator::engine("GGS-MYSQL-0001", remediation))
}

/// What to suggest for a MySQL error number.
pub fn remediation(_sql_state: Option<&str>, engine_code: Option<&str>) -> Vec<&'static str> {
    match engine_code.unwrap_or_default() {
        // ER_NO_SUCH_TABLE
        "1146" => vec!["Remediation_CheckObjectName"],
        // ER_BAD_FIELD_ERROR
        "1054" => vec!["Remediation_CheckColumnName"],
        // ER_ACCESS_DENIED_ERROR
        "1045" => vec!["Remediation_CheckCredentials"],
        // ER_BAD_DB_ERROR
        "1049" => vec!["Remediation_CheckDatabaseName"],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{CorrelationId, GgsError};

    #[test]
    fn a_missing_table_is_reported_with_the_engine_code() {
        let error = GgsError::Database {
            message: "Table 'shop.nope' doesn't exist".into(),
            sql_state: Some("42S02".into()),
            engine_code: Some("1146".into()),
            position: None,
        };
        let detail = translator()
            .try_translate(&error, CorrelationId::new())
            .unwrap();
        assert_eq!(detail.code.as_deref(), Some("GGS-MYSQL-0001"));
        assert_eq!(detail.engine_error_code.as_deref(), Some("1146"));
        assert_eq!(detail.sql_state.as_deref(), Some("42S02"));
        assert_eq!(detail.remediation_keys, vec!["Remediation_CheckObjectName"]);
    }
}
