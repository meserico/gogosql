//! Adapter: the `mysql` crate behind [`DriverConnection`].

use crate::params;
use crate::value::{ColumnShape, convert, kind_of, to_mysql, type_name};
use gogosql_abstractions::{CancellationToken, GgsError, GgsResult, ServerInfo, Value};
use gogosql_data::cancel::{CancelWatch, timeout_error};
use gogosql_data::{
    CancelHandle, ColumnOrigin, CommandOptions, DriverColumn, DriverConnection, DriverResult,
    Parameter, RowBatchSink,
};
use mysql::consts::ColumnFlags;
use mysql::prelude::{Protocol, Queryable};
use mysql::{Conn, Opts, QueryResult};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// One open MySQL or MariaDB connection.
pub struct MySqlConnection {
    /// The connection and the query whose rows are still arriving, kept for "Load more".
    session: session::Session,
    /// The server's id of this session, for `KILL QUERY`; read once, since the connection is
    /// borrowed by the cursor while a result is pending.
    connection_id: u32,
    /// Kept to open the side connection a `KILL QUERY` is sent through.
    opts: Opts,
    /// Set when this run sent its own `KILL QUERY`, after which the session is cleared of a
    /// kill that arrived too late to stop anything (see [`MySqlConnection::absorb_late_kill`]).
    killed: Arc<AtomicBool>,
    /// The size of each result table's key, read on a side connection and cached.
    key_sizes: crate::keys::KeySizes,
    /// The session zone a bound zoned value is written in.
    bind_zone: crate::bind_zone::BindZone,
}

impl MySqlConnection {
    pub(crate) fn new(conn: Conn, opts: Opts) -> Self {
        let connection_id = conn.connection_id();
        Self {
            session: session::Session::new(conn),
            connection_id,
            key_sizes: crate::keys::KeySizes::new(opts.clone()),
            opts,
            killed: Arc::new(AtomicBool::new(false)),
            bind_zone: Default::default(),
        }
    }

    /// The parameter values for the binary protocol. A zoned value becomes the session zone's
    /// local time ([`crate::bind_zone::BindZone`]), as its literal would; when the server cannot
    /// say its zone, the value keeps its own offset's time.
    fn bind_values(&mut self, parameters: &[Parameter], order: &[usize]) -> Vec<mysql::Value> {
        let Self {
            session, bind_zone, ..
        } = self;
        order
            .iter()
            .map(|&i| match &parameters[i].1 {
                Value::DateTimeTz(zoned) => {
                    let local = bind_zone.local(
                        zoned,
                        session,
                        |session| {
                            session
                                .conn()
                                .query_first::<(String, String), _>(
                                    "SELECT @@session.time_zone, @@system_time_zone",
                                )
                                .ok()
                                .flatten()
                        },
                        |session, utc, epoch| {
                            session
                                .conn()
                                .exec_first::<i64, _, _>(
                                    "SELECT TIMESTAMPDIFF(SECOND, CAST(? AS DATETIME), FROM_UNIXTIME(?))",
                                    (utc.format("%Y-%m-%d %H:%M:%S").to_string(), epoch),
                                )
                                .ok()
                                .flatten()
                        },
                    );
                    to_mysql(&local.map_or_else(|| Value::DateTimeTz(*zoned), Value::DateTime))
                }
                value => to_mysql(value),
            })
            .collect()
    }

