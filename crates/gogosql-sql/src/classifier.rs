//! Statement classifier.
//!
//! Decides what a statement does from its words, never from what the driver returned, and
//! whether it may run on a read-only connection.

use crate::tokenizer::{Token, TokenKind, tokenize, tokenize_checked};
use gogosql_abstractions::{SplitterOptions, StatementKind};

const QUERY_KEYWORDS: &[&str] = &[
    "SELECT", "WITH", "VALUES", "TABLE", "SHOW", "DESCRIBE", "DESC", "EXPLAIN", "PRAGMA",
];

const DATA_MODIFICATION_KEYWORDS: &[&str] = &[
    "INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE", "UPSERT", "COPY", "LOAD",
];

const SCHEMA_CHANGE_KEYWORDS: &[&str] = &[
    "CREATE", "ALTER", "DROP", "TRUNCATE", "RENAME", "COMMENT", "GRANT", "REVOKE", "VACUUM",
    "ANALYZE", "REINDEX", "ATTACH", "DETACH", "SET", "REFRESH", "CLUSTER",
];

const TRANSACTION_KEYWORDS: &[&str] = &[
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "SAVEPOINT",
    "RELEASE",
    "START",
    "END",
];

const WRITING_WORDS: &[&str] = &[
    "INSERT", "UPDATE", "DELETE", "MERGE", "UPSERT", "REPLACE", "COPY", "CREATE", "ALTER", "DROP",
    "TRUNCATE", "GRANT", "REVOKE", "EXEC", "EXECUTE", "CALL", "INTO", "ATTACH", "DETACH", "VACUUM",
    "REINDEX",
];

/// Functions that change data or the server when merely selected: `SELECT nextval('s')` advances
/// a sequence, `SELECT dblink_exec(...)` runs a write elsewhere, `SELECT pg_terminate_backend(n)`
/// kills a session. Called (followed by a bracket) anywhere, they make a statement unsafe on a
/// read-only connection. Matched on the bare name, so a schema-qualified call is caught too.
const WRITING_FUNCTIONS: &[&str] = &[
    "NEXTVAL",
    "SETVAL",
    "DBLINK_EXEC",
    "DBLINK",
    "DBLINK_SEND_QUERY",
    "PG_TERMINATE_BACKEND",
    "PG_CANCEL_BACKEND",
    "PG_RELOAD_CONF",
    "PG_ROTATE_LOGFILE",
    "PG_SWITCH_WAL",
    "PG_CREATE_RESTORE_POINT",
    "PG_PROMOTE",
    "PG_ADVISORY_LOCK",
    "PG_ADVISORY_XACT_LOCK",
    "PG_TRY_ADVISORY_LOCK",
    "PG_CREATE_LOGICAL_REPLICATION_SLOT",
    "PG_CREATE_PHYSICAL_REPLICATION_SLOT",
    "PG_DROP_REPLICATION_SLOT",
    "PG_LOGICAL_SLOT_GET_CHANGES",
    "PG_REPLICATION_ORIGIN_CREATE",
    "PG_REPLICATION_ORIGIN_DROP",
    "PG_FILE_WRITE",
    "PG_FILE_UNLINK",
    "PG_FILE_RENAME",
    "LO_IMPORT",
    "LO_EXPORT",
    "LO_UNLINK",
    "LO_CREATE",
    "LO_FROM_BYTEA",
    "LO_PUT",
    "LOWRITE",
    "SET_CONFIG",
    "QUERY_TO_XML",
    "TXID_CURRENT",
    "PG_CURRENT_XACT_ID",
    "GET_LOCK",
    "RELEASE_LOCK",
    "RELEASE_ALL_LOCKS",
    "SYS_EXEC",
    "SYS_EVAL",
    "LOAD_EXTENSION",
    "WRITEFILE",
    "OPENQUERY",
    "OPENROWSET",
    "OPENDATASOURCE",
];

fn contains_ci(set: &[&str], word: &str) -> bool {
    set.iter().any(|w| w.eq_ignore_ascii_case(word))
}

pub fn classify(statement: &str, options: Option<&SplitterOptions>) -> StatementKind {
    let keyword = read_leading_keyword(statement);
    if keyword.is_empty() {
        return StatementKind::Other;
    }
    if contains_ci(QUERY_KEYWORDS, keyword) {
        // The leading word is not always the whole story. WITH introduces a common table
        // expression whose main statement may be an UPDATE or a DELETE, and SELECT ... INTO
        // creates a table or writes a file. Both are read at the top level of the statement,
        // outside any parentheses, where the main statement lives.
        return classify_by_top_level(statement, keyword, options);
    }
    if contains_ci(DATA_MODIFICATION_KEYWORDS, keyword) {
        return StatementKind::DataModification;
    }
    if contains_ci(SCHEMA_CHANGE_KEYWORDS, keyword) {
        return StatementKind::SchemaChange;
    }
    if contains_ci(TRANSACTION_KEYWORDS, keyword) {
        StatementKind::TransactionControl
    } else {
        StatementKind::Other
    }
}

