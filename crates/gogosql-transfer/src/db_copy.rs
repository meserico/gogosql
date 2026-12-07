//! Copy data between databases, also of different engines.
//!
//! A [`TableMap`] says where each source table goes and how each column is named and typed on the
//! target; [`plan_table`] proposes one, translating types between engines through a portable
//! family ([`TypeFamily`]). [`copy_table`] then creates/empties the target as the
//! [`TargetMode`] asks, reads the source and writes the rows in batches, committing every
//! `batch_size` rows, optionally as upserts and with constraint checks switched off.

use gogosql_abstractions::{
    ColumnDefinition, GgsError, GgsResult, MetadataNode, TableDefinition, Value,
};
use gogosql_data::Session;
use gogosql_data::admin::{Engine, ObjectAdmin};
use gogosql_sql::Dialect;

/// What happens to the target table before rows are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TargetMode {
    /// Create it (fails when it exists).
    #[default]
    Create,
    /// Add rows to the existing table.
    Append,
    /// Empty it first.
    Truncate,
    /// Drop and create it again.
    Recreate,
}

impl TargetMode {
    pub const ALL: [TargetMode; 4] = [Self::Create, Self::Append, Self::Truncate, Self::Recreate];

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Create => "Transfer_Mode_Create",
            Self::Append => "Transfer_Mode_Append",
            Self::Truncate => "Transfer_Mode_Truncate",
            Self::Recreate => "Transfer_Mode_Recreate",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMap {
    pub source: String,
    pub target: String,
    pub target_type: String,
    pub include: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableMap {
    pub source: MetadataNode,
    pub source_definition: TableDefinition,
    pub target_schema: Option<String>,
    pub target_name: String,
    pub columns: Vec<ColumnMap>,
    pub include: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyOptions {
    pub mode: TargetMode,
    pub batch_size: usize,
    /// Update rows whose key exists instead of failing on them.
    pub upsert: bool,
    pub disable_constraints: bool,
    /// Optional WHERE clause applied to the source.
    pub source_filter: String,
}

impl Default for CopyOptions {
    fn default() -> Self {
        Self {
            mode: TargetMode::Create,
            batch_size: 1000,
            upsert: false,
            disable_constraints: false,
            source_filter: String::new(),
        }
    }
}

/// A portable type family used to move a column between engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeFamily {
    SmallInt,
    Int,
    BigInt,
    Decimal(u32, u32),
    Double,
    Bool,
    Text(Option<u32>),
    Date,
    Time,
    Timestamp,
    TimestampTz,
    Binary,
    Uuid,
    Json,
}

fn args_of(type_name: &str) -> Vec<u32> {
    match (type_name.find('('), type_name.rfind(')')) {
        (Some(a), Some(b)) if b > a => type_name[a + 1..b]
            .split(',')
            .filter_map(|p| p.split_whitespace().next()?.parse().ok())
            .collect(),
        _ => Vec::new(),
    }
}

/// The family of an engine type name.
pub fn family_of(type_name: &str) -> TypeFamily {
    let lower = type_name.trim().to_ascii_lowercase();
    let base = lower.split('(').next().unwrap_or("").trim().to_string();
    let args = args_of(&lower);
    let has = |w: &str| base.contains(w);
    if base.contains("with time zone") || base == "timestamptz" || base == "datetimeoffset" {
        return TypeFamily::TimestampTz;
    }
    match base.as_str() {
        "tinyint" | "smallint" | "int2" | "smallserial" => {
            if lower.starts_with("tinyint(1)") {
                TypeFamily::Bool
            } else {
                TypeFamily::SmallInt
            }
        }
        "int" | "integer" | "int4" | "mediumint" | "serial" => TypeFamily::Int,
        "bigint" | "int8" | "bigserial" | "hugeint" | "ubigint" => TypeFamily::BigInt,
        "number" => match args.as_slice() {
            [p, 0] | [p] if *p <= 4 => TypeFamily::SmallInt,
            [p, 0] | [p] if *p <= 9 => TypeFamily::Int,
            [p, 0] | [p] if *p <= 18 => TypeFamily::BigInt,
            [p, s] => TypeFamily::Decimal(*p, *s),
            [p] => TypeFamily::Decimal(*p, 0),
            _ => TypeFamily::Decimal(38, 10),
        },
        "decimal" | "numeric" | "money" | "smallmoney" => match args.as_slice() {
            [p, s] => TypeFamily::Decimal(*p, *s),
            [p] => TypeFamily::Decimal(*p, 0),
            _ => TypeFamily::Decimal(38, 10),
        },
        "float" | "real" | "double" | "double precision" | "float4" | "float8"
        | "binary_double" | "binary_float" => TypeFamily::Double,
        "bool" | "boolean" | "bit" => TypeFamily::Bool,
        "date" => TypeFamily::Date,
        "time" | "time without time zone" => TypeFamily::Time,
        "datetime"
        | "datetime2"
        | "smalldatetime"
        | "timestamp"
        | "timestamp without time zone" => TypeFamily::Timestamp,
        "uuid" | "uniqueidentifier" => TypeFamily::Uuid,
        "json" | "jsonb" => TypeFamily::Json,
        "bytea" | "blob" | "longblob" | "mediumblob" | "tinyblob" | "varbinary" | "binary"
        | "image" | "raw" | "long raw" => TypeFamily::Binary,
        _ if has("char") || has("text") || has("string") || has("clob") || has("varchar") => {
            TypeFamily::Text(args.first().copied().filter(|n| *n > 0))
        }
        _ if has("int") => TypeFamily::BigInt,
        _ => TypeFamily::Text(None),
    }
}

/// How a family is written on an engine.
pub fn render_family(family: TypeFamily, engine: Engine) -> String {
    use Engine as E;
    use TypeFamily as F;
    match (family, engine) {
        (F::SmallInt, E::Oracle) => "NUMBER(5)".into(),
        (F::SmallInt, E::Sqlite) => "INTEGER".into(),
        (F::SmallInt, _) => "SMALLINT".into(),
        (F::Int, E::Oracle) => "NUMBER(10)".into(),
        (F::Int, E::MySql | E::SqlServer) => "INT".into(),
        (F::Int, _) => "INTEGER".into(),
        (F::BigInt, E::Oracle) => "NUMBER(19)".into(),
        (F::BigInt, E::Sqlite) => "INTEGER".into(),
        (F::BigInt, _) => "BIGINT".into(),
        (F::Decimal(p, s), E::Oracle) => format!("NUMBER({}, {s})", p.min(38)),
        (F::Decimal(..), E::Sqlite) => "NUMERIC".into(),
        (F::Decimal(p, s), E::MySql) => format!("DECIMAL({}, {})", p.min(65), s.min(30)),
        (F::Decimal(p, s), _) => format!("NUMERIC({}, {s})", p.min(38)),
        (F::Double, E::PostgreSql) => "DOUBLE PRECISION".into(),
        (F::Double, E::SqlServer) => "FLOAT".into(),
        (F::Double, E::Oracle) => "BINARY_DOUBLE".into(),
        (F::Double, E::Sqlite) => "REAL".into(),
        (F::Double, _) => "DOUBLE".into(),
        (F::Bool, E::MySql) => "TINYINT(1)".into(),
        (F::Bool, E::SqlServer) => "BIT".into(),
        (F::Bool, E::Oracle) => "NUMBER(1)".into(),
        (F::Bool, E::Sqlite) => "INTEGER".into(),
        (F::Bool, _) => "BOOLEAN".into(),
        (F::Text(n), E::PostgreSql) => n.map_or("TEXT".into(), |n| format!("VARCHAR({n})")),
        (F::Text(n), E::MySql) => match n {
            Some(n) if n <= 16_000 => format!("VARCHAR({n})"),
            _ => "LONGTEXT".into(),
        },
        (F::Text(n), E::SqlServer) => match n {
            Some(n) if n <= 4000 => format!("NVARCHAR({n})"),
            _ => "NVARCHAR(MAX)".into(),
        },
        (F::Text(n), E::Oracle) => match n {
            Some(n) if n <= 4000 => format!("VARCHAR2({n} CHAR)"),
            _ => "CLOB".into(),
        },
        (F::Text(_), E::Sqlite) => "TEXT".into(),
        (F::Text(n), E::DuckDb) => n.map_or("VARCHAR".into(), |n| format!("VARCHAR({n})")),
        (F::Text(n), E::Generic) => format!("VARCHAR({})", n.unwrap_or(4000)),
        (F::Date, E::Sqlite) => "TEXT".into(),
        (F::Date, _) => "DATE".into(),
        (F::Time, E::Oracle) => "VARCHAR2(20)".into(),
        (F::Time, E::Sqlite) => "TEXT".into(),
        (F::Time, _) => "TIME".into(),
        (F::Timestamp, E::MySql) => "DATETIME(6)".into(),
        (F::Timestamp, E::SqlServer) => "DATETIME2".into(),
        (F::Timestamp, E::Sqlite) => "TEXT".into(),
        (F::Timestamp, _) => "TIMESTAMP".into(),
        (F::TimestampTz, E::PostgreSql | E::DuckDb) => "TIMESTAMPTZ".into(),
        (F::TimestampTz, E::SqlServer) => "DATETIMEOFFSET".into(),
        (F::TimestampTz, E::Oracle) => "TIMESTAMP WITH TIME ZONE".into(),
        (F::TimestampTz, E::MySql) => "DATETIME(6)".into(),
        (F::TimestampTz, _) => "TEXT".into(),
        (F::Binary, E::PostgreSql) => "BYTEA".into(),
        (F::Binary, E::MySql) => "LONGBLOB".into(),
        (F::Binary, E::SqlServer) => "VARBINARY(MAX)".into(),
        (F::Binary, _) => "BLOB".into(),
        (F::Uuid, E::PostgreSql | E::DuckDb) => "UUID".into(),
        (F::Uuid, E::SqlServer) => "UNIQUEIDENTIFIER".into(),
        (F::Uuid, E::Oracle) => "VARCHAR2(36)".into(),
        (F::Uuid, E::MySql) => "CHAR(36)".into(),
        (F::Uuid, _) => "TEXT".into(),
        (F::Json, E::PostgreSql) => "JSONB".into(),
        (F::Json, E::MySql | E::DuckDb) => "JSON".into(),
        (F::Json, E::SqlServer) => "NVARCHAR(MAX)".into(),
        (F::Json, E::Oracle) => "CLOB".into(),
        (F::Json, _) => "TEXT".into(),
    }
}

/// The target type of a source column: unchanged on the same engine, translated otherwise.
pub fn map_type(type_name: &str, source: Engine, target: Engine) -> String {
    if source == target && source != Engine::Generic {
        type_name.to_string()
    } else {
        render_family(family_of(type_name), target)
    }
}

/// The mapping a transfer starts from: same names, translated types.
pub fn plan_table(
    node: &MetadataNode,
    definition: TableDefinition,
    source: Engine,
    target: Engine,
    target_schema: Option<String>,
) -> TableMap {
    let columns = definition
        .columns
        .iter()
        .filter(|c| c.computed_expression.is_none())
        .map(|c| ColumnMap {
            source: c.name.clone(),
            target: c.name.clone(),
            target_type: map_type(&c.type_name, source, target),
            include: true,
        })
        .collect();
    TableMap {
        source: node.clone(),
        target_name: definition.name.clone(),
        source_definition: definition,
        target_schema,
        columns,
        include: true,
    }
}

/// The definition of the target table as the mapping describes it.
pub fn target_definition(map: &TableMap) -> TableDefinition {
    let columns = map
        .columns
        .iter()
        .filter(|c| c.include)
        .map(|c| {
            let source = map
                .source_definition
                .columns
                .iter()
                .find(|s| s.name == c.source);
            let mut col = ColumnDefinition::new(c.target.clone(), c.target_type.clone());
            if let Some(s) = source {
                col.is_nullable = s.is_nullable;
                col.is_primary_key = s.is_primary_key;
                col.key_ordinal = s.key_ordinal;
                col.comment = s.comment.clone();
            }
            col
        })
        .collect();
    TableDefinition {
        triggers: Vec::new(),
        dependents: Default::default(),
        name: map.target_name.clone(),
        schema_name: map.target_schema.clone(),
        columns,
        indexes: Vec::new(),
        foreign_keys: Vec::new(),
        constraints: Vec::new(),
    }
}

/// The statements that prepare the target for the mode (shown in the preview, then run).
pub fn prepare_statements(target: &Session, map: &TableMap, mode: TargetMode) -> Vec<String> {
    let dialect = target.dialect();
    let definition = target_definition(map);
    let name = dialect.qualified_name(map.target_schema.as_deref(), &map.target_name);
    let create = || {
        dialect
            .ddl()
            .generate_create(dialect.as_ref(), &definition)
            .statements
    };
    match mode {
        TargetMode::Create => create(),
        TargetMode::Append => Vec::new(),
        TargetMode::Truncate => {
            let admin = target.provider().admin();
            let node = target_node(map, &name);
            admin
                .truncate(dialect.as_ref(), &node)
                .into_iter()
                .collect()
        }
        TargetMode::Recreate => {
            let mut v = vec![format!("DROP TABLE {name}")];
            v.extend(create());
            v
        }
    }
}

fn target_node(map: &TableMap, qualified: &str) -> MetadataNode {
    let mut node = MetadataNode::new(
        qualified.to_string(),
        map.target_name.clone(),
        gogosql_abstractions::MetadataNodeKind::Table,
    );
    node.qualified_name = Some(qualified.to_string());
    node.schema_name = map.target_schema.clone();
    node
}

fn constraint_toggle(
    engine: Engine,
    dialect: &dyn Dialect,
    table: &str,
    off: bool,
) -> Option<String> {
    let _ = dialect;
    Some(match (engine, off) {
        (Engine::PostgreSql, true) => "SET session_replication_role = replica".into(),
        (Engine::PostgreSql, false) => "SET session_replication_role = DEFAULT".into(),
        (Engine::MySql, true) => "SET FOREIGN_KEY_CHECKS = 0".into(),
        (Engine::MySql, false) => "SET FOREIGN_KEY_CHECKS = 1".into(),
        (Engine::SqlServer, true) => format!("ALTER TABLE {table} NOCHECK CONSTRAINT ALL"),
        (Engine::SqlServer, false) => {
            format!("ALTER TABLE {table} WITH CHECK CHECK CONSTRAINT ALL")
        }
        (Engine::Sqlite, true) => "PRAGMA foreign_keys = OFF".into(),
        (Engine::Sqlite, false) => "PRAGMA foreign_keys = ON".into(),
        _ => return None,
    })
}

/// Copies one table. `progress` gets the rows written so far; `cancelled` is polled between
/// batches. Returns the number of rows written.
pub fn copy_table(
    source: &Session,
    target: &Session,
    map: &TableMap,
    options: &CopyOptions,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> GgsResult<u64> {
    if target.descriptor().is_read_only {
        return Err(GgsError::other("The target connection is read-only."));
    }
    let columns: Vec<&ColumnMap> = map.columns.iter().filter(|c| c.include).collect();
    if columns.is_empty() {
        return Ok(0);
    }
    let sd = source.dialect();
    let td = target.dialect();
    let target_engine = Engine::of(&target.provider().id());
    let target_name = td.qualified_name(map.target_schema.as_deref(), &map.target_name);

    for sql in prepare_statements(target, map, options.mode) {
        target.with_connection(|c| c.execute(&sql, &[]))?;
    }

    let source_name = sd.qualified_name(
        map.source_definition.schema_name.as_deref(),
        &map.source_definition.name,
    );
    let mut select = format!(
        "SELECT {} FROM {source_name}",
        columns
            .iter()
            .map(|c| sd.quote_identifier(&c.source))
            .collect::<Vec<_>>()
            .join(", ")
    );
    if !options.source_filter.trim().is_empty() {
        select.push_str(" WHERE ");
        select.push_str(options.source_filter.trim());
    }
    let target_cols: Vec<String> = columns
        .iter()
        .map(|c| td.quote_identifier(&c.target))
        .collect();
    let col_list = target_cols.join(", ");
    let admin = target.provider().admin();
    let upsert_def = target_definition(map);
    let multi_row = !matches!(target_engine, Engine::Oracle) && !options.upsert;
    let chunk = if target_engine == Engine::SqlServer {
        900
    } else {
        200
    };
    let batch = options.batch_size.max(1);
    let mut written = 0u64;

    let toggle_off = if options.disable_constraints {
        constraint_toggle(target_engine, td.as_ref(), &target_name, true)
    } else {
        None
    };
    let toggle_on = if options.disable_constraints {
        constraint_toggle(target_engine, td.as_ref(), &target_name, false)
    } else {
        None
    };

    // One block of rows, in its own transaction on the target.
    let write_block = |block: &[Vec<Value>]| -> GgsResult<()> {
        target.with_connection(|c| {
            c.begin()?;
            let step = (|| -> GgsResult<()> {
                if multi_row {
                    for part in block.chunks(chunk) {
                        let values = part
                            .iter()
                            .map(|r| format!("({})", literal_row(td.as_ref(), r)))
                            .collect::<Vec<_>>()
                            .join(",\n");
                        c.execute(
                            &format!("INSERT INTO {target_name} ({col_list}) VALUES\n{values}"),
                            &[],
                        )?;
                    }
                } else {
                    for r in block {
                        let sql =
                            if options.upsert {
                                let values: Vec<String> =
                                    r.iter().map(|v| td.format_literal(v)).collect();
                                admin.upsert(td.as_ref(), &upsert_def, &values).ok_or_else(
                                    || GgsError::other("Upsert needs a primary key on the target."),
                                )?
                            } else {
                                format!(
                                    "INSERT INTO {target_name} ({col_list}) VALUES ({})",
                                    literal_row(td.as_ref(), r)
                                )
                            };
                        c.execute(&sql, &[])?;
                    }
                }
                Ok(())
            })();
            match step {
                Ok(()) => c.commit(),
                Err(e) => {
                    let _ = c.rollback();
                    Err(e)
                }
            }
        })
    };

    if let Some(sql) = &toggle_off {
        target.with_connection(|c| c.execute(sql, &[]))?;
    }
    // The source is read on a private connection, a batch at a time, so a large table is never
    // held in memory whole and the target (possibly the same session) stays free for the writes.
    let token = gogosql_abstractions::CancellationToken::none();
    let outcome = (|| -> GgsResult<()> {
        let mut reader = source.open_private_connection(&token)?;
        reader.stream_rows(
            &select,
            &[],
            &gogosql_data::CommandOptions::default(),
            batch,
            &token,
            &mut |_, rows| {
                if rows.is_empty() {
                    return Ok(());
                }
                if cancelled() {
                    return Err(GgsError::Cancelled);
                }
                write_block(&rows)?;
                written += rows.len() as u64;
                progress(written);
                Ok(())
            },
        )
    })();
    if let Some(sql) = &toggle_on {
        let _ = target.with_connection(|c| c.execute(sql, &[]));
    }
    outcome?;
    Ok(written)
}

/// An upsert into an already quoted table: `columns` and `keys` are bare names, `values` the
/// formatted values or parameter references, one per column.
pub fn upsert_sql(
    engine: Engine,
    d: &dyn Dialect,
    table: &str,
    columns: &[String],
    keys: &[String],
    values: &[String],
) -> Option<String> {
    if keys.is_empty()
        || columns.len() != values.len()
        || !keys
            .iter()
            .all(|k| columns.iter().any(|c| c.eq_ignore_ascii_case(k)))
    {
        return None;
    }
    let is_key = |c: &String| keys.iter().any(|k| k.eq_ignore_ascii_case(c));
    let q: Vec<String> = columns.iter().map(|c| d.quote_identifier(c)).collect();
    let non_key: Vec<&String> = columns
        .iter()
        .zip(&q)
        .filter(|(c, _)| !is_key(c))
        .map(|(_, q)| q)
        .collect();
    let key_q: Vec<String> = keys.iter().map(|k| d.quote_identifier(k)).collect();
    let col_list = q.join(", ");
    let val_list = values.join(", ");
    Some(match engine {
        Engine::PostgreSql | Engine::Sqlite | Engine::DuckDb => {
            let action = if non_key.is_empty() {
                "DO NOTHING".to_string()
            } else {
                format!(
                    "DO UPDATE SET {}",
                    non_key
                        .iter()
                        .map(|c| format!("{c} = EXCLUDED.{c}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            format!(
                "INSERT INTO {table} ({col_list}) VALUES ({val_list}) ON CONFLICT ({}) {action}",
                key_q.join(", ")
            )
        }
        Engine::MySql => {
            let set = if non_key.is_empty() {
                format!("{0} = {0}", key_q[0])
            } else {
                non_key
                    .iter()
                    .map(|c| format!("{c} = VALUES({c})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            format!(
                "INSERT INTO {table} ({col_list}) VALUES ({val_list}) ON DUPLICATE KEY UPDATE {set}"
            )
        }
        Engine::SqlServer | Engine::Oracle | Engine::Generic => {
            let oracle = engine == Engine::Oracle;
            let source = if oracle {
                format!(
                    "SELECT {} FROM dual",
                    values
                        .iter()
                        .zip(&q)
                        .map(|(v, c)| format!("{v} AS {c}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            } else {
                format!("VALUES ({val_list})")
            };
            let alias = if oracle {
                "s".to_string()
            } else {
                format!("s ({col_list})")
            };
            let on = key_q
                .iter()
                .map(|k| format!("t.{k} = s.{k}"))
                .collect::<Vec<_>>()
                .join(" AND ");
            let update = if non_key.is_empty() {
                String::new()
            } else {
                format!(
                    " WHEN MATCHED THEN UPDATE SET {}",
                    non_key
                        .iter()
                        .map(|c| format!("t.{c} = s.{c}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            let as_kw = if oracle { "" } else { "AS " };
            let end = if engine == Engine::SqlServer { ";" } else { "" };
            format!(
                "MERGE INTO {table} {as_kw}t USING ({source}) {as_kw}{alias} ON ({on}){update} WHEN NOT MATCHED THEN INSERT ({col_list}) VALUES ({}){end}",
                q.iter()
                    .map(|c| format!("s.{c}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    })
}

fn literal_row(dialect: &dyn Dialect, row: &[Value]) -> String {
    row.iter()
        .map(|v| dialect.format_literal(v))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Upsert statements for rows read from a file into a table with a primary key (import "update
/// if exists"). `None` when the table has no key or the engine no upsert.
pub fn upsert_statements(
    admin: &dyn ObjectAdmin,
    dialect: &dyn Dialect,
    table: &TableDefinition,
    rows: &[Vec<Value>],
) -> Option<Vec<String>> {
    rows.iter()
        .map(|r| {
            let values: Vec<String> = r.iter().map(|v| dialect.format_literal(v)).collect();
            admin.upsert(dialect, table, &values)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_cross_engines() {
        assert_eq!(
            map_type("nvarchar(50)", Engine::SqlServer, Engine::PostgreSql),
            "VARCHAR(50)"
        );
        assert_eq!(
            map_type("int4", Engine::PostgreSql, Engine::Oracle),
            "NUMBER(10)"
        );
        assert_eq!(
            map_type("tinyint(1)", Engine::MySql, Engine::SqlServer),
            "BIT"
        );
        assert_eq!(
            map_type("NUMBER(12,2)", Engine::Oracle, Engine::MySql),
            "DECIMAL(12, 2)"
        );
        assert_eq!(
            map_type(
                "timestamp with time zone",
                Engine::PostgreSql,
                Engine::SqlServer
            ),
            "DATETIMEOFFSET"
        );
        assert_eq!(
            map_type("text", Engine::PostgreSql, Engine::PostgreSql),
            "text"
        );
    }
}
