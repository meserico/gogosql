//! Adapter: the `postgres` crate behind [`DriverConnection`].

use crate::params;
use crate::value::{PgParam, Raw, decode, has_binary_decoder, kind_of, simple_text, type_name};
use gogosql_abstractions::{CancellationToken, GgsError, GgsResult, ServerInfo, Value};
use gogosql_data::cancel::{CancelWatch, timeout_error};
use gogosql_data::messages::MessageLog;
use gogosql_data::{
    CancelHandle, ColumnOrigin, CommandOptions, DriverColumn, DriverConnection, DriverResult,
    Parameter,
};
use parking_lot::Mutex;
use postgres::error::ErrorPosition;
use postgres::fallible_iterator::FallibleIterator;
use postgres::{Client, SimpleQueryMessage, Statement};
use postgres_native_tls::MakeTlsConnector;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Where the columns of one relation come from, read once per relation oid.
#[derive(Debug)]
struct Relation {
    schema: String,
    table: String,
    columns: HashMap<i16, RelationColumn>,
}

#[derive(Debug)]
struct RelationColumn {
    name: String,
    is_key: bool,
    is_auto_increment: bool,
    is_generated: bool,
}

/// How one statement's result is read (see [`PgConnection::prepare_reading`]).
enum Reading {
    Prepared(Prepared),
    /// Through the simple protocol, as text, with the parameters written in as literals.
    Simple(String),
}

/// A prepared statement and the result columns as the user's statement describes them (a column
/// the server renders as text keeps its own type name).
struct Prepared {
    statement: Statement,
    columns: Vec<DriverColumn>,
    /// The text sent, against which the server reports error positions.
    text: String,
    /// The statement was wrapped so some columns are rendered as text: positions the server
    /// reports point into the wrapper, not into what the user wrote, and are dropped.
    rendered: bool,
}

impl Prepared {
    fn error(&self, error: &postgres::Error) -> GgsError {
        match map_error(error, Some(&self.text)) {
            GgsError::Database {
                message,
                sql_state,
                engine_code,
                ..
            } if self.rendered => GgsError::Database {
                message,
                sql_state,
                engine_code,
                position: None,
            },
            other => other,
        }
    }
}

/// Relations whose columns are remembered per connection before the cache starts again.
const RELATION_CACHE_LIMIT: usize = 1024;

/// One open PostgreSQL connection.
pub struct PgConnection {
    client: Client,
    notices: Arc<Mutex<MessageLog>>,
    tls: MakeTlsConnector,
    /// Result identity per relation oid; `None` caches "not a relation we can describe".
    /// Bounded at [`RELATION_CACHE_LIMIT`] entries.
    relations: HashMap<u32, Option<Arc<Relation>>>,
    /// The connection was opened read-only; statements that would lift that are refused.
    read_only: bool,
    /// `server_version_num`, read once when the connection opens (see [`read_server_version`]).
    server_version: i32,
}

/// Reads `server_version_num` on a fresh session, before any transaction can make the read
/// fail. A failure fails the connect with its coded error: the version gates never guess.
pub(crate) fn read_server_version(client: &mut Client) -> GgsResult<i32> {
    let text: String = client
        .query_one("SELECT current_setting('server_version_num')", &[])
        .and_then(|row| row.try_get(0))
        .map_err(|e| map_error(&e, None))?;
    parse_server_version(&text)
}

/// `server_version_num` as a number; anything else is an error (coded `GGS-PG-0001` by the
/// provider's translator), never an "old server".
pub(crate) fn parse_server_version(text: &str) -> GgsResult<i32> {
    match text.trim().parse::<i32>() {
        Ok(version) if version > 0 => Ok(version),
        _ => Err(crate::errors::unreadable_server_version(text)),
    }
}

/// The decimals in the text of `1::money::numeric`: `1.00` gives 2, `1` gives 0.
fn money_scale_of(text: &str) -> u32 {
    text.trim()
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len() as u32)
}

