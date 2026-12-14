//! The one owner of the lexical rules: where a comment, a string, a quoted identifier or a
//! dollar-quoted body starts and ends, per dialect. The tokenizer and the statement splitter both
//! call [`scan_enclosed`], so the editor, the formatter, the read-only check and the MCP guard can
//! never read the same text two ways.
//!
//! The rules follow the servers exactly, because the MCP guard and the read-only check depend on
//! it: a text the guard reads as a comment but the server runs as code is a bypass.
//!
//! - MySQL: `--` is a comment only when a space or control character follows it (`5--1` is a
//!   subtraction); `/*! … */`, `/*!NNNNN … */` and MariaDB's `/*M! … */` are executable comments
//!   whose body is code; `"…"` is a string with backslash escapes unless `ANSI_QUOTES` is on.
//! - Oracle: `q'X…X'` / `nq'X…X'` alternative quoting, with `[]`, `{}`, `()` and `<>` pairs or
//!   any other delimiter repeated.
//! - PostgreSQL: `E'…'` escape strings and `$tag$ … $tag$` bodies.
//!
//! Where a server setting can change the reading (`sql_mode` on MySQL, `standard_conforming_strings`
//! on PostgreSQL) or the engine is not known (an ODBC driver naming an unknown DBMS), [`readings`]
//! lists every reading the server could make, so a fail-closed check can require all of them to
//! pass. What no reading can model is reported as uncertain ([`LexState::is_complete`] is false)
//! and refused by those checks: a carriage return standing alone (engines disagree on whether it
//! ends a line comment), whitespace outside ASCII and NUL (read as part of a name by some
//! engines), and MySQL's versioned or MariaDB-only executable comments (`/*!NNNNN … */`,
//! `/*M! … */`), whose body is code or a comment depending on the server.

use crate::lex::{byte_at, is_identifier_char, next_index, prev_char, prev_index};
use crate::tokenizer::TokenKind;
use gogosql_abstractions::SplitterOptions;

/// The lexical switches of one reading, derived from [`SplitterOptions`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LexRules {
    pub brackets: bool,
    pub backticks: bool,
    pub hash_comments: bool,
    pub nested_comments: bool,
    pub dollar_quotes: bool,
    pub backslash_escapes: bool,
    pub escape_string_prefix: bool,
    pub dash_comment_needs_space: bool,
    pub executable_comments: bool,
    pub double_quote_is_string: bool,
    pub q_quotes: bool,
    pub line_comment_ends_at_cr: bool,
}

impl LexRules {
    /// The rules of `options`. Without options, both `[x]` and `` `x` `` identifier quotes are
    /// accepted: that is what the editor did before it knew about dialects.
    pub fn of(options: Option<&SplitterOptions>) -> Self {
        let Some(o) = options else {
            return Self {
                brackets: true,
                backticks: true,
                ..Self::default()
            };
        };
        Self {
            brackets: o.supports_bracket_identifiers,
            backticks: o.supports_backtick_identifiers,
            hash_comments: o.supports_hash_line_comments,
            nested_comments: o.supports_nested_block_comments,
            dollar_quotes: o.supports_dollar_quoting,
            backslash_escapes: o.supports_backslash_escapes,
            escape_string_prefix: o.supports_escape_string_prefix,
            dash_comment_needs_space: o.dash_comment_needs_space,
            executable_comments: o.supports_executable_comments,
            double_quote_is_string: o.double_quote_is_string,
            q_quotes: o.supports_q_quotes,
            line_comment_ends_at_cr: o.line_comment_ends_at_cr,
        }
    }
}

