//! DDL for PostgreSQL, which follows the standard closely;
//! only comments need a statement of their own, and this engine does have one.

use gogosql_abstractions::{ColumnDefinition, DdlLimitation, ForeignKeyMatch, TableDefinition};
use gogosql_sql::ddl::ansi;
use gogosql_sql::{DdlGenerator, Dialect};

pub const COLUMN_TYPES: &[&str] = &[
    "text",
    "varchar(255)",
    "char(1)",
    "smallint",
    "integer",
    "bigint",
    "numeric",
    "numeric(18, 2)",
    "real",
    "double precision",
    "boolean",
    "date",
    "time",
    "timestamp",
    "timestamptz",
    "interval",
    "uuid",
    "json",
    "jsonb",
    "bytea",
];

/// Template Method: the standard generator with PostgreSQL's column comment statement.
#[derive(Default)]
pub struct PostgreSqlDdlGenerator;

impl PostgreSqlDdlGenerator {
    pub fn new() -> Self {
        Self
    }
}

impl DdlGenerator for PostgreSqlDdlGenerator {
    fn column_types(&self) -> &[&'static str] {
        COLUMN_TYPES
    }

    /// A collation is an identifier (`"C"`, `"en_US.utf8"`), quoted so its case and dots
    /// survive; a name already quoted (a schema-qualified one) is written as typed.
    fn collate_clause(&self, dialect: &dyn Dialect, collation: &str) -> String {
        if collation.starts_with('"') {
            format!(" COLLATE {collation}")
        } else {
            format!(" COLLATE {}", dialect.quote_identifier(collation))
        }
    }

    /// Read from pg_constraint (condeferrable, condeferred).
    fn foreign_key_deferral_unsupported(&self) -> Option<&'static str> {
        None
    }

    /// Read from pg_constraint (confmatchtype). PostgreSQL parses `MATCH PARTIAL` but refuses
    /// it (SQLSTATE 0A000), so only SIMPLE and FULL are offered.
    fn foreign_key_matches(&self) -> &'static [ForeignKeyMatch] {
        &[ForeignKeyMatch::Simple, ForeignKeyMatch::Full]
    }

    /// A NULL comment removes it.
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

    fn append_comments(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        _limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
    ) {
        ansi::append_comment_on_column_statements(self, dialect, statements, table);
    }
}

#[cfg(test)]
mod tests {
    use crate::PostgreSqlDialect;
    use gogosql_abstractions::{ColumnDefinition, ColumnIdentity, TableDefinition};
    use gogosql_sql::Dialect;

    fn sample() -> TableDefinition {
        let mut id = ColumnDefinition::new("id", "bigint");
        id.is_nullable = false;
        id.is_primary_key = true;
        let mut name = ColumnDefinition::new("name", "text");
        name.is_nullable = false;
        TableDefinition {
            name: "person".into(),
            columns: vec![id, name],
            ..Default::default()
        }
    }

    /// PostgreSQL refuses MATCH PARTIAL: it is reported, never written; FULL is written.
    #[test]
    fn match_partial_is_a_limitation_and_full_is_written() {
        use gogosql_abstractions::{ForeignKeyDefinition, ForeignKeyMatch};
        let d = PostgreSqlDialect::instance();
        let mut table = sample();
        let key = |match_kind| ForeignKeyDefinition {
            name: "fk".into(),
            columns: vec!["id".into()],
            referenced_table: "other".into(),
            referenced_columns: vec!["id".into()],
            match_kind,
            ..Default::default()
        };
        table.foreign_keys = vec![key(ForeignKeyMatch::Partial)];
        let script = d.ddl().generate_create(d.as_ref(), &table);
        assert!(!script.to_script().contains("MATCH"));
        assert!(
            script
                .limitations
                .iter()
                .any(|l| l.message_key == "Designer_MatchKindUnsupported")
        );
        table.foreign_keys = vec![key(ForeignKeyMatch::Full)];
        let script = d.ddl().generate_create(d.as_ref(), &table);
        assert!(script.to_script().contains("MATCH FULL"));
        assert!(script.limitations.is_empty());
    }

    #[test]
    fn a_column_comment_is_its_own_statement() {
        let d = PostgreSqlDialect::instance();
        let mut table = sample();
        table.columns[1].comment = Some("the name".into());
        let script = d.ddl().generate_create(d.as_ref(), &table);
        assert_eq!(script.statements.len(), 2);
        assert_eq!(
            script.statements[1],
            "COMMENT ON COLUMN \"person\".\"name\" IS 'the name';"
        );
        assert!(script.limitations.is_empty());
    }

    #[test]
    fn numbering_is_a_standard_identity() {
        let d = PostgreSqlDialect::instance();
        let mut table = sample();
        table.columns[0].identity = Some(ColumnIdentity {
            always: false,
            ..Default::default()
        });
        assert!(
            d.ddl()
                .generate_create(d.as_ref(), &table)
                .to_script()
                .contains("GENERATED BY DEFAULT AS IDENTITY")
        );
        assert!(!d.ddl().auto_increment_needs_primary_key());
    }

    #[test]
    fn a_cleared_comment_is_removed() {
        let d = PostgreSqlDialect::instance();
        let mut original = sample();
        for c in &mut original.columns {
            c.original_name = Some(c.name.clone());
        }
        original.columns[1].comment = Some("old".into());
        let mut modified = original.clone();
        modified.columns[1].comment = None;
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(
            script.statements,
            vec!["COMMENT ON COLUMN \"person\".\"name\" IS NULL;".to_string()]
        );
        assert!(script.limitations.is_empty());
    }

    #[test]
    fn a_collation_is_quoted_and_altered_with_the_type() {
        let d = PostgreSqlDialect::instance();
        let mut original = sample();
        for c in &mut original.columns {
            c.original_name = Some(c.name.clone());
        }
        original.columns[1].collation = Some("C".into());
        let create = d.ddl().generate_create(d.as_ref(), &original);
        assert!(
            create.statements[0].contains("\"name\" text COLLATE \"C\" NOT NULL"),
            "{:?}",
            create.statements
        );
        let mut modified = original.clone();
        modified.columns[1].collation = Some("en_US.utf8".into());
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(
            script.statements,
            ["ALTER TABLE \"person\" ALTER COLUMN \"name\" TYPE text COLLATE \"en_US.utf8\";"]
        );
        modified.columns[1].collation = None;
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert!(script.statements[0].ends_with("TYPE text COLLATE \"default\";"));
        let mut added = original.clone();
        let mut note = ColumnDefinition::new("note", "text");
        note.collation = Some("\"s\".\"mine\"".into());
        added.columns.push(note);
        let script = d.ddl().generate_alter(d.as_ref(), &original, &added);
        assert!(script.statements[0].contains("ADD COLUMN \"note\" text COLLATE \"s\".\"mine\""));
    }
}
