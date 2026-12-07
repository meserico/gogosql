//! Lexical rules of a dialect, shared by the splitter, tokenizer, classifier and formatter so the
//! four never disagree about where a string or a comment ends.

/// How a routine body is kept in one statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RoutineBodyRule {
    #[default]
    None,
    /// Everything up to the batch separator (SQL Server `GO`, Oracle `/`).
    UntilBatchSeparator,
    /// Counted BEGIN … END / CASE … END (MySQL, SQLite triggers, PostgreSQL BEGIN ATOMIC).
    BeginEnd,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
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
}

impl SplitterOptions {
    /// Plain ANSI: single-quoted strings, double-quoted identifiers, `--` and `/* */` comments.
    pub fn ansi() -> Self {
        Self::default()
    }
}
