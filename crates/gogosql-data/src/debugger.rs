//! Routine debugging (step through a stored function or procedure on the server).
//!
//! Strategy: [`RoutineDebugger`] is the engine's debugging protocol, reached through
//! [`crate::DatabaseProvider::debugger`]: PostgreSQL through the `pldbgapi` extension of
//! pldebugger, Oracle through `DBMS_DEBUG_JDWP` ([`oracle`], speaking JDWP), and MySQL/MariaDB
//! and SQL Server, which have no server interface, through a client-side emulation that runs
//! the routine's body statement by statement ([`emulated`]).
//!
//! Two connections take part: the *target* runs the routine and stops at breakpoints, the
//! *proxy* (debugger) connection drives it. [`DebugController`] owns both on their own threads
//! so the UI never blocks: the target's call blocks until the routine ends, and every step of
//! the proxy blocks until the target reaches the next stop.

use crate::driver::{CancelHandle, CommandOptions, DriverConnection, DriverResult};
use crate::information_schema::{int, text};
use gogosql_abstractions::{CancellationToken, ErrorDetail, GgsError, GgsResult, Value};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

pub mod emulated;
pub mod jdwp;
pub mod oracle;

/// Where the target stopped: the routine (engine id, e.g. an oid) and the one-based line of its
/// body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugLocation {
    pub routine_id: String,
    pub line: i64,
    pub routine_name: String,
}

/// One frame of the call stack, innermost first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugFrame {
    pub level: i64,
    pub routine_name: String,
    pub routine_id: String,
    pub line: i64,
    pub arguments: String,
}

/// The kind of a variable of the current frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariableClass {
    Argument,
    Local,
    Other,
}

/// A variable of the current frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugVariable {
    pub name: String,
    pub class: VariableClass,
    pub line: i64,
    pub is_const: bool,
    pub type_name: String,
    /// `None` for NULL.
    pub value: Option<String>,
}

/// Whether a connection can debug, and if not the localization key saying why plus the
/// statement that would fix it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugReadiness {
    Ready,
    Missing {
        reason_key: &'static str,
        hint: Option<String>,
    },
}

/// One debugging conversation on the proxy connection.
pub trait DebugProtocol: Send {
    /// Blocks until the target reaches its first stop.
    fn wait_for_target(&mut self) -> GgsResult<DebugLocation>;
    fn step_into(&mut self) -> GgsResult<DebugLocation>;
    fn step_over(&mut self) -> GgsResult<DebugLocation>;
    fn resume(&mut self) -> GgsResult<DebugLocation>;
    /// Ends the target's call with an error.
    fn abort(&mut self) -> GgsResult<()>;
    fn source(&mut self, routine_id: &str) -> GgsResult<String>;
    fn stack(&mut self) -> GgsResult<Vec<DebugFrame>>;
    fn variables(&mut self) -> GgsResult<Vec<DebugVariable>>;
    /// Changes a variable; `Ok(false)` when the engine refused the value.
    fn deposit(&mut self, variable: &DebugVariable, value: &str) -> GgsResult<bool>;
    fn set_breakpoint(&mut self, routine_id: &str, line: i64) -> GgsResult<()>;
    fn drop_breakpoint(&mut self, routine_id: &str, line: i64) -> GgsResult<()>;
    /// A statement the target runs before the call (Oracle attaches to the debugger here).
    fn target_prelude(&self) -> Option<String> {
        None
    }
    /// A statement the target runs after the call, whatever its outcome.
    fn target_epilogue(&self) -> Option<String> {
        None
    }
    /// Frees a step blocked in the protocol, when the proxy connection's cancel cannot.
    fn interrupt_handle(&self) -> Option<CancelHandle> {
        None
    }
    /// For a self-hosted protocol: what the call returned, once it ended.
    fn take_outcome(&mut self) -> Option<DebugOutcome> {
        None
    }
    /// A key naming a routine across drops and re-creations (PostgreSQL: its qualified name
    /// and argument types), under which its breakpoints are remembered.
    fn routine_key(&mut self, _routine_id: &str) -> Option<String> {
        None
    }
}

/// An engine's debugging protocol.
pub trait RoutineDebugger: Send + Sync {
    /// Whether the server (seen through `conn`) can debug `routine_id`.
    fn readiness(
        &self,
        conn: &mut dyn DriverConnection,
        routine_id: &str,
    ) -> GgsResult<DebugReadiness>;
    /// The identity of the target connection, so the breakpoint fires only there.
    fn target_identity(&self, target: &mut dyn DriverConnection) -> GgsResult<String>;
    /// Arms the proxy: from now on, `routine_id` called on the target stops at its first line.
    /// `call_sql` is the statement the target will run (a self-hosted protocol runs it);
    /// `server_host` is the database host the connection names, when it names one.
    fn prepare(
        &self,
        proxy: Box<dyn DriverConnection>,
        target_identity: &str,
        routine_id: &str,
        call_sql: &str,
        server_host: Option<&str>,
    ) -> GgsResult<Box<dyn DebugProtocol>>;
    /// Whether the protocol runs the call itself on the one connection it gets (no target
    /// connection, no target thread).
    fn self_hosted(&self) -> bool {
        false
    }
    /// Whether the debugger emulates the engine's execution client-side (shown to the user).
    fn is_emulated(&self) -> bool {
        false
    }
    /// The current routine id and source of a routine remembered under a key from
    /// [`DebugProtocol::routine_key`]; `None` when it no longer exists. Where the engine has
    /// no keys, routine ids are their own keys (and the source is read at the first stop:
    /// an empty source here).
    fn resolve_key(
        &self,
        _conn: &mut dyn DriverConnection,
        key: &str,
    ) -> GgsResult<Option<(String, String)>> {
        Ok(Some((key.to_string(), String::new())))
    }
}

