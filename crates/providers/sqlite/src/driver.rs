//! Adapter: rusqlite behind the engine-neutral [`DriverConnection`].
//!
//! Values come back as SQLite's own storage classes (integer, real, text, blob), so a value read and written back is never
//! reinterpreted on the way.

use gogosql_abstractions::{CancellationToken, GgsError, GgsResult, ServerInfo, Value, ValueKind};
use gogosql_data::cancel::{CancelWatch, timeout_error};
use gogosql_data::{
    CancelHandle, ColumnOrigin, CommandOptions, DriverColumn, DriverConnection, DriverResult,
    Parameter, RowBatchSink,
};
use gogosql_sql::dialect::format_timestamp;
use gogosql_sql::format_time_of_day;
use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Batch, Connection, ErrorCode, OpenFlags};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// How long a statement waits for a lock held by another connection before it fails as busy.
const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// How the database file is opened: the values of the `Mode` connection parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    ReadWriteCreate,
    ReadWrite,
    ReadOnly,
    Memory,
}

impl OpenMode {
    /// Reads the parameter case-insensitively; unknown text is `None`.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "readwritecreate" => Some(Self::ReadWriteCreate),
            "readwrite" => Some(Self::ReadWrite),
            "readonly" => Some(Self::ReadOnly),
            "memory" => Some(Self::Memory),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadWriteCreate => "ReadWriteCreate",
            Self::ReadWrite => "ReadWrite",
            Self::ReadOnly => "ReadOnly",
            Self::Memory => "Memory",
        }
    }

    fn flags(self) -> OpenFlags {
        let base = OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        match self {
            Self::ReadWriteCreate => {
                base | OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
            }
            Self::ReadWrite => base | OpenFlags::SQLITE_OPEN_READ_WRITE,
            Self::ReadOnly => base | OpenFlags::SQLITE_OPEN_READ_ONLY,
            Self::Memory => {
                base | OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_CREATE
                    | OpenFlags::SQLITE_OPEN_MEMORY
            }
        }
    }
}

/// One open SQLite database.
pub struct SqliteConnection {
    /// The query kept for "Load more" (no statement stays open between pages).
    cursor: Option<SqliteCursor>,
    connection: Connection,
    data_source: String,
    /// `PRAGMA foreign_keys` as it was when the running script started (see
    /// [`DriverConnection::script_started`]).
    script_foreign_keys: Option<bool>,
    /// The `PRAGMA foreign_keys` value to put back once no transaction is open: set when a
    /// script stopped early with a transaction still open (the pragma is a no-op inside one).
    restore_foreign_keys: Option<bool>,
}

/// A query read a page at a time: **Iterator** (GoF) over a result kept for "Load more".
///
/// SQLite holds a read transaction (a SHARED lock, or a pinned WAL snapshot) for as long as a
/// statement is stepped and not reset, which would block every other writer of the file while
/// the grid offers more rows. So no statement is left open between pages: each page prepares the
/// query again (from the connection's statement cache), steps past the rows already shown, reads
/// the page, probes for one row more and resets the statement, releasing the lock. The skipped
/// rows are only stepped, never converted. A page therefore reflects the data as it is when the
/// page is read: rows written in between may shift what the next page shows.
struct SqliteCursor {
    sql: String,
    /// Rows already handed over.
    offset: usize,
}

