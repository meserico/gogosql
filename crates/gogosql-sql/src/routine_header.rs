//! Reads the name a routine or trigger body declares.
//!
//! Used to tell an edit of a body from a rename: a body whose header names another routine (or
//! trigger) creates that one, and the editor has to follow it.

use crate::header::{HeaderScanner, schema_and_name};
use crate::identifiers::IdentifierRules;
use crate::lex::unquote_identifier as unquote;
use gogosql_abstractions::SplitterOptions;

/// What a header declares: the kind words that may follow the opening, and whether the
/// trigger-only words (`CONSTRAINT`, `TEMP`) may stand before them.
struct HeaderKind {
    kinds: &'static [&'static str],
    trigger: bool,
}

// SQL Server also spells a procedure PROC.
const ROUTINE: HeaderKind = HeaderKind {
    kinds: &["FUNCTION", "PROCEDURE", "PROC"],
    trigger: false,
};

const TRIGGER: HeaderKind = HeaderKind {
    kinds: &["TRIGGER"],
    trigger: true,
};

/// `(schema, name)` of the routine, as written, unquoted. `options` are the session dialect's
/// lexical rules.
pub fn try_read_name(
    body: &str,
    options: Option<&SplitterOptions>,
) -> Option<(Option<String>, String)> {
    read_header(body, options, &ROUTINE, |w| unquote(w).into_owned())
}

/// `(schema, name)` of the trigger a CREATE TRIGGER declares, as written, unquoted.
pub fn try_read_trigger_name(
    body: &str,
    options: Option<&SplitterOptions>,
) -> Option<(Option<String>, String)> {
    read_header(body, options, &TRIGGER, |w| unquote(w).into_owned())
}

/// `(schema, name)` of the routine as the engine stores them: quoted names exact, unquoted ones
/// folded by `rules`. Compare them with [`IdentifierRules::same`].
pub fn try_read_stored_name(
    rules: IdentifierRules,
    body: &str,
    options: Option<&SplitterOptions>,
) -> Option<(Option<String>, String)> {
    read_header(body, options, &ROUTINE, |w| rules.stored(w))
}

/// [`try_read_stored_name`] for a CREATE TRIGGER.
pub fn try_read_stored_trigger_name(
    rules: IdentifierRules,
    body: &str,
    options: Option<&SplitterOptions>,
) -> Option<(Option<String>, String)> {
    read_header(body, options, &TRIGGER, |w| rules.stored(w))
}

/// **Template Method** (GoF): the reading of the opening is shared, the kind words are the step
/// that varies.
///
/// Only the statement's own opening counts, read with the dialect's lexer: a comment such as
/// "-- copied from CREATE PROCEDURE old_p" (or MySQL's `# …`), a string, or a header further
/// down the body is never read as the routine's name. A wrong name would turn an edit into a
/// rename, and a rename drops the old routine; a body that does not open with a header reads as
/// no name, so it is saved in place.
fn read_header(
    body: &str,
    options: Option<&SplitterOptions>,
    kind: &HeaderKind,
    name_of: impl Fn(&str) -> String,
) -> Option<(Option<String>, String)> {
    let mut s = HeaderScanner::new(body, options);
    // CREATE, CREATE OR REPLACE, CREATE OR ALTER or ALTER.
    if !s.take_word("CREATE") && !s.take_word("ALTER") {
        return None;
    }
    let _ = s.take_words(&["OR", "REPLACE"]) || s.take_words(&["OR", "ALTER"]);
    // MySQL's DEFINER = user: whatever stands before the next known word, within reason.
    if s.take_word("DEFINER") {
        if !s.take_punct("=") {
            return None;
        }
        let mut skipped = 0;
        while !s.is_any_word(kind.kinds)
            && !s.is_any_word(&["EDITIONABLE", "NONEDITIONABLE", "CONSTRAINT"])
        {
            s.advance()?;
            skipped += 1;
            if skipped > 8 {
                return None;
            }
        }
    }
    // Oracle's EDITIONABLE.
    let _ = s.take_word("EDITIONABLE") || s.take_word("NONEDITIONABLE");
    if kind.trigger {
        s.take_word("CONSTRAINT");
        let _ = s.take_word("TEMP") || s.take_word("TEMPORARY");
    }
    if !kind.kinds.iter().any(|k| s.take_word(k)) {
        return None;
    }
    s.take_words(&["IF", "NOT", "EXISTS"]);
    let parts = s.take_name()?;
    let (schema, name) = schema_and_name(&parts);
    Some((schema.map(&name_of), name_of(name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_trigger_names() {
        assert_eq!(
            try_read_trigger_name(
                "CREATE TRIGGER IF NOT EXISTS t2 AFTER INSERT ON x BEGIN END",
                None
            ),
            Some((None, "t2".into()))
        );
        assert_eq!(
            try_read_trigger_name(
                "-- CREATE TRIGGER old\nCREATE OR ALTER TRIGGER [dbo].[New] ON x",
                None
            ),
            Some((Some("dbo".into()), "New".into()))
        );
        assert_eq!(
            try_read_trigger_name("CREATE DEFINER=`root`@`%` TRIGGER `shop`.`t` BEFORE", None),
            Some((Some("shop".into()), "t".into()))
        );
        assert_eq!(try_read_trigger_name("CREATE PROCEDURE p", None), None);
    }

    fn read(body: &str) -> Option<(Option<String>, String)> {
        try_read_name(body, None)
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

    #[test]
    fn a_header_below_the_opening_is_not_the_routine_name() {
        assert_eq!(read("SET x = 1;\nCREATE PROCEDURE other() BEGIN END"), None);
    }

    #[test]
    fn a_mysql_hash_comment_holding_a_header_is_skipped() {
        let mysql = SplitterOptions {
            supports_hash_line_comments: true,
            supports_backtick_identifiers: true,
            supports_backslash_escapes: true,
            ..SplitterOptions::default()
        };
        let body =
            "# was CREATE PROCEDURE old_p\nCREATE PROCEDURE p() SELECT 'it\\'s CREATE PROCEDURE q'";
        assert_eq!(try_read_name(body, Some(&mysql)), Some((None, "p".into())));
        assert_eq!(
            crate::dialect::as_plain_create(
                "# note\nCREATE OR REPLACE PROCEDURE p() BEGIN END",
                Some(&mysql)
            ),
            "# note\nCREATE PROCEDURE p() BEGIN END"
        );
    }
}
