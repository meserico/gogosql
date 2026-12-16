//! Lexical rules of a dialect, shared by the splitter, tokenizer, classifier and formatter so the
//! four never disagree about where a string or a comment ends.

/// How a routine body is kept in one statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RoutineBodyRule {
    #[default]
    None,
    /// Everything up to the batch separator (SQL Server `GO`, Oracle `/`).
    UntilBatchSeparator,
    /// Counted BEGIN … END / CASE … END (MySQL, SQLite triggers, PostgreSQL BEGIN ATOMIC).
    BeginEnd,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct SplitterOptions {
    pub supports_dollar_quoting: bool,
    pub supports_backtick_identifiers: bool,
    pub supports_bracket_identifiers: bool,
    pub supports_backslash_escapes: bool,
    /// Only `E'…'` strings honour backslashes (PostgreSQL).
    pub supports_escape_string_prefix: bool,
    /// `#` starts a line comment (MySQL only).
    pub supports_hash_line_comments: bool,
    pub supports_nested_block_comments: bool,
    /// A word alone on its line ending a batch: `GO` or `/`.
    pub batch_separator_word: Option<&'static str>,
    /// The server takes everything between two separator lines as one unit, with its variables
    /// and control flow (a T-SQL batch): a script is sent batch by batch, not statement by
    /// statement.
    pub whole_batches: bool,
    pub routine_bodies: RoutineBodyRule,
    /// DECLARE/BEGIN start a PL/SQL block.
    pub supports_plsql_blocks: bool,
    /// MySQL client `DELIMITER x` directive.
    pub supports_delimiter_directive: bool,
    /// `--` starts a comment only when a space or control character follows it (MySQL: `5--1`
    /// is a subtraction).
    pub dash_comment_needs_space: bool,
    /// `/*! … */`, `/*!NNNNN … */` and `/*M! … */` are executable comments: their body is code
    /// (MySQL, MariaDB).
    pub supports_executable_comments: bool,
    /// `"…"` is a string literal, honouring backslash escapes like `'…'` (MySQL without
    /// `ANSI_QUOTES`).
    pub double_quote_is_string: bool,
    /// Oracle's alternative quoting: `q'[…]'`, `nq'{…}'`, `q'!…!'`.
    pub supports_q_quotes: bool,
    /// A session setting can switch backslash escapes on or off (MySQL `NO_BACKSLASH_ESCAPES`,
    /// PostgreSQL `standard_conforming_strings`): fail-closed checks read the text both ways.
    pub backslash_depends_on_session: bool,
    /// A session setting can make `"` quote an identifier instead of a string (MySQL
    /// `ANSI_QUOTES`): fail-closed checks read the text both ways.
    pub double_quote_depends_on_session: bool,
    /// A line comment also ends at a carriage return standing alone (PostgreSQL, DuckDB). Elsewhere
    /// only a line feed ends it; fail-closed checks refuse a lone carriage return anyway.
    pub line_comment_ends_at_cr: bool,
    /// The engine behind the connection is not known (an ODBC driver naming an unknown DBMS):
    /// fail-closed checks read the text with the rules of every engine and require all to pass.
    pub any_backend: bool,
}

/// The lexical rules of each engine, defined once: the providers' dialects hand these out and the
/// fail-closed checks and their tests read the same values, so the rules cannot drift apart.
impl SplitterOptions {
    /// Plain ANSI: single-quoted strings, double-quoted identifiers, `--` and `/* */` comments.
    pub fn ansi() -> Self {
        Self::default()
    }

    /// PostgreSQL: `$tag$` bodies, `E'…'` escape strings, nested block comments, and backslash
    /// escapes in every literal once a session turns `standard_conforming_strings` off.
    pub fn postgresql() -> Self {
        Self {
            // Dollar quoting is what makes PL/pgSQL bodies splittable at all: without it, every
            // semicolon inside a function body would be mistaken for a terminator.
            supports_dollar_quoting: true,
            // A backslash is an ordinary character in a PostgreSQL literal unless it is written
            // as E'...', or the session has `standard_conforming_strings` off.
            supports_escape_string_prefix: true,
            backslash_depends_on_session: true,
            supports_nested_block_comments: true,
            // A $$ body needs nothing; a SQL-standard BEGIN ATOMIC … END body does.
            routine_bodies: RoutineBodyRule::BeginEnd,
            line_comment_ends_at_cr: true,
            ..Self::ansi()
        }
    }

