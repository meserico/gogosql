//! Reads and writes a view's statement.
//!
//! A view is edited as its whole CREATE statement; to replace or rename it, only the words before
//! the name are rewritten, so engine clauses (MySQL ALGORITHM, DEFINER, SQL SECURITY) and the
//! column list are carried through untouched.

use crate::header::{HeaderScanner, schema_and_name};
use gogosql_abstractions::SplitterOptions;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ViewStatementParts {
    /// Comments written above the statement, kept as they are.
    pub leading: Option<String>,
    /// What stands between CREATE/ALTER and VIEW, without OR REPLACE / OR ALTER.
    pub modifiers: Option<String>,
    /// As written, quotes included.
    pub schema_name: Option<String>,
    /// As written, quotes included.
    pub name: String,
    /// The bracketed column list, brackets included.
    pub column_list: Option<String>,
    /// The view options between the name and AS, `WITH` included: SQL Server's
    /// `WITH SCHEMABINDING, VIEW_METADATA`, PostgreSQL's `WITH (security_barrier)`.
    pub options: Option<String>,
    pub select: String,
    /// `CREATE MATERIALIZED VIEW`: it has no OR REPLACE, so a change drops and creates it.
    pub materialized: bool,
}

/// Words that open some other statement: a VIEW after them is not this statement's kind.
const OTHER_KINDS: &[&str] = &[
    "TABLE",
    "INDEX",
    "FUNCTION",
    "PROCEDURE",
    "PROC",
    "TRIGGER",
    "SEQUENCE",
    "SCHEMA",
];

/// Takes a view statement apart, reading it with the session dialect's lexical rules
/// (`options`): comments before the statement and inside its opening are skipped.
pub fn try_parse(statement: &str, options: Option<&SplitterOptions>) -> Option<ViewStatementParts> {
    let mut s = HeaderScanner::new(statement, options);
    let leading = statement[..s.offset()].trim();
    if !s.take_word("CREATE") && !s.take_word("ALTER") {
        return None;
    }

    // Words that say "replace what is there" belong to the statement, not to the view: read as
    // tokens, so any spacing or comment between them is taken too.
    let _ = s.take_words(&["OR", "REPLACE"]) || s.take_words(&["OR", "ALTER"]);
    // Anything between there and VIEW belongs to the engine: MySQL's ALGORITHM, DEFINER and
    // SQL SECURITY clauses.
    let modifiers_start = s.end_of_taken();
    let mut modifiers_end = None;
    while !s.is_word("VIEW") {
        if s.is_any_word(OTHER_KINDS) || s.is_word("AS") || s.is_punct("(") {
            return None;
        }
        if s.is_word("MATERIALIZED") {
            // The kind of view, not an engine clause to carry through.
            modifiers_end = Some(s.offset());
        }
        s.advance()?;
    }
    let materialized = modifiers_end.is_some();
    let modifiers = statement[modifiers_start..modifiers_end.unwrap_or(s.offset())].trim();
    s.take_word("VIEW");

    let parts = s.take_name()?;
    let (schema_name, name) = schema_and_name(&parts);

    let column_list = s.take_bracketed().map(|(a, b)| statement[a..b].to_string());

    let mut view_options = None;
    if s.is_word("WITH") {
        let from = s.offset();
        s.take_word("WITH");
        if s.take_bracketed().is_none() {
            // `WITH word[, word…]`
            loop {
                match s.advance() {
                    Some(t) if t.kind == crate::tokenizer::TokenKind::Word => {}
                    _ => return None,
                }
                if !s.take_punct(",") {
                    break;
                }
            }
        }
        view_options = Some(statement[from..s.end_of_taken()].to_string());
    }

    if !s.take_word("AS") {
        return None;
    }
    let select = statement[s.end_of_taken()..].trim();
    if select.is_empty() {
        return None;
    }

    let some = |t: &str| (!t.is_empty()).then(|| t.to_string());
    Some(ViewStatementParts {
        leading: some(leading),
        modifiers: some(modifiers),
        schema_name: schema_name.map(str::to_string),
        name: name.to_string(),
        column_list,
        options: view_options,
        select: select.to_string(),
        materialized,
    })
}

/// Writes the statement back under `qualified_name`, already quoted.
pub fn write(parts: &ViewStatementParts, qualified_name: &str) -> String {
    write_as(parts, "CREATE VIEW", qualified_name)
}