impl SqliteCursor {
    /// Up to `limit` rows (all for zero) after those already read, and whether the result is
    /// exhausted. The statement is reset before this returns.
    fn read(
        &mut self,
        connection: &Connection,
        limit: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<Vec<Value>>, bool)> {
        let mut stmt = connection.prepare_cached(&self.sql).map_err(map_error)?;
        let count = stmt.column_count();
        let mut rows = stmt.raw_query();
        for skipped in 0..self.offset {
            if skipped % 4096 == 4095 {
                cancel.check()?;
            }
            if rows.next().map_err(map_error)?.is_none() {
                return Ok((Vec::new(), true));
            }
        }
        let mut out = Vec::with_capacity(limit.min(4096));
        while limit == 0 || out.len() < limit {
            if out.len() % 512 == 511 {
                cancel.check()?;
            }
            let Some(row) = rows.next().map_err(map_error)? else {
                self.offset += out.len();
                return Ok((out, true));
            };
            let mut values = Vec::with_capacity(count);
            for index in 0..count {
                values.push(convert(row.get_ref(index).map_err(map_error)?));
            }
            out.push(values);
        }
        self.offset += out.len();
        let exhausted = rows.next().map_err(map_error)?.is_none();
        Ok((out, exhausted))
    }
}

/// The name of the Unicode-aware lower-case function every connection registers.
pub const CASE_FOLD_FUNCTION: &str = "ggs_casefold";

/// Registers [`CASE_FOLD_FUNCTION`]: SQLite's built-in `LOWER` folds ASCII letters only, this
/// one lowers every letter with Rust's `str::to_lowercase` (so `MÜLLER` becomes `müller`; it is
/// lower-casing, not full case folding: `ß` stays `ß` and `SS` becomes `ss`). NULL gives NULL,
/// any other non-text value is returned unchanged. Deterministic, so SQLite may reuse results.
fn register_case_fold(connection: &Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    connection.create_scalar_function(
        CASE_FOLD_FUNCTION,
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            Ok(match ctx.get_raw(0) {
                ValueRef::Text(bytes) => {
                    SqlValue::Text(String::from_utf8_lossy(bytes).to_lowercase())
                }
                other => SqlValue::try_from(other)
                    .map_err(|e| rusqlite::Error::UserFunctionError(Box::new(e)))?,
            })
        },
    )
}

impl SqliteConnection {
    /// Opens `data_source` in `mode`, with foreign keys enforced.
    pub fn open(data_source: &str, mode: OpenMode) -> GgsResult<Self> {
        let connection =
            Connection::open_with_flags(data_source, mode.flags()).map_err(map_error)?;
        connection
            .busy_timeout(DEFAULT_BUSY_TIMEOUT)
            .map_err(map_error)?;
        connection
            .execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(map_error)?;
        register_case_fold(&connection).map_err(map_error)?;
        Ok(Self {
            cursor: None,
            connection,
            data_source: data_source.to_string(),
            script_foreign_keys: None,
            restore_foreign_keys: None,
        })
    }

    /// Opens a private in-memory database, for tests and scratch work.
    pub fn open_in_memory() -> GgsResult<Self> {
        Self::open(":memory:", OpenMode::Memory)
    }

    /// The native connection, for code in this crate that needs more than the adapter offers.
    pub fn native(&self) -> &Connection {
        &self.connection
    }

