//! Tokenizer.
//!
//! Splits SQL into words, literals, quoted identifiers, comments, whitespace and punctuation with
//! the same lexical rules as the statement splitter. Concatenating every token's text reproduces
//! the input exactly, which is what lets the formatter and the highlighter work on tokens without
//! ever losing a character the user typed.

use crate::lex::{byte_at, char_at, is_identifier_char, next_index, prev_char};
use gogosql_abstractions::SplitterOptions;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    Whitespace,
    Word,
    Literal,
    QuotedIdentifier,
    Comment,
    Punctuation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token<'a> {
    pub kind: TokenKind,
    pub text: &'a str,
    /// Byte offset in the input.
    pub start: usize,
}

impl Token<'_> {
    /// Whether the token is neither whitespace nor a comment.
    pub fn is_significant(&self) -> bool {
        !matches!(self.kind, TokenKind::Whitespace | TokenKind::Comment)
    }
}

const MULTI_CHARACTER_OPERATORS: &[&str] = &[
    "->>", "#>>", "<=>", "!~*", "<>", "<=", ">=", "!=", "||", "=>", "->", "#>", "@>", "<@", "&&",
    "<<", ">>", "**", "!~", "~*", "~~", "::", ":=",
];

/// Tokenizes `sql`. Without options, both `[x]` and `` `x` `` identifier quotes are accepted:
/// that is what the editor did before it knew about dialects, and neither is valid anything else
/// in ANSI SQL.
pub fn tokenize<'a>(sql: &'a str, options: Option<&SplitterOptions>) -> Vec<Token<'a>> {
    let brackets = options.is_none_or(|o| o.supports_bracket_identifiers);
    let backticks = options.is_none_or(|o| o.supports_backtick_identifiers);
    let hash_comments = options.is_some_and(|o| o.supports_hash_line_comments);
    let nested = options.is_some_and(|o| o.supports_nested_block_comments);
    let dollar_quotes = options.is_some_and(|o| o.supports_dollar_quoting);

    let mut tokens = Vec::new();
    let mut index = 0;
    let len = sql.len();

    let mut push = |kind: TokenKind, start: usize, end: usize| {
        tokens.push(Token {
            kind,
            text: &sql[start..end],
            start,
        })
    };

    while index < len {
        let start = index;
        let current = char_at(sql, index).unwrap_or('\0');
        let next = byte_at(sql, index + 1);

        if current.is_whitespace() {
            while let Some(c) = char_at(sql, index) {
                if !c.is_whitespace() {
                    break;
                }
                index += c.len_utf8();
            }
            push(TokenKind::Whitespace, start, index);
            continue;
        }

        if current == '-' && next == b'-' {
            index = scan_to_end_of_line(sql, index);
            push(TokenKind::Comment, start, index);
            continue;
        }

        if hash_comments && current == '#' {
            // MySQL's line comment. Anywhere else # belongs to a name: SQL Server's #temp.
            index = scan_to_end_of_line(sql, index);
            push(TokenKind::Comment, start, index);
            continue;
        }

        if current == '/' && next == b'*' {
            index = scan_block_comment(sql, index, nested);
            push(TokenKind::Comment, start, index);
            continue;
        }

        if current == '\'' {
            index = scan_quoted(sql, index, b'\'', honours_backslash(sql, index, options));
            push(TokenKind::Literal, start, index);
            continue;
        }

        if current == '"' || (backticks && current == '`') {
            index = scan_quoted(sql, index, current as u8, false);
            push(TokenKind::QuotedIdentifier, start, index);
            continue;
        }

        if brackets && current == '[' {
            index = scan_bracketed(sql, index);
            push(TokenKind::QuotedIdentifier, start, index);
            continue;
        }

        if dollar_quotes
            && current == '$'
            && let Some(after_body) = try_scan_dollar_quoted(sql, index)
        {
            // A $$ body is a literal: the formatter must not reflow it, and the read-only
            // check must not read the code of a function as the statement itself.
            index = after_body;
            push(TokenKind::Literal, start, index);
            continue;
        }

        // A bind parameter: ':' glued to a name. A ':' anywhere else is punctuation, so PL/SQL's
        // `x := 1` and PostgreSQL's `a::int` keep their operators whole.
        if current == ':'
            && char_at(sql, index + 1).is_some_and(|c| c.is_alphabetic() || c == '_')
            && !sql[..index].ends_with(':')
        {
            index = scan_word(sql, index + 1, hash_comments);
            push(TokenKind::Word, start, index);
            continue;
        }

        if is_word_char(current) && !(hash_comments && current == '#') {
            index = scan_word(sql, index, hash_comments);

            // U&'x' (Unicode escape string): the '&' is part of the prefix.
            if index == start + 1 && matches!(current, 'U' | 'u') && sql[index..].starts_with("&'")
            {
                index = scan_quoted(
                    sql,
                    index + 1,
                    b'\'',
                    honours_backslash(sql, index + 1, options),
                );
                push(TokenKind::Literal, start, index);
                continue;
            }

            // A one- or two-letter prefix glued to a string is part of the literal: N'x', E'x',
            // X'FF', B'1', U&'x'. Taken apart, the formatter put a space between them, and on
            // SQL Server N 'x' is a column called N with an alias.
            if byte_at(sql, index) == b'\'' && is_literal_prefix(&sql[start..index]) {
                index = scan_quoted(sql, index, b'\'', honours_backslash(sql, index, options));
                push(TokenKind::Literal, start, index);
                continue;
            }

            push(TokenKind::Word, start, index);
            continue;
        }

        let length = MULTI_CHARACTER_OPERATORS
            .iter()
            .find(|op| sql.as_bytes()[index..].starts_with(op.as_bytes()))
            .map_or_else(
                || char_at(sql, index).map_or(1, char::len_utf8),
                |op| op.len(),
            );
        index += length;
        push(TokenKind::Punctuation, start, index);
    }

    tokens
}