/// The debugger of an engine, or the localization key of why there is none.
pub fn for_engine(engine: crate::admin::Engine) -> Result<Arc<dyn RoutineDebugger>, &'static str> {
    use crate::admin::Engine;
    match engine {
        Engine::PostgreSql => Ok(Arc::new(PgDebugger)),
        Engine::SqlServer => Ok(Arc::new(emulated::EmulatedDebugger {
            flavor: emulated::Flavor::SqlServer,
        })),
        Engine::MySql => Ok(Arc::new(emulated::EmulatedDebugger {
            flavor: emulated::Flavor::MySql,
        })),
        Engine::Oracle => Ok(Arc::new(oracle::OracleDebugger)),
        _ => Err("Debugger_Unsupported_Engine"),
    }
}

// ---- PostgreSQL: pldbgapi ------------------------------------------------------------------

/// PostgreSQL through pldebugger's `pldbgapi` (global breakpoint mode, bound to the target's
/// backend pid, so other sessions calling the routine are not stopped).
pub struct PgDebugger;

/// The SQL of the extension check: installed, the plugin preloaded, and whether the preload list
/// can be read at all. `shared_preload_libraries` is superuser-only: `current_setting` raises for
/// other logins (its `missing_ok` does not cover that), while `pg_settings` just leaves the row
/// out.
const PG_READINESS: &str = "SELECT \
     EXISTS (SELECT 1 FROM pg_extension WHERE extname = 'pldbgapi'), \
     EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'pldbgapi'), \
     coalesce(s.setting, '') LIKE '%plugin_debugger%', \
     s.setting IS NOT NULL \
     FROM (SELECT 1) one LEFT JOIN pg_settings s ON s.name = 'shared_preload_libraries'";

fn digits(id: &str) -> GgsResult<&str> {
    let id = id.trim();
    if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
        Ok(id)
    } else {
        Err(crate::errors::debugger_bad_routine_id(id))
    }
}

/// The stable key of a PostgreSQL routine: `schema.name(argument types)`, quoted as
/// `to_regprocedure` reads it.
const PG_KEY_SQL: &str = "SELECT quote_ident(n.nspname) || '.' || quote_ident(p.proname) || '(' || \
     oidvectortypes(p.proargtypes) || ')' \
     FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE p.oid = ";

/// The SQL answering `(oid, source)` of a routine key; a key of digits (saved before keys
/// existed) is an oid. The source is `prosrc`, the text `pldbg_get_source` numbers lines by.
pub fn pg_resolve_sql(key: &str) -> String {
    let oid = match digits(key) {
        Ok(d) => d.to_string(),
        Err(_) => format!("to_regprocedure({})", sql_literal(key)),
    };
    format!("SELECT p.oid::text, p.prosrc FROM pg_proc p WHERE p.oid = {oid}")
}

fn sql_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn first_row(conn: &mut dyn DriverConnection, sql: &str) -> GgsResult<Vec<Value>> {
    let (_, rows) = conn.query(sql, &[])?;
    rows.into_iter()
        .next()
        .ok_or_else(|| crate::errors::debugger_no_answer(sql))
}

/// A boolean cell as PostgreSQL may hand it over (`true`, `t`, `1`).
pub fn bool_cell(row: &[Value], index: usize) -> bool {
    match row.get(index) {
        Some(Value::Bool(b)) => *b,
        Some(v) => v
            .to_invariant_string()
            .is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "t" | "true" | "1")),
        None => false,
    }
}

/// Reads a `breakpoint` row: `(func oid, linenumber int, targetname text)`.
pub fn parse_location(row: &[Value]) -> GgsResult<DebugLocation> {
    Ok(DebugLocation {
        routine_id: text(row, 0).ok_or_else(|| crate::errors::debugger_no_answer("breakpoint"))?,
        line: int(row, 1).unwrap_or(0),
        routine_name: text(row, 2).unwrap_or_default(),
    })
}

