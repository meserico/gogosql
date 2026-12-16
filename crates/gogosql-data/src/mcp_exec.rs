//! Runs SQL for an MCP client under its powers: classifies it ([`gogosql_sql::mcp_guard`]),
//! refuses what the powers or the procedure rule do not allow, and runs what reads inside a
//! read-only transaction (rolled back) so a function cannot write behind the classifier's back.
//! Oracle functions declared `PRAGMA AUTONOMOUS_TRANSACTION` escape such a transaction and are
//! refused after reading their source. ODBC has no portable read-only transaction: the
//! connection is switched to `SQL_MODE_READ_ONLY` for the read, and whether the driver honoured
//! it is kept for the settings page ([`odbc_read_only_reports`]). A Guard (Proxy) in front of
//! [`Session`].

use crate::{CommandOptions, DriverConnection, DriverResult, Session};
use gogosql_abstractions::{CancellationToken, GgsResult, McpPower, McpPowers, Value};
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
            let rows = session
                .with_reader(|c| catalog_rows(c, &sql, &CancellationToken::none()))
                .ok()?;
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
        // server read backslashes the guard read otherwise. The user's set is put back on close
        // ([`session_settings_restore`]).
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
        // SQLite refuses every write while `query_only` is on; its value from before the read
        // is put back on close ([`session_settings_restore`]).
        McpEngine::Sqlite => Some((
            &["BEGIN TRANSACTION", "PRAGMA query_only = ON"],
            &["ROLLBACK"],
        )),
        // DuckDB has no per-transaction read-only mode: whatever ran is rolled back.
        McpEngine::DuckDb => Some((&["BEGIN TRANSACTION"], &["ROLLBACK"])),
        McpEngine::Odbc | McpEngine::Other => None,
    }
}

/// What a wrapper changes on the user's connection beyond its transaction, read before it opens
/// so its close puts it back: MySQL's client character set and collation (changed by
/// `SET NAMES`), SQLite's `query_only` (on for a connection tagged read-only, which must stay
/// on). Returns the statements that restore them, run after the wrapper's own close.
fn session_settings_restore(
    conn: &mut dyn DriverConnection,
    engine: McpEngine,
    wrapper: Wrapper,
) -> GgsResult<Vec<String>> {
    let (open, _) = wrapper;
    let first_value = |conn: &mut dyn DriverConnection, sql: &str| -> GgsResult<Vec<Value>> {
        let rows = catalog_rows(conn, sql, &CancellationToken::none())?;
        Ok(rows.into_iter().next().unwrap_or_default())
    };
    match engine {
        McpEngine::MySql if open.iter().any(|s| s.starts_with("SET NAMES")) => {
            let row = first_value(
                conn,
                "SELECT @@character_set_client, @@character_set_connection, \
                 @@character_set_results, @@collation_connection",
            )?;
            Ok(mysql_charset_restore(&row).into_iter().collect())
        }
        McpEngine::Sqlite => {
            let row = first_value(conn, "PRAGMA query_only")?;
            Ok(vec![sqlite_query_only_restore(row.first())])
        }
        _ => Ok(Vec::new()),
    }
}

/// The `SET` that puts MySQL's character set variables back, from
/// `@@character_set_client, @@character_set_connection, @@character_set_results,
/// @@collation_connection`; `None` when the row is not what was asked for.
fn mysql_charset_restore(row: &[Value]) -> Option<String> {
    let [client, connection, results, collation] = row else {
        return None;
    };
    let literal = |v: &Value| match v {
        Value::Null => "NULL".to_string(),
        other => format!("'{}'", other.to_string().replace('\'', "''")),
    };
    // The collation comes last: setting `character_set_connection` resets it to that set's
    // default collation.
    Some(format!(
        "SET character_set_client = {}, character_set_connection = {}, \
         character_set_results = {}, collation_connection = {}",
        literal(client),
        literal(connection),
        literal(results),
        literal(collation)
    ))
}

