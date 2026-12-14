//! Copy data between databases, also of different engines.
//!
//! A [`TableMap`] says where each source table goes and how each column is named and typed on the
//! target; [`plan_table`] proposes one, translating types between engines through a portable
//! family ([`TypeFamily`]). [`copy_table`] then creates/empties the target as the
//! [`TargetMode`] asks, reads the source and writes the rows in batches, committing every
//! `batch_size` rows, optionally as upserts and with constraint checks switched off.

use crate::errors::TransferError;
use gogosql_abstractions::{
    CancellationToken, ColumnDefinition, GgsError, GgsResult, MetadataNode, TableDefinition, Value,
};
use gogosql_data::admin::Engine;
use gogosql_data::{DriverConnection, Session, SideConnection};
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

/// The numeric arguments of a type name, kept in their positions. An argument that is not a
/// number (Oracle's `*` in `NUMBER(*, 0)`, "the largest precision") stands for 38, the widest
/// precision every engine's exact decimal accepts: dropping it shifted the scale into the
/// precision slot, so `NUMBER(*, 0)` read as a one-digit number. A negative scale (Oracle's
/// `NUMBER(10, -2)`, rounded to hundreds) holds whole numbers with that many more digits, so it
/// is read as precision `p + |s|` and scale 0: dropping it made the type look narrower than its
/// values. A word that is no number at all (`VARCHAR(MAX)`) gives no arguments.
fn args_of(type_name: &str) -> Vec<u32> {
    let (Some(a), Some(b)) = (type_name.find('('), type_name.rfind(')')) else {
        return Vec::new();
    };
    if b <= a {
        return Vec::new();
    }
    let mut args: Vec<i64> = Vec::new();
    for part in type_name[a + 1..b].split(',') {
        let Some(word) = part.split_whitespace().next() else {
            continue;
        };
        match word {
            "*" => args.push(38),
            _ => match word.parse::<i64>() {
                Ok(n) => args.push(n),
                Err(_) => return Vec::new(),
            },
        }
    }
    if let [p, s] = args.as_mut_slice()
        && *s < 0
    {
        *p += -*s;
        *s = 0;
    }
    args.into_iter()
        .map(|n| u32::try_from(n).unwrap_or(0))
        .collect()
}

/// The family of a type name read without knowing its engine (generated data, generic sources).
/// A copy knows where the column comes from and goes through [`family_of_engine`].
pub fn family_of(type_name: &str) -> TypeFamily {
    family_of_engine(type_name, Engine::Generic)
}

/// The family of a type name as `source` means it. The same name stands for different things on
/// different engines: an Oracle `DATE` holds a time of day to the second, so it is a timestamp
/// (mapping it to a date-only type dropped the time without an error); a SQL Server `timestamp`
/// is a `rowversion`, eight bytes of binary, not a point in time.
pub fn family_of_engine(type_name: &str, source: Engine) -> TypeFamily {
    let lower = type_name.trim().to_ascii_lowercase();
    let base = lower.split('(').next().unwrap_or("").trim().to_string();
    let args = args_of(&lower);
    // The words of the name: a type is told by whole words, never by a piece of one
    // (`interval` and `point` hold "int" without being numbers).
    let has = |w: &str| {
        base.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|token| token == w)
    };
    match (source, base.as_str()) {
        (Engine::Oracle, "date") => return TypeFamily::Timestamp,
        // A MySQL `BIT(n)` wider than one bit is a bit field its driver reads as an unsigned
        // number: kept as that number (64 bits do not fit a signed BIGINT).
        (Engine::MySql, "bit") if args.first().is_some_and(|n| *n > 1) => {
            return if args[0] >= 64 {
                TypeFamily::Decimal(20, 0)
            } else {
                TypeFamily::BigInt
            };
        }
        (Engine::SqlServer, "timestamp" | "rowversion") => return TypeFamily::Binary,
        _ => {}
    }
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
        "bigint" | "int8" | "bigserial" => TypeFamily::BigInt,
        // Past the signed 64-bit range: only a decimal column holds every value.
        "hugeint" => TypeFamily::Decimal(38, 0),
        "ubigint" => TypeFamily::Decimal(20, 0),
        "number" => match args.as_slice() {
            [p, 0] | [p] if *p <= 4 => TypeFamily::SmallInt,
            [p, 0] | [p] if *p <= 9 => TypeFamily::Int,
            [p, 0] | [p] if *p <= 18 => TypeFamily::BigInt,
            [p, s] => TypeFamily::Decimal(*p, *s),
            [p] => TypeFamily::Decimal(*p, 0),
            _ => TypeFamily::Decimal(38, 10),
        },
        // SQL Server's money types are fixed-point with four decimals: exact, not 38,10.
        "money" => TypeFamily::Decimal(19, 4),
        "smallmoney" => TypeFamily::Decimal(10, 4),
        "decimal" | "numeric" => match args.as_slice() {
            [p, s] => TypeFamily::Decimal(*p, *s),
            [p] => TypeFamily::Decimal(*p, 0),
            _ => TypeFamily::Decimal(38, 10),
        },
        "float" | "real" | "double" | "double precision" | "float4" | "float8"
        | "binary_double" | "binary_float" => TypeFamily::Double,
        // A `BIT(n)` wider than one bit is a bit string, not a flag.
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
        | "image" | "raw" | "long raw" | "rowversion" => TypeFamily::Binary,
        _ if TEXT_WORDS.iter().any(|w| has(w)) => {
            TypeFamily::Text(args.first().copied().filter(|n| *n > 0))
        }
        _ if WHOLE_NUMBER_WORDS.iter().any(|w| has(w)) => TypeFamily::BigInt,
        _ => TypeFamily::Text(None),
    }
}