/// Reads `frame` rows: `(level, targetname, func, linenumber, args)`.
pub fn parse_frames(rows: &[Vec<Value>]) -> Vec<DebugFrame> {
    rows.iter()
        .map(|row| DebugFrame {
            level: int(row, 0).unwrap_or(0),
            routine_name: text(row, 1).unwrap_or_default(),
            routine_id: text(row, 2).unwrap_or_default(),
            line: int(row, 3).unwrap_or(0),
            arguments: text(row, 4).unwrap_or_default(),
        })
        .collect()
}

/// Reads `var` rows as selected by [`PgProtocol::variables`]:
/// `(name, varclass, linenumber, isconst, type name, value)`.
pub fn parse_variables(rows: &[Vec<Value>]) -> Vec<DebugVariable> {
    rows.iter()
        .map(|row| DebugVariable {
            name: text(row, 0).unwrap_or_default(),
            class: match text(row, 1).as_deref().map(str::trim) {
                Some("A") => VariableClass::Argument,
                Some("L") => VariableClass::Local,
                _ => VariableClass::Other,
            },
            line: int(row, 2).unwrap_or(0),
            is_const: bool_cell(row, 3),
            type_name: text(row, 4).unwrap_or_default(),
            value: match row.get(5) {
                None | Some(Value::Null) => None,
                Some(v) => v.to_invariant_string(),
            },
        })
        .collect()
}

/// Reads the readiness row of [`PG_READINESS`].
pub fn parse_readiness(row: &[Value]) -> DebugReadiness {
    let (installed, available, preloaded) =
        (bool_cell(row, 0), bool_cell(row, 1), bool_cell(row, 2));
    let readable = bool_cell(row, 3);
    if !available {
        DebugReadiness::Missing {
            reason_key: "Debugger_NotAvailable",
            hint: None,
        }
    } else if !installed {
        DebugReadiness::Missing {
            reason_key: "Debugger_ExtensionMissing",
            hint: Some("CREATE EXTENSION pldbgapi;".into()),
        }
    } else if !readable {
        DebugReadiness::Missing {
            reason_key: "Debugger_PreloadHidden",
            hint: Some("GRANT pg_read_all_settings TO CURRENT_USER;".into()),
        }
    } else if !preloaded {
        DebugReadiness::Missing {
            reason_key: "Debugger_NotPreloaded",
            hint: Some(
                "ALTER SYSTEM SET shared_preload_libraries = 'plugin_debugger';  -- then restart"
                    .into(),
            ),
        }
    } else {
        DebugReadiness::Ready
    }
}

impl RoutineDebugger for PgDebugger {
    fn readiness(
        &self,
        conn: &mut dyn DriverConnection,
        routine_id: &str,
    ) -> GgsResult<DebugReadiness> {
        let readiness = parse_readiness(&first_row(conn, PG_READINESS)?);
        if readiness != DebugReadiness::Ready {
            return Ok(readiness);
        }
        let row = first_row(
            conn,
            &format!(
                "SELECT l.lanname FROM pg_proc p JOIN pg_language l ON l.oid = p.prolang \
                 WHERE p.oid = {}",
                digits(routine_id)?
            ),
        )?;
        if !matches!(text(&row, 0).as_deref(), Some("plpgsql" | "edbspl")) {
            return Ok(DebugReadiness::Missing {
                reason_key: "Debugger_NotPlpgsql",
                hint: None,
            });
        }
        Ok(DebugReadiness::Ready)
    }

    fn resolve_key(
        &self,
        conn: &mut dyn DriverConnection,
        key: &str,
    ) -> GgsResult<Option<(String, String)>> {
        let (_, rows) = conn.query(&pg_resolve_sql(key), &[])?;
        Ok(rows
            .first()
            .and_then(|r| Some((text(r, 0)?, text(r, 1).unwrap_or_default()))))
    }

    fn target_identity(&self, target: &mut dyn DriverConnection) -> GgsResult<String> {
        text(&first_row(target, "SELECT pg_backend_pid()")?, 0)
            .ok_or_else(|| crate::errors::debugger_no_answer("pg_backend_pid()"))
    }

    fn prepare(
        &self,
        mut proxy: Box<dyn DriverConnection>,
        target_identity: &str,
        routine_id: &str,
        _call_sql: &str,
        _server_host: Option<&str>,
    ) -> GgsResult<Box<dyn DebugProtocol>> {
        let pid = digits(target_identity)?.to_string();
        let oid = digits(routine_id)?.to_string();
        let handle = int(
            &first_row(proxy.as_mut(), "SELECT pldbg_create_listener()")?,
            0,
        )
        .ok_or_else(|| crate::errors::debugger_no_answer("pldbg_create_listener()"))?;
        first_row(
            proxy.as_mut(),
            &format!("SELECT pldbg_set_global_breakpoint({handle}, {oid}, NULL, {pid})"),
        )?;
        Ok(Box::new(PgProtocol { proxy, handle }))
    }
}

struct PgProtocol {
    proxy: Box<dyn DriverConnection>,
    handle: i64,
}

