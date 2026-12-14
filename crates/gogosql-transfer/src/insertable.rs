//! Which columns of a table take explicit values in an INSERT: the one rule the data section of a
//! script, an import and the database copy share (from a definition with [`insertable_columns`],
//! from an existing target's catalogue with [`TargetColumns`]).
//!
//! A column the engine derives from the others (a computed or generated column, SQL Server's
//! `rowversion`) never takes a value: writing one fails the INSERT. An identity the engine
//! "always" generates takes one only where the engine has a clause to override it (PostgreSQL's
//! `OVERRIDING SYSTEM VALUE`); elsewhere (Oracle) it is left out and numbered anew.

use crate::errors::TransferError;
use gogosql_abstractions::{
    CancellationToken, ColumnDefinition, GgsError, GgsResult, TableDefinition, Value,
};
use gogosql_data::DriverConnection;
use gogosql_data::admin::Engine;
use gogosql_sql::Dialect;
use gogosql_sql::identifiers::IdentifierRules;

/// Whether the engine computes the column's value itself, so that no script on that engine may
/// write it.
pub fn is_derived(column: &ColumnDefinition, engine: Engine) -> bool {
    is_derived_between(column, engine, engine)
}

/// Whether a column of a `source` table carries no data a `target` table may take: a computed
/// column never does, a SQL Server `rowversion` only into SQL Server (elsewhere it is plain
/// binary data and is copied as such).
pub fn is_derived_between(column: &ColumnDefinition, source: Engine, target: Engine) -> bool {
    column.computed_expression.is_some()
        || (target == Engine::SqlServer && is_row_version(column, source))
}

/// SQL Server's `rowversion` (also spelled `timestamp` there, a different thing from the
/// `timestamp` of every other engine).
fn is_row_version(column: &ColumnDefinition, engine: Engine) -> bool {
    engine == Engine::SqlServer && {
        let name = column.type_name.trim();
        name.eq_ignore_ascii_case("rowversion") || name.eq_ignore_ascii_case("timestamp")
    }
}

/// The clause that lets an INSERT write an identity the engine always generates, placed between
/// the column list and `VALUES`. `None` where the engine has no such clause.
pub fn overriding_clause(engine: Engine) -> Option<&'static str> {
    (engine == Engine::PostgreSql).then_some("OVERRIDING SYSTEM VALUE")
}

/// A table an import or a copy writes into, by its unquoted parts. `database` is the catalogue
/// part of a three-part name (`otherdb.dbo.t` on SQL Server): kept so the probes read the
/// catalogue of that database, never the current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetTable<'a> {
    pub database: Option<&'a str>,
    pub schema: Option<&'a str>,
    pub table: &'a str,
}

impl<'a> TargetTable<'a> {
    /// The name the engine's own functions take (`OBJECT_ID`, `regclass`), quoted.
    fn quoted(&self, d: &dyn Dialect) -> String {
        let name = d.qualified_name(self.schema, self.table);
        match self.database {
            Some(db) => format!("{}.{name}", d.quote_identifier(db)),
            None => name,
        }
    }

    /// The prefix that points a catalogue view at the target's database (`[db].`), or nothing.
    fn catalogue_prefix(&self, d: &dyn Dialect) -> String {
        self.database
            .map(|db| format!("{}.", d.quote_identifier(db)))
            .unwrap_or_default()
    }
}

/// The query listing the columns of a table whose identity the engine generates "always":
/// PostgreSQL (written with [`overriding_clause`]) and Oracle (left out, see
/// [`TargetColumns::split`]). A server that predates identities fails it, which means none.
fn always_identity_probe(engine: Engine, d: &dyn Dialect, target: &TargetTable) -> Option<String> {
    let literal = |text: &str| d.format_literal(&Value::Text(text.to_string()));
    match engine {
        Engine::PostgreSql => Some(format!(
            "SELECT a.attname FROM pg_catalog.pg_attribute a \
             WHERE a.attrelid = {}::regclass AND a.attidentity = 'a' \
             AND NOT a.attisdropped",
            literal(&target.quoted(d))
        )),
        Engine::Oracle => Some(format!(
            "SELECT column_name FROM all_tab_identity_columns \
             WHERE owner = {} AND table_name = {} AND generation_type = 'ALWAYS'",
            target.schema.map_or_else(
                || "SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')".to_string(),
                literal
            ),
            literal(target.table)
        )),
        _ => None,
    }
}

