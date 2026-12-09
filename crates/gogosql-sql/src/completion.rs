//! Completion scope (the session-backed provider lives in gogosql-data).
//!
//! Reads, from the text alone, what is being typed at the caret and which tables the statement
//! around it reads, so completion can offer the columns of `o` after `o.` without asking the
//! engine to parse a statement that is, by definition, still unfinished.

use crate::lex::prev_char;
use crate::lex::unquote_identifier as unquote;
use crate::tokenizer::{Token, TokenKind, tokenize};
use gogosql_abstractions::SplitterOptions;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompletionItemKind {
    Keyword,
    Table,
    Column,
    Alias,
    Schema,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub text: String,
    pub kind: CompletionItemKind,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionContext {
    pub prefix: String,
    pub qualifier: Option<String>,
    /// Byte offset where the replaced text starts.
    pub replace_from: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionSource {
    pub name: String,
    pub schema_name: Option<String>,
    pub alias: String,
}

const SOURCE_INTRODUCERS: &[&str] = &["FROM", "JOIN", "UPDATE", "INTO", "TABLE"];

const STOP_WORDS: &[&str] = &[
    "WHERE",
    "GROUP",
    "ORDER",
    "HAVING",
    "LIMIT",
    "SET",
    "VALUES",
    "ON",
    "SELECT",
    "UNION",
    "EXCEPT",
    "INTERSECT",
    "RETURNING",
    "USING",
    "WHEN",
    "AND",
    "OR",
    "OFFSET",
    "FETCH",
    "WINDOW",
    "LEFT",
    "RIGHT",
    "INNER",
    "FULL",
    "CROSS",
    "OUTER",
    "JOIN",
];

/// Clamps a caret into the text and back onto a character boundary.
fn clamp_caret(text: &str, caret: usize) -> usize {
    let mut caret = caret.min(text.len());
    while !text.is_char_boundary(caret) {
        caret -= 1;
    }
    caret
}

/// What is being typed at `caret` (byte offset).
pub fn describe(text: &str, caret: usize) -> CompletionContext {
    let caret = clamp_caret(text, caret);

    let mut start = caret;
    while start > 0 && is_name_char(prev_char(text, start)) {
        start -= prev_char(text, start).len_utf8();
    }
    let prefix = text[start..caret].to_string();
    let mut qualifier = None;

    if start > 0 && text.as_bytes()[start - 1] == b'.' {
        let qualifier_end = start - 1;
        let before = if qualifier_end > 0 {
            text.as_bytes()[qualifier_end - 1]
        } else {
            0
        };
        if matches!(before, b'"' | b']' | b'`') {
            // A quoted qualifier — "o". or [o]. — is read back to its opening quote.
            let open = if before == b']' { '[' } else { before as char };
            // A doubled quote inside ("a""b") is part of the name, not its opening.
            let mut search_end = qualifier_end - 1;
            let opening = loop {
                let Some(k) = text[..search_end].rfind(open) else {
                    break None;
                };
                if open != '[' && k > 0 && text[..k].ends_with(open) {
                    search_end = k - 1;
                    continue;
                }
                break Some(k);
            };
            if let Some(open_index) = opening {
                qualifier = Some(unquote(&text[open_index..qualifier_end]).into_owned());
            }
        } else {
            let mut qualifier_start = qualifier_end;
            while qualifier_start > 0 && is_name_char(prev_char(text, qualifier_start)) {
                qualifier_start -= prev_char(text, qualifier_start).len_utf8();
            }
            qualifier = Some(text[qualifier_start..qualifier_end].to_string());
        }
    }

    CompletionContext {
        prefix,
        qualifier,
        replace_from: start,
    }
}

/// The tables the statement around `caret` reads, with their aliases. `options` are the
/// session dialect's lexical rules (MySQL `#` comments, backslash escapes): a `;` inside a
/// comment or string under those rules does not end the statement.
pub fn read_sources(
    text: &str,
    caret: usize,
    options: Option<&SplitterOptions>,
) -> Vec<CompletionSource> {
    let statement = statement_around(text, clamp_caret(text, caret), options);
    let words: Vec<Token<'_>> = tokenize(statement, options)
        .into_iter()
        .filter(|t| match t.kind {
            TokenKind::Word | TokenKind::QuotedIdentifier => true,
            TokenKind::Punctuation => matches!(t.text, "," | "(" | ")" | "."),
            _ => false,
        })
        .collect();

    let mut sources = Vec::new();
    let mut index = 0;
    while index < words.len() {
        if words[index].kind != TokenKind::Word
            || !SOURCE_INTRODUCERS
                .iter()
                .any(|w| w.eq_ignore_ascii_case(words[index].text))
        {
            index += 1;
            continue;
        }
        index += 1;

        // A comma-separated list after FROM is several sources, so the reader keeps going until
        // it meets a word that can only belong to the next clause.
        while index < words.len() {
            let Some(source) = read(&words, &mut index) else {
                break;
            };
            sources.push(source);
            if index < words.len() && words[index].text == "," {
                index += 1;
                continue;
            }
            break;
        }
        // The word that stopped the list may itself introduce a source (JOIN), so it is looked
        // at again rather than skipped.
    }
    sources
}

fn read(words: &[Token<'_>], index: &mut usize) -> Option<CompletionSource> {
    let first = words.get(*index)?;
    if first.kind == TokenKind::Punctuation {
        return None;
    }
    let mut name = unquote(first.text).to_string();
    let mut name_is_word = first.kind == TokenKind::Word;
    if is_stop_word(&name) {
        return None;
    }
    *index += 1;

    let mut schema = None;

    // A quoted qualified name — "public"."orders", [dbo].[t] — arrives as name, dot, name; read
    // as two sources it gave the table as an alias and lost the real one.
    while *index + 1 < words.len()
        && words[*index].text == "."
        && matches!(
            words[*index + 1].kind,
            TokenKind::Word | TokenKind::QuotedIdentifier
        )
    {
        name_is_word = words[*index + 1].kind == TokenKind::Word;
        schema = Some(std::mem::replace(
            &mut name,
            unquote(words[*index + 1].text).to_string(),
        ));
        *index += 2;
    }

    // A dotted name arrives as one token, because a name may legally contain the dot. A quoted
    // name holding a dot ("a.b") is one name.
    if name_is_word && name.contains('.') {
        let parts: Vec<&str> = name.split('.').collect();
        schema = Some(parts[parts.len() - 2].to_string());
        name = parts[parts.len() - 1].to_string();
    }

    let mut alias = name.clone();
    if words
        .get(*index)
        .is_some_and(|t| t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case("AS"))
    {
        *index += 1;
    }
    if let Some(t) = words.get(*index)
        && matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
        && !is_stop_word(&unquote(t.text))
    {
        alias = unquote(t.text).to_string();
        *index += 1;
    }

    Some(CompletionSource {
        name,
        schema_name: schema,
        alias,
    })
}

fn is_stop_word(word: &str) -> bool {
    STOP_WORDS.iter().any(|w| w.eq_ignore_ascii_case(word))
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '#')
}

/// The statement the caret is in. Only a semicolon outside strings, quoted names and comments
/// ends one.
fn statement_around<'a>(text: &'a str, caret: usize, options: Option<&SplitterOptions>) -> &'a str {
    let semicolons = semicolons(text, options);
    // The first semicolon at or after the caret ends the statement; the one before starts it.
    let after = semicolons.partition_point(|&at| at < caret);
    let start = after.checked_sub(1).map_or(0, |k| semicolons[k] + 1);
    let end = semicolons.get(after).copied().unwrap_or(text.len());
    &text[start.min(end)..end]
}

