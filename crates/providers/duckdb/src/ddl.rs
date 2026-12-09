//! DDL for DuckDB, which follows the standard shape PostgreSQL set.

use gogosql_abstractions::{
    ColumnDefinition, ColumnIdentity, DdlLimitation, DdlScript, ForeignKeyDefinition,
    TableDefinition,
};
use gogosql_sql::ddl::ansi;
use gogosql_sql::{DdlGenerator, Dialect};

/// Types offered by the designer.
pub const COLUMN_TYPES: &[&str] = &[
    "VARCHAR",
    "TEXT",
    "TINYINT",
    "SMALLINT",
    "INTEGER",
    "BIGINT",
    "HUGEINT",
    "DECIMAL(18, 2)",
    "DECIMAL(38, 10)",
    "REAL",
    "DOUBLE",
    "BOOLEAN",
    "DATE",
    "TIME",
    "TIMESTAMP",
    "TIMESTAMPTZ",
    "INTERVAL",
    "UUID",
    "BLOB",
    "JSON",
];

/// Template Method: overrides only the hooks where DuckDB differs from the ANSI generator.
#[derive(Default)]
pub struct DuckDbDdlGenerator;

/// The bare name of the sequence a numbered column draws from.
fn sequence_base_name(table: &TableDefinition, column: &ColumnDefinition) -> String {
    format!("{}_{}_seq", table.name, column.name)
}

/// The name of the sequence, qualified by the table's schema where it has one.
pub fn sequence_name(table: &TableDefinition, column: &ColumnDefinition) -> String {
    match table.schema_name.as_deref().filter(|s| !s.is_empty()) {
        Some(schema) => format!("{schema}.{}", sequence_base_name(table, column)),
        None => sequence_base_name(table, column),
    }
}

/// The sequence's name quoted as an identifier, qualified by the table's schema where it has one.
fn quoted_sequence_name(
    dialect: &dyn Dialect,
    table: &TableDefinition,
    column: &ColumnDefinition,
) -> String {
    let base = dialect.quote_identifier(&sequence_base_name(table, column));
    match table.schema_name.as_deref().filter(|s| !s.is_empty()) {
        Some(schema) => format!("{}.{base}", dialect.quote_identifier(schema)),
        None => base,
    }
}

/// The default that numbers a column: nextval of its sequence. The name is passed as a string
/// literal that holds the quoted identifier, so a quote, dot or space in a name survives.
pub fn nextval_default(
    dialect: &dyn Dialect,
    table: &TableDefinition,
    column: &ColumnDefinition,
) -> String {
    format!(
        "nextval('{}')",
        quoted_sequence_name(dialect, table, column).replace('\'', "''")
    )
}

fn create_sequence_statement(
    dialect: &dyn Dialect,
    table: &TableDefinition,
    column: &ColumnDefinition,
) -> String {
    let identity = column.identity.clone().unwrap_or_default();
    let name = quoted_sequence_name(dialect, table, column);
    format!(
        "CREATE SEQUENCE IF NOT EXISTS {name} START {} INCREMENT {};",
        identity.seed.unwrap_or(1),
        identity.increment.unwrap_or(1)
    )
}

impl DuckDbDdlGenerator {
    /// The rebuild of the table alone, in its own transaction.
    fn rebuild_alone(
        &self,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) -> DdlScript {
        let mut rewritten = modified.clone();
        let mut sequences = Vec::new();
        let mut limitations = Vec::new();
        for column in rewritten
            .columns
            .iter_mut()
            .filter(|c| c.identity.is_some())
        {
            let loaded = column.original_name.as_deref().unwrap_or(&column.name);
            let existing = original
                .columns
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(loaded))
                .and_then(|c| c.default_expression.clone())
                .filter(|d| d.to_ascii_lowercase().contains("nextval("));
            column.default_expression = Some(match existing {
                Some(default) => default,
                None => {
                    sequences.push(create_sequence_statement(dialect, modified, column));
                    limitations.push(DdlLimitation::new(
                        "Ddl_AutoIncrementSequence",
                        &[&column.name, &sequence_name(modified, column)],
                    ));
                    nextval_default(dialect, modified, column)
                }
            });
            column.identity = None;
        }
        let mut script = ansi::rebuild_table(self, dialect, original, &rewritten, false);
        if !sequences.is_empty() {
            let at = script
                .statements
                .iter()
                .position(|s| s == "BEGIN TRANSACTION;")
                .map_or(0, |p| p + 1);
            script.statements.splice(at..at, sequences);
            script.limitations.extend(limitations);
        }
        script
    }
}

