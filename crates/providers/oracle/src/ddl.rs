//! DDL for Oracle, which wraps a column change in parentheses,
//! omits the `COLUMN` keyword when adding, and carries comments in their own statement.

use gogosql_abstractions::{ColumnDefinition, DdlLimitation, TableDefinition};
use gogosql_sql::ddl::{ansi, collations_differ, column_collation};
use gogosql_sql::{DdlGenerator, Dialect};

/// Types offered by the designer's type box.
pub const COLUMN_TYPES: &[&str] = &[
    "VARCHAR2(255)",
    "VARCHAR2(4000)",
    "CLOB",
    "CHAR(1)",
    "NUMBER(10)",
    "NUMBER(19)",
    "NUMBER(18, 2)",
    "NUMBER(38, 10)",
    "BINARY_FLOAT",
    "BINARY_DOUBLE",
    "DATE",
    "TIMESTAMP",
    "TIMESTAMP WITH TIME ZONE",
    "BLOB",
    "RAW(16)",
];

/// Template Method hooks for Oracle; everything not overridden is the standard generator.
#[derive(Debug, Default)]
pub struct OracleDdlGenerator {
    /// The server refuses column collations: before 12.2, or with `MAX_STRING_SIZE =
    /// STANDARD` (ORA-43929).
    pub collation_refused: bool,
}

fn is_blank(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim().is_empty())
}

