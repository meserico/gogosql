//! Adapter: Oracle through the `oracle` crate (ODPI-C) behind the [`DriverConnection`] contract.
//!
//! ODPI-C loads the Oracle Client libraries (Instant Client) when the first connection is made,
//! not when the application starts, so the application builds and runs without them; a machine
//! that lacks them gets a clear error with the remedy when it connects.
//!
//! A statement run outside an explicit transaction is final: the `oracle` crate does not commit
//! by itself, so the connection commits after each successful statement unless `begin` was
//! called.

use crate::source;
use gogosql_abstractions::{
    CancellationToken, ErrorDetail, GgsError, GgsResult, Interval, ServerInfo, Value, ValueKind,
};
use gogosql_data::cancel::{CancelWatch, timeout_error};
use gogosql_data::{
    CancelHandle, CommandOptions, DriverColumn, DriverConnection, DriverResult, Parameter,
};
use oracle::sql_type::{OracleType, ToSql};
use oracle::{Connection, Row, SqlValue};
use std::sync::Arc;
use std::time::Duration;

/// Rows fetched per round trip.
const FETCH_ARRAY_SIZE: u32 = 500;

/// One live Oracle connection.
pub struct OracleConnection {
    connection: Arc<Connection>,
    /// `begin` was called: statements are not committed one by one.
    in_transaction: bool,
    /// What `server_info` reports as the database when the server does not name one.
    connect_string: String,
    /// A call timeout (DPI-1067) fired: ODPI-C leaves the connection unusable after one, so it
    /// reports itself dead and the session reconnects instead of failing on every command.
    broken: bool,
    /// The query kept open for "Load more".
    cursor: Option<OracleCursor>,
}

/// ODPI-C's "call timeout exceeded"; the connection cannot be used afterwards.
const CALL_TIMEOUT_DPI_CODE: i32 = 1067;

impl OracleConnection {
    pub fn new(connection: Connection, connect_string: String) -> Self {
        Self {
            connection: Arc::new(connection),
            in_transaction: false,
            connect_string,
            broken: false,
            cursor: None,
        }
    }

