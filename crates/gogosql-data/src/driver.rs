//! Adapter: one live engine connection. Each
//! provider adapts its native driver crate to this trait; nothing above the providers ever sees a
//! driver type.

use gogosql_abstractions::{CancellationToken, GgsResult, ServerInfo, Value, ValueKind};

/// Where a result column came from, as the engine itself reported it. `None` on a column means
/// the engine said nothing (an expression, or a driver that cannot describe its results).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ColumnOrigin {
    /// The catalogue (database) of the table, when the engine names one. A driver leaves it out
    /// when it is the connection's current catalogue and qualifying with it is not portable;
    /// when set, edits are written to `catalog.schema.table`.
    pub catalog: Option<String>,
    pub schema: Option<String>,
    pub table: String,
    pub column: String,
    pub is_key: bool,
    /// How many columns the table's key has, when the driver knows it. A key column counts as
    /// the key only when the result holds all of them (see [`crate::identity::resolve`]);
    /// `None` means the driver already vouched for the whole key when it set `is_key`.
    pub key_columns: Option<usize>,
    pub is_auto_increment: bool,
    pub is_expression: bool,
    pub is_read_only: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DriverColumn {
    pub name: String,
    pub engine_type_name: String,
    pub kind: ValueKind,
    pub origin: Option<ColumnOrigin>,
    /// An internal column the driver added to the statement to find rows again (Oracle's ROWID
    /// on a table without a primary key): kept for editing, never shown.
    pub hidden: bool,
}

impl DriverColumn {
    pub fn new(
        name: impl Into<String>,
        engine_type_name: impl Into<String>,
        kind: ValueKind,
    ) -> Self {
        Self {
            name: name.into(),
            engine_type_name: engine_type_name.into(),
            kind,
            origin: None,
            hidden: false,
        }
    }
}

/// One outcome of a command; a batch can produce several.
#[derive(Debug, Clone, PartialEq)]
pub enum DriverResult {
    Rows {
        columns: Vec<DriverColumn>,
        rows: Vec<Vec<Value>>,
        /// More rows existed than `max_rows`.
        truncated: bool,
        /// The driver can describe where columns come from; `false` makes the result
        /// `UnknownSource` rather than `Computed`.
        describes_source: bool,
    },
    /// Rows affected; `-1` when the engine does not say.
    Affected(i64),
}

/// How one command runs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CommandOptions {
    /// Zero means unlimited.
    pub max_rows: usize,
    /// Zero disables the timeout.
    pub timeout_seconds: u32,
    /// The user has a transaction open on this connection. Past `max_rows` a driver normally
    /// stops the server sending the rest (cancelling the command); inside a transaction it must
    /// read the rest instead, because a cancelled statement aborts the transaction on PostgreSQL
    /// and losing the user's transaction is worse than waiting.
    pub in_transaction: bool,
    /// The result is shown in the editable grid. A driver that has to work to say where its
    /// columns come from (Oracle reads the statement back and asks the dictionary) does so only
    /// then, so catalogue reads, exports and the like run exactly the statement they were given.
    pub describe_source: bool,
}

/// A named parameter: the binding name (already shaped by `Dialect::parameter_binding_name`)
/// and its value.
pub type Parameter = (String, Value);

/// A thread-safe handle that interrupts the command running on a connection.
pub type CancelHandle = Box<dyn Fn() + Send + Sync>;

pub trait DriverConnection: Send {
    /// Runs one statement (or batch) and returns every outcome, plus informational messages.
    fn run(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<DriverResult>, Vec<String>)>;

    /// The engine's identity and version.
    fn server_info(&mut self) -> GgsResult<ServerInfo>;

    fn begin(&mut self) -> GgsResult<()>;
    fn commit(&mut self) -> GgsResult<()>;
    fn rollback(&mut self) -> GgsResult<()>;

    /// A handle that cancels the running command from another thread, where the driver can.
    fn cancel_handle(&self) -> Option<CancelHandle> {
        None
    }