/// Every reading a server could make of a text under `options`: the options themselves, then
/// each variant a session setting can switch to (backslash escapes on or off, `"` a string or an
/// identifier). For an unknown backend ([`SplitterOptions::any_backend`]), the readings of every
/// engine. A fail-closed check passes a text only when every reading passes.
pub fn readings(options: &SplitterOptions) -> Vec<SplitterOptions> {
    if options.any_backend {
        let mut all = vec![SplitterOptions {
            any_backend: false,
            ..options.clone()
        }];
        for engine in SplitterOptions::every_engine() {
            for reading in readings(&engine) {
                if !all.contains(&reading) {
                    all.push(reading);
                }
            }
        }
        return all;
    }
    let mut all = vec![options.clone()];
    if options.backslash_depends_on_session {
        let flipped = all
            .iter()
            .map(|o| SplitterOptions {
                supports_backslash_escapes: !o.supports_backslash_escapes,
                ..o.clone()
            })
            .collect::<Vec<_>>();
        all.extend(flipped);
    }
    if options.double_quote_depends_on_session {
        let flipped = all
            .iter()
            .map(|o| SplitterOptions {
                double_quote_is_string: !o.double_quote_is_string,
                ..o.clone()
            })
            .collect::<Vec<_>>();
        all.extend(flipped);
    }
    all
}

/// State carried across a scan: an open executable comment (whose `*/` closes it), whether
/// anything was left unterminated, and whether something was met that servers may read in more
/// than one way.
#[derive(Debug, Default)]
pub(crate) struct LexState {
    in_executable_comment: bool,
    pub incomplete: bool,
    pub uncertain: bool,
}

impl LexState {
    /// Whether the scan ended with every comment, string and quote closed and nothing read in a
    /// way the server might not share. Fail-closed readers refuse text where this is false.
    pub fn is_complete(&self) -> bool {
        !self.incomplete && !self.in_executable_comment && !self.uncertain
    }
}

/// Whether `sql` holds a character the engines do not agree on: a carriage return not followed
/// by a line feed (it ends a line comment on some engines only), NUL, or whitespace outside
/// ASCII (a name character to PostgreSQL's and MySQL's scanners, a separator to others).
pub(crate) fn has_ambiguous_characters(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let lone_cr = bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| (b == b'\r' && bytes.get(i + 1) != Some(&b'\n')) || b == 0);
    lone_cr || (!sql.is_ascii() && sql.chars().any(|c| !c.is_ascii() && c.is_whitespace()))
}

/// Reads the comment, string, quoted identifier or dollar-quoted body starting at `index`: its
/// kind and the byte offset just past it. `None` when none starts there. The opening and closing
/// markers of an executable comment are returned as comments of their own, and the body between
/// them is left to the caller as code.
pub(crate) fn scan_enclosed(
    sql: &str,
    index: usize,
    rules: &LexRules,
    state: &mut LexState,
) -> Option<(TokenKind, usize)> {
    let next = byte_at(sql, index + 1);
    match byte_at(sql, index) {
        b'-' if next == b'-'
            && (!rules.dash_comment_needs_space || byte_at(sql, index + 2) <= b' ') =>
        {
            // MySQL wants a space or a control character (or the end) after `--`; `5--1` is
            // five minus minus one. Byte 0 past the end counts as the end.
            Some((TokenKind::Comment, scan_to_end_of_line(sql, index, rules)))
        }
        b'#' if rules.hash_comments => {
            Some((TokenKind::Comment, scan_to_end_of_line(sql, index, rules)))
        }
        b'/' if next == b'*' => {
            if rules.executable_comments
                && let Some((end, conditional)) = executable_comment_opener(sql, index)
            {
                state.in_executable_comment = true;
                // Code or a comment depending on the server's version or product.
                state.uncertain |= conditional;
                return Some((TokenKind::Comment, end));
            }
            let (end, closed) = scan_block_comment(sql, index, rules.nested_comments);
            state.incomplete |= !closed;
            Some((TokenKind::Comment, end))
        }
        b'*' if next == b'/' && state.in_executable_comment => {
            state.in_executable_comment = false;
            Some((TokenKind::Comment, index + 2))
        }
        b'\'' => Some((TokenKind::Literal, scan_string(sql, index, rules, state))),
        b'"' if rules.double_quote_is_string => {
            let (end, closed) = scan_quoted(sql, index, b'"', rules.backslash_escapes);
            state.incomplete |= !closed;
            Some((TokenKind::Literal, end))
        }
        quote @ (b'"' | b'`') if quote == b'"' || rules.backticks => {
            // A backslash never escapes inside a quoted identifier, whatever literals do.
            let (end, closed) = scan_quoted(sql, index, quote, false);
            state.incomplete |= !closed;
            Some((TokenKind::QuotedIdentifier, end))
        }
        b'[' if rules.brackets => {
            let (end, closed) = scan_quoted_until(sql, index + 1, b']');
            state.incomplete |= !closed;
            Some((TokenKind::QuotedIdentifier, end))
        }
        // Not after a name character: in a$b$ the dollars belong to the name.
        b'$' if rules.dollar_quotes && !is_identifier_char(prev_char(sql, index)) => {
            let tag = read_dollar_tag(sql, index)?;
            let body_start = index + tag.len();
            let end = sql[body_start..]
                .find(tag)
                .map(|p| body_start + p + tag.len());
            state.incomplete |= end.is_none();
            Some((TokenKind::Literal, end.unwrap_or(sql.len())))
        }
        _ => None,
    }
}