impl PgConnection {
    pub(crate) fn new(
        client: Client,
        notices: Arc<Mutex<MessageLog>>,
        tls: MakeTlsConnector,
        read_only: bool,
        server_version: i32,
    ) -> Self {
        Self {
            client,
            notices,
            tls,
            relations: HashMap::new(),
            read_only,
            server_version,
        }
    }

    /// The `server_version_num` read at connect, which the catalogue's version gates also read.
    pub(crate) fn server_version_num(&self) -> i32 {
        self.server_version
    }

    /// The number of decimals `money` has under the session's `lc_monetary`, asked for each
    /// result that holds money (the setting can change at any time), and 2 for one that does not.
    fn money_scale(&mut self, types: &[postgres::types::Type]) -> GgsResult<u32> {
        if !types.iter().any(crate::value::uses_money) {
            return Ok(2);
        }
        let text: String = self
            .client
            .query_one("SELECT (1::money)::numeric::text", &[])
            .and_then(|row| row.try_get(0))
            .map_err(|e| map_error(&e, None))?;
        Ok(money_scale_of(&text))
    }

    /// Prepares a statement for reading. A result whose types the binary decoder reads goes
    /// through the extended protocol as it is; one holding any other type (`record`,
    /// `regclass`, `point`…) is wrapped so the server renders those columns as text, or, when
    /// the statement cannot be wrapped, read whole through the simple protocol as text. Raw
    /// binary bytes are never shown as a value.
    fn prepare_reading(
        &mut self,
        sql: &str,
        text: &str,
        names: &[String],
        values: &[PgParam],
    ) -> Result<Reading, postgres::Error> {
        let statement = self.client.prepare(text)?;
        let columns: Vec<DriverColumn> = statement
            .columns()
            .iter()
            .map(|c| DriverColumn::new(c.name(), type_name(c.type_()), kind_of(c.type_())))
            .collect();
        if statement
            .columns()
            .iter()
            .all(|c| has_binary_decoder(c.type_()))
        {
            return Ok(Reading::Prepared(Prepared {
                statement,
                columns,
                text: text.to_string(),
                rendered: false,
            }));
        }
        let shape: Vec<(&str, bool)> = statement
            .columns()
            .iter()
            .map(|c| (c.name(), !has_binary_decoder(c.type_())))
            .collect();
        if let Some(wrapped) = params::text_rendering(text, &shape) {
            match self.client.prepare(&wrapped) {
                Ok(statement) => {
                    return Ok(Reading::Prepared(Prepared {
                        statement,
                        columns,
                        text: wrapped,
                        rendered: true,
                    }));
                }
                Err(error) => {
                    tracing::debug!(%error, "a result could not be wrapped to be read as text");
                }
            }
        }
        Ok(Reading::Simple(params::inline_named(sql, names, values)))
    }

    fn run_inner(
        &mut self,
        sql: &str,
        parameters: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(DriverResult),
    ) -> GgsResult<()> {
        let names: Vec<String> = parameters.iter().map(|(n, _)| n.clone()).collect();
        let (text, replacements) = params::rewrite_named_mapped(sql, &names);
        let values: Vec<PgParam> = parameters.iter().map(|(_, v)| PgParam(v.clone())).collect();
        let remap = |error: GgsError| remap_position(error, &replacements);

        match self.prepare_reading(sql, &text, &names, &values) {
            Ok(Reading::Prepared(prepared)) => {
                on_result(
                    self.run_prepared(&prepared, &values, options, cancel)
                        .map_err(remap)?,
                );
                Ok(())
            }
            Ok(Reading::Simple(inlined)) => self.run_simple(&inlined, options, cancel, on_result),
            // A batch of several statements cannot be prepared; the simple protocol runs it whole
            // and returns one outcome per statement, at the price of untyped (text) values.
            //
            // Never for a plan: the editor's splitter and the server can read a text differently
            // (`standard_conforming_strings = off`), and running the whole text would execute the
            // statements after the one being explained.
            Err(error) if parameters.is_empty() && is_multiple_commands(&error) => {
                if is_explain(sql) {
                    return Err(explain_one_statement_error());
                }
                self.run_simple(sql, options, cancel, on_result)
            }
            Err(error) => Err(remap(map_error(&error, Some(&text)))),
        }
    }