/// The pragma that puts SQLite's `query_only` back to what it was (off when unknown).
fn sqlite_query_only_restore(value: Option<&Value>) -> String {
    let on = value.is_some_and(|v| matches!(v.to_string().trim(), "1" | "true" | "on" | "ON"));
    format!("PRAGMA query_only = {}", if on { "ON" } else { "OFF" })
}

/// Runs SQL that [`check`] accepted. Statements that only read run in a read-only transaction
/// that is rolled back; `max_rows` bounds each result set (zero = unlimited).
///
/// The session owns the transaction state: a wrapper is never opened while the user (or an
/// earlier MCP `BEGIN`) has a transaction open on the connection, because its `ROLLBACK` would
/// end that transaction too; such a read is refused (GGS-MCP-0001). Every statement run
/// without a wrapper (writes, transaction control, ODBC reads) goes through
/// [`Session::run_tracked`], like the editor's: manual-commit mode begins a transaction first
/// and `BEGIN` / `COMMIT` / `ROLLBACK` move the pending indicator.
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
        session.with_reader(|conn| refuse_autonomous(conn, req, cancel))?;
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
    let dialect = session.dialect();
    let statements = dialect.split_script(sql).statements;
    let name = session.descriptor().display_name.clone();
    let work = |conn: &mut dyn DriverConnection| {
        // Read while the gate is held: a script cannot begin a transaction in between.
        if wrapper.is_some() && session.in_transaction() {
            return Err(crate::errors::mcp_transaction_open());
        }
        let options = CommandOptions {
            max_rows,
            timeout_seconds: COMMAND_TIMEOUT_SECONDS,
            in_transaction: wrapper.is_some(),
            ..CommandOptions::default()
        };
        if odbc_read_only {
            let honoured = conn.set_read_only(true).ok().flatten().unwrap_or(false);
            if let Ok(mut m) = odbc_reports().lock() {
                m.insert(name.clone(), honoured);
            }
        }
        let mut close: Vec<String> = Vec::new();
        if let Some(w @ (open, static_close)) = wrapper {
            close.extend(static_close.iter().map(ToString::to_string));
            close.extend(session_settings_restore(conn, engine, w)?);
            // The wrapper's own transaction: a driver that commits on its own outside a
            // transaction (Oracle) must not commit `SET TRANSACTION` away.
            let open_options = CommandOptions {
                in_transaction: true,
                ..CommandOptions::default()
            };
            for step in open {
                if let Err(error) = conn.run(step, &[], &open_options, cancel) {
                    // Half open: closed (or the connection dropped) before reporting.
                    if close_wrapper(conn, &close).is_err() {
                        session.discard_connection();
                    }
                    return Err(error);
                }
            }
        }
        let mut out = Vec::new();
        let mut outcome = Ok(());
        for statement in &statements {
            let step = if wrapper.is_some() {
                conn.run(&statement.text, &[], &options, cancel)
                    .map(|(results, _)| results)
            } else {
                session.run_tracked(conn, dialect.as_ref(), statement, &options, cancel)
            };
            match step {
                Ok(results) => out.extend(results),
                Err(e) => {
                    outcome = Err(e);
                    break;
                }
            }
        }
        if wrapper.is_none() {
            session.sync_transaction_with_server(conn);
        }
        if wrapper.is_some()
            && let Err(error) = close_wrapper(conn, &close)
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

/// The bound on a catalogue read the guard makes before running anything (a bare SQL Server
/// name, Oracle's autonomous-transaction check, the settings a wrapper restores): every MCP
/// statement is bounded, its checks included.
const CATALOG_TIMEOUT_SECONDS: u32 = 30;

/// The first row set of a guard's catalogue read, bounded by [`CATALOG_TIMEOUT_SECONDS`] and
/// the caller's cancel.
fn catalog_rows(
    conn: &mut dyn DriverConnection,
    sql: &str,
    cancel: &CancellationToken,
) -> GgsResult<Vec<Vec<Value>>> {
    let options = CommandOptions {
        timeout_seconds: CATALOG_TIMEOUT_SECONDS,
        ..CommandOptions::default()
    };
    let (results, _) = conn.run(sql, &[], &options, cancel)?;
    Ok(results
        .into_iter()
        .find_map(|r| match r {
            DriverResult::Rows { rows, .. } => Some(rows),
            _ => None,
        })
        .unwrap_or_default())
}

/// Ends a wrapper's transaction. It runs with a token of its own, never the work's: after a
/// cancel the ROLLBACK must still reach the server, or the read-only (or open) transaction
/// would stay on the user's connection.
fn close_wrapper(conn: &mut dyn DriverConnection, close: &[impl AsRef<str>]) -> GgsResult<()> {
    let options = CommandOptions {
        timeout_seconds: CLOSE_TIMEOUT_SECONDS,
        ..CommandOptions::default()
    };
    // Every step runs even after one fails; the first error is reported.
    let mut outcome = Ok(());
    for step in close {
        if let Err(error) = conn.run(step.as_ref(), &[], &options, &CancellationToken::none())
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
        refuse_autonomous(conn.as_mut(), req, cancel)?;
    }
    if let Some((open, _)) = read_only_wrapper(engine) {
        // Never committed by a driver that commits outside a transaction (Oracle).
        let options = CommandOptions {
            in_transaction: true,
            ..CommandOptions::default()
        };
        for step in open {
            conn.run(step, &[], &options, cancel)?;
        }
    } else if engine == McpEngine::Odbc {
        let _ = conn.set_read_only(true);
    }
    Ok(conn)
}

/// Oracle packages whose wrapped bodies are known not to commit on their own: the language's
/// own packages every routine depends on, and pure utilities. Any other wrapped unit is refused.
const ORACLE_WRAPPED_ALLOWED: &[&str] = &[
    "STANDARD",
    "DBMS_STANDARD",
    "SYS_STUB_FOR_PURITY_ANALYSIS",
    "PLITBLM",
    "DBMS_OUTPUT",
    "DBMS_ASSERT",
    "DBMS_RANDOM",
    "DBMS_UTILITY",
    "DBMS_DB_VERSION",
    "UTL_RAW",
    "UTL_I18N",
    "UTL_ENCODE",
    "UTL_MATCH",
    "UTL_URL",
];

/// The dictionary query that finds, among `list` (quoted names) and everything they depend on,
/// a routine that may commit on its own: one declared `PRAGMA AUTONOMOUS_TRANSACTION`, or one
/// whose source is wrapped (obfuscated), which hides the pragma (fail closed), unless it is an
/// Oracle package known not to commit. The dependency walk stops at the `SYS` schema: what it
/// reaches there is checked itself, never what it depends on in turn.
fn autonomous_query(list: &str) -> String {
    let allowed = ORACLE_WRAPPED_ALLOWED
        .iter()
        .map(|n| format!("'{n}'"))
        .collect::<Vec<_>>()
        .join(", ");
    // The routines are found first (by name, then the dependency walk), and only their own
    // source lines are read: matching the source of the whole dictionary against the patterns
    // first made the check scan every line the user can see.
    format!(
        "WITH n AS (SELECT /*+ MATERIALIZE */ DISTINCT owner, name FROM ( \
             SELECT o.owner, o.object_name AS name FROM all_objects o \
             WHERE o.object_name IN ({list}) \
             UNION ALL \
             SELECT d.referenced_owner, d.referenced_name FROM all_dependencies d \
             START WITH d.name IN ({list}) \
             CONNECT BY NOCYCLE PRIOR d.referenced_name = d.name \
             AND PRIOR d.referenced_owner = d.owner \
             AND PRIOR d.referenced_owner <> 'SYS')) \
         SELECT DISTINCT s.owner || '.' || s.name FROM all_source s \
         JOIN n ON s.owner = n.owner AND s.name = n.name \
         WHERE s.type IN ('FUNCTION', 'PROCEDURE', 'PACKAGE BODY', 'TYPE BODY', 'TRIGGER') \
         AND (REGEXP_LIKE(s.text, 'PRAGMA\\s+AUTONOMOUS_TRANSACTION', 'i') \
              OR (s.line = 1 AND REGEXP_LIKE(s.text, '\\swrapped(\\s|$)', 'i') \
                  AND NOT (s.owner = 'SYS' AND s.name IN ({allowed}))))"
    )
}

/// Refuses an Oracle routine (or the package it lives in) declared with
/// `PRAGMA AUTONOMOUS_TRANSACTION`: it commits on its own, outside the read-only transaction.
/// Every name the statements mention is checked, not only bracketed calls (Oracle calls a
/// parameterless function written bare), and so is everything those names depend on, so a view
/// selecting such a function is refused too. A wrapped routine, whose source cannot be read, is
/// refused as well. Names are compared as the dictionary stores them: a quoted lower-case
/// routine (`"evil"`) is looked up as written.
fn refuse_autonomous(
    conn: &mut dyn DriverConnection,
    req: &Requirement,
    cancel: &CancellationToken,
) -> GgsResult<()> {
    let mut names: Vec<String> = req
        .functions
        .iter()
        .chain(&req.names)
        .flat_map(|f| f.split('.'))
        .filter(|p| !p.is_empty())
        .map(|p| format!("'{}'", p.replace('\'', "''")))
        .collect();
    names.sort();
    names.dedup();
    // Oracle takes at most 1000 items in an IN list.
    for chunk in names.chunks(500) {
        let rows = catalog_rows(conn, &autonomous_query(&chunk.join(", ")), cancel)?;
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
    use crate::testing::{FakeConnection, FakeProvider, FakeServer, descriptor};
    use gogosql_abstractions::McpMode;
    use std::sync::Arc;

    fn admin() -> McpGrant {
        McpGrant {
            powers: McpMode::Administrator.preset(),
            allow_procedures: false,
        }
    }

    fn mcp(session: &Session, sql: &str) -> Result<Vec<DriverResult>, String> {
        run_checked(session, sql, admin(), 10, &CancellationToken::new(), |p| {
            format!("{p:?}")
        })
    }

    fn open_as(id: &'static str, read_only: bool) -> (Arc<FakeProvider>, Session) {
        let provider = FakeProvider::as_engine(id);
        let session = Session::new(provider.clone(), descriptor(read_only));
        session.open(&CancellationToken::none()).unwrap();
        provider.server.log.lock().clear();
        (provider, session)
    }

    #[test]
    fn an_mcp_begin_is_followed_and_a_later_read_is_refused() {
        let (provider, s) = open_as("postgresql", false);
        mcp(&s, "BEGIN").unwrap();
        mcp(&s, "UPDATE t SET a = 1").unwrap();
        assert!(
            s.has_pending_transaction(),
            "the MCP BEGIN opened a transaction"
        );
        let refused = mcp(&s, "SELECT a FROM t").unwrap_err();
        assert!(refused.contains("transaction is open"), "{refused}");
        assert!(
            !provider.server.log().iter().any(|l| l.contains("ROLLBACK")),
            "nothing may end the open transaction: {:?}",
            provider.server.log()
        );
        mcp(&s, "COMMIT").unwrap();
        assert!(!s.has_pending_transaction());
        mcp(&s, "SELECT a FROM t").expect("a read once the transaction is over");
    }

    #[test]
    fn manual_commit_mode_applies_to_mcp_writes() {
        let (provider, s) = open_as("postgresql", false);
        s.set_auto_commit(false).unwrap();
        mcp(&s, "UPDATE t SET a = 1").unwrap();
        assert_eq!(
            provider.server.log(),
            vec!["BEGIN".to_string(), "UPDATE t SET a = 1".to_string()]
        );
        assert!(s.has_pending_transaction());
        assert!(
            provider
                .server
                .last_options
                .lock()
                .clone()
                .unwrap()
                .in_transaction
        );
    }

    #[test]
    fn a_read_only_sqlite_connection_keeps_query_only_after_an_mcp_read() {
        let (provider, s) = open_as("sqlite", true);
        provider.server.respond(|sql, _| {
            if sql == "PRAGMA query_only" {
                Ok((
                    vec![DriverResult::Rows {
                        columns: Vec::new(),
                        rows: vec![vec![Value::Int(1)]],
                        truncated: false,
                        describes_source: false,
                    }],
                    vec![],
                ))
            } else {
                crate::testing::default_handler(sql, &[])
            }
        });
        mcp(&s, "SELECT a FROM t").unwrap();
        let log = provider.server.log();
        assert_eq!(
            log.last().map(String::as_str),
            Some("PRAGMA query_only = ON"),
            "{log:?}"
        );
        assert!(
            !log.iter().any(|l| l == "PRAGMA query_only = OFF"),
            "{log:?}"
        );
    }

    #[test]
    fn mysql_character_sets_are_put_back() {
        let set = mysql_charset_restore(&[
            Value::Text("latin1".into()),
            Value::Text("latin1".into()),
            Value::Null,
            Value::Text("latin1_swedish_ci".into()),
        ])
        .unwrap();
        assert_eq!(
            set,
            "SET character_set_client = 'latin1', character_set_connection = 'latin1', \
             character_set_results = NULL, collation_connection = 'latin1_swedish_ci'"
        );
        assert!(mysql_charset_restore(&[]).is_none());
        assert_eq!(sqlite_query_only_restore(None), "PRAGMA query_only = OFF");
    }

    #[test]
    fn a_discarded_connection_reports_the_lost_transaction() {
        let (_, s) = open_as("postgresql", false);
        mcp(&s, "BEGIN").unwrap();
        s.with_connection(|_| {
            s.discard_connection();
            Ok(())
        })
        .unwrap();
        // Any use is refused with the report, and none takes it from the user...
        for _ in 0..2 {
            let error = s.with_connection(|_| Ok(())).unwrap_err();
            assert!(error.to_string().contains("TransactionLost"), "{error}");
        }
        assert!(s.has_lost_transaction());
        // ...whose own Rollback delivers it; the next use reconnects.
        let error = s.rollback().unwrap_err();
        assert!(error.to_string().contains("TransactionLost"), "{error}");
        s.with_connection(|_| Ok(()))
            .expect("reopened after the report");
    }

    /// Audit cycle 13: a wrapped routine hides its pragma, so it is refused; quoted names are
    /// looked up in the case they were written.
    #[test]
    fn oracle_wrapped_and_quoted_routines_are_refused() {
        let (provider, s) = open_as("oracle", false);
        provider.server.respond(|sql, _| {
            // A dictionary holding one wrapped routine, `APP.evil`.
            if sql.contains("all_source") {
                let found = sql.contains("wrapped") && sql.contains("'evil'");
                Ok((
                    vec![DriverResult::Rows {
                        columns: Vec::new(),
                        rows: if found {
                            vec![vec![Value::Text("APP.evil".into())]]
                        } else {
                            Vec::new()
                        },
                        truncated: false,
                        describes_source: false,
                    }],
                    vec![],
                ))
            } else {
                crate::testing::default_handler(sql, &[])
            }
        });
        let grant = McpGrant {
            powers: McpMode::ReadWrite.preset(),
            allow_procedures: false,
        };
        let run = |sql: &str| {
            run_checked(&s, sql, grant, 10, &CancellationToken::new(), |p| {
                format!("{p:?}")
            })
        };
        let refused = run("SELECT \"evil\"(1) FROM dual").unwrap_err();
        assert!(refused.contains("evil"), "{refused}");
        assert!(
            !provider
                .server
                .log()
                .iter()
                .any(|l| l.contains("\"evil\"(1)")),
            "the call never reached the server: {:?}",
            provider.server.log()
        );
        // Unquoted, the name is EVIL, another routine.
        run("SELECT evil(1) FROM dual").expect("EVIL is not the wrapped routine");
        let query = autonomous_query("'X'");
        assert!(query.contains("wrapped") && query.contains("'STANDARD'"));
    }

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
