//! Adapter: the `mysql` crate behind [`DriverConnection`].

use crate::params;
use crate::value::{ColumnShape, convert, kind_of, to_mysql, type_name};
use gogosql_abstractions::{CancellationToken, GgsError, GgsResult, ServerInfo, Value};
use gogosql_data::{
    CancelHandle, ColumnOrigin, CommandOptions, DriverColumn, DriverConnection, DriverResult,
    Parameter, RowBatchSink,
};
use mysql::consts::ColumnFlags;
use mysql::prelude::{Protocol, Queryable};
use mysql::{Conn, Opts, QueryResult};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One open MySQL or MariaDB connection.
pub struct MySqlConnection {
    /// The query whose rows are still arriving, kept for "Load more". Declared before `conn`,
    /// which it borrows, so it is dropped first.
    cursor: Option<MySqlCursor>,
    /// Boxed so its address is stable while the open cursor borrows it.
    conn: Box<Conn>,
    /// The server's id of this session, for `KILL QUERY`; read once, since the connection is
    /// borrowed by the cursor while a result is pending.
    connection_id: u32,
    /// Kept to open the side connection a `KILL QUERY` is sent through.
    opts: Opts,
    /// Set when this run sent its own `KILL QUERY`, after which the session is cleared of a
    /// kill that arrived too late to stop anything (see [`MySqlConnection::absorb_late_kill`]).
    killed: Arc<AtomicBool>,
}

