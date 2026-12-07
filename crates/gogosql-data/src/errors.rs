//! The errors this crate raises itself, each with its code and localization key, so the rule
//! "every error carries a `GGS-xxx-nnnn` code and a key" lives in one place.

use gogosql_abstractions::{CorrelationId, ErrorDetail, ErrorSeverity, GgsError};

fn error(key: &str, code: &str) -> ErrorDetail {
    let mut detail = ErrorDetail::new(key)
        .code(code)
        .severity(ErrorSeverity::Error);
    detail.correlation_id = CorrelationId::new();
    detail
}

fn raise(detail: ErrorDetail) -> GgsError {
    GgsError::detailed(detail)
}

// ---- session -------------------------------------------------------------------------------

pub fn connection_busy() -> GgsError {
    raise(error("DataError_ConnectionBusy", "GGS-SES-0001").severity(ErrorSeverity::Warning))
}

pub fn session_not_open() -> GgsError {
    raise(error("DataError_SessionNotOpen", "GGS-SES-0002"))
}

pub fn lost_without_reconnect() -> GgsError {
    raise(error("DataError_LostNoReconnect", "GGS-SES-0003").connection_lost())
}

pub fn no_transactions() -> GgsError {
    raise(error("DataError_NoTransactions", "GGS-SES-0004"))
}

pub fn savepoint_rollback_failed(work: &GgsError, rollback: &GgsError) -> GgsError {
    raise(
        error("DataError_SavepointRollbackFailed", "GGS-SES-0005")
            .arg(work)
            .arg(rollback)
            .technical(format!(
                "{work} — and rolling back to the savepoint failed: {rollback}"
            )),
    )
}

pub fn cannot_end_sessions() -> GgsError {
    raise(error("DataError_CannotEndSessions", "GGS-SES-0006"))
}

// ---- plans ---------------------------------------------------------------------------------

pub fn no_plan_support() -> GgsError {
    raise(error("DataError_NoPlanSupport", "GGS-PLAN-0001").severity(ErrorSeverity::Warning))
}

pub fn nothing_to_explain() -> GgsError {
    raise(error("DataError_NothingToExplain", "GGS-PLAN-0002").severity(ErrorSeverity::Warning))
}

// ---- MCP -----------------------------------------------------------------------------------

pub fn mcp_transaction_open() -> GgsError {
    // MCP clients read the technical text: it stays in plain English.
    raise(
        error("DataError_McpTransactionOpen", "GGS-MCP-0001").technical(
            "A transaction is open on this connection in GoGoSql (also an implicit one, after \
             autocommit=0 or IMPLICIT_TRANSACTIONS ON); finish it before MCP reads, which run in \
             a transaction of their own.",
        ),
    )
}

pub fn mcp_autonomous_transaction(function: &str) -> GgsError {
    raise(
        error("DataError_McpAutonomous", "GGS-MCP-0002")
            .arg(function)
            .technical(format!(
                "Refused: {function} declares PRAGMA AUTONOMOUS_TRANSACTION, so it can write \
                 outside the read-only transaction MCP reads run in (needs \"Allow executing \
                 write procedures\" and write powers)."
            )),
    )
}

// ---- grid writes ---------------------------------------------------------------------------

pub fn grid_read_only() -> GgsError {
    raise(
        error("DataError_GridReadOnly", "GGS-GRID-0005")
            .remediation("Remediation_UseWritableConnection"),
    )
}

pub fn grid_row_count(rows: i64, sql: &str) -> GgsError {
    raise(
        error("DataError_GridRowCount", "GGS-GRID-0006")
            .arg(rows)
            .remediation("Remediation_ReloadRows")
            .technical(format!(
                "A change was expected to affect one row but affected {rows}: {sql}"
            )),
    )
}

pub fn grid_not_editable() -> GgsError {
    raise(error("DataError_GridNotEditable", "GGS-GRID-0007"))
}

pub fn grid_column_not_writable(column: &str) -> GgsError {
    raise(error("DataError_GridColumnNotWritable", "GGS-GRID-0008").arg(column))
}

pub fn grid_update_needs_column() -> GgsError {
    raise(error("DataError_GridUpdateNeedsColumn", "GGS-GRID-0009"))
}

pub fn grid_insert_needs_value() -> GgsError {
    raise(error("DataError_GridInsertNeedsValue", "GGS-GRID-0010"))
}

pub fn grid_needs_original_row() -> GgsError {
    raise(error("DataError_GridNeedsOriginalRow", "GGS-GRID-0011"))
}

pub fn grid_needs_key() -> GgsError {
    raise(error("DataError_GridNeedsKey", "GGS-GRID-0012"))
}

pub fn grid_no_such_column(ordinal: usize) -> GgsError {
    raise(error("DataError_GridNoSuchColumn", "GGS-GRID-0013").arg(ordinal))
}

pub fn grid_unknown_base_column(column: &str) -> GgsError {
    raise(error("DataError_GridUnknownBaseColumn", "GGS-GRID-0014").arg(column))
}

// ---- connecting ----------------------------------------------------------------------------

pub fn password_command_failed(reason: &str) -> GgsError {
    raise(
        error("DataError_PasswordCommandFailed", "GGS-CONN-0001")
            .arg(reason)
            .technical(format!("The password command failed: {reason}")),
    )
}

pub fn password_command_timed_out(seconds: u64) -> GgsError {
    raise(error("DataError_PasswordCommandTimedOut", "GGS-CONN-0002").arg(seconds))
}

pub fn tunnel_needs_port() -> GgsError {
    raise(error("DataError_TunnelNeedsPort", "GGS-CONN-0003"))
}

pub fn default_schema_failed(reason: &GgsError) -> GgsError {
    raise(
        error("DataError_DefaultSchemaFailed", "GGS-CONN-0004")
            .arg(reason)
            .technical(format!("The default schema could not be set: {reason}")),
    )
}

pub fn startup_sql_failed(statement: &str, reason: &GgsError) -> GgsError {
    raise(
        error("DataError_StartupSqlFailed", "GGS-CONN-0005")
            .arg(statement)
            .arg(reason)
            .technical(format!("Start-up SQL failed at \"{statement}\": {reason}")),
    )
}

pub fn tunnel_failed(reason: &str) -> GgsError {
    raise(
        error("DataError_TunnelFailed", "GGS-CONN-0006")
            .arg(reason)
            .technical(format!("The tunnel could not be opened: {reason}")),
    )
}
