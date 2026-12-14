//! SQL rules of Oracle Database.
//!
//! Template Method: only the hooks where Oracle differs from the standard are overridden here.

use crate::ddl::OracleDdlGenerator;
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime};
use gogosql_abstractions::{
    InferredColumnType, ProviderId, RoutineArgument, RoutineDefinition, RowLimitPlacement,
    SplitterOptions,
};
use gogosql_sql::dialect::{format_timestamp, hex_upper};
use gogosql_sql::{DdlGenerator, Dialect};
use std::sync::{Arc, LazyLock};

/// The identifier of the Oracle engine, persisted in saved connections.
pub const PROVIDER_KEY: &str = "oracle";

/// The longest string literal Oracle's SQL accepts, in bytes.
const LITERAL_MAX_BYTES: usize = 4000;

/// The longest RAW literal (`HEXTORAW`) Oracle's SQL accepts, in bytes.
const RAW_LITERAL_MAX_BYTES: usize = 2000;

/// Marks a binary literal too long for SQL, for [`large_blobs_in_plsql`].
const LARGE_BLOB_MARK: &str = "/*ggs:blob*/";

/// Hex digits per `DBMS_LOB.APPEND` piece: a PL/SQL literal holds up to 32767 bytes.
const PLSQL_HEX_PIECE: usize = 32_000;

/// Rewrites a statement whose marked binary literals are too long for SQL into an anonymous
/// PL/SQL block (ending `END;`) that builds each one as a temporary BLOB; `Err` gives back a
/// statement with nothing to build. The marks are found only outside quoted strings, quoted
/// names and comments, so a text value that spells one stays text and an apostrophe in a
/// comment does not hide the marks after it.
pub fn large_blobs_in_plsql(statement: String) -> Result<String, String> {
    if !statement.contains(LARGE_BLOB_MARK) {
        return Err(statement);
    }
    let mut body = String::with_capacity(statement.len());
    let mut blobs: Vec<&str> = Vec::new();
    let mut quote: Option<u8> = None;
    let bytes = statement.as_bytes();
    let mut i = 0;
    let mut copied = 0;
    let opening = format!("{LARGE_BLOB_MARK}HEXTORAW('");
    // Compared on bytes: every marker is ASCII, and the scan steps one byte at a time, so a
    // non-ASCII character outside quotes never becomes a slice boundary.
    let at = |i: usize, pattern: &[u8]| bytes[i..].starts_with(pattern);
    let find_from = |from: usize, pattern: &[u8]| {
        bytes[from..]
            .windows(pattern.len())
            .position(|w| w == pattern)
            .map(|n| from + n)
    };
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'\'' || b == b'"' => quote = Some(b),
            None if at(i, opening.as_bytes()) => {
                let start = i + opening.len();
                if let Some(end) = find_from(start, b"'") {
                    // Both ends sit on ASCII bytes, so these slices are on char boundaries.
                    body.push_str(&statement[copied..i]);
                    blobs.push(&statement[start..end]);
                    body.push_str(&format!("ggs_blob_{}", blobs.len()));
                    // Past the closing quote and parenthesis.
                    i = end + 2;
                    copied = i;
                    continue;
                }
            }
            // Comments are skipped whole, so a quote inside one does not open a string.
            None if at(i, b"--") => {
                i = find_from(i, b"\n").unwrap_or(bytes.len());
                continue;
            }
            None if at(i, b"/*") => {
                i = find_from(i + 2, b"*/").map_or(bytes.len(), |n| n + 2);
                continue;
            }
            None => {}
        }
        i += 1;
    }
    if blobs.is_empty() {
        return Err(statement);
    }
    body.push_str(&statement[copied..]);
    let mut block = String::with_capacity(statement.len() + 256 * (blobs.len() + 1));
    block.push_str("DECLARE\n");
    for n in 1..=blobs.len() {
        block.push_str(&format!("    ggs_blob_{n} BLOB;\n"));
    }
    block.push_str("BEGIN\n");
    for (n, hex) in blobs.iter().enumerate() {
        let n = n + 1;
        block.push_str(&format!(
            "    DBMS_LOB.CREATETEMPORARY(ggs_blob_{n}, TRUE);\n"
        ));
        for piece in hex.as_bytes().chunks(PLSQL_HEX_PIECE) {
            block.push_str(&format!("    DBMS_LOB.APPEND(ggs_blob_{n}, HEXTORAW('"));
            // Hex digits are ASCII: every chunk is valid text.
            block.push_str(std::str::from_utf8(piece).unwrap_or_default());
            block.push_str("'));\n");
        }
    }
    block.push_str("    ");
    block.push_str(&body);
    block.push_str(";\n");
    for n in 1..=blobs.len() {
        block.push_str(&format!("    DBMS_LOB.FREETEMPORARY(ggs_blob_{n});\n"));
    }
    block.push_str("END;");
    Ok(block)
}

