//! Turns ODBC failures into actionable messages.
//!
//! **Chain of Responsibility** (GoF): the provider's link stamps `GGS-ODBC-0001` and suggests a
//! remedy from the standard ODBC SQLSTATE, ahead of the generic database translator. Drivers
//! that pass the engine's own SQLSTATE through (PostgreSQL's, for one) are understood too.

use gogosql_abstractions::ExceptionTranslator;
use gogosql_data::diagnostics::DbExceptionTranslator;
use std::sync::Arc;

/// The code every ODBC database failure carries.
pub const ERROR_CODE: &str = "GGS-ODBC-0001";

/// The provider's link of the error-translation chain.
pub fn translator() -> Arc<dyn ExceptionTranslator> {
    Arc::new(DbExceptionTranslator::engine(ERROR_CODE, remediation))
}

/// What to suggest for a SQLSTATE.
pub fn remediation(sql_state: Option<&str>, _engine_code: Option<&str>) -> Vec<&'static str> {
    match sql_state.unwrap_or_default() {
        "IM002" | "IM003" | "IM004" => vec!["Remediation_CheckOdbcDriver"],
        "28000" | "28P01" => vec!["Remediation_CheckCredentials"],
        "08001" | "08004" => vec!["Remediation_CheckServerAndCredentials"],
        "42S02" | "42P01" => vec!["Remediation_CheckObjectName"],
        "42S22" | "42703" => vec!["Remediation_CheckColumnName"],
        _ => Vec::new(),
    }
}