impl DdlGenerator for DuckDbDdlGenerator {
    /// DuckDB takes CHECK and UNIQUE constraints only in CREATE TABLE.
    fn supports_constraint_changes(&self) -> bool {
        false
    }

    /// DuckDB can add or drop a foreign key only by rebuilding the table, as with CHECK and
    /// UNIQUE constraints.
    fn generate_alter(
        &self,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) -> DdlScript {
        if gogosql_sql::ddl::foreign_keys_differ(original, modified)
            && let Some(script) = self.rebuild_table(dialect, original, modified)
        {
            return script;
        }
        ansi::generate_alter(self, dialect, original, modified)
    }

    /// A constraint change rebuilds the table (create, copy, drop, rename) in a transaction.
    ///
    /// A numbered column keeps drawing from the sequence it already uses; one numbered by the
    /// change gets the sequence named after the table, not after the temporary copy. DuckDB
    /// refuses to drop a table other tables reference and cannot drop their keys, so those
    /// tables (and the ones referencing them, down the chain) are rebuilt too: see
    /// [`cascade_rebuild`]. Without their designs (a definition not read from the catalogue)
    /// the script is refused before it starts rather than failing midway.
    fn rebuild_table(
        &self,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) -> Option<DdlScript> {
        let dependents = &original.dependents;
        if dependents.referencing_definitions.is_empty() {
            if !dependents.referencing_tables.is_empty() {
                return Some(DdlScript {
                    statements: Vec::new(),
                    limitations: vec![DdlLimitation::new(
                        "Ddl_RebuildReferencedTable",
                        &[&modified.name, &dependents.referencing_tables.join(", ")],
                    )],
                    atomic: false,
                });
            }
            return Some(self.rebuild_alone(dialect, original, modified));
        }
        Some(cascade_rebuild(self, dialect, original, modified))
    }

    /// DuckDB has no ALTER for a column's collation: a change rebuilds the table, as a
    /// constraint change does.
    fn needs_rebuild(&self, original: &TableDefinition, modified: &TableDefinition) -> bool {
        gogosql_sql::ddl::constraints_differ(original, modified)
            || gogosql_sql::ddl::column_sources(original, modified)
                .iter()
                .zip(&modified.columns)
                .any(|(before, after)| {
                    before.is_some_and(|b| gogosql_sql::ddl::collations_differ(b, after))
                })
    }

    /// DuckDB numbers through sequences, with no identity options on the column.
    fn supports_identity_options(&self) -> bool {
        false
    }

    /// DuckDB's generated columns are only VIRTUAL.
    fn supports_computed_storage_choice(&self) -> bool {
        false
    }

    fn column_types(&self) -> &[&'static str] {
        COLUMN_TYPES
    }

    /// DuckDB has no IDENTITY — it answers "Constraint not implemented" — so a numbered column
    /// draws its values from a sequence of its own, created just before the table.
    fn generate_create(&self, dialect: &dyn Dialect, table: &TableDefinition) -> DdlScript {
        let numbered: Vec<&ColumnDefinition> = table
            .columns
            .iter()
            .filter(|c| c.identity.is_some())
            .collect();
        if numbered.is_empty() {
            return ansi::generate_create(self, dialect, table);
        }

        let mut rewritten = table.clone();
        for column in rewritten
            .columns
            .iter_mut()
            .filter(|c| c.identity.is_some())
        {
            column.default_expression = Some(nextval_default(dialect, table, column));
            column.identity = None;
        }
        let written = ansi::generate_create(self, dialect, &rewritten);

        let mut statements = Vec::new();
        let mut limitations = written.limitations;
        for column in numbered {
            statements.push(create_sequence_statement(dialect, table, column));
            // The sequence is an object of its own: dropping the table leaves it behind, and the
            // user is the only one who can decide whether that matters.
            limitations.push(DdlLimitation::new(
                "Ddl_AutoIncrementSequence",
                &[&column.name, &sequence_name(table, column)],
            ));
        }
        statements.extend(written.statements);
        DdlScript {
            statements,
            limitations,
            atomic: false,
        }
    }

