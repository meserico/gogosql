//! Grid write-back. Every change
//! runs in one transaction; an UPDATE or DELETE must affect exactly one row or everything rolls
//! back.
//!
//! The preview and the applied statements share their shape but not their text: the preview
//! writes each value as a literal for a human to read and is never executed; applying builds
//! bound commands from scratch with the engine's own placeholders.

use crate::driver::{CommandOptions, Parameter};
use crate::session::Session;
use gogosql_abstractions::{
    CancellationToken, ErrorDetail, ErrorSeverity, GgsError, GgsResult, ResultColumn, ResultSet,
    RowChange, RowChangeKind, RowChangeResult, Value, ValueKind,
};
use gogosql_sql::Dialect;

/// One value bound into a statement: its name (without sigil), the value, its column ordinal.
type BoundValue = (String, Value, usize);

/// A statement and the values bound to it, in the order they appear in the statement.
struct BuiltCommand {
    sql: String,
    parameters: Vec<BoundValue>,
}

/// How changes are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WriteOptions {
    /// UPDATE and DELETE also compare the row's other original values (optimistic concurrency):
    /// a row someone else changed since it was read matches nothing, and the write reports a
    /// conflict ([`concurrent_change`]) instead of overwriting their change.
    pub detect_concurrent_changes: bool,
}

/// What bounds a write: Stop and the command timeout of each statement (zero: none), so a
/// write waiting on a row lock another session holds can be stopped or gives up, instead of
/// holding the connection for ever.
#[derive(Debug, Clone, Copy)]
pub struct WriteLimits<'a> {
    pub cancel: &'a CancellationToken,
    pub timeout_seconds: u32,
}

impl WriteLimits<'_> {
    /// No Stop, no timeout: tests and callers without a task.
    pub fn none() -> WriteLimits<'static> {
        static NONE: std::sync::OnceLock<CancellationToken> = std::sync::OnceLock::new();
        WriteLimits {
            cancel: NONE.get_or_init(CancellationToken::none),
            timeout_seconds: 0,
        }
    }

    /// How each write statement runs: inside the write's transaction, under the timeout.
    pub fn command(&self) -> CommandOptions {
        CommandOptions {
            timeout_seconds: self.timeout_seconds,
            in_transaction: true,
            ..CommandOptions::default()
        }
    }
}

/// The error for a row that no longer matches what was read. `row` is one-based, in the order
/// of the changes.
pub fn concurrent_change(row: usize, sql: &str) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Grid_ConcurrentChange")
            .arg(row)
            .code("GGS-GRID-0002")
            .severity(ErrorSeverity::Warning)
            .remediation("Remediation_ReloadRows")
            .technical(format!(
                "The row was changed or deleted by someone else since it was read: {sql}"
            )),
    )
}

/// Whether a column's values can be compared with `=` to find the row again. Large objects,
/// documents (JSON, XML), binary data and geometric types either have no equality or one that
/// is not exact, and SQL Server's old `datetime` type does not round-trip exactly through a
/// parameter; such columns are left out of the concurrency check.
pub fn comparable(dialect: &dyn Dialect, column: &ResultColumn) -> bool {
    if column.kind == ValueKind::Bytes {
        return false;
    }
    let ty = column.engine_type_name.to_ascii_lowercase();
    let ty = ty.split('(').next().unwrap_or_default().trim();
    const NEVER: &[&str] = &[
        "json",
        "jsonb",
        "xml",
        "xmltype",
        "long",
        "long raw",
        "bfile",
        "image",
        "ntext",
        "sql_variant",
        "hierarchyid",
        "geometry",
        "geography",
        "point",
        "line",
        "lseg",
        "box",
        "path",
        "polygon",
        "circle",
        "tsvector",
        "tsquery",
        "anydata",
        "variant",
        "struct",
        "map",
        "list",
        "union",
    ];
    if NEVER.contains(&ty)
        || ty.contains("lob")
        || ty.contains("blob")
        || ty.ends_with("[]")
        || ty.starts_with('_')
        || ty.contains("binary")
        || ty.contains("bytea")
    {
        return false;
    }
    let sql_server = dialect.provider_id().0.eq_ignore_ascii_case("sqlserver");
    !(sql_server && matches!(ty, "text" | "datetime" | "timestamp" | "rowversion"))
}