/// Writes the statement with `opening` (`CREATE VIEW`, `CREATE OR REPLACE VIEW`, `ALTER VIEW`…)
/// under `qualified_name`, already quoted: the one place a view statement is put back together.
/// The engine's modifiers go just before `VIEW`; the leading comments, the column list and the
/// view options are kept where they were.
pub fn write_as(parts: &ViewStatementParts, opening: &str, qualified_name: &str) -> String {
    let kind = if parts.materialized {
        " MATERIALIZED VIEW"
    } else {
        " VIEW"
    };
    // A materialized view is only ever created: it has no OR REPLACE or OR ALTER.
    let opening = if parts.materialized {
        "CREATE VIEW"
    } else {
        opening
    };
    let opening = match parts.modifiers.as_deref() {
        Some(m) if !m.is_empty() => {
            crate::dialect::replace_ci(opening, " VIEW", &format!(" {m}{kind}"))
        }
        _ => crate::dialect::replace_ci(opening, " VIEW", kind),
    };
    let leading = match parts.leading.as_deref() {
        Some(l) if !l.is_empty() => format!("{}\n", l.trim_end()),
        _ => String::new(),
    };
    let tail = |part: &Option<String>| match part.as_deref() {
        Some(p) if !p.is_empty() => format!(" {p}"),
        _ => String::new(),
    };
    format!(
        "{leading}{opening} {qualified_name}{}{} AS\n{}",
        tail(&parts.column_list),
        tail(&parts.options),
        parts.select.trim()
    )
}