    /// DuckDB removes a column comment by setting it to NULL.
    fn append_comment_removal(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        _limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        _before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        statements.push(ansi::comment_on_column_statement(
            self,
            dialect,
            table,
            &after.name,
            "NULL",
        ));
    }

    /// DuckDB has the standard `COMMENT ON COLUMN` statement.
    fn append_comments(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        _limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
    ) {
        ansi::append_comment_on_column_statements(self, dialect, statements, table);
    }

    /// The numbering is the column's default here, so the clause itself says nothing.
    fn identity_clause(&self, _dialect: &dyn Dialect, _identity: &ColumnIdentity) -> String {
        String::new()
    }

    /// DuckDB adds a column without constraints only ("Adding columns with constraints not yet
    /// supported"), so a NOT NULL column is added and then made NOT NULL in a second statement.
    fn append_add_column(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        column: &ColumnDefinition,
    ) {
        // A numbered column is added as one drawing its default from a sequence of its own,
        // created first, just as generate_create does.
        if column.identity.is_some() {
            statements.push(create_sequence_statement(dialect, table, column));
            limitations.push(DdlLimitation::new(
                "Ddl_AutoIncrementSequence",
                &[&column.name, &sequence_name(table, column)],
            ));
            let mut numbered = column.clone();
            numbered.identity = None;
            numbered.default_expression = Some(nextval_default(dialect, table, column));
            self.append_add_column(dialect, statements, limitations, table, &numbered);
            return;
        }
        if column.is_nullable && !column.is_primary_key {
            ansi::append_add_column(self, dialect, statements, limitations, table, column);
            return;
        }
        if column
            .default_expression
            .as_deref()
            .is_none_or(|d| d.trim().is_empty())
        {
            limitations.push(DdlLimitation::new(
                "Ddl_NotNullColumnNeedsDefault",
                &[&column.name],
            ));
        }
        let mut loose = column.clone();
        loose.is_nullable = true;
        loose.is_primary_key = false;
        let table_name = self.qualified_name(dialect, table);
        statements.push(format!(
            "ALTER TABLE {table_name} ADD COLUMN {};",
            self.column_clause(dialect, &loose)
        ));
        statements.push(format!(
            "ALTER TABLE {table_name} ALTER COLUMN {} SET NOT NULL;",
            dialect.quote_identifier(&column.name)
        ));
    }
}

fn table_key(table: &TableDefinition) -> (String, String) {
    (
        table
            .schema_name
            .as_deref()
            .unwrap_or("main")
            .to_lowercase(),
        table.name.to_lowercase(),
    )
}

/// Whether `foreign_key` (declared in a table of `schema`) points at `table`.
fn references(
    foreign_key: &ForeignKeyDefinition,
    schema: Option<&str>,
    table: &TableDefinition,
) -> bool {
    let target_schema = foreign_key
        .referenced_schema
        .as_deref()
        .or(schema)
        .unwrap_or("main");
    foreign_key
        .referenced_table
        .eq_ignore_ascii_case(&table.name)
        && target_schema.eq_ignore_ascii_case(table.schema_name.as_deref().unwrap_or("main"))
}

/// Every table referencing `table`, down the chain, once each.
fn collect_dependents(table: &TableDefinition, into: &mut Vec<TableDefinition>) {
    for dependent in &table.dependents.referencing_definitions {
        if !into.iter().any(|t| table_key(t) == table_key(dependent)) {
            into.push(dependent.clone());
            collect_dependents(dependent, into);
        }
    }
}

/// Orders tables so each comes after the ones of the set it references.
fn creation_order(mut tables: Vec<TableDefinition>) -> Vec<TableDefinition> {
    let mut ordered: Vec<TableDefinition> = Vec::new();
    while !tables.is_empty() {
        let ready = tables
            .iter()
            .position(|t| {
                t.foreign_keys.iter().all(|fk| {
                    tables.iter().all(|other| {
                        table_key(other) == table_key(t)
                            || !references(fk, t.schema_name.as_deref(), other)
                    })
                })
            })
            // A cycle cannot be made in DuckDB; should one appear, keep the order as read.
            .unwrap_or(0);
        ordered.push(tables.remove(ready));
    }
    ordered
}