    fn execute(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<Vec<DriverResult>> {
        cancel.check()?;
        if self.broken {
            return Err(broken_connection());
        }
        let connection = self.connection.clone();
        let mut executed = false;
        let outcome = bounded(&connection, options.timeout_seconds, cancel, || {
            run_statement(&connection, sql, params, options, &mut executed)
        });
        let (results, was_query) = match outcome {
            Ok(done) => done,
            Err(failure) => {
                // The statement ran but reading what it handed back (a PL/SQL block's implicit
                // results) failed: outside a transaction its work is rolled back, so the error
                // leaves nothing pending for the next statement to commit unseen.
                self.undo_failed(sql, options, executed, failure.breaks_connection());
                return Err(self.failure(failure, cancel));
            }
        };
        // Autocommit: a statement run outside a transaction is final. A SELECT ... FOR UPDATE
        // takes row locks that nothing would ever release, so it is ended the same way (its
        // rows are already read). A caller that says a transaction is open
        // (`CommandOptions::in_transaction`: a `SET TRANSACTION` it ends itself, the user's
        // pending work) is never committed behind its back.
        if self.autocommits(options) && (!was_query || locks_rows(sql)) {
            connection.commit().map_err(translate)?;
        }
        Ok(results)
    }

    /// Whether a command runs outside any transaction, so it is final on its own.
    fn autocommits(&self, options: &CommandOptions) -> bool {
        !self.in_transaction && !options.in_transaction
    }

    /// The one owner of what a failed command leaves behind outside a transaction: work it did
    /// before failing, or the row locks a `SELECT ... FOR UPDATE` took on the rows it fetched
    /// before an error, Stop or the deadline broke it. Both are rolled back, so nothing stays
    /// pending (or locked) for a later statement to commit unseen.
    fn undo_failed(&self, sql: &str, options: &CommandOptions, executed: bool, broken: bool) {
        if must_roll_back(self.autocommits(options), executed, locks_rows(sql), broken) {
            let _ = self.connection.rollback();
        }
    }
}

/// Whether a failed command is rolled back (see [`OracleConnection::undo_failed`]): outside a
/// transaction, when it ran or may hold row locks, and the connection survived (after a call
/// timeout it is unusable and the server rolls back as it drops it).
pub fn must_roll_back(autocommit: bool, executed: bool, locks_rows: bool, broken: bool) -> bool {
    autocommit && !broken && (executed || locks_rows)
}

impl OracleConnection {
    /// Fetches from the open cursor, cancellable and bounded like any command; the cursor is
    /// closed once exhausted or failed.
    fn read_cursor(
        &mut self,
        limit: usize,
        timeout_seconds: u32,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<(Vec<Vec<Value>>, bool)>> {
        let Some(cursor) = self.cursor.as_mut() else {
            return Ok(None);
        };
        let connection = self.connection.clone();
        match bounded(&connection, timeout_seconds, cancel, || cursor.read(limit)) {
            Ok((rows, exhausted)) => {
                if exhausted {
                    self.cursor = None;
                }
                Ok(Some((rows, exhausted)))
            }
            Err(error) => {
                self.cursor = None;
                Err(self.failure(error, cancel))
            }
        }
    }

    /// The one translation of an error from a bounded call: a call timeout (DPI-1067) leaves the
    /// connection unusable, so it is marked broken; a break by the command's deadline is the
    /// shared timeout error; any other break is a cancellation.
    fn failure(&mut self, failure: Failure, cancel: &CancellationToken) -> GgsError {
        let broken = failure.breaks_connection();
        let Failure {
            error,
            timed_out,
            timeout_seconds,
        } = failure;
        if broken {
            self.broken = true;
            self.in_transaction = false;
            call_timeout(&error.to_string())
        } else if cancel.is_cancelled() {
            GgsError::Cancelled
        } else if timed_out {
            timeout_error(timeout_seconds)
        } else if error.oci_code() == Some(1013) {
            GgsError::Cancelled
        } else {
            translate(error)
        }
    }
}

/// A bounded call that failed, with whether the command's deadline broke it.
struct Failure {
    error: oracle::Error,
    timed_out: bool,
    timeout_seconds: u32,
}

impl Failure {
    /// A call timeout (DPI-1067), after which the connection cannot be used.
    fn breaks_connection(&self) -> bool {
        self.error.dpi_code() == Some(CALL_TIMEOUT_DPI_CODE)
    }
}

/// How much longer than the command's own deadline ODPI-C's call timeout waits: the deadline
/// breaks the call cleanly (ORA-01013) and keeps the connection; the call timeout is only the
/// hard bound for a round trip the break could not reach, and costs the connection.
const CALL_TIMEOUT_GRACE_SECONDS: u64 = 15;

/// Runs one server call inside the command's limits: **Decorator** (GoF) over the call. A
/// [`CancelWatch`] sends `break_execution` on Stop and once the deadline for the *whole* call
/// has passed, however many round trips it makes (every 500-row fetch of a large read is one);
/// ODPI-C's call timeout, which bounds a single round trip, stays armed a little longer as the
/// hard bound for a round trip that never answers the break. Every path (a plain command,
/// opening a cursor, reading from it) goes through here, so the timeout and Stop cover
/// execution as well as fetching. The call timeout needs an 18c client; with an older one the
/// deadline alone bounds the command.
fn bounded<T>(
    connection: &Arc<Connection>,
    timeout_seconds: u32,
    cancel: &CancellationToken,
    call: impl FnOnce() -> oracle::Result<T>,
) -> Result<T, Failure> {
    let watch = {
        let connection = connection.clone();
        CancelWatch::start(cancel, timeout_seconds, move || {
            let _ = connection.break_execution();
        })
    };
    let hard_bound = (timeout_seconds > 0)
        .then(|| Duration::from_secs(u64::from(timeout_seconds) + CALL_TIMEOUT_GRACE_SECONDS));
    let _ = connection.set_call_timeout(hard_bound);
    let outcome = call();
    let timed_out = watch.finish(cancel);
    let _ = connection.set_call_timeout(None);
    outcome.map_err(|error| Failure {
        error,
        timed_out,
        timeout_seconds,
    })
}

/// Whether a query takes row locks (`SELECT ... FOR UPDATE`).
pub fn locks_rows(sql: &str) -> bool {
    let lower = sql.to_ascii_lowercase();
    lower
        .split_whitespace()
        .collect::<Vec<_>>()
        .windows(2)
        .any(|w| w[0] == "for" && w[1].starts_with("update"))
}

/// A command that ran past its timeout; the connection had to be given up with it.
pub fn call_timeout(technical: &str) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_OperationTimedOut")
            .code("GGS-ORA-0003")
            .technical(format!(
                "{technical} (the connection was closed by the client and must be reopened)"
            )),
    )
}

/// The error for a command sent to a connection a timeout left unusable.
fn broken_connection() -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_OperationTimedOut")
            .code("GGS-ORA-0004")
            .technical(
                "The connection is unusable after a call timeout (DPI-1067) and must be reopened.",
            )
            .connection_lost(),
    )
}

/// Values bound to a statement, kept alive for the call.
enum Bind {
    Int(i64),
    Float(f64),
    Text(Option<String>),
    Bytes(Vec<u8>),
    Date(chrono::NaiveDate),
    Timestamp(chrono::NaiveDateTime),
    TimestampTz(chrono::DateTime<chrono::FixedOffset>),
}