/// The end of `/*!`, `/*!NNNNN`, `/*M!` or `/*M!NNNNNN` at `index` (where the body starts), and
/// whether the body is code only on some servers (a version number, or MariaDB's `M`); `None`
/// when the comment is an ordinary one.
fn executable_comment_opener(sql: &str, index: usize) -> Option<(usize, bool)> {
    let mut cursor = index + 2;
    let mariadb = matches!(byte_at(sql, cursor), b'M' | b'm') && byte_at(sql, cursor + 1) == b'!';
    if mariadb {
        cursor += 1;
    }
    if byte_at(sql, cursor) != b'!' {
        return None;
    }
    cursor += 1;
    let digits = sql.as_bytes()[cursor.min(sql.len())..]
        .iter()
        .take(6)
        .take_while(|b| b.is_ascii_digit())
        .count();
    Some((cursor + digits, mariadb || digits > 0))
}

/// A single-quoted literal whose quote is at `quote`: an Oracle `q'X…X'` where the dialect has
/// them and a `q`/`nq` prefix stands before it, otherwise a string with the dialect's escapes.
fn scan_string(sql: &str, quote: usize, rules: &LexRules, state: &mut LexState) -> usize {
    if rules.q_quotes
        && has_q_prefix(sql, quote)
        && let Some(end) = scan_q_quoted(sql, quote)
    {
        return end.unwrap_or_else(|| {
            state.incomplete = true;
            sql.len()
        });
    }
    let (end, closed) = scan_quoted(sql, quote, b'\'', honours_backslash(sql, quote, rules));
    state.incomplete |= !closed;
    end
}

/// Whether `q` or `nq`, standing alone, is glued to the quote at `quote`.
fn has_q_prefix(sql: &str, quote: usize) -> bool {
    if !matches!(prev_char(sql, quote), 'q' | 'Q') {
        return false;
    }
    let before_q = prev_index(sql, quote);
    let mut before = prev_char(sql, before_q);
    if matches!(before, 'n' | 'N') {
        before = prev_char(sql, prev_index(sql, before_q));
    }
    !is_identifier_char(before) && before != '#'
}

/// Reads `q'X…X'` from its quote. `None` when no valid delimiter follows the quote (Oracle then
/// reports an error, and the text is read as an ordinary string); `Some(None)` when it is never
/// closed.
fn scan_q_quoted(sql: &str, quote: usize) -> Option<Option<usize>> {
    let open = crate::lex::char_at(sql, quote + 1)?;
    if open.is_whitespace() {
        return None;
    }
    let close = match open {
        '[' => ']',
        '{' => '}',
        '(' => ')',
        '<' => '>',
        other => other,
    };
    let body = quote + 1 + open.len_utf8();
    let mut closing = [0u8; 5];
    let closing = {
        let n = close.encode_utf8(&mut closing).len();
        closing[n] = b'\'';
        &closing[..=n]
    };
    Some(
        sql.as_bytes()[body.min(sql.len())..]
            .windows(closing.len())
            .position(|w| w == closing)
            .map(|p| body + p + closing.len()),
    )
}

