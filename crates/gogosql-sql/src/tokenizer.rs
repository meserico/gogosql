//! Tokenizer.
//!
//! Splits SQL into words, literals, quoted identifiers, comments, whitespace and punctuation with
//! the same lexical rules as the statement splitter. Concatenating every token's text reproduces
//! the input exactly, which is what lets the formatter and the highlighter work on tokens without
//! ever losing a character the user typed.

use crate::lex::{byte_at, char_at};
use crate::lexer::{LexRules, LexState, scan_enclosed};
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
    tokenize_checked(sql, options).0
}

/// [`tokenize`], and whether every comment, string and quote was closed and nothing was met that
/// servers read in more than one way (see [`crate::lexer`]). A fail-closed reader (the MCP guard,
/// the read-only check) refuses text that is not complete, since the server may read it
/// differently.
pub fn tokenize_checked<'a>(
    sql: &'a str,
    options: Option<&SplitterOptions>,
) -> (Vec<Token<'a>>, bool) {
    let mut tokens = Tokens::new(sql, options);
    let list: Vec<Token<'a>> = tokens.by_ref().collect();
    // `UESCAPE` picks another escape character for `U&` text: refused rather than modelled.
    let complete = tokens.state.is_complete()
        && !crate::lexer::has_ambiguous_characters(sql)
        && !list
            .iter()
            .any(|t| t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case("UESCAPE"));
    (list, complete)
}

/// **Iterator** (GoF): the tokens of `sql`, one at a time, so a reader that needs only the
/// first few (the leading keyword of a multi-megabyte INSERT) stops there without lexing or
/// storing the rest.
pub struct Tokens<'a> {
    sql: &'a str,
    rules: LexRules,
    state: LexState,
    hash_comments: bool,
    index: usize,
}

impl<'a> Tokens<'a> {
    pub fn new(sql: &'a str, options: Option<&SplitterOptions>) -> Self {
        let rules = LexRules::of(options);
        let hash_comments = rules.hash_comments;
        Self {
            sql,
            rules,
            state: LexState::default(),
            hash_comments,
            index: 0,
        }
    }

    fn emit(&self, kind: TokenKind, start: usize) -> Token<'a> {
        Token {
            kind,
            text: &self.sql[start..self.index],
            start,
        }
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        if self.index >= self.sql.len() {
            return None;
        }
        let start = self.index;
        let current = char_at(self.sql, self.index).unwrap_or('\0');

        if current.is_whitespace() {
            while let Some(c) = char_at(self.sql, self.index) {
                if !c.is_whitespace() {
                    break;
                }
                self.index += c.len_utf8();
            }
            return Some(self.emit(TokenKind::Whitespace, start));
        }

        if let Some((kind, end)) = scan_enclosed(self.sql, self.index, &self.rules, &mut self.state)
        {
            // A $$ body is a literal: the formatter must not reflow it, and the read-only
            // check must not read the code of a function as the statement itself.
            self.index = end;
            return Some(self.emit(kind, start));
        }

        // A bind parameter: ':' glued to a name. A ':' anywhere else is punctuation, so PL/SQL's
        // `x := 1` and PostgreSQL's `a::int` keep their operators whole.
        if current == ':'
            && char_at(self.sql, self.index + 1).is_some_and(|c| c.is_alphabetic() || c == '_')
            && !self.sql[..self.index].ends_with(':')
        {
            self.index = scan_word(self.sql, self.index + 1, self.hash_comments);
            return Some(self.emit(TokenKind::Word, start));
        }

        if is_word_char(current) && !(self.hash_comments && current == '#') {
            self.index = scan_word(self.sql, self.index, self.hash_comments);

            // A one- or two-letter prefix glued to a string is part of the literal: N'x', E'x',
            // X'FF', B'1', U&'x', Oracle's q'[x]'. Taken apart, the formatter put a space between
            // them, and on SQL Server N 'x' is a column called N with an alias.
            let quote = if self.index == start + 1
                && matches!(current, 'U' | 'u')
                && (self.sql[self.index..].starts_with("&'")
                    || self.sql[self.index..].starts_with("&\""))
            {
                Some(self.index + 1)
            } else if byte_at(self.sql, self.index) == b'\''
                && is_literal_prefix(&self.sql[start..self.index], self.rules.q_quotes)
            {
                Some(self.index)
            } else {
                None
            };
            if let Some(quote) = quote
                && let Some((kind, end)) =
                    scan_enclosed(self.sql, quote, &self.rules, &mut self.state)
            {
                self.index = end;
                return Some(self.emit(kind, start));
            }

            return Some(self.emit(TokenKind::Word, start));
        }

        let length = MULTI_CHARACTER_OPERATORS
            .iter()
            .find(|op| self.sql.as_bytes()[self.index..].starts_with(op.as_bytes()))
            .map_or_else(
                || char_at(self.sql, self.index).map_or(1, char::len_utf8),
                |op| op.len(),
            );
        self.index += length;
        Some(self.emit(TokenKind::Punctuation, start))
    }
}