impl Bind {
    fn from_value(value: &Value) -> Self {
        match value {
            Value::Null => Bind::Text(None),
            // Oracle has no boolean column type before 23ai; flags are stored as numbers.
            Value::Bool(b) => Bind::Int(i64::from(*b)),
            Value::Int(i) => Bind::Int(*i),
            Value::UInt(u) => {
                i64::try_from(*u).map_or_else(|_| Bind::Text(Some(u.to_string())), Bind::Int)
            }
            Value::Float(f) => Bind::Float(*f),
            // Exact text, read back by the session's NLS_NUMERIC_CHARACTERS, which the connection
            // sets to '.,' so it means the same everywhere.
            Value::Decimal(d) => Bind::Text(Some(d.clone())),
            Value::Text(s) => Bind::Text(Some(s.clone())),
            Value::Bytes(b) => Bind::Bytes(b.clone()),
            Value::Date(d) => Bind::Date(*d),
            Value::Time(_) | Value::Uuid(_) | Value::Interval(_) => {
                Bind::Text(value.to_invariant_string())
            }
            Value::DateTime(dt) => Bind::Timestamp(*dt),
            Value::DateTimeTz(dt) => Bind::TimestampTz(*dt),
        }
    }

    fn as_sql(&self) -> &dyn ToSql {
        match self {
            Bind::Int(v) => v,
            Bind::Float(v) => v,
            Bind::Text(v) => v,
            Bind::Bytes(v) => v,
            Bind::Date(v) => v,
            Bind::Timestamp(v) => v,
            Bind::TimestampTz(v) => v,
        }
    }
}

/// Runs one statement; the flag says it was a query, which leaves nothing to commit.
fn run_statement(
    connection: &Connection,
    sql: &str,
    params: &[Parameter],
    options: &CommandOptions,
    executed: &mut bool,
) -> oracle::Result<(Vec<DriverResult>, bool)> {
    let max_rows = options.max_rows;
    let mut statement = connection
        .statement(sql)
        .fetch_array_size(FETCH_ARRAY_SIZE)
        .build()?;
    let binds: Vec<(String, Bind)> = params
        .iter()
        .map(|(name, value)| {
            (
                name.trim_start_matches(':').to_string(),
                Bind::from_value(value),
            )
        })
        .collect();
    let named: Vec<(&str, &dyn ToSql)> = binds
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_sql()))
        .collect();

    if statement.is_query() {
        let opened = open_query(connection, statement, sql, &named, options)?;
        let kinds: Vec<ValueKind> = opened.columns.iter().map(|c| c.kind).collect();
        let (rows, truncated) = read_rows(opened.rows, &kinds, max_rows)?;
        return Ok((
            vec![DriverResult::Rows {
                columns: opened.columns,
                rows,
                truncated,
                describes_source: opened.describes_source,
            }],
            true,
        ));
    }

    statement.execute_named(&named)?;
    *executed = true;
    let mut results = Vec::new();
    if statement.is_dml() {
        results.push(DriverResult::Affected(
            i64::try_from(statement.row_count()?).unwrap_or(i64::MAX),
        ));
    }
    // A PL/SQL block may hand back cursors through DBMS_SQL.RETURN_RESULT (12c and later), which
    // is Oracle's way of returning several result sets. Reading them needs a 12.1 client (an
    // older one fails with DPI-1050), so with one the block simply returns none.
    if statement.is_plsql() && client_reads_implicit_results() {
        while let Some(mut cursor) = statement.implicit_result()? {
            let rows = cursor.query()?;
            let columns: Vec<DriverColumn> = rows
                .column_info()
                .iter()
                .map(|c| describe_column(c.name(), c.oracle_type()))
                .collect();
            let kinds: Vec<ValueKind> = columns.iter().map(|c| c.kind).collect();
            let (rows, truncated) = read_rows(rows, &kinds, max_rows)?;
            results.push(DriverResult::Rows {
                columns,
                rows,
                truncated,
                describes_source: false,
            });
        }
    }
    Ok((results, false))
}

/// Whether the loaded Oracle Client can read implicit results (12.1 and later).
fn client_reads_implicit_results() -> bool {
    static READS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *READS
        .get_or_init(|| oracle::Version::client().is_ok_and(|v| (v.major(), v.minor()) >= (12, 1)))
}

/// A query executed with its result set open and its columns described.
struct OpenedQuery {
    rows: oracle::ResultSet<'static, Row>,
    columns: Vec<DriverColumn>,
    describes_source: bool,
}

