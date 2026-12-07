//! SQL rules of MySQL and MariaDB.
//!
//! Template Method: only the hooks MySQL does differently are overridden. Four shared instances
//! exist: MySQL and MariaDB, each with and without `NO_BACKSLASH_ESCAPES`; the provider picks one
//! once the server is known.

use crate::ddl::MySqlDdlGenerator;
use gogosql_abstractions::{
    InferredColumnType, ProviderId, RoutineBodyRule, RoutineDefinition, SplitterOptions,
};
use gogosql_sql::dialect::starts_with_ci;
use gogosql_sql::{DdlGenerator, Dialect};
use std::sync::{Arc, LazyLock};

/// The stable key of the MySQL engine (MariaDB included), persisted in saved connections.
pub const PROVIDER_KEY: &str = "mysql";

/// Appended to a routine's name to compile its new body under a name nobody uses.
pub const CHECK_SUFFIX: &str = "__gogosql_check";

pub struct MySqlDialect {
    options: SplitterOptions,
    ddl: MySqlDdlGenerator,
    backslash_escapes: bool,
    mariadb: bool,
}

static MYSQL: LazyLock<Arc<MySqlDialect>> =
    LazyLock::new(|| Arc::new(MySqlDialect::new(true, false)));
static MYSQL_NO_BACKSLASH: LazyLock<Arc<MySqlDialect>> =
    LazyLock::new(|| Arc::new(MySqlDialect::new(false, false)));
static MARIADB: LazyLock<Arc<MySqlDialect>> =
    LazyLock::new(|| Arc::new(MySqlDialect::new(true, true)));
static MARIADB_NO_BACKSLASH: LazyLock<Arc<MySqlDialect>> =
    LazyLock::new(|| Arc::new(MySqlDialect::new(false, true)));

impl MySqlDialect {
    fn new(backslash_escapes: bool, mariadb: bool) -> Self {
        Self {
            options: SplitterOptions {
                // MySQL escapes with backslashes by default and treats # as a line comment, so a
                // splitter tuned for ANSI rules would cut statements in the wrong places.
                supports_backtick_identifiers: true,
                supports_backslash_escapes: backslash_escapes,
                supports_hash_line_comments: true,
                // Routines are written either with the client's DELIMITER directive or, pasted on
                // their own, as BEGIN … END with semicolons inside; both are understood.
                routine_bodies: RoutineBodyRule::BeginEnd,
                supports_delimiter_directive: true,
                // Read exactly as the server does, or the MCP guard and the read-only check could
                // miss code the server runs: `5--1` is a subtraction, `/*! … */` is code, and
                // `"…"` is a string with backslash escapes (unless ANSI_QUOTES, which the session
                // can switch on: fail-closed checks read the text both ways, and likewise for
                // NO_BACKSLASH_ESCAPES).
                dash_comment_needs_space: true,
                supports_executable_comments: true,
                double_quote_is_string: true,
                backslash_depends_on_session: true,
                double_quote_depends_on_session: true,
                ..SplitterOptions::ansi()
            },
            ddl: MySqlDdlGenerator::new(),
            backslash_escapes,
            mariadb,
        }
    }

    /// The MySQL dialect with backslash escapes, the server default.
    pub fn instance() -> Arc<MySqlDialect> {
        MYSQL.clone()
    }

    /// The dialect of a session whose `sql_mode` includes `NO_BACKSLASH_ESCAPES`, where a
    /// backslash is an ordinary character inside a string. Under that mode a doubled backslash
    /// is stored doubled, so C:\new written the usual way arrived as C:\\new; and the splitter,
    /// reading 'a\' as an unfinished string, ran the next statement into the same one.
    pub fn no_backslash_escapes() -> Arc<MySqlDialect> {
        MYSQL_NO_BACKSLASH.clone()
    }

    /// The dialect for a server: MariaDB or MySQL, with or without backslash escapes.
    pub fn for_server(mariadb: bool, backslash_escapes: bool) -> Arc<MySqlDialect> {
        match (mariadb, backslash_escapes) {
            (false, true) => MYSQL.clone(),
            (false, false) => MYSQL_NO_BACKSLASH.clone(),
            (true, true) => MARIADB.clone(),
            (true, false) => MARIADB_NO_BACKSLASH.clone(),
        }
    }

