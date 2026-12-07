//! Test doubles: a SQLite-flavoured dialect, a driver connection over rusqlite and a transfer
//! endpoint opening it, so the pipeline runs against a real engine without the provider crates.

#![allow(dead_code)]

use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, GgsError, GgsResult, InferredColumnType, MetadataNode,
    ProviderId, ScriptKind, ServerInfo, SplitterOptions, TableDefinition, Value, ValueKind,
};
use gogosql_data::{CommandOptions, DriverColumn, DriverConnection, DriverResult, Parameter};
use gogosql_sql::{AnsiDdlGenerator, DdlGenerator, Dialect};
use gogosql_transfer::TransferEndpoint;
use rusqlite::types::{Value as SqlValue, ValueRef};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

pub struct TestDialect;

impl Dialect for TestDialect {
    fn provider_id(&self) -> ProviderId {
        ProviderId::new("sqlite")
    }
    fn splitter_options(&self) -> &SplitterOptions {
        static OPTIONS: OnceLock<SplitterOptions> = OnceLock::new();
        OPTIONS.get_or_init(SplitterOptions::ansi)
    }
    fn keywords(&self) -> &[&'static str] {
        &["SELECT", "FROM", "WHERE"]
    }
    fn column_type_name(&self, kind: InferredColumnType) -> String {
        match kind {
            InferredColumnType::WholeNumber | InferredColumnType::Boolean => "INTEGER",
            InferredColumnType::FractionalNumber => "REAL",
            _ => "TEXT",
        }
        .to_string()
    }
    fn ddl(&self) -> &dyn DdlGenerator {
        static DDL: OnceLock<AnsiDdlGenerator> = OnceLock::new();
        DDL.get_or_init(AnsiDdlGenerator::default)
    }
}

pub struct SqliteConnection(rusqlite::Connection);

fn to_sql(value: &Value) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Integer(i64::from(*b)),
        Value::Int(i) => SqlValue::Integer(*i),
        Value::UInt(u) => SqlValue::Integer(*u as i64),
        Value::Float(f) => SqlValue::Real(*f),
        Value::Bytes(b) => SqlValue::Blob(b.clone()),
        other => SqlValue::Text(gogosql_transfer::text::format_value(other)),
    }
}

fn kind_of(declared: &str) -> ValueKind {
    let upper = declared.to_ascii_uppercase();
    if upper.contains("INT") {
        ValueKind::Int
    } else if upper.contains("REAL") || upper.contains("FLOA") || upper.contains("DOUB") {
        ValueKind::Float
    } else if upper.contains("DEC") || upper.contains("NUM") {
        ValueKind::Decimal
    } else if upper.contains("BLOB") {
        ValueKind::Bytes
    } else {
        ValueKind::Text
    }
}

fn sql_error(e: rusqlite::Error) -> GgsError {
    GgsError::other(e.to_string())
}

impl DriverConnection for SqliteConnection {
    fn run(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
        cancel.check()?;
        let mut statement = self.0.prepare(sql).map_err(sql_error)?;
        for (name, value) in params {
            let index = statement
                .parameter_index(name)
                .map_err(sql_error)?
                .ok_or_else(|| GgsError::other(format!("no parameter {name}")))?;
            statement
                .raw_bind_parameter(index, to_sql(value))
                .map_err(sql_error)?;
        }
        if statement.column_count() == 0 {
            let affected = statement.raw_execute().map_err(sql_error)?;
            return Ok((vec![DriverResult::Affected(affected as i64)], Vec::new()));
        }
        let columns: Vec<DriverColumn> = statement
            .columns()
            .map(|c| {
                let declared = c.decl_type().unwrap_or_default().to_string();
                DriverColumn::new(c.name(), declared.clone(), kind_of(&declared))
            })
            .collect();
        let width = columns.len();
        let mut rows = Vec::new();
        let mut truncated = false;
        let mut cursor = statement.raw_query();
        while let Some(row) = cursor.next().map_err(sql_error)? {
            if options.max_rows > 0 && rows.len() >= options.max_rows {
                truncated = true;
                break;
            }
            let mut values = Vec::with_capacity(width);
            for i in 0..width {
                values.push(match row.get_ref(i).map_err(sql_error)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(i) => Value::Int(i),
                    ValueRef::Real(f) => Value::Float(f),
                    ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into_owned()),
                    ValueRef::Blob(b) => Value::Bytes(b.to_vec()),
                });
            }
            rows.push(values);
        }
        Ok((
            vec![DriverResult::Rows {
                columns,
                rows,
                truncated,
                describes_source: false,
            }],
            Vec::new(),
        ))
    }

    fn server_info(&mut self) -> GgsResult<ServerInfo> {
        Ok(ServerInfo::new("SQLite", "3", "main"))
    }
    fn begin(&mut self) -> GgsResult<()> {
        self.0.execute_batch("BEGIN").map_err(sql_error)
    }
    fn commit(&mut self) -> GgsResult<()> {
        self.0.execute_batch("COMMIT").map_err(sql_error)
    }
    fn rollback(&mut self) -> GgsResult<()> {
        self.0.execute_batch("ROLLBACK").map_err(sql_error)
    }
}