/// pldebugger's stop locations (`pldbg_wait_for_breakpoint`, `pldbg_step_*`, `pldbg_continue`)
/// number lines one past the 1-based line of the text `pldbg_get_source` returns, while
/// `pldbg_get_stack` and the breakpoint functions use source lines (found against a live server:
/// the `FOR` on source line 6 stops as line 7, is on the stack as line 6, and a breakpoint on
/// line 9 stops as "line 10"). Lines leaving this module are source lines, so the gutter, the
/// current-line marker and the stack agree.
const PG_LINE_OFFSET: i64 = 1;

impl PgProtocol {
    fn location(&mut self, function: &str) -> GgsResult<DebugLocation> {
        let sql = format!(
            "SELECT func, linenumber, targetname FROM {function}({})",
            self.handle
        );
        let mut location = parse_location(&first_row(self.proxy.as_mut(), &sql)?)?;
        location.line -= PG_LINE_OFFSET;
        Ok(location)
    }
}

impl DebugProtocol for PgProtocol {
    fn wait_for_target(&mut self) -> GgsResult<DebugLocation> {
        first_row(
            self.proxy.as_mut(),
            &format!("SELECT pldbg_wait_for_target({})", self.handle),
        )?;
        self.location("pldbg_wait_for_breakpoint")
    }
    fn step_into(&mut self) -> GgsResult<DebugLocation> {
        self.location("pldbg_step_into")
    }
    fn step_over(&mut self) -> GgsResult<DebugLocation> {
        self.location("pldbg_step_over")
    }
    fn resume(&mut self) -> GgsResult<DebugLocation> {
        self.location("pldbg_continue")
    }
    fn abort(&mut self) -> GgsResult<()> {
        self.proxy
            .query(&format!("SELECT pldbg_abort_target({})", self.handle), &[])
            .map(|_| ())
    }
    fn source(&mut self, routine_id: &str) -> GgsResult<String> {
        let sql = format!(
            "SELECT pldbg_get_source({}, {})",
            self.handle,
            digits(routine_id)?
        );
        Ok(text(&first_row(self.proxy.as_mut(), &sql)?, 0).unwrap_or_default())
    }
    fn stack(&mut self) -> GgsResult<Vec<DebugFrame>> {
        let sql = format!(
            "SELECT level, targetname, func, linenumber, args FROM pldbg_get_stack({})",
            self.handle
        );
        let (_, rows) = self.proxy.query(&sql, &[])?;
        // The stack's lines are already source lines (unlike the stop locations).
        Ok(parse_frames(&rows))
    }
    fn variables(&mut self) -> GgsResult<Vec<DebugVariable>> {
        let sql = format!(
            "SELECT name, varclass, linenumber, isconst, format_type(dtype, NULL), value \
             FROM pldbg_get_variables({})",
            self.handle
        );
        let (_, rows) = self.proxy.query(&sql, &[])?;
        Ok(parse_variables(&rows))
    }
    fn deposit(&mut self, variable: &DebugVariable, value: &str) -> GgsResult<bool> {
        let sql = format!(
            "SELECT pldbg_deposit_value({}, {}, {}, {})",
            self.handle,
            sql_literal(&variable.name),
            variable.line,
            sql_literal(value)
        );
        Ok(bool_cell(&first_row(self.proxy.as_mut(), &sql)?, 0))
    }
    fn set_breakpoint(&mut self, routine_id: &str, line: i64) -> GgsResult<()> {
        let sql = format!(
            "SELECT pldbg_set_breakpoint({}, {}, {line})",
            self.handle,
            digits(routine_id)?
        );
        first_row(self.proxy.as_mut(), &sql).map(|_| ())
    }
    fn drop_breakpoint(&mut self, routine_id: &str, line: i64) -> GgsResult<()> {
        let sql = format!(
            "SELECT pldbg_drop_breakpoint({}, {}, {line})",
            self.handle,
            digits(routine_id)?
        );
        first_row(self.proxy.as_mut(), &sql).map(|_| ())
    }
    fn routine_key(&mut self, routine_id: &str) -> Option<String> {
        let sql = format!("{PG_KEY_SQL}{}", digits(routine_id).ok()?);
        first_row(self.proxy.as_mut(), &sql)
            .ok()
            .and_then(|r| text(&r, 0))
    }
}

// ---- controller ---------------------------------------------------------------------------

/// What the target's call returned once it ended.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DebugOutcome {
    /// Column names and rows (as text) of each row set.
    pub row_sets: Vec<(Vec<String>, Vec<Vec<String>>)>,
    pub messages: Vec<String>,
    /// The call's error, coded (the server's own text stays in its technical message).
    pub error: Option<ErrorDetail>,
}

/// Where the debugging session is.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum DebugPhase {
    #[default]
    Starting,
    /// The target runs (a step was asked for).
    Running,
    Paused(DebugLocation),
    Finished,
    /// The session failed: a coded, localizable error.
    Failed(ErrorDetail),
    /// The server cannot debug: a localization key and the statement that would fix it.
    Unavailable {
        reason_key: &'static str,
        hint: Option<String>,
    },
}