/// The statements `apply` would run, with values written as literals, for the preview dialog.
/// Empty when the result cannot be edited or a change cannot be written; [`try_preview`] says why.
pub fn preview(dialect: &dyn Dialect, result: &ResultSet, changes: &[RowChange]) -> Vec<String> {
    try_preview(dialect, result, changes).unwrap_or_default()
}

/// [`preview`], failing with the reason a statement cannot be written.
pub fn try_preview(
    dialect: &dyn Dialect,
    result: &ResultSet,
    changes: &[RowChange],
) -> GgsResult<Vec<String>> {
    try_preview_with(dialect, result, changes, WriteOptions::default())
}

/// [`try_preview`] under the given options.
pub fn try_preview_with(
    dialect: &dyn Dialect,
    result: &ResultSet,
    changes: &[RowChange],
    options: WriteOptions,
) -> GgsResult<Vec<String>> {
    require(result)?;
    changes
        .iter()
        .map(|change| {
            let built = build_command(dialect, result, change, options, &|_, value| {
                dialect.format_literal(value)
            })?;
            Ok(built.sql + dialect.statement_terminator())
        })
        .collect()
}

/// Applies the grid's changes as one transaction, within Stop and the command timeout
/// (`limits`; tests pass [`WriteLimits::none`]).
pub fn apply_limited(
    session: &Session,
    result: &ResultSet,
    changes: &[RowChange],
    options: WriteOptions,
    limits: WriteLimits<'_>,
) -> GgsResult<RowChangeResult> {
    require(result)?;
    if session.descriptor().is_read_only {
        return Err(crate::errors::grid_read_only());
    }
    if changes.is_empty() {
        return Ok(RowChangeResult {
            affected_rows: 0,
            statements: Vec::new(),
        });
    }

    let dialect = session.dialect();
    let dialect = dialect.as_ref();

    // Inside the user's pending transaction the set runs in a savepoint, so a failure undoes the
    // set and never the user's own uncommitted work (see `Session::run_in_transaction`).
    // Holding the gate for the whole set: a transaction begun under a query's open reader fails,
    // or worse, on some drivers.
    let command = limits.command();
    let cancel = limits.cancel;
    session.run_in_transaction(cancel, |conn| {
        let mut affected: u64 = 0;
        let mut statements = Vec::with_capacity(changes.len());
        for (index, change) in changes.iter().enumerate() {
            // The placeholders are the engine's own: @p, :p, $p or a bare ? all appear here, and a
            // statement written with the wrong one is a syntax error on that engine.
            let built = build_command(dialect, result, change, options, &|name, _| {
                dialect.parameter_reference(name)
            })?;
            let params: Vec<Parameter> = built
                .parameters
                .iter()
                .map(|(name, value, _)| (dialect.parameter_binding_name(name), value.clone()))
                .collect();

            // No terminator: a statement sent through the driver is already one statement, and
            // Oracle rejects a trailing semicolon outright.
            // The statement's own count: a trigger's counts must not read as a moved row.
            let rows = conn.execute_counted(&built.sql, &params, &command, cancel)?;
            if options.detect_concurrent_changes
                && change.kind != RowChangeKind::Insert
                && rows == 0
            {
                return Err(concurrent_change(index + 1, &built.sql));
            }
            statements.push(built.sql);

            // A statement built from a key must touch exactly one row. Anything else means the row
            // moved under us, and committing the rest would be worse than stopping.
            // -1 is a driver saying it does not know the count: not evidence of a moved row.
            if change.kind != RowChangeKind::Insert && rows != 1 && rows != -1 {
                return Err(crate::errors::grid_row_count(
                    rows,
                    statements.last().map_or("", String::as_str),
                ));
            }
            affected += rows.max(0) as u64;
        }
        Ok(RowChangeResult {
            affected_rows: affected,
            statements,
        })
    })
}

fn require(result: &ResultSet) -> GgsResult<()> {
    if !result.identity.is_editable()
        || result
            .identity
            .qualified_name
            .as_deref()
            .is_none_or(str::is_empty)
    {
        return Err(crate::errors::grid_not_editable());
    }
    Ok(())
}