    /// DuckDB reads text with PostgreSQL's scanner: `$tag$` bodies, `E'…'` strings, nested
    /// block comments (it has no `standard_conforming_strings` switch).
    pub fn duckdb() -> Self {
        Self {
            supports_dollar_quoting: true,
            supports_escape_string_prefix: true,
            supports_nested_block_comments: true,
            line_comment_ends_at_cr: true,
            ..Self::ansi()
        }
    }

    /// SQL Server: `[name]`, nested block comments, `GO` batches.
    pub fn sqlserver() -> Self {
        Self {
            supports_bracket_identifiers: true,
            supports_nested_block_comments: true,
            // GO is not a SQL statement but a batch separator the client acts on.
            batch_separator_word: Some("GO"),
            whole_batches: true,
            // A procedure, function, trigger or view body runs to the end of its batch.
            routine_bodies: RoutineBodyRule::UntilBatchSeparator,
            ..Self::ansi()
        }
    }

    /// MySQL and MariaDB, with backslash escapes on or off (`NO_BACKSLASH_ESCAPES`).
    pub fn mysql(backslash_escapes: bool) -> Self {
        Self {
            supports_backtick_identifiers: true,
            supports_backslash_escapes: backslash_escapes,
            supports_hash_line_comments: true,
            // Routines are written either with the client's DELIMITER directive or, pasted on
            // their own, as BEGIN … END with semicolons inside; both are understood.
            routine_bodies: RoutineBodyRule::BeginEnd,
            supports_delimiter_directive: true,
            // Read exactly as the server does: `5--1` is a subtraction, `/*! … */` is code, and
            // `"…"` is a string with backslash escapes unless the session switches ANSI_QUOTES or
            // NO_BACKSLASH_ESCAPES, so fail-closed checks read the text both ways.
            dash_comment_needs_space: true,
            supports_executable_comments: true,
            double_quote_is_string: true,
            backslash_depends_on_session: true,
            double_quote_depends_on_session: true,
            ..Self::ansi()
        }
    }

    /// Oracle: `q'[…]'` quoting, PL/SQL blocks, units ending at a `/` line.
    pub fn oracle() -> Self {
        Self {
            batch_separator_word: Some("/"),
            routine_bodies: RoutineBodyRule::UntilBatchSeparator,
            supports_plsql_blocks: true,
            supports_q_quotes: true,
            ..Self::ansi()
        }
    }

    /// SQLite: `[name]` and `` `name` ``, triggers with BEGIN … END bodies.
    pub fn sqlite() -> Self {
        Self {
            supports_bracket_identifiers: true,
            supports_backtick_identifiers: true,
            routine_bodies: RoutineBodyRule::BeginEnd,
            ..Self::ansi()
        }
    }

    /// The rules of the engine an ODBC driver names (`SQL_DBMS_NAME`). An engine whose rules are
    /// not known gets plain ANSI with the driver's identifier quote for the editor, and
    /// [`SplitterOptions::any_backend`] so fail-closed checks read the text every way.
    pub fn for_dbms(dbms_name: &str, quote: char) -> Self {
        let name = dbms_name.to_ascii_lowercase();
        let has = |needle: &str| name.contains(needle);
        if has("postgres") {
            Self::postgresql()
        } else if has("mysql") || has("mariadb") {
            Self::mysql(true)
        } else if has("sql server") {
            Self::sqlserver()
        } else if has("oracle") {
            Self::oracle()
        } else if has("sqlite") {
            Self::sqlite()
        } else if has("duckdb") {
            Self::duckdb()
        } else {
            Self {
                supports_backtick_identifiers: quote == '`',
                supports_bracket_identifiers: quote == '[',
                any_backend: true,
                ..Self::ansi()
            }
        }
    }

    /// The rules of every engine whose text an unknown backend might read like.
    pub fn every_engine() -> [Self; 8] {
        [
            Self::ansi(),
            Self::postgresql(),
            Self::duckdb(),
            Self::sqlserver(),
            Self::mysql(true),
            Self::oracle(),
            Self::sqlite(),
            // Brackets and backticks together with backslashes: the widest identifier quoting.
            Self {
                supports_bracket_identifiers: true,
                supports_backtick_identifiers: true,
                supports_backslash_escapes: true,
                supports_hash_line_comments: true,
                supports_nested_block_comments: true,
                ..Self::ansi()
            },
        ]
    }
}
