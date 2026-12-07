//! DDL for SQLite, which deliberately implements very little of `ALTER TABLE`.
//!
//! Adding, dropping and renaming a column are supported; changing one is not, at any version.
//! Doing it means creating a new table, copying every row across, dropping the old one and
//! renaming — a data migration, not a schema tweak. The generator reports that rather than
//! emitting a statement SQLite would reject or, worse, one that quietly loses rows.

use gogosql_abstractions::{ColumnDefinition, ColumnIdentity, DdlLimitation, TableDefinition};
use gogosql_sql::ddl::{AlterPhase, ansi, foreign_keys_match};
use gogosql_sql::{DdlGenerator, Dialect};

/// Types offered by the designer: SQLite's own affinities.
pub const COLUMN_TYPES: &[&str] = &["INTEGER", "REAL", "TEXT", "BLOB", "NUMERIC"];

/// Template Method: overrides only the hooks where SQLite differs from the ANSI generator.
#[derive(Default)]
pub struct SqliteDdlGenerator;

impl DdlGenerator for SqliteDdlGenerator {
    /// SQLite takes CHECK and UNIQUE constraints only in CREATE TABLE.
    fn supports_constraint_changes(&self) -> bool {
        false
    }

    /// A CHECK or UNIQUE change rebuilds the table (create, copy, drop, rename) in a transaction.
    fn rebuild_table(
        &self,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) -> Option<gogosql_abstractions::DdlScript> {
        Some(ansi::rebuild_table(self, dialect, original, modified, true))
    }

    fn column_types(&self) -> &[&'static str] {
        COLUMN_TYPES
    }

    /// SQLite numbers the column that is the key, and only that one.
    fn auto_increment_needs_primary_key(&self) -> bool {
        true
    }

    /// Only a column declared INTEGER is the row id, and only the row id is numbered:
    /// AUTOINCREMENT on anything else is refused by the engine.
    fn auto_increment_type_name(&self) -> Option<&'static str> {
        Some("INTEGER")
    }

    /// AUTOINCREMENT is written where the key is declared on the column, so the key has no clause
    /// of its own: SQLite takes a table-level PRIMARY KEY beside it as a syntax error.
    fn writes_key_inside_column(&self, _dialect: &dyn Dialect, table: &TableDefinition) -> bool {
        table.primary_key_columns().len() == 1
            && table
                .columns
                .iter()
                .any(|c| c.is_primary_key && c.identity.is_some())
    }

    fn column_clause(&self, dialect: &dyn Dialect, column: &ColumnDefinition) -> String {
        // The row id, which SQLite fills in by itself; AUTOINCREMENT keeps it from handing out a
        // number that belonged to a row since deleted.
        if column.identity.is_some() && column.is_primary_key {
            return format!(
                "{} INTEGER PRIMARY KEY AUTOINCREMENT",
                dialect.quote_identifier(&column.name)
            );
        }
        ansi::column_clause(self, dialect, column)
    }

    /// Numbering lives in the column's own clause here, so there is nothing to append.
    fn identity_clause(&self, _dialect: &dyn Dialect, _identity: &ColumnIdentity) -> String {
        String::new()
    }

    /// SQLite has no ALTER TABLE for a constraint: a foreign key can only be declared when the
    /// table is created. Reported rather than emitted, since the statement would be refused.
    fn append_foreign_key_changes(
        &self,
        _dialect: &dyn Dialect,
        _statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        original: &TableDefinition,
        modified: &TableDefinition,
        phase: AlterPhase,
    ) {
        // The template asks twice; the limitation is reported once.
        if phase != AlterPhase::BeforeColumns {
            return;
        }
        // Compared one by one: two keys with the same content are the same key.
        let unchanged = original.foreign_keys.len() == modified.foreign_keys.len()
            && original
                .foreign_keys
                .iter()
                .zip(&modified.foreign_keys)
                .all(|(a, b)| foreign_keys_match(a, b));
        if !unchanged {
            limitations.push(DdlLimitation::new(
                "Ddl_SqliteForeignKeyChangeUnsupported",
                &[],
            ));
        }
    }

    fn append_alter_column(
        &self,
        _dialect: &dyn Dialect,
        _statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        _table: &TableDefinition,
        _before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        limitations.push(DdlLimitation::new(
            "Ddl_SqliteColumnChangeUnsupported",
            &[&after.name],
        ));
    }
}