fn build_command(
    dialect: &dyn Dialect,
    result: &ResultSet,
    change: &RowChange,
    options: WriteOptions,
    write: &dyn Fn(&str, &Value) -> String,
) -> GgsResult<BuiltCommand> {
    match change.kind {
        RowChangeKind::Update => build_update(dialect, result, change, options, write),
        RowChangeKind::Insert => build_insert(dialect, result, change, write),
        RowChangeKind::Delete => build_delete(dialect, result, change, options, write),
    }
}

fn table(result: &ResultSet) -> &str {
    result
        .identity
        .qualified_name
        .as_deref()
        .unwrap_or_default()
}

fn build_update(
    dialect: &dyn Dialect,
    result: &ResultSet,
    change: &RowChange,
    options: WriteOptions,
    write: &dyn Fn(&str, &Value) -> String,
) -> GgsResult<BuiltCommand> {
    let mut parameters = Vec::new();
    let mut assignments = Vec::new();
    let identity = &result.identity;

    for (&ordinal, value) in &change.changed_values {
        // Only a column the engine traced to the table, or a key, can be assigned: a computed,
        // read-only or second copy of a column has nothing (or something already assigned) to
        // receive the value.
        if !identity.writable_ordinals.contains(&ordinal)
            && !identity.key_ordinals.contains(&ordinal)
        {
            let name = result.columns.get(ordinal).map_or("?", |c| c.name.as_str());
            return Err(crate::errors::grid_column_not_writable(name));
        }
        let name = format!("v{}", parameters.len());
        assignments.push(format!(
            "{} = {}",
            quote(dialect, result, ordinal)?,
            write(&name, value)
        ));
        parameters.push((name, value.clone(), ordinal));
    }

    if assignments.is_empty() {
        return Err(crate::errors::grid_update_needs_column());
    }

    let condition = build_where(dialect, result, change, options, &mut parameters, write)?;
    Ok(BuiltCommand {
        sql: format!(
            "UPDATE {} SET {} WHERE {condition}",
            table(result),
            assignments.join(", ")
        ),
        parameters,
    })
}

fn build_insert(
    dialect: &dyn Dialect,
    result: &ResultSet,
    change: &RowChange,
    write: &dyn Fn(&str, &Value) -> String,
) -> GgsResult<BuiltCommand> {
    let mut parameters = Vec::new();
    let mut columns = Vec::new();
    let mut placeholders = Vec::new();
    let identity = &result.identity;

    // Only columns the engine traced to the table are written: a computed or aliased column has
    // no table column to receive the value. A key the user typed a value for is written too,
    // since a natural key has no other way to be filled.
    for (&ordinal, value) in change.changed_values.iter().filter(|(o, _)| {
        identity.writable_ordinals.contains(o) || identity.key_ordinals.contains(o)
    }) {
        let name = format!("v{}", parameters.len());
        columns.push(quote(dialect, result, ordinal)?);
        placeholders.push(write(&name, value));
        parameters.push((name, value.clone(), ordinal));
    }

    if columns.is_empty() {
        return Err(crate::errors::grid_insert_needs_value());
    }

    Ok(BuiltCommand {
        sql: format!(
            "INSERT INTO {} ({}) VALUES ({})",
            table(result),
            columns.join(", "),
            placeholders.join(", ")
        ),
        parameters,
    })
}

fn build_delete(
    dialect: &dyn Dialect,
    result: &ResultSet,
    change: &RowChange,
    options: WriteOptions,
    write: &dyn Fn(&str, &Value) -> String,
) -> GgsResult<BuiltCommand> {
    let mut parameters = Vec::new();
    let condition = build_where(dialect, result, change, options, &mut parameters, write)?;
    Ok(BuiltCommand {
        sql: format!("DELETE FROM {} WHERE {condition}", table(result)),
        parameters,
    })
}

