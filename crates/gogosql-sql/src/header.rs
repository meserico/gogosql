//! The one reader of a statement's opening words: `CREATE [OR REPLACE] … VIEW name …`,
//! `CREATE PROCEDURE name`, and the like.
//!
//! **Iterator** (GoF): walks the significant tokens the session dialect's lexer produces, so a
//! comment or string holding a header is never read as one, whatever the engine's comment and
//! escape rules are (MySQL `#` comments and `\'` escapes included). The view reader, the routine
//! and trigger header readers and the routine-opening rewrite all go through it.

use crate::tokenizer::{Token, TokenKind, Tokens};
use gogosql_abstractions::SplitterOptions;

pub(crate) struct HeaderScanner<'a> {
    text: &'a str,
    /// The significant tokens read so far; the rest are lexed only when a reader gets to them,
    /// so the header of a long body costs its first few words.
    tokens: Vec<Token<'a>>,
    source: Tokens<'a>,
    at: usize,
}

impl<'a> HeaderScanner<'a> {
    pub fn new(text: &'a str, options: Option<&SplitterOptions>) -> Self {
        Self {
            text,
            tokens: Vec::new(),
            source: Tokens::new(text, options),
            at: 0,
        }
    }

    /// The significant token at `k`, lexing up to it.
    fn get(&mut self, k: usize) -> Option<&Token<'a>> {
        while self.tokens.len() <= k {
            let token = self.source.by_ref().find(Token::is_significant)?;
            self.tokens.push(token);
        }
        self.tokens.get(k)
    }

    pub fn peek(&mut self) -> Option<&Token<'a>> {
        self.get(self.at)
    }

    pub fn offset(&mut self) -> usize {
        let len = self.text.len();
        self.peek().map_or(len, |t| t.start)
    }

    pub fn end_of_taken(&self) -> usize {
        self.at
            .checked_sub(1)
            .and_then(|k| self.tokens.get(k))
            .map_or(0, |t| t.start + t.text.len())
    }

    pub fn advance(&mut self) -> Option<Token<'a>> {
        let token = self.get(self.at).cloned();
        if token.is_some() {
            self.at += 1;
        }
        token
    }

    pub fn is_word(&mut self, word: &str) -> bool {
        self.peek()
            .is_some_and(|t| t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case(word))
    }

    pub fn is_any_word(&mut self, words: &[&str]) -> bool {
        words.iter().any(|w| self.is_word(w))
    }

    pub fn is_punct(&mut self, punct: &str) -> bool {
        self.peek()
            .is_some_and(|t| t.kind == TokenKind::Punctuation && t.text == punct)
    }

    pub fn take_word(&mut self, word: &str) -> bool {
        let found = self.is_word(word);
        if found {
            self.at += 1;
        }
        found
    }

    /// Takes `words` in sequence, or nothing.
    pub fn take_words(&mut self, words: &[&str]) -> bool {
        let start = self.at;
        if words.iter().all(|w| self.take_word(w)) {
            return true;
        }
        self.at = start;
        false
    }

    pub fn take_punct(&mut self, punct: &str) -> bool {
        let found = self.is_punct(punct);
        if found {
            self.at += 1;
        }
        found
    }

    /// A dotted name, every part as written (quotes kept): `a.b`, `"a" . "b"`, `[a].[b]`,
    /// `db..t` (an empty part). `None` when no name stands here.
    pub fn take_name(&mut self) -> Option<Vec<&'a str>> {
        let start = self.at;
        let mut parts = Vec::new();
        while let Some(token) = self.peek().cloned() {
            let open = match token.kind {
                TokenKind::QuotedIdentifier => {
                    parts.push(token.text);
                    self.at += 1;
                    false
                }
                // The tokenizer keeps dots inside a word (`sales.v`, `dbo.`): split it here.
                TokenKind::Word => {
                    parts.extend(token.text.split('.'));
                    self.at += 1;
                    token.text.ends_with('.')
                }
                _ => break,
            };
            if open {
                // `dbo.` already ended in a dot; its empty last piece is where the next part goes.
                parts.pop();
                if matches!(
                    self.peek().map(|t| t.kind),
                    Some(TokenKind::Word | TokenKind::QuotedIdentifier)
                ) {
                    continue;
                }
                parts.push("");
                break;
            }
            if !self.take_punct(".") {
                break;
            }
            if !matches!(
                self.peek().map(|t| t.kind),
                Some(TokenKind::Word | TokenKind::QuotedIdentifier)
            ) {
                parts.push("");
                break;
            }
        }
        if parts.is_empty() || parts.last().is_some_and(|p| p.is_empty()) {
            self.at = start;
            return None;
        }
        Some(parts)
    }

    /// A bracketed run starting at `(`, brackets included, as its byte range.
    pub fn take_bracketed(&mut self) -> Option<(usize, usize)> {
        if !self.is_punct("(") {
            return None;
        }
        let start = self.at;
        let mut depth = 0usize;
        while let Some(token) = self.advance() {
            if token.kind != TokenKind::Punctuation {
                continue;
            }
            match token.text {
                "(" => depth += 1,
                ")" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((self.tokens[start].start, self.end_of_taken()));
                    }
                }
                _ => {}
            }
        }
        self.at = start;
        None
    }
}

/// `(schema, name)` from a dotted name's parts: a third part (a database, as SQL Server allows)
/// keeps the last two.
pub(crate) fn schema_and_name<'a>(parts: &[&'a str]) -> (Option<&'a str>, &'a str) {
    match parts {
        [] => (None, ""),
        [name] => (None, name),
        [.., schema, name] => (Some(schema).filter(|s| !s.is_empty()).copied(), name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(text: &str) -> Option<Vec<&str>> {
        HeaderScanner::new(text, None).take_name()
    }

    /// Audit cycle 32: the scanner lexes only as far as it reads.
    #[test]
    fn reads_only_the_words_it_needs() {
        let body = format!("CREATE PROCEDURE p AS {}", "SELECT 1; ".repeat(10_000));
        let mut s = HeaderScanner::new(&body, None);
        assert!(s.take_words(&["CREATE", "PROCEDURE"]));
        assert_eq!(s.take_name(), Some(vec!["p"]));
        assert!(s.tokens.len() <= 4);
    }

    #[test]
    fn dotted_names_are_read_in_every_spelling() {
        assert_eq!(name("sales.v AS"), Some(vec!["sales", "v"]));
        assert_eq!(name("\"s\" . \"p\"("), Some(vec!["\"s\"", "\"p\""]));
        assert_eq!(name("[dbo].[my view]"), Some(vec!["[dbo]", "[my view]"]));
        assert_eq!(name("dbo.[x]"), Some(vec!["dbo", "[x]"]));
        assert_eq!(name("db..t"), Some(vec!["db", "", "t"]));
        assert_eq!(name("("), None);
        assert_eq!(name("a."), None);
    }

    #[test]
    fn brackets_are_taken_whole() {
        let mut s = HeaderScanner::new("(a, (b)) AS", None);
        assert_eq!(s.take_bracketed(), Some((0, 8)));
        assert!(s.is_word("AS"));
    }
}