/// The words naming a character type, across the engines.
const TEXT_WORDS: &[&str] = &[
    "char",
    "nchar",
    "character",
    "varchar",
    "nvarchar",
    "varchar2",
    "nvarchar2",
    "bpchar",
    "text",
    "ntext",
    "tinytext",
    "mediumtext",
    "longtext",
    "citext",
    "string",
    "clob",
    "nclob",
];

/// The words naming a whole-number type not matched by name above (unsigned and engine-specific
/// spellings), all held by a BIGINT.
const WHOLE_NUMBER_WORDS: &[&str] = &[
    "int1",
    "int3",
    "int16",
    "int32",
    "int64",
    "utinyint",
    "usmallint",
    "uinteger",
    "byteint",
    "integer",
    "int",
    "tinyint",
    "smallint",
    "mediumint",
];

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
        // MySQL keeps no fraction of a second unless asked for one.
        (F::Time, E::MySql) => "TIME(6)".into(),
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
        render_family(family_of_engine(type_name, source), target)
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
        // Computed and generated columns carry no data of their own, nor does a rowversion
        // copied into SQL Server.
        .filter(|c| !crate::insertable::is_derived_between(c, source, target))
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
        storage: Default::default(),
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
            let engine = Engine::of(&target.provider().id());
            let mut v = vec![drop_table_if_exists(engine, &name)];
            v.extend(create());
            v
        }
    }
}

/// Where a database copy writes: the target session (its dialect, engine and descriptor) and the
/// connection the writes go through, a private one of the same descriptor
/// ([`Session::open_side_connection`]). The copy's transactions, constraint switches and
/// IDENTITY_INSERT therefore never touch the user's connection or a transaction pending on
/// it; the private connection closes when the target is dropped. Open one per copy run and
/// pass it to every [`copy_table`] and [`run_prepare_statements`] of that run.
pub struct CopyTarget<'a> {
    session: &'a Session,
    conn: SideConnection<'a>,
}

impl<'a> CopyTarget<'a> {
    /// Opens the copy's connection to `session`'s database. A read-only connection is refused,
    /// and so is a database living in the session's connection only while the user has a
    /// transaction open there (GGS-SES-0009).
    pub fn open(session: &'a Session, cancel: &CancellationToken) -> GgsResult<Self> {
        if session.descriptor().is_read_only {
            return Err(crate::service::read_only_refusal("A database copy"));
        }
        Ok(Self {
            session,
            conn: session.open_side_connection(cancel)?,
        })
    }

    /// The target session.
    pub fn session(&self) -> &'a Session {
        self.session
    }

    /// Runs `work` on the copy's connection (scripts that belong to the same copy run).
    pub fn run<R>(
        &self,
        cancel: &CancellationToken,
        work: impl FnOnce(&mut dyn DriverConnection) -> GgsResult<R>,
    ) -> GgsResult<R> {
        self.conn.run(cancel, work)
    }
}

