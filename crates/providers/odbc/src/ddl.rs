//! DDL for an engine reached through ODBC.
//!
//! Only what every SQL dialect agrees on is generated; altering an existing column is where
//! engines diverge most, so it is reported rather than guessed at.

use gogosql_abstractions::{ColumnDefinition, DdlLimitation, TableDefinition};
use gogosql_sql::{DdlGenerator, Dialect};

/// Types offered by the designer: the standard ones every engine understands.
pub const COLUMN_TYPES: &[&str] = &[
    "VARCHAR(255)",
    "CHAR(1)",
    "INTEGER",
    "SMALLINT",
    "BIGINT",
    "DECIMAL(18, 2)",
    "REAL",
    "DOUBLE PRECISION",
    "DATE",
    "TIME",
    "TIMESTAMP",
];

/// Template Method: the ANSI generator with column changes reported instead of written.
#[derive(Default)]
pub struct OdbcDdlGenerator;

impl DdlGenerator for OdbcDdlGenerator {
    fn column_types(&self) -> &[&'static str] {
        COLUMN_TYPES
    }

    /// ODBC's catalogue functions report no collation, and the clause differs per engine.
    fn supports_column_collation(&self) -> bool {
        false
    }

    /// ODBC has no catalogue function for CHECK constraints (UNIQUE ones are read as unique
    /// indexes through `SQLStatistics`).
    fn unread_constraints_reason(&self) -> Option<&'static str> {
        Some("Designer_ConstraintsUnread_Odbc")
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
            "Ddl_UnknownEngineColumnChange",
            &[&after.name],
        ));
    }
}