fn build_where(
    dialect: &dyn Dialect,
    result: &ResultSet,
    change: &RowChange,
    options: WriteOptions,
    parameters: &mut Vec<BoundValue>,
    write: &dyn Fn(&str, &Value) -> String,
) -> GgsResult<String> {
    let original = change
        .original_values
        .as_ref()
        .ok_or_else(crate::errors::grid_needs_original_row)?;

    let identity = &result.identity;
    let mut checked: Vec<usize> = identity.key_ordinals.clone();
    if options.detect_concurrent_changes && change.original_is_complete {
        // Every other column traced to the table, once per table column, compared with what was
        // read: a row changed since then no longer matches. A null is matched with IS NULL, so
        // the comparison is null-safe on every engine without a dialect-specific operator.
        // Base names are matched by the engine's identifier rules: `"Name"` and `name` are two
        // columns where case matters (PostgreSQL), so both are compared.
        let rules = dialect.identifier_rules();
        let mut seen: Vec<String> = checked
            .iter()
            .filter_map(|o| identity.base_column_name(*o))
            .map(|b| rules.match_key(b).into_owned())
            .collect();
        for (ordinal, column) in result.columns.iter().enumerate() {
            let Some(base) = identity.base_column_name(ordinal) else {
                continue;
            };
            let key = rules.match_key(base);
            if checked.contains(&ordinal)
                || seen.iter().any(|s| *s == *key)
                || !comparable(dialect, column)
            {
                continue;
            }
            seen.push(key.into_owned());
            checked.push(ordinal);
        }
    }

    let mut clauses = Vec::new();
    for ordinal in checked {
        let column = quote(dialect, result, ordinal)?;
        let value = original.get(ordinal).cloned().unwrap_or(Value::Null);
        if value.is_null() {
            // A null never equals anything, so a key holding one cannot be matched by equality.
            clauses.push(format!("{column} IS NULL"));
            continue;
        }
        // Parameters are numbered in the order they appear in the statement, which is what an
        // engine with positional placeholders binds them by.
        let name = format!("k{}", parameters.len());
        clauses.push(format!("{column} = {}", write(&name, &value)));
        parameters.push((name, value, ordinal));
    }

    if clauses.is_empty() {
        return Err(crate::errors::grid_needs_key());
    }
    Ok(clauses.join(" AND "))
}

