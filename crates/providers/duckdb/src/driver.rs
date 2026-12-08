//! Adapter: the duckdb crate behind the engine-neutral [`DriverConnection`].

use crate::DuckDbDialect;
use chrono::{
    DateTime, Datelike, Duration as ChronoDuration, NaiveDate, NaiveDateTime, NaiveTime, Utc,
};
use duckdb::core::LogicalTypeId;
use duckdb::types::{TimeUnit, Value as DuckValue, ValueRef};
use duckdb::{AccessMode, Config, Connection};
use gogosql_abstractions::StatementKind;
use gogosql_abstractions::{
    CancellationToken, GgsError, GgsResult, Interval, ServerInfo, Value, ValueKind,
};
use gogosql_data::{
    CancelHandle, CommandOptions, DriverColumn, DriverConnection, DriverResult, Parameter,
    RowBatchSink,
};
use gogosql_sql::Dialect;
use gogosql_sql::tokenizer::{TokenKind, tokenize};
use std::sync::Arc;

/// The value that opens a transient in-memory database.
pub const IN_MEMORY_DATA_SOURCE: &str = ":memory:";

/// One open DuckDB database.
pub struct DuckDbConnection {
    /// The streaming query kept open for "Load more". Declared before `connection` so it is
    /// dropped first.
    cursor: Option<DuckCursor>,
    /// Boxed so its address is stable: the open cursor's statement refers to it.
    connection: Box<Connection>,
}

/// A query executed in DuckDB's streaming mode and read a batch at a time: **Iterator** (GoF)
/// over a result left pending on the connection between "Load more" requests. DuckDB invalidates
/// a pending streaming result when the connection runs anything else, so every other command
/// closes it first. The statement is heap-allocated and owned here; the rows borrow it, so the
/// two are torn down by hand, the rows first.
struct DuckCursor {
    rows: std::mem::ManuallyDrop<duckdb::Rows<'static>>,
    stmt: *mut duckdb::Statement<'static>,
    types: Vec<LogicalTypeId>,
}

// SAFETY: DuckDB's C API has no thread affinity; the cursor is only ever used through
// `&mut DuckDbConnection`, one thread at a time, like the connection itself (which the duckdb
// crate already declares `Send`).
unsafe impl Send for DuckCursor {}

impl Drop for DuckCursor {
    fn drop(&mut self) {
        // SAFETY: `rows` borrows `*stmt`, so it goes first; `stmt` came from `Box::into_raw` in
        // `open_row_cursor` and is freed exactly once, here.
        unsafe {
            std::mem::ManuallyDrop::drop(&mut self.rows);
            drop(Box::from_raw(self.stmt));
        }
    }
}

impl DuckCursor {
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
            let Some(row) = self.rows.next().map_err(map_error)? else {
                return Ok((out, true));
            };
            let mut values = Vec::with_capacity(self.types.len());
            for (index, id) in self.types.iter().enumerate() {
                values.push(convert(row.get_ref(index).map_err(map_error)?, *id));
            }
            out.push(values);
        }
        Ok((out, false))
    }
}

impl DuckDbConnection {
    /// Opens `data_source`. A file opened read-only cannot be written by anything on this
    /// connection; an in-memory database has nothing to protect and cannot be opened that way,
    /// so it is left alone.
    pub fn open(data_source: &str, read_only: bool) -> GgsResult<Self> {
        let in_memory =
            data_source.eq_ignore_ascii_case(IN_MEMORY_DATA_SOURCE) || data_source.is_empty();
        let mut config = Config::default();
        if read_only && !in_memory {
            config = config
                .access_mode(AccessMode::ReadOnly)
                .map_err(map_error)?;
        }
        let connection = if in_memory {
            Connection::open_in_memory_with_flags(config)
        } else {
            Connection::open_with_flags(data_source, config)
        }
        .map_err(map_error)?;
        Ok(Self {
            cursor: None,
            connection: Box::new(connection),
        })
    }

    /// Opens a private in-memory database, for tests and scratch work.
    pub fn open_in_memory() -> GgsResult<Self> {
        Self::open(IN_MEMORY_DATA_SOURCE, false)
    }