    /// Interrupts the statement running on this connection from a second connection, the only
    /// way MySQL offers. Every kill (Stop, timeout, the session's cancel handle, closing a
    /// cursor) goes through here and raises `killed` first, so a kill that finds the session
    /// idle is always absorbed before the next command ([`Self::absorb_late_kill`]).
    fn interrupter(&self) -> impl Fn() + Send + Sync + Clone + 'static {
        let opts = self.opts.clone();
        let id = self.connection_id;
        let killed = self.killed.clone();
        move || {
            killed.store(true, Ordering::SeqCst);
            match Conn::new(opts.clone()) {
                Ok(mut side) => {
                    if let Err(error) = side.query_drop(format!("KILL QUERY {id}")) {
                        tracing::warn!(%error, "MySQL KILL QUERY failed");
                    }
                }
                Err(error) => tracing::warn!(%error, "MySQL cancel connection failed"),
            }
        }
    }

    /// Starts the Stop/timeout watch of one command. A kill still pending from an earlier one
    /// (it found the session idle) is absorbed first, never just forgotten; with a cursor open
    /// it is left set, since it was aimed at that cursor's query.
    fn watch(&mut self, cancel: &CancellationToken, timeout_seconds: u32) -> CancelWatch {
        if !self.session.has_cursor() {
            self.absorb_late_kill();
        }
        CancelWatch::start(cancel, timeout_seconds, self.interrupter())
    }

    /// Closes the open cursor before the connection is used for anything else: MySQL's protocol
    /// allows nothing on a connection while a result is still arriving. A plain read outside a
    /// transaction is stopped on the server (`KILL QUERY`) so the rest is not sent for nothing;
    /// otherwise the rest is read and discarded, as for a result cut at the row limit.
    fn end_cursor(&mut self) {
        let Some(cursor) = self.session.take_cursor() else {
            return;
        };
        if cursor.stoppable {
            (self.interrupter())();
        }
        drop(cursor);
        self.absorb_late_kill();
    }

    /// Reads up to `limit` rows (all for zero) from the open cursor under `watch`, which the
    /// caller started (before the query was sent, for the first read); the cursor is closed
    /// once exhausted or failed.
    fn read_cursor(
        &mut self,
        limit: usize,
        timeout_seconds: u32,
        watch: CancelWatch,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<(Vec<Vec<Value>>, bool)>> {
        if !self.session.has_cursor() {
            watch.finish(cancel);
            self.absorb_late_kill();
            return Ok(None);
        }
        let outcome = self
            .session
            .cursor_mut()
            .map(|c| c.read(limit, cancel))
            .unwrap_or(Ok((Vec::new(), true)));
        let timed_out = watch.finish(cancel);
        match outcome {
            Ok((rows, exhausted)) => {
                // Exhausted, or a kill that arrived after the read stopped the query anyway:
                // either way no row follows, and the result says so (no "Load more" offered
                // for a cursor that is gone).
                let ended = exhausted || self.killed.load(Ordering::SeqCst);
                if ended {
                    drop(self.session.take_cursor());
                    self.absorb_late_kill();
                }
                Ok(Some((rows, ended)))
            }
            Err(error) => {
                drop(self.session.take_cursor());
                self.absorb_late_kill();
                Err(if timed_out {
                    timeout_error(timeout_seconds)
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
        if params::changes_schema(sql) {
            self.key_sizes.forget();
        }
        if crate::changes_dialect(sql) {
            self.bind_zone.forget();
        }
        let keys = self.key_sizes.clone();
        if parameters.is_empty() {
            let result = self
                .session
                .conn()
                .query_iter(sql)
                .map_err(|e| map_error_in(e, sql))?;
            read_results(
                result,
                &Command {
                    sql,
                    options,
                    cancel,
                },
                &interrupt,
                &keys,
                on_result,
                stream,
            )?;
        } else {
            let names: Vec<String> = parameters.iter().map(|(n, _)| n.clone()).collect();
            let (text, order) = params::rewrite_named(sql, &names);
            let values = self.bind_values(parameters, &order);
            let result = self
                .session
                .conn()
                .exec_iter(text, mysql::Params::Positional(values))
                .map_err(|e| map_error_in(e, sql))?;
            read_results(
                result,
                &Command {
                    sql,
                    options,
                    cancel,
                },
                &interrupt,
                &keys,
                on_result,
                stream,
            )?;
        }
        // The connection keeps the last OK (or end-of-rows) packet, which is the last
        // statement's: the one SHOW WARNINGS describes. A row set's own count is not readable
        // from the result, whose state has moved on once its rows are read.
        Ok(self.session.conn().warnings())
    }

    /// A `KILL QUERY` sent just as the statement finished finds the session idle; some servers
    /// then interrupt the next command instead. A throwaway statement takes that hit (error 1317,
    /// ignored) so that neither SHOW WARNINGS nor the user's next command does.
    fn absorb_late_kill(&mut self) {
        if self.killed.swap(false, Ordering::SeqCst) {
            let _ = self.session.conn().query_drop("DO 0");
        }
    }

    fn warnings(&mut self) -> Vec<String> {
        let rows: Vec<mysql::Row> = self
            .session
            .conn()
            .query("SHOW WARNINGS")
            .unwrap_or_default();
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
/// **Proxy** (GoF): the only owner of the connection and of the cursor that borrows it. Its
/// fields are private to this module, so the compiler guarantees that the connection is reached
/// only through [`Session::conn`], which closes any open cursor first: the two can never hold a
/// live `&mut Conn` at once.
mod session {
    use super::{ColumnShape, GgsResult, MySqlCursor, map_error_in};
    use mysql::prelude::Queryable;
    use mysql::{Conn, QueryResult, Text};

    pub(super) struct Session {
        /// Declared before `conn`, which it borrows, so it is dropped first.
        cursor: Option<MySqlCursor>,
        /// Boxed so its address is stable while the open cursor borrows it.
        conn: Box<Conn>,
    }

    impl Session {
        pub(super) fn new(conn: Conn) -> Self {
            Self {
                cursor: None,
                conn: Box::new(conn),
            }
        }

        /// The connection, with any open cursor closed (its remaining rows read and discarded)
        /// first: the protocol allows nothing else while a result is arriving.
        pub(super) fn conn(&mut self) -> &mut Conn {
            drop(self.cursor.take());
            &mut self.conn
        }

        /// Whether the server reported a tracked session variable changed. While a result is
        /// still arriving the connection belongs to the cursor and its final OK packet (which
        /// carries the report) has not come: the report waits in the connection until then.
        pub(super) fn take_session_variables_changed(&mut self) -> bool {
            self.cursor.is_none() && self.conn.take_session_variables_changed()
        }

        pub(super) fn has_cursor(&self) -> bool {
            self.cursor.is_some()
        }

        pub(super) fn cursor_mut(&mut self) -> Option<&mut MySqlCursor> {
            self.cursor.as_mut()
        }

        /// Hands the open cursor to the caller, to be closed its own way.
        pub(super) fn take_cursor(&mut self) -> Option<MySqlCursor> {
            self.cursor.take()
        }

        /// Sends `sql` and keeps its result open as the cursor when `describe` accepts it
        /// (returning the shapes, whether it may be stopped, and its own value). `Err` when the
        /// query fails; `Ok(None)` when `describe` declines (no result set), in which case the
        /// result is closed at once.
        pub(super) fn open<T>(
            &mut self,
            sql: &str,
            describe: impl FnOnce(
                &QueryResult<'static, 'static, 'static, Text>,
            ) -> Option<(Vec<ColumnShape>, bool, T)>,
        ) -> GgsResult<Option<T>> {
            drop(self.cursor.take());
            // SAFETY: the connection is boxed (stable address) and outlives the cursor, which
            // is dropped first (field order, and `conn()`/`open` close it before any other use
            // of `conn`); the fields are private to this module, so nothing else can reach
            // `conn` while the cursor lives.
            let conn: &'static mut Conn = unsafe { &mut *(&mut *self.conn as *mut Conn) };
            // Once sent, a failure is the statement's own error (never run a second time); a
            // result without columns (no result set) answers `None`.
            let result = conn.query_iter(sql).map_err(|e| map_error_in(e, sql))?;
            let Some((shapes, stoppable, value)) = describe(&result) else {
                return Ok(None);
            };
            self.cursor = Some(MySqlCursor {
                result,
                shapes,
                stoppable,
            });
            Ok(Some(value))
        }
    }
}

struct MySqlCursor {
    /// Borrows the boxed connection of the owning [`session::Session`].
    result: QueryResult<'static, 'static, 'static, mysql::Text>,
    shapes: Vec<ColumnShape>,
    /// A plain read (no function that may write): closing it early stops it on the server.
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

/// The command whose results are read.
struct Command<'a> {
    sql: &'a str,
    options: &'a CommandOptions,
    cancel: &'a CancellationToken,
}

/// Reads every result set of a statement, stopping each at `max_rows`, and hands each over as
/// soon as it is read: a procedure whose third result fails still shows the first two.
fn read_results<P: Protocol>(
    mut result: QueryResult<'_, '_, '_, P>,
    command: &Command<'_>,
    interrupt: &impl Fn(),
    keys: &crate::keys::KeySizes,
    on_result: &mut dyn FnMut(DriverResult),
    mut stream: Option<gogosql_data::RowBatcher<'_>>,
) -> GgsResult<()> {
    let Command {
        sql,
        options,
        cancel,
    } = *command;
    while let Some(mut set) = result.iter() {
        let columns: Vec<mysql::Column> = set.columns().as_ref().to_vec();
        if columns.is_empty() {
            // A set without columns is either an OK packet or the error of a later statement;
            // the crate reports the latter only through the set's first item, and dropping the
            // set unread would swallow it.
            // The count is read first: once `next` has run the set is spent and reports the
            // following state, so every UPDATE and DELETE used to count 0 rows (and the grid's
            // write-back, which checks for exactly one, rolled every edit back).
            let affected = set.affected_rows();
            if let Some(Err(error)) = set.next() {
                return Err(map_error_in(error, sql));
            }
            on_result(DriverResult::Affected(
                i64::try_from(affected).unwrap_or(i64::MAX),
            ));
            continue;
        }
        let shapes: Vec<ColumnShape> = columns.iter().map(ColumnShape::of).collect();
        let mut driver_columns: Vec<DriverColumn> = columns
            .iter()
            .zip(&shapes)
            .map(|(c, s)| describe(c, s))
            .collect();
        keys.fill(&mut driver_columns);
        if let Some(mut batcher) = stream.take() {
            // The first row set, streamed a batch at a time (DriverConnection::stream_rows).
            let mut read = 0usize;
            for row in set.by_ref() {
                let row = row.map_err(map_error)?;
                if options.max_rows > 0 && read >= options.max_rows {
                    if !options.in_transaction && params::is_plain_read(sql) {
                        interrupt();
                        batcher.finish(&driver_columns)?;
                        return Ok(());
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
                    on_result(DriverResult::Rows {
                        columns: driver_columns,
                        rows,
                        truncated,
                        describes_source: true,
                    });
                    return Ok(());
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
        on_result(DriverResult::Rows {
            columns: driver_columns,
            rows,
            truncated,
            describes_source: true,
        });
    }
    Ok(())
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
            // Filled from the side connection (`KeySizes::fill`).
            key_columns: None,
            is_auto_increment: flags.contains(ColumnFlags::AUTO_INCREMENT_FLAG),
            is_expression: false,
            is_read_only: false,
        });
    }
    described
}

impl DriverConnection for MySqlConnection {
    /// Nothing else can run on the connection while a result is pending.
    fn keeps_cursor_across_commands(&self) -> bool {
        false
    }

    fn take_session_variables_changed(&mut self) -> bool {
        let changed = self.session.take_session_variables_changed();
        if changed {
            self.bind_zone.forget();
        }
        changed
    }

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
        let watch = self.watch(cancel, options.timeout_seconds);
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
            Err(_) if timed_out => Err(timeout_error(options.timeout_seconds)),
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
        let watch = self.watch(cancel, options.timeout_seconds);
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
            Err(_) if timed_out => Err(timeout_error(options.timeout_seconds)),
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
        // A query calling a function that may write is read to the end rather than killed.
        // Killing a plain read rolls back that statement only, never the transaction around it.
        let stoppable = params::is_plain_read(sql);
        // One watch covers sending the query (the server runs it before the result header comes
        // back) and the first read, so the timeout bounds the execution too.
        let watch = self.watch(cancel, options.timeout_seconds);
        let keys = self.key_sizes.clone();
        let opened = self.session.open(sql, |result| {
            let columns: Vec<mysql::Column> = result.columns().as_ref().to_vec();
            if columns.is_empty() {
                return None;
            }
            let shapes: Vec<ColumnShape> = columns.iter().map(ColumnShape::of).collect();
            let mut driver_columns: Vec<DriverColumn> = columns
                .iter()
                .zip(&shapes)
                .map(|(c, s)| describe(c, s))
                .collect();
            keys.fill(&mut driver_columns);
            Some((shapes, stoppable, driver_columns))
        });
        let driver_columns = match opened {
            Ok(Some(columns)) => columns,
            Ok(None) => {
                // It ran and returned no result set: done, never run again.
                watch.finish(cancel);
                self.absorb_late_kill();
                return Ok(Some(DriverResult::Affected(-1)));
            }
            Err(error) => {
                let timed_out = watch.finish(cancel);
                self.absorb_late_kill();
                return Err(if timed_out {
                    timeout_error(options.timeout_seconds)
                } else if cancel.is_cancelled() {
                    GgsError::Cancelled
                } else {
                    error
                });
            }
        };
        let Some((rows, exhausted)) =
            self.read_cursor(options.max_rows, options.timeout_seconds, watch, cancel)?
        else {
            return Ok(Some(DriverResult::Affected(-1)));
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
        let watch = self.watch(cancel, 0);
        Ok(self
            .read_cursor(rows, 0, watch, cancel)?
            .map(|(rows, _)| rows))
    }

    fn close_row_cursor(&mut self) {
        self.end_cursor();
    }

    fn server_info(&mut self) -> GgsResult<ServerInfo> {
        self.end_cursor();
        let row: Option<(Option<String>, Option<String>)> = self
            .session
            .conn()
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
        self.session
            .conn()
            .query_drop("START TRANSACTION")
            .map_err(map_error)
    }

    fn commit(&mut self) -> GgsResult<()> {
        self.end_cursor();
        self.session.conn().query_drop("COMMIT").map_err(map_error)
    }

    fn rollback(&mut self) -> GgsResult<()> {
        self.end_cursor();
        self.session
            .conn()
            .query_drop("ROLLBACK")
            .map_err(map_error)
    }

    fn cancel_handle(&self) -> Option<CancelHandle> {
        Some(Box::new(self.interrupter()))
    }

    /// `@@autocommit`: whether the session keeps a transaction open after every statement. MySQL
    /// cannot say whether one is open, so the statements run since the last COMMIT decide.
    fn transaction_status(&mut self) -> Option<GgsResult<gogosql_data::ServerTransaction>> {
        // A result still arriving owns the protocol: nothing else can be asked now.
        if self.session.has_cursor() {
            return None;
        }
        Some(
            self.query_strings("SELECT @@autocommit", &[])
                .map(|values| gogosql_data::ServerTransaction {
                    implicit_mode: values.first().is_some_and(|v| v.trim() == "0"),
                    open: None,
                }),
        )
    }

    fn is_alive(&mut self) -> bool {
        // A result still arriving proves the connection; a ping would break the protocol.
        if self.session.has_cursor() {
            return true;
        }
        self.session.conn().ping().is_ok()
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