/// Runs [`prepare_statements`] on the target. The generic (ODBC) engine has no portable
/// `DROP TABLE IF EXISTS`: there the drop of "drop and create" runs only when a
/// `SELECT * … WHERE 1 = 0` probe finds the table, so a target without it is created rather than
/// failing on the drop.
/// `cancel` stops the wait for the target's session and, through the driver, a statement that
/// waits (on a lock, say).
pub fn run_prepare_statements(
    target: &CopyTarget<'_>,
    map: &TableMap,
    mode: TargetMode,
    cancel: &CancellationToken,
) -> GgsResult<()> {
    let session = target.session();
    let mut statements = prepare_statements(session, map, mode);
    if mode == TargetMode::Recreate && Engine::of(&session.provider().id()) == Engine::Generic {
        let dialect = session.dialect();
        let name = dialect.qualified_name(map.target_schema.as_deref(), &map.target_name);
        let probe = target.run(cancel, |c| {
            c.execute(&format!("SELECT * FROM {name} WHERE 1 = 0"), &[])
        });
        if crate::service::table_probe(dialect.as_ref(), probe)?.is_none() && !statements.is_empty()
        {
            statements.remove(0);
        }
    }
    for sql in statements {
        target.run(cancel, |c| c.execute(&sql, &[]))?;
    }
    Ok(())
}

/// `DROP TABLE` that succeeds when the table is not there, so "drop and create" also works on a
/// target that does not have the table yet. Oracle has no `IF EXISTS` before 23ai: its block
/// ignores only ORA-00942 (table or view does not exist).
fn drop_table_if_exists(engine: Engine, name: &str) -> String {
    match engine {
        Engine::Oracle => format!(
            "BEGIN EXECUTE IMMEDIATE 'DROP TABLE {}'; EXCEPTION WHEN OTHERS THEN IF SQLCODE != -942 THEN RAISE; END IF; END;",
            name.replace('\'', "''")
        ),
        Engine::Generic => format!("DROP TABLE {name}"),
        _ => format!("DROP TABLE IF EXISTS {name}"),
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
    /// Whether the switch belongs to the session (PostgreSQL, MySQL, SQLite), so it can go off
    /// before the target is emptied or dropped; SQL Server's belongs to the table, which "drop
    /// and create" only brings into being afterwards.
    session_wide: bool,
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
    let (off, restore, session_wide) = match engine {
        Engine::PostgreSql => (
            "SET session_replication_role = replica".to_string(),
            match previous.to_ascii_lowercase().as_str() {
                "replica" => "SET session_replication_role = replica",
                "local" => "SET session_replication_role = local",
                _ => "SET session_replication_role = DEFAULT",
            }
            .to_string(),
            true,
        ),
        Engine::MySql => (
            "SET FOREIGN_KEY_CHECKS = 0".to_string(),
            format!("SET FOREIGN_KEY_CHECKS = {}", u8::from(previous != "0")),
            true,
        ),
        Engine::Sqlite => (
            "PRAGMA foreign_keys = OFF".to_string(),
            format!(
                "PRAGMA foreign_keys = {}",
                if previous == "1" { "ON" } else { "OFF" }
            ),
            true,
        ),
        Engine::SqlServer => (
            format!("ALTER TABLE {table} NOCHECK CONSTRAINT ALL"),
            format!("ALTER TABLE {table} WITH CHECK CHECK CONSTRAINT ALL"),
            false,
        ),
        _ => return None,
    };
    Some(ConstraintToggle {
        off,
        restore,
        session_wide,
    })
}

/// The point of a copy at which constraint checks may be switched off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CopyPhase {
    /// Before the target is emptied, dropped or created.
    BeforePrepare,
    /// Once the target table exists.
    AfterPrepare,
}

/// Owns the "disable constraints" option of one copy: switches the checks off at the earliest
/// point the engine allows (before TRUNCATE, DELETE or DROP where the switch is per session, so
/// those are not refused by the very checks the option is for) and restores them exactly once,
/// whatever path the copy leaves by.
struct ConstraintGuard<'a> {
    target: &'a CopyTarget<'a>,
    /// Stops the reads and switches; the restore runs whatever the token says.
    cancel: &'a CancellationToken,
    toggle: Option<ConstraintToggle>,
    off: bool,
}

