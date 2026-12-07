//! Runs SQL for an MCP client under its powers: classifies it ([`gogosql_sql::mcp_guard`]),
//! refuses what the powers or the procedure rule do not allow, and runs what reads inside a
//! read-only transaction (rolled back) so a function cannot write behind the classifier's back.
//! Oracle functions declared `PRAGMA AUTONOMOUS_TRANSACTION` escape such a transaction and are
//! refused after reading their source. ODBC has no portable read-only transaction: the
//! connection is switched to `SQL_MODE_READ_ONLY` for the read, and whether the driver honoured
//! it is kept for the settings page ([`odbc_read_only_reports`]). A Guard (Proxy) in front of
//! [`Session`].

use crate::{CommandOptions, DriverConnection, DriverResult, Session};
use gogosql_abstractions::{CancellationToken, GgsResult, McpPower, McpPowers};
use gogosql_sql::mcp_guard::{McpEngine, Refusal, Requirement};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

/// What the caller grants.
#[derive(Debug, Clone, Copy)]
pub struct McpGrant {
    pub powers: McpPowers,
    pub allow_procedures: bool,
}

/// A refusal in words an MCP client can act on; `name` turns a power into its label.
pub fn refusal_text(refusal: &Refusal, name: impl Fn(McpPower) -> String) -> String {
    match refusal {
        Refusal::Unrecognised(word) => format!(
            "Refused: the statement starting with '{word}' is not recognised, and unrecognised statements are never run."
        ),
        Refusal::Procedure => "Refused: running stored procedures, anonymous blocks or dynamic SQL is not allowed (the user has not enabled \"Allow executing write procedures\").".into(),
        Refusal::Missing(powers) => format!(
            "Refused: this needs the power{} {} which the user has not granted.",
            if powers.len() > 1 { "s" } else { "" },
            powers
                .iter()
                .map(|p| format!("\"{}\"", name(*p)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The engine of a session.
pub fn engine_of(session: &Session) -> McpEngine {
    McpEngine::from_provider(session.provider().id().as_str())
}

/// Classifies `sql` for a session. On SQL Server a name alone at the start of a batch is looked
/// up in the catalog: a procedure (types P, X, PC, RF) stays a procedure call, anything else (or
/// a failed lookup) is an unrecognised statement, refused in every mode.
pub fn classify(session: &Session, sql: &str) -> Requirement {
    let engine = engine_of(session);
    let mut req =
        gogosql_sql::mcp_guard::classify(sql, engine, session.dialect().splitter_options());
    if engine == McpEngine::SqlServer && !req.bare_calls.is_empty() {
        req.resolve_bare_calls(|name| {
            let sql = format!(
                "SELECT o.type FROM sys.all_objects o WHERE o.object_id = OBJECT_ID(N'{}')",
                name.replace('\'', "''")
            );
            // A catalogue read: the user's open cursors stay open.
            let (_, rows) = session.with_reader(|c| c.query(&sql, &[])).ok()?;
            Some(
                rows.first()
                    .and_then(|r| r.first())
                    .is_some_and(|t| matches!(t.to_string().trim(), "P" | "X" | "PC" | "RF")),
            )
        });
    }
    req
}

/// Classifies `sql` for a session and checks it against the grant.
pub fn check(session: &Session, sql: &str, grant: McpGrant) -> Result<Requirement, Refusal> {
    let req = classify(session, sql);
    req.check(grant.powers, grant.allow_procedures, engine_of(session))?;
    Ok(req)
}

/// What the ODBC drivers answered when asked for `SQL_MODE_READ_ONLY`, by connection name:
/// `true` when the driver reported the mode as set.
fn odbc_reports() -> &'static Mutex<BTreeMap<String, bool>> {
    static REPORTS: OnceLock<Mutex<BTreeMap<String, bool>>> = OnceLock::new();
    REPORTS.get_or_init(Mutex::default)
}

/// Whether each ODBC connection's driver honoured the read-only access mode on its last MCP
/// read, for the note of the settings page.
pub fn odbc_read_only_reports() -> Vec<(String, bool)> {
    odbc_reports()
        .lock()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), *v)).collect())
        .unwrap_or_default()
}

/// The statements that open and close a wrapper transaction, run in order.
type Wrapper = (&'static [&'static str], &'static [&'static str]);

/// The statements that open and close a transaction rolled back after a locking read: the
/// locks are released and whatever a function did is undone, without the read-only mode that
/// several engines refuse locks under.
fn rollback_wrapper(engine: McpEngine) -> Option<Wrapper> {
    match engine {
        McpEngine::PostgreSql => Some((&["START TRANSACTION"], &["ROLLBACK"])),
        // The client character set is pinned first: a multi-byte set such as gbk would make the
        // server read backslashes the guard read otherwise.
        McpEngine::MySql => Some((&["SET NAMES utf8mb4", "START TRANSACTION"], &["ROLLBACK"])),
        McpEngine::Oracle => Some((&["SET TRANSACTION READ WRITE"], &["ROLLBACK"])),
        McpEngine::SqlServer => Some((&["BEGIN TRANSACTION"], &["IF @@TRANCOUNT > 0 ROLLBACK"])),
        McpEngine::Sqlite | McpEngine::DuckDb => Some((&["BEGIN TRANSACTION"], &["ROLLBACK"])),
        McpEngine::Odbc | McpEngine::Other => None,
    }
}