    /// Whether the driver gave the connection up: a call that would not end, even after a
    /// cancel, was left to finish on its own thread. The session drops such a connection after
    /// the work that abandoned it and reconnects on the next use; nothing else is called on it.
    fn is_abandoned(&self) -> bool {
        false
    }

    /// Whether the connection is still usable.
    fn is_alive(&mut self) -> bool {
        true
    }

    /// Asks the driver to make the connection read-only (`true`) or writable again (`false`), the
    /// way ODBC's `SQL_ATTR_ACCESS_MODE` does. `Ok(Some(honoured))` says whether the driver
    /// reports the mode as set (several accept the call and ignore it, so the answer is read
    /// back); `Ok(None)` means the connection has no such switch. Engines with read-only
    /// transactions do not need it and keep the default.
    fn set_read_only(&mut self, _read_only: bool) -> GgsResult<Option<bool>> {
        Ok(None)
    }

    /// The concrete adapter, for a provider's own readers that need the native driver beyond SQL
    /// text (ODBC's catalogue lives in `SQLTables`/`SQLColumns`, not in any query). `None` by
    /// default; nothing outside the provider that implements it should call it.
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        None
    }

    /// Runs one statement (or batch), handing over each outcome and message as soon as it is
    /// known. The executor uses this, so that result sets read before a later one in the same
    /// batch fails are still shown: a batch whose second result divides by zero must not lose the
    /// first grid along with it. Results handed over before an `Err` stay valid.
    ///
    /// The default runs [`DriverConnection::run`] and forwards what it returned, which is all a
    /// driver producing one outcome per command needs. Drivers that can return several result
    /// sets per command (SQL Server, MySQL, PostgreSQL simple query, ODBC) should override it and
    /// hand over each result as soon as it is read, before reading the next.
    fn run_streaming(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(DriverResult),
        on_message: &mut dyn FnMut(String),
    ) -> GgsResult<()> {
        let (results, messages) = self.run(sql, params, options, cancel)?;
        results.into_iter().for_each(&mut *on_result);
        messages.into_iter().for_each(&mut *on_message);
        Ok(())
    }

    /// Streams the first row set of a statement a batch at a time, so a large export never holds
    /// the whole result in memory. `on_batch` receives the columns and up to `batch_size` rows; it
    /// is called at least once (with no rows for an empty result, and with no columns when the
    /// statement returns no row set), and an `Err` it returns stops the read. `options.max_rows`
    /// caps the rows as for [`DriverConnection::run`]. Later statements of a batch still run.
    ///
    /// The default runs [`DriverConnection::run`] and hands the collected rows over in batches;
    /// drivers that can read a row set incrementally override it.
    #[allow(clippy::too_many_arguments)]
    fn stream_rows(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        batch_size: usize,
        cancel: &CancellationToken,
        on_batch: &mut RowBatchSink<'_>,
    ) -> GgsResult<()> {
        cancel.check()?;
        let (results, _) = self.run(sql, params, options, cancel)?;
        for result in results {
            if let DriverResult::Rows { columns, rows, .. } = result {
                return hand_over_in_batches(&columns, rows, batch_size, cancel, on_batch);
            }
        }
        on_batch(&[], Vec::new())
    }

    /// Opens a native row cursor over one query, for "Load more" on engines whose cursor lives in
    /// the client library rather than in SQL: **Iterator** (GoF) over a result kept open on this
    /// connection. Returns the first `options.max_rows` rows (all of them when zero) as
    /// [`DriverResult::Rows`]; `truncated` there means the cursor stays open and
    /// [`DriverConnection::fetch_row_cursor`] reads on. `Ok(None)` (the default) when the driver
    /// has no such cursor or the statement is not a plain query: nothing ran, and the caller runs
    /// it the ordinary way. That is decided before execution (prepare or describe refused, not a
    /// query, a locking read); once the statement has been sent, its failure is returned as `Err`
    /// and reported as the statement's error, never run a second time; a statement that ran and
    /// returned no result set answers [`DriverResult::Affected`], also never run again. The command timeout and
    /// the cancellation token cover the execution as well as the reading. A connection holds one
    /// cursor at a time; opening one closes the last.
    fn open_row_cursor(
        &mut self,
        _sql: &str,
        _options: &CommandOptions,
        _cancel: &CancellationToken,
    ) -> GgsResult<Option<DriverResult>> {
        Ok(None)
    }

    /// The next `rows` rows of the open native cursor; fewer than asked means it is exhausted
    /// (and closed). `Ok(None)` when no cursor is open any more: drivers whose connection cannot
    /// run anything else while a result is pending (MySQL's protocol, DuckDB's streaming result)
    /// close it before any other command.
    fn fetch_row_cursor(
        &mut self,
        _rows: usize,
        _cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<Vec<Value>>>> {
        Ok(None)
    }

    /// Closes the native cursor, if one is open.
    fn close_row_cursor(&mut self) {}

    /// Whether an open native cursor survives another command on the same connection (a
    /// catalogue read, a keep-alive ping). `false` for drivers whose protocol cannot run
    /// anything while a result is pending (MySQL, DuckDB's streaming result): the session then
    /// closes its cursors before such a command, so "Load more" says the result was re-run
    /// instead of finding the cursor silently gone.
    fn keeps_cursor_across_commands(&self) -> bool {
        true
    }

    /// Whether the server reported, since the last call, that a session variable the dialect
    /// was read from changed ([`crate::DatabaseProvider::dialect_for_connection`]): MySQL's
    /// session-state tracking reports a `SET time_zone` or `SET sql_mode` run anywhere, inside a
    /// stored procedure or a prepared statement included. Asked after every statement; the
    /// report is cleared. `false` by default, where the engine reports nothing.
    fn take_session_variables_changed(&mut self) -> bool {
        false
    }

    /// Called before a script (a batch of statements run one after another) starts: the driver
    /// takes a **Memento** (GoF) of the connection settings a script may switch off for a
    /// while and put back at its end (SQLite's `PRAGMA foreign_keys` around a table rebuild).
    /// The default keeps nothing.
    fn script_started(&mut self) {}

    /// Called when a script ends. `stopped_early` says it did not reach its last statement (an
    /// error with "stop on error", a cancel): the settings saved by
    /// [`DriverConnection::script_started`] are then put back, at once or, when the failure left a
    /// transaction open, as soon as it ends, so an interrupted script never leaves the
    /// connection in its temporary state. A script that ran to its end keeps what it set.
    fn script_finished(&mut self, _stopped_early: bool) {}

    /// What the server says about the session's transaction right now, asked after every batch
    /// by an engine whose sessions can hold a transaction without a BEGIN (MySQL's
    /// `autocommit = 0`, SQL Server's `IMPLICIT_TRANSACTIONS ON`), so Commit, the quit warning
    /// and idle disconnect see work the statements alone do not show (a mode set by a procedure
    /// or the connection's init command). `None`: the engine has no such mode, or cannot be asked
    /// now (a streaming result holds the connection); the state read from the statements stands.
    fn transaction_status(&mut self) -> Option<GgsResult<ServerTransaction>> {
        None
    }

    /// Whether the connection supports transactions at all (BEGIN/COMMIT/ROLLBACK). An engine or
    /// driver without them gets each statement committed on its own; callers that would wrap
    /// work in a transaction check this first.
    fn supports_transactions(&self) -> bool {
        true
    }

    /// Where the columns of the first result of `sql` come from, asked of the engine without
    /// running the statement, one entry per visible column. Used for a result read through a
    /// server cursor: the cursor's fetches return rows only, so the engine never says there which
    /// table they come from, and the result would read as of unknown source (not editable) even
    /// when its table has a key. `None` when the engine cannot tell, or will not now.
    fn describe_result(
        &mut self,
        _sql: &str,
        _cancel: &CancellationToken,
    ) -> Option<Vec<Option<ColumnOrigin>>> {
        None
    }

    /// Whether the connection supports savepoints, which let a grid write inside the user's open
    /// transaction be undone without undoing the user's own earlier work. Where it does not, such
    /// a write is refused rather than risking that work.
    fn supports_savepoints(&self) -> bool {
        true
    }

    /// Sets a savepoint; `name` is a plain identifier chosen by the application, never user text.
    /// Standard SQL by default; SQL Server overrides with `SAVE TRANSACTION name`.
    fn savepoint(&mut self, name: &str) -> GgsResult<()> {
        self.execute(&format!("SAVEPOINT {name}"), &[]).map(|_| ())
    }

    /// Undoes everything since the savepoint, leaving the transaction open. Standard SQL by
    /// default; SQL Server overrides with `ROLLBACK TRANSACTION name`, Oracle with
    /// `ROLLBACK TO name`.
    fn rollback_to_savepoint(&mut self, name: &str) -> GgsResult<()> {
        self.execute(&format!("ROLLBACK TO SAVEPOINT {name}"), &[])
            .map(|_| ())
    }

    /// Forgets a savepoint, keeping what was done since. Standard SQL by default; SQL Server and
    /// Oracle have no such statement and override this with a no-op.
    fn release_savepoint(&mut self, name: &str) -> GgsResult<()> {
        self.execute(&format!("RELEASE SAVEPOINT {name}"), &[])
            .map(|_| ())
    }

    /// Convenience: the first row set of a query (empty when it returns none).
    fn query(
        &mut self,
        sql: &str,
        params: &[Parameter],
    ) -> GgsResult<(Vec<DriverColumn>, Vec<Vec<Value>>)> {
        let (results, _) = self.run(
            sql,
            params,
            &CommandOptions::default(),
            &CancellationToken::none(),
        )?;
        for r in results {
            if let DriverResult::Rows { columns, rows, .. } = r {
                return Ok((columns, rows));
            }
        }
        Ok((Vec::new(), Vec::new()))
    }

    /// Convenience: runs a statement and returns the rows affected.
    fn execute(&mut self, sql: &str, params: &[Parameter]) -> GgsResult<i64> {
        self.execute_with(
            sql,
            params,
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
    }

    /// [`DriverConnection::execute`] under a timeout and a token: what may wait on a lock.
    fn execute_with(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<i64> {
        let (results, _) = self.run(sql, params, options, cancel)?;
        Ok(results
            .iter()
            .filter_map(|r| {
                if let DriverResult::Affected(n) = r {
                    Some(*n)
                } else {
                    None
                }
            })
            .sum())
    }

    /// Runs one data-changing statement the application built (a grid write) and returns the
    /// rows *that statement* changed, `-1` when the engine does not say. Unlike
    /// [`DriverConnection::execute_with`], which adds up every count of a batch, the counts of
    /// work the statement set off (a trigger's own INSERT into an audit table) are not
    /// included: a one-row UPDATE on a table with such a trigger must read as one row.
    ///
    /// The default takes the last count the statement reported: a trigger runs inside the
    /// statement, so its counts arrive before the statement's own. SQL Server overrides it,
    /// since its driver cannot tell the two apart from the tokens.
    fn execute_counted(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<i64> {
        let (results, _) = self.run(sql, params, options, cancel)?;
        Ok(own_count(&results))
    }

    /// Convenience: the first column of every row as text (NULLs skipped).
    fn query_strings(&mut self, sql: &str, params: &[Parameter]) -> GgsResult<Vec<String>> {
        let (_, rows) = self.query(sql, params)?;
        Ok(rows
            .into_iter()
            .filter_map(|r| r.into_iter().next().and_then(|v| v.to_invariant_string()))
            .collect())
    }
}

/// The session's transaction as the server reports it ([`DriverConnection::transaction_status`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerTransaction {
    /// The session keeps a transaction open after every statement until a COMMIT or ROLLBACK.
    pub implicit_mode: bool,
    /// Whether a transaction is open now; `None` when the engine cannot say (MySQL), and the
    /// statements run since the last COMMIT or ROLLBACK decide.
    pub open: Option<bool>,
}

/// The count of the statement itself among the outcomes of one statement: the last
/// [`DriverResult::Affected`] (see [`DriverConnection::execute_counted`]); `-1` when there is
/// none.
pub fn own_count(results: &[DriverResult]) -> i64 {
    results
        .iter()
        .rev()
        .find_map(|r| match r {
            DriverResult::Affected(n) => Some(*n),
            DriverResult::Rows { .. } => None,
        })
        .unwrap_or(-1)
}

/// The columns and rows of one row set.
pub type RowSet = (Vec<DriverColumn>, Vec<Vec<Value>>);

/// What receives a streamed row set a batch at a time (see [`DriverConnection::stream_rows`]).
pub type RowBatchSink<'a> = dyn FnMut(&[DriverColumn], Vec<Vec<Value>>) -> GgsResult<()> + 'a;

/// Hands collected rows to a [`DriverConnection::stream_rows`] callback, `batch_size` at a time
/// (at least one call, even for no rows), checking for cancellation between batches.
pub fn hand_over_in_batches(
    columns: &[DriverColumn],
    rows: Vec<Vec<Value>>,
    batch_size: usize,
    cancel: &CancellationToken,
    on_batch: &mut RowBatchSink<'_>,
) -> GgsResult<()> {
    let size = batch_size.max(1);
    if rows.is_empty() {
        return on_batch(columns, rows);
    }
    let mut rows = rows.into_iter().peekable();
    while rows.peek().is_some() {
        cancel.check()?;
        on_batch(columns, rows.by_ref().take(size).collect())?;
    }
    Ok(())
}

/// Collects rows into batches of `batch_size` and hands each full batch over: the building block
/// of a driver's own [`DriverConnection::stream_rows`].
pub struct RowBatcher<'a> {
    pub batch: Vec<Vec<Value>>,
    pub batch_size: usize,
    pub handed: bool,
    pub on_batch: &'a mut RowBatchSink<'a>,
    /// Rows pushed so far.
    seen: usize,
}

impl<'a> RowBatcher<'a> {
    pub fn new(batch_size: usize, on_batch: &'a mut RowBatchSink<'a>) -> Self {
        let batch_size = batch_size.max(1);
        Self {
            batch: Vec::with_capacity(batch_size.min(4096)),
            batch_size,
            handed: false,
            on_batch,
            seen: 0,
        }
    }

    /// How many rows were pushed so far, handed over or not.
    pub fn rows_seen(&self) -> usize {
        self.seen
    }

    /// Adds a row; hands the batch over once it is full.
    pub fn push(&mut self, columns: &[DriverColumn], row: Vec<Value>) -> GgsResult<()> {
        self.batch.push(row);
        self.seen += 1;
        if self.batch.len() >= self.batch_size {
            self.flush(columns)?;
        }
        Ok(())
    }

    /// Hands over what is left; always hands over at least once.
    pub fn finish(mut self, columns: &[DriverColumn]) -> GgsResult<()> {
        if !self.batch.is_empty() || !self.handed {
            self.flush(columns)?;
        }
        Ok(())
    }

    fn flush(&mut self, columns: &[DriverColumn]) -> GgsResult<()> {
        self.handed = true;
        let batch = std::mem::replace(
            &mut self.batch,
            Vec::with_capacity(self.batch_size.min(4096)),
        );
        (self.on_batch)(columns, batch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_own_count_is_the_last_one_reported() {
        // A trigger's audit INSERT (1) reaches the client before the UPDATE's own count (1).
        let results = [DriverResult::Affected(1), DriverResult::Affected(1)];
        assert_eq!(own_count(&results), 1);
        let results = [DriverResult::Affected(5), DriverResult::Affected(0)];
        assert_eq!(own_count(&results), 0);
        assert_eq!(own_count(&[]), -1);
    }
}
