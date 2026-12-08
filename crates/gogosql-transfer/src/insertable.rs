//! Which columns of a table take explicit values in an INSERT: the one rule the data section of a
//! script and the database copy share.
//!
//! A column the engine derives from the others (a computed or generated column, SQL Server's
//! `rowversion`) never takes a value: writing one fails the INSERT. An identity the engine
//! "always" generates takes one only where the engine has a clause to override it (PostgreSQL's
//! `OVERRIDING SYSTEM VALUE`); elsewhere (Oracle) it is left out and numbered anew.

use gogosql_abstractions::{ColumnDefinition, TableDefinition, Value};
use gogosql_data::admin::Engine;
use gogosql_sql::Dialect;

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

/// The query listing the columns of a table whose identity the engine generates "always":
/// PostgreSQL (written with [`overriding_clause`]) and Oracle (left out, see
/// [`split_always_identities`]). A server that predates identities fails it, which means none.
pub fn always_identity_probe(
    engine: Engine,
    d: &dyn Dialect,
    schema: Option<&str>,
    table: &str,
) -> Option<String> {
    let literal = |text: &str| d.format_literal(&Value::Text(text.to_string()));
    match engine {
        Engine::PostgreSql => Some(format!(
            "SELECT a.attname FROM pg_catalog.pg_attribute a \
             WHERE a.attrelid = {}::regclass AND a.attidentity = 'a' \
             AND NOT a.attisdropped",
            literal(&d.qualified_name(schema, table))
        )),
        Engine::Oracle => Some(format!(
            "SELECT column_name FROM all_tab_identity_columns \
             WHERE owner = {} AND table_name = {} AND generation_type = 'ALWAYS'",
            schema.map_or_else(
                || "SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')".to_string(),
                literal
            ),
            literal(table)
        )),
        _ => None,
    }
}

/// The query listing the columns of a table the engine computes itself (generated or computed
/// columns, SQL Server's `rowversion`): an import into an existing table leaves them out, as
/// [`is_derived`] does from a table definition. A server whose catalogue lacks the columns asked
/// for fails it, which means none.
pub fn derived_columns_probe(
    engine: Engine,
    d: &dyn Dialect,
    schema: Option<&str>,
    table: &str,
) -> Option<String> {
    let literal = |text: &str| d.format_literal(&Value::Text(text.to_string()));
    match engine {
        Engine::PostgreSql => Some(format!(
            "SELECT a.attname FROM pg_catalog.pg_attribute a \
             WHERE a.attrelid = {}::regclass AND a.attnum > 0 AND a.attgenerated <> '' \
             AND NOT a.attisdropped",
            literal(&d.qualified_name(schema, table))
        )),
        Engine::SqlServer => Some(format!(
            "SELECT name FROM sys.columns WHERE object_id = OBJECT_ID({}) \
             AND (is_computed = 1 OR system_type_id = 189)",
            gogosql_sql::unicode_literal(d, &d.qualified_name(schema, table))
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

/// The shared rule for "always" identities among the columns an INSERT names (by their target
/// names): where the engine has [`overriding_clause`] they keep their values and the clause is
/// returned when one is among them; elsewhere (Oracle) they are left out and numbered anew, as
/// [`insertable_columns`] does for scripts. Returns which columns to keep and the clause.
pub fn split_always_identities<'a>(
    engine: Engine,
    names: impl IntoIterator<Item = &'a str>,
    always: &[String],
) -> (Vec<bool>, Option<&'static str>) {
    let clause = overriding_clause(engine);
    let mut any = false;
    let keep = names
        .into_iter()
        .map(|n| {
            let is_always = always.iter().any(|a| a == n);
            any |= is_always;
            !is_always || clause.is_some()
        })
        .collect();
    (keep, clause.filter(|_| any))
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
    fn always_identities_are_overridden_or_left_out() {
        let always = vec!["ID".to_string()];
        let (keep, clause) = split_always_identities(Engine::Oracle, ["ID", "NAME"], &always);
        assert_eq!(keep, [false, true]);
        assert_eq!(clause, None);
        let (keep, clause) = split_always_identities(Engine::PostgreSql, ["ID", "NAME"], &always);
        assert_eq!(keep, [true, true]);
        assert_eq!(clause, Some("OVERRIDING SYSTEM VALUE"));
        let (_, clause) = split_always_identities(Engine::PostgreSql, ["NAME"], &always);
        assert_eq!(clause, None);
    }
}
