//! SQL rules of PostgreSQL.
//!
//! Template Method: only the hooks PostgreSQL does differently are overridden; everything else
//! is the standard behaviour written once in [`Dialect`].

use crate::ddl::PostgreSqlDdlGenerator;
use gogosql_abstractions::{InferredColumnType, Interval, ProviderId, SplitterOptions};
use gogosql_sql::dialect::hex_upper;
use gogosql_sql::{DdlGenerator, Dialect};
use std::sync::{Arc, LazyLock};

/// The stable key of the PostgreSQL engine, persisted in saved connections.
pub const PROVIDER_KEY: &str = "postgresql";

/// SQL rules of PostgreSQL. Stateless, so one shared instance serves every session.
pub struct PostgreSqlDialect {
    options: SplitterOptions,
    ddl: PostgreSqlDdlGenerator,
}

static INSTANCE: LazyLock<Arc<PostgreSqlDialect>> =
    LazyLock::new(|| Arc::new(PostgreSqlDialect::new()));

impl PostgreSqlDialect {
    fn new() -> Self {
        Self {
            options: SplitterOptions::postgresql(),
            ddl: PostgreSqlDdlGenerator::new(),
        }
    }

    /// The shared dialect instance.
    pub fn instance() -> Arc<PostgreSqlDialect> {
        INSTANCE.clone()
    }
}

pub const KEYWORDS: &[&str] = &[
    "ALL",
    "ALTER",
    "ANALYZE",
    "AND",
    "ANY",
    "ARRAY",
    "AS",
    "ASC",
    "BEGIN",
    "BETWEEN",
    "BOTH",
    "BY",
    "CASE",
    "CAST",
    "CHECK",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "CURRENT_USER",
    "DECLARE",
    "DEFAULT",
    "DEFERRABLE",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DO",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXECUTE",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FETCH",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "FUNCTION",
    "GRANT",
    "GROUP",
    "HAVING",
    "IF",
    "ILIKE",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "LATERAL",
    "LEADING",
    "LEFT",
    "LIKE",
    "LIMIT",
    "MATERIALIZED",
    "NATURAL",
    "NOT",
    "NOTNULL",
    "NULL",
    "OFFSET",
    "ON",
    "ONLY",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "PLACING",
    "PRIMARY",
    "PROCEDURE",
    "REFERENCES",
    "RETURNING",
    "RETURNS",
    "REVOKE",
    "RIGHT",
    "ROLLBACK",
    "SCHEMA",
    "SELECT",
    "SEQUENCE",
    "SESSION_USER",
    "SET",
    "SIMILAR",
    "SOME",
    "TABLE",
    "THEN",
    "TO",
    "TRAILING",
    "TRIGGER",
    "TRUE",
    "TRUNCATE",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VACUUM",
    "VALUES",
    "VARIADIC",
    "VIEW",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
];

impl Dialect for PostgreSqlDialect {
    /// Quoted names are exact, unquoted ones folded to lower case.
    fn identifier_rules(&self) -> gogosql_sql::identifiers::IdentifierRules {
        gogosql_sql::identifiers::IdentifierRules::FOLD_LOWER
    }

    /// A forward-only cursor inside a transaction: rows are produced as they are fetched (a
    /// holdable cursor would copy the whole result when the transaction commits).
    fn open_cursor_sql(&self, name: &str, query: &str) -> Option<String> {
        Some(format!("DECLARE {name} NO SCROLL CURSOR FOR {query}"))
    }

    fn fetch_cursor_sql(&self, handle: &str, rows: usize) -> String {
        format!("FETCH FORWARD {rows} FROM {handle}")
    }

    fn cursor_needs_transaction(&self) -> bool {
        true
    }

    /// Months, days and time written apart, so none is folded into another.
    fn interval_literal(&self, value: &Interval) -> String {
        format!("INTERVAL {}", self.escape_literal(&value.to_words()))
    }

    fn provider_id(&self) -> ProviderId {
        ProviderId::new(PROVIDER_KEY)
    }

    fn splitter_options(&self) -> &SplitterOptions {
        &self.options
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

    fn column_type_name(&self, kind: InferredColumnType) -> String {
        match kind {
            InferredColumnType::WholeNumber => "bigint",
            InferredColumnType::FractionalNumber => "numeric",
            InferredColumnType::Boolean => "boolean",
            InferredColumnType::Date => "date",
            InferredColumnType::DateTime => "timestamp",
            InferredColumnType::ZonedDateTime => "timestamptz",
            InferredColumnType::Text => "text",
        }
        .to_string()
    }

    fn write_routine_template(
        &self,
        schema: Option<&str>,
        name: &str,
        is_function: bool,
    ) -> Option<String> {
        let name = self.qualified_name(schema, name);
        Some(if is_function {
            format!(
                "CREATE OR REPLACE FUNCTION {name}(p_value integer)\nRETURNS integer\nLANGUAGE plpgsql\nAS $$\nBEGIN\n    RETURN p_value;\nEND;\n$$;"
            )
        } else {
            format!(
                "CREATE OR REPLACE PROCEDURE {name}(p_value integer)\nLANGUAGE plpgsql\nAS $$\nBEGIN\n    RAISE NOTICE 'called with %', p_value;\nEND;\n$$;"
            )
        })
    }

    /// X'…' is a bit string on PostgreSQL, not bytes; bytea is written in its hex form, as an
    /// escape string so a session with `standard_conforming_strings` off reads it the same.
    fn binary_literal(&self, value: &[u8]) -> String {
        format!("E'\\\\x{}'::bytea", hex_upper(value))
    }

    /// A value holding a backslash is written as an escape string (`E'…'`, backslashes
    /// doubled): a plain literal is read with backslash escapes once a session turns
    /// `standard_conforming_strings` off, and a value ending in a backslash would then swallow
    /// the closing quote. An escape string reads the same under either setting.
    fn escape_literal(&self, value: &str) -> String {
        if value.contains('\\') {
            format!("E'{}'", value.replace('\\', r"\\").replace('\'', "''"))
        } else {
            gogosql_sql::dialect::standard_literal(value)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::Value;

    #[test]
    fn literals_read_the_same_whatever_standard_conforming_strings_says() {
        let d = PostgreSqlDialect::instance();
        assert_eq!(d.escape_literal("it's"), "'it''s'");
        assert_eq!(d.escape_literal(r"C:\new\"), r"E'C:\\new\\'");
        assert_eq!(d.escape_literal(r"a\'"), r"E'a\\'''");
        assert_eq!(d.binary_literal(&[0xab]), r"E'\\xAB'::bytea");
    }

    #[test]
    fn interval_literals_keep_months_and_days() {
        let d = PostgreSqlDialect::instance();
        assert_eq!(
            d.format_literal(&Value::Interval(Interval::new(14, -3, 1_500_000))),
            "INTERVAL '1 year 2 months -3 days 00:00:01.500000'"
        );
        assert_eq!(
            d.format_literal(&Value::Interval(Interval::from_micros(0))),
            "INTERVAL '00:00:00'"
        );
    }
}