/// The statements that open and close a read-only transaction on an engine: the server enforces
/// the read-only mode whatever the classifier missed (defense in depth).
fn read_only_wrapper(engine: McpEngine) -> Option<Wrapper> {
    match engine {
        McpEngine::PostgreSql => Some((&["START TRANSACTION READ ONLY"], &["ROLLBACK"])),
        McpEngine::MySql => Some((
            &["SET NAMES utf8mb4", "START TRANSACTION READ ONLY"],
            &["ROLLBACK"],
        )),
        McpEngine::Oracle => Some((&["SET TRANSACTION READ ONLY"], &["ROLLBACK"])),
        // No read-only transactions: whatever a function did is rolled back.
        McpEngine::SqlServer => Some((&["BEGIN TRANSACTION"], &["IF @@TRANCOUNT > 0 ROLLBACK"])),
        // SQLite refuses every write while `query_only` is on; switched off again on close.
        McpEngine::Sqlite => Some((
            &["BEGIN TRANSACTION", "PRAGMA query_only = ON"],
            &["PRAGMA query_only = OFF", "ROLLBACK"],
        )),
        // DuckDB has no per-transaction read-only mode: whatever ran is rolled back.
        McpEngine::DuckDb => Some((&["BEGIN TRANSACTION"], &["ROLLBACK"])),
        McpEngine::Odbc | McpEngine::Other => None,
    }
}

/// Runs SQL that [`check`] accepted. Statements that only read run in a read-only transaction
/// that is rolled back; `max_rows` bounds each result set (zero = unlimited).
pub fn run(
    session: &Session,
    sql: &str,
    req: &Requirement,
    max_rows: usize,
    cancel: &CancellationToken,
) -> GgsResult<Vec<DriverResult>> {
    let engine = engine_of(session);
    let read = req.is_read();
    if read && engine == McpEngine::Oracle {
        session.with_reader(|conn| refuse_autonomous(conn, req))?;
    }
    let wrapper = if read {
        read_only_wrapper(engine)
    } else if req.row_lock && !req.writes() {
        rollback_wrapper(engine)
    } else {
        None
    };
    // ODBC: the driver's read-only access mode, where it has one.
    let odbc_read_only = read && engine == McpEngine::Odbc;
    let statements = session.dialect().split(sql);
    let name = session.descriptor().display_name.clone();
    let work = |conn: &mut dyn DriverConnection| {
        // Read while the gate is held: a script cannot begin a transaction in between.
        let in_transaction = session.in_transaction();
        if wrapper.is_some() && in_transaction {
            return Err(crate::errors::mcp_transaction_open());
        }
        let options = CommandOptions {
            max_rows,
            timeout_seconds: COMMAND_TIMEOUT_SECONDS,
            in_transaction: in_transaction || wrapper.is_some(),
            ..CommandOptions::default()
        };
        if odbc_read_only {
            let honoured = conn.set_read_only(true).ok().flatten().unwrap_or(false);
            if let Ok(mut m) = odbc_reports().lock() {
                m.insert(name.clone(), honoured);
            }
        }
        if let Some((open, close)) = wrapper {
            for step in open {
                if let Err(error) = conn.run(step, &[], &CommandOptions::default(), cancel) {
                    // Half open: closed (or the connection dropped) before reporting.
                    if close_wrapper(conn, close).is_err() {
                        session.discard_connection();
                    }
                    return Err(error);
                }
            }
        }
        let mut out = Vec::new();
        let mut outcome = Ok(());
        for statement in &statements {
            match conn.run(&statement.text, &[], &options, cancel) {
                Ok((results, _)) => out.extend(results),
                Err(e) => {
                    outcome = Err(e);
                    break;
                }
            }
        }
        if let Some((_, close)) = wrapper
            && let Err(error) = close_wrapper(conn, close)
        {
            // The wrapper's transaction may still be open on the user's connection: it is
            // never reused; the next use reconnects (closing it rolls the transaction back).
            session.discard_connection();
            if outcome.is_ok() {
                return Err(error);
            }
        }
        if odbc_read_only && let Err(error) = conn.set_read_only(false) {
            // Left read-only, the user's connection would refuse the user's next write for no
            // visible reason: it is never reused, whatever the read's outcome.
            session.discard_connection();
            if outcome.is_ok() {
                return Err(error);
            }
        }
        outcome.map(|()| out)
    };
    // Reads leave the user's cursors alone; anything else may write, so they close first.
    if read {
        session.with_read_connection(cancel, work)
    } else {
        session.with_connection_cancellable(cancel, work)
    }
}