    /// Whether foreign keys are enforced on this connection right now.
    fn foreign_keys(&self) -> Option<bool> {
        self.connection
            .query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0))
            .ok()
            .map(|v| v != 0)
    }

    /// Puts back the foreign-key setting an interrupted script left switched, once the
    /// connection is out of any transaction (the pragma does nothing inside one).
    fn settle_foreign_keys(&mut self) {
        let Some(wanted) = self.restore_foreign_keys else {
            return;
        };
        if !self.connection.is_autocommit() {
            return;
        }
        self.restore_foreign_keys = None;
        if self.foreign_keys() != Some(wanted) {
            let sql = if wanted {
                "PRAGMA foreign_keys = ON;"
            } else {
                "PRAGMA foreign_keys = OFF;"
            };
            if let Err(error) = self.connection.execute_batch(sql) {
                tracing::warn!(%error, "restoring PRAGMA foreign_keys failed");
            }
        }
    }

    /// Runs `call` with the engine bounded the same way for every entry point: **Decorator**
    /// (GoF). A lock held elsewhere is waited for no longer than the command timeout (the
    /// default busy timeout otherwise), Stop and the timeout interrupt the engine, an
    /// interrupted run is reported as cancelled or timed out, and a foreign-key setting an
    /// interrupted script left switched is put back once no transaction is open.
    fn guarded<T>(
        &mut self,
        timeout_seconds: u32,
        cancel: &CancellationToken,
        call: impl FnOnce(&mut Self) -> GgsResult<T>,
    ) -> GgsResult<T> {
        cancel.check()?;
        if timeout_seconds > 0 {
            self.connection
                .busy_timeout(Duration::from_secs(u64::from(timeout_seconds)))
                .map_err(map_error)?;
        }
        let handle = Arc::new(self.connection.get_interrupt_handle());
        // The busy timeout bounds only waiting for a lock; the watch bounds the whole run.
        let watch = CancelWatch::start(cancel, timeout_seconds, move || handle.interrupt());
        let outcome = call(self);
        let timed_out = watch.finish(cancel);
        self.settle_foreign_keys();
        if timeout_seconds > 0 {
            let _ = self.connection.busy_timeout(DEFAULT_BUSY_TIMEOUT);
        }
        match outcome {
            Err(_) if cancel.is_cancelled() => Err(GgsError::Cancelled),
            Err(_) if timed_out => Err(timeout_error(timeout_seconds)),
            other => other,
        }
    }

    /// Reads from the open cursor under [`Self::guarded`]; the cursor is closed once exhausted
    /// or failed.
    fn read_cursor(
        &mut self,
        limit: usize,
        timeout_seconds: u32,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<(Vec<Vec<Value>>, bool)>> {
        if self.cursor.is_none() {
            return Ok(None);
        }
        let outcome = self.guarded(timeout_seconds, cancel, |this| {
            let Some(cursor) = this.cursor.as_mut() else {
                return Ok((Vec::new(), true));
            };
            cursor.read(&this.connection, limit, cancel)
        });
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

    /// Runs every statement of a batch, handing over each outcome as soon as it is known, so a
    /// later statement that fails does not take the earlier results with it.
    fn run_batch(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        on_result: &mut dyn FnMut(DriverResult),
    ) -> GgsResult<()> {
        let conn = &self.connection;
        let mut batch = Batch::new(conn, sql);
        loop {
            let mut stmt = match batch.next() {
                Ok(Some(stmt)) => stmt,
                Ok(None) => break,
                Err(e) => return Err(map_error(e)),
            };
            bind_parameters(&mut stmt, params)?;

            if stmt.column_count() == 0 {
                let read_only = stmt.readonly();
                let before = conn.total_changes();
                stmt.raw_execute().map_err(map_error)?;
                // sqlite3_changes keeps the count of the last INSERT/UPDATE/DELETE, so a DDL
                // statement would otherwise report the rows a previous statement touched.
                let affected = if read_only {
                    -1
                } else if conn.total_changes() == before {
                    0
                } else {
                    conn.changes() as i64
                };
                on_result(DriverResult::Affected(affected));
                continue;
            }

            let described = describe_columns(conn, &stmt);
            let mut fetched: Vec<Vec<Value>> = Vec::new();
            let mut truncated = false;
            {
                let count = stmt.column_count();
                let mut rows = stmt.raw_query();
                while let Some(row) = rows.next().map_err(map_error)? {
                    if options.max_rows > 0 && fetched.len() >= options.max_rows {
                        // One row past the cap is enough to know the engine had more.
                        truncated = true;
                        break;
                    }
                    let mut values = Vec::with_capacity(count);
                    for index in 0..count {
                        values.push(convert(row.get_ref(index).map_err(map_error)?));
                    }
                    fetched.push(values);
                }
            }

            let columns = build_columns(&described, &fetched);
            on_result(DriverResult::Rows {
                columns,
                rows: fetched,
                truncated,
                describes_source: true,
            });
        }
        Ok(())
    }

    /// Reads the first row set of a batch a batch of rows at a time (see
    /// [`DriverConnection::stream_rows`]); the statements after it still run, their rows unread.
    fn stream_batch(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        batch_size: usize,
        cancel: &CancellationToken,
        on_batch: &mut RowBatchSink<'_>,
    ) -> GgsResult<()> {
        let conn = &self.connection;
        let mut batch = Batch::new(conn, sql);
        let mut streamed = false;
        loop {
            let mut stmt = match batch.next() {
                Ok(Some(stmt)) => stmt,
                Ok(None) => break,
                Err(e) => return Err(map_error(e)),
            };
            bind_parameters(&mut stmt, params)?;
            if stmt.column_count() == 0 {
                stmt.raw_execute().map_err(map_error)?;
                continue;
            }
            let described = describe_columns(conn, &stmt);
            let count = stmt.column_count();
            let mut rows = stmt.raw_query();
            if streamed {
                while rows.next().map_err(map_error)?.is_some() {}
                continue;
            }
            streamed = true;
            let size = batch_size.max(1);
            let mut batcher = gogosql_data::RowBatcher::new(size, on_batch);
            // Columns without a declared type take their kind from the first batch's values.
            let mut columns: Option<Vec<DriverColumn>> = None;
            let mut first: Vec<Vec<Value>> = Vec::new();
            let mut read = 0usize;
            while let Some(row) = rows.next().map_err(map_error)? {
                if options.max_rows > 0 && read >= options.max_rows {
                    break;
                }
                read += 1;
                if read.is_multiple_of(512) {
                    cancel.check()?;
                }
                let mut values = Vec::with_capacity(count);
                for index in 0..count {
                    values.push(convert(row.get_ref(index).map_err(map_error)?));
                }
                match &columns {
                    Some(c) => batcher.push(c, values)?,
                    None => {
                        first.push(values);
                        if first.len() >= size {
                            let c = build_columns(&described, &first);
                            for r in first.drain(..) {
                                batcher.push(&c, r)?;
                            }
                            columns = Some(c);
                        }
                    }
                }
            }
            let columns = columns.unwrap_or_else(|| build_columns(&described, &first));
            for r in first {
                batcher.push(&columns, r)?;
            }
            batcher.finish(&columns)?;
        }
        if !streamed {
            on_batch(&[], Vec::new())?;
        }
        Ok(())
    }
}

/// The result columns, a column without a declared type taking its kind from the first non-null
/// value among `rows`.
fn build_columns(described: &[DescribedColumn], rows: &[Vec<Value>]) -> Vec<DriverColumn> {
    described
        .iter()
        .enumerate()
        .map(|(index, d)| {
            let kind = d.kind.unwrap_or_else(|| {
                rows.iter()
                    .filter_map(|r| r.get(index))
                    .find(|v| !v.is_null())
                    .map_or(ValueKind::Text, Value::kind)
            });
            let type_name = d
                .declared
                .clone()
                .unwrap_or_else(|| storage_name(kind).to_string());
            DriverColumn {
                name: d.name.clone(),
                engine_type_name: type_name,
                kind,
                origin: d.origin.clone(),
                hidden: false,
            }
        })
        .collect()
}

struct DescribedColumn {
    name: String,
    declared: Option<String>,
    kind: Option<ValueKind>,
    origin: Option<ColumnOrigin>,
}

/// What SQLite itself says about each result column: its declared type and, through
/// `sqlite3_column_table_name` / `sqlite3_table_column_metadata`, the table column it reads.
fn describe_columns(conn: &Connection, stmt: &rusqlite::Statement<'_>) -> Vec<DescribedColumn> {
    let declared: Vec<(String, Option<String>)> = stmt
        .columns()
        .map(|c| (c.name().to_string(), c.decl_type().map(str::to_string)))
        .collect();
    let origins: Vec<(Option<String>, Option<String>, Option<String>)> = stmt
        .columns_with_metadata()
        .map(|m| {
            (
                m.database_name().map(str::to_string),
                m.table_name().map(str::to_string),
                m.origin_name().map(str::to_string),
            )
        })
        .collect();

    // The size of each table's key, read once per table of the result.
    let mut key_sizes: Vec<(KeyedTable, Option<usize>)> = Vec::new();
    declared
        .into_iter()
        .zip(origins)
        .map(|((name, declared), (database, table, column))| {
            let origin = match (database, table, column) {
                (database, Some(table), Some(column)) => {
                    let (is_key, is_auto_increment) = conn
                        .column_metadata(database.as_deref(), table.as_str(), column.as_str())
                        .map(|(_, _, _, pk, auto)| (pk, auto))
                        .unwrap_or((false, false));
                    let key_columns = if is_key {
                        let at = (database.clone(), table.clone());
                        match key_sizes.iter().find(|(t, _)| *t == at) {
                            Some((_, size)) => *size,
                            None => {
                                let size = key_size(conn, database.as_deref(), &table);
                                key_sizes.push((at, size));
                                size
                            }
                        }
                    } else {
                        None
                    };
                    Some(ColumnOrigin {
                        // SQLite names the attached database (main, temp, ...), which is what keeps
                        // a same-named table in two attached files apart.
                        catalog: database,
                        schema: None,
                        table,
                        column,
                        is_key,
                        key_columns,
                        is_auto_increment,
                        is_expression: false,
                        is_read_only: false,
                    })
                }
                // An expression has no origin; the engine said so, and that is what is reported.
                _ => None,
            };
            let kind = declared.as_deref().and_then(affinity_kind);
            DescribedColumn {
                name,
                declared,
                kind,
                origin,
            }
        })
        .collect()
}

/// A table of a result: its attached database and its name.
type KeyedTable = (Option<String>, String);

/// How many columns the primary key of `table` (in the attached `database`) has; `None` when
/// it cannot be read.
fn key_size(conn: &Connection, database: Option<&str>, table: &str) -> Option<usize> {
    conn.query_row(
        "SELECT count(*) FROM pragma_table_info(?1, ?2) WHERE pk > 0",
        rusqlite::params![table, database.unwrap_or("main")],
        |r| r.get::<_, i64>(0),
    )
    .ok()
    .and_then(|n| usize::try_from(n).ok())
    .filter(|n| *n > 0)
}

/// The kind a declared type stands for, by SQLite's affinity rules; `None` where only the
/// stored values can tell (NUMERIC affinity, no declared type).
fn affinity_kind(declared: &str) -> Option<ValueKind> {
    let upper = declared.to_ascii_uppercase();
    if upper.contains("INT") {
        Some(ValueKind::Int)
    } else if upper.contains("CHAR") || upper.contains("CLOB") || upper.contains("TEXT") {
        Some(ValueKind::Text)
    } else if upper.contains("BLOB") {
        Some(ValueKind::Bytes)
    } else if upper.contains("REAL") || upper.contains("FLOA") || upper.contains("DOUB") {
        Some(ValueKind::Float)
    } else {
        None
    }
}

fn storage_name(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Int => "INTEGER",
        ValueKind::Float => "REAL",
        ValueKind::Bytes => "BLOB",
        _ => "TEXT",
    }
}