/// Everything the UI shows, refreshed by the controller's threads.
#[derive(Debug, Clone, Default)]
pub struct DebugSnapshot {
    pub phase: DebugPhase,
    /// Sources read so far, by routine id.
    pub sources: Vec<(String, String)>,
    /// The stable keys of the routines met so far (routine id → key), where the engine has
    /// them.
    pub keys: Vec<(String, String)>,
    pub stack: Vec<DebugFrame>,
    pub variables: Vec<DebugVariable>,
    pub breakpoints: Vec<(String, i64)>,
    /// The breakpoints handed to `start` have been set (or refused); from here on
    /// `breakpoints` reflects them.
    pub breakpoints_restored: bool,
    pub outcome: Option<DebugOutcome>,
    /// The last error of a command that did not end the session (a refused value).
    pub notice: Option<ErrorDetail>,
    /// Bumped on every change, so the UI can tell.
    pub revision: u64,
}

impl DebugSnapshot {
    /// The stable key of a routine id, if known.
    pub fn key(&self, routine_id: &str) -> Option<&str> {
        self.keys
            .iter()
            .find(|(id, _)| id == routine_id)
            .map(|(_, k)| k.as_str())
    }

    pub fn source(&self, routine_id: &str) -> Option<&str> {
        self.sources
            .iter()
            .find(|(id, _)| id == routine_id)
            .map(|(_, s)| s.as_str())
    }
}

/// A request to the controller.
#[derive(Debug, Clone, PartialEq)]
pub enum DebugCommand {
    StepInto,
    StepOver,
    Continue,
    Stop,
    ToggleBreakpoint {
        routine_id: String,
        line: i64,
    },
    Deposit {
        variable: DebugVariable,
        value: String,
    },
}

/// Runs one debugging session on two private connections.
pub struct DebugController {
    shared: Arc<Mutex<DebugSnapshot>>,
    commands: Sender<DebugCommand>,
    target_cancel: Arc<Mutex<Option<CancelHandle>>>,
    proxy_cancel: Arc<Mutex<Option<CancelHandle>>>,
}

fn row_sets(results: Vec<DriverResult>) -> Vec<(Vec<String>, Vec<Vec<String>>)> {
    results
        .into_iter()
        .filter_map(|r| match r {
            DriverResult::Rows { columns, rows, .. } => Some((
                columns.into_iter().map(|c| c.name).collect(),
                rows.into_iter()
                    .map(|row| {
                        row.into_iter()
                            .map(|v| match v {
                                Value::Null => "NULL".to_string(),
                                v => v.to_invariant_string().unwrap_or_default(),
                            })
                            .collect()
                    })
                    .collect(),
            )),
            DriverResult::Affected(_) => None,
        })
        .collect()
}

impl DebugController {
    /// Starts debugging `call`: `open` hands out new connections (called twice, on the worker
    /// thread).
    pub fn start(
        debugger: Arc<dyn RoutineDebugger>,
        open: Box<dyn Fn() -> GgsResult<Box<dyn DriverConnection>> + Send>,
        call: DebugCall,
        on_change: Box<dyn Fn() + Send + Sync>,
    ) -> Self {
        let shared = Arc::new(Mutex::new(DebugSnapshot::default()));
        let (tx, rx) = channel();
        let target_cancel = Arc::new(Mutex::new(None));
        let proxy_cancel = Arc::new(Mutex::new(None));
        let worker = Worker {
            shared: shared.clone(),
            on_change: Arc::from(on_change),
            target_cancel: target_cancel.clone(),
            proxy_cancel: proxy_cancel.clone(),
        };
        let failed = worker.clone();
        let spawned = std::thread::Builder::new()
            .name("routine-debugger".into())
            .spawn(move || worker.run(debugger, open, call, rx));
        if let Err(error) = spawned {
            // Without its thread the session would stay "starting" forever.
            failed.fail(crate::errors::debugger_no_thread(error));
        }
        Self {
            shared,
            commands: tx,
            target_cancel,
            proxy_cancel,
        }
    }

    pub fn snapshot(&self) -> DebugSnapshot {
        self.shared.lock().clone()
    }

    pub fn revision(&self) -> u64 {
        self.shared.lock().revision
    }

    pub fn send(&self, command: DebugCommand) {
        let phase = self.shared.lock().phase.clone();
        if command == DebugCommand::Stop && !matches!(phase, DebugPhase::Paused(_)) {
            // The worker is blocked in a step: interrupting both connections frees it.
            self.interrupt();
        }
        let _ = self.commands.send(command);
    }

    fn interrupt(&self) {
        if let Some(cancel) = self.target_cancel.lock().as_ref() {
            cancel();
        }
        if let Some(cancel) = self.proxy_cancel.lock().as_ref() {
            cancel();
        }
    }
}

impl Drop for DebugController {
    fn drop(&mut self) {
        let finished = matches!(
            self.shared.lock().phase,
            DebugPhase::Finished | DebugPhase::Failed(_)
        );
        if !finished {
            let _ = self.commands.send(DebugCommand::Stop);
            self.interrupt();
        }
    }
}