    /// Whether a backslash escapes the next character in a string.
    pub fn backslash_escapes(&self) -> bool {
        self.backslash_escapes
    }

    pub fn is_mariadb(&self) -> bool {
        self.mariadb
    }
}

/// Whether a session's dialect is one of MariaDB's (the provider hands out only the shared
/// instances above, so their address tells them apart without a downcast).
pub fn is_mariadb_dialect(dialect: &dyn Dialect) -> bool {
    let address = dialect as *const dyn Dialect;
    [&*MARIADB, &*MARIADB_NO_BACKSLASH]
        .iter()
        .any(|instance| std::ptr::addr_eq(address, Arc::as_ptr(instance)))
}

pub const KEYWORDS: &[&str] = &[
    "ADD",
    "ALL",
    "ALTER",
    "ANALYZE",
    "AND",
    "AS",
    "ASC",
    "AUTO_INCREMENT",
    "BEFORE",
    "BETWEEN",
    "BIGINT",
    "BINARY",
    "BY",
    "CALL",
    "CASCADE",
    "CASE",
    "CHANGE",
    "CHAR",
    "CHECK",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONSTRAINT",
    "CONVERT",
    "CREATE",
    "CROSS",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DECIMAL",
    "DECLARE",
    "DEFAULT",
    "DELETE",
    "DELIMITER",
    "DESC",
    "DESCRIBE",
    "DISTINCT",
    "DIV",
    "DROP",
    "DUAL",
    "EACH",
    "ELSE",
    "ENGINE",
    "ENUM",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULLTEXT",
    "GRANT",
    "GROUP",
    "HAVING",
    "IF",
    "IGNORE",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INT",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "LIMIT",
    "LOCK",
    "LONGTEXT",
    "MATCH",
    "MODIFY",
    "NATURAL",
    "NOT",
    "NULL",
    "ON",
    "OPTIMIZE",
    "OR",
    "ORDER",
    "OUTER",
    "PARTITION",
    "PRIMARY",
    "PROCEDURE",
    "REFERENCES",
    "RENAME",
    "REPLACE",
    "RESTRICT",
    "RETURN",
    "REVOKE",
    "RIGHT",
    "ROLLBACK",
    "SCHEMA",
    "SELECT",
    "SET",
    "SHOW",
    "SIGNED",
    "SMALLINT",
    "TABLE",
    "TEXT",
    "THEN",
    "TRIGGER",
    "TRUE",
    "TRUNCATE",
    "UNION",
    "UNIQUE",
    "UNLOCK",
    "UNSIGNED",
    "UPDATE",
    "USE",
    "USING",
    "VALUES",
    "VARCHAR",
    "VIEW",
    "WHEN",
    "WHERE",
    "WITH",
];

impl Dialect for MySqlDialect {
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

    fn identifier_quotes(&self) -> (char, char) {
        ('`', '`')
    }

    /// MySQL has no type keeping an offset, and refuses a literal carrying one outside the
    /// `TIMESTAMP` range (before 1970-01-01 00:00:01 UTC). The instant is written in UTC and
    /// moved to the session's time zone, which is what `DATETIME` and `TIMESTAMP` both read:
    /// plain arithmetic, so any date works (`CONVERT_TZ` leaves out-of-range values unmoved).
    fn datetime_tz_literal(&self, value: &chrono::DateTime<chrono::FixedOffset>) -> String {
        format!(
            "(CAST({} AS DATETIME(6)) + INTERVAL TIMESTAMPDIFF(SECOND, UTC_TIMESTAMP(), NOW()) SECOND)",
            self.escape_literal(&gogosql_sql::dialect::format_timestamp(
                &value.naive_utc(),
                ' '
            ))
        )
    }