/// One cell, by storage class.
pub fn convert(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Int(i),
        ValueRef::Real(f) => Value::Float(f),
        ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::Bytes(b.to_vec()),
    }
}

/// A value as SQLite stores it. Dates and times are text in the shape SQLite's own date
/// functions read.
pub fn to_sql_value(value: &Value) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Integer(i64::from(*b)),
        Value::Int(i) => SqlValue::Integer(*i),
        Value::UInt(u) => match i64::try_from(*u) {
            Ok(i) => SqlValue::Integer(i),
            Err(_) => SqlValue::Text(u.to_string()),
        },
        Value::Float(f) => SqlValue::Real(*f),
        Value::Decimal(d) => SqlValue::Text(d.clone()),
        Value::Text(s) => SqlValue::Text(s.clone()),
        Value::Bytes(b) => SqlValue::Blob(b.clone()),
        Value::Date(d) => SqlValue::Text(d.format("%Y-%m-%d").to_string()),
        Value::Time(t) => SqlValue::Text(format_time_of_day(t)),
        Value::DateTime(dt) => SqlValue::Text(format_timestamp(dt, ' ')),
        Value::DateTimeTz(dt) => SqlValue::Text(format!(
            "{}{}",
            format_timestamp(&dt.naive_local(), ' '),
            dt.format("%:z")
        )),
        Value::Uuid(u) => SqlValue::Text(u.to_string()),
        Value::Interval(iv) => SqlValue::Text(iv.to_string()),
    }
}