/// SQL rules of Oracle. Stateless, so one shared instance serves every session.
pub struct OracleDialect {
    options: SplitterOptions,
    ddl: OracleDdlGenerator,
    /// The server predates 12c, which brought FETCH FIRST: a preview is limited with ROWNUM.
    pre_12c: bool,
}

static INSTANCE: LazyLock<Arc<OracleDialect>> =
    LazyLock::new(|| Arc::new(OracleDialect::new(false, false)));
static INSTANCE_11G: LazyLock<Arc<OracleDialect>> =
    LazyLock::new(|| Arc::new(OracleDialect::new(true, true)));
/// 12c and later without column collations (before 12.2, or `MAX_STRING_SIZE = STANDARD`).
static INSTANCE_NO_COLLATION: LazyLock<Arc<OracleDialect>> =
    LazyLock::new(|| Arc::new(OracleDialect::new(false, true)));

impl OracleDialect {
    fn new(pre_12c: bool, collation_refused: bool) -> Self {
        Self {
            pre_12c,
            // A PL/SQL unit (an anonymous block, a procedure, a package, a trigger, a type) ends at
            // a line holding only a slash, the convention every Oracle script follows;
            // its own semicolons, the final END; included, are part of it.
            options: SplitterOptions::oracle(),
            ddl: OracleDdlGenerator { collation_refused },
        }
    }

    /// The shared instance.
    pub fn instance() -> Arc<OracleDialect> {
        INSTANCE.clone()
    }

    /// The dialect for a server of this version: before 12c, without FETCH FIRST.
    pub fn for_version(version: &str) -> Arc<OracleDialect> {
        match RowLimitPlacement::for_oracle_version(version) {
            RowLimitPlacement::WrappingRownum => INSTANCE_11G.clone(),
            _ => INSTANCE.clone(),
        }
    }

    /// The dialect for a server of `version` whose columns take a collation of their own or
    /// not (see [`collation_possible`]).
    pub fn for_server(version: &str, column_collation: bool) -> Arc<OracleDialect> {
        match RowLimitPlacement::for_oracle_version(version) {
            RowLimitPlacement::WrappingRownum => INSTANCE_11G.clone(),
            _ if column_collation => INSTANCE.clone(),
            _ => INSTANCE_NO_COLLATION.clone(),
        }
    }
}

/// Whether a server of `version` (12.2 brought column collations) whose `MAX_STRING_SIZE` is
/// `max_string_size` takes a collation on a column: only with `EXTENDED` (ORA-43929).
pub fn collation_possible(version: Option<(u32, u32, u32)>, max_string_size: &str) -> bool {
    version.is_some_and(|(major, minor, _)| (major, minor) >= (12, 2))
        && max_string_size.trim().eq_ignore_ascii_case("EXTENDED")
}

impl Dialect for OracleDialect {
    /// Oracle before 23ai refuses a VALUES list of several rows (ORA-00933).
    fn multi_row_values(&self) -> bool {
        false
    }

