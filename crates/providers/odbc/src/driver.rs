//! Adapter over `odbc-api`: one ODBC connection as a [`DriverConnection`].
//!
//! Where a result column comes from is asked of the driver (`SQL_DESC_BASE_TABLE_NAME` and its
//! siblings, through [`crate::ffi`]) and the key of each base table of `SQLPrimaryKeys`. A
//! driver that names no base table, or whose keys cannot be read, leaves `describes_source`
//! false: the grid reports the result as of unknown source rather than guess.

use crate::ffi::{ColumnSourceAttributes, column_sources};
use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use gogosql_abstractions::{CancellationToken, GgsError, GgsResult, ServerInfo, Value, ValueKind};
use gogosql_data::ColumnOrigin;
use gogosql_data::cancel::{CancelWatch, timeout_error};
use gogosql_data::{
    CancelHandle, CommandOptions, DriverColumn, DriverConnection, DriverResult, Parameter,
};
use odbc_api::handles::{AsStatementRef, DataType, Statement, StatementRef, slice_to_cow_utf8};
use odbc_api::parameter::InputParameter;
use odbc_api::{Bit, Connection, ConnectionOptions, Cursor, CursorRow, IntoParameter};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The process-wide ODBC environment. ODBC recommends exactly one per process.
pub(crate) fn environment() -> GgsResult<&'static odbc_api::Environment> {
    odbc_api::environment().map_err(map_error)
}

/// The statement handle of the command in flight, as an address so it can cross threads; `None`
/// between commands. The lock is held while `SQLCancel` runs and while the handle is cleared, so
/// a cancel never reaches a freed handle.
type RunningStatement = Arc<Mutex<Option<usize>>>;

/// The ODBC connection, shared with a catalogue read's worker thread so a read that will not end
/// can be abandoned: the worker keeps it (and its statements) alive until the driver returns,
/// and the last owner disconnects it.
pub(crate) struct SharedConnection(Connection<'static>);

// SAFETY: ODBC connection handles may be used from any thread as long as calls are not
// concurrent. Only one thread ever calls into a connection: the owner, or while a catalogue
// read runs its worker (the owner waits); once a read is abandoned the owner never calls into
// the connection again (`OdbcConnection::abandoned`), so only the worker does.
unsafe impl Send for SharedConnection {}
unsafe impl Sync for SharedConnection {}

impl std::ops::Deref for SharedConnection {
    type Target = Connection<'static>;

    fn deref(&self) -> &Connection<'static> {
        &self.0
    }
}

/// One live ODBC connection.
pub struct OdbcConnection {
    /// The query kept open for "Load more". Declared before `connection`, which its statement
    /// borrows, so it is dropped (and the statement freed) first.
    cursor: Option<OdbcCursor>,
    /// Shared (stable address) while the open cursor's statement refers to it, and with a
    /// catalogue read's worker ([`OdbcConnection::catalogue`]).
    connection: Arc<SharedConnection>,
    /// A catalogue read would not end even after `SQLCancel` and was left to its worker: the
    /// connection is never called into again, and the session drops it.
    abandoned: bool,
    running: RunningStatement,
    /// Set by Stop ([`DriverConnection::cancel_handle`]), so a catalogue read, which has no
    /// token of its own, reports what the driver failed with as [`GgsError::Cancelled`].
    stop_requested: Arc<std::sync::atomic::AtomicBool>,
    /// The driver runs one active statement per connection (`SQL_MAX_CONCURRENT_ACTIVITIES` is
    /// 1), so an open cursor does not survive another command.
    single_statement: bool,
}

/// A statement's cursor left open and read a batch at a time: **Iterator** (GoF) for "Load
/// more". Many drivers allow only one active statement per connection, so every other command
/// closes it first.
struct OdbcCursor {
    cursor: odbc_api::CursorImpl<PublishedStatement>,
    types: Vec<DataType>,
}

// SAFETY: ODBC handles may be used from any thread as long as calls are not concurrent; the
// cursor is only ever used through `&mut OdbcConnection`, one thread at a time.
unsafe impl Send for OdbcCursor {}

impl OdbcCursor {
    /// Up to `limit` rows (all for zero) and whether the result is exhausted.
    fn read(
        &mut self,
        limit: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<Vec<Value>>, bool)> {
        let mut out = Vec::with_capacity(limit.min(4096));
        let mut text = Vec::new();
        while limit == 0 || out.len() < limit {
            cancel.check()?;
            let Some(mut row) = self.cursor.next_row().map_err(map_error)? else {
                return Ok((out, true));
            };
            let mut values = Vec::with_capacity(self.types.len());
            for (index, data_type) in self.types.iter().enumerate() {
                values.push(read_value(
                    &mut row,
                    index as u16 + 1,
                    data_type,
                    &mut text,
                )?);
            }
            out.push(values);
        }
        Ok((out, false))
    }
}

/// How long one catalogue read (a tree level, a design, a detail) may take before it is
/// cancelled with the shared timeout error.
pub const CATALOGUE_TIMEOUT_SECONDS: u32 = 30;

/// After Stop or the deadline has sent `SQLCancel`, how long a catalogue read may still take
/// before it is abandoned to its worker thread.
pub const CATALOGUE_ABANDON_GRACE: Duration = Duration::from_secs(2);

/// How often the owner looks at a running catalogue read.
const CATALOGUE_POLL: Duration = Duration::from_millis(50);

/// The statements of one catalogue read ([`OdbcConnection::catalogue`]), owned by its worker.
pub(crate) struct CatalogueStatements {
    connection: Arc<SharedConnection>,
    running: RunningStatement,
}

impl CatalogueStatements {
    /// A fresh statement, published for Stop and given the catalogue timeout.
    pub(crate) fn statement(&self) -> GgsResult<odbc_api::Preallocated<PublishedStatement>> {
        publish(
            &self.connection,
            &self.running,
            &CommandOptions {
                timeout_seconds: CATALOGUE_TIMEOUT_SECONDS,
                ..CommandOptions::default()
            },
        )
    }

    /// The connection's current catalogue; empty where the driver has none or does not say.
    pub(crate) fn current_catalog(&self) -> String {
        self.connection.current_catalog().unwrap_or_default()
    }
}