/// The offsets of the statement-ending semicolons of `text`, cached for the last buffer seen:
/// completion asks on every keystroke, and re-tokenizing a multi-megabyte script each time
/// costs far more than hashing it to recognise it.
/// The last buffer's hash and length, and its semicolons.
type SemicolonCache = Option<(u64, usize, std::rc::Rc<[usize]>)>;

fn semicolons(text: &str, options: Option<&SplitterOptions>) -> std::rc::Rc<[usize]> {
    use std::hash::{Hash, Hasher};
    thread_local! {
        static LAST: std::cell::RefCell<SemicolonCache> =
            const { std::cell::RefCell::new(None) };
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    // The lexical rules decide which semicolons count, so they are part of the key.
    options.hash(&mut hasher);
    let key = hasher.finish();
    LAST.with(|last| {
        if let Some((k, len, found)) = &*last.borrow()
            && *k == key
            && *len == text.len()
        {
            return found.clone();
        }
        let found: std::rc::Rc<[usize]> = tokenize(text, options)
            .into_iter()
            .filter(|t| t.kind == TokenKind::Punctuation && t.text == ";")
            .map(|t| t.start)
            .collect();
        *last.borrow_mut() = Some((key, text.len(), found.clone()));
        found
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit cycle 32: quoted names are read whole, doubled quotes included.
    #[test]
    fn quoted_qualifiers_and_dotted_quoted_names() {
        let text = "SELECT \"a\"\"b\".";
        assert_eq!(
            describe(text, text.len()).qualifier.as_deref(),
            Some("a\"b")
        );
        let text = "SELECT [x.y].";
        assert_eq!(describe(text, text.len()).qualifier.as_deref(), Some("x.y"));
        let sources = read_sources("SELECT * FROM \"a.b\" t", 0, None);
        assert_eq!(sources[0].name, "a.b");
        assert_eq!(sources[0].schema_name, None);
        let sources = read_sources("SELECT * FROM s.t", 0, None);
        assert_eq!(sources[0].schema_name.as_deref(), Some("s"));
    }

    #[test]
    fn a_semicolon_in_a_string_does_not_end_the_statement() {
        let text = "SELECT ';' AS x FROM peo";
        assert_eq!(statement_around(text, text.len(), None), text);
    }

    #[test]
    fn what_is_already_typed_is_what_gets_replaced() {
        let context = describe("SELECT * FROM peo", 17);
        assert_eq!(context.prefix, "peo");
        assert_eq!(context.replace_from, 14);
        assert_eq!(context.qualifier, None);
    }

    #[test]
    fn a_qualifier_is_read_before_the_dot() {
        let context = describe("SELECT p.na FROM people p", 11);
        assert_eq!(context.prefix, "na");
        assert_eq!(context.qualifier.as_deref(), Some("p"));
        assert_eq!(context.replace_from, 9);

        let context = describe("SELECT \"o\".", 11);
        assert_eq!(context.prefix, "");
        assert_eq!(context.qualifier.as_deref(), Some("o"));

        let context = describe("SELECT [my t].x", 15);
        assert_eq!(context.qualifier.as_deref(), Some("my t"));
        assert_eq!(context.prefix, "x");
    }

    #[test]
    fn a_caret_past_the_end_or_inside_a_character_is_clamped() {
        let context = describe("SELECT é", 100);
        assert_eq!(context.prefix, "é");
        let context = describe("SELECT é", 8);
        assert_eq!(context.prefix, "");
    }

    #[test]
    fn the_scope_reader_ignores_words_that_only_look_like_sources() {
        let sources = read_sources("SELECT * FROM people WHERE city = 'x'", 37, None);
        assert_eq!(
            sources,
            [CompletionSource {
                name: "people".into(),
                schema_name: None,
                alias: "people".into()
            }]
        );
    }

    #[test]
    fn a_schema_qualified_source_keeps_both_parts() {
        let sources = read_sources("SELECT * FROM main.people p", 27, None);
        assert_eq!(
            sources,
            [CompletionSource {
                name: "people".into(),
                schema_name: Some("main".into()),
                alias: "p".into()
            }]
        );
        let sources = read_sources("SELECT * FROM \"public\".\"orders\" AS o", 10, None);
        assert_eq!(
            sources,
            [CompletionSource {
                name: "orders".into(),
                schema_name: Some("public".into()),
                alias: "o".into()
            }]
        );
    }

    #[test]
    fn several_sources_in_one_from_clause_are_all_read() {
        let sources = read_sources("SELECT * FROM people a, pets b WHERE 1 = 1", 42, None);
        let names: Vec<_> = sources.iter().map(|s| s.name.as_str()).collect();
        let aliases: Vec<_> = sources.iter().map(|s| s.alias.as_str()).collect();
        assert_eq!(names, ["people", "pets"]);
        assert_eq!(aliases, ["a", "b"]);
    }

    #[test]
    fn each_side_of_a_join_is_read() {
        let sources = read_sources(
            "SELECT a. FROM people a JOIN pets b ON a.id = b.owner_id",
            9,
            None,
        );
        let aliases: Vec<_> = sources.iter().map(|s| s.alias.as_str()).collect();
        assert_eq!(aliases, ["a", "b"]);
        let sources = read_sources("SELECT * FROM people a LEFT JOIN pets b ON 1 = 1", 0, None);
        assert_eq!(sources.len(), 2);
    }

    #[test]
    fn only_the_statement_around_the_caret_decides_the_scope() {
        let text = "SELECT * FROM pets; SELECT  FROM people";
        let sources = read_sources(text, 27, None);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].name, "people");
        let sources = read_sources(text, 5, None);
        assert_eq!(sources[0].name, "pets");
    }

    #[test]
    fn mysql_comments_and_escapes_do_not_end_the_statement() {
        let mysql = SplitterOptions {
            supports_hash_line_comments: true,
            supports_backslash_escapes: true,
            supports_backtick_identifiers: true,
            ..SplitterOptions::default()
        };
        let text = "SELECT * FROM pets # note; here\nJOIN people p ON p.x = 'it\\'s;' WHERE ";
        let sources = read_sources(text, text.len(), Some(&mysql));
        let names: Vec<_> = sources.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["pets", "people"]);
    }
}