    /// Fills in where each result column comes from, when the caller asked for it
    /// ([`CommandOptions::describe_source`]): it costs a catalogue read per new relation.
    fn with_origins(
        &mut self,
        statement: &Statement,
        mut columns: Vec<DriverColumn>,
        options: &CommandOptions,
    ) -> Vec<DriverColumn> {
        if !options.describe_source {
            return columns;
        }
        let origins: Vec<(Option<u32>, Option<i16>)> = statement
            .columns()
            .iter()
            .map(|c| (c.table_oid(), c.column_id()))
            .collect();
        for (column, (oid, attnum)) in columns.iter_mut().zip(origins) {
            column.origin = self.origin(oid, attnum);
        }
        columns
    }

    /// Runs a text through the simple protocol and hands its first result over in batches.
    fn stream_simple(
        &mut self,
        sql: &str,
        options: &CommandOptions,
        batch_size: usize,
        cancel: &CancellationToken,
        on_batch: &mut gogosql_data::RowBatchSink<'_>,
    ) -> GgsResult<()> {
        let mut first = None;
        self.run_simple(sql, options, cancel, &mut |r| {
            if first.is_none()
                && let DriverResult::Rows { columns, rows, .. } = r
            {
                first = Some((columns, rows));
            }
        })?;
        match first {
            Some((columns, rows)) => {
                gogosql_data::hand_over_in_batches(&columns, rows, batch_size, cancel, on_batch)
            }
            None => on_batch(&[], Vec::new()),
        }
    }

    /// [`DriverConnection::stream_rows`]: a single statement is read row by row through the
    /// extended protocol; a batch of several goes through the simple protocol, which reads it
    /// whole, and is handed over in batches afterwards.
    #[allow(clippy::too_many_arguments)]
    fn stream_inner(
        &mut self,
        sql: &str,
        parameters: &[Parameter],
        options: &CommandOptions,
        batch_size: usize,
        cancel: &CancellationToken,
        on_batch: &mut gogosql_data::RowBatchSink<'_>,
    ) -> GgsResult<()> {
        let names: Vec<String> = parameters.iter().map(|(n, _)| n.clone()).collect();
        let (text, replacements) = params::rewrite_named_mapped(sql, &names);
        let values: Vec<PgParam> = parameters.iter().map(|(_, v)| PgParam(v.clone())).collect();
        // As in `run_inner`: positions go back to the text the user wrote.
        let remap = |error: GgsError| remap_position(error, &replacements);
        let prepared = match self.prepare_reading(sql, &text, &names, &values) {
            Ok(Reading::Prepared(prepared)) => prepared,
            Ok(Reading::Simple(inlined)) => {
                return self.stream_simple(&inlined, options, batch_size, cancel, on_batch);
            }
            Err(error) if parameters.is_empty() && is_multiple_commands(&error) => {
                return self.stream_simple(sql, options, batch_size, cancel, on_batch);
            }
            Err(error) => return Err(remap(map_error(&error, Some(&text)))),
        };
        if prepared.columns.is_empty() {
            self.run_prepared(&prepared, &values, options, cancel)
                .map_err(remap)?;
            return on_batch(&[], Vec::new());
        }
        let columns = self.with_origins(&prepared.statement, prepared.columns.clone(), options);
        let types: Vec<postgres::types::Type> = prepared
            .statement
            .columns()
            .iter()
            .map(|c| c.type_().clone())
            .collect();
        let money_scale = self.money_scale(&types).map_err(remap)?;
        let token = self.client.cancel_token();
        let mut iter = self
            .client
            .query_raw(&prepared.statement, values.iter())
            .map_err(|e| remap(prepared.error(&e)))?;
        let mut batcher = gogosql_data::RowBatcher::new(batch_size, on_batch);
        let mut read = 0usize;
        while let Some(row) = iter.next().map_err(|e| remap(prepared.error(&e)))? {
            if options.max_rows > 0 && read >= options.max_rows {
                // As in `run_prepared`: stop the server sending rows nobody will write.
                if !options.in_transaction
                    && params::is_plain_read(sql)
                    && token.cancel_query(self.tls.clone()).is_ok()
                {
                    while let Ok(Some(_)) = iter.next() {}
                }
                break;
            }
            read += 1;
            if read.is_multiple_of(512) {
                cancel.check()?;
            }
            let mut row_values = Vec::with_capacity(types.len());
            for (index, ty) in types.iter().enumerate() {
                let raw: Raw<'_> = row
                    .try_get(index)
                    .map_err(|e| GgsError::database(e.to_string()))?;
                row_values.push(decode(ty, raw.0, money_scale));
            }
            batcher.push(&columns, row_values)?;
        }
        batcher.finish(&columns)
    }