/// A fresh statement on `connection`, published in `running` for `SQLCancel` from now on, with
/// the command timeout set, ready to execute.
fn publish(
    connection: &Arc<SharedConnection>,
    running: &RunningStatement,
    options: &CommandOptions,
) -> GgsResult<odbc_api::Preallocated<PublishedStatement>> {
    // SAFETY: the connection is shared (stable address) and outlives every statement on it: a
    // kept cursor is dropped before its owner's reference (field order, and every replacement of
    // `cursor`), a command's statement ends with the command, and a catalogue statement ends
    // inside its worker, which holds its own reference.
    let connection: &'static Connection<'static> =
        unsafe { &*(&connection.0 as *const Connection<'static>) };
    let mut statement = PublishedStatement {
        statement: connection.preallocate().map_err(map_error)?.into_handle(),
        running: running.clone(),
        previous: None,
    };
    {
        let mut running = running.lock();
        statement.previous = running.replace(statement.address());
    }
    // SAFETY: a freshly allocated handle, nothing bound and nothing prepared.
    let mut statement = unsafe { odbc_api::Preallocated::new(statement) };
    if options.timeout_seconds > 0 {
        let _ = statement.set_query_timeout_sec(options.timeout_seconds as usize);
    }
    Ok(statement)
}

/// How a running catalogue read was asked to end.
#[derive(Clone, Copy)]
enum CatalogueEnd {
    Stop,
    Deadline,
}

/// The login timeout asked of the driver (`SQL_ATTR_LOGIN_TIMEOUT`), in seconds.
pub const LOGIN_TIMEOUT_SECONDS: u32 = 15;

/// `SQLCancel` on the statement published in `running`, if any; ODBC allows it from another
/// thread. Stop and the command's deadline both go through here.
fn cancel_running(running: &RunningStatement) {
    let guard = running.lock();
    if let Some(handle) = *guard {
        // SAFETY: the handle stays allocated while it is published, and it is withdrawn under
        // this lock before the statement is freed.
        unsafe {
            let _ = odbc_api::sys::SQLCancel(odbc_api::sys::HStmt(handle as *mut std::ffi::c_void));
        }
    }
}

/// Clears the running statement when the command ends, however it ends.
struct RunningGuard(RunningStatement);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        *self.0.lock() = None;
    }
}

/// A statement handle published for `cancel_handle` from the moment it is allocated:
/// **Proxy** (GoF) over the handle, so `SQLCancel` reaches a statement while it executes, and
/// the handle is withdrawn under the lock before it is freed (however the execution ends, even
/// inside odbc-api when it fails). Both paths that execute (a plain command and a kept cursor)
/// allocate their statement through [`OdbcConnection::published_statement`].
///
/// Publishing nests: a catalogue call made while a result set is still open (the key lookups of
/// its origins) publishes its own statement and, when it ends, gives the published slot back to
/// the statement that held it before.
pub(crate) struct PublishedStatement {
    statement: odbc_api::handles::StatementImpl<'static>,
    running: RunningStatement,
    previous: Option<usize>,
}

impl PublishedStatement {
    fn address(&self) -> usize {
        self.statement.as_sys().0 as usize
    }
}

impl Drop for PublishedStatement {
    fn drop(&mut self) {
        let mut running = self.running.lock();
        if *running == Some(self.address()) {
            *running = self.previous;
        }
        // `statement` is freed after this, no longer reachable by a cancel.
    }
}

// SAFETY: the handle is the owned, valid statement handle of `statement`.
unsafe impl odbc_api::handles::AnyHandle for PublishedStatement {
    fn as_handle(&self) -> odbc_api::sys::Handle {
        self.statement.as_handle()
    }

    fn handle_type(&self) -> odbc_api::sys::HandleType {
        odbc_api::sys::HandleType::Stmt
    }
}

impl Statement for PublishedStatement {
    fn as_sys(&self) -> odbc_api::sys::HStmt {
        self.statement.as_sys()
    }

    /// Owned exclusively, like `StatementImpl`: the cursor is closed when the handle is freed.
    fn end_cursor_scope(&mut self) -> odbc_api::handles::SqlResult<()> {
        odbc_api::handles::SqlResult::Success(())
    }
}

impl OdbcConnection {
    /// Connects with a complete ODBC connection string.
    pub fn open(connection_string: &str) -> GgsResult<Self> {
        // Bounded like every other engine's login, so an unreachable server ends the attempt
        // instead of leaving it to the driver's default (which may be no limit at all).
        let options = ConnectionOptions {
            login_timeout_sec: Some(LOGIN_TIMEOUT_SECONDS),
            ..ConnectionOptions::default()
        };
        let connection = environment()?
            .connect_with_connection_string(connection_string, options)
            .map_err(map_error)?;
        let mut opened = Self {
            cursor: None,
            connection: Arc::new(SharedConnection(connection)),
            abandoned: false,
            running: Arc::default(),
            stop_requested: Arc::default(),
            single_statement: false,
        };
        opened.single_statement = crate::ffi::text::info_u16(
            opened.hdbc(),
            odbc_api::sys::InfoType::MaxConcurrentActivities,
        ) == Some(1);
        Ok(opened)
    }

    /// The raw connection handle, for attributes odbc-api does not wrap (`SQL_ATTR_ACCESS_MODE`).
    ///
    /// odbc-api exposes the handle of an open connection only through `Connection::into_handle`
    /// (which gives the connection up) followed by `handles::Connection::as_sys`. This borrows
    /// it through exactly those two public calls, on a bitwise duplicate of the connection that
    /// is never dropped: `into_handle` consumes the duplicate without disconnecting, and the
    /// returned handle wrapper is kept in `ManuallyDrop` so it never frees the handle either. No
    /// assumption about either type's memory layout is made.
    fn hdbc(&self) -> odbc_api::sys::HDbc {
        use std::mem::ManuallyDrop;
        // SAFETY: the duplicate aliases `self.connection` but is consumed by `into_handle`
        // (which runs no destructor) and its result is never dropped, so the handle is neither
        // disconnected nor freed; it stays owned by `self.connection` and lives as long as `self`.
        // Neither call can panic between the read and the `ManuallyDrop` wrap.
        let duplicate = unsafe { std::ptr::read(&self.connection.0) };
        let handle = ManuallyDrop::new(duplicate.into_handle());
        handle.as_sys()
    }