impl<'a> ConstraintGuard<'a> {
    /// Reads the session's current setting (to restore it later); switches nothing yet.
    fn new(
        target: &'a CopyTarget<'a>,
        cancel: &'a CancellationToken,
        engine: Engine,
        table: &str,
        enabled: bool,
    ) -> GgsResult<Self> {
        let toggle = if enabled {
            let previous = match constraint_state_query(engine) {
                Some(sql) => target
                    .run(cancel, |c| c.query_strings(sql, &[]))?
                    .into_iter()
                    .next(),
                None => None,
            };
            constraint_toggle(engine, table, previous.as_deref())
        } else {
            None
        };
        Ok(Self {
            target,
            cancel,
            toggle,
            off: false,
        })
    }

    /// Switches the checks off if `phase` is this engine's point for it.
    fn switch_off(&mut self, phase: CopyPhase) -> GgsResult<()> {
        let Some(toggle) = &self.toggle else {
            return Ok(());
        };
        let due = match phase {
            CopyPhase::BeforePrepare => toggle.session_wide,
            CopyPhase::AfterPrepare => !toggle.session_wide,
        };
        if due && !self.off {
            self.target
                .run(self.cancel, |c| c.execute(&toggle.off, &[]))?;
            self.off = true;
        }
        Ok(())
    }

    /// Puts the checks back as they were, if they were switched off.
    fn restore(&mut self) -> GgsResult<()> {
        match &self.toggle {
            Some(toggle) if self.off => {
                self.off = false;
                self.target
                    .run(&CancellationToken::none(), |c| {
                        c.execute(&toggle.restore, &[])
                    })
                    .map(|_| ())
            }
            _ => Ok(()),
        }
    }
}

/// Whether `map` would write into the very table it reads: the two sessions may reach the same
/// database ([`gogosql_abstractions::ConnectionDescriptor::may_share_database`]: the same
/// profile, or two profiles with the same endpoint) and the target names the source table under
/// the target dialect's identifier rules. An unqualified target lands in the target
/// connection's default schema when its profile says
/// ([`gogosql_abstractions::ConnectionDescriptor::default_schema`]: the option, MySQL's
/// database, Oracle's user), and is otherwise taken to be the source's (refusing rather than
/// guessing). The one rule of every copy path ([`copy_table`]
/// refuses it; the dialog disables Run with the reason): emptying, dropping or appending to the
/// table being read loses or loops its rows.
pub fn copies_into_source(source: &Session, target: &Session, map: &TableMap) -> bool {
    let (source_descriptor, target_descriptor) = (source.descriptor(), target.descriptor());
    let per_connection = source
        .provider()
        .database_is_per_connection(source_descriptor)
        || target
            .provider()
            .database_is_per_connection(target_descriptor);
    if !source_descriptor.may_share_database(target_descriptor, per_connection) {
        return false;
    }
    let rules = target.dialect().identifier_rules();
    let default_schema = target_descriptor.default_schema(|name| rules.stored(name));
    map.names_source(rules, default_schema.as_deref())
}

impl TableMap {
    /// Whether the target names the source table itself on a connection reaching the source's
    /// database; see [`copies_into_source`]. Names are matched under `rules`; the target is
    /// written quoted, so its name is stored as typed. `default_schema` is where an
    /// unqualified target lands, when known.
    pub fn names_source(
        &self,
        rules: gogosql_sql::identifiers::IdentifierRules,
        default_schema: Option<&str>,
    ) -> bool {
        let source = &self.source_definition;
        let typed = self
            .target_schema
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let same_schema = match (typed.or(default_schema), source.schema_name.as_deref()) {
            (Some(target), Some(source)) => rules.same(target, source),
            // Unknown on either side: taken to be the same (refuse rather than guess).
            _ => true,
        };
        same_schema && rules.same(self.target_name.trim(), &source.name)
    }
}

