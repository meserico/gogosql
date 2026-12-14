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
    /// What ends a statement written for this engine: nothing for Oracle, which rejects a
    /// semicolon on a plain query, `;` elsewhere.
    terminator: &'static str,
    /// Whether one INSERT may carry several rows: only for an engine known to accept it.
    multi_row_values: bool,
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
        Self::for_dbms_version(dbms_name, "", quote)
    }

    /// [`OdbcDialect::for_dbms`] knowing the DBMS version as well (`SQL_DBMS_VER`), which
    /// decides the row-limit syntax where an engine changed it (Oracle before 12c).
    pub fn for_dbms_version(
        dbms_name: &str,
        dbms_version: &str,
        quote: Option<char>,
    ) -> OdbcDialect {
        let quote = quote
            .filter(|c| !c.is_whitespace() && *c != '\0')
            .unwrap_or('"');
        // The lexical rules of the engine the driver names; for an unknown one, ANSI with the
        // driver's quote (a backtick or bracket quote makes those names), read every way by the
        // fail-closed checks.
        let splitter = SplitterOptions::for_dbms(dbms_name, quote);
        OdbcDialect {
            splitter,
            ddl: OdbcDdlGenerator,
            quote,
            row_limit: row_limit_for(dbms_name, dbms_version),
            terminator: if dbms_name.to_ascii_lowercase().contains("oracle") {
                ""
            } else {
                ";"
            },
            multi_row_values: multi_row_values_for(dbms_name, dbms_version),
        }
    }

    /// The row-limit syntax known for this engine, if any.
    pub fn row_limit(&self) -> Option<RowLimitPlacement> {
        self.row_limit
    }
}

/// The row-limit syntax of a DBMS by the name and version its driver reports; `None` when
/// unknown (Access, Firebird, Informix, ...), so no syntax the engine may reject is ever written.
/// Oracle follows the native provider's rule: ROWNUM before 12c, FETCH FIRST after.
pub fn row_limit_for(dbms_name: &str, dbms_version: &str) -> Option<RowLimitPlacement> {
    let name = dbms_name.to_ascii_lowercase();
    let has = |needle: &str| name.contains(needle);
    if has("sql server") || has("sybase") || has("adaptive server") {
        Some(RowLimitPlacement::LeadingTop)
    } else if has("oracle") {
        Some(RowLimitPlacement::for_oracle_version(dbms_version))
    } else if has("db2") {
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

/// Whether the DBMS the driver names takes a VALUES list of several rows. Oracle does from 23ai
/// on; the engines below always have; anything unknown (Access, file drivers, ...) gets one row
/// per INSERT, which works on all.
pub fn multi_row_values_for(dbms_name: &str, dbms_version: &str) -> bool {
    let name = dbms_name.to_ascii_lowercase();
    if name.contains("oracle") {
        let major = dbms_version
            .trim()
            .split(['.', ' '])
            .next()
            .and_then(|m| m.parse::<u32>().ok());
        return major.is_some_and(|m| m >= 23);
    }
    [
        "sql server",
        "postgres",
        "mysql",
        "mariadb",
        "db2",
        "sqlite",
        "duckdb",
        "snowflake",
        "clickhouse",
        "redshift",
        "vertica",
    ]
    .iter()
    .any(|n| name.contains(n))
}

impl Dialect for OdbcDialect {
    /// Several rows per INSERT only where the engine is known to accept them
    /// ([`multi_row_values_for`]).
    fn multi_row_values(&self) -> bool {
        self.multi_row_values
    }

    /// Many ODBC drivers report every server error, a missing table or a refused value alike,
    /// as `HY000`; a lost connection is reported apart (class 08), so here `HY000` ends only
    /// its statement.
    fn error_scope(&self, error: &gogosql_abstractions::GgsError) -> gogosql_sql::ErrorScope {
        match error {
            gogosql_abstractions::GgsError::Database {
                sql_state: Some(state),
                ..
            } if state == "HY000" && !error.is_connection_lost() => {
                gogosql_sql::ErrorScope::Statement
            }
            _ => gogosql_sql::standard_error_scope(error),
        }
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

    fn identifier_quotes(&self) -> (char, char) {
        (self.quote, self.quote)
    }

    /// The engine's own syntax where known; otherwise LIMIT, the most common, for callers that
    /// must write some limit (paging). Previews go through `build_row_limited_select`, which
    /// writes none for an unknown engine.
    fn row_limit_placement(&self) -> RowLimitPlacement {
        self.row_limit.unwrap_or(RowLimitPlacement::TrailingLimit)
    }

    /// An unknown engine gets no SQL limit for paging either, nor one whose limit has no OFFSET
    /// form (ROWNUM): `max_rows` caps the read.
    fn page_row_limit(&self) -> Option<RowLimitPlacement> {
        self.row_limit.filter(|p| p.can_page())
    }

    fn statement_terminator(&self) -> &'static str {
        self.terminator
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