    /// Reads from the open cursor under a cancel watch; the cursor is closed once exhausted or
    /// failed.
    fn read_cursor(
        &mut self,
        limit: usize,
        timeout_seconds: u32,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<(Vec<Vec<Value>>, bool)>> {
        let Some(cursor) = self.cursor.as_mut() else {
            return Ok(None);
        };
        let interrupt = self.connection.interrupt_handle();
        match guarded(interrupt, timeout_seconds, cancel, || {
            cursor.read(limit, cancel)
        }) {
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

    /// Runs every statement of `sql` in turn and hands each outcome over as it is produced, so
    /// a failing statement does not take the results of those before it along. DuckDB's prepare
    /// would run all but the last statement of a batch itself and throw their results away, so
    /// the batch is split here first.
    fn run_batch(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        on_result: &mut dyn FnMut(DriverResult),
    ) -> GgsResult<()> {
        let statements = DuckDbDialect::instance().split(sql);
        if statements.len() <= 1 {
            let kind = statements.first().map(|s| s.kind).unwrap_or_default();
            on_result(self.run_statement(sql, kind, params, options, &mut RowSink::Collect)?);
            return Ok(());
        }
        for s in &statements {
            on_result(self.run_statement(
                &s.text,
                s.kind,
                params,
                options,
                &mut RowSink::Collect,
            )?);
        }
        Ok(())
    }

    /// Runs one statement; `sink` says what becomes of its rows (see [`RowSink`]).
    fn run_statement(
        &mut self,
        sql: &str,
        kind: StatementKind,
        params: &[Parameter],
        options: &CommandOptions,
        sink: &mut RowSink<'_>,
    ) -> GgsResult<DriverResult> {
        let mut stmt = self
            .connection
            .prepare(sql)
            .map_err(|e| map_error_in(e, sql))?;
        let values = ordered_parameters(&stmt, params)?;
        // A row set asked for as a stream is produced chunk by chunk (streaming execution);
        // otherwise DuckDB materializes the result and reports the rows a write changed.
        let changed = if !matches!(sink, RowSink::Collect) {
            stmt.stream_arrow(duckdb::params_from_iter(values))
                .map(drop)
                .map_err(map_error)?;
            None
        } else {
            for (index, value) in values.into_iter().enumerate() {
                stmt.raw_bind_parameter(index + 1, value)
                    .map_err(map_error)?;
            }
            Some(stmt.raw_execute().map_err(map_error)?)
        };

        let count = stmt.column_count();
        let names = stmt.column_names();
        let types: Vec<(LogicalTypeId, String)> = (0..count)
            .map(|i| {
                let logical = stmt.column_logical_type(i);
                let id = logical.id();
                (
                    id,
                    type_name(id, || (logical.decimal_width(), logical.decimal_scale())),
                )
            })
            .collect();

        if count == 0 {
            return Ok(DriverResult::Affected(changed.unwrap_or(0) as i64));
        }

        // A change count (see below) is never streamed; any other row set is, when asked.
        let is_count = count == 1
            && names[0] == "Count"
            && types[0].0 == LogicalTypeId::Bigint
            && reports_changed_rows(sql, kind);
        if !is_count && !matches!(sink, RowSink::Collect) {
            let RowSink::Stream(mut batcher) = std::mem::replace(sink, RowSink::Drain) else {
                // A row set after the streamed one is read and dropped, never kept.
                let mut rows = stmt.raw_query();
                while rows.next().map_err(map_error)?.is_some() {}
                return Ok(DriverResult::Affected(-1));
            };
            let columns: Vec<DriverColumn> = names
                .iter()
                .zip(&types)
                .map(|(name, (id, type_name))| {
                    DriverColumn::new(name, type_name.clone(), kind_of(*id))
                })
                .collect();
            let mut rows = stmt.raw_query();
            let mut read = 0usize;
            while let Some(row) = rows.next().map_err(map_error)? {
                if options.max_rows > 0 && read >= options.max_rows {
                    break;
                }
                read += 1;
                let mut values = Vec::with_capacity(count);
                for (index, (id, _)) in types.iter().enumerate() {
                    values.push(convert(row.get_ref(index).map_err(map_error)?, *id));
                }
                batcher.push(&columns, values)?;
            }
            batcher.finish(&columns)?;
            return Ok(DriverResult::Rows {
                columns,
                rows: Vec::new(),
                truncated: false,
                describes_source: false,
            });
        }

        let mut fetched: Vec<Vec<Value>> = Vec::new();
        let mut truncated = false;
        {
            let mut rows = stmt.raw_query();
            while let Some(row) = rows.next().map_err(map_error)? {
                if options.max_rows > 0 && fetched.len() >= options.max_rows {
                    truncated = true;
                    break;
                }
                let mut values = Vec::with_capacity(count);
                for (index, (id, _)) in types.iter().enumerate() {
                    values.push(convert(row.get_ref(index).map_err(map_error)?, *id));
                }
                fetched.push(values);
            }
        }

        // An INSERT, UPDATE or DELETE answers with one BIGINT column named Count holding the rows
        // it changed; that is a row count, not a result to show as a grid. raw_execute already
        // consumed that single row to report `changed`, so the fetch usually comes back empty.
        // A streamed write was never counted by the engine: its one row is the count.
        let changed = match (changed, fetched.as_slice()) {
            (Some(changed), _) => Some(changed as i64),
            (None, [row]) => match row.first() {
                Some(Value::Int(n)) => Some(*n),
                _ => None,
            },
            (None, _) => None,
        };
        if count == 1
            && names[0] == "Count"
            && types[0].0 == LogicalTypeId::Bigint
            && let Some(changed) = changed
            && (fetched.is_empty() || (fetched.len() == 1 && fetched[0][0] == Value::Int(changed)))
            && reports_changed_rows(sql, kind)
        {
            return Ok(DriverResult::Affected(changed));
        }

        let columns = names
            .into_iter()
            .zip(types)
            .map(|(name, (id, type_name))| DriverColumn::new(name, type_name, kind_of(id)))
            .collect();
        // DuckDB does not say which table a result column comes from, so nothing is claimed.
        Ok(DriverResult::Rows {
            columns,
            rows: fetched,
            truncated,
            describes_source: false,
        })
    }
}

/// Whether `sql`, one statement, is one DuckDB answers with a change count rather than rows.
/// A query never is, however its one column is named; a write is unless it has RETURNING.
fn reports_changed_rows(sql: &str, kind: StatementKind) -> bool {
    kind != StatementKind::Query && !contains_returning(sql)
}

/// Whether RETURNING appears as a word, not inside a string, comment or quoted name.
fn contains_returning(sql: &str) -> bool {
    tokenize(sql, Some(DuckDbDialect::instance().splitter_options()))
        .iter()
        .any(|t| t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case("RETURNING"))
}

/// The kind of value a DuckDB logical type holds.
pub fn kind_of(id: LogicalTypeId) -> ValueKind {
    use LogicalTypeId as T;
    match id {
        T::Boolean => ValueKind::Bool,
        T::Tinyint | T::Smallint | T::Integer | T::Bigint => ValueKind::Int,
        T::UTinyint | T::USmallint | T::UInteger | T::UBigint => ValueKind::UInt,
        T::Float | T::Double => ValueKind::Float,
        T::Decimal | T::Hugeint | T::UHugeint | T::Bignum => ValueKind::Decimal,
        T::Blob | T::Bit | T::Geometry => ValueKind::Bytes,
        T::Date => ValueKind::Date,
        T::Time | T::TimeNs => ValueKind::Time,
        T::Timestamp | T::TimestampS | T::TimestampMs | T::TimestampNs => ValueKind::DateTime,
        T::TimestampTZ => ValueKind::DateTimeTz,
        T::Uuid => ValueKind::Uuid,
        T::Interval => ValueKind::Interval,
        _ => ValueKind::Text,
    }
}

/// The engine's own name of a logical type, as `typeof()` would spell it.
fn type_name(id: LogicalTypeId, decimal: impl FnOnce() -> (u8, u8)) -> String {
    use LogicalTypeId as T;
    match id {
        T::Boolean => "BOOLEAN",
        T::Tinyint => "TINYINT",
        T::Smallint => "SMALLINT",
        T::Integer => "INTEGER",
        T::Bigint => "BIGINT",
        T::UTinyint => "UTINYINT",
        T::USmallint => "USMALLINT",
        T::UInteger => "UINTEGER",
        T::UBigint => "UBIGINT",
        T::Float => "FLOAT",
        T::Double => "DOUBLE",
        T::Hugeint => "HUGEINT",
        T::UHugeint => "UHUGEINT",
        T::Decimal => {
            let (width, scale) = decimal();
            return format!("DECIMAL({width},{scale})");
        }
        T::Varchar => "VARCHAR",
        T::Blob => "BLOB",
        T::Date => "DATE",
        T::Time => "TIME",
        T::TimeNs => "TIME_NS",
        T::TimeTZ => "TIME WITH TIME ZONE",
        T::Timestamp => "TIMESTAMP",
        T::TimestampS => "TIMESTAMP_S",
        T::TimestampMs => "TIMESTAMP_MS",
        T::TimestampNs => "TIMESTAMP_NS",
        T::TimestampTZ => "TIMESTAMP WITH TIME ZONE",
        T::Interval => "INTERVAL",
        T::Uuid => "UUID",
        T::Enum => "ENUM",
        T::List => "LIST",
        T::Struct => "STRUCT",
        T::Map => "MAP",
        T::Array => "ARRAY",
        T::Union => "UNION",
        T::Bit => "BIT",
        T::Bignum => "BIGNUM",
        T::Geometry => "GEOMETRY",
        T::Variant => "VARIANT",
        _ => "VARCHAR",
    }
    .to_string()
}

fn epoch_date() -> NaiveDate {
    NaiveDate::from_ymd_opt(1970, 1, 1).unwrap_or_default()
}

/// What [`DuckDbConnection::run_statement`] does with a row set: **Strategy** (GoF).
enum RowSink<'a> {
    /// Kept in the result (`run`).
    Collect,
    /// Handed over batch by batch; the first row set of a streamed batch takes it.
    Stream(gogosql_data::RowBatcher<'a>),
    /// Read and dropped: the row sets of a streamed batch after the streamed one.
    Drain,
}

fn timestamp_from_micros(micros: i64) -> Option<NaiveDateTime> {
    DateTime::<Utc>::from_timestamp_micros(micros).map(|d| d.naive_utc())
}

/// A TIME read as nanoseconds since midnight. DuckDB's range ends at `24:00:00` (exactly one
/// day), which no `NaiveTime` holds, so it is kept as that text rather than folded to midnight;
/// any other value outside a day is shown as its raw count.
fn time_value(nanos: i64) -> Value {
    const DAY: i64 = 86_400_000_000_000;
    match nanos {
        DAY => Value::Text("24:00:00".to_string()),
        0..DAY => NaiveTime::from_num_seconds_from_midnight_opt(
            (nanos / 1_000_000_000) as u32,
            (nanos % 1_000_000_000) as u32,
        )
        .map_or_else(|| Value::Text(nanos.to_string()), Value::Time),
        _ => Value::Text(nanos.to_string()),
    }
}

/// A count of `unit` as nanoseconds, so a TIME_NS keeps its last three digits.
fn to_nanos(unit: TimeUnit, value: i64) -> i64 {
    match unit {
        TimeUnit::Second => value.saturating_mul(1_000_000_000),
        TimeUnit::Millisecond => value.saturating_mul(1_000_000),
        TimeUnit::Microsecond => value.saturating_mul(1_000),
        TimeUnit::Nanosecond => value,
    }
}

/// A UUID as DuckDB stores it in a HUGEINT: the top bit flipped so that UUIDs sort as text.
fn uuid_from_hugeint(value: i128) -> uuid::Uuid {
    uuid::Uuid::from_u128((value as u128) ^ (1u128 << 127))
}

/// One cell. `id` is the column's logical type, which tells a TIMESTAMPTZ or a UUID from the
/// physical value it is carried in.
pub fn convert(value: ValueRef<'_>, id: LogicalTypeId) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Boolean(b) => Value::Bool(b),
        ValueRef::TinyInt(i) => Value::Int(i64::from(i)),
        ValueRef::SmallInt(i) => Value::Int(i64::from(i)),
        ValueRef::Int(i) => Value::Int(i64::from(i)),
        ValueRef::BigInt(i) => Value::Int(i),
        ValueRef::HugeInt(i) if id == LogicalTypeId::Uuid => Value::Uuid(uuid_from_hugeint(i)),
        ValueRef::HugeInt(i) => Value::Decimal(i.to_string()),
        ValueRef::UHugeInt(u) => Value::Decimal(u.to_string()),
        ValueRef::UTinyInt(u) => Value::UInt(u64::from(u)),
        ValueRef::USmallInt(u) => Value::UInt(u64::from(u)),
        ValueRef::UInt(u) => Value::UInt(u64::from(u)),
        ValueRef::UBigInt(u) => Value::UInt(u),
        ValueRef::Float(f) => Value::from_f32(f),
        ValueRef::Double(f) => Value::Float(f),
        ValueRef::Decimal(d) => Value::Decimal(d.to_string()),
        ValueRef::Timestamp(unit, v) => {
            let micros = unit.to_micros(v);
            match timestamp_from_micros(micros) {
                // DuckDB keeps a TIMESTAMPTZ as an instant in UTC.
                Some(ts) if id == LogicalTypeId::TimestampTZ => {
                    Value::DateTimeTz(ts.and_utc().fixed_offset())
                }
                Some(ts) => Value::DateTime(ts),
                None => Value::Text(v.to_string()),
            }
        }
        ValueRef::Text(t) if id == LogicalTypeId::Uuid => {
            let text = String::from_utf8_lossy(t);
            uuid::Uuid::parse_str(&text)
                .map(Value::Uuid)
                .unwrap_or_else(|_| Value::Text(text.into_owned()))
        }
        ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) | ValueRef::Geometry(b) => Value::Bytes(b.to_vec()),
        ValueRef::Date32(days) => {
            match epoch_date().checked_add_signed(ChronoDuration::days(i64::from(days))) {
                Some(d) => Value::Date(d),
                None => Value::Text(days.to_string()),
            }
        }
        ValueRef::Time64(unit, v) => time_value(to_nanos(unit, v)),
        ValueRef::Interval {
            months,
            days,
            nanos,
        } => interval_value(months, days, nanos),
        // Nested values have no column of their own in the grid: shown as DuckDB writes them.
        other => Value::Text(render(&other.to_owned())),
    }
}

/// A nested value written the way DuckDB prints it.
fn render(value: &DuckValue) -> String {
    match value {
        DuckValue::Null => "NULL".to_string(),
        DuckValue::Text(s) | DuckValue::Enum(s) => s.clone(),
        DuckValue::List(items) | DuckValue::Array(items) => {
            format!(
                "[{}]",
                items
                    .iter()
                    .map(render_quoted)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        DuckValue::Struct(fields) => format!(
            "{{{}}}",
            fields
                .iter()
                .map(|(k, v)| format!("{}: {}", quote_text(k), render_quoted(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        DuckValue::Map(entries) => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|(k, v)| format!("{}={}", render(k), render(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        DuckValue::Union(inner) => render(inner),
        other => convert_owned(other)
            .to_invariant_string()
            .unwrap_or_else(|| "NULL".to_string()),
    }
}

/// A string literal as DuckDB writes it: between quotes, inner quotes doubled.
fn quote_text(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn render_quoted(value: &DuckValue) -> String {
    match value {
        DuckValue::Text(s) | DuckValue::Enum(s) => quote_text(s),
        other => render(other),
    }
}

fn convert_owned(value: &DuckValue) -> Value {
    match value {
        DuckValue::Null => Value::Null,
        DuckValue::Boolean(b) => Value::Bool(*b),
        DuckValue::TinyInt(i) => Value::Int(i64::from(*i)),
        DuckValue::SmallInt(i) => Value::Int(i64::from(*i)),
        DuckValue::Int(i) => Value::Int(i64::from(*i)),
        DuckValue::BigInt(i) => Value::Int(*i),
        DuckValue::HugeInt(i) => Value::Decimal(i.to_string()),
        DuckValue::UHugeInt(u) => Value::Decimal(u.to_string()),
        DuckValue::UTinyInt(u) => Value::UInt(u64::from(*u)),
        DuckValue::USmallInt(u) => Value::UInt(u64::from(*u)),
        DuckValue::UInt(u) => Value::UInt(u64::from(*u)),
        DuckValue::UBigInt(u) => Value::UInt(*u),
        DuckValue::Float(f) => Value::from_f32(*f),
        DuckValue::Double(f) => Value::Float(*f),
        DuckValue::Decimal(d) => Value::Decimal(d.to_string()),
        DuckValue::Timestamp(unit, v) => timestamp_from_micros(unit.to_micros(*v))
            .map_or_else(|| Value::Text(v.to_string()), Value::DateTime),
        DuckValue::Text(s) | DuckValue::Enum(s) => Value::Text(s.clone()),
        DuckValue::Blob(b) | DuckValue::Geometry(b) => Value::Bytes(b.clone()),
        DuckValue::Date32(days) => epoch_date()
            .checked_add_signed(ChronoDuration::days(i64::from(*days)))
            .map_or_else(|| Value::Text(days.to_string()), Value::Date),
        DuckValue::Time64(unit, v) => time_value(to_nanos(*unit, *v)),
        DuckValue::Interval {
            months,
            days,
            nanos,
        } => interval_value(*months, *days, *nanos),
        other => Value::Text(render(other)),
    }
}

/// An interval, its months, days and time kept apart as DuckDB stores them.
fn interval_value(months: i32, days: i32, nanos: i64) -> Value {
    Value::Interval(Interval::new(months, days, nanos / 1000))
}

/// A value as DuckDB binds it.
pub fn to_duck_value(value: &Value) -> DuckValue {
    match value {
        Value::Null => DuckValue::Null,
        Value::Bool(b) => DuckValue::Boolean(*b),
        Value::Int(i) => DuckValue::BigInt(*i),
        Value::UInt(u) => DuckValue::UBigInt(*u),
        Value::Float(f) => DuckValue::Double(*f),
        // Exact numbers travel as text and DuckDB casts them where they land, so no digit is
        // lost to a binary float on the way.
        Value::Decimal(d) => DuckValue::Text(d.clone()),
        Value::Text(s) => DuckValue::Text(s.clone()),
        Value::Bytes(b) => DuckValue::Blob(b.clone()),
        Value::Date(d) => DuckValue::Date32(d.num_days_from_ce() - epoch_date().num_days_from_ce()),
        Value::Time(t) => DuckValue::Time64(
            TimeUnit::Microsecond,
            (*t - NaiveTime::MIN).num_microseconds().unwrap_or_default(),
        ),
        Value::DateTime(dt) => {
            DuckValue::Timestamp(TimeUnit::Microsecond, dt.and_utc().timestamp_micros())
        }
        Value::DateTimeTz(dt) => DuckValue::Text(dt.to_rfc3339()),
        Value::Uuid(u) => DuckValue::Text(u.to_string()),
        Value::Interval(iv) => DuckValue::Interval {
            months: iv.months,
            days: iv.days,
            nanos: iv.micros.saturating_mul(1000),
        },
    }
}

/// The values for the statement's parameters, in its own order, matched by name.
fn ordered_parameters(
    stmt: &duckdb::Statement<'_>,
    params: &[Parameter],
) -> GgsResult<Vec<DuckValue>> {
    let bare = |n: &str| n.trim_start_matches(['$', '@', ':', '?']).to_string();
    let mut missing = Vec::new();
    let mut values = Vec::with_capacity(stmt.parameter_count());
    for index in 1..=stmt.parameter_count() {
        let name = stmt.parameter_name(index).map_err(map_error)?;
        match params.iter().find(|(n, _)| bare(n) == bare(&name)) {
            Some((_, value)) => values.push(to_duck_value(value)),
            None => missing.push(name),
        }
    }
    if missing.is_empty() {
        Ok(values)
    } else {
        Err(gogosql_data::errors::missing_parameters(&missing))
    }
}

/// [`map_error`] for a failure preparing `sql`: the `LINE n:` and caret DuckDB appends become an
/// offset inside the statement, so the editor can underline the exact place.
pub fn map_error_in(error: duckdb::Error, sql: &str) -> GgsError {
    use gogosql_data::diagnostics as d;
    match map_error(error) {
        GgsError::Database {
            message,
            sql_state,
            engine_code,
            position: None,
        } => {
            let position = match d::caret_in_message(&message) {
                Some((line, Some(column))) => d::offset_from_line_column(sql, line, column),
                Some((line, None)) => {
                    d::offset_from_line(sql, line, d::quoted_in_message(&message))
                }
                None => d::quoted_in_message(&message)
                    .and_then(|near| d::offset_from_line(sql, 1, Some(near)))
                    .filter(|o| *o > 0),
            };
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

/// The driver's failure as the engine reported it.
pub fn map_error(error: duckdb::Error) -> GgsError {
    match error {
        duckdb::Error::DuckDBFailure(e, message) => GgsError::Database {
            message: message.unwrap_or_else(|| e.to_string()),
            sql_state: None,
            engine_code: None,
            position: None,
        },
        other => GgsError::database(other.to_string()),
    }
}

impl DriverConnection for DuckDbConnection {
    /// Nothing else can run on the connection while a result is pending.
    fn keeps_cursor_across_commands(&self) -> bool {
        false
    }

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
        cancel.check()?;
        self.cursor = None;
        let interrupt = self.connection.interrupt_handle();
        guarded(interrupt, options.timeout_seconds, cancel, || {
            self.run_batch(sql, params, options, on_result)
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
        cancel.check()?;
        self.cursor = None;
        let interrupt = self.connection.interrupt_handle();
        let mut streamed = false;
        let outcome = guarded(interrupt, options.timeout_seconds, cancel, || {
            let mut counting = |columns: &[DriverColumn], rows: Vec<Vec<Value>>| {
                streamed = true;
                cancel.check()?;
                on_batch(columns, rows)
            };
            let mut stream =
                RowSink::Stream(gogosql_data::RowBatcher::new(batch_size, &mut counting));
            let statements = DuckDbDialect::instance().split(sql);
            if statements.len() <= 1 {
                let kind = statements.first().map(|s| s.kind).unwrap_or_default();
                self.run_statement(sql, kind, params, options, &mut stream)?;
            } else {
                for s in &statements {
                    self.run_statement(&s.text, s.kind, params, options, &mut stream)?;
                }
            }
            GgsResult::Ok(())
        });
        outcome?;
        if streamed {
            Ok(())
        } else {
            on_batch(&[], Vec::new())
        }
    }

    fn open_row_cursor(
        &mut self,
        sql: &str,
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<DriverResult>> {
        self.cursor = None;
        cancel.check()?;
        if DuckDbDialect::instance().split(sql).len() > 1 {
            return Ok(None);
        }
        // SAFETY: the connection is boxed (stable address) and outlives the cursor, which is
        // dropped first (field order, and every replacement of `self.cursor`).
        let conn: &'static Connection = unsafe { &*(&*self.connection as *const Connection) };
        let Ok(stmt) = conn.prepare(sql) else {
            return Ok(None);
        };
        let stmt = Box::into_raw(Box::new(stmt));
        // SAFETY: `stmt` stays allocated until the cursor (or this function, on failure) frees
        // it, and nothing else refers to it.
        let statement = unsafe { &mut *stmt };
        // Streaming execution: DuckDB produces the chunks as they are read, not all up front, but
        // blocking operators (sorts, aggregates) run here, so the timeout and Stop cover it. Its
        // failure is the statement's error, never a reason to run it again.
        let started = guarded(
            conn.interrupt_handle(),
            options.timeout_seconds,
            cancel,
            || statement.stream_arrow([]).map(drop).map_err(map_error),
        );
        let count = if started.is_ok() {
            statement.column_count()
        } else {
            0
        };
        if count == 0 {
            // SAFETY: from `Box::into_raw` above, not shared with anything.
            drop(unsafe { Box::from_raw(stmt) });
            // It ran: an error is reported, a statement without rows is done.
            return started.map(|()| Some(DriverResult::Affected(-1)));
        }
        let names = statement.column_names();
        let described: Vec<(LogicalTypeId, String)> = (0..count)
            .map(|i| {
                let logical = statement.column_logical_type(i);
                let id = logical.id();
                (
                    id,
                    type_name(id, || (logical.decimal_width(), logical.decimal_scale())),
                )
            })
            .collect();
        let rows = statement.raw_query();
        self.cursor = Some(DuckCursor {
            rows: std::mem::ManuallyDrop::new(rows),
            stmt,
            types: described.iter().map(|(id, _)| *id).collect(),
        });
        let Some((rows, exhausted)) =
            self.read_cursor(options.max_rows, options.timeout_seconds, cancel)?
        else {
            return Ok(None);
        };
        let columns = names
            .into_iter()
            .zip(described)
            .map(|(name, (id, type_name))| DriverColumn::new(name, type_name, kind_of(id)))
            .collect();
        Ok(Some(DriverResult::Rows {
            columns,
            rows,
            truncated: !exhausted,
            describes_source: false,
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
        self.cursor = None;
        let version: String = self
            .connection
            .query_row("SELECT version()", [], |r| r.get(0))
            .map_err(map_error)?;
        let database: String = self
            .connection
            .query_row("SELECT current_database()", [], |r| r.get(0))
            .unwrap_or_else(|_| "main".to_string());
        Ok(ServerInfo::new(
            "DuckDB",
            version,
            if database.is_empty() {
                "main".to_string()
            } else {
                database
            },
        ))
    }

    fn begin(&mut self) -> GgsResult<()> {
        self.cursor = None;
        self.connection
            .execute_batch("BEGIN TRANSACTION")
            .map_err(map_error)
    }

    fn commit(&mut self) -> GgsResult<()> {
        self.cursor = None;
        self.connection.execute_batch("COMMIT").map_err(map_error)
    }

    fn rollback(&mut self) -> GgsResult<()> {
        self.cursor = None;
        self.connection.execute_batch("ROLLBACK").map_err(map_error)
    }

    /// DuckDB has no savepoints (its parser accepts none of SAVEPOINT, ROLLBACK TO or RELEASE),
    /// so a grid write inside the user's transaction is refused rather than risking that work.
    fn supports_savepoints(&self) -> bool {
        false
    }

    fn cancel_handle(&self) -> Option<CancelHandle> {
        let handle = self.connection.interrupt_handle();
        Some(Box::new(move || handle.interrupt()))
    }

    fn is_alive(&mut self) -> bool {
        // An embedded database with a result pending is alive; a probe would invalidate it.
        if self.cursor.is_some() {
            return true;
        }
        self.connection.execute_batch("SELECT 1").is_ok()
    }
}

/// Runs `call` under the shared [`gogosql_data::cancel::guarded`] **Decorator** (GoF), with
/// DuckDB's interrupt handle: every call that reaches the engine (a command, a stream, opening a
/// cursor, reading from it) is bounded by Stop and the timeout.
fn guarded<T>(
    interrupt: Arc<duckdb::InterruptHandle>,
    timeout_seconds: u32,
    cancel: &CancellationToken,
    call: impl FnOnce() -> GgsResult<T>,
) -> GgsResult<T> {
    gogosql_data::cancel::guarded(cancel, timeout_seconds, move || interrupt.interrupt(), call)
}
