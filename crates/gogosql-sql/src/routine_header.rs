//! Reads the name a routine body declares.
//!
//! Used to tell an edit of a routine's body from a rename: a body whose header names another
//! routine creates that one, and the old one has to be dropped.

use crate::tokenizer::TokenKind;
use regex::Regex;
use std::sync::LazyLock;

// CREATE, CREATE OR REPLACE, CREATE OR ALTER or ALTER; MySQL's DEFINER and Oracle's EDITIONABLE
// may stand before the kind; SQL Server also spells a procedure PROC.
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?:CREATE|ALTER)\s+(?:OR\s+(?:REPLACE|ALTER)\s+)?(?:DEFINER\s*=\s*\S+\s+)?(?:(?:NON)?EDITIONABLE\s+)?(?:FUNCTION|PROCEDURE|PROC)\s+(?:(?P<schema>`[^`]+`|"[^"]+"|\[[^\]]+\]|[\w$#@]+)\s*\.\s*)?(?P<name>`[^`]+`|"[^"]+"|\[[^\]]+\]|[\w$#@]+)"#,
    )
    .expect("the routine header pattern is valid")
});

/// `(schema, name)` as written, unquoted.
pub fn try_read_name(body: &str) -> Option<(Option<String>, String)> {
    // Only code counts: a comment such as "-- copied from CREATE PROCEDURE old_p" or a string
    // holding a header must not be read as the routine's name (that would turn an edit into a
    // rename, and a rename drops the old routine). Comments and literals are blanked out with
    // spaces of the same byte length, so offsets still point into `body`.
    let mut masked = String::with_capacity(body.len());
    for token in crate::tokenizer::tokenize(body, None) {
        match token.kind {
            TokenKind::Comment | TokenKind::Literal => {
                masked.extend(std::iter::repeat_n(' ', token.text.len()))
            }
            _ => masked.push_str(token.text),
        }
    }
    let captures = HEADER.captures(&masked)?;
    let slice = |m: regex::Match<'_>| &body[m.start()..m.end()];
    let schema = captures
        .name("schema")
        .map(|m| unquote(slice(m)).to_string());
    let name = unquote(captures.name("name").map_or("", slice)).to_string();
    Some((schema, name))
}

fn unquote(identifier: &str) -> &str {
    let quoted = identifier.len() >= 2
        && ((identifier.starts_with('`') && identifier.ends_with('`'))
            || (identifier.starts_with('"') && identifier.ends_with('"'))
            || (identifier.starts_with('[') && identifier.ends_with(']')));
    if quoted {
        &identifier[1..identifier.len() - 1]
    } else {
        identifier
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(body: &str) -> Option<(Option<String>, String)> {
        try_read_name(body)
    }

    #[test]
    fn reads_plain_and_qualified_names() {
        assert_eq!(
            read("CREATE FUNCTION f() RETURNS int"),
            Some((None, "f".into()))
        );
        assert_eq!(
            read("create or replace procedure app.p(x int)"),
            Some((Some("app".into()), "p".into()))
        );
        assert_eq!(
            read("CREATE OR ALTER PROC [dbo].[Do It]"),
            Some((Some("dbo".into()), "Do It".into()))
        );
        assert_eq!(
            read("ALTER PROCEDURE \"s\" . \"p\""),
            Some((Some("s".into()), "p".into()))
        );
    }

    #[test]
    fn skips_definer_and_editionable() {
        assert_eq!(
            read("CREATE DEFINER=`root`@`%` PROCEDURE `shop`.`refill`()"),
            Some((Some("shop".into()), "refill".into()))
        );
        assert_eq!(
            read("CREATE OR REPLACE NONEDITIONABLE FUNCTION f RETURN NUMBER"),
            Some((None, "f".into()))
        );
    }

    #[test]
    fn reads_nothing_from_other_statements() {
        assert_eq!(read("SELECT 1"), None);
        assert_eq!(read("CREATE TABLE t (a int)"), None);
    }

    #[test]
    fn ignores_headers_inside_comments_and_strings() {
        assert_eq!(
            read("-- copied from CREATE PROCEDURE old_p\nCREATE PROCEDURE p() BEGIN END"),
            Some((None, "p".into()))
        );
        assert_eq!(
            read("/* ALTER FUNCTION x */ CREATE FUNCTION f() RETURNS int"),
            Some((None, "f".into()))
        );
        assert_eq!(read("SELECT 'CREATE PROCEDURE q'"), None);
    }
}
