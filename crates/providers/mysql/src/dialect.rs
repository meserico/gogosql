//! SQL rules of MySQL and MariaDB.
//!
//! Template Method: only the hooks MySQL does differently are overridden. Four shared instances
//! exist: MySQL and MariaDB, each with and without `NO_BACKSLASH_ESCAPES`; the provider picks one
//! once the server is known.

use crate::ddl::MySqlDdlGenerator;
use chrono::Datelike;
use gogosql_abstractions::{InferredColumnType, ProviderId, RoutineDefinition, SplitterOptions};
use gogosql_sql::{DdlGenerator, Dialect};
use std::sync::{Arc, LazyLock};

/// The stable key of the MySQL engine (MariaDB included), persisted in saved connections.
pub const PROVIDER_KEY: &str = "mysql";

/// Appended to a routine's name to compile its new body under a name nobody uses.
pub const CHECK_SUFFIX: &str = "__gogosql_check";

/// The last instant of the `TIMESTAMP` range (2038-01-19 03:14:07 UTC) every server version
/// accepts in `FROM_UNIXTIME`.
const TIMESTAMP_MAX_EPOCH: i64 = 2_147_483_647;

pub struct MySqlDialect {
    options: SplitterOptions,
    ddl: MySqlDdlGenerator,
    backslash_escapes: bool,
    mariadb: bool,
    zone: SessionZone,
    /// The server's version, for a dialect bound to one session.
    version: Option<String>,
}

/// The session's time zone, read once when the connection opens (`@@session.time_zone`, and
/// `@@system_time_zone` for `SYSTEM`): what a zoned value is converted to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionZone {
    /// Not known (no connection yet, or a name the time-zone database does not hold).
    #[default]
    Unknown,
    /// A fixed offset such as `+02:00`.
    Fixed(chrono::FixedOffset),
    /// A named zone with its daylight-saving rules.
    Named(chrono_tz::Tz),
}

impl SessionZone {
    /// The zone from the server's two variables.
    ///
    /// For `SYSTEM`, `@@system_time_zone` is usually the abbreviation in force when the server
    /// started (`CET`, `EST`, `EDT`), which names no rules: several abbreviations are old-style
    /// zones of the time-zone database with other rules (`EST` never observes daylight saving
    /// time). Only a full zone name (`Area/City`) or `UTC` is trusted there; anything else is
    /// [`SessionZone::Unknown`], converted on the server.
    pub fn parse(session: &str, system: &str) -> SessionZone {
        let name = session.trim();
        let name = if name.eq_ignore_ascii_case("SYSTEM") {
            let system = system.trim();
            if !(system.contains('/') || system.eq_ignore_ascii_case("UTC")) {
                return SessionZone::Unknown;
            }
            system
        } else {
            name
        };
        if let Some(offset) = parse_offset(name) {
            return SessionZone::Fixed(offset);
        }
        match name.parse::<chrono_tz::Tz>() {
            Ok(tz) => SessionZone::Named(tz),
            Err(_) => SessionZone::Unknown,
        }
    }

    /// The local time of `value` in this zone; `None` when the zone is unknown.
    pub fn local(
        &self,
        value: &chrono::DateTime<chrono::FixedOffset>,
    ) -> Option<chrono::NaiveDateTime> {
        match self {
            SessionZone::Unknown => None,
            SessionZone::Fixed(offset) => Some(value.with_timezone(offset).naive_local()),
            SessionZone::Named(tz) => Some(value.with_timezone(tz).naive_local()),
        }
    }
}

/// A year inside the `TIMESTAMP` range (1971 to 2037) whose calendar is the same as `year`'s:
/// same weekday on 1 January and same leap status, so a rule such as "last Sunday of March"
/// falls on the same date. `None` only when no such year exists (never, as the calendar repeats
/// every 28 years within a century).
pub fn twin_year(year: i32) -> Option<i32> {
    let first = chrono::NaiveDate::from_ymd_opt(year, 1, 1)?;
    let leap = chrono::NaiveDate::from_ymd_opt(year, 2, 29).is_some();
    (1971..=2037).find(|&y| {
        chrono::NaiveDate::from_ymd_opt(y, 1, 1).is_some_and(|d| d.weekday() == first.weekday())
            && chrono::NaiveDate::from_ymd_opt(y, 2, 29).is_some() == leap
    })
}

