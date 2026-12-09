//! DDL for SQL Server, which spells almost every clause
//! differently from the standard: a column is added without the `COLUMN` keyword, its type and
//! nullability change together in one statement, and a default is a named constraint rather than
//! a property of the column.

use gogosql_abstractions::{ColumnDefinition, DdlLimitation, IndexDefinition, TableDefinition};
use gogosql_sql::ddl::{ansi, collations_differ, column_collation};
use gogosql_sql::{DdlGenerator, Dialect};

/// Types offered by the designer's type box.
pub const COLUMN_TYPES: &[&str] = &[
    "nvarchar(255)",
    "nvarchar(4000)",
    "nvarchar(max)",
    "varchar(255)",
    "char(1)",
    "tinyint",
    "smallint",
    "int",
    "bigint",
    "decimal(18, 2)",
    "decimal(38, 10)",
    "float",
    "real",
    "bit",
    "date",
    "time",
    "datetime2",
    "datetimeoffset",
    "uniqueidentifier",
    "varbinary(max)",
];

/// Template Method hooks for SQL Server; everything not overridden is the standard generator.
#[derive(Debug, Default)]
pub struct SqlServerDdlGenerator;

fn is_blank(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim().is_empty())
}

/// The three levels (schema, table, column) every extended-property procedure takes. A table
/// designed without a schema lives in `dbo`, the default schema of a new table.
fn column_levels(dialect: &dyn Dialect, table: &TableDefinition, column: &str) -> String {
    format!(
        "@level0type = N'SCHEMA', @level0name = {}, @level1type = N'TABLE', @level1name = {}, \
         @level2type = N'COLUMN', @level2name = {}",
        dialect.escape_literal(table.schema_name.as_deref().unwrap_or("dbo")),
        dialect.escape_literal(&table.name),
        dialect.escape_literal(column)
    )
}

/// Whether the column already has its `MS_Description` property, as a T-SQL condition.
fn description_exists(dialect: &dyn Dialect, table: &TableDefinition, column: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM sys.fn_listextendedproperty(N'MS_Description', N'SCHEMA', {}, \
         N'TABLE', {}, N'COLUMN', {}))",
        dialect.escape_literal(table.schema_name.as_deref().unwrap_or("dbo")),
        dialect.escape_literal(&table.name),
        dialect.escape_literal(column)
    )
}

/// The name given to a default constraint the designer adds.
fn default_constraint_name(table: &TableDefinition, column: &str) -> String {
    format!("DF_{}_{}", table.name, column)
}

/// Drops the column's default constraint, whatever its (often generated) name: the name is read
/// from `sys.default_constraints` when the script runs. One statement, so it survives being
/// split from its neighbours; nothing happens when the column has no default.
fn drop_default_statement(dialect: &dyn Dialect, table_name: &str, column: &str) -> String {
    let inner = format!(
        "DECLARE @df sysname = (SELECT dc.name FROM sys.default_constraints dc \
         JOIN sys.columns c ON c.object_id = dc.parent_object_id AND c.column_id = dc.parent_column_id \
         WHERE dc.parent_object_id = OBJECT_ID({}) AND c.name = {}); \
         DECLARE @drop nvarchar(max) = {} + QUOTENAME(@df); \
         IF @df IS NOT NULL EXEC (@drop);",
        dialect.escape_literal(table_name),
        dialect.escape_literal(column),
        dialect.escape_literal(&format!("ALTER TABLE {table_name} DROP CONSTRAINT "))
    );
    format!("EXEC ({});", dialect.escape_literal(&inner))
}

impl DdlGenerator for SqlServerDdlGenerator {
    fn column_types(&self) -> &[&'static str] {
        COLUMN_TYPES
    }

    /// SQL Server has no ALTER TABLE ... RENAME; renaming goes through a stored procedure.
    fn rename_table_statement(
        &self,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) -> String {
        format!(
            "EXEC sp_rename {}, {};",
            dialect.escape_literal(&self.qualified_name(dialect, original)),
            dialect.escape_literal(&modified.name)
        )
    }