/// Executes `statement`, a query, leaving its rows to be fetched.
fn open_query(
    connection: &Connection,
    mut statement: oracle::Statement,
    sql: &str,
    named: &[(&str, &dyn ToSql)],
    options: &CommandOptions,
) -> oracle::Result<OpenedQuery> {
    // A SELECT from one table is described from the dictionary (OCI cannot say where a column
    // comes from); a table without a primary key gets ROWID appended to find rows by.
    // A dictionary lookup that fails only loses the description, but one stopped by Stop
    // (ORA-01013) or by the call timeout ends here: `bounded` breaks the call once, so the
    // query must not start after it.
    let described = match options.describe_source.then(|| source::read(sql)).flatten() {
        Some(select) => match table_info(connection, &select) {
            Ok(Some(info)) => {
                let rowid = source::needs_rowid(&select, &info);
                Some((select, info, rowid))
            }
            Err(error)
                if error.oci_code() == Some(1013)
                    || error.dpi_code() == Some(CALL_TIMEOUT_DPI_CODE) =>
            {
                return Err(error);
            }
            Ok(None) | Err(_) => None,
        },
        None => None,
    };
    let rewritten = described
        .as_ref()
        .filter(|(_, _, rowid)| *rowid)
        .map(|(select, ..)| source::with_rowid(sql, select));
    if let Some(query) = &rewritten {
        drop(statement);
        statement = connection
            .statement(&query.text)
            .fetch_array_size(FETCH_ARRAY_SIZE)
            .build()
            .map_err(|e| in_users_text(e, query))?;
    }
    let rows = statement
        .into_result_set_named::<Row>(named)
        .map_err(|e| match &rewritten {
            Some(query) => in_users_text(e, query),
            None => e,
        })?;
    let mut columns: Vec<DriverColumn> = rows
        .column_info()
        .iter()
        .map(|c| describe_column(c.name(), c.oracle_type()))
        .collect();
    let origins = described
        .as_ref()
        .and_then(|(select, info, rowid)| source::origins(select, info, &columns, *rowid));
    let describes_source = origins.is_some();
    for (column, origin) in columns.iter_mut().zip(origins.unwrap_or_default()) {
        column.origin = origin;
    }
    // The ROWID added here is the editor's key, not something the user asked to see; a ROWID
    // the query selected itself was not added and stays visible.
    if rewritten.is_some()
        && let Some(last) = columns.last_mut()
    {
        last.hidden = true;
    }
    Ok(OpenedQuery {
        rows,
        columns,
        describes_source,
    })
}

/// The server's error with its parse position moved from the rewritten query (ROWID appended)
/// back to the user's text, so the editor underlines the right spot.
fn in_users_text(error: oracle::Error, query: &source::RowidQuery) -> oracle::Error {
    match error.db_error() {
        Some(db) if db.offset() > 0 && error.oci_code().is_some() => {
            let offset = query.original_offset(db.offset() as usize);
            let moved = oracle::DbError::new(
                db.code(),
                u32::try_from(offset).unwrap_or(u32::MAX),
                db.message(),
                db.fn_name().to_string(),
                db.action().to_string(),
            );
            // The variant is the only way to carry a DbError of one's own in this driver
            // release.
            #[allow(deprecated)]
            oracle::Error::OciError(moved)
        }
        _ => error,
    }
}

/// A query's result set left open on the connection and fetched a batch at a time: **Iterator**
/// (GoF) for "Load more". Oracle keeps it valid while other statements run on the connection.
struct OracleCursor {
    rows: oracle::ResultSet<'static, Row>,
    kinds: Vec<ValueKind>,
}

impl OracleCursor {
    /// Up to `limit` rows (all for zero) and whether the result is exhausted.
    fn read(&mut self, limit: usize) -> oracle::Result<(Vec<Vec<Value>>, bool)> {
        let mut out = Vec::with_capacity(limit.min(4096));
        while limit == 0 || out.len() < limit {
            let Some(row) = self.rows.next() else {
                return Ok((out, true));
            };
            let row = row?;
            out.push(
                row.sql_values()
                    .iter()
                    .zip(&self.kinds)
                    .map(|(v, k)| to_value(v, *k))
                    .collect(),
            );
        }
        Ok((out, false))
    }
}