    fn run_prepared(
        &mut self,
        prepared: &Prepared,
        values: &[PgParam],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<DriverResult> {
        let statement = &prepared.statement;
        if prepared.columns.is_empty() {
            let mut rows = self
                .client
                .query_raw(statement, values.iter())
                .map_err(|e| prepared.error(&e))?;
            while rows.next().map_err(|e| prepared.error(&e))?.is_some() {}
            let affected = rows
                .rows_affected()
                .map_or(-1, |n| i64::try_from(n).unwrap_or(i64::MAX));
            // The statement may have changed a table's shape; what was learnt about it is stale.
            self.relations.clear();
            return Ok(DriverResult::Affected(affected));
        }

        let columns = self.with_origins(statement, prepared.columns.clone(), options);
        let types: Vec<postgres::types::Type> = statement
            .columns()
            .iter()
            .map(|c| c.type_().clone())
            .collect();
        let money_scale = self.money_scale(&types)?;

        let token = self.client.cancel_token();
        let mut iter = self
            .client
            .query_raw(statement, values.iter())
            .map_err(|e| prepared.error(&e))?;
        let mut rows = Vec::new();
        let mut truncated = false;
        while let Some(row) = iter.next().map_err(|e| prepared.error(&e))? {
            if options.max_rows > 0 && rows.len() >= options.max_rows {
                // One row past the limit proves there were more; the rest are not read into memory.
                // A plain read outside a transaction is also cancelled, so the server stops
                // sending what nobody will look at; inside a transaction a cancel would abort it.
                truncated = true;
                if !options.in_transaction
                    && params::is_plain_read(&prepared.text)
                    && token.cancel_query(self.tls.clone()).is_ok()
                {
                    // Read on until the statement ends (normally with the cancel's 57014, which
                    // belongs to this statement and is swallowed), so the cancel cannot outlive
                    // it and land on whatever runs next.
                    while let Ok(Some(_)) = iter.next() {}
                }
                break;
            }
            if rows.len() % 512 == 0 {
                cancel.check()?;
            }
            let mut values = Vec::with_capacity(types.len());
            for (index, ty) in types.iter().enumerate() {
                let raw: Raw<'_> = row
                    .try_get(index)
                    .map_err(|e| GgsError::database(e.to_string()))?;
                values.push(decode(ty, raw.0, money_scale));
            }
            rows.push(values);
        }
        Ok(DriverResult::Rows {
            columns,
            rows,
            truncated,
            describes_source: options.describe_source,
        })
    }

    /// The simple protocol. The synchronous client reads the whole batch before returning and
    /// returns only the error when any statement in it fails; a batch reaches here only when the
    /// splitter left several statements in one text, and the server rolls such a batch back as
    /// one implicit transaction anyway.
    fn run_simple(
        &mut self,
        sql: &str,
        options: &CommandOptions,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(DriverResult),
    ) -> GgsResult<()> {
        let messages = self
            .client
            .simple_query(sql)
            .map_err(|e| map_error(&e, Some(sql)))?;
        cancel.check()?;
        let mut current: Option<(Vec<DriverColumn>, Vec<Vec<Value>>, bool)> = None;
        for message in messages {
            match message {
                SimpleQueryMessage::RowDescription(columns) => {
                    let columns = columns
                        .iter()
                        .map(|c| {
                            DriverColumn::new(
                                c.name(),
                                "text",
                                gogosql_abstractions::ValueKind::Text,
                            )
                        })
                        .collect();
                    current = Some((columns, Vec::new(), false));
                }
                SimpleQueryMessage::Row(row) => {
                    if let Some((_, rows, truncated)) = current.as_mut() {
                        if options.max_rows > 0 && rows.len() >= options.max_rows {
                            *truncated = true;
                            continue;
                        }
                        rows.push((0..row.len()).map(|i| simple_text(row.get(i))).collect());
                    }
                }
                SimpleQueryMessage::CommandComplete(count) => match current.take() {
                    Some((columns, rows, truncated)) => on_result(DriverResult::Rows {
                        columns,
                        rows,
                        truncated,
                        describes_source: false,
                    }),
                    None => on_result(DriverResult::Affected(
                        i64::try_from(count).unwrap_or(i64::MAX),
                    )),
                },
                _ => {}
            }
        }
        if let Some((columns, rows, truncated)) = current {
            on_result(DriverResult::Rows {
                columns,
                rows,
                truncated,
                describes_source: false,
            });
        }
        self.relations.clear();
        Ok(())
    }

    /// What the engine says a column is: the relation oid and attribute number it reported,
    /// resolved through the catalogue (cached per oid), with the primary key from `pg_index`.
    fn origin(&mut self, oid: Option<u32>, attnum: Option<i16>) -> Option<ColumnOrigin> {
        let (oid, attnum) = (oid.filter(|o| *o != 0)?, attnum.filter(|a| *a > 0)?);
        let relation = match self.relations.get(&oid) {
            Some(cached) => cached.clone(),
            None => {
                let loaded = self.load_relation(oid).map(Arc::new);
                if self.relations.len() >= RELATION_CACHE_LIMIT {
                    self.relations.clear();
                }
                self.relations.insert(oid, loaded.clone());
                loaded
            }
        }?;
        let column = relation.columns.get(&attnum)?;
        let key_columns = column
            .is_key
            .then(|| relation.columns.values().filter(|c| c.is_key).count());
        Some(ColumnOrigin {
            catalog: None,
            schema: Some(relation.schema.clone()),
            table: relation.table.clone(),
            column: column.name.clone(),
            is_key: column.is_key,
            key_columns,
            is_auto_increment: column.is_auto_increment,
            is_expression: false,
            is_read_only: column.is_generated,
        })
    }

    fn load_relation(&mut self, oid: u32) -> Option<Relation> {
        const SQL_TEMPLATE: &str = "SELECT n.nspname, c.relname, a.attnum, a.attname, \
                COALESCE((SELECT true FROM pg_catalog.pg_index i \
                          WHERE i.indrelid = c.oid AND i.indisprimary AND a.attnum = ANY(i.indkey) LIMIT 1), false), \
                a.attidentity <> '' OR COALESCE(pg_catalog.pg_get_expr(d.adbin, d.adrelid) LIKE 'nextval(%', false), \
                a.attgenerated <> '' \
            FROM pg_catalog.pg_class c \
            JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
            JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid \
            LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
            WHERE c.oid = $1 AND a.attnum > 0 AND NOT a.attisdropped";
        // attidentity arrived in PostgreSQL 10, attgenerated in 12.
        let sql = crate::catalog::gate_columns(SQL_TEMPLATE, self.server_version_num());
        let param = PgParam(Value::Int(i64::from(oid)));
        // A failure here only costs the result its editability; the user's statement still runs.
        let rows = match self.client.query(sql.as_str(), &[&param]) {
            Ok(rows) => rows,
            Err(error) => {
                tracing::debug!(%error, oid, "could not describe a result's relation");
                return None;
            }
        };
        let mut relation: Option<Relation> = None;
        for row in rows {
            let cell = |i: usize| -> Value {
                let ty = row.columns()[i].type_().clone();
                row.try_get::<_, Raw<'_>>(i)
                    // The relation's attributes hold no money.
                    .map(|r| decode(&ty, r.0, 2))
                    .unwrap_or(Value::Null)
            };
            let text = |v: Value| v.to_invariant_string().unwrap_or_default();
            let flag = |v: Value| matches!(v, Value::Bool(true));
            let relation = relation.get_or_insert_with(|| Relation {
                schema: text(cell(0)),
                table: text(cell(1)),
                columns: HashMap::new(),
            });
            let Value::Int(attnum) = cell(2) else {
                continue;
            };
            relation.columns.insert(
                attnum as i16,
                RelationColumn {
                    name: text(cell(3)),
                    is_key: flag(cell(4)),
                    is_auto_increment: flag(cell(5)),
                    is_generated: flag(cell(6)),
                },
            );
        }
        relation
    }
}

impl DriverConnection for PgConnection {
    /// The catalogue reaches the cached server version through this.
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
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

