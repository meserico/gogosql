//! SQL rules of Microsoft SQL Server and Azure SQL.
//!
//! Template Method: only the hooks where T-SQL differs from the standard are overridden here.

use crate::ddl::SqlServerDdlGenerator;
use chrono::{DateTime, FixedOffset, NaiveDateTime};
use gogosql_abstractions::{
    InferredColumnType, ProviderId, RoutineArgument, RoutineBodyRule, RoutineDefinition,
    RowLimitPlacement, SplitterOptions,
};
use gogosql_sql::dialect::{format_timestamp, hex_upper};
use gogosql_sql::{DdlGenerator, Dialect};
use std::sync::{Arc, LazyLock};

/// The identifier of the SQL Server engine, persisted in saved connections.
pub const PROVIDER_KEY: &str = "sqlserver";

/// SQL rules of SQL Server. Stateless, so one shared instance serves every session.
pub struct SqlServerDialect {
    options: SplitterOptions,
    ddl: SqlServerDdlGenerator,
}

static INSTANCE: LazyLock<Arc<SqlServerDialect>> =
    LazyLock::new(|| Arc::new(SqlServerDialect::new()));

impl SqlServerDialect {
    fn new() -> Self {
        Self {
            // GO is not a SQL statement but a batch separator the client acts on, so the splitter
            // has to recognize it or every multi-batch script would be sent as one command.
            options: SplitterOptions {
                supports_bracket_identifiers: true,
                supports_nested_block_comments: true,
                batch_separator_word: Some("GO"),
                // A procedure, function, trigger or view body runs to the end of its batch; T-SQL
                // allows nothing else in that batch, and its statements may end in semicolons.
                routine_bodies: RoutineBodyRule::UntilBatchSeparator,
                ..SplitterOptions::ansi()
            },
            ddl: SqlServerDdlGenerator,
        }
    }

    /// The shared instance.
    pub fn instance() -> Arc<SqlServerDialect> {
        INSTANCE.clone()
    }

    /// The literal without the Unicode prefix, for text that is plain ASCII by construction
    /// (timestamps), which SQL Server reads the same way with or without it.
    fn plain_literal(value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }
}

impl Dialect for SqlServerDialect {
    /// An API server cursor (`sp_cursoropen`), fast forward-only and read-only: it lives on the
    /// connection, outside any transaction, until `sp_cursorclose`. The batch returns its handle.
    fn open_cursor_sql(&self, _name: &str, query: &str) -> Option<String> {
        Some(format!(
            "DECLARE @gg_cursor int, @gg_scroll int = 16, @gg_cc int = 1, @gg_rows int;\n\
             EXEC sp_cursoropen @gg_cursor OUTPUT, {}, @gg_scroll OUTPUT, @gg_cc OUTPUT, @gg_rows OUTPUT;\n\
             SELECT @gg_cursor AS gg_cursor;",
            self.escape_literal(query)
        ))
    }

    /// `sp_cursorfetch` with fetch type 2 (NEXT).
    fn fetch_cursor_sql(&self, handle: &str, rows: usize) -> String {
        format!("EXEC sp_cursorfetch {handle}, 2, 0, {rows}")
    }

    fn close_cursor_sql(&self, handle: &str) -> String {
        format!("EXEC sp_cursorclose {handle}")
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

    /// SQL Server writes TOP before the selected columns.
    fn row_limit_placement(&self) -> RowLimitPlacement {
        RowLimitPlacement::LeadingTop
    }

    fn identifier_quotes(&self) -> (char, char) {
        ('[', ']')
    }

    /// `[` opens a character class inside LIKE, so it has to be escaped like `%` and `_`.
    fn like_wildcards(&self) -> &'static str {
        "%_["
    }

    /// A routine's body runs on to the batch separator, so the statement after it needs one: a
    /// DROP written straight after END became part of the routine being created.
    fn script_separator(&self) -> String {
        "\nGO\n\n".to_string()
    }