    /// A column is renamed through the same procedure as a table, told which kind it is.
    fn append_rename_column(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        _limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        let target = format!(
            "{}.{}",
            self.qualified_name(dialect, table),
            dialect.quote_identifier(&before.name)
        );
        statements.push(format!(
            "EXEC sp_rename {}, {}, 'COLUMN';",
            dialect.escape_literal(&target),
            dialect.escape_literal(&after.name)
        ));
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
            "ALTER TABLE {} ADD {};",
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
        let name = dialect.quote_identifier(&after.name);
        let table_name = self.qualified_name(dialect, table);
        let collation_changes = collations_differ(before, after);
        let type_changes = !before.type_name.eq_ignore_ascii_case(&after.type_name);
        // A type change is refused while a default constraint depends on the column, so the
        // default is dropped first and added back after it.
        if type_changes && !is_blank(before.default_expression.as_deref()) {
            statements.push(drop_default_statement(dialect, &table_name, &after.name));
        }
        if type_changes || collation_changes || before.is_nullable != after.is_nullable {
            // One statement carries both, because SQL Server resets the nullability of a column
            // whose type is altered without it being restated.
            let nullability = if after.is_nullable {
                "NULL"
            } else {
                "NOT NULL"
            };
            // The collation is restated too: ALTER COLUMN without COLLATE resets it to the
            // database's. A collation dropped goes back to it explicitly.
            let collate = match column_collation(after) {
                Some(c) => self.collate_clause(dialect, c),
                None if collation_changes => " COLLATE DATABASE_DEFAULT".to_string(),
                None => String::new(),
            };
            statements.push(format!(
                "ALTER TABLE {table_name} ALTER COLUMN {name} {}{collate} {nullability};",
                after.type_name
            ));
        }
        let default_changes = before.default_expression != after.default_expression;
        if default_changes || type_changes {
            // A default lives in a named constraint; it is dropped (by the name the catalogue
            // reports) and added back with the new expression.
            if default_changes && !type_changes && !is_blank(before.default_expression.as_deref()) {
                statements.push(drop_default_statement(dialect, &table_name, &after.name));
            }
            if let Some(default) = after
                .default_expression
                .as_deref()
                .filter(|d| !d.trim().is_empty())
            {
                statements.push(format!(
                    "ALTER TABLE {table_name} ADD CONSTRAINT {} DEFAULT {default} FOR {name};",
                    dialect.quote_identifier(&default_constraint_name(table, &after.name))
                ));
            }
        }
    }

    /// A column with a default cannot be dropped while its constraint depends on it: the
    /// constraint goes first.
    fn append_drop_column(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        _limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        column: &ColumnDefinition,
    ) {
        let table_name = self.qualified_name(dialect, table);
        statements.push(drop_default_statement(dialect, &table_name, &column.name));
        statements.push(format!(
            "ALTER TABLE {table_name} DROP COLUMN {};",
            dialect.quote_identifier(&column.name)
        ));
    }

    /// A column comment is the `MS_Description` extended property: it is dropped when present.
    fn append_comment_removal(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        _limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        _before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        statements.push(format!(
            "IF {} EXEC sp_dropextendedproperty @name = N'MS_Description', {};",
            description_exists(dialect, table, &after.name),
            column_levels(dialect, table, &after.name)
        ));
    }

    /// A column comment is the `MS_Description` extended property, updated when the column
    /// already has one and added otherwise, so one statement serves a new and a changed comment.
    fn append_comments(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        _limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
    ) {
        for column in &table.columns {
            let Some(comment) = column.comment.as_deref().filter(|c| !c.trim().is_empty()) else {
                continue;
            };
            let arguments = format!(
                "@name = N'MS_Description', @value = {}, {}",
                dialect.escape_literal(comment),
                column_levels(dialect, table, &column.name)
            );
            statements.push(format!(
                "IF {} EXEC sp_updateextendedproperty {arguments} ELSE EXEC sp_addextendedproperty {arguments};",
                description_exists(dialect, table, &column.name)
            ));
        }
    }

    /// An index name is unique per table on SQL Server, so it is dropped through its table.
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