/// Removes one pair of identifier quotes (`"x"`, `` `x` ``, `[x]`), after trimming.
pub fn unquote(name: &str) -> String {
    crate::lex::unquote_identifier(name.trim()).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit cycle 32: a materialized view is never written with OR REPLACE.
    #[test]
    fn a_materialized_view_is_created_not_replaced() {
        let parts = try_parse("CREATE MATERIALIZED VIEW mv AS SELECT 1", None).unwrap();
        assert!(parts.materialized);
        assert_eq!(parts.modifiers, None);
        assert_eq!(
            write_as(&parts, "CREATE OR REPLACE VIEW", "mv"),
            "CREATE MATERIALIZED VIEW mv AS\nSELECT 1"
        );
        let d = crate::test_support::TestDialect::ansi();
        let sql = crate::Dialect::write_view_replace(
            &d,
            None,
            "mv",
            "CREATE MATERIALIZED VIEW mv AS SELECT 2",
        );
        assert!(sql.starts_with("DROP MATERIALIZED VIEW"), "{sql}");
        assert!(!sql.contains("OR REPLACE"), "{sql}");
    }

    #[test]
    fn a_plain_view_is_taken_apart() {
        let parts = try_parse(
            "CREATE VIEW adults AS SELECT * FROM people WHERE age > 17",
            None,
        )
        .unwrap();
        assert_eq!(parts.modifiers, None);
        assert_eq!(parts.schema_name, None);
        assert_eq!(parts.name, "adults");
        assert_eq!(parts.column_list, None);
        assert_eq!(parts.select, "SELECT * FROM people WHERE age > 17");
    }

    #[test]
    fn the_opening_words_do_not_matter_and_the_schema_is_kept() {
        for statement in [
            "CREATE OR REPLACE VIEW sales.v AS SELECT 1",
            "CREATE OR ALTER VIEW sales.v AS SELECT 1",
            "ALTER VIEW sales.v AS SELECT 1",
            "create view sales.v as SELECT 1",
            "CREATE OR  REPLACE VIEW sales.v AS SELECT 1",
            "CREATE or\n\treplace VIEW sales.v AS SELECT 1",
            "CREATE /* x */ OR /* y */ ALTER VIEW sales.v AS SELECT 1",
        ] {
            let parts = try_parse(statement, None).unwrap();
            assert_eq!(parts.schema_name.as_deref(), Some("sales"));
            assert_eq!(parts.name, "v");
            assert_eq!(parts.select, "SELECT 1");
            // Words that say "replace what is there" belong to the statement, not to the view.
            assert_eq!(parts.modifiers, None);
        }
    }

    #[test]
    fn what_mysql_writes_between_create_and_view_is_kept() {
        let statement = "CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `shop`.`v_order_totals` AS select `o`.`id` AS `id` from `orders` `o`";
        let parts = try_parse(statement, None).unwrap();
        assert_eq!(
            parts.modifiers.as_deref(),
            Some("ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER")
        );
        assert_eq!(parts.schema_name.as_deref(), Some("`shop`"));
        assert_eq!(parts.name, "`v_order_totals`");
        assert!(parts.select.starts_with("select `o`.`id`"));

        let written = write(&parts, "`shop`.`v_order_totals`");
        assert!(written.contains("DEFINER=`root`@`%`"));
        assert!(written.starts_with("CREATE ALGORITHM=UNDEFINED"));
    }

    #[test]
    fn the_column_names_a_view_gives_are_kept() {
        let parts = try_parse("CREATE VIEW v (a, b) AS SELECT 1, 2", None).unwrap();
        assert_eq!(parts.column_list.as_deref(), Some("(a, b)"));
        assert_eq!(parts.select, "SELECT 1, 2");
        assert!(write(&parts, "v").contains("(a, b) AS"));
    }

    #[test]
    fn a_view_whose_name_is_a_keyword_is_still_read() {
        let parts = try_parse("CREATE VIEW \"view\" AS SELECT 1", None).unwrap();
        assert_eq!(parts.name, "\"view\"");
        assert_eq!(parts.select, "SELECT 1");
    }

    #[test]
    fn a_three_part_name_keeps_the_last_two() {
        let parts = try_parse("CREATE VIEW db.dbo.[my view] AS SELECT 1", None).unwrap();
        assert_eq!(parts.schema_name.as_deref(), Some("dbo"));
        assert_eq!(parts.name, "[my view]");
    }

    #[test]
    fn a_leading_comment_and_view_options_are_read_and_kept() {
        let mssql = SplitterOptions {
            supports_bracket_identifiers: true,
            ..SplitterOptions::default()
        };
        let statement = "-- =====\n-- Author: someone\n/* CREATE VIEW old AS x */\nCREATE VIEW [dbo].[v] WITH SCHEMABINDING, VIEW_METADATA AS SELECT a FROM dbo.t";
        let parts = try_parse(statement, Some(&mssql)).unwrap();
        assert_eq!(
            parts.leading.as_deref(),
            Some("-- =====\n-- Author: someone\n/* CREATE VIEW old AS x */")
        );
        assert_eq!(parts.schema_name.as_deref(), Some("[dbo]"));
        assert_eq!(parts.name, "[v]");
        assert_eq!(
            parts.options.as_deref(),
            Some("WITH SCHEMABINDING, VIEW_METADATA")
        );
        assert_eq!(parts.select, "SELECT a FROM dbo.t");
        let written = write_as(&parts, "CREATE OR ALTER VIEW", "[dbo].[v2]");
        assert_eq!(
            written,
            "-- =====\n-- Author: someone\n/* CREATE VIEW old AS x */\nCREATE OR ALTER VIEW [dbo].[v2] WITH SCHEMABINDING, VIEW_METADATA AS\nSELECT a FROM dbo.t"
        );
        assert_eq!(try_parse(&written, Some(&mssql)).unwrap().name, "[v2]");
    }

    #[test]
    fn postgres_view_options_are_kept() {
        let parts = try_parse(
            "CREATE VIEW v (a) WITH (security_barrier = true) AS SELECT 1",
            None,
        )
        .unwrap();
        assert_eq!(parts.column_list.as_deref(), Some("(a)"));
        assert_eq!(
            parts.options.as_deref(),
            Some("WITH (security_barrier = true)")
        );
        assert_eq!(
            write(&parts, "v"),
            "CREATE VIEW v (a) WITH (security_barrier = true) AS\nSELECT 1"
        );
    }

    #[test]
    fn a_mysql_hash_comment_is_a_comment() {
        let mysql = SplitterOptions {
            supports_hash_line_comments: true,
            supports_backtick_identifiers: true,
            ..SplitterOptions::default()
        };
        let parts = try_parse(
            "# CREATE VIEW old AS\nCREATE VIEW `v` AS SELECT 1",
            Some(&mysql),
        )
        .unwrap();
        assert_eq!(parts.name, "`v`");
        assert_eq!(parts.leading.as_deref(), Some("# CREATE VIEW old AS"));
    }

    #[test]
    fn what_is_not_a_view_statement_is_refused() {
        for statement in [
            "SELECT 1",
            "CREATE TABLE t (id int)",
            "CREATE VIEW v",
            "",
            "   ",
            "CREATE VIEW v AS   ",
            "CREATE TABLE view AS SELECT 1",
            "CREATE VIEW v WITH AS SELECT 1",
        ] {
            assert_eq!(try_parse(statement, None), None, "{statement}");
        }
    }

    #[test]
    fn quotes_come_off_whichever_the_engine_uses() {
        for (written, bare) in [
            ("\"v\"", "v"),
            ("`v`", "v"),
            ("[v]", "v"),
            ("v", "v"),
            (" v ", "v"),
        ] {
            assert_eq!(unquote(written), bare);
        }
    }
}
