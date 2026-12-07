//! SQL rules of SQLite.
//!
//! Template Method: only the hooks where SQLite departs from the standard are overridden; every
//! algorithm (row-limited select, literals, view statements) comes from [`Dialect`]'s defaults.

use crate::ddl::SqliteDdlGenerator;
use gogosql_abstractions::{InferredColumnType, ProviderId, RoutineBodyRule, SplitterOptions};
use gogosql_sql::{DdlGenerator, Dialect};
use std::sync::{Arc, LazyLock};

/// The engine key persisted in saved connections.
pub const PROVIDER_KEY: &str = "sqlite";

/// SQL rules of SQLite. Stateless, so one shared instance serves every session.
pub struct SqliteDialect {
    splitter: SplitterOptions,
    ddl: SqliteDdlGenerator,
}

static INSTANCE: LazyLock<Arc<SqliteDialect>> = LazyLock::new(|| Arc::new(SqliteDialect::new()));

impl SqliteDialect {
    fn new() -> Self {
        Self {
            splitter: SplitterOptions {
                supports_bracket_identifiers: true,
                supports_backtick_identifiers: true,
                // A trigger's body is BEGIN … END with semicolons inside.
                routine_bodies: RoutineBodyRule::BeginEnd,
                ..SplitterOptions::ansi()
            },
            ddl: SqliteDdlGenerator,
        }
    }

    /// The shared dialect instance.
    pub fn instance() -> Arc<SqliteDialect> {
        INSTANCE.clone()
    }
}

impl Dialect for SqliteDialect {
    fn provider_id(&self) -> ProviderId {
        ProviderId::new(PROVIDER_KEY)
    }

    fn splitter_options(&self) -> &SplitterOptions {
        &self.splitter
    }

    fn keywords(&self) -> &[&'static str] {
        KEYWORDS
    }

    fn ddl(&self) -> &dyn DdlGenerator {
        &self.ddl
    }

    fn column_type_name(&self, kind: InferredColumnType) -> String {
        // SQLite has no rigid types, only affinities, and stores a date as text.
        match kind {
            InferredColumnType::WholeNumber | InferredColumnType::Boolean => "INTEGER",
            InferredColumnType::FractionalNumber => "REAL",
            _ => "TEXT",
        }
        .to_string()
    }

    /// SQLite stores a flag as an integer; TRUE is only an alias for 1 on recent versions.
    fn boolean_literal(&self, value: bool) -> String {
        if value { "1" } else { "0" }.to_string()
    }

    /// SQLite has neither ALTER VIEW nor CREATE OR REPLACE VIEW: the view is dropped and written
    /// again. Nothing is lost with it, since a view holds no rows and SQLite grants no rights on one.
    fn write_view_replace(
        &self,
        schema: Option<&str>,
        view_name: &str,
        definition: &str,
    ) -> String {
        let name = self.qualified_name(schema, view_name);
        let created = self.write_view_statement("CREATE VIEW", schema, view_name, definition);
        format!("DROP VIEW IF EXISTS {name};\n\n{created}")
    }
}

/// Reserved words, upper case.
pub const KEYWORDS: &[&str] = &[
    "ABORT",
    "ACTION",
    "ADD",
    "AFTER",
    "ALL",
    "ALTER",
    "ANALYZE",
    "AND",
    "AS",
    "ASC",
    "ATTACH",
    "AUTOINCREMENT",
    "BEFORE",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONFLICT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DEFAULT",
    "DEFERRABLE",
    "DEFERRED",
    "DELETE",
    "DESC",
    "DETACH",
    "DISTINCT",
    "DROP",
    "EACH",
    "ELSE",
    "END",
    "ESCAPE",
    "EXCEPT",
    "EXCLUSIVE",
    "EXISTS",
    "EXPLAIN",
    "FAIL",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "GLOB",
    "GROUP",
    "HAVING",
    "IF",
    "IGNORE",
    "IMMEDIATE",
    "IN",
    "INDEX",
    "INDEXED",
    "INITIALLY",
    "INNER",
    "INSERT",
    "INSTEAD",
    "INTERSECT",
    "INTO",
    "IS",
    "ISNULL",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "LIMIT",
    "MATCH",
    "NATURAL",
    "NO",
    "NOT",
    "NOTNULL",
    "NULL",
    "OF",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "PLAN",
    "PRAGMA",
    "PRIMARY",
    "QUERY",
    "RAISE",
    "RECURSIVE",
    "REFERENCES",
    "REGEXP",
    "REINDEX",
    "RELEASE",
    "RENAME",
    "REPLACE",
    "RESTRICT",
    "RIGHT",
    "ROLLBACK",
    "ROW",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "TABLE",
    "TEMP",
    "TEMPORARY",
    "THEN",
    "TO",
    "TRANSACTION",
    "TRIGGER",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VACUUM",
    "VALUES",
    "VIEW",
    "VIRTUAL",
    "WHEN",
    "WHERE",
    "WITH",
    "WITHOUT",
];