    fn column_clause(&self, dialect: &dyn Dialect, column: &ColumnDefinition) -> String {
        // SQL Server's computed column has no type of its own, only its expression.
        if let Some(expression) = column
            .computed_expression
            .as_deref()
            .filter(|e| !e.is_empty())
        {
            return format!(
                "{} AS ({expression}){}",
                dialect.quote_identifier(&column.name),
                if column.is_computed_stored {
                    " PERSISTED"
                } else {
                    ""
                }
            );
        }

        let mut clause = format!(
            "{} {}",
            dialect.quote_identifier(&column.name),
            column.type_name
        );
        clause.push_str(&ansi::collate_of(self, dialect, column));
        if let Some(identity) = &column.identity {
            clause.push_str(&format!(
                " IDENTITY({}, {})",
                identity.seed.unwrap_or(1),
                identity.increment.unwrap_or(1)
            ));
        } else if let Some(default) = column
            .default_expression
            .as_deref()
            .filter(|d| !d.trim().is_empty())
        {
            clause.push_str(&format!(" DEFAULT {default}"));
        }

        // SQL Server needs the nullability stated either way; omitting it leaves the column's
        // nullability to a database setting rather than to the design.
        clause.push_str(if !column.is_nullable || column.is_primary_key {
            " NOT NULL"
        } else {
            " NULL"
        });
        clause
    }
}

#[cfg(test)]
mod tests {
    use crate::dialect::SqlServerDialect;
    use gogosql_abstractions::{
        ColumnDefinition, ColumnIdentity, IndexColumn, IndexDefinition, TableDefinition,
    };
    use gogosql_sql::Dialect;