    /// Quoted names are exact, unquoted ones folded to upper case.
    fn identifier_rules(&self) -> gogosql_sql::identifiers::IdentifierRules {
        gogosql_sql::identifiers::IdentifierRules::FOLD_UPPER
    }

    fn provider_id(&self) -> ProviderId {
        ProviderId::new(PROVIDER_KEY)
    }

    fn splitter_options(&self) -> &SplitterOptions {
        &self.options
    }

    /// ROWID is a pseudo-column: quoted, it names a column no table can have. The grid finds a
    /// row of a table without a primary key by it (see `source`), so it is written bare.
    fn quote_identifier(&self, identifier: &str) -> String {
        if identifier == crate::source::ROWID {
            return identifier.to_string();
        }
        format!("\"{}\"", identifier.replace('"', "\"\""))
    }

    fn keywords(&self) -> &[&'static str] {
        KEYWORDS
    }

    fn ddl(&self) -> &dyn DdlGenerator {
        &self.ddl
    }

    /// FETCH FIRST from Oracle 12c onwards. Before 12c the only row limit is ROWNUM, around the
    /// whole query so its ORDER BY is honoured first; it has no OFFSET, so pages are read
    /// without a limit, capped by `max_rows` (the default `page_row_limit`).
    fn row_limit_placement(&self) -> RowLimitPlacement {
        if self.pre_12c {
            RowLimitPlacement::WrappingRownum
        } else {
            RowLimitPlacement::TrailingFetchFirst
        }
    }