/// Copies one table. `progress` gets the rows written so far; `cancel` stops the source query
/// itself as well as the writes between batches. Returns the number of rows written.
pub fn copy_table(
    source: &Session,
    target: &CopyTarget<'_>,
    map: &TableMap,
    options: &CopyOptions,
    cancel: &CancellationToken,
    progress: &mut dyn FnMut(u64),
) -> GgsResult<u64> {
    if copies_into_source(source, target.session(), map) {
        return Err(TransferError::CopyIntoSource(map.source_definition.name.clone()).into());
    }
    let columns: Vec<&ColumnMap> = map.columns.iter().filter(|c| c.include).collect();
    if columns.is_empty() {
        return Ok(0);
    }
    let td = target.session().dialect();
    let target_engine = Engine::of(&target.session().provider().id());
    let target_name = td.qualified_name(map.target_schema.as_deref(), &map.target_name);

    // Switched off before the target is prepared and restored on every way out.
    let mut guard = ConstraintGuard::new(
        target,
        cancel,
        target_engine,
        &target_name,
        options.disable_constraints,
    )?;
    let outcome = guard
        .switch_off(CopyPhase::BeforePrepare)
        .and_then(|()| run_prepare_statements(target, map, options.mode, cancel))
        .and_then(|()| guard.switch_off(CopyPhase::AfterPrepare))
        .and_then(|()| {
            copy_rows(
                source,
                target,
                map,
                &columns,
                &target_name,
                target_engine,
                options,
                cancel,
                progress,
            )
        });
    // When the copy failed its own error is the one reported; when it succeeded a failed restore
    // is an error too: on SQL Server it means the copied rows break a constraint, which would
    // otherwise stay switched off (NOCHECK) for good.
    let restored = guard.restore();
    let written = outcome?;
    restored.map_err(|e| {
        GgsError::from(TransferError::ConstraintsNotRestored {
            table: target_name.clone(),
            detail: e.to_string(),
        })
    })?;
    Ok(written)
}

