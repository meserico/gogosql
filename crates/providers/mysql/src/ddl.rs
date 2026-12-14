//! DDL for MySQL and MariaDB, where a column is changed by
//! restating it whole with `MODIFY COLUMN` rather than by altering one property at a time.

use gogosql_abstractions::{
    ColumnDefinition, ColumnIdentity, DdlLimitation, ForeignKeyDefinition, IndexDefinition,
    TableDefinition,
};
use gogosql_sql::ddl::ansi;
use gogosql_sql::{DdlGenerator, Dialect};

pub const COLUMN_TYPES: &[&str] = &[
    "VARCHAR(255)",
    "VARCHAR(1000)",
    "TEXT",
    "LONGTEXT",
    "CHAR(1)",
    "TINYINT",
    "SMALLINT",
    "INT",
    "BIGINT",
    "DECIMAL(18, 2)",
    "DECIMAL(38, 10)",
    "FLOAT",
    "DOUBLE",
    "TINYINT(1)",
    "DATE",
    "TIME",
    "DATETIME",
    "TIMESTAMP",
    "JSON",
    "BLOB",
];

/// Template Method: the standard generator with MySQL's hooks overridden.
#[derive(Default)]
pub struct MySqlDdlGenerator;

impl MySqlDdlGenerator {
    pub fn new() -> Self {
        Self
    }
}

