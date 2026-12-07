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

    fn cast_to_text(&self, expr: &str) -> String {
        format!("CAST({expr} AS TEXT)")
    }

    /// SQLite's built-in `LOWER` folds ASCII letters only, so the column goes through the
    /// Unicode-aware function every connection of this driver registers (see
    /// `driver::CASE_FOLD_FUNCTION`); the literal keeps the default `to_lowercase`, the same fold.
    /// Used only by the app's own search queries, never by SQL handed to the user.
    fn case_fold(&self, expr: &str) -> String {
        format!("{}({expr})", crate::driver::CASE_FOLD_FUNCTION)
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
    /// again. Nothing is lost with it, since a view holds no rows and SQLite grants no rights on
    /// one. The new definition is first tried as a temporary view and read with no rows (SQLite
    /// checks the names a view uses only when it is read), so a definition with an error stops
    /// the script before the old view is dropped.
    fn write_view_replace(
        &self,
        schema: Option<&str>,
        view_name: &str,
        definition: &str,
    ) -> String {
        let name = self.qualified_name(schema, view_name);
        let created = self.write_view_statement("CREATE VIEW", schema, view_name, definition);
        // A view of an attached database reads that database's tables by their bare names,
        // which a temporary view would not find: there the check is left out.
        if schema.is_some_and(|s| !s.eq_ignore_ascii_case("main")) {
            return format!("DROP VIEW IF EXISTS {name};\n\n{created}");
        }
        let check_name = self.quote_identifier(VIEW_CHECK);
        let body = definition.trim().trim_end_matches(';');
        let check = match gogosql_sql::view_statement::try_parse(body) {
            Some(parts) => format!(
                "CREATE TEMP VIEW {check_name}{} AS\n{}",
                parts
                    .column_list
                    .as_deref()
                    .filter(|l| !l.is_empty())
                    .map(|l| format!(" {l}"))
                    .unwrap_or_default(),
                parts.select.trim().trim_end_matches(';')
            ),
            None => format!("CREATE TEMP VIEW {check_name} AS\n{body}"),
        };
        format!(
            "DROP VIEW IF EXISTS temp.{check_name};\n\n{check};\n\nSELECT * FROM temp.{check_name} LIMIT 0;\n\nDROP VIEW temp.{check_name};\n\nDROP VIEW IF EXISTS {name};\n\n{created}"
        )
    }
}

/// The temporary view a new view definition is tried as before the old one is dropped.
const VIEW_CHECK: &str = "ggs_view_check";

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

#[cfg(test)]
mod case_fold_tests {
    use super::SqliteDialect;
    use crate::driver::{OpenMode, SqliteConnection};
    use gogosql_sql::Dialect;

    /// On a real SQLite file opened by the driver, folding is Unicode-aware on both sides.
    /// `to_lowercase` is lower-casing, not full case folding: `ß` and `ss` stay different.
    #[test]
    fn search_folds_unicode_on_a_real_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fold.db");
        let conn =
            SqliteConnection::open(path.to_str().unwrap(), OpenMode::ReadWriteCreate).unwrap();
        let db = conn.native();
        db.execute_batch(
            "CREATE TABLE t (name TEXT); INSERT INTO t VALUES ('MÜLLER'), ('Straße'), (NULL), (42);",
        )
        .unwrap();
        let dialect = SqliteDialect::instance();
        for (search, expected) in [
            ("MÜLLER", 1),
            ("mÜller", 1),
            ("müller", 1),
            ("STRASSE", 0),
            ("straße", 1),
            ("STRAßE", 1),
            ("42", 1),
        ] {
            let pattern = dialect.case_fold_text(&format!("%{search}%"));
            let sql = format!(
                "SELECT COUNT(*) FROM t WHERE {} LIKE {}",
                dialect.case_fold(&dialect.cast_to_text("name")),
                dialect.escape_literal(&pattern)
            );
            let count: i64 = db.query_row(&sql, [], |r| r.get(0)).unwrap();
            assert_eq!(count, expected, "{search}");
        }
        let null: Option<String> = db
            .query_row("SELECT ggs_casefold(NULL)", [], |r| r.get(0))
            .unwrap();
        assert_eq!(null, None);
        let int: i64 = db
            .query_row("SELECT ggs_casefold(7)", [], |r| r.get(0))
            .unwrap();
        assert_eq!(int, 7);
    }
}