/// Whether a backslash escapes the next character in the literal whose opening quote is here.
fn honours_backslash(sql: &str, quote: usize, rules: &LexRules) -> bool {
    if rules.backslash_escapes {
        return true;
    }
    // E'...' is PostgreSQL's escape string. The E has to stand alone: in name'...' it is the last
    // letter of an identifier, not a prefix.
    rules.escape_string_prefix
        && matches!(prev_char(sql, quote), 'E' | 'e')
        && !is_identifier_char(prev_char(sql, prev_index(sql, quote)))
}

/// A line comment ends at the line feed, and at a lone carriage return where the dialect says
/// so (PostgreSQL, DuckDB). Fail-closed readers refuse a lone carriage return on every engine
/// ([`has_ambiguous_characters`]).
fn scan_to_end_of_line(sql: &str, index: usize, rules: &LexRules) -> usize {
    sql.as_bytes()[index..]
        .iter()
        .position(|&b| b == b'\n' || (rules.line_comment_ends_at_cr && b == b'\r'))
        .map_or(sql.len(), |p| index + p)
}

fn scan_block_comment(sql: &str, mut index: usize, nested: bool) -> (usize, bool) {
    let bytes = sql.as_bytes();
    let mut depth = 1;
    index += 2;
    while index < bytes.len() {
        if nested && bytes[index] == b'/' && byte_at(sql, index + 1) == b'*' {
            depth += 1;
            index += 2;
            continue;
        }
        if bytes[index] == b'*' && byte_at(sql, index + 1) == b'/' {
            depth -= 1;
            index += 2;
            if depth == 0 {
                return (index, true);
            }
            continue;
        }
        index += 1;
    }
    (bytes.len(), false)
}

/// Reads a quoted run from its opening quote; a doubled quote stays inside. The end, and whether
/// the closing quote was found (an unterminated run keeps the rest of the text, so formatting
/// never deletes what the user typed).
fn scan_quoted(sql: &str, mut index: usize, quote: u8, backslash_escapes: bool) -> (usize, bool) {
    let bytes = sql.as_bytes();
    index += 1;
    while index < bytes.len() {
        if backslash_escapes && bytes[index] == b'\\' && index + 1 < bytes.len() {
            // Skip the backslash and the whole character it escapes.
            index = next_index(sql, index + 1);
            continue;
        }
        if bytes[index] == quote {
            if byte_at(sql, index + 1) == quote {
                index += 2;
                continue;
            }
            return (index + 1, true);
        }
        index += 1;
    }
    (bytes.len(), false)
}

/// `[name]` from just past the `[`: `]]` stays inside.
fn scan_quoted_until(sql: &str, mut index: usize, close: u8) -> (usize, bool) {
    let bytes = sql.as_bytes();
    while index < bytes.len() {
        if bytes[index] == close {
            if byte_at(sql, index + 1) == close {
                index += 2;
                continue;
            }
            return (index + 1, true);
        }
        index += 1;
    }
    (bytes.len(), false)
}

/// Reads a `$tag$` at `index`; `None` when no tag stands there.
fn read_dollar_tag(sql: &str, index: usize) -> Option<&str> {
    let mut cursor = index + 1;
    // A tag cannot start with a digit: $1 is a positional parameter, not the start of a body.
    if byte_at(sql, cursor).is_ascii_digit() {
        return None;
    }
    while let Some(c) = crate::lex::char_at(sql, cursor) {
        if !crate::lex::is_tag_char(c) {
            break;
        }
        cursor += c.len_utf8();
    }
    if byte_at(sql, cursor) != b'$' {
        return None;
    }
    Some(&sql[index..=cursor])
}

/// Where a comment, string or quoted identifier left open at the end of `text` starts, and
/// whether it is a comment; `None` when everything is closed. Used to carry the lexical state
/// across lines by readers that work line by line.
pub fn open_construct(text: &str, options: &SplitterOptions) -> Option<(usize, bool)> {
    let rules = LexRules::of(Some(options));
    let mut state = LexState::default();
    let mut index = 0;
    while index < text.len() {
        match scan_enclosed(text, index, &rules, &mut state) {
            Some((kind, end)) => {
                if state.incomplete {
                    return Some((index, kind == TokenKind::Comment));
                }
                index = end;
            }
            None => index = next_index(text, index),
        }
    }
    None
}