    /// Ends the manual transaction with `finish` (commit or rollback) and always puts autocommit
    /// back, even when `finish` fails: a failed COMMIT must not leave the connection opening
    /// implicit transactions nobody commits. The first error is the one reported.
    fn end_transaction(
        &mut self,
        finish: impl FnOnce(&Connection<'static>) -> Result<(), odbc_api::Error>,
    ) -> GgsResult<()> {
        self.cursor = None;
        let ended = finish(&self.connection).map_err(map_error);
        let restored = self.connection.set_autocommit(true).map_err(map_error);
        ended.and(restored)
    }

    /// The DBMS version the driver reports (`SQL_DBMS_VER`, such as `11.02.0040`), which
    /// odbc-api does not wrap; empty when the driver does not say.
    pub fn dbms_version(&self) -> String {
        crate::ffi::text::info_text(self.hdbc(), odbc_api::sys::InfoType::DbmsVer)
            .map(|v| v.trim().to_string())
            .unwrap_or_default()
    }

    /// The native connection, for what the driver reports about itself (name, quote).
    pub fn native(&self) -> &Connection<'static> {
        &self.connection
    }

    /// Runs one catalogue read on a worker thread: **Proxy** (GoF) over the connection, so the
    /// caller never waits on a driver that will not end. Stop (the session's token reaches
    /// [`DriverConnection::cancel_handle`]) and [`CATALOGUE_TIMEOUT_SECONDS`] send `SQLCancel`
    /// to the published statement; when the read still has not ended
    /// [`CATALOGUE_ABANDON_GRACE`] later (a driver that runs its catalogue functions on
    /// statements of its own does not pass the cancel on), it is abandoned: the worker keeps the
    /// connection until the driver returns, this connection reports itself abandoned, and the
    /// session reconnects on the next use. `read` takes every statement it executes from
    /// [`CatalogueStatements::statement`], the one place catalogue statements are allocated.
    pub(crate) fn catalogue<T: Send + 'static>(
        &mut self,
        read: impl FnOnce(&CatalogueStatements) -> GgsResult<T> + Send + 'static,
    ) -> GgsResult<T> {
        use std::sync::atomic::Ordering;
        self.cursor = None;
        self.stop_requested.store(false, Ordering::SeqCst);
        let statements = CatalogueStatements {
            connection: self.connection.clone(),
            running: self.running.clone(),
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("odbc-catalogue".into())
            .spawn(move || {
                let _ = sender.send(read(&statements));
            })
            .map_err(|e| GgsError::other(format!("The catalogue read could not start: {e}")))?;
        let deadline = Instant::now() + Duration::from_secs(u64::from(CATALOGUE_TIMEOUT_SECONDS));
        let mut ending: Option<(Instant, CatalogueEnd)> = None;
        loop {
            match receiver.recv_timeout(CATALOGUE_POLL) {
                Ok(outcome) => {
                    return outcome.map_err(|error| match ending.map(|(_, end)| end) {
                        Some(CatalogueEnd::Stop) => GgsError::Cancelled,
                        Some(CatalogueEnd::Deadline) => timeout_error(CATALOGUE_TIMEOUT_SECONDS),
                        None if self.stop_requested.load(Ordering::SeqCst) => GgsError::Cancelled,
                        None => stopped(
                            error,
                            &CancellationToken::none(),
                            false,
                            CATALOGUE_TIMEOUT_SECONDS,
                        ),
                    });
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(GgsError::other(
                        "The catalogue read ended without an answer from the driver.",
                    ));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
            let now = Instant::now();
            if ending.is_none() {
                if self.stop_requested.load(Ordering::SeqCst) {
                    // `cancel_handle` has already sent SQLCancel.
                    ending = Some((now, CatalogueEnd::Stop));
                } else if now >= deadline {
                    cancel_running(&self.running);
                    ending = Some((now, CatalogueEnd::Deadline));
                }
            }
            if let Some((since, end)) = ending
                && now.duration_since(since) >= CATALOGUE_ABANDON_GRACE
            {
                self.abandoned = true;
                tracing::warn!(
                    "an ODBC catalogue read did not end after SQLCancel; the connection is abandoned"
                );
                return Err(match end {
                    CatalogueEnd::Stop => GgsError::Cancelled,
                    CatalogueEnd::Deadline => timeout_error(CATALOGUE_TIMEOUT_SECONDS),
                });
            }
        }
    }

    /// Reads from the open cursor, its statement published for `cancel_handle` meanwhile; the
    /// cursor is closed once exhausted or failed.
    fn read_cursor(
        &mut self,
        limit: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<(Vec<Vec<Value>>, bool)>> {
        let Some(cursor) = self.cursor.as_mut() else {
            return Ok(None);
        };
        *self.running.lock() = Some(cursor.cursor.as_stmt_ref().as_sys().0 as usize);
        let guard = RunningGuard(self.running.clone());
        let outcome = cursor.read(limit, cancel);
        drop(guard);
        match outcome {
            Ok((rows, exhausted)) => {
                if exhausted {
                    self.cursor = None;
                }
                Ok(Some((rows, exhausted)))
            }
            Err(error) => {
                self.cursor = None;
                Err(error)
            }
        }
    }

    /// Runs `call` under the command's deadline: **Decorator** (GoF) over every command that
    /// executes or fetches. A [`CancelWatch`] sends `SQLCancel` to the published statement on
    /// Stop and once `timeout_seconds` have passed, so the limit holds on a driver that refuses
    /// `SQL_ATTR_QUERY_TIMEOUT`, ignores it, or bounds only the execution and not the fetch.
    fn bounded<T>(
        &mut self,
        timeout_seconds: u32,
        cancel: &CancellationToken,
        call: impl FnOnce(&mut Self) -> GgsResult<T>,
    ) -> GgsResult<T> {
        let running = self.running.clone();
        let watch = CancelWatch::start(cancel, timeout_seconds, move || cancel_running(&running));
        let outcome = call(self);
        let timed_out = watch.finish(cancel);
        outcome.map_err(|error| {
            let error = stopped(error, cancel, timed_out, timeout_seconds);
            // Many drivers report a dropped server as a general `HY000`: the driver manager's
            // own verdict (`SQL_ATTR_CONNECTION_DEAD`) decides, so the failure ends the session
            // rather than passing for one statement's error.
            let dead = matches!(error, GgsError::Database { .. })
                && self.connection.is_dead().unwrap_or(false);
            if dead { connection_lost(error) } else { error }
        })
    }

    /// A fresh statement on this connection, published for `cancel_handle` from now on, with the
    /// command timeout set ([`publish`]). The driver's own timeout is only asked for: a driver
    /// that refuses it (HYC00 on many file drivers) still runs the command, which the
    /// client-side deadline of [`OdbcConnection::bounded`] bounds.
    fn published_statement(
        &self,
        options: &CommandOptions,
    ) -> GgsResult<odbc_api::Preallocated<PublishedStatement>> {
        publish(&self.connection, &self.running, options)
    }

    /// Where the columns of `sql` come from and their tables' keys, read from the prepared (not
    /// executed) statement: no result set is open yet, so this works on drivers that allow one
    /// active statement per connection. `Ok(None)` when the driver cannot describe a statement
    /// before it runs. Drivers may ask the server to describe it, so every statement used here
    /// is published (Stop reaches it) and bounded by the command timeout, and Stop is checked
    /// between the key lookups.
    fn origins_before_execution(
        &self,
        sql: &str,
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Origins>> {
        let mut prepared = self.published_statement(options)?.into_handle();
        let described = match prepared.prepare(&odbc_api::handles::SqlText::new(sql)) {
            odbc_api::handles::SqlResult::Success(())
            | odbc_api::handles::SqlResult::SuccessWithInfo(()) => {
                match prepared.num_result_cols() {
                    odbc_api::handles::SqlResult::Success(count)
                    | odbc_api::handles::SqlResult::SuccessWithInfo(count) => {
                        u16::try_from(count).ok().filter(|&c| c > 0)
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        let sources = described.map(|count| column_sources(&mut prepared, count));
        drop(prepared);
        cancel.check()?;
        let Some(sources) = sources.filter(|s| s.iter().any(|s| !s.base_table.is_empty())) else {
            return Ok(None);
        };
        let mut keys: Vec<TableKey> = Vec::new();
        for source in sources.iter().filter(|s| !s.base_table.is_empty()) {
            let table = (
                source.catalog.clone(),
                source.schema.clone(),
                source.base_table.clone(),
            );
            if keys.iter().any(|(t, _)| *t == table) {
                continue;
            }
            cancel.check()?;
            let key = primary_key_columns(
                self.published_statement(options)?,
                crate::catalog::absent_if_empty(&table.0),
                crate::catalog::absent_if_empty(&table.1),
                &table.2,
            );
            cancel.check()?;
            match key {
                Ok(key) => keys.push((table, key)),
                Err(_) => return Ok(Some((sources, None))),
            }
        }
        Ok(Some((sources, Some(keys))))
    }

    /// Opens the cursor and reads its first page; [`DriverConnection::open_row_cursor`] runs it
    /// under the command's deadline.
    fn open_cursor(
        &mut self,
        sql: &str,
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<DriverResult>> {
        // Sources and keys are read before the cursor opens: while it is open, a driver with
        // one active statement per connection refuses the key lookups.
        let before = self.origins_before_execution(sql, options, cancel)?;
        // Published (and bounded by the timeout) while it executes, so Stop reaches it; its
        // failure is the statement's error, never a reason to run it again.
        let statement = self.published_statement(options)?;
        let executed = statement.into_cursor(sql, ());
        let Some(mut cursor) = executed.map_err(map_error)? else {
            // Not a query after all: it ran, and changed nothing that needs reporting twice.
            return Ok(Some(DriverResult::Affected(-1)));
        };
        // The statement stays published (Stop and the deadline reach it) until the origins are
        // attached; the kept cursor is published again by `read_cursor` whenever it reads.
        let (mut columns, types) = describe_result(&mut cursor)?;
        if columns.is_empty() {
            return Ok(Some(DriverResult::Affected(-1)));
        }
        let describes_source = match before {
            Some((sources, keys)) if sources.len() == columns.len() => {
                apply_origins(&self.connection, &mut columns, &sources, keys.as_deref())
            }
            // The driver could not describe the statement before it ran: the lookup is tried
            // with the cursor open, which a driver with one active statement refuses (the
            // result is then of unknown source).
            _ => {
                let sources = column_sources(&mut cursor, types.len() as u16);
                self.attach_origins(&mut columns, &sources, options, cancel)?
            }
        };
        *self.running.lock() = None;
        self.cursor = Some(OdbcCursor { cursor, types });
        let Some((rows, exhausted)) = self.read_cursor(options.max_rows, cancel)? else {
            return Ok(None);
        };
        Ok(Some(DriverResult::Rows {
            columns,
            rows,
            truncated: !exhausted,
            describes_source,
        }))
    }

    /// Reads one result set, stopping one row past the cap so truncation is known rather than
    /// guessed.
    fn read_result_set(
        &self,
        cursor: &mut impl Cursor,
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<DriverResult> {
        let (mut columns, types) = describe_result(cursor)?;
        let sources = column_sources(cursor, types.len() as u16);

        let mut rows = Vec::new();
        let truncated = read_rows(cursor, &types, options.max_rows, cancel, &mut |values| {
            rows.push(values);
            Ok(())
        })?;
        // The keys are asked once the rows are read: a driver with one active statement per
        // connection may refuse a catalogue call while rows are pending.
        let describes_source = self.attach_origins(&mut columns, &sources, options, cancel)?;
        Ok(DriverResult::Rows {
            columns,
            rows,
            truncated,
            describes_source,
        })
    }

    /// The primary keys of the base tables `sources` name, one `SQLPrimaryKeys` each, every one
    /// on a published statement bounded by the command timeout (Stop and the deadline reach
    /// it); `None` when no column has a base table or a key could not be read. Stop between
    /// the lookups is the command's error.
    fn read_table_keys(
        &self,
        sources: &[ColumnSourceAttributes],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<TableKey>>> {
        let mut keys: Vec<TableKey> = Vec::new();
        for source in sources.iter().filter(|s| !s.base_table.is_empty()) {
            let table = (
                source.catalog.clone(),
                source.schema.clone(),
                source.base_table.clone(),
            );
            if keys.iter().any(|(t, _)| *t == table) {
                continue;
            }
            cancel.check()?;
            let Ok(statement) = self.published_statement(options) else {
                return Ok(None);
            };
            let key = primary_key_columns(
                statement,
                crate::catalog::absent_if_empty(&table.0),
                crate::catalog::absent_if_empty(&table.1),
                &table.2,
            );
            cancel.check()?;
            match key {
                Ok(key) => keys.push((table, key)),
                Err(_) => return Ok(None),
            }
        }
        Ok((!keys.is_empty()).then_some(keys))
    }

    /// Gives each column the origin the driver reported, its key flag from `SQLPrimaryKeys` of
    /// its base table; whether the result is described at all (some column has a base table
    /// and every base table's key could be read).
    fn attach_origins(
        &self,
        columns: &mut [DriverColumn],
        sources: &[ColumnSourceAttributes],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<bool> {
        let keys = self.read_table_keys(sources, options, cancel)?;
        Ok(apply_origins(
            &self.connection,
            columns,
            sources,
            keys.as_deref(),
        ))
    }

    /// Runs one command, handing over each result set as soon as it is read: a later result
    /// set that fails must not take the earlier ones with it.
    fn run_statement(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(DriverResult),
    ) -> GgsResult<()> {
        self.cursor = None;
        // ODBC binds by position: the parameters arrive in the order their markers appear.
        let bound: Vec<Box<dyn InputParameter>> = params
            .iter()
            .map(|(_, value)| to_parameter(value))
            .collect();
        let mut statement = self.published_statement(options)?;
        let first = statement
            .execute(sql, bound.as_slice())
            .map_err(map_error)?;
        // The cursor's statement is taken back without closing it: the results that follow
        // are walked below, from the first.
        let _ = first.map(odbc_api::CursorImpl::into_stmt);
        each_result(statement.as_stmt_ref(), &mut |result| {
            match result {
                Next::Rows(cursor) => on_result(self.read_result_set(cursor, options, cancel)?),
                Next::Count(count) => on_result(DriverResult::Affected(count)),
            }
            Ok(true)
        })
    }
}

/// One result of an executed statement: a row set to read, or the count of a statement that
/// returned none.
enum Next<'c, 's> {
    Rows(&'c mut odbc_api::CursorImpl<StatementRef<'s>>),
    Count(i64),
}

/// Walks every result of an executed statement in order, through `SQLMoreResults`: **Iterator**
/// (GoF) over row sets and row counts. A row set may come after a count (a procedure's UPDATE
/// then SELECT) or a count after a row set, and an error a later statement raises surfaces on the
/// move to it, so stopping at the first result lost rows and hid failures. `visit` returns
/// `false` to stop early; rows left unread are discarded by the move to the next result.
fn each_result(
    mut statement: StatementRef<'_>,
    visit: &mut dyn FnMut(Next<'_, '_>) -> GgsResult<bool>,
) -> GgsResult<()> {
    loop {
        let columns = statement
            .num_result_cols()
            .into_result(&statement)
            .map_err(map_error)?;
        let go_on = if columns > 0 {
            // SAFETY: the statement has an open result set with columns.
            let mut cursor = unsafe { odbc_api::CursorImpl::new(statement) };
            let go_on = visit(Next::Rows(&mut cursor));
            // Taken back without closing the cursor, which would discard the later results.
            statement = cursor.into_stmt();
            go_on?
        } else {
            let count = statement
                .row_count()
                .into_result(&statement)
                .map_err(map_error)?;
            visit(Next::Count(i64::try_from(count).unwrap_or(-1).max(-1)))?
        };
        if !go_on {
            return Ok(());
        }
        // SAFETY: no buffers are bound; every result is read through `get_data`.
        match unsafe { statement.more_results() } {
            odbc_api::handles::SqlResult::NoData => return Ok(()),
            other => other.into_result(&statement).map_err(map_error)?,
        }
    }
}

/// Reads a result set's rows into `push`, stopping one row past `max_rows` (zero: no cap) so
/// truncation is known rather than guessed; whether it was truncated.
fn read_rows(
    cursor: &mut impl Cursor,
    types: &[DataType],
    max_rows: usize,
    cancel: &CancellationToken,
    push: &mut dyn FnMut(Vec<Value>) -> GgsResult<()>,
) -> GgsResult<bool> {
    let mut read = 0usize;
    let mut text = Vec::new();
    while let Some(mut row) = cursor.next_row().map_err(map_error)? {
        // Besides `SQLCancel` (see `cancel_handle`), the token is honoured between rows.
        cancel.check()?;
        if max_rows > 0 && read >= max_rows {
            return Ok(true);
        }
        let mut values = Vec::with_capacity(types.len());
        for (index, data_type) in types.iter().enumerate() {
            values.push(read_value(
                &mut row,
                index as u16 + 1,
                data_type,
                &mut text,
            )?);
        }
        read += 1;
        push(values)?;
    }
    Ok(false)
}

/// A base table (catalogue, schema, name) and its primary key's columns.
type TableKey = ((String, String, String), Vec<String>);

/// Gives each column the origin the driver reported and its key flag from the base table's
/// key; whether the result is described at all.
fn apply_origins(
    connection: &Connection<'_>,
    columns: &mut [DriverColumn],
    sources: &[ColumnSourceAttributes],
    keys: Option<&[TableKey]>,
) -> bool {
    let Some(keys) = keys else {
        return false;
    };
    // The current catalogue is left out of the origin: some drivers report it as a file path,
    // which cannot qualify a name. Another catalogue is kept, so an edit goes to that database.
    let current = connection.current_catalog().unwrap_or_default();
    for (column, source) in columns.iter_mut().zip(sources) {
        column.origin = origin_of(source, keys, &current);
    }
    true
}

/// Where each result column comes from, and its base tables' keys (`None` when one could not
/// be read).
type Origins = (Vec<ColumnSourceAttributes>, Option<Vec<TableKey>>);

/// The origin of one column: none for an expression (no base table or column named).
fn origin_of(
    source: &ColumnSourceAttributes,
    keys: &[TableKey],
    current_catalog: &str,
) -> Option<ColumnOrigin> {
    if source.base_table.is_empty() || source.base_column.is_empty() {
        return None;
    }
    let key = keys
        .iter()
        .find(|((c, s, t), _)| {
            *c == source.catalog && *s == source.schema && *t == source.base_table
        })
        .map(|(_, key)| key);
    let is_key = key.is_some_and(|key| key.contains(&source.base_column));
    // The key's size, from SQLPrimaryKeys, so a result holding part of a composite key is not
    // taken as identifying its rows.
    let key_columns = key.map(Vec::len).filter(|n| is_key && *n > 0);
    Some(ColumnOrigin {
        catalog: (!source.catalog.is_empty()
            && !source.catalog.eq_ignore_ascii_case(current_catalog))
        .then(|| source.catalog.clone()),
        schema: (!source.schema.is_empty()).then(|| source.schema.clone()),
        table: source.base_table.clone(),
        column: source.base_column.clone(),
        is_key,
        key_columns,
        is_auto_increment: source.auto_increment,
        is_expression: false,
        is_read_only: false,
    })
}

/// The primary key's columns of one table, in key order (empty for none).
pub(crate) fn primary_key_columns<S: Statement>(
    statement: odbc_api::Preallocated<S>,
    catalog: Option<&str>,
    schema: Option<&str>,
    table: &str,
) -> GgsResult<Vec<String>> {
    let cursor = statement
        .into_primary_keys_cursor(catalog, schema, table)
        .map_err(map_error)?;
    // COLUMN_NAME, KEY_SEQ.
    let mut key: Vec<(i64, String)> = crate::ffi::catalogue_rows(cursor, &[4, 5])?
        .into_iter()
        .filter_map(|row| {
            let name = row.first()?.clone().filter(|n| !n.is_empty())?;
            Some((crate::ffi::number(row.get(1)?).unwrap_or(0), name))
        })
        .collect();
    key.sort_by_key(|(seq, _)| *seq);
    Ok(key.into_iter().map(|(_, name)| name).collect())
}

/// The columns of the current result set, and their ODBC types.
fn describe_result(cursor: &mut impl Cursor) -> GgsResult<(Vec<DriverColumn>, Vec<DataType>)> {
    let count = u16::try_from(cursor.num_result_cols().map_err(map_error)?).unwrap_or(0);
    let mut columns = Vec::with_capacity(usize::from(count));
    let mut types = Vec::with_capacity(usize::from(count));
    for index in 1..=count {
        let name = cursor.col_name(index).map_err(map_error)?;
        let data_type = cursor.col_data_type(index).map_err(map_error)?;
        columns.push(DriverColumn::new(
            name,
            type_name(&data_type),
            kind_of(&data_type),
        ));
        types.push(data_type);
    }
    Ok((columns, types))
}

/// Reads one field. Everything but binary data is fetched as text and parsed by kind: the driver
/// converts any type to text, so no value is lost when a driver reports a type oddly.
fn read_value(
    row: &mut CursorRow<'_>,
    column: u16,
    data_type: &DataType,
    text: &mut Vec<crate::ffi::text::Unit>,
) -> GgsResult<Value> {
    if matches!(kind_of(data_type), ValueKind::Bytes) {
        let mut bytes = Vec::new();
        let present = row.get_binary(column, &mut bytes).map_err(map_error)?;
        return Ok(if present {
            Value::Bytes(bytes)
        } else {
            Value::Null
        });
    }
    text.clear();
    if !crate::ffi::text::fetch(row, column, text).map_err(map_error)? {
        return Ok(Value::Null);
    }
    Ok(parse_value(&crate::ffi::text::decode(text), data_type))
}

/// Turns a field's text into the value its type promises, keeping the text where it does not
/// parse: a driver's odd rendering is shown as it is, never dropped.
pub(crate) fn parse_value(text: &str, data_type: &DataType) -> Value {
    let kind = kind_of(data_type);
    let parsed = match kind {
        ValueKind::Bool => parse_bool(text),
        ValueKind::Int => text.trim().parse::<i64>().ok().map(Value::Int),
        ValueKind::Float => text.trim().parse::<f64>().ok().map(Value::Float),
        ValueKind::Decimal => Some(Value::Decimal(text.trim().to_string())),
        ValueKind::Date => NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d")
            .ok()
            .map(Value::Date),
        ValueKind::Time => NaiveTime::parse_from_str(text.trim(), "%H:%M:%S%.f")
            .ok()
            .map(Value::Time),
        ValueKind::DateTime => NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%d %H:%M:%S%.f")
            .ok()
            .map(Value::DateTime),
        ValueKind::Uuid => uuid::Uuid::parse_str(text.trim()).ok().map(Value::Uuid),
        _ => None,
    };
    parsed.unwrap_or_else(|| Value::Text(text.to_string()))
}

/// A flag as drivers spell it: 1/0, true/false, Y/N, T/F, yes/no, in any case.
pub(crate) fn parse_bool(text: &str) -> Option<Value> {
    match text.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "t" | "y" | "yes" => Some(Value::Bool(true)),
        "0" | "false" | "f" | "n" | "no" => Some(Value::Bool(false)),
        _ => None,
    }
}

/// The kind of value a column holds, from its ODBC SQL type.
pub(crate) fn kind_of(data_type: &DataType) -> ValueKind {
    match data_type {
        DataType::Bit => ValueKind::Bool,
        DataType::TinyInt | DataType::SmallInt | DataType::Integer | DataType::BigInt => {
            ValueKind::Int
        }
        DataType::Real | DataType::Float { .. } | DataType::Double => ValueKind::Float,
        DataType::Numeric { .. } | DataType::Decimal { .. } => ValueKind::Decimal,
        DataType::Date => ValueKind::Date,
        DataType::Time { .. } => ValueKind::Time,
        DataType::Timestamp { .. } => ValueKind::DateTime,
        DataType::Binary { .. } | DataType::Varbinary { .. } | DataType::LongVarbinary { .. } => {
            ValueKind::Bytes
        }
        // SQL_GUID (-11) has no variant of its own.
        DataType::Other { data_type, .. } if data_type.0 == -11 => ValueKind::Uuid,
        _ => ValueKind::Text,
    }
}

/// The standard name of an ODBC SQL type; ODBC does not report the engine's own name for a
/// result column through `odbc-api`.
pub(crate) fn type_name(data_type: &DataType) -> String {
    match data_type {
        DataType::Unknown => "UNKNOWN".into(),
        DataType::Char { length } => sized("CHAR", length.map(|l| l.get())),
        DataType::WChar { length } => sized("NCHAR", length.map(|l| l.get())),
        DataType::Varchar { length } => sized("VARCHAR", length.map(|l| l.get())),
        DataType::WVarchar { length } => sized("NVARCHAR", length.map(|l| l.get())),
        DataType::LongVarchar { .. } => "LONGVARCHAR".into(),
        DataType::WLongVarchar { .. } => "WLONGVARCHAR".into(),
        DataType::Numeric { precision, scale } => format!("NUMERIC({precision},{scale})"),
        DataType::Decimal { precision, scale } => format!("DECIMAL({precision},{scale})"),
        DataType::Integer => "INTEGER".into(),
        DataType::SmallInt => "SMALLINT".into(),
        DataType::TinyInt => "TINYINT".into(),
        DataType::BigInt => "BIGINT".into(),
        DataType::Float { .. } => "FLOAT".into(),
        DataType::Real => "REAL".into(),
        DataType::Double => "DOUBLE".into(),
        DataType::Bit => "BIT".into(),
        DataType::Date => "DATE".into(),
        DataType::Time { .. } => "TIME".into(),
        DataType::Timestamp { .. } => "TIMESTAMP".into(),
        DataType::Binary { length } => sized("BINARY", length.map(|l| l.get())),
        DataType::Varbinary { length } => sized("VARBINARY", length.map(|l| l.get())),
        DataType::LongVarbinary { .. } => "LONGVARBINARY".into(),
        DataType::Other { data_type, .. } if data_type.0 == -11 => "GUID".into(),
        DataType::Other { .. } => "OTHER".into(),
    }
}

fn sized(name: &str, length: Option<usize>) -> String {
    match length {
        Some(length) => format!("{name}({length})"),
        None => name.to_string(),
    }
}

/// A value as an ODBC input parameter. Types ODBC has no portable binding for (dates, uuids,
/// intervals) go as their invariant text, which every driver converts on the way in.
pub(crate) fn to_parameter(value: &Value) -> Box<dyn InputParameter> {
    match value {
        Value::Null => Box::new(Option::<String>::None.into_parameter()),
        Value::Bool(b) => Box::new(Bit::from_bool(*b)),
        Value::Int(i) => Box::new(*i),
        Value::UInt(u) => match i64::try_from(*u) {
            Ok(i) => Box::new(i),
            Err(_) => Box::new(u.to_string().into_parameter()),
        },
        Value::Float(f) => Box::new(*f),
        Value::Bytes(bytes) => Box::new(bytes.clone().into_parameter()),
        // An interval goes as its invariant text, like dates: a bare number of microseconds
        // would be read by the driver as a plain integer.
        other => Box::new(
            other
                .to_invariant_string()
                .unwrap_or_default()
                .into_parameter(),
        ),
    }
}

/// An ODBC failure as the application's database error, keeping the SQLSTATE and the driver's
/// native code for the translator chain.
pub(crate) fn map_error(error: odbc_api::Error) -> GgsError {
    match &error {
        odbc_api::Error::Diagnostics { record, .. } => GgsError::Database {
            message: slice_to_cow_utf8(&record.message).into_owned(),
            sql_state: Some(record.state.as_str().to_string()),
            engine_code: Some(record.native_error.to_string()),
            position: None,
        },
        _ => GgsError::database(error.to_string()),
    }
}

/// SQLSTATE of a communication link failure: the class every reader of errors takes as a lost
/// connection.
pub(crate) const CONNECTION_LOST_SQLSTATE: &str = "08S01";

/// A database failure on a connection the driver reports dead, restated as a lost connection
/// (SQLSTATE [`CONNECTION_LOST_SQLSTATE`]); the driver's message and native code are kept.
pub(crate) fn connection_lost(error: GgsError) -> GgsError {
    match error {
        GgsError::Database {
            message,
            engine_code,
            position,
            ..
        } => GgsError::Database {
            message,
            sql_state: Some(CONNECTION_LOST_SQLSTATE.to_string()),
            engine_code,
            position,
        },
        other => other,
    }
}

/// SQLSTATE of an operation `SQLCancel` interrupted.
const CANCELLED_SQLSTATE: &str = "HY008";
/// SQLSTATE of a driver's own query timeout.
const TIMEOUT_SQLSTATE: &str = "HYT00";

/// The one reading of a failure that may come from Stop or the deadline: [`GgsError::Cancelled`]
/// when the token was cancelled; the shared timeout error when the client-side deadline fired or
/// the driver's own timeout did (HYT00); a cancellation when the driver says the operation was
/// cancelled (HY008); the error otherwise.
pub(crate) fn stopped(
    error: GgsError,
    cancel: &CancellationToken,
    timed_out: bool,
    timeout_seconds: u32,
) -> GgsError {
    let state = match &error {
        GgsError::Database {
            sql_state: Some(state),
            ..
        } => Some(state.as_str()),
        _ => None,
    };
    if cancel.is_cancelled() {
        GgsError::Cancelled
    } else if timed_out || (timeout_seconds > 0 && state == Some(TIMEOUT_SQLSTATE)) {
        timeout_error(timeout_seconds)
    } else if state == Some(CANCELLED_SQLSTATE) {
        GgsError::Cancelled
    } else {
        error
    }
}

impl DriverConnection for OdbcConnection {
    /// A driver with one active statement per connection closes the cursor on the next command.
    fn keeps_cursor_across_commands(&self) -> bool {
        !self.single_statement
    }

    fn run(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
        cancel.check()?;
        let mut results = Vec::new();
        self.bounded(options.timeout_seconds, cancel, |this| {
            this.run_statement(sql, params, options, cancel, &mut |r| results.push(r))
        })?;
        Ok((results, Vec::new()))
    }

    fn run_streaming(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(DriverResult),
        _on_message: &mut dyn FnMut(String),
    ) -> GgsResult<()> {
        cancel.check()?;
        self.bounded(options.timeout_seconds, cancel, |this| {
            this.run_statement(sql, params, options, cancel, on_result)
        })
    }

    /// Streams the first result set: rows are read one at a time and handed over batch by
    /// batch, so an export never holds the whole table.
    fn stream_rows(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        batch_size: usize,
        cancel: &CancellationToken,
        on_batch: &mut gogosql_data::RowBatchSink<'_>,
    ) -> GgsResult<()> {
        cancel.check()?;
        self.cursor = None;
        let bound: Vec<Box<dyn InputParameter>> = params
            .iter()
            .map(|(_, value)| to_parameter(value))
            .collect();
        self.bounded(options.timeout_seconds, cancel, |this| {
            let mut statement = this.published_statement(options)?;
            let first = statement
                .execute(sql, bound.as_slice())
                .map_err(map_error)?;
            let _ = first.map(odbc_api::CursorImpl::into_stmt);
            // The first row set is streamed; the results around it are still walked, so an
            // error a later statement raises is reported rather than lost.
            let mut batcher = gogosql_data::RowBatcher::new(batch_size, on_batch);
            let mut streamed: Option<Vec<DriverColumn>> = None;
            each_result(statement.as_stmt_ref(), &mut |result| {
                if let Next::Rows(cursor) = result
                    && streamed.is_none()
                {
                    let (columns, types) = describe_result(cursor)?;
                    read_rows(cursor, &types, options.max_rows, cancel, &mut |values| {
                        batcher.push(&columns, values)
                    })?;
                    streamed = Some(columns);
                }
                Ok(true)
            })?;
            batcher.finish(streamed.as_deref().unwrap_or_default())
        })
    }

    /// Nothing is known of the engine behind the driver, and SAVEPOINT is not universal (Access,
    /// many file drivers): a grid write inside the user's transaction is refused rather than
    /// risking the user's work on a statement that may not exist.
    fn supports_savepoints(&self) -> bool {
        false
    }

    fn open_row_cursor(
        &mut self,
        sql: &str,
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<DriverResult>> {
        self.cursor = None;
        cancel.check()?;
        self.bounded(options.timeout_seconds, cancel, |this| {
            this.open_cursor(sql, options, cancel)
        })
    }

    fn fetch_row_cursor(
        &mut self,
        rows: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<Vec<Value>>>> {
        // "Load more" carries no command timeout: Stop alone bounds it.
        Ok(self
            .bounded(0, cancel, |this| this.read_cursor(rows, cancel))?
            .map(|(rows, _)| rows))
    }

    fn close_row_cursor(&mut self) {
        self.cursor = None;
    }

    /// The product is the DBMS the driver reports, else "ODBC": the DBMS name reads better than
    /// the driver file. The version is the driver's `SQL_DBMS_VER`.
    fn server_info(&mut self) -> GgsResult<ServerInfo> {
        self.cursor = None;
        let product = self
            .connection
            .database_management_system_name()
            .ok()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| "ODBC".to_string());
        let database = self.connection.current_catalog().unwrap_or_default();
        let version = self.dbms_version();
        Ok(ServerInfo::new(product, version, database))
    }

    fn begin(&mut self) -> GgsResult<()> {
        self.cursor = None;
        self.connection.set_autocommit(false).map_err(map_error)
    }

    fn commit(&mut self) -> GgsResult<()> {
        self.end_transaction(|c| c.commit())
    }

    fn rollback(&mut self) -> GgsResult<()> {
        self.end_transaction(|c| c.rollback())
    }

    /// `SQLCancel` on the statement in flight, which ODBC allows from another thread.
    fn cancel_handle(&self) -> Option<CancelHandle> {
        let (running, stop) = (self.running.clone(), self.stop_requested.clone());
        Some(Box::new(move || {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            cancel_running(&running);
        }))
    }

    fn is_alive(&mut self) -> bool {
        !self.abandoned && !self.connection.is_dead().unwrap_or(true)
    }

    fn is_abandoned(&self) -> bool {
        self.abandoned
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        self.cursor = None;
        Some(self)
    }

    /// `SQL_ATTR_ACCESS_MODE` = `SQL_MODE_READ_ONLY` (1) or `SQL_MODE_READ_WRITE` (0), then read
    /// back: a driver that refuses it, or substitutes another mode ("option value changed"),
    /// did not honour it. Even one that reports it may only use it as a hint (the ODBC
    /// specification allows that), which is why the MCP classifier stays the first barrier.
    fn set_read_only(&mut self, read_only: bool) -> GgsResult<Option<bool>> {
        self.cursor = None;
        use odbc_api::sys::{
            ConnectionAttribute, IS_UINTEGER, Pointer, SQLGetConnectAttr, SQLSetConnectAttr,
            SqlReturn,
        };
        let hdbc = self.hdbc();
        let wanted = u32::from(read_only);
        // SAFETY: an integer attribute passed by value on a live connection handle.
        let set = unsafe {
            SQLSetConnectAttr(
                hdbc,
                ConnectionAttribute::ACCESS_MODE,
                wanted as usize as Pointer,
                IS_UINTEGER,
            )
        };
        if set != SqlReturn::SUCCESS && set != SqlReturn::SUCCESS_WITH_INFO {
            return Ok(Some(false));
        }
        let mut current: u32 = u32::MAX;
        // SAFETY: a u32 out-value for an integer attribute.
        let got = unsafe {
            SQLGetConnectAttr(
                hdbc,
                ConnectionAttribute::ACCESS_MODE,
                (&raw mut current).cast(),
                IS_UINTEGER,
                std::ptr::null_mut(),
            )
        };
        let read_back = got == SqlReturn::SUCCESS || got == SqlReturn::SUCCESS_WITH_INFO;
        Ok(Some(read_back && current == wanted))
    }
}
