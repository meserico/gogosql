//! Statement classifier.
//!
//! Decides what a statement does from its words, never from what the driver returned, and
//! whether it may run on a read-only connection.

use crate::mcp_guard::McpEngine;
use crate::tokenizer::{Token, TokenKind, tokenize};
use gogosql_abstractions::{McpPower, SplitterOptions, StatementKind};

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

fn contains_ci(set: &[&str], word: &str) -> bool {
    set.iter().any(|w| w.eq_ignore_ascii_case(word))
}

pub fn classify(statement: &str, options: Option<&SplitterOptions>) -> StatementKind {
    let keyword = read_leading_keyword(statement, options);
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

/// Whether a statement (or a batch) may run on a read-only connection on `engine`.
///
/// One rule with the MCP guard: the text is classified by [`crate::mcp_guard::classify`], which
/// reads every statement of it (a T-SQL batch needs no separator) under every lexical reading
/// the server could make and refuses what it cannot read for certain. It may run only when
/// nothing needs a writing power (transaction statements aside), nothing runs a procedure or
/// SQL from a string, every `SET` is a harmless session setting and nothing could lift the
/// session's read-only mode. Row locks are allowed: the engines that enforce read-only refuse
/// them themselves.
pub fn is_read_only_safe(statement: &str, engine: McpEngine, options: &SplitterOptions) -> bool {
    let req = crate::mcp_guard::classify(statement, engine, options);
    !requirement_may_change(&req) && !req.outside_read_only && !lifts_read_only(statement)
}

/// Whether a statement (or a whole batch) may change anything on `engine`: the rule that decides
/// when manual-commit mode opens the user's transaction. Every statement of the text is read
/// with the MCP guard (a T-SQL batch needs no separator, `EXPLAIN ANALYZE` runs its statement,
/// comments follow the dialect's lexer), never the leading word alone. Fail safe: anything the
/// guard cannot read for certain counts as a change.
pub fn may_change(statement: &str, engine: McpEngine, options: &SplitterOptions) -> bool {
    requirement_may_change(&crate::mcp_guard::classify(statement, engine, options))
}

/// One rule for [`may_change`] and [`is_read_only_safe`]: a writing power (transaction
/// statements aside), a procedure, SQL from a string, a row lock, or anything unrecognised.
fn requirement_may_change(req: &crate::mcp_guard::Requirement) -> bool {
    let mut powers = req.powers;
    powers.set(McpPower::Transactions, false);
    req.unrecognised.is_some()
        || req.procedure
        || req.dynamic
        || !req.bare_calls.is_empty()
        || powers.can_write()
}

/// The first keyword, upper case.
pub fn leading_keyword(statement: &str) -> String {
    read_leading_keyword(statement, None).to_uppercase()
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

fn classify_by_top_level(
    text: &str,
    keyword: &str,
    options: Option<&SplitterOptions>,
) -> StatementKind {
    let mut depth = 0usize;
    let is_with = keyword.eq_ignore_ascii_case("WITH");
    let tokens: Vec<Token> = tokenize(text, options)
        .into_iter()
        .filter(Token::is_significant)
        .collect();

    for (index, token) in tokens.iter().enumerate() {
        if token.kind == TokenKind::Punctuation {
            match token.text {
                "(" => depth += 1,
                ")" if depth > 0 => depth -= 1,
                _ => {}
            }
            continue;
        }
        if token.kind != TokenKind::Word {
            continue;
        }

        // A data-modifying CTE writes wherever it stands, at any depth: `WITH d AS (DELETE …
        // RETURNING *) SELECT …`. REPLACE(name, 'a', 'b') is a function, and FOR UPDATE / FOR
        // NO KEY UPDATE are locking clauses, not writes.
        let is_call = tokens.get(index + 1).is_some_and(|t| t.text == "(");
        let before = index
            .checked_sub(1)
            .map_or("", |k| tokens[k].text)
            .to_ascii_uppercase();
        if is_with
            && !is_call
            && !matches!(before.as_str(), "FOR" | "KEY" | "ON")
            && contains_ci(DATA_MODIFICATION_KEYWORDS, token.text)
        {
            return StatementKind::DataModification;
        }
        if depth != 0 {
            continue;
        }

        // SELECT ... INTO creates a table on PostgreSQL and SQL Server and writes a file or a
        // variable on MySQL; none of those is a read.
        if token.text.eq_ignore_ascii_case("INTO") {
            return StatementKind::DataModification;
        }
    }
    StatementKind::Query
}

/// The first word of the statement, past comments and whitespace as the dialect's lexer reads
/// them (MySQL `#` comments, nested block comments…).
fn read_leading_keyword<'a>(text: &'a str, options: Option<&SplitterOptions>) -> &'a str {
    // Lexed lazily: only up to the first significant token, however long the statement.
    let Some(token) = crate::tokenizer::Tokens::new(text, options).find(Token::is_significant)
    else {
        return "";
    };
    if token.kind != TokenKind::Word {
        return "";
    }
    let word = token.text;
    let end = word
        .char_indices()
        .find(|&(_, c)| !(c.is_alphabetic() || c == '_'))
        .map_or(word.len(), |(i, _)| i);
    &word[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use StatementKind::*;

    fn kind(sql: &str) -> StatementKind {
        classify(sql, None)
    }

    fn safe_on(engine: McpEngine, options: &SplitterOptions, sql: &str) -> bool {
        is_read_only_safe(sql, engine, options)
    }

    fn safe(sql: &str) -> bool {
        safe_on(McpEngine::PostgreSql, &SplitterOptions::postgresql(), sql)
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
            DataModification
        );
        assert_eq!(
            kind(
                "WITH a AS (WITH b AS (UPDATE t SET x = 1 RETURNING *) SELECT * FROM b) SELECT * FROM a"
            ),
            DataModification
        );
        assert_eq!(
            kind("WITH x AS (INSERT INTO t VALUES (1) RETURNING *) SELECT * FROM x"),
            DataModification
        );
        assert_eq!(
            kind("WITH x AS (SELECT * FROM t FOR UPDATE) SELECT * FROM x"),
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
        let sql = "SELECT $$ DROP TABLE t $$";
        assert!(safe(sql));
        assert!(!safe_on(McpEngine::Other, &SplitterOptions::ansi(), sql));
    }

    #[test]
    fn read_only_lexes_mysql_and_oracle_as_their_servers() {
        let mysql = SplitterOptions::mysql(true);
        let oracle = SplitterOptions::oracle();
        let my = |sql: &str| safe_on(McpEngine::MySql, &mysql, sql);
        let ora = |sql: &str| safe_on(McpEngine::Oracle, &oracle, sql);
        for sql in [
            "SELECT 5--1; DROP TABLE t",
            "SELECT 1 /*!; DROP DATABASE prod */",
            "SELECT 1 /*!50100 ; DROP DATABASE prod */",
            "SELECT 1 /*!99999 '*/; DROP TABLE t; /*'*/",
            "SELECT 1 /*M! '*/; DROP TABLE t; /*'*/",
            "SELECT 1 -- \r'\n; DROP TABLE t; -- '",
            "SELECT 1 # \r'\n; DROP TABLE t; # '",
            r#"SELECT "\"", 1; GRANT ALL ON *.* TO x; SELECT "\"""#,
            "SELECT 'unterminated",
            "SET NAMES gbk",
            "SET GLOBAL general_log = 'ON'",
            "SET PERSIST max_connections = 1",
            "SET @a = 1, GLOBAL local_infile = 1",
            "SET @@SESSION.sql_mode = '', @@GLOBAL.local_infile = 1",
            "SELECT GET_LOCK('x', 1)",
        ] {
            assert!(!my(sql), "{sql}");
        }
        assert!(my("SELECT 5 -- ; DROP TABLE t"));
        assert!(my(r#"SELECT "it's" FROM t"#));
        assert!(my("SET @a = 1"));
        assert!(!ora("SELECT q'[ ' ]'; DELETE FROM t; ']' FROM dual"));
        assert!(ora("SELECT q'[it's; DELETE FROM t]' FROM dual"));
    }

    #[test]
    fn read_only_refuses_settings_outside_the_harmless_list() {
        for sql in [
            "SET standard_conforming_strings = off",
            "SET session_replication_role = replica",
            "SET client_encoding = 'SJIS'",
            "SET U&\"default_\\0074ransaction_read\\005fonly\" = off",
            "SET some_extension.flag = on",
        ] {
            assert!(!safe(sql), "{sql}");
        }
        assert!(safe("SET search_path = a, b"));
        assert!(safe("SET TIME ZONE 'UTC'"));
        assert!(safe("SET statement_timeout = 1000"));
    }

    #[test]
    fn read_only_refuses_hidden_calls_and_backslash_readings() {
        for sql in [
            // standard_conforming_strings off reads the backslash.
            "SELECT 'a\\'' , pg_read_file($$/etc/passwd$$) --'",
            "SELECT $€$'$€$, pg_file_write('/x', 'y', false) --'",
            "SELECT 1 AS x€$a$, pg_file_write('/x', 'y', false) AS y, 2 AS z€$a$",
            "SELECT * FROM dblink('dbname=prod', 'DELETE FROM t RETURNING 1') AS (x int)",
            "SELECT 1\u{a0}$a$, pg_file_write('/x', 'y', false), $a$",
        ] {
            assert!(!safe(sql), "{sql}");
        }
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
        let options = SplitterOptions::sqlserver();
        for (sql, allowed) in [
            ("SET NOCOUNT ON\nDELETE FROM dbo.orders", false),
            ("BEGIN DELETE FROM dbo.orders END", false),
            ("USE prod\nDROP TABLE t", false),
            ("SELECT 1 EXEC('DROP TABLE dbo.t')", false),
            ("SELECT * FROM ##shared DELETE FROM dbo.orders", false),
            (
                "SELECT 1 RESTORE DATABASE prod FROM DISK = 'C:\\old.bak' WITH REPLACE",
                false,
            ),
            ("SELECT 1 KILL 53", false),
            (
                "SELECT 1 BACKUP DATABASE x TO DISK='\\\\host\\share\\x.bak'",
                false,
            ),
            ("SELECT 1 SHUTDOWN", false),
            ("SELECT 1 DBCC FREEPROCCACHE", false),
            ("SELECT 1 RECONFIGURE", false),
            ("SELECT 1 DENY SELECT ON t TO u", false),
            ("SELECT 1 CHECKPOINT", false),
            ("SELECT 1 SETUSER 'sa'", false),
            ("SELECT 1 DISABLE TRIGGER ALL ON DATABASE", false),
            ("SELECT 1 SET IDENTITY_INSERT t ON", false),
            ("SELECT 1 SET IMPLICIT_TRANSACTIONS ON", false),
            ("EXECUTE AS LOGIN = 'sa'", false),
            ("SELECT * FROM t FOR UPDATE", true),
            ("SET NOCOUNT ON", true),
            ("SET NOCOUNT ON SELECT a, b FROM t", true),
            ("SELECT [delete] FROM t", true),
        ] {
            assert_eq!(
                safe_on(McpEngine::SqlServer, &options, sql),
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
    fn a_mysql_hash_comment_does_not_hide_the_statement() {
        let mysql = SplitterOptions::mysql(true);
        assert_eq!(
            classify("# note\nDELETE FROM t", Some(&mysql)),
            DataModification
        );
    }

    #[test]
    fn may_change_reads_every_statement_of_the_text() {
        let mssql = SplitterOptions::sqlserver();
        let pg = SplitterOptions::postgresql();
        let mysql = SplitterOptions::mysql(true);
        for sql in [
            "DECLARE @n int = 5\nUPDATE t SET x = @n",
            "PRINT 'x'\nDELETE FROM t",
            "SELECT 1\nDELETE FROM t",
            "EXEC dbo.p",
        ] {
            assert!(may_change(sql, McpEngine::SqlServer, &mssql), "{sql}");
        }
        assert!(may_change(
            "EXPLAIN ANALYZE DELETE FROM t",
            McpEngine::PostgreSql,
            &pg
        ));
        assert!(may_change(
            "# note\nDELETE FROM t",
            McpEngine::MySql,
            &mysql
        ));
        // Fail safe: what cannot be read counts as a change.
        assert!(may_change("FROBNICATE t", McpEngine::PostgreSql, &pg));
        assert!(!may_change("SELECT * FROM t", McpEngine::PostgreSql, &pg));
        assert!(!may_change(
            "DECLARE @n int = 5\nSELECT @n",
            McpEngine::SqlServer,
            &mssql
        ));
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