impl DdlGenerator for OracleDdlGenerator {
    fn column_collation_unavailable(&self) -> Option<&'static str> {
        self.collation_refused
            .then_some("Designer_CollationNeedsExtendedStrings")
    }

    /// Oracle's virtual columns are computed on reading, never stored.
    fn supports_computed_storage_choice(&self) -> bool {
        false
    }

    fn column_types(&self) -> &[&'static str] {
        COLUMN_TYPES
    }

    /// Oracle has no ON UPDATE clause on a foreign key: the change is refused while a row points
    /// at the key, and writing the clause is a syntax error rather than a no-op.
    fn supports_on_update(&self) -> bool {
        false
    }

    /// `DEFERRABLE INITIALLY DEFERRED | IMMEDIATE`, read from all_constraints.
    fn foreign_key_deferral_unsupported(&self) -> Option<&'static str> {
        None
    }

    fn append_add_column(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        column: &ColumnDefinition,
    ) {
        if !column.is_nullable && is_blank(column.default_expression.as_deref()) {
            limitations.push(DdlLimitation::new(
                "Ddl_NotNullColumnNeedsDefault",
                &[&column.name],
            ));
        }
        statements.push(format!(
            "ALTER TABLE {} ADD ({});",
            self.qualified_name(dialect, table),
            self.column_clause(dialect, column)
        ));
    }

    fn append_alter_column(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        _limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        // Only what changed is restated. Oracle rejects a MODIFY that repeats the nullability the
        // column already has (ORA-01442, ORA-01451), so restating the whole column would fail on
        // any change to a NOT NULL column that leaves it NOT NULL.
        let mut parts: Vec<String> = Vec::new();
        let collation_changes = !self.collation_refused && collations_differ(before, after);
        if !before.type_name.eq_ignore_ascii_case(&after.type_name) || collation_changes {
            // COLLATE follows a type, so a collation change restates the type. A collation
            // dropped goes back to the one that follows the session (USING_NLS_COMP).
            let collate = match column_collation(after) {
                Some(c) => self.collate_clause(dialect, c),
                None if collation_changes => " COLLATE USING_NLS_COMP".to_string(),
                None => String::new(),
            };
            parts.push(format!("{}{collate}", after.type_name));
        }
        if before.default_expression != after.default_expression {
            parts.push(match after.default_expression.as_deref() {
                Some(d) if !d.trim().is_empty() => format!("DEFAULT {d}"),
                _ => "DEFAULT NULL".to_string(),
            });
        }
        if before.is_nullable != after.is_nullable {
            parts.push(
                if after.is_nullable {
                    "NULL"
                } else {
                    "NOT NULL"
                }
                .to_string(),
            );
        }
        if !parts.is_empty() {
            statements.push(format!(
                "ALTER TABLE {} MODIFY ({} {});",
                self.qualified_name(dialect, table),
                dialect.quote_identifier(&after.name),
                parts.join(" ")
            ));
        }
    }

    /// Oracle stores an empty comment as none.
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
            "''",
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
    use crate::dialect::OracleDialect;
    use gogosql_abstractions::{
        ColumnDefinition, ColumnIdentity, ForeignKeyAction, ForeignKeyDefinition, TableDefinition,
    };
    use gogosql_sql::Dialect;

    fn sample() -> TableDefinition {
        let mut id = ColumnDefinition::new("id", "NUMBER(10)");
        id.is_primary_key = true;
        id.key_ordinal = Some(0);
        id.is_nullable = false;
        id.original_name = Some("id".into());
        let mut name = ColumnDefinition::new("name", "VARCHAR2(100)");
        name.is_nullable = false;
        name.original_name = Some("name".into());
        TableDefinition {
            name: "person".into(),
            schema_name: None,
            columns: vec![id, name],
            ..Default::default()
        }
    }

    #[test]
    fn creates_a_table_with_its_columns_and_key() {
        let d = OracleDialect::instance();
        let script = d.ddl().generate_create(d.as_ref(), &sample());
        let statement = &script.statements[0];
        assert!(statement.starts_with("CREATE TABLE"));
        assert!(statement.contains("\"id\"") && statement.contains("\"name\""));
        assert!(statement.contains("PRIMARY KEY") && statement.contains("NOT NULL"));
    }

    #[test]
    fn wraps_a_column_change_in_parentheses() {
        let d = OracleDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns[1].type_name = "CLOB".into();
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(script.statements.len(), 1);
        // Only the type changed, so only the type is restated: repeating NOT NULL on a column
        // that already has it is ORA-01442, and the whole change would fail.
        assert!(script.statements[0].contains("MODIFY (\"name\" CLOB)"));
        assert!(!script.statements[0].contains("NOT NULL"));
    }

    #[test]
    fn restates_only_the_nullability_when_that_is_all_that_changed() {
        let d = OracleDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns[1].is_nullable = true;
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(script.statements.len(), 1);
        assert!(script.statements[0].ends_with("MODIFY (\"name\" NULL);"));
    }

    #[test]
    fn adds_a_column_in_parentheses() {
        let d = OracleDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified
            .columns
            .push(ColumnDefinition::new("note", "NUMBER(10)"));
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(
            script.statements,
            vec!["ALTER TABLE \"person\" ADD (\"note\" NUMBER(10));".to_string()]
        );
    }

    #[test]
    fn renaming_a_column_keeps_it() {
        let d = OracleDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns[1].name = "full_name".into();
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(
            script.statements,
            vec!["ALTER TABLE \"person\" RENAME COLUMN \"name\" TO \"full_name\";".to_string()]
        );
    }

    #[test]
    fn numbers_with_the_standard_identity() {
        let d = OracleDialect::instance();
        let mut table = sample();
        table.columns[0].identity = Some(ColumnIdentity::default());
        let script = d.ddl().generate_create(d.as_ref(), &table);
        assert!(
            script
                .to_script()
                .contains("GENERATED BY DEFAULT AS IDENTITY")
        );
        assert!(script.limitations.is_empty());
    }

    #[test]
    fn is_not_offered_an_on_update_it_does_not_have() {
        let d = OracleDialect::instance();
        let mut table = sample();
        table.foreign_keys.push(ForeignKeyDefinition {
            deferral: Default::default(),
            match_kind: Default::default(),
            name: "fk_person_parent".into(),
            original_name: None,
            columns: vec!["id".into()],
            referenced_schema: None,
            referenced_table: "parent".into(),
            referenced_columns: vec!["id".into()],
            on_delete: ForeignKeyAction::Cascade,
            on_update: ForeignKeyAction::Cascade,
        });
        let script = d.ddl().generate_create(d.as_ref(), &table).to_script();
        assert!(script.contains("ON DELETE CASCADE"), "{script}");
        assert!(!script.contains("ON UPDATE"), "{script}");
    }

    #[test]
    fn comments_go_in_their_own_statement() {
        let d = OracleDialect::instance();
        let mut table = sample();
        table.columns[1].comment = Some("it's the name".into());
        let script = d.ddl().generate_create(d.as_ref(), &table);
        assert!(
            script
                .statements
                .iter()
                .any(|s| s == "COMMENT ON COLUMN \"person\".\"name\" IS 'it''s the name';")
        );
        assert!(script.limitations.is_empty());
    }

    #[test]
    fn a_cleared_comment_is_removed() {
        let d = OracleDialect::instance();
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
            vec!["COMMENT ON COLUMN \"person\".\"name\" IS '';".to_string()]
        );
        assert!(script.limitations.is_empty());
    }

    /// An index another user owns is dropped and created again in that user's schema.
    #[test]
    fn an_index_owned_by_another_schema_is_qualified_with_its_owner() {
        let d = OracleDialect::instance();
        let mut original = sample();
        original.schema_name = Some("APP".into());
        original
            .indexes
            .push(gogosql_abstractions::IndexDefinition {
                included_columns: Vec::new(),
                owner: Some("DBA_IDX".into()),
                name: "IX_NAME".into(),
                original_name: Some("IX_NAME".into()),
                is_unique: false,
                columns: vec![gogosql_abstractions::IndexColumn {
                    name: "name".into(),
                    is_descending: false,
                    ..Default::default()
                }],
                ..Default::default()
            });
        let mut modified = original.clone();
        modified.indexes[0].is_unique = true;
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        let text = script.statements.join("\n");
        assert!(
            text.contains("DROP INDEX \"DBA_IDX\".\"IX_NAME\""),
            "{text}"
        );
        assert!(
            text.contains("CREATE UNIQUE INDEX \"DBA_IDX\".\"IX_NAME\" ON \"APP\".\"person\""),
            "{text}"
        );
    }

    /// A deferred key is written with its deferral; Oracle has no MATCH, so one is reported.
    #[test]
    fn a_deferred_key_is_written_and_match_is_reported() {
        use gogosql_abstractions::{ForeignKeyDeferral, ForeignKeyDefinition, ForeignKeyMatch};
        let d = OracleDialect::instance();
        let mut table = sample();
        table.foreign_keys.push(ForeignKeyDefinition {
            name: "fk_p".into(),
            columns: vec!["id".into()],
            referenced_table: "other".into(),
            referenced_columns: vec!["id".into()],
            deferral: ForeignKeyDeferral::InitiallyDeferred,
            ..Default::default()
        });
        let script = d.ddl().generate_create(d.as_ref(), &table);
        assert!(
            script.statements[0].contains("DEFERRABLE INITIALLY DEFERRED"),
            "{:?}",
            script.statements
        );
        table.foreign_keys[0].match_kind = ForeignKeyMatch::Full;
        let script = d.ddl().generate_create(d.as_ref(), &table);
        assert!(
            script
                .limitations
                .iter()
                .any(|l| l.message_key == "Designer_MatchUnsupported")
        );
    }

    #[test]
    fn a_collation_change_restates_the_type() {
        let d = OracleDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns[1].collation = Some("BINARY_CI".into());
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(
            script.statements,
            ["ALTER TABLE \"person\" MODIFY (\"name\" VARCHAR2(100) COLLATE BINARY_CI);"]
        );
        let script = d.ddl().generate_alter(d.as_ref(), &modified, &original);
        assert!(script.statements[0].contains("VARCHAR2(100) COLLATE USING_NLS_COMP"));
        let create = d.ddl().generate_create(d.as_ref(), &modified);
        assert!(create.statements[0].contains("VARCHAR2(100) COLLATE BINARY_CI NOT NULL"));
    }

    #[test]
    fn a_server_without_extended_strings_reports_the_collation() {
        use gogosql_sql::DdlGenerator;
        let ddl = super::OracleDdlGenerator {
            collation_refused: true,
        };
        let d = OracleDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns[1].collation = Some("BINARY_CI".into());
        let script = ddl.generate_alter(d.as_ref(), &original, &modified);
        assert!(script.statements.is_empty(), "{:?}", script.statements);
        assert_eq!(
            script.limitations[0].message_key,
            "Designer_CollationNeedsExtendedStrings"
        );
        let create = ddl.generate_create(d.as_ref(), &modified);
        assert!(!create.statements[0].contains("COLLATE"));
        assert_eq!(create.limitations.len(), 1);
        assert_eq!(
            ddl.column_collation_unavailable(),
            Some("Designer_CollationNeedsExtendedStrings")
        );
        assert!(crate::dialect::collation_possible(
            Some((19, 0, 0)),
            "EXTENDED"
        ));
        assert!(!crate::dialect::collation_possible(
            Some((19, 0, 0)),
            "STANDARD"
        ));
        assert!(!crate::dialect::collation_possible(
            Some((12, 1, 0)),
            "EXTENDED"
        ));
    }
}