/// Reads the source and writes the rows into the prepared target.
#[allow(clippy::too_many_arguments)]
fn copy_rows(
    source: &Session,
    target: &CopyTarget<'_>,
    map: &TableMap,
    columns: &[&ColumnMap],
    target_name: &str,
    target_engine: Engine,
    options: &CopyOptions,
    cancel: &CancellationToken,
    progress: &mut dyn FnMut(u64),
) -> GgsResult<u64> {
    let sd = source.dialect();
    let td = target.session().dialect();

    // What the target table says about its columns, read from its catalogue (the same rule an
    // import follows): those it computes itself are left out, an "always" identity keeps its
    // values with the engine's clause or is left out and numbered anew where there is none.
    let target_columns = target.run(cancel, |c| {
        crate::insertable::TargetColumns::read(
            c,
            target_engine,
            td.as_ref(),
            &crate::insertable::TargetTable {
                database: None,
                schema: map.target_schema.as_deref(),
                table: &map.target_name,
            },
            cancel,
        )
    })?;
    let upsert_keys: Vec<String> = target_definition(map)
        .primary_key_columns()
        .iter()
        .map(|c| c.name.clone())
        .collect();
    if options.upsert {
        target_columns.check_upsert_keys(target_engine, &upsert_keys)?;
    }
    let (keep, overriding) =
        target_columns.split(target_engine, columns.iter().map(|c| c.target.as_str()));
    let columns: Vec<&ColumnMap> = columns
        .iter()
        .zip(&keep)
        .filter(|(_, keep)| **keep)
        .map(|(c, _)| *c)
        .collect();
    if columns.is_empty() {
        return Ok(0);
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
    let col_list = match overriding {
        Some(clause) => format!("{}) {clause}", target_cols.join(", ")),
        None => format!("{})", target_cols.join(", ")),
    };
    let admin = target.session().provider().admin();
    // The upsert names the columns written, without those left out above, keyed by the
    // target's primary key.
    let upsert_columns: Vec<String> = columns.iter().map(|c| c.target.clone()).collect();
    let multi_row = td.multi_row_values() && !options.upsert;
    let chunk = if target_engine == Engine::SqlServer {
        900
    } else {
        200
    };
    let batch = options.batch_size.max(1);
    // One block of rows, in its own transaction on the copy's connection. The token also stops
    // a write that waits on a lock in the target.
    let write_block = |block: &[Vec<Value>]| -> GgsResult<()> {
        target.run(cancel, |c| {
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
                            &td.finish_literal_statement(
                                format!("INSERT INTO {target_name} ({col_list} VALUES\n{values}"),
                                gogosql_sql::StatementEnd::Executed,
                            ),
                            &[],
                        )?;
                    }
                } else {
                    for r in block {
                        let sql = if options.upsert {
                            let values: Vec<String> =
                                r.iter().map(|v| td.format_literal(v)).collect();
                            admin
                                .upsert(
                                    td.as_ref(),
                                    &gogosql_data::admin::Upsert {
                                        table: target_name,
                                        columns: &upsert_columns,
                                        keys: &upsert_keys,
                                        values: &values,
                                        overriding,
                                    },
                                )
                                .ok_or_else(|| {
                                    GgsError::from(TransferError::UpsertNeedsKey(
                                        target_name.to_string(),
                                    ))
                                })?
                        } else {
                            format!(
                                "INSERT INTO {target_name} ({col_list} VALUES ({})",
                                literal_row(td.as_ref(), r)
                            )
                        };
                        c.execute(
                            &td.finish_literal_statement(sql, gogosql_sql::StatementEnd::Executed),
                            &[],
                        )?;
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
    let identity = match admin.identity_insert(td.as_ref(), target_name) {
        Some(identity) => {
            let identity_columns = target.run(cancel, |c| c.query_strings(&identity.probe, &[]))?;
            columns
                .iter()
                .any(|c| {
                    identity_columns
                        .iter()
                        .any(|i| target_columns.same_name(i, &c.target))
                })
                .then_some(identity)
        }
        None => None,
    };
    if let Some(identity) = &identity {
        target.run(cancel, |c| c.execute(&identity.on, &[]))?;
    }
    // The source is read on a private connection, a batch at a time, so a large table is never
    // held in memory whole and the target (possibly the same session) stays free for the writes
    // ([`pump_blocks`]).
    let (written, outcome) = pump_blocks(
        &mut |send| {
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
                    send(rows)
                },
            )
        },
        &write_block,
        progress,
    );
    if let Some(identity) = &identity
        && let Err(e) = target.run(&CancellationToken::none(), |c| {
            c.execute(&identity.off, &[])
        })
    {
        tracing::warn!(target: "gogosql_transfer", "Switching IDENTITY_INSERT off failed: {e}");
    }
    outcome?;
    Ok(written)
}

/// A sender of one block of rows to the writer of [`pump_blocks`].
type SendBlock<'a> = dyn FnMut(Vec<Vec<Value>>) -> GgsResult<()> + 'a;

/// Moves blocks of rows from `read` to `write_block`, which runs on a thread of its own with one
/// block in flight. **Producer–consumer**: a driver may call back from inside its own async
/// runtime (SQL Server's does), where another driver's blocking client (PostgreSQL's) cannot run;
/// the reader also keeps going while the target writes.
///
/// Returns the rows committed (counted by the writer once each block's write ends, so neither
/// the progress nor the result ever counts rows still waiting) and the outcome: the writer's own
/// error first, since it explains a read that stopped because of it.
fn pump_blocks(
    read: &mut dyn FnMut(&mut SendBlock<'_>) -> GgsResult<()>,
    write_block: &(dyn Fn(&[Vec<Value>]) -> GgsResult<()> + Sync),
    progress: &mut dyn FnMut(u64),
) -> (u64, GgsResult<()>) {
    use std::sync::atomic::{AtomicU64, Ordering};
    let committed = AtomicU64::new(0);
    let outcome = std::thread::scope(|scope| -> GgsResult<()> {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Vec<Vec<Value>>>(1);
        let committed = &committed;
        let writer = scope.spawn(move || -> GgsResult<()> {
            for rows in receiver {
                write_block(&rows)?;
                committed.fetch_add(rows.len() as u64, Ordering::Relaxed);
            }
            Ok(())
        });
        let read = read(&mut |rows| {
            // A closed channel means the writer stopped on an error, reported below.
            sender
                .send(rows)
                .map_err(|_| GgsError::from(TransferError::TargetStopped))?;
            progress(committed.load(Ordering::Relaxed));
            Ok(())
        });
        drop(sender);
        let wrote = writer
            .join()
            .unwrap_or_else(|_| Err(TransferError::TargetStopped.into()));
        wrote.and(read)
    });
    let written = committed.into_inner();
    progress(written);
    (written, outcome)
}

fn literal_row(dialect: &dyn Dialect, row: &[Value]) -> String {
    row.iter()
        .map(|v| dialect.format_literal(v))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_into_its_own_source_table_is_recognised() {
        let definition = TableDefinition {
            name: "Orders".into(),
            schema_name: Some("public".into()),
            ..TableDefinition::default()
        };
        let node = MetadataNode::new("t", "Orders", gogosql_abstractions::MetadataNodeKind::Table);
        let mut map = plan_table(
            &node,
            definition,
            Engine::PostgreSql,
            Engine::PostgreSql,
            None,
        );
        use gogosql_sql::identifiers::IdentifierRules as R;
        // No schema typed, same name: the source itself.
        assert!(map.names_source(R::FOLD_LOWER, None));
        // Case-insensitive engines match any case; case-sensitive ones only the same case.
        map.target_schema = Some("PUBLIC".into());
        map.target_name = "orders ".into();
        assert!(map.names_source(R::CASE_INSENSITIVE, None));
        assert!(!map.names_source(R::FOLD_LOWER, None));
        map.target_schema = Some("public".into());
        map.target_name = "Orders".into();
        assert!(map.names_source(R::FOLD_LOWER, None));
        // Another schema or another name is a real copy.
        map.target_schema = Some("archive".into());
        assert!(!map.names_source(R::CASE_INSENSITIVE, None));
        map.target_schema = None;
        map.target_name = "orders_copy".into();
        assert!(!map.names_source(R::CASE_INSENSITIVE, None));
        // Unqualified: the connection's default schema decides when it is known.
        map.target_name = "Orders".into();
        assert!(!map.names_source(R::FOLD_LOWER, Some("archive")));
        assert!(map.names_source(R::FOLD_LOWER, Some("public")));
        // MySQL, two profiles of one server: the typed database is the real target, else the
        // profile's default one.
        map.source_definition.schema_name = Some("shop".into());
        map.target_schema = Some("shop".into());
        assert!(map.names_source(R::EXACT, Some("crm")));
        map.target_schema = None;
        assert!(!map.names_source(R::EXACT, Some("crm")));
        // Oracle: an unqualified target lands in the profile user's schema, folded.
        map.source_definition.schema_name = Some("SCOTT".into());
        let scott = R::FOLD_UPPER.stored("scott");
        assert!(map.names_source(R::FOLD_UPPER, Some(&scott)));
        assert!(!map.names_source(R::FOLD_UPPER, Some(&R::FOLD_UPPER.stored("hr"))));
    }

    #[test]
    fn copy_progress_counts_only_the_rows_committed() {
        let block = |n: usize| vec![vec![Value::Null]; n];
        // The second block fails in the target: its rows and the third's never count.
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let write = |_: &[Vec<Value>]| -> GgsResult<()> {
            match calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                1 => Err(GgsError::Other("refused".into())),
                _ => Ok(()),
            }
        };
        let mut seen = Vec::new();
        let (written, outcome) = pump_blocks(
            &mut |send| {
                for n in [3, 4, 5] {
                    send(block(n))?;
                }
                Ok(())
            },
            &write,
            &mut |n| seen.push(n),
        );
        assert!(matches!(outcome, Err(GgsError::Other(_))));
        assert_eq!(written, 3);
        assert!(seen.iter().all(|&n| n <= 3), "{seen:?}");
        assert_eq!(seen.last(), Some(&3));

        let mut seen = Vec::new();
        let (written, outcome) = pump_blocks(
            &mut |send| send(block(2)).and_then(|()| send(block(2))),
            &|_| Ok(()),
            &mut |n| seen.push(n),
        );
        assert!(outcome.is_ok());
        assert_eq!(written, 4);
        assert_eq!(seen.last(), Some(&4));
    }

    #[test]
    fn a_negative_scale_widens_the_whole_number() {
        // NUMBER(10, -2) holds twelve-digit whole numbers: wider than INT.
        assert_eq!(
            family_of_engine("NUMBER(10, -2)", Engine::Oracle),
            TypeFamily::BigInt
        );
        assert_eq!(
            family_of_engine("NUMBER(30,-5)", Engine::Oracle),
            TypeFamily::Decimal(35, 0)
        );
        assert_eq!(args_of("varchar(max)"), Vec::<u32>::new());
    }

    #[test]
    fn oracle_star_precision_keeps_its_scale() {
        assert_eq!(
            family_of_engine("NUMBER(*, 0)", Engine::Oracle),
            TypeFamily::Decimal(38, 0)
        );
        assert_eq!(
            family_of_engine("NUMBER(*,2)", Engine::Oracle),
            TypeFamily::Decimal(38, 2)
        );
        assert_eq!(
            family_of_engine("NUMBER(4)", Engine::Oracle),
            TypeFamily::SmallInt
        );
    }

    #[test]
    fn session_switches_go_off_before_the_target_is_prepared() {
        // Per-session switches go off before TRUNCATE / DELETE / DROP; SQL Server's is the
        // table's own and waits for the table to exist.
        for (engine, before) in [
            (Engine::PostgreSql, true),
            (Engine::MySql, true),
            (Engine::Sqlite, true),
            (Engine::SqlServer, false),
        ] {
            assert_eq!(
                constraint_toggle(engine, "t", None).unwrap().session_wide,
                before
            );
        }
    }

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
    fn engine_specific_type_names_keep_their_meaning() {
        // Oracle DATE keeps its time of day.
        assert_eq!(
            map_type("DATE", Engine::Oracle, Engine::PostgreSql),
            "TIMESTAMP"
        );
        assert_eq!(
            map_type("DATE", Engine::Oracle, Engine::MySql),
            "DATETIME(6)"
        );
        assert_eq!(map_type("date", Engine::PostgreSql, Engine::Oracle), "DATE");
        // SQL Server timestamp is a rowversion.
        assert_eq!(
            map_type("timestamp", Engine::SqlServer, Engine::PostgreSql),
            "BYTEA"
        );
        assert_eq!(
            map_type("rowversion", Engine::SqlServer, Engine::MySql),
            "LONGBLOB"
        );
        assert_eq!(
            map_type("timestamp", Engine::MySql, Engine::SqlServer),
            "DATETIME2"
        );
    }

    #[test]
    fn recreate_drops_only_a_table_that_exists() {
        assert_eq!(
            drop_table_if_exists(Engine::PostgreSql, "\"s\".\"t\""),
            "DROP TABLE IF EXISTS \"s\".\"t\""
        );
        let oracle = drop_table_if_exists(Engine::Oracle, "\"T\"");
        assert!(oracle.contains("-942") && oracle.contains("DROP TABLE \"T\""));
    }

    #[test]
    fn types_cross_engines() {
        assert_eq!(
            map_type("HUGEINT", Engine::DuckDb, Engine::PostgreSql),
            "NUMERIC(38, 0)"
        );
        assert_eq!(
            map_type("UBIGINT", Engine::DuckDb, Engine::SqlServer),
            "NUMERIC(20, 0)"
        );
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
            "TIME(6)"
        );
        assert_eq!(
            map_type("bit(8)", Engine::MySql, Engine::PostgreSql),
            "BIGINT"
        );
        assert_eq!(
            map_type("bit(64)", Engine::MySql, Engine::SqlServer),
            "NUMERIC(20, 0)"
        );
        assert_eq!(
            map_type("money", Engine::SqlServer, Engine::PostgreSql),
            "NUMERIC(19, 4)"
        );
        assert_eq!(
            map_type("smallmoney", Engine::SqlServer, Engine::MySql),
            "DECIMAL(10, 4)"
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
        // Whole words only: these hold "int" without being numbers.
        for name in ["interval", "point", "int4range", "interval day to second"] {
            assert_eq!(family_of(name), TypeFamily::Text(None), "{name}");
        }
        assert_eq!(family_of("uinteger"), TypeFamily::BigInt);
        assert_eq!(
            family_of("character varying(20)"),
            TypeFamily::Text(Some(20))
        );
        assert_eq!(
            map_type("time(6)", Engine::PostgreSql, Engine::MySql),
            "TIME(6)"
        );
        assert_eq!(
            map_type("text", Engine::PostgreSql, Engine::PostgreSql),
            "text"
        );
    }
}