pub(crate) fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '@' | '#')
}

fn is_literal_prefix(word: &str) -> bool {
    matches!(
        word.to_ascii_uppercase().as_str(),
        "N" | "E" | "X" | "B" | "U&" | "_UTF8MB4" | "_UTF8"
    )
}

fn scan_word(sql: &str, mut index: usize, hash_comments: bool) -> usize {
    let first_is_digit = char_at(sql, index).is_some_and(|c| c.is_ascii_digit());
    while let Some(c) = char_at(sql, index) {
        // Where # starts a comment (MySQL) it ends the word, as the splitter reads it.
        if !(is_word_char(c) || c == '.') || (hash_comments && c == '#') {
            break;
        }
        // A number's exponent carries its sign: 1.5e-3 is one number, and taking the minus apart
        // made the formatter write 1.5e - 3, which is a subtraction.
        if (c == 'e' || c == 'E')
            && first_is_digit
            && matches!(byte_at(sql, index + 1), b'+' | b'-')
            && byte_at(sql, index + 2).is_ascii_digit()
        {
            index += 2;
            continue;
        }
        index += c.len_utf8();
    }
    index
}

fn honours_backslash(sql: &str, quote: usize, options: Option<&SplitterOptions>) -> bool {
    let Some(options) = options else {
        return false;
    };
    if options.supports_backslash_escapes {
        return true;
    }
    options.supports_escape_string_prefix
        && matches!(prev_char(sql, quote), 'E' | 'e')
        && !is_identifier_char(prev_char(sql, quote - 1))
}

fn scan_to_end_of_line(sql: &str, mut index: usize) -> usize {
    let bytes = sql.as_bytes();
    while index < bytes.len() && bytes[index] != b'\n' && bytes[index] != b'\r' {
        index += 1;
    }
    index
}

fn scan_block_comment(sql: &str, mut index: usize, nested: bool) -> usize {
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
                return index;
            }
            continue;
        }
        index += 1;
    }
    bytes.len()
}

fn scan_quoted(sql: &str, mut index: usize, quote: u8, backslash_escapes: bool) -> usize {
    let bytes = sql.as_bytes();
    index += 1;
    while index < bytes.len() {
        if backslash_escapes && bytes[index] == b'\\' && index + 1 < bytes.len() {
            // Skip the backslash and the whole character it escapes.
            index = next_index(sql, index + 1);
            continue;
        }
        if bytes[index] == quote {
            // A doubled quote is the escape every supported engine uses, so it stays inside.
            if byte_at(sql, index + 1) == quote {
                index += 2;
                continue;
            }
            return index + 1;
        }
        index += 1;
    }
    // An unterminated literal is a broken statement; the rest of the text is kept as it is so
    // formatting never deletes what the user typed.
    bytes.len()
}