/// Whether a statement may run on a read-only connection.
///
/// Fail closed on the lexing: a statement with an unterminated string, comment or quote is
/// refused, and where a session setting can change how the server reads quotes (see
/// [`crate::lexer::readings`]) the text is split and checked under every reading.
pub fn is_read_only_safe(
    statement: &str,
    kind: StatementKind,
    options: Option<&SplitterOptions>,
) -> bool {
    let Some(options) = options else {
        return tokenize_checked(statement, None).1 && reading_is_safe(statement, kind, None);
    };
    let readings = crate::lexer::readings(options);
    if readings.len() == 1 {
        return tokenize_checked(statement, Some(options)).1
            && reading_is_safe(statement, kind, Some(options));
    }
    readings.iter().all(|reading| {
        tokenize_checked(statement, Some(reading)).1
            && crate::splitter::split(statement, reading)
                .iter()
                .all(|s| reading_is_safe(&s.text, s.kind, Some(reading)))
    })
}

fn reading_is_safe(
    statement: &str,
    kind: StatementKind,
    options: Option<&SplitterOptions>,
) -> bool {
    let keyword = leading_keyword(statement);
    let tokens = significant_tokens(statement, options);

    // Whatever the statement starts with. T-SQL needs no semicolons, so "SET NOCOUNT ON
    // DELETE …", "USE prod DROP TABLE …" and "BEGIN DELETE … END" are each one statement whose
    // first word says nothing about what it does.
    if writes_anywhere(&tokens) || lifts_read_only(statement) {
        return false;
    }

    match kind {
        // A PRAGMA reads only when the shared rule knows it as a read (fail closed).
        StatementKind::Query => {
            keyword != "PRAGMA"
                || tokens
                    .iter()
                    .position(|t| {
                        t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case("PRAGMA")
                    })
                    .is_some_and(|at| crate::pragma::is_read(&tokens, at))
        }
        // BEGIN READ WRITE and START TRANSACTION READ WRITE override a session's read-only
        // default on PostgreSQL and MySQL.
        StatementKind::TransactionControl => !tokens
            .iter()
            .any(|t| t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case("WRITE")),
        _ => {
            if keyword == "USE" || keyword == "SHOW" {
                return true;
            }
            // A SET is allowed unless it touches the transaction mode, which is exactly the
            // switch that turns the engine's read-only enforcement off.
            keyword == "SET" && !touches_transaction_mode(statement)
        }
    }
}

/// The first keyword, upper case.
pub fn leading_keyword(statement: &str) -> String {
    read_leading_keyword(statement).to_uppercase()
}

fn significant_tokens<'a>(text: &'a str, options: Option<&SplitterOptions>) -> Vec<Token<'a>> {
    tokenize(text, options)
        .into_iter()
        .filter(Token::is_significant)
        .collect()
}