    /// Hands each outcome over as it is read. Notices are handed over even when the command
    /// fails: a RAISE NOTICE before the error explains it.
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
        if self.read_only && params::defeats_read_only(sql) {
            return Err(crate::errors::read_only_refused());
        }
        self.notices.lock().clear();
        let token = self.client.cancel_token();
        let tls = self.tls.clone();
        let watch = CancelWatch::start(cancel, options.timeout_seconds, move || {
            let _ = token.cancel_query(tls.clone());
        });
        let outcome = self.run_inner(sql, parameters, options, cancel, on_result);
        let timed_out = watch.finish(cancel);
        let messages = self.notices.lock().take(crate::errors::more_messages_note);
        messages.into_iter().for_each(on_message);
        match outcome {
            Ok(()) => Ok(()),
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
        on_batch: &mut gogosql_data::RowBatchSink<'_>,
    ) -> GgsResult<()> {
        cancel.check()?;
        if self.read_only && params::defeats_read_only(sql) {
            return Err(crate::errors::read_only_refused());
        }
        self.notices.lock().clear();
        let token = self.client.cancel_token();
        let tls = self.tls.clone();
        let watch = CancelWatch::start(cancel, options.timeout_seconds, move || {
            let _ = token.cancel_query(tls.clone());
        });
        let outcome = self.stream_inner(sql, parameters, options, batch_size, cancel, on_batch);
        let timed_out = watch.finish(cancel);
        self.notices.lock().clear();
        match outcome {
            Ok(()) => Ok(()),
            Err(_) if timed_out => Err(timeout_error(options.timeout_seconds)),
            Err(_) if cancel.is_cancelled() => Err(GgsError::Cancelled),
            Err(error) => Err(error),
        }
    }