impl MySqlConnection {
    pub(crate) fn new(conn: Conn, opts: Opts) -> Self {
        let connection_id = conn.connection_id();
        Self {
            cursor: None,
            conn: Box::new(conn),
            connection_id,
            opts,
            killed: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The `sql_mode` of this session, which decides how a backslash in a string is read.
    pub fn sql_mode(&mut self) -> GgsResult<String> {
        self.end_cursor();
        let mode: Option<Option<String>> = self
            .conn
            .query_first("SELECT @@SESSION.sql_mode")
            .map_err(map_error)?;
        Ok(mode.flatten().unwrap_or_default())
    }

    /// Interrupts the statement running on this connection from a second connection, the only
    /// way MySQL offers.
    fn interrupter(&self) -> impl Fn() + Send + Sync + Clone + 'static {
        let opts = self.opts.clone();
        let id = self.connection_id;
        move || match Conn::new(opts.clone()) {
            Ok(mut side) => {
                if let Err(error) = side.query_drop(format!("KILL QUERY {id}")) {
                    tracing::warn!(%error, "MySQL KILL QUERY failed");
                }
            }
            Err(error) => tracing::warn!(%error, "MySQL cancel connection failed"),
        }
    }

    /// Closes the open cursor before the connection is used for anything else: MySQL's protocol
    /// allows nothing on a connection while a result is still arriving. A plain read outside a
    /// transaction is stopped on the server (`KILL QUERY`) so the rest is not sent for nothing;
    /// otherwise the rest is read and discarded, as for a result cut at the row limit.
    fn end_cursor(&mut self) {
        let Some(cursor) = self.cursor.take() else {
            return;
        };
        if cursor.stoppable {
            self.killed.store(true, Ordering::SeqCst);
            (self.interrupter())();
        }
        drop(cursor);
        self.absorb_late_kill();
    }

    /// Reads up to `limit` rows (all for zero) from the open cursor, under a cancel watch; the
    /// cursor is closed once exhausted or failed.
    fn read_cursor(
        &mut self,
        limit: usize,
        timeout_seconds: u32,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<(Vec<Vec<Value>>, bool)>> {
        if self.cursor.is_none() {
            return Ok(None);
        }
        self.killed.store(false, Ordering::SeqCst);
        let killed = self.killed.clone();
        let interrupt = self.interrupter();
        let watch = CancelWatch::start(cancel, timeout_seconds, move || {
            killed.store(true, Ordering::SeqCst);
            interrupt();
        });
        let outcome = self
            .cursor
            .as_mut()
            .map(|c| c.read(limit, cancel))
            .unwrap_or(Ok((Vec::new(), true)));
        let timed_out = watch.finish(cancel);
        match outcome {
            Ok((rows, exhausted)) => {
                if exhausted || self.killed.load(Ordering::SeqCst) {
                    // Exhausted, or a kill that arrived after the read stopped the query anyway.
                    drop(self.cursor.take());
                    self.absorb_late_kill();
                }
                Ok(Some((rows, exhausted)))
            }
            Err(error) => {
                drop(self.cursor.take());
                self.absorb_late_kill();
                Err(if timed_out {
                    GgsError::database(format!(
                        "The command did not finish within {timeout_seconds} seconds and was cancelled."
                    ))
                } else if cancel.is_cancelled() {
                    GgsError::Cancelled
                } else {
                    error
                })
            }
        }
    }

    fn run_inner(
        &mut self,
        sql: &str,
        parameters: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(DriverResult),
        stream: Option<gogosql_data::RowBatcher<'_>>,
    ) -> GgsResult<u16> {
        let interrupt = self.interrupter();
        let killed = &self.killed;
        let interrupt = move || {
            killed.store(true, Ordering::SeqCst);
            interrupt();
        };
        if parameters.is_empty() {
            let result = self
                .conn
                .query_iter(sql)
                .map_err(|e| map_error_in(e, sql))?;
            read_results(result, sql, options, cancel, &interrupt, on_result, stream)
        } else {
            let names: Vec<String> = parameters.iter().map(|(n, _)| n.clone()).collect();
            let (text, order) = params::rewrite_named(sql, &names);
            let values: Vec<mysql::Value> =
                order.iter().map(|&i| to_mysql(&parameters[i].1)).collect();
            let result = self
                .conn
                .exec_iter(text, mysql::Params::Positional(values))
                .map_err(|e| map_error_in(e, sql))?;
            read_results(result, sql, options, cancel, &interrupt, on_result, stream)
        }
    }

    /// A `KILL QUERY` sent just as the statement finished finds the session idle; some servers
    /// then interrupt the next command instead. A throwaway statement takes that hit (error 1317,
    /// ignored) so that neither SHOW WARNINGS nor the user's next command does.
    fn absorb_late_kill(&mut self) {
        if self.killed.swap(false, Ordering::SeqCst) {
            let _ = self.conn.query_drop("DO 0");
        }
    }

    fn warnings(&mut self) -> Vec<String> {
        let rows: Vec<mysql::Row> = self.conn.query("SHOW WARNINGS").unwrap_or_default();
        rows.into_iter()
            .map(|row| {
                let cell = |i: usize| -> String {
                    match row.as_ref(i) {
                        Some(mysql::Value::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
                        Some(mysql::Value::Int(n)) => n.to_string(),
                        Some(mysql::Value::UInt(n)) => n.to_string(),
                        _ => String::new(),
                    }
                };
                format!("{} {}: {}", cell(0), cell(1), cell(2))
            })
            .collect()
    }
}

/// A plain read whose rows are read a batch at a time while the server keeps sending them:
/// **Iterator** (GoF) over a result pending on the connection between "Load more" requests.
struct MySqlCursor {
    /// Borrows the boxed connection of the owning [`MySqlConnection`].
    result: QueryResult<'static, 'static, 'static, mysql::Text>,
    shapes: Vec<ColumnShape>,
    /// A plain read outside a transaction: closing it early stops it on the server.
    stoppable: bool,
}

impl MySqlCursor {
    /// Up to `limit` rows (all for zero) and whether the result is exhausted.
    fn read(
        &mut self,
        limit: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<Vec<Value>>, bool)> {
        let mut out = Vec::with_capacity(limit.min(4096));
        while limit == 0 || out.len() < limit {
            if out.len() % 512 == 511 {
                cancel.check()?;
            }
            let Some(row) = self.result.next() else {
                return Ok((out, true));
            };
            let row = row.map_err(map_error)?;
            out.push(
                row.unwrap()
                    .into_iter()
                    .zip(&self.shapes)
                    .map(|(v, s)| convert(s, v))
                    .collect(),
            );
        }
        Ok((out, false))
    }
}

/// Reads every result set of a statement, stopping each at `max_rows`, and hands each over as
/// soon as it is read: a procedure whose third result fails still shows the first two. Returns
/// the number of warnings the server reported.
fn read_results<P: Protocol>(
    mut result: QueryResult<'_, '_, '_, P>,
    sql: &str,
    options: &CommandOptions,
    cancel: &CancellationToken,
    interrupt: &impl Fn(),
    on_result: &mut dyn FnMut(DriverResult),
    mut stream: Option<gogosql_data::RowBatcher<'_>>,
) -> GgsResult<u16> {
    let mut warnings = 0u16;
    while let Some(mut set) = result.iter() {
        let columns: Vec<mysql::Column> = set.columns().as_ref().to_vec();
        if columns.is_empty() {
            // A set without columns is either an OK packet or the error of a later statement;
            // the crate reports the latter only through the set's first item, and dropping the
            // set unread would swallow it.
            // The counts are read first: once `next` has run the set is spent and reports the
            // following state, so every UPDATE and DELETE used to count 0 rows (and the grid's
            // write-back, which checks for exactly one, rolled every edit back).
            let affected = set.affected_rows();
            let set_warnings = set.warnings();
            if let Some(Err(error)) = set.next() {
                return Err(map_error_in(error, sql));
            }
            warnings = warnings.saturating_add(set_warnings);
            on_result(DriverResult::Affected(
                i64::try_from(affected).unwrap_or(i64::MAX),
            ));
            continue;
        }
        let shapes: Vec<ColumnShape> = columns.iter().map(ColumnShape::of).collect();
        let driver_columns: Vec<DriverColumn> = columns
            .iter()
            .zip(&shapes)
            .map(|(c, s)| describe(c, s))
            .collect();
        if let Some(mut batcher) = stream.take() {
            // The first row set, streamed a batch at a time (DriverConnection::stream_rows).
            let mut read = 0usize;
            for row in set.by_ref() {
                let row = row.map_err(map_error)?;
                if options.max_rows > 0 && read >= options.max_rows {
                    if !options.in_transaction && params::is_plain_read(sql) {
                        interrupt();
                        batcher.finish(&driver_columns)?;
                        return Ok(warnings.saturating_add(set.warnings()));
                    }
                    break;
                }
                read += 1;
                if read.is_multiple_of(512) {
                    cancel.check()?;
                }
                batcher.push(
                    &driver_columns,
                    row.unwrap()
                        .into_iter()
                        .zip(&shapes)
                        .map(|(v, s)| convert(s, v))
                        .collect(),
                )?;
            }
            warnings = warnings.saturating_add(set.warnings());
            batcher.finish(&driver_columns)?;
            continue;
        }
        let mut rows = Vec::new();
        let mut truncated = false;
        for row in set.by_ref() {
            let row = row.map_err(map_error)?;
            if options.max_rows > 0 && rows.len() >= options.max_rows {
                // One row past the limit proves there were more. A plain read (one statement,
                // no calls that could write) outside a transaction is stopped on the server
                // too, so it does not send what nobody will look at. After our own kill nothing
                // more is read: the rest is drained by the driver, which ignores the 1317 the
                // kill causes, and no later statement exists for the kill to reach.
                truncated = true;
                if !options.in_transaction && params::is_plain_read(sql) {
                    interrupt();
                    let warnings = warnings.saturating_add(set.warnings());
                    on_result(DriverResult::Rows {
                        columns: driver_columns,
                        rows,
                        truncated,
                        describes_source: true,
                    });
                    return Ok(warnings);
                }
                break;
            }
            if rows.len() % 512 == 0 {
                cancel.check()?;
            }
            let values: Vec<Value> = row
                .unwrap()
                .into_iter()
                .zip(&shapes)
                .map(|(v, s)| convert(s, v))
                .collect();
            rows.push(values);
        }
        warnings = warnings.saturating_add(set.warnings());
        on_result(DriverResult::Rows {
            columns: driver_columns,
            rows,
            truncated,
            describes_source: true,
        });
    }
    Ok(warnings)
}

/// What the server said about a column: the original table and column (the alias aside), its
/// schema, and whether it is part of the primary key or numbered by the engine.
fn describe(column: &mysql::Column, shape: &ColumnShape) -> DriverColumn {
    let mut described = DriverColumn::new(column.name_str(), type_name(shape), kind_of(shape));
    let table = column.org_table_str();
    let name = column.org_name_str();
    if !table.is_empty() && !name.is_empty() {
        let flags = column.flags();
        let schema = column.schema_str();
        described.origin = Some(ColumnOrigin {
            catalog: None,
            schema: (!schema.is_empty()).then(|| schema.into_owned()),
            table: table.into_owned(),
            column: name.into_owned(),
            is_key: flags.contains(ColumnFlags::PRI_KEY_FLAG),
            is_auto_increment: flags.contains(ColumnFlags::AUTO_INCREMENT_FLAG),
            is_expression: false,
            is_read_only: false,
        });
    }
    described
}

impl DriverConnection for MySqlConnection {
    fn run(
        &mut self,
        sql: &str,
        parameters: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
        let mut results = Vec::new();
        let mut messages = Vec::new();
        self.run_streaming(
            sql,
            parameters,
            options,
            cancel,
            &mut |r| results.push(r),
            &mut |m| messages.push(m),
        )?;
        Ok((results, messages))
    }

    /// Each result set of a multi-result command (a procedure's SELECTs, a multi-statement text)
    /// is handed over as soon as it is read, so a later failure does not take the earlier grids
    /// with it.
    fn run_streaming(
        &mut self,
        sql: &str,
        parameters: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(DriverResult),
        on_message: &mut dyn FnMut(String),
    ) -> GgsResult<()> {
        cancel.check()?;
        self.end_cursor();
        self.killed.store(false, Ordering::SeqCst);
        let killed = self.killed.clone();
        let interrupt = self.interrupter();
        let watch = CancelWatch::start(cancel, options.timeout_seconds, move || {
            killed.store(true, Ordering::SeqCst);
            interrupt();
        });
        let outcome = self.run_inner(sql, parameters, options, cancel, on_result, None);
        let timed_out = watch.finish(cancel);
        self.absorb_late_kill();
        match outcome {
            // A kill that landed only after the statement had finished stopped nothing.
            Ok(warnings) => {
                // SHOW WARNINGS describes the last statement only, which is the one just run.
                if warnings > 0 {
                    self.warnings().into_iter().for_each(on_message);
                }
                Ok(())
            }
            Err(_) if timed_out => Err(GgsError::Database {
                message: format!(
                    "The command did not finish within {} seconds and was cancelled.",
                    options.timeout_seconds
                ),
                sql_state: Some("70100".into()),
                engine_code: Some("1317".into()),
                position: None,
            }),
            Err(_) if cancel.is_cancelled() => Err(GgsError::Cancelled),
            Err(error) => Err(error),
        }
    }

    fn stream_rows(
        &mut self,
        sql: &str,
        parameters: &[Parameter],
        options: &CommandOptions,
        batch_size: usize,
        cancel: &CancellationToken,
        on_batch: &mut RowBatchSink<'_>,
    ) -> GgsResult<()> {
        cancel.check()?;
        self.end_cursor();
        self.killed.store(false, Ordering::SeqCst);
        let killed = self.killed.clone();
        let interrupt = self.interrupter();
        let watch = CancelWatch::start(cancel, options.timeout_seconds, move || {
            killed.store(true, Ordering::SeqCst);
            interrupt();
        });
        let mut row_sets = 0usize;
        let outcome = {
            let mut counting = |batch: &[DriverColumn], rows: Vec<Vec<Value>>| {
                row_sets = 1;
                on_batch(batch, rows)
            };
            let batcher = gogosql_data::RowBatcher::new(batch_size, &mut counting);
            self.run_inner(sql, parameters, options, cancel, &mut |_| {}, Some(batcher))
        };
        let timed_out = watch.finish(cancel);
        self.absorb_late_kill();
        match outcome {
            Ok(_) if row_sets == 0 => on_batch(&[], Vec::new()),
            Ok(_) => Ok(()),
            Err(_) if timed_out => Err(GgsError::Database {
                message: format!(
                    "The command did not finish within {} seconds and was cancelled.",
                    options.timeout_seconds
                ),
                sql_state: Some("70100".into()),
                engine_code: Some("1317".into()),
                position: None,
            }),
            Err(_) if cancel.is_cancelled() => Err(GgsError::Cancelled),
            Err(error) => Err(error),
        }
    }

    /// The query is sent as text and its rows are read only as far as asked; the rest stays on
    /// the wire until "Load more" reads on or anything else on the connection closes it.
    fn open_row_cursor(
        &mut self,
        sql: &str,
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<DriverResult>> {
        self.end_cursor();
        cancel.check()?;
        // One statement (the session hands over plain queries only): several could return
        // several results.
        if !params::is_single_statement(sql) {
            return Ok(None);
        }
        // SAFETY: the connection is boxed (stable address) and outlives the cursor, which is
        // dropped first (field order, and `end_cursor` before every other use of `conn`); while
        // the cursor lives, `conn` is reached only through it.
        let conn: &'static mut Conn = unsafe { &mut *(&mut *self.conn as *mut Conn) };
        let result = match conn.query_iter(sql) {
            Ok(result) => result,
            Err(_) => return Ok(None),
        };
        let columns: Vec<mysql::Column> = result.columns().as_ref().to_vec();
        if columns.is_empty() {
            drop(result);
            return Ok(None);
        }
        let shapes: Vec<ColumnShape> = columns.iter().map(ColumnShape::of).collect();
        let driver_columns: Vec<DriverColumn> = columns
            .iter()
            .zip(&shapes)
            .map(|(c, s)| describe(c, s))
            .collect();
        self.cursor = Some(MySqlCursor {
            result,
            shapes,
            // A query calling a function that may write is read to the end rather than killed.
            stoppable: !options.in_transaction && params::is_plain_read(sql),
        });
        let Some((rows, exhausted)) =
            self.read_cursor(options.max_rows, options.timeout_seconds, cancel)?
        else {
            return Ok(None);
        };
        Ok(Some(DriverResult::Rows {
            columns: driver_columns,
            rows,
            truncated: !exhausted,
            describes_source: true,
        }))
    }

    fn fetch_row_cursor(
        &mut self,
        rows: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<Vec<Value>>>> {
        Ok(self.read_cursor(rows, 0, cancel)?.map(|(rows, _)| rows))
    }

    fn close_row_cursor(&mut self) {
        self.end_cursor();
    }

    fn server_info(&mut self) -> GgsResult<ServerInfo> {
        self.end_cursor();
        let row: Option<(Option<String>, Option<String>)> = self
            .conn
            .query_first("SELECT VERSION(), DATABASE()")
            .map_err(map_error)?;
        let (version, database) = row.unwrap_or_default();
        let version = version.unwrap_or_default();
        let product = if version.to_ascii_lowercase().contains("mariadb") {
            "MariaDB"
        } else {
            "MySQL"
        };
        Ok(ServerInfo::new(
            product,
            version,
            database.unwrap_or_default(),
        ))
    }

    fn begin(&mut self) -> GgsResult<()> {
        self.end_cursor();
        self.conn.query_drop("START TRANSACTION").map_err(map_error)
    }

    fn commit(&mut self) -> GgsResult<()> {
        self.end_cursor();
        self.conn.query_drop("COMMIT").map_err(map_error)
    }

    fn rollback(&mut self) -> GgsResult<()> {
        self.end_cursor();
        self.conn.query_drop("ROLLBACK").map_err(map_error)
    }

    fn cancel_handle(&self) -> Option<CancelHandle> {
        Some(Box::new(self.interrupter()))
    }

    fn is_alive(&mut self) -> bool {
        // A result still arriving proves the connection; a ping would break the protocol.
        if self.cursor.is_some() {
            return true;
        }
        self.conn.ping().is_ok()
    }
}

/// Interrupts the running command when the token is cancelled or the timeout elapses.
///
/// Both the cancel callback and the timer interrupt only while the command is still running:
/// `finish` clears `running` under the same lock, so a kill can never start after it returns and
/// reach the next command on the connection.
struct CancelWatch {
    registration: u64,
    stop: Option<std::sync::mpsc::Sender<()>>,
    timed_out: Arc<AtomicBool>,
    running: Arc<Mutex<bool>>,
}

impl CancelWatch {
    fn start(
        cancel: &CancellationToken,
        timeout_seconds: u32,
        interrupt: impl Fn() + Send + Sync + Clone + 'static,
    ) -> Self {
        let running = Arc::new(Mutex::new(true));
        let guarded = {
            let running = running.clone();
            let interrupt = interrupt.clone();
            move || {
                let running = running.lock().unwrap_or_else(|e| e.into_inner());
                if *running {
                    interrupt();
                }
            }
        };
        let registration = cancel.on_cancel(guarded);
        let timed_out = Arc::new(AtomicBool::new(false));
        let stop = (timeout_seconds > 0).then(|| {
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            let flag = timed_out.clone();
            let running = running.clone();
            std::thread::spawn(move || {
                if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_secs(u64::from(timeout_seconds)))
                {
                    let running = running.lock().unwrap_or_else(|e| e.into_inner());
                    if *running {
                        flag.store(true, Ordering::SeqCst);
                        interrupt();
                    }
                }
            });
            tx
        });
        Self {
            registration,
            stop,
            timed_out,
            running,
        }
    }

    fn finish(mut self, cancel: &CancellationToken) -> bool {
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = false;
        cancel.unregister(self.registration);
        drop(self.stop.take());
        self.timed_out.load(Ordering::SeqCst)
    }
}

/// [`map_error`] for an error raised by `sql`: the `near '…' at line N` of a syntax error
/// becomes an offset inside the statement, so the editor can underline the exact place.
pub fn map_error_in(error: mysql::Error, sql: &str) -> GgsError {
    match map_error(error) {
        GgsError::Database {
            message,
            sql_state,
            engine_code,
            position: None,
        } => {
            let position = gogosql_data::diagnostics::line_in_message(&message).and_then(|line| {
                gogosql_data::diagnostics::offset_from_line(
                    sql,
                    line,
                    gogosql_data::diagnostics::quoted_in_message(&message),
                )
            });
            GgsError::Database {
                message,
                sql_state,
                engine_code,
                position,
            }
        }
        other => other,
    }
}

/// Maps a driver error; the server's own errors keep their code and SQLSTATE.
pub fn map_error(error: mysql::Error) -> GgsError {
    match error {
        mysql::Error::MySqlError(e) => GgsError::Database {
            message: e.message,
            // 2006 gone away, 2013 lost during query, 4031 disconnected for inactivity, 1053
            // shutdown in progress: the connection is gone.
            sql_state: if matches!(e.code, 2006 | 2013 | 4031 | 1053) {
                Some(gogosql_abstractions::CONNECTION_LOST_SQLSTATE.to_string())
            } else {
                Some(e.state).filter(|s| !s.is_empty())
            },
            engine_code: Some(e.code.to_string()),
            position: None,
        },
        mysql::Error::IoError(e) => GgsError::connection_lost(e.to_string()),
        other => GgsError::database(other.to_string()),
    }
}
