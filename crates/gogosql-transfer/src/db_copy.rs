//! Copy data between databases, also of different engines.
//!
//! A [`TableMap`] says where each source table goes and how each column is named and typed on the
//! target; [`plan_table`] proposes one, translating types between engines through a portable
//! family ([`TypeFamily`]). [`copy_table`] then creates/empties the target as the
//! [`TargetMode`] asks, reads the source and writes the rows in batches, committing every
//! `batch_size` rows, optionally as upserts and with constraint checks switched off.

use gogosql_abstractions::{
    CancellationToken, ColumnDefinition, GgsError, GgsResult, MetadataNode, TableDefinition, Value,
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
    // The whole name is looked at: `timestamp(6) with time zone` has its precision before the
    // zone, so `base` stops at `timestamp`. A time of day with a zone stays a time.
    let zoned = lower.contains("with time zone") || lower.contains("with local time zone");
    if zoned || base == "timestamptz" || base == "datetimeoffset" || base == "timetz" {
        return if base.starts_with("time") && !base.starts_with("timestamp") {
            TypeFamily::Time
        } else {
            TypeFamily::TimestampTz
        };
    }
    // An unsigned 64-bit value does not fit a signed BIGINT; an unsigned INT fits one.
    if lower.contains("unsigned") {
        match base.split_whitespace().next().unwrap_or_default() {
            "bigint" => return TypeFamily::Decimal(20, 0),
            "int" | "integer" | "mediumint" => return TypeFamily::BigInt,
            "smallint" | "tinyint" if !lower.starts_with("tinyint(1)") => {
                return TypeFamily::Int;
            }
            _ => {}
        }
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
        // A MySQL `BIT(n)` wider than one bit is a bit field, not a flag.
        "bit" if args.first().is_some_and(|n| *n > 1) => TypeFamily::Binary,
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
        // The scale never exceeds the precision once the precision is clamped to the engine's.
        (F::Decimal(p, s), E::Oracle) => {
            let p = p.clamp(1, 38);
            format!("NUMBER({p}, {})", s.min(p))
        }
        (F::Decimal(..), E::Sqlite) => "NUMERIC".into(),
        (F::Decimal(p, s), E::MySql) => {
            let p = p.clamp(1, 65);
            format!("DECIMAL({p}, {})", s.min(30).min(p))
        }
        (F::Decimal(p, s), _) => {
            let p = p.clamp(1, 38);
            format!("NUMERIC({p}, {})", s.min(p))
        }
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
        // A MySQL row holds at most 65 535 bytes, four per character in utf8mb4: a few wide
        // VARCHARs already go over it, while TEXT columns are stored off the row.
        (F::Text(n), E::MySql) => match n {
            Some(n) if n <= 1024 => format!("VARCHAR({n})"),
            Some(n) if n <= 16_383 => "TEXT".into(),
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

/// The statements that switch constraint checks off for a copy and back to what they were.
struct ConstraintToggle {
    off: String,
    restore: String,
}

/// The query that reads the session's current check setting, where the setting is per session.
fn constraint_state_query(engine: Engine) -> Option<&'static str> {
    match engine {
        Engine::PostgreSql => Some("SHOW session_replication_role"),
        Engine::MySql => Some("SELECT @@FOREIGN_KEY_CHECKS"),
        Engine::Sqlite => Some("PRAGMA foreign_keys"),
        _ => None,
    }
}

/// The toggle for `engine`, restoring `previous` (the answer of [`constraint_state_query`]) rather
/// than forcing the checks on: a session that had them off keeps them off. `None` when the engine
/// has no such switch.
fn constraint_toggle(
    engine: Engine,
    table: &str,
    previous: Option<&str>,
) -> Option<ConstraintToggle> {
    let previous = previous.map(str::trim).unwrap_or_default();
    let (off, restore) = match engine {
        Engine::PostgreSql => (
            "SET session_replication_role = replica".to_string(),
            match previous.to_ascii_lowercase().as_str() {
                "replica" => "SET session_replication_role = replica",
                "local" => "SET session_replication_role = local",
                _ => "SET session_replication_role = DEFAULT",
            }
            .to_string(),
        ),
        Engine::MySql => (
            "SET FOREIGN_KEY_CHECKS = 0".to_string(),
            format!("SET FOREIGN_KEY_CHECKS = {}", u8::from(previous != "0")),
        ),
        Engine::Sqlite => (
            "PRAGMA foreign_keys = OFF".to_string(),
            format!(
                "PRAGMA foreign_keys = {}",
                if previous == "1" { "ON" } else { "OFF" }
            ),
        ),
        Engine::SqlServer => (
            format!("ALTER TABLE {table} NOCHECK CONSTRAINT ALL"),
            format!("ALTER TABLE {table} WITH CHECK CHECK CONSTRAINT ALL"),
        ),
        _ => return None,
    };
    Some(ConstraintToggle { off, restore })
}

/// Copies one table. `progress` gets the rows written so far; `cancel` stops the source query
/// itself as well as the writes between batches. Returns the number of rows written.
pub fn copy_table(
    source: &Session,
    target: &Session,
    map: &TableMap,
    options: &CopyOptions,
    cancel: &CancellationToken,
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

    let toggle = if options.disable_constraints {
        let previous = match constraint_state_query(target_engine) {
            Some(sql) => target
                .with_connection(|c| c.query_strings(sql, &[]))?
                .into_iter()
                .next(),
            None => None,
        };
        constraint_toggle(target_engine, &target_name, previous.as_deref())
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

    // Explicit values for an identity column, which the engine may refuse without being asked.
    let identity = match admin.identity_insert(td.as_ref(), &target_name) {
        Some(identity) => {
            let identity_columns =
                target.with_connection(|c| c.query_strings(&identity.probe, &[]))?;
            columns
                .iter()
                .any(|c| {
                    identity_columns
                        .iter()
                        .any(|i| i.eq_ignore_ascii_case(&c.target))
                })
                .then_some(identity)
        }
        None => None,
    };
    if let Some(toggle) = &toggle {
        target.with_connection(|c| c.execute(&toggle.off, &[]))?;
    }
    if let Some(identity) = &identity
        && let Err(e) = target.with_connection(|c| c.execute(&identity.on, &[]))
    {
        if let Some(toggle) = &toggle {
            let _ = target.with_connection(|c| c.execute(&toggle.restore, &[]));
        }
        return Err(e);
    }
    // The source is read on a private connection, a batch at a time, so a large table is never
    // held in memory whole and the target (possibly the same session) stays free for the writes.
    let outcome = (|| -> GgsResult<()> {
        let mut reader = source.open_private_connection(cancel)?;
        reader.stream_rows(
            &select,
            &[],
            &gogosql_data::CommandOptions::default(),
            batch,
            cancel,
            &mut |_, rows| {
                cancel.check()?;
                if rows.is_empty() {
                    return Ok(());
                }
                write_block(&rows)?;
                written += rows.len() as u64;
                progress(written);
                Ok(())
            },
        )
    })();
    if let Some(identity) = &identity
        && let Err(e) = target.with_connection(|c| c.execute(&identity.off, &[]))
    {
        tracing::warn!(target: "gogosql_transfer", "Switching IDENTITY_INSERT off failed: {e}");
    }
    // Restored whatever happened. When the copy failed its own error is the one reported; when
    // it succeeded a failed restore is an error too: on SQL Server it means the copied rows break
    // a constraint, which would otherwise stay switched off (NOCHECK) for good.
    let restored = match &toggle {
        Some(toggle) => target.with_connection(|c| c.execute(&toggle.restore, &[])),
        None => Ok(0),
    };
    outcome?;
    restored.map_err(|e| {
        GgsError::other(format!(
            "The rows were copied, but switching the constraint checks of {target_name} back on failed: {e}"
        ))
    })?;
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
    fn constraint_checks_return_to_the_previous_state() {
        let restore = |e, p| constraint_toggle(e, "t", p).map(|t| t.restore);
        assert_eq!(
            restore(Engine::Sqlite, Some("0")).as_deref(),
            Some("PRAGMA foreign_keys = OFF")
        );
        assert_eq!(
            restore(Engine::Sqlite, Some("1")).as_deref(),
            Some("PRAGMA foreign_keys = ON")
        );
        assert_eq!(
            restore(Engine::MySql, Some("0")).as_deref(),
            Some("SET FOREIGN_KEY_CHECKS = 0")
        );
        assert_eq!(
            restore(Engine::MySql, None).as_deref(),
            Some("SET FOREIGN_KEY_CHECKS = 1")
        );
        assert_eq!(
            restore(Engine::PostgreSql, Some("origin")).as_deref(),
            Some("SET session_replication_role = DEFAULT")
        );
        assert!(restore(Engine::Generic, None).is_none());
    }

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
            map_type(
                "TIMESTAMP(6) WITH TIME ZONE",
                Engine::Oracle,
                Engine::PostgreSql
            ),
            "TIMESTAMPTZ"
        );
        assert_eq!(
            map_type(
                "timestamp(6) with local time zone",
                Engine::Oracle,
                Engine::SqlServer
            ),
            "DATETIMEOFFSET"
        );
        assert_eq!(
            map_type("time with time zone", Engine::PostgreSql, Engine::MySql),
            "TIME"
        );
        assert_eq!(
            map_type("bit(8)", Engine::MySql, Engine::PostgreSql),
            "BYTEA"
        );
        assert_eq!(
            map_type("bit", Engine::SqlServer, Engine::PostgreSql),
            "BOOLEAN"
        );
        assert_eq!(
            map_type("bigint unsigned", Engine::MySql, Engine::PostgreSql),
            "NUMERIC(20, 0)"
        );
        assert_eq!(
            map_type("int unsigned", Engine::MySql, Engine::PostgreSql),
            "BIGINT"
        );
        assert_eq!(
            render_family(TypeFamily::Decimal(60, 45), Engine::SqlServer),
            "NUMERIC(38, 38)"
        );
        assert_eq!(
            render_family(TypeFamily::Text(Some(16_000)), Engine::MySql),
            "TEXT"
        );
        assert_eq!(
            render_family(TypeFamily::Text(Some(255)), Engine::MySql),
            "VARCHAR(255)"
        );
        assert_eq!(
            map_type("text", Engine::PostgreSql, Engine::PostgreSql),
            "text"
        );
    }
}