/// What a debugging session runs.
#[derive(Debug, Clone, Default)]
pub struct DebugCall {
    pub routine_id: String,
    /// The statement the target runs.
    pub call_sql: String,
    /// The database host as the connection names it (the debugger may check who calls back).
    pub server_host: Option<String>,
    /// Breakpoints set by routine id.
    pub breakpoints: Vec<(String, i64)>,
    /// Lines remembered under a routine key ([`DebugProtocol::routine_key`]), resolved to the
    /// routine's current id (and source) before the call runs.
    pub nested: Vec<(String, Vec<i64>)>,
}
#[derive(Clone)]
struct Worker {
    shared: Arc<Mutex<DebugSnapshot>>,
    on_change: Arc<dyn Fn() + Send + Sync>,
    target_cancel: Arc<Mutex<Option<CancelHandle>>>,
    proxy_cancel: Arc<Mutex<Option<CancelHandle>>>,
}

impl Worker {
    fn update(&self, change: impl FnOnce(&mut DebugSnapshot)) {
        {
            let mut s = self.shared.lock();
            change(&mut s);
            s.revision += 1;
        }
        (self.on_change)();
    }

    fn fail(&self, error: GgsError) {
        let detail = crate::errors::debugger_detail(&error);
        self.update(|s| {
            if !matches!(s.phase, DebugPhase::Finished) {
                s.phase = DebugPhase::Failed(detail);
            }
        });
    }