/// Whether a Unix time lies in the `TIMESTAMP` range, where `FROM_UNIXTIME` converts it with
/// the session zone's own rules.
pub fn in_timestamp_range(seconds: i64) -> bool {
    (1..=TIMESTAMP_MAX_EPOCH).contains(&seconds)
}

/// The same UTC day and time in a calendar-twin year inside the `TIMESTAMP` range (see
/// [`twin_year`]): its offset in the session zone is the one the original has that season.
pub fn twin_instant(utc: &chrono::NaiveDateTime) -> Option<chrono::NaiveDateTime> {
    twin_year(utc.date().year())
        .and_then(|year| utc.with_year(year))
        .filter(|t| in_timestamp_range(t.and_utc().timestamp()))
}

/// `+hh:mm` or `-hh:mm`, the form MySQL gives a fixed session zone.
fn parse_offset(text: &str) -> Option<chrono::FixedOffset> {
    let (sign, rest) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    let (hours, minutes) = rest.split_once(':')?;
    let seconds = hours.parse::<i32>().ok()? * 3600 + minutes.parse::<i32>().ok()? * 60;
    chrono::FixedOffset::east_opt(sign * seconds)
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
            options: SplitterOptions::mysql(backslash_escapes),
            ddl: MySqlDdlGenerator::new(),
            backslash_escapes,
            mariadb,
            zone: SessionZone::Unknown,
            version: None,
        }
    }

    /// The dialect of one connection: [`MySqlDialect::for_server`] knowing the session's time
    /// zone, so a zoned value outside the `TIMESTAMP` range is converted with that zone's rules,
    /// and the server's version, which the catalogue reads instead of asking again.
    pub fn for_session(
        mariadb: bool,
        backslash_escapes: bool,
        zone: SessionZone,
        version: &str,
    ) -> Arc<MySqlDialect> {
        Arc::new(Self {
            zone,
            version: Some(version.to_string()),
            ..Self::new(backslash_escapes, mariadb)
        })
    }

    /// The session's time zone (`Unknown` for a shared instance).
    pub fn zone(&self) -> SessionZone {
        self.zone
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

pub use gogosql_sql::MARIADB_FLAVOUR;

/// Whether a session's dialect is one of MariaDB's, as the dialect itself says: every instance,
/// shared or bound to a session's time zone, carries its flavour.
pub fn is_mariadb_dialect(dialect: &dyn Dialect) -> bool {
    dialect.server_flavour() == Some(MARIADB_FLAVOUR)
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

/// Server errors about one row's values that the server reports under the unspecified SQLSTATE
/// `HY000`: 1364 a column without a default left out, 1366 a value the column's type refuses,
/// 1411 a value a function refuses, 3819 a CHECK constraint violated.
const ROW_ERRNOS_UNDER_HY000: &[&str] = &["1364", "1366", "1411", "3819"];

impl Dialect for MySqlDialect {
    /// The server sends `HY000` with several ordinary row errors as well as with fatal ones: its
    /// error number tells them apart.
    fn error_scope(&self, error: &gogosql_abstractions::GgsError) -> gogosql_sql::ErrorScope {
        match error {
            gogosql_abstractions::GgsError::Database {
                sql_state: Some(state),
                engine_code: Some(code),
                ..
            } if state == "HY000" && ROW_ERRNOS_UNDER_HY000.contains(&code.as_str()) => {
                gogosql_sql::ErrorScope::Statement
            }
            _ => gogosql_sql::standard_error_scope(error),
        }
    }

    /// View, table and trigger names are case-sensitive on the usual (Linux) server: matched
    /// exactly, so a case-only rename is written as one rather than lost.
    fn identifier_rules(&self) -> gogosql_sql::identifiers::IdentifierRules {
        gogosql_sql::identifiers::IdentifierRules::EXACT
    }

    /// Column names are case-insensitive on every server and file system.
    fn column_rules(&self) -> gogosql_sql::identifiers::IdentifierRules {
        gogosql_sql::identifiers::IdentifierRules::CASE_INSENSITIVE
    }

    fn provider_id(&self) -> ProviderId {
        ProviderId::new(PROVIDER_KEY)
    }

    fn server_flavour(&self) -> Option<&'static str> {
        self.mariadb.then_some(MARIADB_FLAVOUR)
    }

    fn server_version(&self) -> Option<&str> {
        self.version.as_deref()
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
    /// `TIMESTAMP` range. The value is turned into the session time zone's local time, which is
    /// what `DATETIME` and `TIMESTAMP` both read:
    ///
    /// - inside the `TIMESTAMP` range, `FROM_UNIXTIME` of the instant, which applies the session
    ///   zone's own rules at the value's date (daylight saving time included, for a named zone
    ///   or `SYSTEM`, with or without the zone tables loaded);
    /// - outside it (before 1970 or after 2038), where `FROM_UNIXTIME` and `CONVERT_TZ` cannot
    ///   convert, the local time computed here with the session zone read when the connection
    ///   opened (its own rules at the value's date, from the bundled time-zone database);
    /// - outside it with the zone unknown (a dialect not bound to a connection, `SYSTEM` named
    ///   by an abbreviation, or a zone name the database does not hold), the UTC time moved by
    ///   the offset the server's own zone rules give the same day and time of a calendar-twin
    ///   year inside the range (see [`twin_year`]): the server converts it with
    ///   `FROM_UNIXTIME`, so the daylight-saving rule of the value's season applies.
    fn datetime_tz_literal(&self, value: &chrono::DateTime<chrono::FixedOffset>) -> String {
        let seconds = value.timestamp();
        if in_timestamp_range(seconds) {
            return format!(
                "FROM_UNIXTIME({seconds}.{:06})",
                value.timestamp_subsec_micros()
            );
        }
        if let Some(local) = self.zone.local(value) {
            return format!(
                "CAST({} AS DATETIME(6))",
                self.escape_literal(&gogosql_sql::dialect::format_timestamp(&local, ' '))
            );
        }
        let utc = value.naive_utc();
        let utc_text = self.escape_literal(&gogosql_sql::dialect::format_timestamp(&utc, ' '));
        match twin_instant(&utc) {
            // The twin instant's local time minus its UTC time is the zone's offset that season.
            Some(twin) => format!(
                "(CAST({utc_text} AS DATETIME(6)) + INTERVAL TIMESTAMPDIFF(SECOND, CAST({} AS DATETIME), FROM_UNIXTIME({})) SECOND)",
                self.escape_literal(&gogosql_sql::dialect::format_timestamp(&twin, ' ')),
                twin.and_utc().timestamp()
            ),
            None => format!(
                "(CAST({utc_text} AS DATETIME(6)) + INTERVAL TIMESTAMPDIFF(SECOND, UTC_TIMESTAMP(), NOW()) SECOND)"
            ),
        }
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
            return or_replace(body, self.splitter_options());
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
fn or_replace(body: &str, options: &SplitterOptions) -> String {
    // Read with MySQL's own lexical rules, so a `#` comment above the header is a comment.
    let plain = gogosql_sql::dialect::as_plain_create(body, Some(options));
    // Comments the editor keeps above the statement are skipped the same way the MySQL
    // header rename skips them.
    let mut lexer = HeaderLexer {
        text: &plain,
        at: 0,
    };
    lexer.skip_space();
    let start = lexer.at;
    let created = lexer.expect_word("CREATE").map(|()| {
        // An `OR REPLACE` already there is not written twice.
        let after_create = lexer.at;
        if !(lexer.expect_word("OR").is_some() && lexer.expect_word("REPLACE").is_some()) {
            lexer.at = after_create;
        }
    });
    match created {
        Some(()) => format!("{}CREATE OR REPLACE{}", &plain[..start], &plain[lexer.at..]),
        None => body.to_string(),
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