/// A database file in the temp folder, removed when dropped, and the endpoint that opens it.
pub struct TestDatabase {
    pub path: PathBuf,
    pub descriptor: ConnectionDescriptor,
}

impl TestDatabase {
    pub fn new() -> Self {
        Self::with_read_only(false)
    }

    pub fn with_read_only(read_only: bool) -> Self {
        let path = std::env::temp_dir().join(format!(
            "gogosql-transfer-{}.db",
            uuid::Uuid::new_v4().simple()
        ));
        let descriptor = ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "test".into(),
            provider_id: ProviderId::new("sqlite"),
            parameters: BTreeMap::new(),
            environment: Default::default(),
            is_read_only: read_only,
        };
        Self { path, descriptor }
    }

    pub fn execute(&self, sql: &str) {
        rusqlite::Connection::open(&self.path)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    pub fn query(&self, sql: &str) -> Vec<Vec<Option<String>>> {
        let connection = rusqlite::Connection::open(&self.path).unwrap();
        let mut statement = connection.prepare(sql).unwrap();
        let width = statement.column_count();
        let mut rows = statement.raw_query();
        let mut out = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            out.push(
                (0..width)
                    .map(|i| match row.get_ref(i).unwrap() {
                        ValueRef::Null => None,
                        ValueRef::Integer(v) => Some(v.to_string()),
                        ValueRef::Real(v) => Some(v.to_string()),
                        ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
                        ValueRef::Blob(_) => Some("<blob>".into()),
                    })
                    .collect(),
            );
        }
        out
    }

    pub fn file(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl TransferEndpoint for TestDatabase {
    fn descriptor(&self) -> &ConnectionDescriptor {
        &self.descriptor
    }
    fn dialect(&self) -> Arc<dyn Dialect> {
        Arc::new(TestDialect)
    }
    fn open_connection(&self, _cancel: &CancellationToken) -> GgsResult<Box<dyn DriverConnection>> {
        Ok(Box::new(SqliteConnection(
            rusqlite::Connection::open(&self.path).map_err(sql_error)?,
        )))
    }
    fn table_definition(
        &self,
        _conn: &mut dyn DriverConnection,
        _node: &MetadataNode,
    ) -> GgsResult<Option<TableDefinition>> {
        // The script then takes the engine's own CREATE statement, as for an engine without a
        // table designer.
        Ok(None)
    }
    fn can_script(&self, _node: &MetadataNode, kind: ScriptKind) -> bool {
        matches!(kind, ScriptKind::Create | ScriptKind::Drop)
    }
    fn script(
        &self,
        conn: &mut dyn DriverConnection,
        node: &MetadataNode,
        kind: ScriptKind,
    ) -> GgsResult<Option<String>> {
        match kind {
            ScriptKind::Create => {
                let (_, rows) = conn.query(
                    "SELECT sql FROM sqlite_master WHERE name = @name",
                    &[("@name".into(), Value::Text(node.name.clone()))],
                )?;
                Ok(rows
                    .into_iter()
                    .next()
                    .and_then(|r| match r.into_iter().next() {
                        Some(Value::Text(t)) => Some(t),
                        _ => None,
                    }))
            }
            ScriptKind::Drop => {
                let kind = if node.kind == gogosql_abstractions::MetadataNodeKind::View {
                    "VIEW"
                } else {
                    "TABLE"
                };
                Ok(Some(format!("DROP {kind} IF EXISTS \"{}\";", node.name)))
            }
            _ => Ok(None),
        }
    }
}