    fn run(
        self,
        debugger: Arc<dyn RoutineDebugger>,
        open: Box<dyn Fn() -> GgsResult<Box<dyn DriverConnection>> + Send>,
        call: DebugCall,
        commands: Receiver<DebugCommand>,
    ) {
        let DebugCall {
            routine_id,
            call_sql,
            server_host,
            mut breakpoints,
            nested,
        } = call;
        let self_hosted = debugger.self_hosted();
        type Opened = (
            Box<dyn DebugProtocol>,
            Option<Box<dyn DriverConnection>>,
            Vec<(String, String, String)>,
        );
        let opened = (|| -> GgsResult<Result<Opened, (&'static str, Option<String>)>> {
            let mut proxy = open()?;
            if let DebugReadiness::Missing { reason_key, hint } =
                debugger.readiness(proxy.as_mut(), &routine_id)?
            {
                return Ok(Err((reason_key, hint)));
            }
            // Routines remembered by key: their current id and source, read before the call
            // runs so stale breakpoints are relocated before they can be reached.
            let mut resolved = Vec::new();
            for (key, lines) in &nested {
                if let Ok(Some((id, source))) = debugger.resolve_key(proxy.as_mut(), key) {
                    for line in lines {
                        breakpoints.push((id.clone(), *line));
                    }
                    resolved.push((key.clone(), id, source));
                }
            }
            let (target, identity) = if self_hosted {
                (None, String::new())
            } else {
                let mut target = open()?;
                let identity = debugger.target_identity(target.as_mut())?;
                *self.target_cancel.lock() = target.cancel_handle();
                (Some(target), identity)
            };
            *self.proxy_cancel.lock() = proxy.cancel_handle();
            let protocol = debugger.prepare(
                proxy,
                &identity,
                &routine_id,
                &call_sql,
                server_host.as_deref(),
            )?;
            if let Some(handle) = protocol.interrupt_handle() {
                *self.proxy_cancel.lock() = Some(handle);
            }
            Ok(Ok((protocol, target, resolved)))
        })();
        let (mut protocol, target, resolved) = match opened {
            Ok(Ok(v)) => v,
            Ok(Err((reason_key, hint))) => {
                return self.update(|s| s.phase = DebugPhase::Unavailable { reason_key, hint });
            }
            Err(e) => return self.fail(e),
        };
        if !resolved.is_empty() {
            self.update(|s| {
                for (key, id, source) in resolved {
                    if !source.is_empty() && s.source(&id).is_none() {
                        s.sources.push((id.clone(), source));
                    }
                    if key != id {
                        s.keys.push((id, key));
                    }
                }
            });
        }

        // The target's call, on its own thread: it blocks until the routine ends.
        let target_done = Arc::new(Mutex::new(false));
        if let Some(mut target) = target {
            let worker = self.clone();
            let done = target_done.clone();
            let (prelude, epilogue) = (protocol.target_prelude(), protocol.target_epilogue());
            let spawned = std::thread::Builder::new()
                .name("routine-debug-target".into())
                .spawn(move || {
                    let options = CommandOptions {
                        max_rows: 1000,
                        ..CommandOptions::default()
                    };
                    let none = CancellationToken::none();
                    let result = match &prelude {
                        Some(p) => target.run(p, &[], &options, &none).map(|_| ()),
                        None => Ok(()),
                    }
                    .and_then(|()| target.run(&call_sql, &[], &options, &none));
                    if let Some(e) = &epilogue {
                        let _ = target.run(e, &[], &options, &none);
                    }
                    let outcome = match result {
                        Ok((results, messages)) => DebugOutcome {
                            row_sets: row_sets(results),
                            messages,
                            error: None,
                        },
                        Err(e) => DebugOutcome {
                            error: Some(crate::errors::debugger_detail(&e)),
                            ..DebugOutcome::default()
                        },
                    };
                    *done.lock() = true;
                    worker.update(|s| {
                        s.outcome = Some(outcome);
                        s.phase = DebugPhase::Finished;
                        s.stack.clear();
                        s.variables.clear();
                    });
                    // A proxy still waiting for a stop that will never come is freed.
                    if let Some(cancel) = worker.proxy_cancel.lock().as_ref() {
                        cancel();
                    }
                });
            if let Err(error) = spawned {
                // The proxy would wait for an attach that never comes.
                self.fail(crate::errors::debugger_no_thread(error));
                if let Some(cancel) = self.proxy_cancel.lock().as_ref() {
                    cancel();
                }
                return;
            }
        }

        let first = protocol.wait_for_target();
        if !self.arrived(protocol.as_mut(), first, &target_done) {
            return;
        }
        // Breakpoints remembered from earlier sessions are set at the first stop.
        for (routine_id, line) in breakpoints {
            if self
                .shared
                .lock()
                .breakpoints
                .contains(&(routine_id.clone(), line))
            {
                continue;
            }
            let done = protocol.set_breakpoint(&routine_id, line);
            self.update(|s| match done {
                Ok(()) => s.breakpoints.push((routine_id, line)),
                Err(e) => s.notice = Some(crate::errors::debugger_detail(&e)),
            });
        }
        self.update(|s| s.breakpoints_restored = true);
        while let Ok(command) = commands.recv() {
            if matches!(self.shared.lock().phase, DebugPhase::Finished) {
                return;
            }
            match command {
                DebugCommand::StepInto | DebugCommand::StepOver | DebugCommand::Continue => {
                    self.update(|s| s.phase = DebugPhase::Running);
                    let next = match command {
                        DebugCommand::StepInto => protocol.step_into(),
                        DebugCommand::StepOver => protocol.step_over(),
                        _ => protocol.resume(),
                    };
                    if !self.arrived(protocol.as_mut(), next, &target_done) {
                        return;
                    }
                }
                DebugCommand::Stop => {
                    let _ = protocol.abort();
                    if !self.ended_by_protocol(protocol.as_mut(), &target_done) {
                        self.settle(&target_done);
                    }
                    return;
                }
                DebugCommand::ToggleBreakpoint { routine_id, line } => {
                    let exists = self
                        .shared
                        .lock()
                        .breakpoints
                        .contains(&(routine_id.clone(), line));
                    let done = if exists {
                        protocol.drop_breakpoint(&routine_id, line)
                    } else {
                        protocol.set_breakpoint(&routine_id, line)
                    };
                    self.update(|s| match done {
                        Ok(()) if exists => s
                            .breakpoints
                            .retain(|(r, l)| !(*r == routine_id && *l == line)),
                        Ok(()) => s.breakpoints.push((routine_id, line)),
                        Err(e) => s.notice = Some(crate::errors::debugger_detail(&e)),
                    });
                }
                DebugCommand::Deposit { variable, value } => {
                    let done = protocol.deposit(&variable, &value);
                    let variables = protocol.variables();
                    self.update(|s| {
                        s.notice = match done {
                            Ok(true) => None,
                            Ok(false) => Some(crate::errors::debugger_detail(
                                &crate::errors::debugger_deposit_refused(),
                            )),
                            Err(e) => Some(crate::errors::debugger_detail(&e)),
                        };
                        if let Ok(v) = variables {
                            s.variables = v;
                        }
                    });
                }
            }
        }
        // The controller went away.
        let _ = protocol.abort();
    }

    /// A self-hosted protocol's end: its outcome recorded; `false` when it has none.
    fn ended_by_protocol(
        &self,
        protocol: &mut dyn DebugProtocol,
        target_done: &Arc<Mutex<bool>>,
    ) -> bool {
        let Some(outcome) = protocol.take_outcome() else {
            return false;
        };
        *target_done.lock() = true;
        self.update(|s| {
            s.outcome = Some(outcome);
            s.phase = DebugPhase::Finished;
            s.stack.clear();
            s.variables.clear();
        });
        true
    }