fn writes_anywhere(tokens: &[Token<'_>]) -> bool {
    for (index, token) in tokens.iter().enumerate() {
        // A call read by its unquoted name, as the MCP guard reads it: `"dblink_exec"(…)`
        // and `` `release_lock`(…) `` are the same functions.
        if crate::callee::call_at(tokens, index)
            .is_some_and(|call| contains_ci(WRITING_FUNCTIONS, call.bare()))
        {
            return true;
        }
        if token.kind != TokenKind::Word || !contains_ci(WRITING_WORDS, token.text) {
            continue;
        }
        let word = token.text.to_ascii_uppercase();
        let before = match index.checked_sub(1).map(|i| &tokens[i]) {
            Some(t) if t.kind == TokenKind::Word => t.text.to_ascii_uppercase(),
            _ => String::new(),
        };

        // Reads that happen to contain a writing word: SHOW CREATE TABLE, and the locking reads
        // SELECT … FOR UPDATE and FOR NO KEY UPDATE.
        if (word == "CREATE" && before == "SHOW")
            || (word == "UPDATE" && (before == "FOR" || before == "KEY"))
        {
            continue;
        }

        // A word followed by a bracket is a function — REPLACE(a, b, c) — except the ones that
        // run what is inside: EXEC('DROP TABLE t') executes the string.
        let is_call = tokens.get(index + 1).is_some_and(|t| t.text == "(")
            && !matches!(word.as_str(), "EXEC" | "EXECUTE" | "CALL");
        if !is_call {
            return true;
        }
    }
    false
}

/// Whether a statement would lift the read-only guard a read-only connection relies on, on any
/// engine: `BEGIN READ WRITE`, `SET TRANSACTION READ WRITE`, `SET SESSION TRANSACTION READ
/// WRITE`, `SET [SESSION] default_transaction_read_only`, `SET tx_read_only = 0`,
/// `set_config('transaction_read_only', …)` and the like. Deliberately broad: the setting names
/// are looked for even inside string literals, since `set_config` takes them as one.
pub fn lifts_read_only(sql: &str) -> bool {
    let upper = sql.to_ascii_uppercase();
    if upper.contains("TRANSACTION_READ_ONLY") || upper.contains("TX_READ_ONLY") {
        return true;
    }
    // `READ WRITE` as two words separated by whitespace only (not `read, write`).
    let words: Vec<&str> = upper.split_ascii_whitespace().collect();
    let word = |w: &str, k: &str| w.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()) == k;
    words.windows(2).any(|w| {
        word(w[0], "READ")
            && w[1].trim_end_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) == "WRITE"
    })
}

fn touches_transaction_mode(text: &str) -> bool {
    let upper = text.to_ascii_uppercase();
    ["TRANSACTION", "CHARACTERISTICS", "READ_ONLY", "READONLY"]
        .iter()
        .any(|w| upper.contains(w))
}

fn classify_by_top_level(
    text: &str,
    keyword: &str,
    options: Option<&SplitterOptions>,
) -> StatementKind {
    let mut depth = 0usize;
    let is_with = keyword.eq_ignore_ascii_case("WITH");
    let tokens = significant_tokens(text, options);

    for (index, token) in tokens.iter().enumerate() {
        if token.kind == TokenKind::Punctuation {
            match token.text {
                "(" => depth += 1,
                ")" if depth > 0 => depth -= 1,
                _ => {}
            }
            continue;
        }
        if token.kind != TokenKind::Word || depth != 0 {
            continue;
        }

        // REPLACE(name, 'a', 'b') in a CTE's main SELECT is a function, not a REPLACE INTO.
        let is_call = tokens.get(index + 1).is_some_and(|t| t.text == "(");
        if is_with && !is_call && contains_ci(DATA_MODIFICATION_KEYWORDS, token.text) {
            return StatementKind::DataModification;
        }

        // SELECT ... INTO creates a table on PostgreSQL and SQL Server and writes a file or a
        // variable on MySQL; none of those is a read.
        if token.text.eq_ignore_ascii_case("INTO") {
            return StatementKind::DataModification;
        }
    }
    StatementKind::Query
}

fn read_leading_keyword(text: &str) -> &str {
    let start = skip_leading_trivia(text);
    let end = text[start..]
        .char_indices()
        .find(|&(_, c)| !(c.is_alphabetic() || c == '_'))
        .map_or(text.len(), |(i, _)| start + i);
    &text[start..end]
}