/// How long one statement an MCP client asked for may run (SQL, grid writes).
pub const COMMAND_TIMEOUT_SECONDS: u32 = 120;

/// How long the statement that ends a wrapper may take.
const CLOSE_TIMEOUT_SECONDS: u32 = 10;

/// Ends a wrapper's transaction. It runs with a token of its own, never the work's: after a
/// cancel the ROLLBACK must still reach the server, or the read-only (or open) transaction
/// would stay on the user's connection.
fn close_wrapper(conn: &mut dyn DriverConnection, close: &[&str]) -> GgsResult<()> {
    let options = CommandOptions {
        timeout_seconds: CLOSE_TIMEOUT_SECONDS,
        ..CommandOptions::default()
    };
    // Every step runs even after one fails; the first error is reported.
    let mut outcome = Ok(());
    for step in close {
        if let Err(error) = conn.run(step, &[], &options, &CancellationToken::none())
            && outcome.is_ok()
        {
            outcome = Err(error);
        }
    }
    outcome
}

/// Opens a private connection of the session for a long read (an export) that must not write:
/// a read-only transaction is opened on it (on ODBC the driver's read-only mode is asked for).
/// Nothing is ever committed on it: the transaction ends with the connection.
pub fn open_read_only(
    session: &Session,
    req: &Requirement,
    cancel: &CancellationToken,
) -> GgsResult<Box<dyn DriverConnection>> {
    let engine = engine_of(session);
    let mut conn = session.open_private_connection(cancel)?;
    if engine == McpEngine::Oracle {
        refuse_autonomous(conn.as_mut(), req)?;
    }
    if let Some((open, _)) = read_only_wrapper(engine) {
        for step in open {
            conn.run(step, &[], &CommandOptions::default(), cancel)?;
        }
    } else if engine == McpEngine::Odbc {
        let _ = conn.set_read_only(true);
    }
    Ok(conn)
}

/// Refuses an Oracle routine (or the package it lives in) declared with
/// `PRAGMA AUTONOMOUS_TRANSACTION`: it commits on its own, outside the read-only transaction.
/// Every name the statements mention is checked, not only bracketed calls (Oracle calls a
/// parameterless function written bare), and so is everything those names depend on, so a view
/// selecting such a function is refused too.
fn refuse_autonomous(conn: &mut dyn DriverConnection, req: &Requirement) -> GgsResult<()> {
    let mut names: Vec<String> = req
        .functions
        .iter()
        .chain(&req.names)
        .flat_map(|f| f.split('.'))
        .filter(|p| !p.is_empty())
        .map(|p| format!("'{}'", p.trim_matches('"').replace('\'', "''")))
        .collect();
    names.sort();
    names.dedup();
    // Oracle takes at most 1000 items in an IN list.
    for chunk in names.chunks(500) {
        let list = chunk.join(", ");
        let sql = format!(
            "SELECT DISTINCT s.name FROM all_source s \
             WHERE s.type IN ('FUNCTION', 'PROCEDURE', 'PACKAGE BODY', 'TYPE BODY', 'TRIGGER') \
             AND REGEXP_LIKE(s.text, 'PRAGMA\\s+AUTONOMOUS_TRANSACTION', 'i') \
             AND (s.name IN ({list}) OR s.name IN ( \
                 SELECT d.referenced_name FROM all_dependencies d \
                 START WITH d.name IN ({list}) \
                 CONNECT BY NOCYCLE PRIOR d.referenced_name = d.name \
                 AND PRIOR d.referenced_owner = d.owner))"
        );
        let (_, rows) = conn.query(&sql, &[])?;
        if let Some(row) = rows.first() {
            let name = row.first().map(ToString::to_string).unwrap_or_default();
            return Err(crate::errors::mcp_autonomous_transaction(&name));
        }
    }
    Ok(())
}

/// Classifies, checks and runs in one call.
pub fn run_checked(
    session: &Session,
    sql: &str,
    grant: McpGrant,
    max_rows: usize,
    cancel: &CancellationToken,
    name: impl Fn(McpPower) -> String,
) -> Result<Vec<DriverResult>, String> {
    let req = check(session, sql, grant).map_err(|r| refusal_text(&r, name))?;
    run(session, sql, &req, max_rows, cancel).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeConnection, FakeServer};

    #[test]
    fn the_wrapper_closes_even_after_a_cancel() {
        let server = FakeServer::new();
        let mut conn = FakeConnection {
            server: server.clone(),
        };
        let cancel = CancellationToken::new();
        cancel.cancel();
        // The work's token refuses at once, as every driver does...
        assert!(
            conn.run("SELECT 1", &[], &CommandOptions::default(), &cancel)
                .is_err()
        );
        // ...but the close still reaches the server, with a bounded timeout.
        close_wrapper(&mut conn, &["ROLLBACK"]).unwrap();
        assert_eq!(server.log(), vec!["ROLLBACK".to_string()]);
        let options = server.last_options.lock().clone().unwrap();
        assert_eq!(options.timeout_seconds, CLOSE_TIMEOUT_SECONDS);
    }
}