/// The tokens a fail-closed check reads: [`tokenize`]'s significant tokens, with a number glued
/// to the word after it read as two tokens. SQL Server and PostgreSQL end a number where its
/// digits end (`SELECT 1DELETE FROM t` is `SELECT 1` and a DELETE; `0xFFDROP` is `0xFFD` and
/// `ROP`; `$DELETE` is the money literal `$` and DELETE), while the tokenizer keeps such a run as
/// one word for the editor (MySQL names may start with a digit). Reading two words where a
/// server reads one only adds keywords, so the split is safe on every engine.
pub(crate) fn significant_for_checks<'a>(
    sql: &'a str,
    options: Option<&SplitterOptions>,
) -> Vec<Token<'a>> {
    let mut out = Vec::new();
    for t in tokenize(sql, options) {
        if !t.is_significant() {
            continue;
        }
        let mut rest = t;
        while rest.kind == TokenKind::Word {
            let cut = number_end(rest.text);
            if cut == 0 || cut >= rest.text.len() {
                break;
            }
            out.push(Token {
                kind: TokenKind::Word,
                text: &rest.text[..cut],
                start: rest.start,
            });
            rest = Token {
                kind: TokenKind::Word,
                text: &rest.text[cut..],
                start: rest.start + cut,
            };
        }
        out.push(rest);
    }
    out
}

/// Where the number (or money sign) at the start of a word ends: `0` when the word does not
/// start with one. Digits with an optional fraction and exponent, `0x` and hex digits, or `$`.
fn number_end(word: &str) -> usize {
    let b = word.as_bytes();
    let digits = |mut k: usize| {
        while b.get(k).is_some_and(u8::is_ascii_digit) {
            k += 1;
        }
        k
    };
    match b.first() {
        // `$1` (a parameter, or money) and `$1.50` stay whole; what follows them splits off.
        Some(b'$') => 1 + number_end(&word[1..]),
        Some(b'0') if matches!(b.get(1), Some(b'x' | b'X')) => {
            let mut k = 2;
            while b.get(k).is_some_and(u8::is_ascii_hexdigit) {
                k += 1;
            }
            k
        }
        Some(c) if c.is_ascii_digit() => {
            let mut k = digits(0);
            if b.get(k) == Some(&b'.') {
                k = digits(k + 1);
            }
            if matches!(b.get(k), Some(b'e' | b'E')) {
                let mut e = k + 1;
                if matches!(b.get(e), Some(b'+' | b'-')) {
                    e += 1;
                }
                if b.get(e).is_some_and(u8::is_ascii_digit) {
                    k = digits(e);
                }
            }
            k
        }
        _ => 0,
    }
}

pub(crate) fn is_word_char(c: char) -> bool {
    crate::lex::is_identifier_char(c) || matches!(c, '@' | '#')
}

fn is_literal_prefix(word: &str, q_quotes: bool) -> bool {
    match word.to_ascii_uppercase().as_str() {
        "N" | "E" | "X" | "B" | "_UTF8MB4" | "_UTF8" => true,
        "Q" | "NQ" => q_quotes,
        _ => false,
    }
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
    fn checks_read_a_number_glued_to_a_word_apart() {
        fn texts(sql: &str) -> Vec<&str> {
            significant_for_checks(sql, None)
                .into_iter()
                .map(|t| t.text)
                .collect()
        }
        assert_eq!(texts("SELECT 1DELETE"), ["SELECT", "1", "DELETE"]);
        assert_eq!(texts("1.DELETE"), ["1.", "DELETE"]);
        assert_eq!(texts("1e1DROP"), ["1e1", "DROP"]);
        assert_eq!(texts("1.5e-3 x"), ["1.5e-3", "x"]);
        assert_eq!(texts("0xFFDROP"), ["0xFFD", "ROP"]);
        assert_eq!(texts("$DELETE $1 $1x"), ["$", "DELETE", "$1", "$1", "x"]);
        assert_eq!(texts("abc1 a1b"), ["abc1", "a1b"]);
        for t in significant_for_checks("SELECT 12abc", None) {
            assert_eq!(&"SELECT 12abc"[t.start..t.start + t.text.len()], t.text);
        }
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

    #[test]
    fn reads_mysql_and_oracle_literals_whole() {
        let mysql = SplitterOptions {
            dash_comment_needs_space: true,
            supports_executable_comments: true,
            double_quote_is_string: true,
            supports_backslash_escapes: true,
            ..SplitterOptions::ansi()
        };
        let (tokens, complete) =
            tokenize_checked("SELECT 1 /*!50100 DROP */ \"a\\\"b\"", Some(&mysql));
        // A versioned body is code on some servers only.
        assert!(!complete);
        let seen: Vec<_> = tokens
            .iter()
            .filter(|t| t.is_significant())
            .map(|t| (t.kind, t.text))
            .collect();
        assert_eq!(
            seen,
            vec![
                (TokenKind::Word, "SELECT"),
                (TokenKind::Word, "1"),
                (TokenKind::Word, "DROP"),
                (TokenKind::Literal, "\"a\\\"b\""),
            ]
        );
        let oracle = SplitterOptions {
            supports_q_quotes: true,
            ..SplitterOptions::ansi()
        };
        let tokens = kinds("x := q'[a'b]' || nq'{c}'", Some(&oracle));
        assert_eq!(tokens[4], (TokenKind::Literal, "q'[a'b]'".into()));
        assert_eq!(tokens[8], (TokenKind::Literal, "nq'{c}'".into()));
        assert!(!tokenize_checked("SELECT 'a", None).1);
    }
}