    fn server_info(&mut self) -> GgsResult<ServerInfo> {
        let (_, rows) = self.query(
            "SELECT current_setting('server_version'), current_database()",
            &[],
        )?;
        let row = rows.into_iter().next().unwrap_or_default();
        let text = |i: usize| {
            row.get(i)
                .and_then(Value::to_invariant_string)
                .unwrap_or_default()
        };
        Ok(ServerInfo::new("PostgreSQL", text(0), text(1)))
    }

    fn begin(&mut self) -> GgsResult<()> {
        self.client
            .batch_execute("BEGIN")
            .map_err(|e| map_error(&e, None))
    }

    fn commit(&mut self) -> GgsResult<()> {
        self.client
            .batch_execute("COMMIT")
            .map_err(|e| map_error(&e, None))
    }

    fn rollback(&mut self) -> GgsResult<()> {
        self.client
            .batch_execute("ROLLBACK")
            .map_err(|e| map_error(&e, None))
    }

    fn cancel_handle(&self) -> Option<CancelHandle> {
        let token = self.client.cancel_token();
        let tls = self.tls.clone();
        Some(Box::new(move || {
            if let Err(error) = token.cancel_query(tls.clone()) {
                tracing::warn!(%error, "PostgreSQL cancel request failed");
            }
        }))
    }