/// The end of the comment, string or quoted identifier starting at `at` (the end of `text` when
/// it is never closed), read with one scan from its start.
pub fn construct_end(text: &str, at: usize, options: &SplitterOptions) -> usize {
    let rules = LexRules::of(Some(options));
    scan_enclosed(text, at, &rules, &mut LexState::default()).map_or(text.len(), |(_, end)| end)
}

/// `sql` ended by `terminator` (`;`, or nothing): trailing whitespace, semicolons and terminators are dropped, and when
/// the text ends inside a line comment the terminator goes on a line of its own, or it would be
/// part of the comment and the next statement would run on into this one.
pub fn terminate(sql: &str, terminator: &str, options: Option<&SplitterOptions>) -> String {
    // A `;` already there goes too, whatever this dialect ends statements with.
    let chars: Vec<char> = terminator.chars().chain([';']).collect();
    let body = sql.trim_end().trim_end_matches(chars.as_slice()).trim_end();
    let ends_in_line_comment = crate::tokenizer::tokenize(body, options)
        .last()
        .is_some_and(|t| {
            t.kind == TokenKind::Comment && !(t.text.starts_with("/*") && t.text.ends_with("*/"))
        });
    let mut out = String::with_capacity(body.len() + terminator.len() + 1);
    out.push_str(body);
    if ends_in_line_comment && !terminator.is_empty() {
        out.push('\n');
    }
    out.push_str(terminator);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mysql() -> SplitterOptions {
        SplitterOptions::mysql(true)
    }

    fn scan(sql: &str, options: &SplitterOptions) -> Option<(TokenKind, usize)> {
        scan_enclosed(
            sql,
            0,
            &LexRules::of(Some(options)),
            &mut LexState::default(),
        )
    }

    #[test]
    fn a_terminator_after_a_line_comment_goes_on_its_own_line() {
        let sqlite = SplitterOptions::sqlite();
        assert_eq!(
            terminate("CREATE VIEW v AS SELECT 1 -- note", ";", Some(&sqlite)),
            "CREATE VIEW v AS SELECT 1 -- note\n;"
        );
        assert_eq!(
            terminate("CREATE VIEW v AS SELECT 1;  ", ";", Some(&sqlite)),
            "CREATE VIEW v AS SELECT 1;"
        );
        assert_eq!(
            terminate("SELECT 1 /* c */", ";", Some(&sqlite)),
            "SELECT 1 /* c */;"
        );
        // Split again, the next statement stays apart.
        let script = format!(
            "{}\n\nCREATE TEMP TABLE g (x);",
            terminate("CREATE VIEW v AS SELECT 1 -- note", ";", Some(&sqlite))
        );
        assert_eq!(crate::splitter::split(&script, &sqlite).len(), 2);
    }

    #[test]
    fn mysql_dash_comments_need_a_space() {
        assert_eq!(scan("--1", &mysql()), None);
        assert_eq!(scan("-- 1", &mysql()), Some((TokenKind::Comment, 4)));
        assert_eq!(scan("--\t1", &mysql()), Some((TokenKind::Comment, 4)));
        assert_eq!(scan("--", &mysql()), Some((TokenKind::Comment, 2)));
        assert_eq!(
            scan("--1", &SplitterOptions::ansi()),
            Some((TokenKind::Comment, 3))
        );
    }

    #[test]
    fn executable_comment_markers_are_comments_around_code() {
        for (sql, end, conditional) in [
            ("/*! x */", 3, false),
            ("/*!50100 x */", 8, true),
            ("/*M!100100 x */", 10, true),
        ] {
            let mut state = LexState::default();
            let rules = LexRules::of(Some(&mysql()));
            assert_eq!(
                scan_enclosed(sql, 0, &rules, &mut state),
                Some((TokenKind::Comment, end))
            );
            assert!(!state.is_complete());
            let close = sql.len() - 2;
            assert_eq!(
                scan_enclosed(sql, close, &rules, &mut state),
                Some((TokenKind::Comment, sql.len()))
            );
            // A versioned or MariaDB-only body is code on some servers only: uncertain.
            assert_eq!(state.is_complete(), !conditional, "{sql}");
        }
        // Elsewhere it is a plain comment.
        assert_eq!(
            scan("/*! x */", &SplitterOptions::ansi()),
            Some((TokenKind::Comment, 8))
        );
    }

    #[test]
    fn q_quotes_take_every_delimiter() {
        let oracle = SplitterOptions {
            supports_q_quotes: true,
            ..SplitterOptions::ansi()
        };
        let rules = LexRules::of(Some(&oracle));
        for (sql, body) in [
            ("q'[ ' ]' x", "q'[ ' ]'"),
            ("q'{ ' }' x", "q'{ ' }'"),
            ("q'( ' )' x", "q'( ' )'"),
            ("q'< ' >' x", "q'< ' >'"),
            ("Q'! ' !' x", "Q'! ' !'"),
            ("nq'# ;' #' x", "nq'# ;' #'"),
        ] {
            let quote = sql.find('\'').unwrap();
            let mut state = LexState::default();
            let (kind, end) = scan_enclosed(sql, quote, &rules, &mut state).unwrap();
            assert_eq!((kind, &sql[..end]), (TokenKind::Literal, body), "{sql}");
            assert!(state.is_complete());
        }
        // A name ending in q is not a prefix.
        let sql = "abq'x' ";
        let mut state = LexState::default();
        assert_eq!(
            scan_enclosed(sql, 3, &rules, &mut state),
            Some((TokenKind::Literal, 6))
        );
    }

    #[test]
    fn readings_cover_every_session_mode() {
        assert_eq!(readings(&mysql()).len(), 4);
        assert_eq!(readings(&SplitterOptions::ansi()).len(), 1);
        // standard_conforming_strings can be switched off.
        assert_eq!(readings(&SplitterOptions::postgresql()).len(), 2);
        // An unknown ODBC backend is read the way of every engine.
        let any = readings(&SplitterOptions::for_dbms("Unknown DB", '"'));
        for engine in SplitterOptions::every_engine() {
            for reading in readings(&engine) {
                assert!(any.contains(&reading));
            }
        }
    }

    #[test]
    fn line_comments_end_at_a_lone_cr_only_where_the_engine_says_so() {
        let sql = "-- a\rb\nc";
        assert_eq!(scan(sql, &mysql()), Some((TokenKind::Comment, 6)));
        assert_eq!(
            scan(sql, &SplitterOptions::postgresql()),
            Some((TokenKind::Comment, 4))
        );
        assert!(has_ambiguous_characters("SELECT 1 -- \r'"));
        assert!(!has_ambiguous_characters("SELECT 1 -- x\r\nSELECT 2"));
        assert!(has_ambiguous_characters("SELECT 1\u{a0}"));
        assert!(has_ambiguous_characters("SELECT 1\0"));
        assert!(!has_ambiguous_characters("SELECT 'città €'"));
    }

    #[test]
    fn non_ascii_characters_belong_to_tags_and_names() {
        let pg = SplitterOptions::postgresql();
        // `$€$` is a tag, as PostgreSQL reads it.
        assert_eq!(
            scan("$€$'$€$ x", &pg),
            Some((TokenKind::Literal, "$€$'$€$".len()))
        );
        // In `x€$a$` the dollars belong to the name.
        let rules = LexRules::of(Some(&pg));
        let sql = "x€$a$";
        assert_eq!(
            scan_enclosed(sql, "x€".len(), &rules, &mut LexState::default()),
            None
        );
    }

    #[test]
    fn unterminated_text_is_reported() {
        let mut state = LexState::default();
        let rules = LexRules::of(None);
        scan_enclosed("'abc", 0, &rules, &mut state);
        assert!(!state.is_complete());
    }
}
