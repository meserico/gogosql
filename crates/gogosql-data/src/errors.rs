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

/// Side work (a database copy) must run on the session's own connection, since its database
/// lives in that connection only, and the user has a transaction open there.
pub fn side_work_needs_commit() -> GgsError {
    raise(error("DataError_SideWorkNeedsCommit", "GGS-SES-0009"))
}

/// An all-or-nothing script (a table rebuild) opens and ends its own transaction; with the
/// user's transaction open it would commit or roll back the user's work too, so it is refused.
pub fn atomic_script_needs_commit() -> GgsError {
    raise(error("DataError_AtomicScriptNeedsCommit", "GGS-SES-0010"))
}

/// A statement names parameters no value was supplied for: raised by every driver that binds
/// parameters by name, so the message is the same on each engine.
pub fn missing_parameters(names: &[String]) -> GgsError {
    let list = names.join(", ");
    raise(
        error("DataError_MissingParameters", "GGS-SES-0011")
            .arg(&list)
            .technical(format!("no value supplied for the parameters: {list}")),
    )
}

/// The system refused the thread that keeps idle connections alive.
pub fn keep_alive_no_thread(reason: impl std::fmt::Display) -> GgsError {
    let reason = reason.to_string();
    raise(
        error("DataError_KeepAliveNoThread", "GGS-SES-0008")
            .arg(&reason)
            .technical(format!("cannot start the keep-alive thread: {reason}")),
    )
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

pub fn no_provider(id: &str) -> GgsError {
    raise(
        error("DataError_NoProvider", "GGS-CONN-0007")
            .arg(id)
            .technical(format!("No provider is registered for '{id}'.")),
    )
}

pub fn no_server_info() -> GgsError {
    raise(error("DataError_NoServerInfo", "GGS-CONN-0008"))
}

// ---- importing a connection string ---------------------------------------------------------

/// The engine has no reader of connection strings.
pub fn import_not_supported() -> GgsError {
    raise(error("DataError_ImportNotSupported", "GGS-CONN-0009"))
}

/// The text breaks the `keyword=value;` form at byte `offset`.
pub fn import_malformed(offset: usize) -> GgsError {
    raise(
        error("DataError_ImportMalformed", "GGS-CONN-0010")
            .arg(offset)
            .technical(format!(
                "The connection string is malformed at position {offset}: expected keyword=value."
            )),
    )
}

/// Nothing in the text fills a field.
pub fn import_nothing_recognised() -> GgsError {
    raise(error("DataError_ImportNothingRecognised", "GGS-CONN-0011"))
}

/// Several engines read the text and none of them is the one chosen; `engines` names them.
pub fn import_ambiguous(engines: &str) -> GgsError {
    raise(
        error("DataError_ImportAmbiguous", "GGS-CONN-0012")
            .arg(engines)
            .technical(format!("The connection string could belong to {engines}.")),
    )
}

pub fn command_timed_out(seconds: u32) -> GgsError {
    let mut detail = error("DataError_CommandTimedOut", "GGS-SES-0007")
        .severity(ErrorSeverity::Warning)
        .arg(seconds)
        .technical(format!(
            "The command did not finish within {seconds} seconds and was cancelled."
        ));
    detail.sql_state = Some(crate::cancel::TIMEOUT_SQLSTATE.into());
    raise(detail)
}

// ---- routine debugger ----------------------------------------------------------------------

pub fn debugger_bad_routine_id(id: &str) -> GgsError {
    raise(
        error("Debugger_Error_BadRoutineId", "GGS-DBG-0001")
            .arg(id)
            .technical(format!("not a routine id: {id}")),
    )
}

/// The server answered a debugger request with nothing (`what` names the request).
pub fn debugger_no_answer(what: &str) -> GgsError {
    raise(
        error("Debugger_Error_NoAnswer", "GGS-DBG-0002")
            .arg(what)
            .technical(format!("no answer from: {what}")),
    )
}

pub fn debugger_session_ended() -> GgsError {
    raise(error("Debugger_Error_SessionEnded", "GGS-DBG-0003"))
}

pub fn debugger_no_statement_at(line: i64) -> GgsError {
    raise(error("Debugger_Error_NoStatementAt", "GGS-DBG-0004").arg(line))
}

pub fn debugger_cursor_not_open(line: i64) -> GgsError {
    raise(error("Debugger_Error_CursorNotOpen", "GGS-DBG-0005").arg(line))
}

pub fn debugger_routine_ended() -> GgsError {
    raise(error("Debugger_Error_RoutineEnded", "GGS-DBG-0006").severity(ErrorSeverity::Information))
}

pub fn debugger_stopped() -> GgsError {
    raise(error("Debugger_Error_Stopped", "GGS-DBG-0007").severity(ErrorSeverity::Warning))
}

pub fn debugger_source_unreadable() -> GgsError {
    raise(error("Debugger_Error_SourceUnreadable", "GGS-DBG-0008"))
}

pub fn debugger_cannot_listen(address: &str, reason: &str) -> GgsError {
    raise(
        error("Debugger_Error_CannotListen", "GGS-DBG-0009")
            .arg(address)
            .arg(reason)
            .technical(format!("cannot listen on {address}: {reason}")),
    )
}

pub fn debugger_attach_timeout(host: &str, port: u16) -> GgsError {
    raise(
        error("Debugger_Error_AttachTimeout", "GGS-DBG-0010")
            .arg(host)
            .arg(port)
            .remediation("Debugger_Remediation_CallbackHost"),
    )
}

/// The debugger's wire conversation failed (`reason` is the protocol's own text).
pub fn debugger_protocol(reason: impl std::fmt::Display) -> GgsError {
    let reason = reason.to_string();
    raise(
        error("Debugger_Error_Protocol", "GGS-DBG-0011")
            .arg(&reason)
            .technical(format!("JDWP: {reason}")),
    )
}

pub fn debugger_cursor_too_large(line: i64, rows: usize) -> GgsError {
    raise(
        error("Debugger_Error_CursorTooLarge", "GGS-DBG-0012")
            .arg(line)
            .arg(rows),
    )
}

pub fn debugger_deposit_refused() -> GgsError {
    raise(error("Debugger_DepositRefused", "GGS-DBG-0013").severity(ErrorSeverity::Warning))
}

/// A statement of the emulated run failed at `line`.
pub fn debugger_failed_at(line: i64, reason: &GgsError) -> GgsError {
    raise(
        error("Debugger_Error_FailedAt", "GGS-DBG-0014")
            .arg(line)
            .arg(reason)
            .technical(format!("line {line}: {reason}")),
    )
}

pub fn debugger_bad_bind_address(value: &str) -> GgsError {
    raise(error("Debugger_Error_BadBindAddress", "GGS-DBG-0015").arg(value))
}

/// The system refused a thread the debugger needs (`reason` is the system's text).
pub fn debugger_no_thread(reason: impl std::fmt::Display) -> GgsError {
    let reason = reason.to_string();
    raise(
        error("Debugger_Error_NoThread", "GGS-DBG-0017")
            .arg(&reason)
            .technical(format!("cannot start a debugger thread: {reason}")),
    )
}

/// The failure as the debugger shows it: a coded error as it is, any other wrapped in a coded
/// detail that keeps its text.
pub fn debugger_detail(error: &GgsError) -> ErrorDetail {
    match error {
        GgsError::Detailed(detail) => (**detail).clone(),
        other => {
            let mut detail = self::error("Debugger_Error_Failed", "GGS-DBG-0016")
                .arg(other)
                .technical(other.to_string());
            if let GgsError::Database { sql_state, .. } = other {
                detail.sql_state = sql_state.clone();
            }
            detail
        }
    }
}

// ---- administration ------------------------------------------------------------------------

/// No catalogue view the connected user can see lists `account`'s roles ("Copy user").
pub fn role_memberships_unreadable(account: &str, cause: impl std::fmt::Display) -> GgsError {
    raise(
        error("DataError_RoleMembershipsUnreadable", "GGS-ADM-0201")
            .arg(account)
            .technical(format!("The roles of {account} cannot be read: {cause}")),
    )
}