fn skip_leading_trivia(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < text.len() {
        let c = crate::lex::char_at(text, index).unwrap_or('\0');
        if c.is_whitespace() {
            index += c.len_utf8();
            continue;
        }
        if bytes[index] == b'-' && bytes.get(index + 1) == Some(&b'-') {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index = text[index + 2..]
                .find("*/")
                .map_or(text.len(), |p| index + 2 + p + 2);
            continue;
        }
        break;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use StatementKind::*;

    fn kind(sql: &str) -> StatementKind {
        classify(sql, None)
    }

    fn safe(sql: &str) -> bool {
        is_read_only_safe(sql, kind(sql), None)
    }

    #[test]
    fn classifies_by_the_leading_keyword() {
        assert_eq!(kind("SELECT 1"), Query);
        assert_eq!(kind("  -- c\n/* b */ select 1"), Query);
        assert_eq!(kind("INSERT INTO t VALUES (1)"), DataModification);
        assert_eq!(kind("create table t (a int)"), SchemaChange);
        assert_eq!(kind("COMMIT"), TransactionControl);
        assert_eq!(kind("FOO"), Other);
        assert_eq!(kind(""), Other);
        assert_eq!(kind("-- only a comment"), Other);
        assert_eq!(kind("EXPLAIN SELECT 1"), Query);
        assert_eq!(kind("PRAGMA table_info(t)"), Query);
    }

    #[test]
    fn reads_the_main_statement_of_a_cte() {
        assert_eq!(kind("WITH x AS (SELECT 1) DELETE FROM t"), DataModification);
        assert_eq!(
            kind("WITH x AS (SELECT 1) SELECT REPLACE(a, 'b', 'c') FROM x"),
            Query
        );
        assert_eq!(
            kind("WITH x AS (DELETE FROM t RETURNING *) SELECT * FROM x"),
            Query
        );
    }

    #[test]
    fn select_into_is_a_modification() {
        assert_eq!(kind("SELECT * INTO new_t FROM t"), DataModification);
        assert_eq!(
            kind("SELECT * FROM t WHERE a IN (SELECT b INTO x FROM y)"),
            Query
        );
    }

    #[test]
    fn leading_keyword_is_upper_case() {
        assert_eq!(leading_keyword("  select 1"), "SELECT");
        assert_eq!(leading_keyword("/* x */"), "");
        assert_eq!(leading_keyword("set_x = 1"), "SET_X");
    }

    #[test]
    fn statements_lifting_read_only_are_refused_on_every_engine() {
        for sql in [
            "BEGIN READ WRITE",
            "SET SESSION TRANSACTION READ WRITE",
            "SELECT set_config('transaction_read_only', 'off', false)",
            "SET @@session.transaction_read_only = 0",
            "SET tx_read_only = 0",
            "SELECT 'x' FROM t WHERE current_setting('default_transaction_read_only') = 'on'",
        ] {
            assert!(lifts_read_only(sql), "{sql}");
            assert!(!safe(sql), "{sql}");
        }
        assert!(!lifts_read_only("SELECT read, write FROM t"));
        assert!(safe("SELECT read, write FROM t"));
    }

    #[test]
    fn read_only_accepts_reads() {
        assert!(safe("SELECT * FROM t"));
        assert!(safe("SELECT REPLACE(a, 'x', 'y') FROM t"));
        assert!(safe("SELECT * FROM t FOR UPDATE"));
        assert!(safe("SELECT * FROM t FOR NO KEY UPDATE"));
        assert!(safe("SHOW CREATE TABLE t"));
        assert!(safe("USE db"));
        assert!(safe("SET search_path = x"));
        assert!(safe("BEGIN"));
        assert!(safe("START TRANSACTION READ ONLY"));
        assert!(safe("PRAGMA table_info(t)"));
        assert!(safe("SELECT 'DROP TABLE t'"));
        assert!(safe("SELECT 1 -- DELETE"));
    }

    #[test]
    fn read_only_refuses_writes_wherever_they_stand() {
        assert!(!safe("DELETE FROM t"));
        assert!(!safe("SET NOCOUNT ON DELETE FROM t"));
        assert!(!safe("USE prod DROP TABLE t"));
        assert!(!safe("BEGIN DELETE FROM t END"));
        assert!(!safe("EXEC('DROP TABLE t')"));
        assert!(!safe("CALL p()"));
        assert!(!safe("SELECT * INTO x FROM t"));
        assert!(!safe("PRAGMA journal_mode = WAL"));
        assert!(!safe("BEGIN READ WRITE"));
        assert!(!safe("START TRANSACTION READ WRITE"));
        assert!(!safe("SET TRANSACTION READ WRITE"));
        assert!(!safe(
            "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE"
        ));
        assert!(!safe("SET default_transaction_read_only = off"));
        assert!(!safe("FOO"));
        assert!(!safe("WITH x AS (SELECT 1) UPDATE t SET a = 1"));
    }

    #[test]
    fn read_only_follows_dialect_rules() {
        // A dollar-quoted body is a literal, so its words do not count.
        let pg = SplitterOptions {
            supports_dollar_quoting: true,
            ..SplitterOptions::default()
        };
        let sql = "SELECT $$ DROP TABLE t $$";
        assert!(is_read_only_safe(sql, classify(sql, Some(&pg)), Some(&pg)));
        assert!(!is_read_only_safe(sql, classify(sql, None), None));
    }

    #[test]
    fn read_only_lexes_mysql_and_oracle_as_their_servers() {
        let mysql = SplitterOptions {
            supports_backtick_identifiers: true,
            supports_backslash_escapes: true,
            supports_hash_line_comments: true,
            dash_comment_needs_space: true,
            supports_executable_comments: true,
            double_quote_is_string: true,
            backslash_depends_on_session: true,
            double_quote_depends_on_session: true,
            ..SplitterOptions::ansi()
        };
        let oracle = SplitterOptions {
            supports_q_quotes: true,
            supports_plsql_blocks: true,
            ..SplitterOptions::ansi()
        };
        let all_safe = |sql: &str, options: &SplitterOptions| {
            crate::splitter::split(sql, options)
                .iter()
                .all(|s| is_read_only_safe(&s.text, s.kind, Some(options)))
                && is_read_only_safe(sql, classify(sql, Some(options)), Some(options))
        };
        for sql in [
            "SELECT 5--1; DROP TABLE t",
            "SELECT 1 /*!; DROP DATABASE prod */",
            "SELECT 1 /*!50100 ; DROP DATABASE prod */",
            r#"SELECT "\"", 1; GRANT ALL ON *.* TO x; SELECT "\"""#,
            "SELECT 'unterminated",
        ] {
            assert!(!all_safe(sql, &mysql), "{sql}");
        }
        assert!(all_safe("SELECT 5 -- ; DROP TABLE t", &mysql));
        assert!(all_safe(r#"SELECT "it's" FROM t"#, &mysql));
        assert!(!all_safe(
            "SELECT q'[ ' ]'; DELETE FROM t; ']' FROM dual",
            &oracle
        ));
        assert!(all_safe(
            "SELECT q'[it's; DELETE FROM t]' FROM dual",
            &oracle
        ));
    }

    #[test]
    fn pragma_call_forms_that_set_are_writes() {
        for sql in [
            "PRAGMA writable_schema(1)",
            "PRAGMA foreign_keys(0)",
            "PRAGMA journal_mode(DELETE)",
            "PRAGMA optimize",
            "PRAGMA wal_checkpoint",
        ] {
            assert!(!safe(sql), "{sql}");
        }
        assert!(safe("PRAGMA foreign_keys"));
        assert!(safe("PRAGMA table_info(t)"));
    }

    #[test]
    fn the_second_audit_cases() {
        for (sql, allowed) in [
            ("SELECT * FROM t", true),
            ("SELECT REPLACE(name, 'a', 'b') FROM t", true),
            ("SET search_path = public", true),
            ("BEGIN", true),
            ("PRAGMA table_info(t)", true),
            ("EXPLAIN ANALYZE DELETE FROM t", false),
            (
                "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
                false,
            ),
            ("SELECT 1\nDELETE FROM t", false),
            ("SELECT * INTO copy FROM t", false),
            ("SET SESSION TRANSACTION READ WRITE", false),
            ("SET default_transaction_read_only = off", false),
            ("BEGIN READ WRITE", false),
            ("PRAGMA writable_schema = 1", false),
        ] {
            assert_eq!(safe(sql), allowed, "{sql}");
        }
    }

    #[test]
    fn sql_server_read_only_connections_cannot_be_talked_into_writing() {
        let options = SplitterOptions {
            supports_bracket_identifiers: true,
            batch_separator_word: Some("GO"),
            ..SplitterOptions::default()
        };
        for (sql, allowed) in [
            ("SET NOCOUNT ON\nDELETE FROM dbo.orders", false),
            ("BEGIN DELETE FROM dbo.orders END", false),
            ("USE prod\nDROP TABLE t", false),
            ("SELECT 1 EXEC('DROP TABLE dbo.t')", false),
            ("SELECT * FROM ##shared DELETE FROM dbo.orders", false),
            ("SELECT * FROM t FOR UPDATE", true),
            ("SET NOCOUNT ON", true),
            ("SELECT [delete] FROM t", true),
        ] {
            assert_eq!(
                is_read_only_safe(sql, classify(sql, Some(&options)), Some(&options)),
                allowed,
                "{sql}"
            );
        }
    }

    #[test]
    fn selecting_a_writing_function_is_not_read_only() {
        assert!(!safe("SELECT nextval('s')"));
        assert!(!safe("select pg_catalog.setval('s', 1)"));
        assert!(!safe("SELECT dblink_exec('dbname=x', 'DELETE FROM t')"));
        assert!(!safe("SELECT pg_terminate_backend(42)"));
        assert!(safe("SELECT nextval_count FROM t"));
        assert!(!safe("SELECT \"dblink_exec\"('x', 'DELETE FROM t')"));
        assert!(!safe("SELECT pg_catalog.\"setval\"('s', 1)"));
    }

    #[test]
    fn a_function_called_replace_in_a_cte_does_not_make_it_a_write() {
        assert_eq!(
            kind("WITH c AS (SELECT name FROM t) SELECT REPLACE(name, 'a', 'b') FROM c"),
            Query
        );
        assert_eq!(kind("CALL some_procedure()"), Other);
    }
}