    /// Waits a little for the target to report its end, after the proxy lost it.
    fn settle(&self, target_done: &Arc<Mutex<bool>>) {
        for _ in 0..50 {
            if *target_done.lock() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        self.update(|s| {
            if !matches!(s.phase, DebugPhase::Finished) {
                s.phase = DebugPhase::Finished;
            }
        });
    }

    /// Records a stop (with its source, stack and variables); `false` when the session ended.
    fn arrived(
        &self,
        protocol: &mut dyn DebugProtocol,
        location: GgsResult<DebugLocation>,
        target_done: &Arc<Mutex<bool>>,
    ) -> bool {
        let location = match location {
            Ok(l) => l,
            Err(e) => {
                if self.ended_by_protocol(protocol, target_done) {
                    return false;
                }
                // The target ending closes the proxy's conversation: that is the normal end.
                self.settle(target_done);
                if !*target_done.lock() {
                    self.fail(e);
                }
                return false;
            }
        };
        let known = self.shared.lock().source(&location.routine_id).is_some();
        let source = if known {
            None
        } else {
            protocol.source(&location.routine_id).ok()
        };
        let key = if self.shared.lock().key(&location.routine_id).is_some() {
            None
        } else {
            protocol.routine_key(&location.routine_id)
        };
        let stack = protocol.stack().unwrap_or_default();
        let variables = protocol.variables().unwrap_or_default();
        self.update(|s| {
            if let Some(source) = source {
                s.sources.push((location.routine_id.clone(), source));
            }
            if let Some(key) = key {
                s.keys.push((location.routine_id.clone(), key));
            }
            s.stack = stack;
            s.variables = variables;
            s.phase = DebugPhase::Paused(location);
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Value {
        Value::Text(s.into())
    }

    #[test]
    fn a_stop_is_read_from_the_breakpoint_row() {
        let row = vec![Value::Int(16_384), Value::Int(7), t("add_one")];
        assert_eq!(
            parse_location(&row).unwrap(),
            DebugLocation {
                routine_id: "16384".into(),
                line: 7,
                routine_name: "add_one".into()
            }
        );
        assert!(parse_location(&[Value::Null]).is_err());
    }

    #[test]
    fn frames_and_variables_are_read() {
        let frames = parse_frames(&[vec![
            Value::Int(0),
            t("f(integer)"),
            t("123"),
            t("4"),
            t("x=1"),
        ]]);
        assert_eq!(frames[0].line, 4);
        assert_eq!(frames[0].routine_id, "123");
        let vars = parse_variables(&[
            vec![t("x"), t("A"), Value::Int(0), t("f"), t("integer"), t("1")],
            vec![
                t("total"),
                t("L"),
                Value::Int(3),
                Value::Bool(true),
                t("numeric"),
                Value::Null,
            ],
        ]);
        assert_eq!(vars[0].class, VariableClass::Argument);
        assert!(!vars[0].is_const);
        assert_eq!(vars[0].value.as_deref(), Some("1"));
        assert_eq!(vars[1].class, VariableClass::Local);
        assert!(vars[1].is_const);
        assert_eq!(vars[1].value, None);
    }

    #[test]
    fn readiness_names_what_is_missing() {
        let r = |a, b, c| {
            parse_readiness(&[
                Value::Bool(a),
                Value::Bool(b),
                Value::Bool(c),
                Value::Bool(true),
            ])
        };
        assert_eq!(r(true, true, true), DebugReadiness::Ready);
        // The preload list hidden from a login without pg_read_all_settings.
        assert!(matches!(
            parse_readiness(&[
                Value::Bool(true),
                Value::Bool(true),
                Value::Bool(false),
                Value::Bool(false),
            ]),
            DebugReadiness::Missing { reason_key: "Debugger_PreloadHidden", hint: Some(h) }
                if h.contains("pg_read_all_settings")
        ));
        assert!(matches!(
            r(false, true, true),
            DebugReadiness::Missing { reason_key: "Debugger_ExtensionMissing", hint: Some(h) }
                if h.contains("CREATE EXTENSION pldbgapi")
        ));
        assert!(matches!(
            r(true, true, false),
            DebugReadiness::Missing {
                reason_key: "Debugger_NotPreloaded",
                ..
            }
        ));
        assert!(matches!(
            r(false, false, false),
            DebugReadiness::Missing {
                reason_key: "Debugger_NotAvailable",
                ..
            }
        ));
    }

    #[test]
    fn ids_must_be_numbers_and_text_is_quoted() {
        assert!(digits("123").is_ok());
        assert!(digits("1; DROP").is_err());
        assert_eq!(sql_literal("it's"), "'it''s'");
    }

    #[test]
    fn every_main_engine_debugs() {
        use crate::admin::Engine;
        for engine in [
            Engine::PostgreSql,
            Engine::SqlServer,
            Engine::Oracle,
            Engine::MySql,
        ] {
            assert!(for_engine(engine).is_ok());
        }
        assert!(for_engine(Engine::MySql).unwrap().is_emulated());
        assert!(for_engine(Engine::SqlServer).unwrap().self_hosted());
        assert!(!for_engine(Engine::Oracle).unwrap().is_emulated());
        assert!(!for_engine(Engine::PostgreSql).unwrap().self_hosted());
    }

    #[test]
    fn pg_routine_keys_resolve_by_signature_or_bare_oid() {
        assert_eq!(
            pg_resolve_sql("123"),
            "SELECT p.oid::text, p.prosrc FROM pg_proc p WHERE p.oid = 123"
        );
        assert!(
            pg_resolve_sql("it.\"f'x\"(integer)")
                .ends_with("WHERE p.oid = to_regprocedure('it.\"f''x\"(integer)')")
        );
    }
}
