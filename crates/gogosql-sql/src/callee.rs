//! Reads a (possibly schema-qualified, possibly quoted) name out of significant tokens: the one
//! place that decides which routine a call or an `EXEC` names, shared by the MCP guard and the
//! read-only classifier so the two cannot drift apart.
//!
//! `pg_catalog.pg_read_file`, `pg_catalog."pg_read_file"`, `"pg_read_file"`, `` `load_file` ``,
//! `[master]..[xp_cmdshell]` all read as upper-case unquoted parts; [`parts_at`] keeps the case
//! and the quoting for the checks that depend on them (built-in names, Oracle's dictionary).

use crate::lex::unquote_identifier;
use crate::tokenizer::{Token, TokenKind};

fn is_dot(t: &Token<'_>) -> bool {
    t.kind == TokenKind::Punctuation && !t.text.is_empty() && t.text.bytes().all(|b| b == b'.')
}

fn is_part(t: &Token<'_>) -> bool {
    matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
}

/// The index of the first token of the dotted name that ends at `end`.
pub(crate) fn name_start(tokens: &[Token<'_>], end: usize) -> usize {
    let mut k = end.min(tokens.len().saturating_sub(1));
    while k > 0 {
        let cur = &tokens[k];
        let prev = &tokens[k - 1];
        let linked = is_dot(prev)
            || is_dot(cur)
            || (prev.kind == TokenKind::Word && prev.text.ends_with('.'))
            || (cur.kind == TokenKind::Word && cur.text.starts_with('.'));
        if !linked || !(is_part(prev) || is_dot(prev)) {
            break;
        }
        k -= 1;
    }
    if tokens.get(k).is_some_and(is_dot) {
        k += 1;
    }
    k
}

/// One part of a dotted name: its text without quotes, in the case it was written, and whether
/// it was quoted (a quoted part keeps its case on the server; an unquoted one is folded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Part {
    pub text: String,
    pub quoted: bool,
}

/// The parts of the dotted name starting at `start`, as written, and the index right after it.
/// Empty parts (`master..proc`) are skipped; no name gives no parts.
pub(crate) fn parts_at(tokens: &[Token<'_>], start: usize) -> (Vec<Part>, usize) {
    let mut parts = Vec::new();
    let mut k = start;
    while let Some(t) = tokens.get(k) {
        match t.kind {
            TokenKind::Word => {
                parts.extend(t.text.split('.').filter(|p| !p.is_empty()).map(|p| Part {
                    text: p.to_string(),
                    quoted: false,
                }));
                k += 1;
                if t.text.ends_with('.') {
                    continue;
                }
            }
            TokenKind::QuotedIdentifier => {
                parts.push(Part {
                    text: unquote_identifier(t.text).into_owned(),
                    quoted: true,
                });
                k += 1;
            }
            _ => break,
        }
        match tokens.get(k) {
            Some(n) if is_dot(n) => {
                while tokens.get(k).is_some_and(is_dot) {
                    k += 1;
                }
            }
            Some(n) if n.kind == TokenKind::Word && n.text.starts_with('.') => {}
            _ => break,
        }
    }
    (parts, k)
}

/// The upper-case unquoted parts of the dotted name starting at `start`, and the index right
/// after it. Empty parts (`master..proc`) are skipped; no name gives no parts.
pub(crate) fn name_at(tokens: &[Token<'_>], start: usize) -> (Vec<String>, usize) {
    let (parts, k) = parts_at(tokens, start);
    (
        parts
            .into_iter()
            .map(|p| p.text.to_ascii_uppercase())
            .collect(),
        k,
    )
}

/// The name an Oracle data dictionary stores for the dotted name starting at `start`: unquoted
/// parts in upper case, quoted parts exactly as written (`"evil"` is the routine `evil`, not
/// `EVIL`).
pub(crate) fn dictionary_name(tokens: &[Token<'_>], start: usize) -> String {
    parts_at(tokens, start)
        .0
        .iter()
        .map(|p| {
            if p.quoted {
                p.text.clone()
            } else {
                p.text.to_ascii_uppercase()
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// A routine call: the name token at `i` is followed by `(`.
pub(crate) struct Call {
    /// Upper-case unquoted parts, schema first.
    pub parts: Vec<String>,
    /// The same parts as written, with their quoting.
    pub written: Vec<Part>,
    /// The first token of the name.
    pub start: usize,
}

impl Call {
    /// The routine's own name (the last part).
    pub fn bare(&self) -> &str {
        self.parts.last().map_or("", String::as_str)
    }
    /// The parts joined with dots.
    pub fn full(&self) -> String {
        self.parts.join(".")
    }
}

/// The call whose name ends at token `i`, when `i` is a word or quoted identifier followed by
/// an opening bracket.
pub(crate) fn call_at(tokens: &[Token<'_>], i: usize) -> Option<Call> {
    let t = tokens.get(i)?;
    if !is_part(t)
        || !tokens
            .get(i + 1)
            .is_some_and(|n| n.kind == TokenKind::Punctuation && n.text == "(")
    {
        return None;
    }
    let start = name_start(tokens, i);
    let (written, _) = parts_at(tokens, start);
    let parts: Vec<String> = written
        .iter()
        .map(|p| p.text.to_ascii_uppercase())
        .collect();
    (!parts.is_empty()).then_some(Call {
        parts,
        written,
        start,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenizer::tokenize;
    use gogosql_abstractions::SplitterOptions;

    fn call(sql: &str) -> Vec<String> {
        let mut o = SplitterOptions::ansi();
        o.supports_backtick_identifiers = true;
        o.supports_bracket_identifiers = true;
        let tokens: Vec<_> = tokenize(sql, Some(&o))
            .into_iter()
            .filter(Token::is_significant)
            .collect();
        let i = tokens.iter().position(|t| t.text == "(").unwrap() - 1;
        call_at(&tokens, i).map(|c| c.parts).unwrap_or_default()
    }

    #[test]
    fn reads_quoted_and_qualified_names() {
        assert_eq!(call("pg_read_file(1)"), ["PG_READ_FILE"]);
        assert_eq!(call("\"pg_read_file\"(1)"), ["PG_READ_FILE"]);
        assert_eq!(call("`load_file`(1)"), ["LOAD_FILE"]);
        assert_eq!(
            call("pg_catalog.pg_read_file(1)"),
            ["PG_CATALOG", "PG_READ_FILE"]
        );
        assert_eq!(
            call("pg_catalog.\"pg_read_file\"(1)"),
            ["PG_CATALOG", "PG_READ_FILE"]
        );
        assert_eq!(call("\"a\".\"b\"(1)"), ["A", "B"]);
        assert_eq!(
            call("[master]..[xp_cmdshell](1)"),
            ["MASTER", "XP_CMDSHELL"]
        );
    }
}