fn scan_bracketed(sql: &str, mut index: usize) -> usize {
    let bytes = sql.as_bytes();
    index += 1;
    while index < bytes.len() {
        if bytes[index] == b']' {
            if byte_at(sql, index + 1) == b']' {
                index += 2;
                continue;
            }
            return index + 1;
        }
        index += 1;
    }
    bytes.len()
}

/// Reads a `$tag$` at `index`; `None` when no tag stands there. Shared with the splitter.
pub(crate) fn read_dollar_tag(sql: &str, index: usize) -> Option<&str> {
    let mut cursor = index + 1;
    // A tag cannot start with a digit: $1 is a positional parameter, not the start of a body.
    if byte_at(sql, cursor).is_ascii_digit() {
        return None;
    }
    while let Some(c) = char_at(sql, cursor) {
        if !(c.is_alphanumeric() || c == '_') {
            break;
        }
        cursor += c.len_utf8();
    }
    if byte_at(sql, cursor) != b'$' {
        return None;
    }
    Some(&sql[index..=cursor])
}

fn try_scan_dollar_quoted(sql: &str, index: usize) -> Option<usize> {
    // Not after a name character: in a$b$ the dollars belong to the name.
    if index > 0 && is_identifier_char(prev_char(sql, index)) {
        return None;
    }
    let tag = read_dollar_tag(sql, index)?;
    let body_start = index + tag.len();
    Some(
        sql[body_start..]
            .find(tag)
            .map_or(sql.len(), |p| body_start + p + tag.len()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(sql: &str, options: Option<&SplitterOptions>) -> Vec<(TokenKind, String)> {
        tokenize(sql, options)
            .into_iter()
            .map(|t| (t.kind, t.text.to_string()))
            .collect()
    }

    fn round_trip(sql: &str, options: Option<&SplitterOptions>) {
        let tokens = tokenize(sql, options);
        let joined: String = tokens.iter().map(|t| t.text).collect();
        assert_eq!(joined, sql);
        for t in &tokens {
            assert_eq!(&sql[t.start..t.start + t.text.len()], t.text);
        }
    }

    #[test]
    fn colon_operators_and_unicode_strings_stay_whole() {
        let texts = |sql: &str| -> Vec<String> {
            tokenize(sql, None)
                .into_iter()
                .filter(|t| t.kind != TokenKind::Whitespace)
                .map(|t| t.text.to_string())
                .collect()
        };
        assert_eq!(texts("x:=1"), vec!["x", ":=", "1"]);
        assert_eq!(texts("a::int"), vec!["a", "::", "int"]);
        assert_eq!(texts("where id = :id"), vec!["where", "id", "=", ":id"]);
        assert_eq!(texts("U&'x'"), vec!["U&'x'"]);
        let mysql = SplitterOptions {
            supports_hash_line_comments: true,
            ..SplitterOptions::ansi()
        };
        let kinds: Vec<TokenKind> = tokenize("a#c", Some(&mysql))
            .into_iter()
            .map(|t| t.kind)
            .collect();
        assert_eq!(kinds, vec![TokenKind::Word, TokenKind::Comment]);
    }

    #[test]
    fn round_trips_every_kind_of_input() {
        for sql in [
            "SELECT a, b FROM t WHERE x = 'it''s' -- note\n/* block */ AND [y] = \"z\";",
            "SELECT 'unterminated",
            "/* unterminated",
            "SELECT N'ünïcödé', é FROM `tbl` WHERE a->>'k' <> 1.5e-3",
            "",
            "   \t\n",
        ] {
            round_trip(sql, None);
            round_trip(sql, Some(&SplitterOptions::ansi()));
        }
    }

    #[test]
    fn reads_words_literals_and_punctuation() {
        let tokens = kinds("SELECT x.y, 'a' FROM t", None);
        assert_eq!(tokens[0], (TokenKind::Word, "SELECT".into()));
        assert_eq!(tokens[2], (TokenKind::Word, "x.y".into()));
        assert_eq!(tokens[3], (TokenKind::Punctuation, ",".into()));
        assert_eq!(tokens[5], (TokenKind::Literal, "'a'".into()));
    }

    #[test]
    fn keeps_a_literal_prefix_with_its_string() {
        let tokens = kinds("N'x' E'y' X'FF'", None);
        assert_eq!(tokens[0], (TokenKind::Literal, "N'x'".into()));
        assert_eq!(tokens[2], (TokenKind::Literal, "E'y'".into()));
        assert_eq!(tokens[4], (TokenKind::Literal, "X'FF'".into()));
    }

    #[test]
    fn keeps_an_exponent_sign_with_its_number() {
        let tokens = kinds("1.5e-3 - a", None);
        assert_eq!(tokens[0], (TokenKind::Word, "1.5e-3".into()));
        let tokens = kinds("e-3", None);
        assert_eq!(tokens[0], (TokenKind::Word, "e".into()));
    }

    #[test]
    fn reads_multi_character_operators() {
        let tokens = kinds("a->>b <> c", None);
        assert_eq!(tokens[1], (TokenKind::Punctuation, "->>".into()));
        assert_eq!(tokens[4], (TokenKind::Punctuation, "<>".into()));
    }

    #[test]
    fn honours_dialect_quotes_and_comments() {
        let mysql = SplitterOptions {
            supports_backtick_identifiers: true,
            supports_hash_line_comments: true,
            supports_backslash_escapes: true,
            ..SplitterOptions::default()
        };
        let tokens = kinds("`a` # c\n'x\\'y'", Some(&mysql));
        assert_eq!(tokens[0], (TokenKind::QuotedIdentifier, "`a`".into()));
        assert_eq!(tokens[2], (TokenKind::Comment, "# c".into()));
        assert_eq!(tokens[4], (TokenKind::Literal, "'x\\'y'".into()));

        // Without hash comments, # belongs to a name (SQL Server #temp).
        let tokens = kinds("#temp", Some(&SplitterOptions::ansi()));
        assert_eq!(tokens[0], (TokenKind::Word, "#temp".into()));

        // Brackets are a quote only where the dialect says so.
        let tokens = kinds("[a]", Some(&SplitterOptions::ansi()));
        assert_eq!(tokens[0], (TokenKind::Punctuation, "[".into()));
        let tokens = kinds("[a]]b]", None);
        assert_eq!(tokens[0], (TokenKind::QuotedIdentifier, "[a]]b]".into()));
    }

    #[test]
    fn reads_a_dollar_quoted_body_as_one_literal() {
        let pg = SplitterOptions {
            supports_dollar_quoting: true,
            ..SplitterOptions::default()
        };
        let tokens = kinds(
            "AS $fn$ BEGIN; DELETE FROM t; END $fn$ LANGUAGE x",
            Some(&pg),
        );
        assert_eq!(
            tokens[2],
            (
                TokenKind::Literal,
                "$fn$ BEGIN; DELETE FROM t; END $fn$".into()
            )
        );
        let tokens = kinds("$1", Some(&pg));
        assert_eq!(tokens[0], (TokenKind::Word, "$1".into()));
    }

    #[test]
    fn honours_the_escape_string_prefix_only_where_it_stands_alone() {
        let pg = SplitterOptions {
            supports_escape_string_prefix: true,
            ..SplitterOptions::default()
        };
        let tokens = kinds("E'a\\'b' c", Some(&pg));
        assert_eq!(tokens[0], (TokenKind::Literal, "E'a\\'b'".into()));
        let tokens = kinds("'a\\' c", Some(&pg));
        assert_eq!(tokens[0], (TokenKind::Literal, "'a\\'".into()));
    }

    #[test]
    fn nests_block_comments_where_the_dialect_does() {
        let pg = SplitterOptions {
            supports_nested_block_comments: true,
            ..SplitterOptions::default()
        };
        let tokens = kinds("/* a /* b */ c */x", Some(&pg));
        assert_eq!(tokens[0], (TokenKind::Comment, "/* a /* b */ c */".into()));
        let tokens = kinds("/* a /* b */ c */x", None);
        assert_eq!(tokens[0], (TokenKind::Comment, "/* a /* b */".into()));
    }
}