    fn is_alive(&mut self) -> bool {
        !self.client.is_closed() && self.client.is_valid(Duration::from_secs(5)).is_ok()
    }
}

/// "cannot insert multiple commands into a prepared statement": recognised by its SQLSTATE
/// (42601) and the absence of a position, which every real syntax error carries; the message
/// itself is translated by the server's `lc_messages`.
fn is_multiple_commands(error: &postgres::Error) -> bool {
    error
        .as_db_error()
        .is_some_and(|db| is_multiple_commands_parts(db.code().code(), db.position().is_some()))
}

/// Whether a text is a plan request (`EXPLAIN …`), which must never fall back to running a batch.
pub(crate) fn is_explain(sql: &str) -> bool {
    sql.trim_start()
        .split(|c: char| c.is_whitespace() || c == '(')
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("EXPLAIN"))
}

/// The server read the explained text as several statements.
pub(crate) fn explain_one_statement_error() -> GgsError {
    GgsError::detailed(
        gogosql_abstractions::ErrorDetail::new("Error_PgExplainOneStatement")
            .code("GGS-PG-0002")
            .technical("EXPLAIN reached the server as several statements"),
    )
}

pub(crate) fn is_multiple_commands_parts(sql_state: &str, has_position: bool) -> bool {
    sql_state == "42601" && !has_position
}

/// The server reports positions in the text it was sent; the editor needs them in the text the
/// user wrote, before `@name` became `$n`.
fn remap_position(error: GgsError, replacements: &[params::Replacement]) -> GgsError {
    match error {
        GgsError::Database {
            message,
            sql_state,
            engine_code,
            position,
        } => GgsError::Database {
            message,
            sql_state,
            engine_code,
            position: position.map(|p| params::original_offset(p, replacements)),
        },
        other => other,
    }
}

/// Maps a driver error, turning PostgreSQL's one-based *character* position into the zero-based
/// *byte* offset the editor works with.
pub fn map_error(error: &postgres::Error, sql: Option<&str>) -> GgsError {
    match error.as_db_error() {
        Some(db) if db.hint() == Some(gogosql_data::jobs::PG_CRON_NAME_TAKEN_HINT) => {
            crate::errors::pg_cron_name_taken(db.detail().unwrap_or_default(), db.message())
        }
        Some(db) => {
            let position = match db.position() {
                Some(ErrorPosition::Original(p)) if *p > 0 => {
                    let chars = (*p - 1) as usize;
                    Some(match sql {
                        Some(text) => text
                            .char_indices()
                            .nth(chars)
                            .map_or(text.len(), |(i, _)| i),
                        None => chars,
                    })
                }
                _ => None,
            };
            GgsError::Database {
                message: db.message().to_string(),
                sql_state: Some(db.code().code().to_string()),
                engine_code: Some(db.code().code().to_string()),
                position,
            }
        }
        // No server error: a closed socket or a failed I/O means the connection is gone.
        None if error.is_closed()
            || std::error::Error::source(error).is_some_and(|s| s.is::<std::io::Error>()) =>
        {
            GgsError::connection_lost(error.to_string())
        }
        None => GgsError::database(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_request_never_falls_back_to_running_a_batch() {
        assert!(is_explain("EXPLAIN (FORMAT JSON) SELECT 1"));
        assert!(is_explain("  explain select 1"));
        assert!(!is_explain("SELECT 'EXPLAIN'"));
        assert!(!is_explain("EXPLAINED"));
        let GgsError::Detailed(detail) = explain_one_statement_error() else {
            panic!("a detailed error");
        };
        assert_eq!(detail.message_key, "Error_PgExplainOneStatement");
    }

    #[test]
    fn positions_go_back_to_the_text_the_user_wrote() {
        let sql = "SELECT @long_name, oops";
        let (text, replacements) = params::rewrite_named_mapped(sql, &["@long_name".to_string()]);
        assert_ne!(text, sql);
        let at = text.find("oops").unwrap();
        let error = GgsError::Database {
            message: "x".into(),
            sql_state: None,
            engine_code: None,
            position: Some(at),
        };
        match remap_position(error, &replacements) {
            GgsError::Database { position, .. } => assert_eq!(position, sql.find("oops")),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            remap_position(GgsError::Cancelled, &replacements),
            GgsError::Cancelled
        ));
    }
}