    /// MySQL changes a view in place, keeping what was granted on it.
    fn view_replace_prefix(&self) -> &'static str {
        "ALTER VIEW"
    }

    fn cast_to_text(&self, expr: &str) -> String {
        format!("CAST({expr} AS CHAR)")
    }

    fn column_type_name(&self, kind: InferredColumnType) -> String {
        match kind {
            InferredColumnType::WholeNumber => "BIGINT",
            InferredColumnType::FractionalNumber => "DECIMAL(38, 10)",
            InferredColumnType::Boolean => "TINYINT(1)",
            InferredColumnType::Date => "DATE",
            InferredColumnType::DateTime => "DATETIME",
            // MySQL has no type that keeps an offset: the value is stored as written.
            InferredColumnType::ZonedDateTime => "DATETIME",
            // A MySQL index cannot cover an unbounded TEXT column, so a bounded type is chosen.
            InferredColumnType::Text => "VARCHAR(1000)",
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
                "CREATE FUNCTION {name}(p_value INT)\nRETURNS INT\nDETERMINISTIC\nRETURN p_value;"
            )
        } else {
            format!("CREATE PROCEDURE {name}(IN p_value INT)\nBEGIN\n    SELECT p_value;\nEND;")
        })
    }

    /// A backslash escapes the next character inside a MySQL string. Left alone, a value ending
    /// in one swallows the closing quote and the rest of the statement becomes part of the
    /// string — or SQL — and C:\new comes back with a newline in it.
    fn escape_literal(&self, value: &str) -> String {
        let value = if self.backslash_escapes {
            value.replace('\\', "\\\\")
        } else {
            value.to_string()
        };
        format!("'{}'", value.replace('\'', "''"))
    }

    /// Replaces a routine whose name is unchanged.
    ///
    /// MariaDB has `CREATE OR REPLACE`, which the server applies only once the new body parsed.
    /// MySQL has neither that nor an ALTER that changes a body, so the old routine has to be
    /// dropped and the new one created — which would lose the routine whenever the new body was
    /// refused. Here the new body is first compiled under a
    /// scratch name (`<name>__gogosql_check`) and dropped again; only once that succeeded is the
    /// original dropped and recreated. A body the server refuses therefore fails *before* the
    /// original is touched, as long as the script stops at its first error (the default). Where
    /// the header cannot be read to rename it (a DELIMITER directive, say), the plain DROP and
    /// CREATE is written.
    fn write_routine_replace_in_place(&self, routine: &RoutineDefinition, body: &str) -> String {
        let kind = if routine.is_function {
            "FUNCTION"
        } else {
            "PROCEDURE"
        };
        let name = self.qualified_name(routine.schema_name.as_deref(), &routine.name);
        let body = body.trim();

        if self.mariadb {
            return or_replace(body);
        }

        let replace = format!("DROP {kind} IF EXISTS {name};\n\n{body}");
        let scratch = scratch_name(&routine.name);
        let scratch_qualified = self.qualified_name(routine.schema_name.as_deref(), &scratch);
        match rename_routine_in_header(body, &scratch_qualified) {
            Some(check) => format!(
                "DROP {kind} IF EXISTS {scratch_qualified};\n\n{};\n\nDROP {kind} {scratch_qualified};\n\n{replace}",
                check.trim_end().trim_end_matches(';').trim_end()
            ),
            None => replace,
        }
    }
}

/// The scratch name a new body is compiled under, kept within MySQL's 64 characters.
pub fn scratch_name(name: &str) -> String {
    let room = 64 - CHECK_SUFFIX.len();
    let base: String = name.chars().take(room).collect();
    format!("{base}{CHECK_SUFFIX}")
}

/// `CREATE …` becomes `CREATE OR REPLACE …` (MariaDB), keeping any DEFINER after it.
fn or_replace(body: &str) -> String {
    let plain = gogosql_sql::dialect::as_plain_create(body);
    if starts_with_ci(&plain, "CREATE") {
        format!("CREATE OR REPLACE{}", &plain["CREATE".len()..])
    } else {
        body.to_string()
    }
}