/// The rebuild of a table other tables reference, as one transaction: the referencing tables
/// (down the chain) are copied to temporary tables and dropped, the table is rebuilt, then they
/// are created again — keys, constraints, indexes and defaults (their sequences are kept, as
/// dropping a table leaves them) — and refilled. DuckDB binds a view only when it is read, so
/// the views over them need no care. A key pointing at a renamed table or column follows the rename.
pub fn cascade_rebuild(
    g: &DuckDbDdlGenerator,
    dialect: &dyn Dialect,
    original: &TableDefinition,
    modified: &TableDefinition,
) -> DdlScript {
    let mut dependents = Vec::new();
    collect_dependents(original, &mut dependents);
    let dependents = creation_order(dependents);

    // The table's own rebuild, without its transaction, which wraps everything here.
    let mut alone_original = original.clone();
    alone_original.dependents.referencing_tables.clear();
    alone_original.dependents.referencing_definitions.clear();
    let alone = g.rebuild_alone(dialect, &alone_original, modified);
    if alone.statements.is_empty() {
        return alone;
    }
    let mut limitations = alone.limitations;
    limitations.push(DdlLimitation::new(
        "Ddl_RebuildCascade",
        &[
            &modified.name,
            &dependents
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        ],
    ));

    let keep = |i: usize| dialect.quote_identifier(&format!("ggs_keep_{}", i + 1));
    let mut statements = vec!["BEGIN TRANSACTION;".to_string()];
    for (i, table) in dependents.iter().enumerate() {
        statements.push(format!(
            "CREATE TEMPORARY TABLE {} AS SELECT * FROM {};",
            keep(i),
            g.qualified_name(dialect, table)
        ));
    }
    for table in dependents.iter().rev() {
        statements.push(format!("DROP TABLE {};", g.qualified_name(dialect, table)));
    }
    statements.extend(
        alone
            .statements
            .into_iter()
            .filter(|s| s != "BEGIN TRANSACTION;" && s != "COMMIT;"),
    );

    // Renames of the rebuilt table's columns, for the keys pointing at them.
    let renamed = |column: &str| -> String {
        modified
            .columns
            .iter()
            .find(|c| {
                c.original_name
                    .as_deref()
                    .is_some_and(|o| o.eq_ignore_ascii_case(column))
            })
            .map_or_else(|| column.to_string(), |c| c.name.clone())
    };
    for (i, table) in dependents.iter().enumerate() {
        let mut table = table.clone();
        let schema = table.schema_name.clone();
        for foreign_key in &mut table.foreign_keys {
            if references(foreign_key, schema.as_deref(), original) {
                foreign_key.referenced_table = modified.name.clone();
                foreign_key.referenced_columns = foreign_key
                    .referenced_columns
                    .iter()
                    .map(|c| renamed(c))
                    .collect();
            }
        }
        // The indexes come from the statements DuckDB kept, so expression indexes survive.
        let bare = TableDefinition {
            indexes: Vec::new(),
            ..table.clone()
        };
        let created = g.generate_create(dialect, &bare);
        limitations.extend(created.limitations);
        statements.extend(created.statements);
        let indexes = ansi::recreate_indexes(g, dialect, &table, &table, &mut limitations);
        let columns: Vec<String> = table
            .columns
            .iter()
            .filter(|c| c.computed_expression.is_none())
            .map(|c| dialect.quote_identifier(&c.name))
            .collect();
        statements.push(format!(
            "INSERT INTO {} ({})\nSELECT {}\nFROM {};",
            g.qualified_name(dialect, &table),
            columns.join(", "),
            columns.join(", "),
            keep(i)
        ));
        statements.push(format!("DROP TABLE {};", keep(i)));
        statements.extend(indexes);
    }
    statements.push("COMMIT;".to_string());
    DdlScript {
        statements,
        limitations,
        atomic: true,
    }
}