    /// Oracle rejects a semicolon on a plain query.
    fn statement_terminator(&self) -> &'static str {
        ""
    }

    /// Oracle reserves AS for column aliases and rejects the whole statement when it appears
    /// after a table.
    fn supports_as_for_table_alias(&self) -> bool {
        false
    }

    /// A PL/SQL unit runs on to the slash that ends it, as in any Oracle script: without one the
    /// DROP after it was read as part of the routine being created.
    fn script_separator(&self) -> String {
        "\n/\n\n".to_string()
    }

    fn parameter_reference(&self, name: &str) -> String {
        format!(":{name}")
    }

    /// The driver wants the name without its colon.
    fn parameter_binding_name(&self, name: &str) -> String {
        name.to_string()
    }

    fn cast_to_text(&self, expr: &str) -> String {
        format!("TO_CHAR({expr})")
    }

    fn column_type_name(&self, kind: InferredColumnType) -> String {
        match kind {
            InferredColumnType::WholeNumber => "NUMBER(19)",
            InferredColumnType::FractionalNumber => "NUMBER(38, 10)",
            // Oracle has no boolean column type before 23c, so the portable choice is a small number.
            InferredColumnType::Boolean => "NUMBER(1)",
            InferredColumnType::Date | InferredColumnType::DateTime => "TIMESTAMP",
            InferredColumnType::ZonedDateTime => "TIMESTAMP WITH TIME ZONE",
            InferredColumnType::Text => "VARCHAR2(4000)",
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
                "CREATE OR REPLACE FUNCTION {name} (p_value IN NUMBER) RETURN NUMBER\nIS\nBEGIN\n    RETURN p_value;\nEND;"
            )
        } else {
            format!(
                "CREATE OR REPLACE PROCEDURE {name} (p_value IN NUMBER)\nIS\nBEGIN\n    NULL;\nEND;"
            )
        })
    }

    /// Oracle has no boolean column type before 23ai; flags are stored as numbers.
    fn boolean_literal(&self, value: bool) -> String {
        if value { "1" } else { "0" }.to_string()
    }

    /// A value over the 2000 bytes a RAW literal may hold has no SQL form at all (SQL cannot
    /// join BLOBs): it is marked here, and [`Dialect::finish_literal_statement`] builds it in a
    /// PL/SQL block around the statement.
    fn binary_literal(&self, value: &[u8]) -> String {
        if value.len() > RAW_LITERAL_MAX_BYTES {
            return format!("{LARGE_BLOB_MARK}HEXTORAW('{}')", hex_upper(value));
        }
        format!("HEXTORAW('{}')", hex_upper(value))
    }

    /// A statement holding marked large binary values becomes an anonymous block: each value
    /// is a temporary BLOB built with `DBMS_LOB.APPEND` of RAW pieces, and the statement uses
    /// the variable. The block ends with the slash line every Oracle script ends PL/SQL with.
    fn finish_literal_statement(
        &self,
        statement: String,
        end: gogosql_sql::StatementEnd<'_>,
    ) -> String {
        match large_blobs_in_plsql(statement) {
            Ok(block) => match end {
                gogosql_sql::StatementEnd::Script(_) => block + "\n/",
                gogosql_sql::StatementEnd::Executed => block,
            },
            Err(mut statement) => {
                if let gogosql_sql::StatementEnd::Script(terminator) = end {
                    statement.push_str(terminator);
                }
                statement
            }
        }
    }

    /// Oracle refuses a string literal over 4000 bytes (ORA-01704). A longer value is written as
    /// a concatenation of CLOB pieces, each a literal within the limit, so a generated INSERT
    /// of a long text reads back the same value.
    fn escape_literal(&self, value: &str) -> String {
        if value.len() <= LITERAL_MAX_BYTES {
            return gogosql_sql::dialect::standard_literal(value);
        }
        let mut out = String::with_capacity(value.len() + value.len() / 256 + 16);
        let mut start = 0;
        while start < value.len() {
            let mut end = (start + LITERAL_MAX_BYTES).min(value.len());
            while !value.is_char_boundary(end) {
                end -= 1;
            }
            if start > 0 {
                out.push_str(" || ");
            }
            out.push_str("TO_CLOB(");
            out.push_str(&gogosql_sql::dialect::standard_literal(&value[start..end]));
            out.push(')');
            start = end;
        }
        out
    }

    /// A typed literal, because a plain string is converted through the session's NLS date
    /// format, which differs between installations.
    fn datetime_literal(&self, value: &NaiveDateTime) -> String {
        format!("TIMESTAMP '{}'", format_timestamp(value, ' '))
    }

    fn datetime_tz_literal(&self, value: &DateTime<FixedOffset>) -> String {
        format!(
            "TIMESTAMP '{} {}'",
            format_timestamp(&value.naive_local(), ' '),
            value.format("%:z")
        )
    }

    fn date_literal(&self, value: &NaiveDate) -> String {
        format!("DATE '{}'", value.format("%Y-%m-%d"))
    }

    /// Oracle has no bare CALL statement in SQL and no SELECT without a table: a function is
    /// queried from dual, and a procedure runs inside an anonymous block.
    fn write_routine_call(
        &self,
        routine: &RoutineDefinition,
        arguments: &[RoutineArgument],
    ) -> String {
        let values: Vec<&str> = arguments.iter().map(|a| a.value.as_str()).collect();
        let call = format!(
            "{}({})",
            self.qualified_name(routine.schema_name.as_deref(), &routine.name),
            values.join(", ")
        );
        if routine.is_function {
            format!("SELECT {call} FROM dual")
        } else {
            format!("BEGIN {call}; END;")
        }
    }
}