    /// SQL Server changes a view in place; it has no CREATE OR REPLACE.
    fn view_replace_prefix(&self) -> &'static str {
        "ALTER VIEW"
    }

    fn cast_to_text(&self, expr: &str) -> String {
        format!("CAST({expr} AS NVARCHAR(MAX))")
    }

    fn column_type_name(&self, kind: InferredColumnType) -> String {
        match kind {
            InferredColumnType::WholeNumber => "bigint",
            InferredColumnType::FractionalNumber => "decimal(38, 10)",
            InferredColumnType::Boolean => "bit",
            InferredColumnType::Date => "date",
            InferredColumnType::DateTime => "datetime2",
            InferredColumnType::ZonedDateTime => "datetimeoffset",
            InferredColumnType::Text => "nvarchar(4000)",
        }
        .to_string()
    }

    fn write_routine_template(
        &self,
        schema: Option<&str>,
        name: &str,
        is_function: bool,
    ) -> Option<String> {
        let name = self.qualified_name(Some(schema.unwrap_or("dbo")), name);
        Some(if is_function {
            format!(
                "CREATE FUNCTION {name} (@p_value int)\nRETURNS int\nAS\nBEGIN\n    RETURN @p_value;\nEND;"
            )
        } else {
            format!(
                "CREATE PROCEDURE {name} @p_value int\nAS\nBEGIN\n    SET NOCOUNT ON;\n    SELECT @p_value AS value;\nEND;"
            )
        })
    }

    fn boolean_literal(&self, value: bool) -> String {
        if value { "1" } else { "0" }.to_string()
    }

    fn binary_literal(&self, value: &[u8]) -> String {
        format!("0x{}", hex_upper(value))
    }

    /// With the T, the format is ISO 8601, which SQL Server reads the same way whatever the
    /// session's language; with a space, a datetime column reads it as year-day-month under some.
    fn datetime_literal(&self, value: &NaiveDateTime) -> String {
        Self::plain_literal(&format_timestamp(value, 'T'))
    }

    fn datetime_tz_literal(&self, value: &DateTime<FixedOffset>) -> String {
        Self::plain_literal(&format!(
            "{}{}",
            format_timestamp(&value.naive_local(), 'T'),
            value.format("%:z")
        ))
    }

    /// Always a Unicode literal: without the N prefix, text the database's code page cannot hold
    /// (Cyrillic, Greek, CJK) is turned into question marks before it reaches the column.
    fn escape_literal(&self, value: &str) -> String {
        format!("N{}", Self::plain_literal(value))
    }

    /// SQL Server changes a routine's body with ALTER, which keeps its permissions.
    ///
    /// A body that already replaces itself (`CREATE OR ALTER`, `ALTER`) is left as written: turning
    /// its CREATE into ALTER would give `ALTER OR ALTER`, which does not parse.
    ///
    /// Leading whitespace and comments (a scripted routine's header) are kept as written and
    /// skipped before the keyword is read.
    fn write_routine_replace_in_place(&self, _routine: &RoutineDefinition, body: &str) -> String {
        // The first three significant tokens, so `CREATE  OR\nALTER` is recognised however
        // it is spaced.
        let tokens = gogosql_sql::tokenizer::tokenize(body, Some(&self.options));
        let mut words = tokens.iter().filter(|t| t.is_significant());
        let Some(first) = words.next() else {
            return body.to_string();
        };
        let is = |token: Option<&gogosql_sql::Token<'_>>, word: &str| {
            token.is_some_and(|t| t.text.eq_ignore_ascii_case(word))
        };
        if !first.text.eq_ignore_ascii_case("CREATE")
            || (is(words.next(), "OR") && is(words.next(), "ALTER"))
        {
            return body.to_string();
        }
        let (header, statement) = body.split_at(first.start);
        format!("{header}ALTER{}", &statement[first.text.len()..])
    }

    /// SQL Server has no CALL: a procedure is run with EXEC, and its arguments are passed by name
    /// where the catalogue named them, which is what makes a call with several optional
    /// parameters readable.
    fn write_routine_call(
        &self,
        routine: &RoutineDefinition,
        arguments: &[RoutineArgument],
    ) -> String {
        let name = self.qualified_name(routine.schema_name.as_deref(), &routine.name);
        if routine.is_function {
            let values = arguments
                .iter()
                .map(|a| a.value.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            // A table-valued function (the information schema reports its type as TABLE) is
            // read from like a table; a scalar one is selected.
            let returns_table = routine
                .return_type_name
                .as_deref()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("TABLE"));
            return if returns_table {
                format!("SELECT * FROM {name}({values});")
            } else {
                format!("SELECT {name}({values});")
            };
        }
        // The catalogue reports a parameter's name with the marker already on it; adding another
        // one produced @@p_value, which SQL Server reads as a global variable.
        let values: Vec<String> = arguments
            .iter()
            .map(|a| {
                if a.name.is_empty() {
                    a.value.clone()
                } else if a.name.starts_with('@') {
                    format!("{} = {}", a.name, a.value)
                } else {
                    format!("{} = {}", self.parameter_reference(&a.name), a.value)
                }
            })
            .collect();
        let written = values.join(", ");
        if written.is_empty() {
            format!("EXEC {name};")
        } else {
            format!("EXEC {name} {written};")
        }
    }
}

