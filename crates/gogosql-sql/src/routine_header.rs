//! Reads the name a routine or trigger body declares.
//!
//! Used to tell an edit of a body from a rename: a body whose header names another routine (or
//! trigger) creates that one, and the editor has to follow it.

use crate::identifiers::IdentifierRules;
use crate::lex::unquote_identifier as unquote;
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

// CREATE [OR REPLACE | OR ALTER] [DEFINER=…] [[NON]EDITIONABLE] [CONSTRAINT] [TEMP] TRIGGER
// [IF NOT EXISTS] name, as the engines write it.
static TRIGGER_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?:CREATE|ALTER)\s+(?:OR\s+(?:REPLACE|ALTER)\s+)?(?:DEFINER\s*=\s*\S+\s+)?(?:(?:NON)?EDITIONABLE\s+)?(?:CONSTRAINT\s+)?(?:TEMP(?:ORARY)?\s+)?TRIGGER\s+(?:IF\s+NOT\s+EXISTS\s+)?(?:(?P<schema>`[^`]+`|"[^"]+"|\[[^\]]+\]|[\w$#@]+)\s*\.\s*)?(?P<name>`[^`]+`|"[^"]+"|\[[^\]]+\]|[\w$#@]+)"#,
    )
    .expect("the trigger header pattern is valid")
});

/// `(schema, name)` of the routine, as written, unquoted.
pub fn try_read_name(body: &str) -> Option<(Option<String>, String)> {
    read_header(body, &HEADER, |w| unquote(w).into_owned())
}

/// `(schema, name)` of the trigger a CREATE TRIGGER declares, as written, unquoted.
pub fn try_read_trigger_name(body: &str) -> Option<(Option<String>, String)> {
    read_header(body, &TRIGGER_HEADER, |w| unquote(w).into_owned())
}

/// `(schema, name)` of the routine as the engine stores them: quoted names exact, unquoted ones
/// folded by `rules`. Compare them with [`IdentifierRules::same`].
pub fn try_read_stored_name(
    rules: IdentifierRules,
    body: &str,
) -> Option<(Option<String>, String)> {
    read_header(body, &HEADER, |w| rules.stored(w))
}

/// [`try_read_stored_name`] for a CREATE TRIGGER.
pub fn try_read_stored_trigger_name(
    rules: IdentifierRules,
    body: &str,
) -> Option<(Option<String>, String)> {
    read_header(body, &TRIGGER_HEADER, |w| rules.stored(w))
}

/// **Template Method** (GoF): the masking of comments and literals is shared, the header
/// pattern is the step that varies.
fn read_header(
    body: &str,
    header: &Regex,
    name_of: impl Fn(&str) -> String,
) -> Option<(Option<String>, String)> {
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
    let captures = header.captures(&masked)?;
    let slice = |m: regex::Match<'_>| &body[m.start()..m.end()];
    let schema = captures.name("schema").map(|m| name_of(slice(m)));
    let name = name_of(captures.name("name").map_or("", slice));
    Some((schema, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_trigger_names() {
        assert_eq!(
            try_read_trigger_name("CREATE TRIGGER IF NOT EXISTS t2 AFTER INSERT ON x BEGIN END"),
            Some((None, "t2".into()))
        );
        assert_eq!(
            try_read_trigger_name(
                "-- CREATE TRIGGER old\nCREATE OR ALTER TRIGGER [dbo].[New] ON x"
            ),
            Some((Some("dbo".into()), "New".into()))
        );
        assert_eq!(
            try_read_trigger_name("CREATE DEFINER=`root`@`%` TRIGGER `shop`.`t` BEFORE"),
            Some((Some("shop".into()), "t".into()))
        );
        assert_eq!(try_read_trigger_name("CREATE PROCEDURE p"), None);
    }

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