/// Replaces the routine's name in `CREATE [OR REPLACE] [DEFINER = user] [AGGREGATE]
/// FUNCTION|PROCEDURE [IF NOT EXISTS] name`, or `None` when the header is not of that shape.
pub fn rename_routine_in_header(body: &str, new_name: &str) -> Option<String> {
    let mut lexer = HeaderLexer { text: body, at: 0 };
    lexer.expect_word("CREATE")?;
    if lexer
        .peek_word()
        .is_some_and(|w| w.eq_ignore_ascii_case("OR"))
    {
        lexer.expect_word("OR")?;
        lexer.expect_word("REPLACE")?;
    }
    if lexer
        .peek_word()
        .is_some_and(|w| w.eq_ignore_ascii_case("DEFINER"))
    {
        lexer.expect_word("DEFINER")?;
        lexer.expect_char('=')?;
        lexer.name_part()?;
        if lexer.try_char('@') {
            lexer.name_part()?;
        }
        // DEFINER = CURRENT_USER() is valid too.
        if lexer.try_char('(') {
            lexer.expect_char(')')?;
        }
    }
    if lexer
        .peek_word()
        .is_some_and(|w| w.eq_ignore_ascii_case("AGGREGATE"))
    {
        lexer.expect_word("AGGREGATE")?;
    }
    let keyword = lexer.word()?;
    if !keyword.eq_ignore_ascii_case("FUNCTION") && !keyword.eq_ignore_ascii_case("PROCEDURE") {
        return None;
    }
    if lexer
        .peek_word()
        .is_some_and(|w| w.eq_ignore_ascii_case("IF"))
    {
        lexer.expect_word("IF")?;
        lexer.expect_word("NOT")?;
        lexer.expect_word("EXISTS")?;
    }
    lexer.skip_space();
    let start = lexer.at;
    lexer.name_part()?;
    if lexer.text[lexer.at..].starts_with('.') {
        lexer.at += 1;
        lexer.name_part()?;
    }
    let end = lexer.at;
    Some(format!("{}{new_name}{}", &body[..start], &body[end..]))
}

struct HeaderLexer<'a> {
    text: &'a str,
    at: usize,
}

impl HeaderLexer<'_> {
    fn skip_space(&mut self) {
        loop {
            let rest = &self.text[self.at..];
            let trimmed = rest.trim_start();
            self.at += rest.len() - trimmed.len();
            if trimmed.starts_with("/*") {
                match trimmed.find("*/") {
                    Some(end) => self.at += end + 2,
                    None => return,
                }
            } else if crate::params::starts_dash_comment(trimmed.as_bytes())
                || trimmed.starts_with('#')
            {
                match trimmed.find('\n') {
                    Some(end) => self.at += end + 1,
                    None => self.at = self.text.len(),
                }
            } else {
                return;
            }
        }
    }

    fn peek_word(&mut self) -> Option<&str> {
        self.skip_space();
        let rest = &self.text[self.at..];
        let len = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        (len > 0).then(|| &rest[..len])
    }

    fn word(&mut self) -> Option<String> {
        let word = self.peek_word()?.to_string();
        self.at += word.len();
        Some(word)
    }

    fn expect_word(&mut self, expected: &str) -> Option<()> {
        self.word()
            .filter(|w| w.eq_ignore_ascii_case(expected))
            .map(|_| ())
    }

    fn expect_char(&mut self, expected: char) -> Option<()> {
        self.try_char(expected).then_some(())
    }

    fn try_char(&mut self, expected: char) -> bool {
        self.skip_space();
        if self.text[self.at..].starts_with(expected) {
            self.at += expected.len_utf8();
            true
        } else {
            false
        }
    }

    /// A bare or quoted (backtick, single or double quote) name part.
    fn name_part(&mut self) -> Option<()> {
        self.skip_space();
        let rest = &self.text[self.at..];
        let quote = rest.chars().next()?;
        if matches!(quote, '`' | '\'' | '"') {
            let mut i = 1;
            let bytes = rest.as_bytes();
            while i < bytes.len() {
                if bytes[i] == quote as u8 {
                    if bytes.get(i + 1) == Some(&(quote as u8)) {
                        i += 2;
                        continue;
                    }
                    self.at += i + 1;
                    return Some(());
                }
                i += 1;
            }
            return None;
        }
        let len = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$' || c == '%'))
            .unwrap_or(rest.len());
        if len == 0 {
            return None;
        }
        self.at += len;
        Some(())
    }
}