/// Reserved words offered by completion and highlighted as keywords.
pub const KEYWORDS: &[&str] = &[
    "ADD",
    "ALL",
    "ALTER",
    "AND",
    "ANY",
    "AS",
    "ASC",
    "BACKUP",
    "BEGIN",
    "BETWEEN",
    "BREAK",
    "BULK",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "CHECKPOINT",
    "CLOSE",
    "CLUSTERED",
    "COALESCE",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONSTRAINT",
    "CONTINUE",
    "CONVERT",
    "CREATE",
    "CROSS",
    "CURRENT_TIMESTAMP",
    "CURSOR",
    "DATABASE",
    "DBCC",
    "DEALLOCATE",
    "DECLARE",
    "DEFAULT",
    "DELETE",
    "DENY",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXEC",
    "EXECUTE",
    "EXISTS",
    "FETCH",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "FUNCTION",
    "GOTO",
    "GRANT",
    "GROUP",
    "HAVING",
    "IDENTITY",
    "IF",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "MERGE",
    "NOCHECK",
    "NONCLUSTERED",
    "NOT",
    "NULL",
    "NULLIF",
    "OFFSET",
    "ON",
    "OPEN",
    "OPTION",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "PERCENT",
    "PIVOT",
    "PRIMARY",
    "PRINT",
    "PROCEDURE",
    "RAISERROR",
    "REFERENCES",
    "RETURN",
    "REVERT",
    "REVOKE",
    "RIGHT",
    "ROLLBACK",
    "ROWCOUNT",
    "SCHEMA",
    "SELECT",
    "SET",
    "TABLE",
    "THEN",
    "TOP",
    "TRANSACTION",
    "TRIGGER",
    "TRUNCATE",
    "TRY",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USE",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WHILE",
    "WITH",
];

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn routine(name: &str, is_function: bool) -> RoutineDefinition {
        RoutineDefinition {
            name: name.into(),
            schema_name: Some("dbo".into()),
            is_function,
            return_type_name: None,
            parameters: Vec::new(),
        }
    }

    #[test]
    fn uses_brackets_and_top_rather_than_limit() {
        let d = SqlServerDialect::instance();
        assert_eq!(d.quote_identifier("my table"), "[my table]");
        assert_eq!(d.quote_identifier("a]b"), "[a]]b]");
        let sql = d.build_row_limited_select("[dbo].[t]", 10);
        assert!(sql.contains("TOP (10)") && !sql.contains("LIMIT"), "{sql}");
    }

    #[test]
    fn splits_on_the_go_batch_separator_but_not_inside_a_string() {
        let d = SqlServerDialect::instance();
        let statements = d.split("SELECT 1\nGO\nSELECT 2\n");
        assert_eq!(statements.len(), 2);
        assert_eq!(statements[0].text, "SELECT 1");
        assert_eq!(d.split("SELECT 'GO' AS marker").len(), 1);
        assert_eq!(d.split("SELECT 1; SELECT 2").len(), 2);
    }

    #[test]
    fn writes_literals_the_engine_reads_back() {
        let d = SqlServerDialect::instance();
        assert_eq!(d.escape_literal("it's"), "N'it''s'");
        let at = NaiveDate::from_ymd_opt(2024, 1, 2)
            .unwrap()
            .and_hms_milli_opt(3, 4, 5, 120)
            .unwrap();
        assert_eq!(d.datetime_literal(&at), "'2024-01-02T03:04:05.12'");
        assert_eq!(d.binary_literal(&[0xDE, 0xAD]), "0xDEAD");
        assert_eq!(d.boolean_literal(true), "1");
        assert_eq!(d.parameter_reference("p0"), "@p0");
        assert!(d.supports_as_for_table_alias());
    }

    #[test]
    fn changes_a_view_in_place() {
        let d = SqlServerDialect::instance();
        let script = d.write_view_replace(
            Some("dbo"),
            "v_orders",
            "CREATE VIEW dbo.v_orders AS SELECT 1 AS n",
        );
        assert!(script.starts_with("ALTER VIEW"), "{script}");
        assert!(script.contains("SELECT 1 AS n"));
    }

    #[test]
    fn calls_a_procedure_by_named_argument() {
        let d = SqlServerDialect::instance();
        let mut procedure = routine("purge", false);
        procedure.schema_name = Some("app".into());
        let arguments = [RoutineArgument {
            name: "p_value".into(),
            value: "42".into(),
        }];
        assert_eq!(
            d.write_routine_call(&procedure, &arguments),
            "EXEC [app].[purge] @p_value = 42;"
        );
    }

    #[test]
    fn calls_a_scalar_function_with_select_and_a_table_function_from_select_star() {
        let d = SqlServerDialect::instance();
        let arguments = [RoutineArgument {
            name: "@v".into(),
            value: "2".into(),
        }];
        let mut scalar = routine("double_it", true);
        scalar.return_type_name = Some("int".into());
        assert_eq!(
            d.write_routine_call(&scalar, &arguments),
            "SELECT [dbo].[double_it](2);"
        );
        let mut table = routine("orders_of", true);
        table.return_type_name = Some("TABLE".into());
        assert_eq!(
            d.write_routine_call(&table, &arguments),
            "SELECT * FROM [dbo].[orders_of](2);"
        );
    }

    #[test]
    fn replaces_a_routine_with_alter() {
        let d = SqlServerDialect::instance();
        let body =
            "CREATE FUNCTION dbo.double_it (@v int) RETURNS int AS BEGIN RETURN @v * 2; END;";
        assert!(
            d.write_routine_replace(&routine("double_it", true), body)
                .starts_with("ALTER FUNCTION")
        );
        // A name differing only in case is the same routine: changed in place, never dropped.
        let same = d.write_routine_replace(
            &routine("Count_Orders", false),
            "CREATE PROCEDURE dbo.count_orders AS SELECT 1;",
        );
        assert!(
            same.starts_with("ALTER PROCEDURE") && !same.contains("DROP"),
            "{same}"
        );
    }

    #[test]
    fn a_commented_header_is_kept_and_the_create_still_becomes_alter() {
        let d = SqlServerDialect::instance();
        let body = "-- author: ops\n/* changed /* nested */ 2026 */\n  CREATE PROCEDURE dbo.count_orders AS SELECT 1;";
        let script = d.write_routine_replace(&routine("count_orders", false), body);
        assert_eq!(
            script,
            "-- author: ops\n/* changed /* nested */ 2026 */\n  ALTER PROCEDURE dbo.count_orders AS SELECT 1;"
        );
        let header_only = "-- CREATE PROCEDURE in a comment only";
        assert_eq!(
            d.write_routine_replace_in_place(&routine("count_orders", false), header_only),
            header_only
        );
    }

    #[test]
    fn a_create_or_alter_body_is_left_as_written() {
        // Must not become ALTER OR ALTER, which does not parse.
        let d = SqlServerDialect::instance();
        for spaced in [
            "CREATE  OR ALTER PROCEDURE dbo.count_orders AS SELECT 1;",
            "create\nor /* x */ alter PROCEDURE dbo.count_orders AS SELECT 1;",
        ] {
            assert_eq!(
                d.write_routine_replace(&routine("count_orders", false), spaced),
                spaced
            );
        }
        let body = "CREATE OR ALTER PROCEDURE dbo.count_orders AS SELECT 1;";
        assert_eq!(
            d.write_routine_replace(&routine("count_orders", false), body),
            body
        );
    }

    #[test]
    fn a_renamed_routine_is_created_then_the_old_one_dropped() {
        let d = SqlServerDialect::instance();
        let body = "CREATE PROCEDURE dbo.count_orders_v2 AS\nBEGIN\n    SELECT 1;\nEND;";
        let script = d.write_routine_replace(&routine("count_orders", false), body);
        assert!(script.contains("END;\nGO\n"), "{script}");
        assert!(
            script.ends_with("DROP PROCEDURE [dbo].[count_orders];"),
            "{script}"
        );
    }

    #[test]
    fn offers_a_routine_to_start_from() {
        let d = SqlServerDialect::instance();
        assert!(
            d.write_routine_template(Some("s"), "new_procedure", false)
                .is_some_and(|t| !t.trim().is_empty())
        );
        assert!(
            d.write_routine_template(Some("s"), "new_function", true)
                .is_some_and(|t| !t.trim().is_empty())
        );
    }
}