/// Quotes the table's own name for one column: never the result's, since an alias names nothing
/// in the table.
fn quote(dialect: &dyn Dialect, result: &ResultSet, ordinal: usize) -> GgsResult<String> {
    let column = result
        .columns
        .get(ordinal)
        .ok_or_else(|| crate::errors::grid_no_such_column(ordinal))?;
    let name = result
        .identity
        .base_column_name(ordinal)
        .ok_or_else(|| crate::errors::grid_unknown_base_column(&column.name))?;
    Ok(dialect.quote_identifier(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(
        session: &Session,
        result: &ResultSet,
        changes: &[RowChange],
    ) -> GgsResult<RowChangeResult> {
        apply_with(session, result, changes, WriteOptions::default())
    }

    fn apply_with(
        session: &Session,
        result: &ResultSet,
        changes: &[RowChange],
        options: WriteOptions,
    ) -> GgsResult<RowChangeResult> {
        apply_limited(session, result, changes, options, WriteLimits::none())
    }
    use crate::driver::DriverResult;
    use crate::testing::{FakeProvider, TestDialect, descriptor};
    use gogosql_abstractions::{
        CancellationToken, ResultColumn, ResultEditability, ResultIdentity, RowStore,
        StatementInfo, StatementKind, ValueKind,
    };
    use std::collections::BTreeMap;
    use std::sync::Arc;

    fn people() -> ResultSet {
        ResultSet {
            statement: StatementInfo {
                index: 0,
                text: "SELECT id, name, city FROM people".into(),
                start_offset: 0,
                length: 33,
                start_line: 1,
                kind: StatementKind::Query,
            },
            elapsed: Default::default(),
            result_set_index: 0,
            columns: ["id", "name", "city"]
                .iter()
                .enumerate()
                .map(|(i, n)| ResultColumn {
                    ordinal: i,
                    name: (*n).into(),
                    engine_type_name: "TEXT".into(),
                    kind: ValueKind::Text,
                    hidden: false,
                })
                .collect(),
            rows: Arc::new(RowStore {
                rows: vec![
                    vec![
                        Value::Int(1),
                        Value::Text("Ada".into()),
                        Value::Text("London".into()),
                    ],
                    vec![
                        Value::Int(2),
                        Value::Text("Grace".into()),
                        Value::Text("New York".into()),
                    ],
                ],
                is_truncated: false,
                cursor: None,
            }),
            identity: ResultIdentity {
                reason: ResultEditability::Editable,
                qualified_name: Some("\"people\"".into()),
                schema_name: None,
                table_name: Some("people".into()),
                key_ordinals: vec![0],
                writable_ordinals: vec![1, 2],
                base_column_names: vec![
                    Some("id".into()),
                    Some("name".into()),
                    Some("city".into()),
                ],
                ..Default::default()
            },
        }
    }

    fn update(row: usize, ordinal: usize, value: Value) -> RowChange {
        RowChange {
            kind: RowChangeKind::Update,
            original_values: Some(people().rows.rows[row].clone()),
            changed_values: BTreeMap::from([(ordinal, value)]),
            original_is_complete: true,
        }
    }

    fn open(provider: &Arc<FakeProvider>) -> Session {
        let s = Session::new(provider.clone(), descriptor(false));
        s.open(&CancellationToken::none()).unwrap();
        s
    }

    #[test]
    fn the_preview_shows_the_statements_with_literals() {
        let preview = preview(
            &TestDialect,
            &people(),
            &[update(0, 2, Value::Text("Paris".into()))],
        );
        assert_eq!(
            preview,
            vec!["UPDATE \"people\" SET \"city\" = 'Paris' WHERE \"id\" = 1;".to_string()]
        );
    }

    #[test]
    fn a_previewed_value_that_reads_like_a_placeholder_is_left_alone() {
        let preview = preview(
            &TestDialect,
            &people(),
            &[update(0, 2, Value::Text("@k0".into()))],
        );
        assert!(preview[0].contains("SET \"city\" = '@k0'"));
    }

    #[test]
    fn an_aliased_column_is_written_under_its_table_name() {
        let mut result = people();
        result.columns[1].name = "who".into();
        let preview = preview(
            &TestDialect,
            &result,
            &[update(0, 1, Value::Text("Grace".into()))],
        );
        assert!(preview[0].contains("SET \"name\" = 'Grace'"));
    }

    #[test]
    fn a_result_that_cannot_be_edited_is_refused() {
        let mut result = people();
        result.identity = ResultIdentity::not_editable(ResultEditability::NoKey);
        assert!(try_preview(&TestDialect, &result, &[update(0, 1, Value::Null)]).is_err());
        let provider = FakeProvider::new();
        let session = open(&provider);
        assert!(apply(&session, &result, &[update(0, 1, Value::Null)]).is_err());
        assert!(provider.server.log().is_empty());
    }

    #[test]
    fn insert_delete_and_null_keys() {
        let insert = RowChange {
            kind: RowChangeKind::Insert,
            original_values: None,
            changed_values: BTreeMap::from([(0, Value::Int(3)), (1, Value::Text("Alan".into()))]),
            original_is_complete: true,
        };
        let delete = RowChange {
            kind: RowChangeKind::Delete,
            original_values: Some(vec![Value::Null, Value::Null, Value::Null]),
            changed_values: BTreeMap::new(),
            original_is_complete: true,
        };
        let p = preview(&TestDialect, &people(), &[insert, delete]);
        assert_eq!(
            p[0],
            "INSERT INTO \"people\" (\"id\", \"name\") VALUES (3, 'Alan');"
        );
        assert_eq!(p[1], "DELETE FROM \"people\" WHERE \"id\" IS NULL;");
    }

    #[test]
    fn values_are_bound_with_the_dialects_names() {
        let provider = FakeProvider::new();
        let session = open(&provider);
        let applied = apply(
            &session,
            &people(),
            &[update(
                0,
                2,
                Value::Text("Robert'); DROP TABLE people;--".into()),
            )],
        )
        .unwrap();
        assert_eq!(applied.affected_rows, 1);
        assert_eq!(
            applied.statements,
            vec!["UPDATE \"people\" SET \"city\" = @v0 WHERE \"id\" = @k1".to_string()]
        );
        let params = provider.server.params.lock().last().cloned().unwrap();
        assert_eq!(
            params[0],
            (
                "@v0".to_string(),
                Value::Text("Robert'); DROP TABLE people;--".into())
            )
        );
        assert_eq!(params[1], ("@k1".to_string(), Value::Int(1)));
        assert_eq!(
            provider.server.log().first().map(String::as_str),
            Some("BEGIN")
        );
        assert_eq!(
            provider.server.log().last().map(String::as_str),
            Some("COMMIT")
        );
    }

    #[test]
    fn zero_rows_affected_rolls_everything_back() {
        let provider = FakeProvider::new();
        let session = open(&provider);
        provider.server.respond(|sql, _| {
            Ok((
                vec![DriverResult::Affected(
                    if sql.contains("k1") && sql.contains("city") {
                        1
                    } else {
                        0
                    },
                )],
                vec![],
            ))
        });
        let error = apply(
            &session,
            &people(),
            &[
                update(0, 2, Value::Text("Paris".into())),
                update(1, 1, Value::Text("Hopper".into())),
            ],
        )
        .unwrap_err();
        assert!(error.to_string().contains("affected 0"));
        let log = provider.server.log();
        assert_eq!(log.last().map(String::as_str), Some("ROLLBACK"));
        assert!(!log.contains(&"COMMIT".to_string()));
    }

    const DETECT: WriteOptions = WriteOptions {
        detect_concurrent_changes: true,
    };

    #[test]
    fn concurrency_compares_every_original_value_null_safely() {
        let mut result = people();
        result.rows = Arc::new(RowStore {
            rows: vec![vec![
                Value::Int(1),
                Value::Null,
                Value::Text("London".into()),
            ]],
            is_truncated: false,
            cursor: None,
        });
        let change = RowChange {
            kind: RowChangeKind::Update,
            original_values: Some(result.rows.rows[0].clone()),
            changed_values: BTreeMap::from([(2, Value::Text("Paris".into()))]),
            original_is_complete: true,
        };
        let p =
            try_preview_with(&TestDialect, &result, std::slice::from_ref(&change), DETECT).unwrap();
        assert_eq!(
            p[0],
            "UPDATE \"people\" SET \"city\" = 'Paris' WHERE \"id\" = 1 AND \"name\" IS NULL \
             AND \"city\" = 'London';"
        );
        // Off, or with an incomplete original row, only the key is compared.
        let off = try_preview(&TestDialect, &result, std::slice::from_ref(&change)).unwrap();
        assert!(off[0].ends_with("WHERE \"id\" = 1;"));
        let partial = RowChange {
            original_is_complete: false,
            ..change
        };
        let p = try_preview_with(&TestDialect, &result, &[partial], DETECT).unwrap();
        assert!(p[0].ends_with("WHERE \"id\" = 1;"));
    }

    /// The test dialect, matching identifiers exactly as PostgreSQL does.
    struct CaseSensitive;

    impl Dialect for CaseSensitive {
        fn provider_id(&self) -> gogosql_abstractions::ProviderId {
            TestDialect.provider_id()
        }
        fn splitter_options(&self) -> &gogosql_abstractions::SplitterOptions {
            TestDialect.splitter_options()
        }
        fn keywords(&self) -> &[&'static str] {
            TestDialect.keywords()
        }
        fn ddl(&self) -> &dyn gogosql_sql::DdlGenerator {
            TestDialect.ddl()
        }
        fn identifier_rules(&self) -> gogosql_sql::identifiers::IdentifierRules {
            gogosql_sql::identifiers::IdentifierRules::FOLD_LOWER
        }
    }

    #[test]
    fn concurrency_compares_columns_differing_only_in_case_where_case_matters() {
        let mut result = people();
        result.columns[2].name = "Name".into();
        result.identity.base_column_names[2] = Some("Name".into());
        let delete = RowChange {
            kind: RowChangeKind::Delete,
            original_values: Some(result.rows.rows[0].clone()),
            changed_values: BTreeMap::new(),
            original_is_complete: true,
        };
        let exact = try_preview_with(
            &CaseSensitive,
            &result,
            std::slice::from_ref(&delete),
            DETECT,
        )
        .unwrap();
        assert!(exact[0].contains("\"name\" = 'Ada'") && exact[0].contains("\"Name\" = 'London'"));
        // Where names match whatever their case, they are one column, compared once.
        let folded = try_preview_with(&TestDialect, &result, &[delete], DETECT).unwrap();
        assert!(!folded[0].contains("\"Name\""));
    }

    #[test]
    fn concurrency_skips_columns_that_cannot_be_compared() {
        let mut result = people();
        result.columns[1].engine_type_name = "jsonb".into();
        result.columns[2].kind = ValueKind::Bytes;
        let delete = RowChange {
            kind: RowChangeKind::Delete,
            original_values: Some(result.rows.rows[0].clone()),
            changed_values: BTreeMap::new(),
            original_is_complete: true,
        };
        let p = try_preview_with(&TestDialect, &result, &[delete], DETECT).unwrap();
        assert_eq!(p[0], "DELETE FROM \"people\" WHERE \"id\" = 1;");
    }

    #[test]
    fn comparable_types() {
        let col = |ty: &str, kind| ResultColumn {
            ordinal: 0,
            name: "c".into(),
            engine_type_name: ty.into(),
            kind,
            hidden: false,
        };
        for ty in [
            "CLOB", "NCLOB", "BLOB", "xml", "XMLTYPE", "json", "LONG", "int4[]", "_int4",
        ] {
            assert!(!comparable(&TestDialect, &col(ty, ValueKind::Text)), "{ty}");
        }
        for ty in [
            "VARCHAR2(20)",
            "integer",
            "text",
            "NUMBER(10,2)",
            "timestamp",
            "uuid",
        ] {
            assert!(comparable(&TestDialect, &col(ty, ValueKind::Text)), "{ty}");
        }
        assert!(!comparable(&TestDialect, &col("bytea", ValueKind::Bytes)));
    }

    #[test]
    fn a_row_changed_by_someone_else_is_a_conflict() {
        let provider = FakeProvider::new();
        let session = open(&provider);
        provider
            .server
            .respond(|_, _| Ok((vec![DriverResult::Affected(0)], vec![])));
        let error = apply_with(
            &session,
            &people(),
            &[update(0, 2, Value::Text("Paris".into()))],
            DETECT,
        )
        .unwrap_err();
        match error {
            GgsError::Detailed(detail) => {
                assert_eq!(detail.message_key, "Grid_ConcurrentChange");
                assert_eq!(detail.message_arguments, ["1"]);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            provider.server.log().last().map(String::as_str),
            Some("ROLLBACK")
        );
    }

    #[test]
    fn two_rows_affected_rolls_everything_back() {
        let provider = FakeProvider::new();
        let session = open(&provider);
        provider
            .server
            .respond(|_, _| Ok((vec![DriverResult::Affected(2)], vec![])));
        assert!(
            apply(
                &session,
                &people(),
                &[update(0, 2, Value::Text("Paris".into()))]
            )
            .is_err()
        );
        assert_eq!(
            provider.server.log().last().map(String::as_str),
            Some("ROLLBACK")
        );
    }

    #[test]
    fn applying_nothing_runs_nothing() {
        let provider = FakeProvider::new();
        let session = open(&provider);
        let applied = apply(&session, &people(), &[]).unwrap();
        assert_eq!(applied.affected_rows, 0);
        assert!(provider.server.log().is_empty());
    }

    #[test]
    fn a_read_only_connection_is_refused() {
        let provider = FakeProvider::new();
        let session = Session::new(provider.clone(), descriptor(true));
        session.open(&CancellationToken::none()).unwrap();
        assert!(apply(&session, &people(), &[update(0, 2, Value::Null)]).is_err());
        assert!(provider.server.log().is_empty());
    }

    #[test]
    fn a_column_that_is_not_writable_is_refused() {
        let mut result = people();
        result.identity.writable_ordinals = vec![1];
        assert!(try_preview(&TestDialect, &result, &[update(0, 2, Value::Null)]).is_err());
    }

    #[test]
    fn in_manual_commit_mode_the_write_joins_the_pending_transaction() {
        let provider = FakeProvider::new();
        let session = open(&provider);
        session.set_auto_commit(false).unwrap();
        apply(
            &session,
            &people(),
            &[update(0, 2, Value::Text("Paris".into()))],
        )
        .unwrap();
        assert!(session.has_pending_transaction());
        assert!(!provider.server.log().contains(&"COMMIT".to_string()));
        session.commit().unwrap();
        assert!(!session.has_pending_transaction());
        assert_eq!(
            provider.server.log().last().map(String::as_str),
            Some("COMMIT")
        );
    }

    fn pending_delete(provider: &Arc<FakeProvider>) -> Session {
        let session = open(provider);
        session.set_auto_commit(false).unwrap();
        let statement = StatementInfo {
            index: 0,
            text: "DELETE FROM pets".into(),
            start_offset: 0,
            length: 16,
            start_line: 1,
            kind: StatementKind::DataModification,
        };
        session
            .execute(
                &gogosql_abstractions::ExecutionRequest {
                    repeats: Vec::new(),
                    statements: vec![statement],
                    options: Default::default(),
                },
                &gogosql_abstractions::NullTaskContext,
                &CancellationToken::none(),
                &mut |_| {},
            )
            .unwrap();
        assert!(session.has_pending_transaction());
        session
    }

    #[test]
    fn a_failed_write_in_a_pending_transaction_keeps_the_users_work() {
        let provider = FakeProvider::new();
        let session = pending_delete(&provider);
        provider.server.respond(|sql, _| {
            Ok((
                vec![DriverResult::Affected(if sql.starts_with("UPDATE") {
                    0
                } else {
                    1
                })],
                vec![],
            ))
        });
        assert!(
            apply(
                &session,
                &people(),
                &[update(0, 2, Value::Text("Paris".into()))]
            )
            .is_err()
        );
        let log = provider.server.log();
        assert_eq!(
            &log[log.len() - 4..],
            &[
                "SAVEPOINT ggs_write".to_string(),
                "UPDATE \"people\" SET \"city\" = @v0 WHERE \"id\" = @k1".to_string(),
                "ROLLBACK TO SAVEPOINT ggs_write".to_string(),
                "RELEASE SAVEPOINT ggs_write".to_string(),
            ]
        );
        assert!(!log.contains(&"ROLLBACK".to_string()));
        assert!(log.contains(&"DELETE FROM pets".to_string()));
        assert!(session.has_pending_transaction());
    }

    #[test]
    fn a_failed_rollback_to_the_savepoint_is_reported() {
        let provider = FakeProvider::new();
        let session = pending_delete(&provider);
        provider.server.respond(|sql, _| {
            if sql.starts_with("ROLLBACK TO") {
                return Err(gogosql_abstractions::GgsError::database("savepoint gone"));
            }
            Ok((
                vec![DriverResult::Affected(if sql.starts_with("UPDATE") {
                    0
                } else {
                    1
                })],
                vec![],
            ))
        });
        let error = apply(
            &session,
            &people(),
            &[update(0, 2, Value::Text("Paris".into()))],
        )
        .unwrap_err();
        assert!(error.to_string().contains("savepoint gone"), "{error}");
        assert!(session.has_pending_transaction());
    }

    #[test]
    fn an_unknown_row_count_is_not_a_moved_row() {
        let provider = FakeProvider::new();
        let session = open(&provider);
        provider
            .server
            .respond(|_, _| Ok((vec![DriverResult::Affected(-1)], vec![])));
        apply(
            &session,
            &people(),
            &[update(0, 2, Value::Text("Paris".into()))],
        )
        .unwrap();
    }

    #[test]
    fn a_successful_write_in_a_pending_transaction_releases_its_savepoint() {
        let provider = FakeProvider::new();
        let session = pending_delete(&provider);
        apply(
            &session,
            &people(),
            &[update(0, 2, Value::Text("Paris".into()))],
        )
        .unwrap();
        assert_eq!(
            provider.server.log().last().map(String::as_str),
            Some("RELEASE SAVEPOINT ggs_write")
        );
        assert!(session.has_pending_transaction());
    }

    #[test]
    fn without_savepoints_a_write_in_a_pending_transaction_is_refused() {
        let provider = FakeProvider::new();
        let session = pending_delete(&provider);
        provider
            .server
            .savepoints
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let before = provider.server.log().len();
        let error = apply(
            &session,
            &people(),
            &[update(0, 2, Value::Text("Paris".into()))],
        )
        .unwrap_err();
        let gogosql_abstractions::GgsError::Detailed(detail) = error else {
            panic!("expected a described error")
        };
        assert_eq!(detail.message_key, "Grid_CommitPendingFirst");
        assert_eq!(
            detail.remediation_keys,
            vec!["Remediation_CommitOrRollBackFirst".to_string()]
        );
        assert_eq!(provider.server.log().len(), before);
        assert!(session.has_pending_transaction());
    }
}