/// The query listing the columns of a table the engine computes itself (generated or computed
/// columns, SQL Server's `rowversion`), as [`is_derived`] tells from a table definition. A server
/// whose catalogue lacks the columns asked for fails it, which means none.
fn derived_columns_probe(engine: Engine, d: &dyn Dialect, target: &TargetTable) -> Option<String> {
    let literal = |text: &str| d.format_literal(&Value::Text(text.to_string()));
    let (schema, table) = (target.schema, target.table);
    match engine {
        Engine::PostgreSql => Some(format!(
            "SELECT a.attname FROM pg_catalog.pg_attribute a \
             WHERE a.attrelid = {}::regclass AND a.attnum > 0 AND a.attgenerated <> '' \
             AND NOT a.attisdropped",
            literal(&target.quoted(d))
        )),
        Engine::SqlServer => Some(format!(
            "SELECT name FROM {}sys.columns WHERE object_id = OBJECT_ID({}) \
             AND (is_computed = 1 OR system_type_id = 189)",
            target.catalogue_prefix(d),
            gogosql_sql::unicode_literal(d, &target.quoted(d))
        )),
        Engine::MySql => Some(format!(
            "SELECT column_name FROM information_schema.columns \
             WHERE table_schema = {} AND table_name = {} \
             AND (UPPER(extra) LIKE '%VIRTUAL%' OR UPPER(extra) LIKE '%STORED GENERATED%' \
             OR UPPER(extra) LIKE '%PERSISTENT%')",
            schema.map_or_else(|| "DATABASE()".to_string(), literal),
            literal(table)
        )),
        Engine::Oracle => Some(format!(
            "SELECT column_name FROM all_tab_cols \
             WHERE owner = {} AND table_name = {} AND virtual_column = 'YES' \
             AND hidden_column = 'NO'",
            schema.map_or_else(
                || "SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')".to_string(),
                literal
            ),
            literal(table)
        )),
        Engine::Sqlite => Some(format!(
            "SELECT name FROM pragma_table_xinfo({}{}) WHERE hidden IN (2, 3)",
            literal(table),
            schema
                .map(|s| format!(", {}", literal(s)))
                .unwrap_or_default()
        )),
        Engine::DuckDb => Some(format!(
            "SELECT column_name FROM information_schema.columns \
             WHERE table_name = {} AND table_schema = {} AND is_generated = 'ALWAYS'",
            literal(table),
            schema.map_or_else(|| "current_schema()".to_string(), literal)
        )),
        Engine::Generic => None,
    }
}

/// What an existing target table says about its columns, read from its catalogue: those the
/// engine computes itself and the identities it always generates. The one rule an import and a
/// database copy follow for a table that is already there (scripts use [`insertable_columns`] on
/// a definition instead).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetColumns {
    derived: Vec<String>,
    always: Vec<String>,
    /// How the target engine compares names: the one rule every match against the catalogue's
    /// names goes through ([`Self::same_name`]).
    rules: IdentifierRules,
}

impl Default for TargetColumns {
    fn default() -> Self {
        Self {
            derived: Vec::new(),
            always: Vec::new(),
            rules: IdentifierRules::EXACT,
        }
    }
}

impl TargetColumns {
    /// Asks the target's catalogue. A probe the server cannot answer (an older server, a table
    /// not there yet) means none; a cancel or a lost connection stops the caller.
    pub fn read(
        conn: &mut dyn DriverConnection,
        engine: Engine,
        d: &dyn Dialect,
        target: &TargetTable,
        cancel: &CancellationToken,
    ) -> GgsResult<Self> {
        let mut read = |probe: Option<String>| -> GgsResult<Vec<String>> {
            let Some(probe) = probe else {
                return Ok(Vec::new());
            };
            cancel.check()?;
            match conn.query_strings(&probe, &[]) {
                Ok(names) => Ok(names),
                Err(GgsError::Cancelled) => Err(GgsError::Cancelled),
                Err(e) if e.is_connection_lost() => Err(e),
                Err(_) => Ok(Vec::new()),
            }
        };
        Ok(Self {
            derived: read(derived_columns_probe(engine, d, target))?,
            always: read(always_identity_probe(engine, d, target))?,
            rules: d.column_rules(),
        })
    }

    /// Whether a name the catalogue answered and a name an INSERT writes are the same column,
    /// under the target engine's column-name rules ([`Dialect::column_rules`]).
    pub fn same_name(&self, catalogue: &str, written: &str) -> bool {
        self.rules.same(catalogue, written)
    }

    /// Which of the columns an INSERT names (by their target names) it may write, and the clause
    /// it needs: a column the engine computes never; an "always" identity with the engine's
    /// [`overriding_clause`], left out where it has none (Oracle: numbered anew).
    pub fn split<'a>(
        &self,
        engine: Engine,
        names: impl IntoIterator<Item = &'a str>,
    ) -> (Vec<bool>, Option<&'static str>) {
        let clause = overriding_clause(engine);
        let mut any = false;
        let keep = names
            .into_iter()
            .map(|n| {
                if self.derived.iter().any(|d| self.same_name(d, n)) {
                    return false;
                }
                let is_always = self.always.iter().any(|a| self.same_name(a, n));
                any |= is_always;
                !is_always || clause.is_some()
            })
            .collect();
        (keep, clause.filter(|_| any))
    }

    /// Refuses an upsert keyed on a column [`Self::split`] leaves out: the key would be missing
    /// from every statement (an Oracle identity generated ALWAYS, a computed column).
    pub fn check_upsert_keys(&self, engine: Engine, keys: &[String]) -> GgsResult<()> {
        let (keep, _) = self.split(engine, keys.iter().map(String::as_str));
        match keys.iter().zip(keep).find(|(_, keep)| !keep) {
            Some((key, _)) => Err(TransferError::UpsertKeyNotWritable(key.clone()).into()),
            None => Ok(()),
        }
    }
}