/// Keeps the attributes that can be written back (ON UPDATE). The marker MySQL
/// puts on an expression default is not syntax, and VIRTUAL/STORED GENERATED is restated by
/// [`MySqlDdlGenerator::column_clause`] from the column's generation expression instead.
pub fn restatable_attributes(attributes: Option<&str>) -> String {
    let Some(attributes) = attributes.filter(|a| !a.trim().is_empty()) else {
        return String::new();
    };
    if is_generated_attribute(attributes) {
        return String::new();
    }
    // DEFAULT_GENERATED is only a marker; AUTO_INCREMENT is the column's identity, which the
    // designer decides (restating it would make unticking impossible and ticking say it twice).
    attributes
        .split_whitespace()
        .filter(|word| {
            !word.eq_ignore_ascii_case("DEFAULT_GENERATED")
                && !word.eq_ignore_ascii_case("AUTO_INCREMENT")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether the reported attributes mark a generated column (as opposed to the
/// `DEFAULT_GENERATED` marker of an expression default).
fn is_generated_attribute(attributes: &str) -> bool {
    let upper = attributes.to_ascii_uppercase();
    [
        "VIRTUAL GENERATED",
        "STORED GENERATED",
        "PERSISTENT GENERATED",
    ]
    .iter()
    .any(|g| upper.contains(g))
}

impl DdlGenerator for MySqlDdlGenerator {
    fn column_types(&self) -> &[&'static str] {
        COLUMN_TYPES
    }

    /// MySQL numbers a column only where it is indexed; the designer asks for the key.
    fn auto_increment_needs_primary_key(&self) -> bool {
        true
    }

    /// AUTO_INCREMENT starts at the table's counter and steps by the server's setting.
    fn supports_identity_options(&self) -> bool {
        false
    }

    fn identity_clause(&self, _dialect: &dyn Dialect, _identity: &ColumnIdentity) -> String {
        " AUTO_INCREMENT".into()
    }

    fn column_clause(&self, dialect: &dyn Dialect, column: &ColumnDefinition) -> String {
        let mut clause = match column
            .computed_expression
            .as_deref()
            .filter(|e| !e.is_empty())
        {
            // Stated either way: both engines default to VIRTUAL, but saying so keeps the script
            // from depending on it.
            // The nullability follows the storage keyword: MODIFY COLUMN replaces the whole
            // definition, so leaving it out would make a NOT NULL column nullable.
            Some(expression) => format!(
                "{} {} GENERATED ALWAYS AS ({expression}) {}{}",
                dialect.quote_identifier(&column.name),
                column.type_name,
                if column.is_computed_stored {
                    "STORED"
                } else {
                    "VIRTUAL"
                },
                if column.is_nullable { "" } else { " NOT NULL" }
            ),
            None => {
                let mut clause = ansi::column_clause(self, dialect, column);
                let attributes = restatable_attributes(column.engine_attributes.as_deref());
                if !attributes.is_empty() {
                    clause.push(' ');
                    clause.push_str(&attributes);
                }
                clause
            }
        };
        // MySQL carries a comment on the column itself rather than in a separate statement.
        if let Some(comment) = column.comment.as_deref().filter(|c| !c.trim().is_empty()) {
            clause.push_str(&format!(" COMMENT {}", dialect.escape_literal(comment)));
        }
        clause
    }

    /// MODIFY replaces the whole definition, so the clause is built from the column as designed,
    /// not from the difference.
    fn append_alter_column(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        _before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        let attributes = after.engine_attributes.as_deref().unwrap_or_default();
        // With its expression a generated column is restated whole (GENERATED ALWAYS AS ...);
        // only one whose expression is unknown cannot be.
        if after
            .computed_expression
            .as_deref()
            .is_none_or(str::is_empty)
            && is_generated_attribute(attributes)
        {
            // Restated without its expression a generated column would become an ordinary one.
            limitations.push(DdlLimitation::new(
                "Ddl_GeneratedColumnChangeUnsupported",
                &[&after.name],
            ));
            return;
        }
        statements.push(format!(
            "ALTER TABLE {} MODIFY COLUMN {};",
            self.qualified_name(dialect, table),
            self.column_clause(dialect, after)
        ));
    }

    /// A generated column stays generated, of the same kind (STORED or VIRTUAL), and is restated
    /// whole with its expression; turning one into an ordinary column or back, or switching its
    /// kind, is refused.
    fn append_computed_column_change(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        let has = |c: &ColumnDefinition| {
            c.computed_expression
                .as_deref()
                .is_some_and(|e| !e.trim().is_empty())
        };
        if has(before) && has(after) && before.is_computed_stored == after.is_computed_stored {
            self.append_alter_column(dialect, statements, limitations, table, before, after);
        } else {
            limitations.push(DdlLimitation::new(
                "Ddl_GeneratedColumnChangeUnsupported",
                &[&after.name],
            ));
        }
    }

    /// `CHANGE COLUMN` with the column's definition as it was: `RENAME COLUMN` exists only from
    /// MySQL 8.0 and MariaDB 10.5. Any other change follows as its own MODIFY.
    fn append_rename_column(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        _limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        let mut renamed = before.clone();
        renamed.name = after.name.clone();
        statements.push(format!(
            "ALTER TABLE {} CHANGE COLUMN {} {};",
            self.qualified_name(dialect, table),
            dialect.quote_identifier(&before.name),
            self.column_clause(dialect, &renamed)
        ));
    }

    /// The new name is qualified: MySQL resolves an unqualified one against the session's default
    /// database, which moved the table into another database or failed with none.
    fn rename_table_statement(
        &self,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) -> String {
        let schema = modified
            .schema_name
            .as_deref()
            .or(original.schema_name.as_deref());
        format!(
            "RENAME TABLE {} TO {};",
            self.qualified_name(dialect, original),
            dialect.qualified_name(schema, &modified.name)
        )
    }

    fn drop_foreign_key_statement(
        &self,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        fk: &ForeignKeyDefinition,
    ) -> String {
        format!(
            "ALTER TABLE {} DROP FOREIGN KEY {};",
            self.qualified_name(dialect, table),
            dialect.quote_identifier(&fk.name)
        )
    }

    /// MySQL has no schema-qualified index names: an index is dropped through its table.
    fn drop_index_statement(
        &self,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        index: &IndexDefinition,
    ) -> String {
        format!(
            "DROP INDEX {} ON {};",
            dialect.quote_identifier(&index.name),
            self.qualified_name(dialect, table)
        )
    }

    /// MySQL drops a CHECK with DROP CHECK (DROP CONSTRAINT needs 8.0.19) and a UNIQUE
    /// constraint as the index it is.
    fn drop_constraint_statement(
        &self,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        constraint: &gogosql_abstractions::TableConstraintDefinition,
    ) -> String {
        let what = match constraint.kind {
            gogosql_abstractions::TableConstraintKind::Check => "CHECK",
            gogosql_abstractions::TableConstraintKind::Unique => "INDEX",
        };
        format!(
            "ALTER TABLE {} DROP {what} {};",
            self.qualified_name(dialect, table),
            dialect.quote_identifier(&constraint.name)
        )
    }

    /// MODIFY replaces the whole definition: restated without COMMENT, the column loses it.
    fn append_comment_removal(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        self.append_alter_column(dialect, statements, limitations, table, before, after);
    }

    /// AUTO_INCREMENT is part of the column definition, so MODIFY gives or takes it away; a
    /// column already restated for another change carries it already.
    fn append_identity_change(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        before: &ColumnDefinition,
        after: &ColumnDefinition,
        restated: bool,
    ) {
        if !restated {
            self.append_alter_column(dialect, statements, limitations, table, before, after);
        }
    }

    /// Nothing to do: the comment is already part of every column clause.
    fn append_comments(
        &self,
        _: &dyn Dialect,
        _: &mut Vec<String>,
        _: &mut Vec<DdlLimitation>,
        _: &TableDefinition,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MySqlDialect;

    fn sample() -> TableDefinition {
        let mut id = ColumnDefinition::new("id", "BIGINT");
        id.is_nullable = false;
        id.is_primary_key = true;
        id.original_name = Some("id".into());
        let mut name = ColumnDefinition::new("name", "VARCHAR(1000)");
        name.is_nullable = false;
        name.original_name = Some("name".into());
        TableDefinition {
            name: "person".into(),
            columns: vec![id, name],
            ..Default::default()
        }
    }

    #[test]
    fn a_changed_column_is_restated_whole() {
        let d = MySqlDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns[1].type_name = "TEXT".into();
        modified.columns[1].default_expression = Some("'x'".into());
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(
            script.statements,
            vec!["ALTER TABLE `person` MODIFY COLUMN `name` TEXT DEFAULT 'x' NOT NULL;"]
        );
    }

    #[test]
    fn on_update_is_kept_and_the_default_marker_dropped() {
        let d = MySqlDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns[1].is_nullable = true;
        modified.columns[1].engine_attributes =
            Some("DEFAULT_GENERATED on update CURRENT_TIMESTAMP".into());
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert!(
            script.statements[0].ends_with("`name` VARCHAR(1000) on update CURRENT_TIMESTAMP;"),
            "{:?}",
            script.statements
        );
        modified.columns[1].engine_attributes = Some("VIRTUAL GENERATED".into());
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert!(script.statements.is_empty());
        assert_eq!(
            script.limitations[0].message_key,
            "Ddl_GeneratedColumnChangeUnsupported"
        );
    }

    #[test]
    fn a_rename_restates_the_column_for_older_servers() {
        let d = MySqlDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns[1].name = "full_name".into();
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(
            script.statements,
            vec!["ALTER TABLE `person` CHANGE COLUMN `name` `full_name` VARCHAR(1000) NOT NULL;"]
        );
    }

    #[test]
    fn a_generated_column_with_its_expression_is_restated() {
        let d = MySqlDialect::instance();
        let table = sample();
        let mut column = table.columns[1].clone();
        column.engine_attributes = Some("STORED GENERATED".into());
        column.computed_expression = Some("upper(`x`)".into());
        column.is_computed_stored = true;
        column.is_nullable = false;
        let mut statements = Vec::new();
        let mut limitations = Vec::new();
        MySqlDdlGenerator.append_alter_column(
            d.as_ref(),
            &mut statements,
            &mut limitations,
            &table,
            &column,
            &column,
        );
        assert!(limitations.is_empty());
        assert!(
            statements[0].contains("GENERATED ALWAYS AS (upper(`x`)) STORED NOT NULL"),
            "{statements:?}"
        );
    }

    #[test]
    fn an_altered_generated_expression_is_restated_by_generate_alter() {
        let d = MySqlDialect::instance();
        let mut original = sample();
        original.columns[1].computed_expression = Some("upper(`x`)".into());
        original.columns[1].is_computed_stored = true;
        let mut modified = original.clone();
        modified.columns[1].computed_expression = Some("lower(`x`)".into());
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert!(script.limitations.is_empty(), "{:?}", script.limitations);
        assert!(
            script
                .statements
                .iter()
                .any(|s| s.contains("GENERATED ALWAYS AS (lower(`x`)) STORED")),
            "{:?}",
            script.statements
        );
        // Switching STORED to VIRTUAL is still refused.
        modified.columns[1].is_computed_stored = false;
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(script.limitations.len(), 1);
    }

    #[test]
    fn a_comment_sits_on_the_column() {
        let d = MySqlDialect::instance();
        let mut table = sample();
        table.columns[1].comment = Some("the person's name".into());
        let script = d.ddl().generate_create(d.as_ref(), &table);
        assert_eq!(script.statements.len(), 1);
        assert!(script.statements[0].contains("COMMENT 'the person''s name'"));
        assert!(script.limitations.is_empty());
    }

    #[test]
    fn numbering_needs_the_key() {
        let d = MySqlDialect::instance();
        let mut table = sample();
        table.columns[0].identity = Some(ColumnIdentity {
            always: false,
            ..Default::default()
        });
        let script = d.ddl().generate_create(d.as_ref(), &table);
        assert!(
            script
                .to_script()
                .contains("`id` BIGINT AUTO_INCREMENT NOT NULL")
        );
        assert!(script.limitations.is_empty());
        table.columns[1].identity = table.columns[0].identity.take();
        let script = d.ddl().generate_create(d.as_ref(), &table);
        assert!(
            script
                .limitations
                .iter()
                .any(|l| l.message_key == "Ddl_AutoIncrementNeedsKey")
        );
    }

    #[test]
    fn renames_and_drops_are_mysqls() {
        let d = MySqlDialect::instance();
        let mut original = sample();
        original.schema_name = Some("db2".into());
        let mut renamed = original.clone();
        renamed.name = "u".into();
        renamed.schema_name = None;
        assert_eq!(
            d.ddl()
                .rename_table_statement(d.as_ref(), &original, &renamed),
            "RENAME TABLE `db2`.`person` TO `db2`.`u`;"
        );
        let index = IndexDefinition {
            included_columns: Vec::new(),
            owner: Default::default(),
            name: "ix".into(),
            original_name: None,
            is_unique: false,
            columns: vec![],
            ..Default::default()
        };
        assert_eq!(
            d.ddl().drop_index_statement(d.as_ref(), &original, &index),
            "DROP INDEX `ix` ON `db2`.`person`;"
        );
    }

    #[test]
    fn a_cleared_comment_restates_the_column_without_it() {
        let d = MySqlDialect::instance();
        let mut original = sample();
        original.columns[1].comment = Some("old".into());
        let mut modified = original.clone();
        modified.columns[1].comment = None;
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(
            script.statements,
            vec!["ALTER TABLE `person` MODIFY COLUMN `name` VARCHAR(1000) NOT NULL;"]
        );
        assert!(script.limitations.is_empty());
    }

    #[test]
    fn auto_increment_is_given_and_taken_away_with_modify() {
        let d = MySqlDialect::instance();
        let mut original = sample();
        original.columns[0].engine_attributes = Some("auto_increment".into());
        let mut modified = original.clone();
        modified.columns[0].identity = Some(ColumnIdentity::default());
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(
            script.statements,
            vec!["ALTER TABLE `person` MODIFY COLUMN `id` BIGINT AUTO_INCREMENT NOT NULL;"]
        );
        assert!(script.limitations.is_empty());
        let script = d.ddl().generate_alter(d.as_ref(), &modified, &original);
        assert_eq!(
            script.statements,
            vec!["ALTER TABLE `person` MODIFY COLUMN `id` BIGINT NOT NULL;"]
        );
        // Changed together with the type, the column is restated once.
        let mut both = modified.clone();
        both.columns[0].type_name = "INT".into();
        let script = d.ddl().generate_alter(d.as_ref(), &original, &both);
        assert_eq!(script.statements.len(), 1, "{:?}", script.statements);
    }

    #[test]
    fn a_collation_change_restates_the_column() {
        let d = MySqlDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns[1].collation = Some("utf8mb4_bin".into());
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(
            script.statements,
            [
                "ALTER TABLE `person` MODIFY COLUMN `name` VARCHAR(1000) COLLATE utf8mb4_bin NOT NULL;"
            ]
        );
        let create = d.ddl().generate_create(d.as_ref(), &modified);
        assert!(create.statements[0].contains("`name` VARCHAR(1000) COLLATE utf8mb4_bin NOT NULL"));
        // Dropped, the column goes back to the table's default: MODIFY without COLLATE.
        let script = d.ddl().generate_alter(d.as_ref(), &modified, &original);
        assert_eq!(
            script.statements,
            ["ALTER TABLE `person` MODIFY COLUMN `name` VARCHAR(1000) NOT NULL;"]
        );
    }
}
