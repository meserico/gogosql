//! SQL rules of DuckDB, which follows PostgreSQL closely.
//!
//! Template Method: only the hooks where DuckDB departs from the standard are overridden.

use crate::ddl::DuckDbDdlGenerator;
use gogosql_abstractions::{InferredColumnType, Interval, ProviderId, SplitterOptions};
use gogosql_sql::{DdlGenerator, Dialect};
use std::sync::{Arc, LazyLock};

/// The engine key persisted in saved connections.
pub const PROVIDER_KEY: &str = "duckdb";

/// SQL rules of DuckDB. Stateless, so one shared instance serves every session.
pub struct DuckDbDialect {
    splitter: SplitterOptions,
    ddl: DuckDbDdlGenerator,
}

static INSTANCE: LazyLock<Arc<DuckDbDialect>> = LazyLock::new(|| {
    Arc::new(DuckDbDialect {
        splitter: SplitterOptions::duckdb(),
        ddl: DuckDbDdlGenerator,
    })
});

impl DuckDbDialect {
    /// The shared dialect instance.
    pub fn instance() -> Arc<DuckDbDialect> {
        INSTANCE.clone()
    }
}

impl Dialect for DuckDbDialect {
    /// Months, days and time written apart, so none is folded into another.
    fn interval_literal(&self, value: &Interval) -> String {
        format!("INTERVAL {}", self.escape_literal(&value.to_words()))
    }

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
        format!("CAST({expr} AS VARCHAR)")
    }

    fn column_type_name(&self, kind: InferredColumnType) -> String {
        match kind {
            InferredColumnType::WholeNumber => "BIGINT",
            InferredColumnType::FractionalNumber => "DECIMAL(38, 10)",
            InferredColumnType::Boolean => "BOOLEAN",
            InferredColumnType::Date => "DATE",
            InferredColumnType::DateTime => "TIMESTAMP",
            InferredColumnType::ZonedDateTime => "TIMESTAMPTZ",
            InferredColumnType::Text => "VARCHAR",
        }
        .to_string()
    }

    /// DuckDB reads a blob from text in which every byte is written as `\xNN`.
    fn binary_literal(&self, value: &[u8]) -> String {
        // Written into one buffer sized up front: no allocation per byte.
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut out = String::with_capacity(value.len() * 4 + 8);
        out.push('\'');
        for byte in value {
            out.push_str("\\x");
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
        out.push_str("'::BLOB");
        out
    }

    /// A DuckDB named parameter is introduced by a dollar sign.
    fn parameter_reference(&self, name: &str) -> String {
        format!("${name}")
    }

    /// The driver wants the name without the dollar sign.
    fn parameter_binding_name(&self, name: &str) -> String {
        name.to_string()
    }
}

/// Reserved words, upper case.
pub const KEYWORDS: &[&str] = &[
    "ALL",
    "ALTER",
    "ANALYZE",
    "AND",
    "ANTI",
    "ANY",
    "AS",
    "ASC",
    "ASOF",
    "ATTACH",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASE",
    "CAST",
    "CHECK",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "COPY",
    "CREATE",
    "CROSS",
    "DELETE",
    "DESC",
    "DESCRIBE",
    "DETACH",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXCLUDE",
    "EXISTS",
    "EXPLAIN",
    "EXPORT",
    "FALSE",
    "FILTER",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "IF",
    "ILIKE",
    "IMPORT",
    "IN",
    "INNER",
    "INSERT",
    "INSTALL",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "LATERAL",
    "LEFT",
    "LIKE",
    "LIMIT",
    "LOAD",
    "MACRO",
    "NATURAL",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "PIVOT",
    "PRAGMA",
    "PRIMARY",
    "QUALIFY",
    "REPLACE",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "SAMPLE",
    "SELECT",
    "SEMI",
    "SET",
    "SUMMARIZE",
    "TABLE",
    "THEN",
    "TRUE",
    "UNION",
    "UNIQUE",
    "UNPIVOT",
    "UPDATE",
    "USING",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
];