fn bind_parameters(stmt: &mut rusqlite::Statement<'_>, params: &[Parameter]) -> GgsResult<()> {
    let mut missing = Vec::new();
    for index in 1..=stmt.parameter_count() {
        let Some(name) = stmt.parameter_name(index).map(str::to_string) else {
            missing.push(format!("?{index}"));
            continue;
        };
        // The binding name carries its sigil; a name supplied without one still matches.
        let bare = name.trim_start_matches(['@', '$', ':']);
        let found = params.iter().find(|(n, _)| *n == name).or_else(|| {
            params
                .iter()
                .find(|(n, _)| n.trim_start_matches(['@', '$', ':']) == bare)
        });
        match found {
            Some((_, value)) => stmt
                .raw_bind_parameter(index, to_sql_value(value))
                .map_err(map_error)?,
            None => missing.push(name),
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(gogosql_data::errors::missing_parameters(&missing))
    }
}

/// The driver's failure as the engine reported it.
pub fn map_error(error: rusqlite::Error) -> GgsError {
    match error {
        rusqlite::Error::SqliteFailure(e, message) => {
            if e.code == ErrorCode::OperationInterrupted {
                return GgsError::Cancelled;
            }
            GgsError::Database {
                message: message.unwrap_or_else(|| e.to_string()),
                sql_state: None,
                engine_code: Some((e.extended_code & 0xFF).to_string()),
                position: None,
            }
        }
        rusqlite::Error::SqlInputError {
            error, msg, offset, ..
        } => GgsError::Database {
            message: msg,
            sql_state: None,
            engine_code: Some((error.extended_code & 0xFF).to_string()),
            position: usize::try_from(offset).ok(),
        },
        other => GgsError::database(other.to_string()),
    }
}

impl DriverConnection for SqliteConnection {
    fn run(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
        let mut results = Vec::new();
        self.run_streaming(
            sql,
            params,
            options,
            cancel,
            &mut |r| results.push(r),
            &mut |_| {},
        )?;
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
        self.guarded(options.timeout_seconds, cancel, |this| {
            this.run_batch(sql, params, options, on_result)
        })
    }

    fn stream_rows(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        batch_size: usize,
        cancel: &CancellationToken,
        on_batch: &mut RowBatchSink<'_>,
    ) -> GgsResult<()> {
        self.guarded(options.timeout_seconds, cancel, |this| {
            this.stream_batch(sql, params, options, batch_size, cancel, on_batch)
        })
    }

    /// Pages are read on a fresh statement each time (see [`SqliteCursor`]), so a kept result
    /// never holds the database's read lock between "Load more" requests.
    fn open_row_cursor(
        &mut self,
        sql: &str,
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<DriverResult>> {
        self.cursor = None;
        cancel.check()?;
        let described = {
            let Ok(stmt) = self.connection.prepare_cached(sql) else {
                return Ok(None);
            };
            // Pages bind nothing: a statement with parameters goes the ordinary way, which
            // reports the missing ones instead of reading them as NULL.
            if stmt.column_count() == 0 || !stmt.readonly() || stmt.parameter_count() > 0 {
                return Ok(None);
            }
            describe_columns(&self.connection, &stmt)
        };
        self.cursor = Some(SqliteCursor {
            sql: sql.to_string(),
            offset: 0,
        });
        let Some((rows, exhausted)) =
            self.read_cursor(options.max_rows, options.timeout_seconds, cancel)?
        else {
            return Ok(None);
        };
        let columns = build_columns(&described, &rows);
        Ok(Some(DriverResult::Rows {
            columns,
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
        self.cursor = None;
    }

    fn server_info(&mut self) -> GgsResult<ServerInfo> {
        let version: String = self
            .connection
            .query_row("SELECT sqlite_version()", [], |r| r.get(0))
            .map_err(map_error)?;
        let file = Path::new(&self.data_source)
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .filter(|f| !f.is_empty() && f != ":memory:");
        Ok(ServerInfo::new(
            "SQLite",
            version,
            file.unwrap_or_else(|| "main".to_string()),
        ))
    }

    fn begin(&mut self) -> GgsResult<()> {
        self.connection.execute_batch("BEGIN").map_err(map_error)
    }

    fn commit(&mut self) -> GgsResult<()> {
        let outcome = self.connection.execute_batch("COMMIT").map_err(map_error);
        self.settle_foreign_keys();
        outcome
    }

    fn rollback(&mut self) -> GgsResult<()> {
        let outcome = self.connection.execute_batch("ROLLBACK").map_err(map_error);
        self.settle_foreign_keys();
        outcome
    }

    /// Remembers `PRAGMA foreign_keys`: a table rebuild switches it off before its transaction
    /// and back on after it, and must not leave it off when it stops half-way.
    fn script_started(&mut self) {
        self.script_foreign_keys = self.restore_foreign_keys.or_else(|| self.foreign_keys());
    }

    fn script_finished(&mut self, stopped_early: bool) {
        let saved = self.script_foreign_keys.take();
        if stopped_early && saved.is_some() {
            self.restore_foreign_keys = saved;
            self.settle_foreign_keys();
        }
    }

    fn cancel_handle(&self) -> Option<CancelHandle> {
        let handle = self.connection.get_interrupt_handle();
        Some(Box::new(move || handle.interrupt()))
    }

    fn is_alive(&mut self) -> bool {
        self.connection
            .query_row("SELECT 1", [], |_| Ok(()))
            .is_ok()
    }
}

#[cfg(test)]
mod streaming_tests {
    use super::*;

    #[test]
    fn rows_are_streamed_in_batches_with_inferred_kinds() {
        let mut conn = SqliteConnection::open_in_memory().unwrap();
        conn.execute("CREATE TABLE t (a INTEGER, b)", &[]).unwrap();
        for i in 0..10 {
            conn.execute(&format!("INSERT INTO t VALUES ({i}, 'x{i}')"), &[])
                .unwrap();
        }
        let mut batches = Vec::new();
        let options = CommandOptions {
            max_rows: 7,
            ..CommandOptions::default()
        };
        conn.stream_rows(
            "SELECT a, b FROM t ORDER BY a",
            &[],
            &options,
            3,
            &CancellationToken::none(),
            &mut |columns, rows| {
                assert_eq!(columns.len(), 2);
                assert_eq!(columns[1].kind, ValueKind::Text);
                batches.push(rows.len());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(batches, vec![3, 3, 1]);
        let mut calls = 0;
        conn.stream_rows(
            "SELECT a FROM t WHERE a < 0",
            &[],
            &CommandOptions::default(),
            3,
            &CancellationToken::none(),
            &mut |c, r| {
                assert_eq!(c.len(), 1);
                assert!(r.is_empty());
                calls += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(calls, 1);
    }
}