/// The table a single-table SELECT reads, from the dictionary: `None` when it is not a table the
/// session can see (a view, a missing name), which leaves the result undescribed.
fn table_info(
    connection: &Connection,
    select: &source::SingleTableSelect,
) -> oracle::Result<Option<source::TableInfo>> {
    // An unqualified name is the current schema's table, or else a private or public synonym.
    let resolved = connection.query_row_as_named::<(String, String)>(
        "SELECT owner, table_name FROM (SELECT owner, table_name FROM (
           SELECT t.owner, t.table_name, 0 AS pref FROM all_tables t
            WHERE t.owner = NVL(:o, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')) AND t.table_name = :t
           UNION ALL
           SELECT s.table_owner, s.table_name, CASE s.owner WHEN 'PUBLIC' THEN 2 ELSE 1 END
             FROM all_synonyms s
            WHERE s.synonym_name = :t AND s.db_link IS NULL
              AND s.owner IN (NVL(:o, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')),
                              CASE WHEN :o IS NULL THEN 'PUBLIC' END)
         ) ORDER BY pref) WHERE ROWNUM = 1",
        &[("o", &select.owner), ("t", &select.table)],
    );
    let (owner, table) = match resolved {
        Ok(found) => found,
        Err(error) if error.kind() == oracle::ErrorKind::NoDataFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let exists: i64 = connection.query_row_as(
        "SELECT COUNT(*) FROM all_tables WHERE owner = :1 AND table_name = :2",
        &[&owner, &table],
    )?;
    if exists == 0 {
        return Ok(None);
    }
    let rows = connection.query_as::<(String, i64, String)>(
        "SELECT c.column_name,
                CASE WHEN EXISTS (
                  SELECT 1 FROM all_constraints k
                    JOIN all_cons_columns kc ON kc.owner = k.owner
                     AND kc.constraint_name = k.constraint_name
                   WHERE k.owner = c.owner AND k.table_name = c.table_name
                     AND k.constraint_type = 'P' AND kc.column_name = c.column_name)
                THEN 1 ELSE 0 END,
                c.virtual_column
           FROM all_tab_cols c
          WHERE c.owner = :1 AND c.table_name = :2 AND c.hidden_column = 'NO'
          ORDER BY c.column_id",
        &[&owner, &table],
    )?;
    let mut columns = Vec::new();
    for row in rows {
        let (name, pk, virtual_) = row?;
        columns.push((name, pk == 1, virtual_ == "YES"));
    }
    Ok(Some(source::TableInfo {
        owner,
        table,
        columns,
    }))
}

fn read_rows(
    rows: oracle::ResultSet<'_, Row>,
    kinds: &[ValueKind],
    max_rows: usize,
) -> oracle::Result<(Vec<Vec<Value>>, bool)> {
    let mut out = Vec::new();
    for row in rows {
        let row = row?;
        // An Oracle cursor can be closed early, so the rows past the limit are never fetched.
        if max_rows > 0 && out.len() >= max_rows {
            return Ok((out, true));
        }
        out.push(
            row.sql_values()
                .iter()
                .zip(kinds)
                .map(|(v, k)| to_value(v, *k))
                .collect(),
        );
    }
    Ok((out, false))
}

/// The column as the application sees it.
pub fn describe_column(name: &str, oracle_type: &OracleType) -> DriverColumn {
    DriverColumn::new(name, oracle_type.to_string(), kind_of(oracle_type))
}

/// The application's kind for an Oracle type.
pub fn kind_of(oracle_type: &OracleType) -> ValueKind {
    match oracle_type {
        // A NUMBER with no fraction and few enough digits always fits a 64-bit integer.
        OracleType::Number(precision, 0) if *precision > 0 && *precision <= 18 => ValueKind::Int,
        OracleType::Int64 => ValueKind::Int,
        OracleType::Number(..) | OracleType::Float(_) => ValueKind::Decimal,
        OracleType::BinaryFloat | OracleType::BinaryDouble => ValueKind::Float,
        OracleType::Date | OracleType::Timestamp(_) => ValueKind::DateTime,
        OracleType::TimestampTZ(_) | OracleType::TimestampLTZ(_) => ValueKind::DateTimeTz,
        OracleType::IntervalDS(..) => ValueKind::Interval,
        OracleType::Raw(_) | OracleType::LongRaw | OracleType::BLOB => ValueKind::Bytes,
        OracleType::Boolean => ValueKind::Bool,
        _ => ValueKind::Text,
    }
}

/// Oracle writes `.5` and `-.5`; the application's decimal text always has the leading zero.
pub fn normalize_number(text: &str) -> String {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("-.") {
        format!("-0.{rest}")
    } else if let Some(rest) = text.strip_prefix('.') {
        format!("0.{rest}")
    } else {
        text.to_string()
    }
}

fn to_value(value: &SqlValue<'_>, kind: ValueKind) -> Value {
    if value.is_null().unwrap_or(true) {
        return Value::Null;
    }
    let converted = match kind {
        ValueKind::Int => value.get::<i64>().map(Value::Int),
        ValueKind::Decimal => value
            .get::<String>()
            .map(|t| Value::Decimal(normalize_number(&t))),
        ValueKind::Float => value.get::<f64>().map(Value::Float),
        ValueKind::DateTime => value.get::<chrono::NaiveDateTime>().map(Value::DateTime),
        ValueKind::DateTimeTz => value
            .get::<chrono::DateTime<chrono::FixedOffset>>()
            .map(Value::DateTimeTz),
        ValueKind::Interval => value.get::<chrono::Duration>().map(interval_value),
        ValueKind::Bytes => value.get::<Vec<u8>>().map(Value::Bytes),
        ValueKind::Bool => value.get::<bool>().map(Value::Bool),
        _ => value.get::<String>().map(Value::Text),
    };
    // A type the driver cannot hand over as asked (an object, a BFILE) is still shown as text;
    // one that has no text at all (a nested REF CURSOR) shows its type, never the driver's error.
    converted.unwrap_or_else(|_| unreadable(value))
}

/// The text of a value the driver could not convert as asked: its own text where it has one,
/// else its type in parentheses (`(REF CURSOR)`).
fn unreadable(value: &SqlValue<'_>) -> Value {
    if let Ok(OracleType::RefCursor) = value.oracle_type() {
        return Value::Text(type_placeholder(&OracleType::RefCursor));
    }
    match value.get::<String>() {
        Ok(text) => Value::Text(text),
        Err(_) => Value::Text(
            value
                .oracle_type()
                .map(type_placeholder)
                .unwrap_or_else(|_| "(?)".into()),
        ),
    }
}

/// `(TYPE)`: what a cell shows for a value that has no text.
pub fn type_placeholder(oracle_type: &OracleType) -> String {
    format!("({oracle_type})")
}

/// An INTERVAL DAY TO SECOND as a value. One longer than microseconds can count (about 292,000
/// years; an INTERVAL DAY(9) holds up to 999,999,999 days) is shown as its text, never as NULL.
fn interval_value(duration: chrono::Duration) -> Value {
    match duration.num_microseconds() {
        Some(us) => Value::Interval(Interval::from_micros(us)),
        None => Value::Text(interval_text(duration)),
    }
}

/// `+DDDDDDDDD HH:MI:SS.FFFFFF`, the server's own spelling of an INTERVAL DAY TO SECOND.
fn interval_text(duration: chrono::Duration) -> String {
    let sign = if duration < chrono::Duration::zero() {
        '-'
    } else {
        '+'
    };
    let duration = duration.abs();
    let days = duration.num_days();
    let rest = duration - chrono::Duration::days(days);
    let seconds = rest.num_seconds();
    let micros = (rest - chrono::Duration::seconds(seconds))
        .num_microseconds()
        .unwrap_or(0);
    format!(
        "{sign}{days:09} {:02}:{:02}:{:02}.{micros:06}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// Error numbers that mean the Oracle Client libraries could not be loaded.
const MISSING_CLIENT_DPI_CODES: &[i32] = &[1047, 1072];

/// ORA- numbers that mean the session is gone: killed (00028), not logged on (01012), idle
/// limit exceeded (02396), end-of-file on channel (03113), not connected (03114), lost contact
/// (03135), and the network layer's closed or lost connection (12537, 12547, 12570).
pub const CONNECTION_LOST_ORA_CODES: &[i32] =
    &[28, 1012, 2396, 3113, 3114, 3135, 12537, 12547, 12570];

/// DPI- numbers that mean the session is gone: not connected (1010), closed by the server (1080).
const CONNECTION_LOST_DPI_CODES: &[i32] = &[1010, 1080];

/// The engine's error, or a described one when the client libraries are missing.
pub fn translate(error: oracle::Error) -> GgsError {
    if error
        .dpi_code()
        .is_some_and(|c| MISSING_CLIENT_DPI_CODES.contains(&c))
    {
        return missing_client(&error.to_string());
    }
    let (message, code, offset) = match error.db_error() {
        Some(db) => (
            db.message().to_string(),
            error.oci_code().map(|c| format!("ORA-{c:05}")),
            Some(db.offset() as usize),
        ),
        None => (error.to_string(), None, None),
    };
    let lost = error
        .oci_code()
        .is_some_and(|c| CONNECTION_LOST_ORA_CODES.contains(&c))
        || error
            .dpi_code()
            .is_some_and(|c| CONNECTION_LOST_DPI_CODES.contains(&c));
    let sql_state = lost.then(|| gogosql_abstractions::CONNECTION_LOST_SQLSTATE.to_string());
    GgsError::Database {
        message,
        sql_state,
        engine_code: code,
        position: offset.filter(|o| *o > 0),
    }
}

/// The error a machine without Oracle Instant Client gets, with the remedy.
pub fn missing_client(technical: &str) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_OracleClientMissing")
            .code("GGS-ORA-0002")
            .remediation("Remediation_InstallOracleInstantClient")
            .technical(technical),
    )
}

/// A savepoint name as a quoted identifier.
pub fn quote_savepoint(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl DriverConnection for OracleConnection {
    fn run(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
        Ok((self.execute(sql, params, options, cancel)?, Vec::new()))
    }

    /// Streams a query: rows are fetched `FETCH_ARRAY_SIZE` at a time and handed over batch by
    /// batch, so an export never holds the whole table. Anything else (DML, a PL/SQL block with
    /// implicit results) runs as a command and its first row set is handed over.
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
        if self.broken {
            return Err(broken_connection());
        }
        let connection = self.connection.clone();
        let statement = connection
            .statement(sql)
            .fetch_array_size(FETCH_ARRAY_SIZE)
            .build()
            .map_err(translate)?;
        if !statement.is_query() {
            drop(statement);
            for result in self.execute(sql, params, options, cancel)? {
                if let DriverResult::Rows { columns, rows, .. } = result {
                    return gogosql_data::hand_over_in_batches(
                        &columns, rows, batch_size, cancel, on_batch,
                    );
                }
            }
            return on_batch(&[], Vec::new());
        }
        let binds: Vec<(String, Bind)> = params
            .iter()
            .map(|(name, value)| {
                (
                    name.trim_start_matches(':').to_string(),
                    Bind::from_value(value),
                )
            })
            .collect();
        let named: Vec<(&str, &dyn ToSql)> = binds
            .iter()
            .map(|(n, b)| (n.as_str(), b.as_sql()))
            .collect();
        let mut batcher = gogosql_data::RowBatcher::new(batch_size, on_batch);
        let mut refused: Option<GgsError> = None;
        let mut columns = Vec::new();
        let outcome = bounded(&connection, options.timeout_seconds, cancel, || {
            let opened = open_query(&connection, statement, sql, &named, options)?;
            let kinds: Vec<ValueKind> = opened.columns.iter().map(|c| c.kind).collect();
            columns = opened.columns;
            for row in opened.rows {
                let row = row?;
                // An Oracle cursor can be closed early, so rows past the limit are never fetched.
                if options.max_rows > 0 && batcher.rows_seen() >= options.max_rows {
                    break;
                }
                let value = row
                    .sql_values()
                    .iter()
                    .zip(&kinds)
                    .map(|(v, k)| to_value(v, *k))
                    .collect();
                if let Err(error) = cancel.check().and_then(|()| batcher.push(&columns, value)) {
                    refused = Some(error);
                    break;
                }
            }
            Ok(())
        });
        if let Err(failure) = outcome {
            self.undo_failed(sql, options, false, failure.breaks_connection());
            return Err(self.failure(failure, cancel));
        }
        if let Some(error) = refused {
            // Stopped between rows: the rows read so far may be locked.
            self.undo_failed(sql, options, false, false);
            return Err(error);
        }
        // As in `execute`: a locking read outside a transaction would hold its locks forever.
        if self.autocommits(options) && locks_rows(sql) {
            connection.commit().map_err(translate)?;
        }
        batcher.finish(&columns)
    }

    fn open_row_cursor(
        &mut self,
        sql: &str,
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<DriverResult>> {
        self.cursor = None;
        cancel.check()?;
        // Row locks would be held for as long as the cursor stays open: such a query runs plainly.
        if self.broken || locks_rows(sql) {
            return Ok(None);
        }
        let Ok(statement) = self
            .connection
            .statement(sql)
            .fetch_array_size(FETCH_ARRAY_SIZE)
            .build()
        else {
            return Ok(None);
        };
        if !statement.is_query() {
            return Ok(None);
        }
        // From here the statement runs on the server: its failure is the statement's error,
        // bounded and cancellable like any command.
        let connection = self.connection.clone();
        let opened = bounded(&connection, options.timeout_seconds, cancel, || {
            open_query(&connection, statement, sql, &[], options)
        })
        .map_err(|error| self.failure(error, cancel))?;
        self.cursor = Some(OracleCursor {
            rows: opened.rows,
            kinds: opened.columns.iter().map(|c| c.kind).collect(),
        });
        let Some((rows, exhausted)) =
            self.read_cursor(options.max_rows, options.timeout_seconds, cancel)?
        else {
            return Ok(None);
        };
        Ok(Some(DriverResult::Rows {
            columns: opened.columns,
            rows,
            truncated: !exhausted,
            describes_source: opened.describes_source,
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
        let (version, _) = self.connection.server_version().map_err(translate)?;
        let database = self
            .query_strings("SELECT SYS_CONTEXT('USERENV', 'CON_NAME') FROM dual", &[])
            .ok()
            .and_then(|v| v.into_iter().next())
            .unwrap_or_else(|| self.connect_string.clone());
        Ok(ServerInfo::new(
            "Oracle Database",
            version.to_string(),
            database,
        ))
    }

    fn begin(&mut self) -> GgsResult<()> {
        self.in_transaction = true;
        Ok(())
    }

    fn commit(&mut self) -> GgsResult<()> {
        self.in_transaction = false;
        if self.broken {
            return Err(broken_connection());
        }
        self.connection.commit().map_err(translate)
    }

    fn rollback(&mut self) -> GgsResult<()> {
        self.in_transaction = false;
        self.connection.rollback().map_err(translate)
    }

    fn cancel_handle(&self) -> Option<CancelHandle> {
        let connection = self.connection.clone();
        Some(Box::new(move || {
            let _ = connection.break_execution();
        }))
    }

    fn is_alive(&mut self) -> bool {
        !self.broken && self.connection.ping().is_ok()
    }

    // `SAVEPOINT name` is the standard default. Oracle undoes to one with `ROLLBACK TO name` and
    // has no statement that releases one: a savepoint simply lapses at the end of the transaction.

    // The name is quoted in both, so a name Oracle would fold or reject unquoted works.
    fn savepoint(&mut self, name: &str) -> GgsResult<()> {
        DriverConnection::execute(self, &format!("SAVEPOINT {}", quote_savepoint(name)), &[])
            .map(|_| ())
    }

    fn rollback_to_savepoint(&mut self, name: &str) -> GgsResult<()> {
        DriverConnection::execute(
            self,
            &format!("ROLLBACK TO SAVEPOINT {}", quote_savepoint(name)),
            &[],
        )
        .map(|_| ())
    }

    fn release_savepoint(&mut self, _name: &str) -> GgsResult<()> {
        Ok(())
    }

    // `run_streaming` keeps the default: a command returns one outcome here, and the implicit
    // results of a PL/SQL block are only available once the block has finished.
}

impl Drop for OracleConnection {
    fn drop(&mut self) {
        // An open result set would keep the connection from closing.
        self.cursor = None;
        // Anything not committed by the user is not committed by closing either.
        if self.in_transaction {
            let _ = self.connection.rollback();
        }
        let _ = self.connection.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_interval_too_long_for_microseconds_is_text_not_null() {
        let short = chrono::Duration::days(2) + chrono::Duration::milliseconds(1500);
        assert_eq!(
            interval_value(short),
            Value::Interval(Interval::from_micros(short.num_microseconds().unwrap()))
        );
        let long = chrono::Duration::days(999_999_999)
            + chrono::Duration::seconds(3 * 3600 + 4 * 60 + 5)
            + chrono::Duration::microseconds(6);
        assert_eq!(
            interval_value(long),
            Value::Text("+999999999 03:04:05.000006".into())
        );
        assert_eq!(
            interval_value(-long),
            Value::Text("-999999999 03:04:05.000006".into())
        );
    }

    #[test]
    fn numbers_keep_their_leading_zero() {
        assert_eq!(normalize_number(".5"), "0.5");
        assert_eq!(normalize_number("-.25"), "-0.25");
        assert_eq!(normalize_number("12.5"), "12.5");
    }

    #[test]
    fn oracle_types_map_to_kinds() {
        assert_eq!(kind_of(&OracleType::Number(10, 0)), ValueKind::Int);
        assert_eq!(kind_of(&OracleType::Number(19, 0)), ValueKind::Decimal);
        assert_eq!(kind_of(&OracleType::Number(0, -127)), ValueKind::Decimal);
        assert_eq!(kind_of(&OracleType::Number(10, 2)), ValueKind::Decimal);
        assert_eq!(kind_of(&OracleType::Date), ValueKind::DateTime);
        assert_eq!(kind_of(&OracleType::TimestampTZ(6)), ValueKind::DateTimeTz);
        assert_eq!(kind_of(&OracleType::BLOB), ValueKind::Bytes);
        assert_eq!(kind_of(&OracleType::CLOB), ValueKind::Text);
        assert_eq!(kind_of(&OracleType::BinaryDouble), ValueKind::Float);
        assert_eq!(
            describe_column("ID", &OracleType::Varchar2(20)).engine_type_name,
            "VARCHAR2(20)"
        );
    }

    #[test]
    fn select_for_update_is_recognised() {
        assert!(locks_rows("SELECT * FROM t FOR UPDATE"));
        assert!(locks_rows("select *\nfrom t\nfor  update nowait"));
        assert!(!locks_rows("SELECT update_count FROM t"));
    }

    #[test]
    fn a_failed_locking_read_is_rolled_back_outside_a_transaction() {
        // A SELECT ... FOR UPDATE stopped mid-fetch never "executed" as DML, yet holds locks.
        assert!(must_roll_back(true, false, true, false));
        assert!(must_roll_back(true, true, false, false));
        assert!(!must_roll_back(true, false, false, false));
        // The user's transaction is never ended behind their back.
        assert!(!must_roll_back(false, true, true, false));
        // After a call timeout the connection is gone.
        assert!(!must_roll_back(true, true, true, true));
    }

    #[test]
    fn a_value_without_text_shows_its_type() {
        assert_eq!(type_placeholder(&OracleType::RefCursor), "(REF CURSOR)");
        assert_eq!(kind_of(&OracleType::Json), ValueKind::Text);
        assert_eq!(kind_of(&OracleType::Vector), ValueKind::Text);
    }

    #[test]
    // The variant is the only way to build a DbError in this driver release.
    #[allow(deprecated)]
    fn a_killed_session_is_a_lost_connection() {
        for code in [28, 1012, 2396] {
            let error = translate(oracle::Error::OciError(oracle::DbError::new(
                code,
                0,
                "session gone",
                String::new(),
                String::new(),
            )));
            assert!(error.is_connection_lost(), "ORA-{code:05}");
            assert_eq!(
                gogosql_sql::standard_error_scope(&error),
                gogosql_sql::ErrorScope::Session
            );
        }
    }

    #[test]
    fn savepoint_names_are_quoted() {
        assert_eq!(quote_savepoint("sp_1"), "\"sp_1\"");
        assert_eq!(quote_savepoint("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn a_call_timeout_is_described() {
        let GgsError::Detailed(detail) = call_timeout("DPI-1067") else {
            panic!("expected a detailed error")
        };
        assert_eq!(detail.message_key, "Error_OperationTimedOut");
    }

    #[test]
    fn a_missing_client_is_described_with_its_remedy() {
        let GgsError::Detailed(detail) =
            missing_client("DPI-1047: Cannot locate a 64-bit Oracle Client library")
        else {
            panic!("expected a detailed error");
        };
        assert_eq!(detail.message_key, "Error_OracleClientMissing");
        assert_eq!(
            detail.remediation_keys,
            vec!["Remediation_InstallOracleInstantClient".to_string()]
        );
    }
}