    fn sample() -> TableDefinition {
        let mut id = ColumnDefinition::new("id", "int");
        id.is_primary_key = true;
        id.key_ordinal = Some(0);
        id.is_nullable = false;
        id.original_name = Some("id".into());
        let mut name = ColumnDefinition::new("name", "nvarchar(100)");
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
    fn every_engine_creates_a_table_with_its_columns_and_key() {
        let d = SqlServerDialect::instance();
        let script = d.ddl().generate_create(d.as_ref(), &sample());
        let statement = &script.statements[0];
        assert!(statement.starts_with("CREATE TABLE"));
        assert!(statement.contains("[id]") && statement.contains("[name]"));
        assert!(statement.contains("PRIMARY KEY") && statement.contains("NOT NULL"));
        assert!(!d.ddl().column_types().is_empty());
    }

    #[test]
    fn restates_the_type_and_nullability_together() {
        let d = SqlServerDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns[1].type_name = "nvarchar(500)".into();
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(script.statements.len(), 1);
        assert!(script.statements[0].contains("ALTER COLUMN [name] nvarchar(500) NOT NULL"));
    }

    #[test]
    fn renames_through_its_stored_procedure() {
        let d = SqlServerDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.name = "people".into();
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert!(
            script
                .statements
                .iter()
                .any(|s| s.starts_with("EXEC sp_rename"))
        );
    }

    #[test]
    fn adds_a_column_without_the_column_keyword() {
        let d = SqlServerDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns.push(ColumnDefinition::new("note", "int"));
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(script.statements.len(), 1);
        assert!(script.statements[0].contains("ADD [note] int NULL"));
        assert!(!script.statements[0].contains("ADD COLUMN"));
    }

    #[test]
    fn renames_a_column_through_its_stored_procedure() {
        let d = SqlServerDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns[1].name = "full_name".into();
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(
            script.statements,
            vec!["EXEC sp_rename N'[person].[name]', N'full_name', 'COLUMN';".to_string()]
        );
    }

    #[test]
    fn spells_identity_and_computed_columns_its_own_way() {
        let d = SqlServerDialect::instance();
        let mut id = ColumnDefinition::new("id", "integer");
        id.is_nullable = false;
        id.is_primary_key = true;
        id.identity = Some(ColumnIdentity {
            always: false,
            seed: Some(5),
            increment: Some(3),
        });
        let a = ColumnDefinition::new("a", "integer");
        let mut computed = ColumnDefinition::new("d", "integer");
        computed.computed_expression = Some("a * 2".into());
        computed.is_computed_stored = true;
        let table = TableDefinition {
            name: "t".into(),
            columns: vec![id, a, computed],
            ..Default::default()
        };
        let script = d.ddl().generate_create(d.as_ref(), &table).to_script();
        assert!(
            script.contains("[id] integer IDENTITY(5, 3) NOT NULL"),
            "{script}"
        );
        assert!(script.contains("[d] AS (a * 2) PERSISTED"), "{script}");
    }

    #[test]
    fn numbers_a_column_with_identity_one_one() {
        let d = SqlServerDialect::instance();
        let mut id = ColumnDefinition::new("id", "int");
        id.is_nullable = false;
        id.is_primary_key = true;
        id.identity = Some(ColumnIdentity::default());
        let table = TableDefinition {
            name: "t".into(),
            columns: vec![id],
            ..Default::default()
        };
        let script = d.ddl().generate_create(d.as_ref(), &table);
        assert!(script.to_script().contains("IDENTITY(1, 1)"));
        assert!(script.limitations.is_empty());
    }

    #[test]
    fn drops_an_index_through_its_table() {
        let d = SqlServerDialect::instance();
        let mut original = sample();
        original.indexes.push(IndexDefinition {
            included_columns: Vec::new(),
            owner: Default::default(),
            name: "ix_t_a".into(),
            original_name: Some("ix_t_a".into()),
            is_unique: false,
            columns: vec![IndexColumn {
                name: "name".into(),
                is_descending: false,
                ..Default::default()
            }],
            ..Default::default()
        });
        original.name = "t".into();
        let mut without = original.clone();
        without.indexes.clear();
        let script = d.ddl().generate_alter(d.as_ref(), &original, &without);
        assert_eq!(
            script.statements,
            vec!["DROP INDEX [ix_t_a] ON [t];".to_string()]
        );
    }

    #[test]
    fn an_identity_seed_past_64_bits_is_written_whole() {
        let d = SqlServerDialect::instance();
        let mut id = ColumnDefinition::new("id", "decimal(38,0)");
        id.is_nullable = false;
        id.identity = Some(ColumnIdentity {
            always: true,
            seed: Some(10_000_000_000_000_000_000),
            increment: Some(-2),
        });
        let table = TableDefinition {
            name: "t".into(),
            columns: vec![id],
            ..Default::default()
        };
        let script = d.ddl().generate_create(d.as_ref(), &table).to_script();
        assert!(
            script.contains("IDENTITY(10000000000000000000, -2)"),
            "{script}"
        );
    }

    #[test]
    fn an_index_keeps_its_included_columns() {
        let d = SqlServerDialect::instance();
        let mut table = sample();
        table.name = "t".into();
        table.indexes.push(IndexDefinition {
            included_columns: vec!["id".into()],
            owner: Default::default(),
            name: "ix_t_name".into(),
            original_name: None,
            is_unique: false,
            columns: vec![IndexColumn {
                name: "name".into(),
                is_descending: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        let script = d.ddl().generate_create(d.as_ref(), &table).to_script();
        assert!(
            script.contains("CREATE INDEX [ix_t_name] ON [t] ([name] DESC) INCLUDE ([id]);"),
            "{script}"
        );
        // A design that changes nothing leaves the index alone; dropping an included column
        // recreates it.
        let mut original = table.clone();
        original.indexes[0].original_name = Some("ix_t_name".into());
        let same = original.clone();
        assert!(
            d.ddl()
                .generate_alter(d.as_ref(), &original, &same)
                .statements
                .is_empty()
        );
        let mut narrower = original.clone();
        narrower.indexes[0].included_columns.clear();
        let alter = d
            .ddl()
            .generate_alter(d.as_ref(), &original, &narrower)
            .to_script();
        assert!(alter.contains("DROP INDEX [ix_t_name] ON [t];"), "{alter}");
    }

    #[test]
    fn a_default_is_added_changed_and_dropped_through_its_named_constraint() {
        let d = SqlServerDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns[1].default_expression = Some("N'x'".into());
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert!(script.limitations.is_empty(), "{:?}", script.limitations);
        assert_eq!(
            script.statements,
            vec!["ALTER TABLE [person] ADD CONSTRAINT [DF_person_name] DEFAULT N'x' FOR [name];"]
        );

        // Changing it drops the current constraint, whatever its name, then adds the new one.
        let mut changed = modified.clone();
        changed.columns[1].default_expression = Some("N'y'".into());
        let script = d.ddl().generate_alter(d.as_ref(), &modified, &changed);
        assert_eq!(script.statements.len(), 2, "{:?}", script.statements);
        assert!(script.statements[0].starts_with("EXEC (N'DECLARE @df sysname"));
        assert!(script.statements[0].contains("sys.default_constraints"));
        assert!(script.statements[1].contains("DEFAULT N'y' FOR [name]"));

        // Removing it only drops the constraint.
        let script = d.ddl().generate_alter(d.as_ref(), &modified, &original);
        assert_eq!(script.statements.len(), 1);
        assert!(script.statements[0].contains("DROP CONSTRAINT"));

        // A type change drops the default first and puts it back after.
        let mut retyped = modified.clone();
        retyped.columns[1].type_name = "nvarchar(200)".into();
        let script = d.ddl().generate_alter(d.as_ref(), &modified, &retyped);
        assert_eq!(script.statements.len(), 3, "{:?}", script.statements);
        assert!(script.statements[0].contains("DROP CONSTRAINT"));
        assert!(script.statements[1].contains("ALTER COLUMN [name] nvarchar(200) NOT NULL"));
        assert!(script.statements[2].contains("DEFAULT N'x' FOR [name]"));
    }

    #[test]
    fn a_dropped_column_loses_its_default_constraint_first() {
        let d = SqlServerDialect::instance();
        let original = sample();
        let mut modified = original.clone();
        modified.columns.pop();
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(script.statements.len(), 2, "{:?}", script.statements);
        assert!(script.statements[0].contains("OBJECT_ID(N''[person]'')"));
        assert!(script.statements[0].contains("c.name = N''name''"));
        assert_eq!(
            script.statements[1],
            "ALTER TABLE [person] DROP COLUMN [name];"
        );
    }

    #[test]
    fn a_column_comment_is_its_ms_description_property() {
        let d = SqlServerDialect::instance();
        let original = sample();
        let mut commented = original.clone();
        commented.columns[1].comment = Some("the name".into());
        let script = d.ddl().generate_alter(d.as_ref(), &original, &commented);
        assert!(script.limitations.is_empty(), "{:?}", script.limitations);
        assert_eq!(script.statements.len(), 1);
        let set = &script.statements[0];
        assert!(set.starts_with("IF EXISTS (SELECT 1 FROM sys.fn_listextendedproperty("));
        assert!(set.contains("EXEC sp_updateextendedproperty @name = N'MS_Description'"));
        assert!(set.contains("ELSE EXEC sp_addextendedproperty"));
        assert!(set.contains("@value = N'the name'"));
        assert!(set.contains("@level0name = N'dbo'") && set.contains("@level2name = N'name'"));

        let script = d.ddl().generate_alter(d.as_ref(), &commented, &original);
        assert!(script.limitations.is_empty(), "{:?}", script.limitations);
        assert!(script.statements[0].contains("EXEC sp_dropextendedproperty"));

        let created = d.ddl().generate_create(d.as_ref(), &commented);
        assert_eq!(created.statements.len(), 2);
        assert!(created.statements[1].contains("sp_addextendedproperty"));
    }

    #[test]
    fn a_collation_is_written_and_altered_with_the_column() {
        let d = SqlServerDialect::instance();
        let mut original = sample();
        original.columns[1].collation = Some("Latin1_General_CI_AS".into());
        let create = d.ddl().generate_create(d.as_ref(), &original);
        assert!(
            create.statements[0]
                .contains("[name] nvarchar(100) COLLATE Latin1_General_CI_AS NOT NULL"),
            "{:?}",
            create.statements
        );
        let mut modified = original.clone();
        modified.columns[1].collation = Some("Latin1_General_BIN2".into());
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert_eq!(
            script.statements,
            [
                "ALTER TABLE [person] ALTER COLUMN [name] nvarchar(100) COLLATE Latin1_General_BIN2 NOT NULL;"
            ]
        );
        modified.columns[1].collation = None;
        let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
        assert!(script.statements[0].contains("COLLATE DATABASE_DEFAULT NOT NULL"));
        // Case alone is no change.
        modified.columns[1].collation = Some("latin1_general_ci_as".into());
        assert!(
            d.ddl()
                .generate_alter(d.as_ref(), &original, &modified)
                .statements
                .is_empty()
        );
        let mut added = original.clone();
        let mut note = ColumnDefinition::new("note", "varchar(10)");
        note.collation = Some("Latin1_General_BIN".into());
        added.columns.push(note);
        let script = d.ddl().generate_alter(d.as_ref(), &original, &added);
        assert!(
            script.statements[0].contains("ADD [note] varchar(10) COLLATE Latin1_General_BIN NULL")
        );
        assert!(d.ddl().supports_column_collation());
    }
}
