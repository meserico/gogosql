//! Oracle package specification ↔ body synchronisation: every procedure and function the
//! specification declares and the body does not implement gets a stub in the body.

use crate::lex::unquote_identifier;
use crate::tokenizer::{Token, TokenKind, tokenize};
use gogosql_abstractions::SplitterOptions;
use std::sync::LazyLock;

/// A subprogram declared by a specification: its kind, name and full heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subprogram {
    pub is_function: bool,
    pub name: String,
    pub heading: String,
}

/// Oracle's lexical rules: comments, strings and `q'[…]'` are never read as headers.
fn significant(text: &str) -> Vec<Token<'_>> {
    static ORACLE: LazyLock<SplitterOptions> = LazyLock::new(|| SplitterOptions {
        supports_q_quotes: true,
        ..SplitterOptions::ansi()
    });
    tokenize(text, Some(&ORACLE))
        .into_iter()
        .filter(Token::is_significant)
        .collect()
}

/// `PROCEDURE name` / `FUNCTION name` at `i`: whether it is a function, and the name token.
fn subprogram_at<'t, 'a>(tokens: &'t [Token<'a>], i: usize) -> Option<(bool, &'t Token<'a>)> {
    let kind = tokens.get(i).filter(|t| t.kind == TokenKind::Word)?;
    let is_function = if kind.text.eq_ignore_ascii_case("FUNCTION") {
        true
    } else if kind.text.eq_ignore_ascii_case("PROCEDURE") {
        false
    } else {
        return None;
    };
    let name = tokens
        .get(i + 1)
        .filter(|t| matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdentifier))?;
    Some((is_function, name))
}

/// The name Oracle stores: a quoted name as written, any other in upper case.
fn stored_name(token_text: &str) -> String {
    if token_text.starts_with('"') {
        unquote_identifier(token_text).into_owned()
    } else {
        token_text.to_uppercase()
    }
}

/// The procedures and functions declared in `spec`.
pub fn declarations(spec: &str) -> Vec<Subprogram> {
    let tokens = significant(spec);
    let mut out = Vec::new();
    for i in 0..tokens.len() {
        let Some((is_function, name)) = subprogram_at(&tokens, i) else {
            continue;
        };
        let Some(end) = tokens[i + 2..]
            .iter()
            .find(|t| t.kind == TokenKind::Punctuation && t.text == ";")
        else {
            continue;
        };
        let after_name = name.start + name.text.len();
        out.push(Subprogram {
            is_function,
            name: name.text.to_string(),
            heading: format!(
                "{} {}{}",
                tokens[i].text.to_uppercase(),
                name.text,
                spec[after_name..end.start].trim_end()
            ),
        });
    }
    out
}

/// The names (as Oracle stores them) of the subprograms `body` implements.
fn implemented(body: &str) -> std::collections::HashSet<String> {
    let tokens = significant(body);
    (0..tokens.len())
        .filter_map(|i| subprogram_at(&tokens, i).map(|(_, name)| stored_name(name.text)))
        .collect()
}

/// The names declared in `spec` that `body` does not implement.
pub fn missing(spec: &str, body: &str) -> Vec<Subprogram> {
    let implemented = implemented(body);
    declarations(spec)
        .into_iter()
        .filter(|d| !implemented.contains(&stored_name(&d.name)))
        .collect()
}

/// `body` with a stub for every missing subprogram, inserted before the body's final END. A
/// body that is empty is written from scratch for the package `name`.
pub fn sync_body(name: &str, spec: &str, body: &str) -> String {
    let missing = missing(spec, body);
    let stubs: String = missing
        .iter()
        .map(|d| {
            let ret = if d.is_function {
                "RETURN NULL;"
            } else {
                "NULL;"
            };
            format!(
                "\n    {} IS\n    BEGIN\n        {ret} -- TODO\n    END {};\n",
                d.heading, d.name
            )
        })
        .collect();
    if body.trim().is_empty() {
        return format!("CREATE OR REPLACE PACKAGE BODY {name} AS\n{stubs}\nEND {name};\n");
    }
    if stubs.is_empty() {
        return body.to_string();
    }
    match final_end(body) {
        Some(at) => format!("{}{stubs}\n{}", &body[..at], &body[at..]),
        None => format!("{body}{stubs}"),
    }
}

/// Where the body's closing `END [name];` starts: the last `END` among the significant tokens,
/// followed only by its name, the `;` and an optional `/`. Comments and strings are never read
/// as one, and a comment after the end does not hide it.
fn final_end(body: &str) -> Option<usize> {
    let tokens = significant(body);
    let mut k = tokens.len();
    if k > 0 && tokens[k - 1].text == "/" {
        k -= 1;
    }
    if k == 0 || tokens[k - 1].text != ";" {
        return None;
    }
    k -= 1;
    let name_parts = tokens[..k]
        .iter()
        .rev()
        .take_while(|t| {
            matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
                && !t.text.eq_ignore_ascii_case("END")
        })
        .count();
    let end = tokens.get(k.checked_sub(name_parts + 1)?)?;
    (end.kind == TokenKind::Word && end.text.eq_ignore_ascii_case("END")).then_some(end.start)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit cycle 32: a comment after the closing END does not hide it.
    #[test]
    fn stubs_go_before_the_end_followed_by_a_comment() {
        let spec = "CREATE PACKAGE p AS PROCEDURE a; END p;";
        let body = "CREATE PACKAGE BODY p AS\nEND p; -- the end\n/\n";
        let synced = sync_body("p", spec, body);
        let stub = synced.find("PROCEDURE a IS").unwrap();
        assert!(stub < synced.find("END p;").unwrap(), "{synced}");
        let body = "CREATE PACKAGE BODY p AS\n-- END x;\nEND;\n";
        let synced = sync_body("p", spec, body);
        assert!(
            synced.find("PROCEDURE a IS").unwrap() < synced.rfind("END;").unwrap(),
            "{synced}"
        );
    }

    #[test]
    fn adds_the_missing_subprograms() {
        let spec = "CREATE OR REPLACE PACKAGE p AS\n  PROCEDURE a(x IN NUMBER);\n  FUNCTION b RETURN NUMBER;\nEND p;";
        let body = "CREATE OR REPLACE PACKAGE BODY p AS\n  PROCEDURE a(x IN NUMBER) IS BEGIN NULL; END a;\nEND p;";
        let synced = sync_body("p", spec, body);
        assert!(synced.contains("FUNCTION b RETURN NUMBER IS"));
        assert!(synced.trim_end().ends_with("END p;"));
    }

    #[test]
    fn quoted_names_are_found_and_comments_ignored() {
        let spec = "CREATE OR REPLACE PACKAGE p AS\n  PROCEDURE \"My Proc\";\n  -- FUNCTION old_f;\n  FUNCTION f RETURN NUMBER; /* PROCEDURE gone; */\nEND p;";
        let body = "CREATE OR REPLACE PACKAGE BODY p AS\n  PROCEDURE \"My Proc\" IS BEGIN NULL; END;\n  -- FUNCTION f\nEND p;";
        let names: Vec<String> = missing(spec, body).into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["f"]);
        let synced = sync_body("p", spec, body);
        assert_eq!(synced.matches("\"My Proc\"").count(), 1, "{synced}");
        // Synced twice, nothing more is added.
        assert_eq!(sync_body("p", spec, &synced), synced);
    }
}