/// Reserved words offered by completion and highlighted as keywords.
pub const KEYWORDS: &[&str] = &[
    "ACCESS",
    "ADD",
    "ALL",
    "ALTER",
    "AND",
    "ANY",
    "AS",
    "ASC",
    "AUDIT",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASE",
    "CHAR",
    "CHECK",
    "CLUSTER",
    "COLUMN",
    "COMMENT",
    "COMMIT",
    "CONNECT",
    "CONSTRAINT",
    "CREATE",
    "CURRENT",
    "CURSOR",
    "DATE",
    "DECIMAL",
    "DECLARE",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPTION",
    "EXCLUSIVE",
    "EXISTS",
    "FETCH",
    "FILE",
    "FLOAT",
    "FOR",
    "FOREIGN",
    "FROM",
    "FUNCTION",
    "GRANT",
    "GROUP",
    "HAVING",
    "IDENTIFIED",
    "IF",
    "IMMEDIATE",
    "IN",
    "INDEX",
    "INITIAL",
    "INNER",
    "INSERT",
    "INTEGER",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "LEFT",
    "LEVEL",
    "LIKE",
    "LOCK",
    "LONG",
    "LOOP",
    "MERGE",
    "MINUS",
    "MODE",
    "MODIFY",
    "NOAUDIT",
    "NOT",
    "NOWAIT",
    "NULL",
    "NUMBER",
    "OF",
    "OFFLINE",
    "ON",
    "ONLINE",
    "OPTION",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PACKAGE",
    "PARTITION",
    "PCTFREE",
    "PRIMARY",
    "PRIOR",
    "PROCEDURE",
    "PUBLIC",
    "RAW",
    "RENAME",
    "RESOURCE",
    "RETURN",
    "REVOKE",
    "RIGHT",
    "ROLLBACK",
    "ROW",
    "ROWID",
    "ROWNUM",
    "ROWS",
    "SELECT",
    "SEQUENCE",
    "SESSION",
    "SET",
    "SHARE",
    "SIZE",
    "SMALLINT",
    "START",
    "SUCCESSFUL",
    "SYNONYM",
    "SYSDATE",
    "TABLE",
    "THEN",
    "TO",
    "TRIGGER",
    "TRUNCATE",
    "UID",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USER",
    "USING",
    "VALIDATE",
    "VALUES",
    "VARCHAR",
    "VARCHAR2",
    "VIEW",
    "WHEN",
    "WHENEVER",
    "WHERE",
    "WITH",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_blob_scan_survives_non_ascii_outside_quotes() {
        let hex = "AB".repeat(RAW_LITERAL_MAX_BYTES + 1);
        let statement = format!(
            "INSERT INTO tabellà_città (c) VALUES ({LARGE_BLOB_MARK}HEXTORAW('{hex}')) -- è\n/* ü */"
        );
        let block = large_blobs_in_plsql(statement).expect("one blob to build");
        assert!(block.contains("INSERT INTO tabellà_città (c) VALUES (ggs_blob_1)"));
        assert!(block.contains("DBMS_LOB.APPEND(ggs_blob_1"));
    }

    fn routine(name: &str, is_function: bool) -> RoutineDefinition {
        RoutineDefinition {
            name: name.into(),
            schema_name: Some("GOGOSQL".into()),
            is_function,
            return_type_name: None,
            parameters: Vec::new(),
        }
    }

    #[test]
    fn uses_fetch_first_without_a_semicolon() {
        let sql = OracleDialect::instance().build_row_limited_select("\"HR\".\"EMPLOYEES\"", 50);
        assert!(
            sql.contains("FETCH FIRST 50 ROWS ONLY") && !sql.contains("LIMIT"),
            "{sql}"
        );
        assert!(!sql.ends_with(';'));
    }

    #[test]
    fn an_11g_server_gets_rownum() {
        let sql = OracleDialect::for_version("11.2.0.4.0").build_row_limited_select("\"T\"", 5);
        assert_eq!(
            sql,
            "SELECT *\nFROM (\nSELECT *\nFROM \"T\"\n)\nWHERE ROWNUM <= 5"
        );
        assert!(
            OracleDialect::for_version("19.3.0.0.0")
                .build_row_limited_select("\"T\"", 5)
                .contains("FETCH FIRST")
        );
        assert!(
            OracleDialect::for_version("")
                .build_row_limited_select("\"T\"", 5)
                .contains("FETCH FIRST")
        );
    }

    #[test]
    fn writes_literals_the_engine_reads_back() {
        let d = OracleDialect::instance();
        let at = NaiveDate::from_ymd_opt(2024, 1, 2)
            .unwrap()
            .and_hms_milli_opt(3, 4, 5, 120)
            .unwrap();
        assert_eq!(
            d.datetime_literal(&at),
            "TIMESTAMP '2024-01-02 03:04:05.12'"
        );
        assert_eq!(d.binary_literal(&[0xDE, 0xAD]), "HEXTORAW('DEAD')");
        assert_eq!(d.boolean_literal(true), "1");
        assert_eq!(d.escape_literal("it's"), "'it''s'");
        assert_eq!(
            d.date_literal(&NaiveDate::from_ymd_opt(2024, 1, 2).unwrap()),
            "DATE '2024-01-02'"
        );
    }

    #[test]
    fn a_text_over_the_literal_limit_is_written_in_clob_pieces() {
        let d = OracleDialect::instance();
        assert_eq!(d.escape_literal("it's"), "'it''s'");
        // 4001 bytes, with a two-byte character across the 4000-byte boundary.
        let value = format!("{}é{}", "a".repeat(3999), "b");
        let literal = d.escape_literal(&value);
        assert_eq!(
            literal,
            format!("TO_CLOB('{}') || TO_CLOB('éb')", "a".repeat(3999))
        );
    }

    #[test]
    fn a_long_binary_value_is_built_in_a_plsql_block() {
        let d = OracleDialect::instance();
        assert_eq!(d.binary_literal(&[0xAB; 2]), "HEXTORAW('ABAB')");
        let big = d.binary_literal(&[0x01; 20_000]);
        let statement = format!(
            "INSERT INTO \"T\" (\"A\", \"B\") VALUES ('/*ggs:blob*/HEXTORAW(''00'')', {big})"
        );
        let block = d.finish_literal_statement(statement, gogosql_sql::StatementEnd::Script(""));
        assert!(
            block.starts_with("DECLARE\n    ggs_blob_1 BLOB;\nBEGIN\n"),
            "{block}"
        );
        assert_eq!(block.matches("DBMS_LOB.APPEND(ggs_blob_1").count(), 2);
        assert!(block.contains("VALUES ('/*ggs:blob*/HEXTORAW(''00'')', ggs_blob_1);\n"));
        assert!(block.ends_with("END;\n/"));
        // Nothing to build: the statement is left alone.
        assert_eq!(
            d.finish_literal_statement(
                "SELECT 1 FROM dual".into(),
                gogosql_sql::StatementEnd::Script(";")
            ),
            "SELECT 1 FROM dual;"
        );
        // An apostrophe in a comment before the value does not hide its mark.
        let commented = d.finish_literal_statement(
            format!("-- the row's key\n/* it's */ INSERT INTO t VALUES ({big})"),
            gogosql_sql::StatementEnd::Executed,
        );
        assert!(commented.contains("VALUES (ggs_blob_1);"), "{commented}");
        // Executed on its own, the block has no slash line.
        let executed = d.finish_literal_statement(
            format!("INSERT INTO t VALUES ({big})"),
            gogosql_sql::StatementEnd::Executed,
        );
        assert!(executed.ends_with("END;"), "{executed}");
    }

    #[test]
    fn binds_parameters_without_their_colon() {
        let d = OracleDialect::instance();
        assert_eq!(d.parameter_reference("p0"), ":p0");
        assert_eq!(d.parameter_binding_name("p0"), "p0");
        assert!(!d.supports_as_for_table_alias());
    }

    #[test]
    fn writes_a_view_again_with_or_replace() {
        let script = OracleDialect::instance().write_view_replace(
            None,
            "V_ORDERS",
            "CREATE VIEW V_ORDERS AS SELECT 1 AS n FROM DUAL",
        );
        assert!(script.starts_with("CREATE OR REPLACE VIEW"), "{script}");
    }

    #[test]
    fn a_plsql_block_runs_to_its_slash() {
        let d = OracleDialect::instance();
        let statements = d.split("BEGIN\n  NULL;\nEND;\n/\nSELECT 1 FROM dual\n");
        assert_eq!(statements.len(), 2, "{statements:?}");
        assert!(
            statements[0].text.ends_with("END;"),
            "{}",
            statements[0].text
        );
        assert_eq!(statements[1].text, "SELECT 1 FROM dual");
        assert_eq!(d.split("SELECT 1 FROM dual; SELECT 2 FROM dual").len(), 2);
    }

    #[test]
    fn a_renamed_routine_is_created_then_the_old_one_dropped() {
        let d = OracleDialect::instance();
        let body = "CREATE OR REPLACE FUNCTION \"GOGOSQL\".\"COUNT_ORDERS_V2\" RETURN NUMBER\nIS\nBEGIN\n    RETURN 1;\nEND;";
        let script = d.write_routine_replace(&routine("COUNT_ORDERS", true), body);
        assert!(script.starts_with("CREATE FUNCTION"), "{script}");
        assert!(script.contains("END;\n/\n"), "{script}");
        assert!(
            script.ends_with("DROP FUNCTION \"GOGOSQL\".\"COUNT_ORDERS\""),
            "{script}"
        );
    }

    #[test]
    fn calls_a_function_from_dual_and_a_procedure_in_a_block() {
        let d = OracleDialect::instance();
        let arguments = [RoutineArgument {
            name: "p_value".into(),
            value: "42".into(),
        }];
        let mut function = routine("double_it", true);
        function.schema_name = Some("app".into());
        let mut procedure = routine("purge", false);
        procedure.schema_name = Some("app".into());
        assert_eq!(
            d.write_routine_call(&function, &arguments),
            "SELECT \"app\".\"double_it\"(42) FROM dual"
        );
        assert_eq!(
            d.write_routine_call(&procedure, &arguments),
            "BEGIN \"app\".\"purge\"(42); END;"
        );
        assert!(
            d.write_routine_template(Some("s"), "f", true)
                .is_some_and(|t| !t.trim().is_empty())
        );
        assert!(
            d.write_routine_template(Some("s"), "p", false)
                .is_some_and(|t| !t.trim().is_empty())
        );
    }

    #[test]
    fn pages_use_fetch_first_from_12c_and_no_sql_limit_before() {
        use gogosql_sql::Dialect as _;
        assert_eq!(
            OracleDialect::for_version("19.3.0").page_row_limit(),
            Some(RowLimitPlacement::TrailingFetchFirst)
        );
        assert_eq!(OracleDialect::for_version("11.2.0").page_row_limit(), None);
    }

    /// The visual query builder's row limit, per server version: ROWNUM around the whole query
    /// (ORDER BY included) before 12c, FETCH FIRST after it.
    #[test]
    fn the_query_builder_limit_follows_the_server_version() {
        use gogosql_abstractions::{QuerySource, SelectQuery};
        let query = SelectQuery {
            from: Some(QuerySource {
                name: "T".into(),
                schema_name: None,
                catalog_name: None,
                alias: "t".into(),
            }),
            row_limit: Some(10),
            ..Default::default()
        };
        let old = gogosql_sql::query_writer::write(
            OracleDialect::for_version("11.2.0.4.0").as_ref(),
            &query,
        );
        assert!(old.starts_with("SELECT *\nFROM (\nSELECT "), "{old}");
        assert!(old.ends_with("\n)\nWHERE ROWNUM <= 10"), "{old}");
        assert!(!old.contains("FETCH"), "{old}");
        let new =
            gogosql_sql::query_writer::write(OracleDialect::for_version("19.3.0").as_ref(), &query);
        assert!(new.ends_with("FETCH FIRST 10 ROWS ONLY"), "{new}");
        assert_eq!(
            OracleDialect::for_version("11.2.0")
                .row_limit_placement()
                .syntax(),
            "WHERE ROWNUM <= n"
        );
    }
}