/// The columns of a table an INSERT on `engine` writes, and the clause it needs for them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertableColumns<'a> {
    pub columns: Vec<&'a ColumnDefinition>,
    /// `OVERRIDING SYSTEM VALUE` when an "always" identity is among `columns`.
    pub overriding: Option<&'static str>,
}

/// The insertable columns of `definition` on `engine`, in table order.
pub fn insertable_columns(definition: &TableDefinition, engine: Engine) -> InsertableColumns<'_> {
    let clause = overriding_clause(engine);
    let always = |c: &ColumnDefinition| c.identity.as_ref().is_some_and(|i| i.always);
    let columns: Vec<&ColumnDefinition> = definition
        .columns
        .iter()
        .filter(|c| !is_derived(c, engine) && (!always(c) || clause.is_some()))
        .collect();
    let overriding = clause.filter(|_| columns.iter().any(|c| always(c)));
    InsertableColumns {
        columns,
        overriding,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::ColumnIdentity;

    fn table() -> TableDefinition {
        let mut id = ColumnDefinition::new("id", "bigint");
        id.identity = Some(ColumnIdentity {
            always: true,
            ..Default::default()
        });
        let mut total = ColumnDefinition::new("total", "numeric");
        total.computed_expression = Some("a * b".into());
        TableDefinition {
            name: "t".into(),
            columns: vec![
                id,
                ColumnDefinition::new("a", "int"),
                total,
                ColumnDefinition::new("version", "rowversion"),
                ColumnDefinition::new("seen", "timestamp"),
            ],
            ..Default::default()
        }
    }

    fn names(c: &InsertableColumns<'_>) -> Vec<String> {
        c.columns.iter().map(|c| c.name.clone()).collect()
    }

    #[test]
    fn generated_and_row_version_columns_are_left_out() {
        let t = table();
        let pg = insertable_columns(&t, Engine::PostgreSql);
        assert_eq!(names(&pg), ["id", "a", "version", "seen"]);
        assert_eq!(pg.overriding, Some("OVERRIDING SYSTEM VALUE"));
        let mssql = insertable_columns(&t, Engine::SqlServer);
        assert_eq!(names(&mssql), ["a"]);
        assert_eq!(mssql.overriding, None);
        let oracle = insertable_columns(&t, Engine::Oracle);
        assert_eq!(names(&oracle), ["a", "version", "seen"]);
        let version = &t.columns[3];
        assert!(!is_derived_between(
            version,
            Engine::SqlServer,
            Engine::PostgreSql
        ));
        assert!(is_derived_between(
            version,
            Engine::SqlServer,
            Engine::SqlServer
        ));
    }

    #[test]
    fn target_columns_drop_derived_and_split_always_identities() {
        let target = TargetColumns {
            derived: vec!["TOTAL".into()],
            always: vec!["ID".into()],
            rules: IdentifierRules::CASE_INSENSITIVE,
        };
        let (keep, clause) = target.split(Engine::Oracle, ["ID", "NAME", "TOTAL"]);
        assert_eq!(keep, [false, true, false]);
        assert_eq!(clause, None);
        let (keep, clause) = target.split(Engine::PostgreSql, ["ID", "NAME", "TOTAL"]);
        assert_eq!(keep, [true, true, false]);
        assert_eq!(clause, Some("OVERRIDING SYSTEM VALUE"));
        // Matched under the engine's rules: a case-insensitive engine finds `total`.
        let (keep, _) = target.split(Engine::SqlServer, ["total", "name"]);
        assert_eq!(keep, [false, true]);
        let exact = TargetColumns {
            rules: IdentifierRules::EXACT,
            ..target.clone()
        };
        assert_eq!(exact.split(Engine::MySql, ["total"]).0, [true]);
        let (_, clause) = target.split(Engine::PostgreSql, ["NAME"]);
        assert_eq!(clause, None);
        // An upsert keyed on a column left out is refused with its own reason.
        let error = target
            .check_upsert_keys(Engine::Oracle, &["ID".into()])
            .unwrap_err();
        assert!(format!("{error:?}").contains("GGS-TRF-0033"), "{error:?}");
        assert!(
            target
                .check_upsert_keys(Engine::PostgreSql, &["ID".into()])
                .is_ok()
        );
    }
}
