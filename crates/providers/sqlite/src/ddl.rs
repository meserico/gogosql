//! DDL for SQLite, which deliberately implements very little of `ALTER TABLE`.
//!
//! Adding, dropping and renaming a column, and renaming the table, are done with ALTER TABLE.
//! Anything else (changing a column, a foreign key, a CHECK or UNIQUE constraint) rebuilds the
//! table: a new table is created, every row copied across, the old one dropped and the new one
//! renamed, in one transaction.

use gogosql_abstractions::{ColumnDefinition, ColumnIdentity, ForeignKeyMatch, TableDefinition};
use gogosql_sql::ddl::{
    ansi, column_sources, columns_match, constraints_differ, foreign_keys_match, identities_differ,
};
use gogosql_sql::{DdlGenerator, Dialect};

/// Types offered by the designer: SQLite's own affinities.
pub const COLUMN_TYPES: &[&str] = &["INTEGER", "REAL", "TEXT", "BLOB", "NUMERIC"];

/// Template Method: overrides only the hooks where SQLite differs from the ANSI generator.
#[derive(Default)]
pub struct SqliteDdlGenerator;

impl DdlGenerator for SqliteDdlGenerator {
    fn table_storage_unsupported(&self) -> Option<&'static str> {
        None
    }

    fn foreign_key_deferral_unsupported(&self) -> Option<&'static str> {
        None
    }

    /// SQLite parses MATCH and keeps it in the statement (it checks every key as SIMPLE).
    fn foreign_key_matches(&self) -> &'static [ForeignKeyMatch] {
        &ForeignKeyMatch::ALL
    }

    /// SQLite takes CHECK and UNIQUE constraints only in CREATE TABLE.
    fn supports_constraint_changes(&self) -> bool {
        false
    }

    /// SQLite's ALTER TABLE only adds, drops and renames columns and renames the table: a storage
    /// (WITHOUT ROWID, STRICT), CHECK, UNIQUE or foreign-key change, or a changed column (type, nullability, default, computed
    /// expression, auto-increment), rebuilds the table.
    fn needs_rebuild(&self, original: &TableDefinition, modified: &TableDefinition) -> bool {
        constraints_differ(original, modified)
            || original.storage != modified.storage
            || !foreign_keys_unchanged(original, modified)
            || column_sources(original, modified)
                .iter()
                .zip(&modified.columns)
                .any(|(before, after)| {
                    before.is_some_and(|b| !columns_match(b, after) || identities_differ(b, after))
                })
    }

    /// The rebuild: create, copy, drop, rename, in one transaction, with foreign keys switched
    /// off around it and checked before commit: a violation rolls the transaction back
    /// (`GGS-SQLITE-0001`).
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
        // The column's collation (kept in `engine_attributes` as `COLLATE name`, read from
        // the statement SQLite stored) is restated, or a rebuild would make the column compare
        // case-sensitively again.
        let mut clause = ansi::column_clause(self, dialect, column);
        if let Some(extra) = column
            .engine_attributes
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
        {
            clause.push(' ');
            clause.push_str(extra);
        }
        clause
    }

    /// Numbering lives in the column's own clause here, so there is nothing to append.
    fn identity_clause(&self, _dialect: &dyn Dialect, _identity: &ColumnIdentity) -> String {
        String::new()
    }
}

/// Whether the design keeps the table's foreign keys, compared one by one: two keys with the same
/// content are the same key.
fn foreign_keys_unchanged(original: &TableDefinition, modified: &TableDefinition) -> bool {
    original.foreign_keys.len() == modified.foreign_keys.len()
        && original
            .foreign_keys
            .iter()
            .zip(&modified.foreign_keys)
            .all(|(a, b)| foreign_keys_match(a, b))
}
