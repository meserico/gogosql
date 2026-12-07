//! The most conservative SQL rules the application has.
//!
//! Nothing is known about the engine behind an ODBC driver, so only what every SQL dialect agrees
//! on is assumed: double-quoted identifiers, single-quoted literals, and no engine-specific quoting
//! or comment extensions. Template Method: only the parameter hooks are overridden.

use crate::ddl::OdbcDdlGenerator;
use gogosql_abstractions::{ProviderId, RowLimitPlacement, SplitterOptions};
use gogosql_sql::{DdlGenerator, Dialect};
use std::sync::{Arc, LazyLock};

/// The engine key persisted in saved connections.
pub const PROVIDER_KEY: &str = "odbc";

/// SQL rules for an engine behind ODBC. The shared instance knows nothing of the engine; once
/// connected, [`OdbcDialect::for_dbms`] refines it with what the driver reports.
pub struct OdbcDialect {
    splitter: SplitterOptions,
    ddl: OdbcDdlGenerator,
    quote: char,
    /// How a row limit is written; `None` where the engine's syntax is unknown, in which case no
    /// limit is written and the driver's `max_rows` cap trims the result on the client.
    row_limit: Option<RowLimitPlacement>,
}

static INSTANCE: LazyLock<Arc<OdbcDialect>> =
    LazyLock::new(|| Arc::new(OdbcDialect::for_dbms("", None)));

impl OdbcDialect {
    /// The shared dialect for an engine not yet known.
    pub fn instance() -> Arc<OdbcDialect> {
        INSTANCE.clone()
    }

    /// The dialect for the DBMS the driver names (`SQL_DBMS_NAME`) and the identifier quote it
    /// reports (`SQL_IDENTIFIER_QUOTE_CHAR`; a space or nothing means "no quoting", where the
    /// standard double quote is the least bad guess).
    pub fn for_dbms(dbms_name: &str, quote: Option<char>) -> OdbcDialect {
        let quote = quote
            .filter(|c| !c.is_whitespace() && *c != '\0')
            .unwrap_or('"');
        // A backtick or bracket quote makes those names: the splitter must not read a `;` or
        // `--` inside one as the end of a statement or a comment.
        let splitter = SplitterOptions {
            supports_backtick_identifiers: quote == '`',
            supports_bracket_identifiers: quote == '[',
            ..SplitterOptions::ansi()
        };
        OdbcDialect {
            splitter,
            ddl: OdbcDdlGenerator,
            quote,
            row_limit: row_limit_for(dbms_name),
        }
    }

    /// The row-limit syntax known for this engine, if any.
    pub fn row_limit(&self) -> Option<RowLimitPlacement> {
        self.row_limit
    }
}

/// The row-limit syntax of a DBMS by the name its driver reports; `None` when unknown (Access,
/// Firebird, Informix, ...), so no syntax the engine may reject is ever written.
pub fn row_limit_for(dbms_name: &str) -> Option<RowLimitPlacement> {
    let name = dbms_name.to_ascii_lowercase();
    let has = |needle: &str| name.contains(needle);
    if has("sql server") || has("sybase") || has("adaptive server") {
        Some(RowLimitPlacement::LeadingTop)
    } else if has("oracle") || has("db2") {
        Some(RowLimitPlacement::TrailingFetchFirst)
    } else if [
        "postgres",
        "mysql",
        "mariadb",
        "sqlite",
        "duckdb",
        "snowflake",
        "clickhouse",
        "redshift",
        "vertica",
    ]
    .iter()
    .any(|n| has(n))
    {
        Some(RowLimitPlacement::TrailingLimit)
    } else {
        None
    }
}

impl Dialect for OdbcDialect {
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

    fn identifier_quotes(&self) -> (char, char) {
        (self.quote, self.quote)
    }

    /// The engine's own syntax where known; otherwise LIMIT, the most common, for callers that
    /// must write some limit (paging). Previews go through `build_row_limited_select`, which
    /// writes none for an unknown engine.
    fn row_limit_placement(&self) -> RowLimitPlacement {
        self.row_limit.unwrap_or(RowLimitPlacement::TrailingLimit)
    }

    /// An unknown engine gets no SQL limit for paging either: `max_rows` caps the read.
    fn page_row_limit(&self) -> Option<RowLimitPlacement> {
        self.row_limit
    }

    /// No limit is written for an unknown engine: the driver's `max_rows` cap trims the rows.
    fn build_row_limited_select(&self, qualified_name: &str, row_count: u32) -> String {
        if self.row_limit.is_some() {
            let mut sql = String::from("SELECT ");
            gogosql_sql::dialect::append_leading_limit(
                &mut sql,
                self.row_limit_placement(),
                row_count,
            );
            sql.push_str("*\nFROM ");
            sql.push_str(qualified_name);
            gogosql_sql::dialect::append_trailing_limit(
                &mut sql,
                self.row_limit_placement(),
                row_count,
            );
            sql.push_str(self.statement_terminator());
            sql
        } else {
            format!(
                "SELECT *\nFROM {qualified_name}{}",
                self.statement_terminator()
            )
        }
    }

    /// ODBC has no named parameters at all: every value is a bare question mark, bound by
    /// position, which is why statements are built with their parameters in the order they appear.
    fn parameter_reference(&self, _name: &str) -> String {
        "?".to_string()
    }

    /// The driver binds by position and ignores the name, so the name is kept as given.
    fn parameter_binding_name(&self, name: &str) -> String {
        name.to_string()
    }
}

/// Only the words every SQL dialect reserves.
const KEYWORDS: &[&str] = &[
    "ALL",
    "ALTER",
    "AND",
    "ANY",
    "AS",
    "ASC",
    "BETWEEN",
    "BY",
    "CASE",
    "CAST",
    "CHECK",
    "COLUMN",
    "COMMIT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "FETCH",
    "FOREIGN",
    "FROM",
    "FULL",
    "GRANT",
    "GROUP",
    "HAVING",
    "IN",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "NOT",
    "NULL",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "PRIMARY",
    "REFERENCES",
    "REVOKE",
    "RIGHT",
    "ROLLBACK",
    "SELECT",
    "SET",
    "TABLE",
    "THEN",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WITH",
];
