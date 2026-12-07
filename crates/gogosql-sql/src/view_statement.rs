//! Reads and writes a view's statement.
//!
//! A view is edited as its whole CREATE statement; to replace or rename it, only the words before
//! the name are rewritten, so engine clauses (MySQL ALGORITHM, DEFINER, SQL SECURITY) and the
//! column list are carried through untouched.

use crate::lex::char_at;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewStatementParts {
    /// What stands between CREATE/ALTER and VIEW, without OR REPLACE / OR ALTER.
    pub modifiers: Option<String>,
    /// As written, quotes included.
    pub schema_name: Option<String>,
    /// As written, quotes included.
    pub name: String,
    /// The bracketed column list, brackets included.
    pub column_list: Option<String>,
    pub select: String,
}

pub fn try_parse(statement: &str) -> Option<ViewStatementParts> {
    if statement.trim().is_empty() {
        return None;
    }
    let text = statement.trim_start();
    let mut at = 0;

    if !try_take_word(text, &mut at, "CREATE") && !try_take_word(text, &mut at, "ALTER") {
        return None;
    }

    // Anything between the opening word and VIEW belongs to the engine: OR REPLACE, OR ALTER, and
    // MySQL's ALGORITHM, DEFINER and SQL SECURITY clauses.
    let modifiers_start = at;
    let view_at = index_of_word(text, at, "VIEW")?;
    let modifiers = strip_replace_words(text[modifiers_start..view_at].trim());

    at = view_at + "VIEW".len();
    let (schema_name, name) = try_take_name(text, &mut at)?;

    skip_space(text, &mut at);
    let mut column_list = None;
    if text.as_bytes().get(at) == Some(&b'(') {
        let mut cursor = at;
        if let Some(columns) = try_take_bracketed(text, &mut cursor) {
            column_list = Some(columns.to_string());
            at = cursor;
        }
    }

    if !try_take_word(text, &mut at, "AS") {
        return None;
    }
    let select = text[at..].trim();
    if select.is_empty() {
        return None;
    }

    Some(ViewStatementParts {
        modifiers: if modifiers.is_empty() {
            None
        } else {
            Some(modifiers.to_string())
        },
        schema_name,
        name,
        column_list,
        select: select.to_string(),
    })
}

/// Writes the statement back under `qualified_name`, already quoted.
pub fn write(parts: &ViewStatementParts, qualified_name: &str) -> String {
    let opening = match parts.modifiers.as_deref() {
        Some(m) if !m.is_empty() => format!("CREATE {m} VIEW"),
        _ => "CREATE VIEW".to_string(),
    };
    let columns = match parts.column_list.as_deref() {
        Some(l) if !l.is_empty() => format!(" {l}"),
        _ => String::new(),
    };
    format!(
        "{opening} {qualified_name}{columns} AS\n{}",
        parts.select.trim()
    )
}

/// Removes one pair of identifier quotes (`"x"`, `` `x` ``, `[x]`), after trimming.
pub fn unquote(name: &str) -> String {
    let trimmed = name.trim();
    let quoted = trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('`') && trimmed.ends_with('`'))
            || (trimmed.starts_with('[') && trimmed.ends_with(']')));
    if quoted {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

fn strip_replace_words(modifiers: &str) -> &str {
    for words in ["OR REPLACE", "OR ALTER"] {
        if crate::dialect::starts_with_ci(modifiers, words) {
            return modifiers[words.len()..].trim();
        }
    }
    modifiers
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn skip_space(text: &str, at: &mut usize) {
    while let Some(c) = char_at(text, *at) {
        if !c.is_whitespace() {
            break;
        }
        *at += c.len_utf8();
    }
}

fn try_take_word(text: &str, at: &mut usize, word: &str) -> bool {
    skip_space(text, at);
    if !crate::lex::matches_ci_at(text, *at, word) {
        return false;
    }
    let after = *at + word.len();
    if char_at(text, after).is_some_and(is_word_char) {
        return false;
    }
    *at = after;
    true
}

fn index_of_word(text: &str, from: usize, word: &str) -> Option<usize> {
    let mut index = from;
    while index + word.len() <= text.len() {
        let c = char_at(text, index)?;
        if matches!(c, '"' | '`' | '\'' | '[') {
            let mut at = index;
            // Words inside quotes are not words; an unterminated quote runs to the end.
            try_take_quoted(text, &mut at);
            index = at;
            continue;
        }
        if crate::lex::matches_ci_at(text, index, word) {
            let before = index == 0 || !is_word_char(crate::lex::prev_char(text, index));
            let after = !char_at(text, index + word.len()).is_some_and(is_word_char);
            if before && after {
                return Some(index);
            }
        }
        index += c.len_utf8();
    }
    None
}

/// Takes a quoted run starting at `at`; on an unterminated quote `at` is moved to the end and
/// `None` is returned.
fn try_take_quoted<'a>(text: &'a str, at: &mut usize) -> Option<&'a str> {
    let opening = *text.as_bytes().get(*at)?;
    let closing = match opening {
        b'"' => b'"',
        b'`' => b'`',
        b'\'' => b'\'',
        b'[' => b']',
        _ => return None,
    };
    let bytes = text.as_bytes();
    let start = *at;
    *at += 1;
    while *at < bytes.len() {
        if bytes[*at] == closing {
            // A doubled closing quote stands for the character itself and the name goes on.
            if bytes.get(*at + 1) == Some(&closing) {
                *at += 2;
                continue;
            }
            *at += 1;
            return Some(&text[start..*at]);
        }
        *at += 1;
    }
    None
}

fn try_take_name_part(text: &str, at: &mut usize) -> Option<String> {
    skip_space(text, at);
    let first = *text.as_bytes().get(*at)?;
    if matches!(first, b'"' | b'`' | b'[') {
        return try_take_quoted(text, at).map(str::to_string);
    }
    let start = *at;
    while let Some(c) = char_at(text, *at) {
        if !(c.is_alphanumeric() || matches!(c, '_' | '$' | '#')) {
            break;
        }
        *at += c.len_utf8();
    }
    let part = &text[start..*at];
    if part.is_empty() {
        None
    } else {
        Some(part.to_string())
    }
}

fn try_take_name(text: &str, at: &mut usize) -> Option<(Option<String>, String)> {
    let mut name = try_take_name_part(text, at)?;
    let mut schema = None;
    // A dotted name is schema and view; a third part, as SQL Server allows, keeps the last two.
    while text.as_bytes().get(*at) == Some(&b'.') {
        *at += 1;
        let next = try_take_name_part(text, at)?;
        schema = Some(std::mem::replace(&mut name, next));
    }
    if name.is_empty() {
        None
    } else {
        Some((schema, name))
    }
}

fn try_take_bracketed<'a>(text: &'a str, at: &mut usize) -> Option<&'a str> {
    let bytes = text.as_bytes();
    let start = *at;
    let mut depth = 0i32;
    while *at < bytes.len() {
        if matches!(bytes[*at], b'"' | b'`' | b'\'') {
            try_take_quoted(text, at);
            continue;
        }
        if bytes[*at] == b'(' {
            depth += 1;
        } else if bytes[*at] == b')' {
            depth -= 1;
            if depth == 0 {
                *at += 1;
                return Some(&text[start..*at]);
            }
        }
        *at += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_view_is_taken_apart() {
        let parts = try_parse("CREATE VIEW adults AS SELECT * FROM people WHERE age > 17").unwrap();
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
        ] {
            let parts = try_parse(statement).unwrap();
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
        let parts = try_parse(statement).unwrap();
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
        let parts = try_parse("CREATE VIEW v (a, b) AS SELECT 1, 2").unwrap();
        assert_eq!(parts.column_list.as_deref(), Some("(a, b)"));
        assert_eq!(parts.select, "SELECT 1, 2");
        assert!(write(&parts, "v").contains("(a, b) AS"));
    }

    #[test]
    fn a_view_whose_name_is_a_keyword_is_still_read() {
        let parts = try_parse("CREATE VIEW \"view\" AS SELECT 1").unwrap();
        assert_eq!(parts.name, "\"view\"");
        assert_eq!(parts.select, "SELECT 1");
    }

    #[test]
    fn a_three_part_name_keeps_the_last_two() {
        let parts = try_parse("CREATE VIEW db.dbo.[my view] AS SELECT 1").unwrap();
        assert_eq!(parts.schema_name.as_deref(), Some("dbo"));
        assert_eq!(parts.name, "[my view]");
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
        ] {
            assert_eq!(try_parse(statement), None, "{statement}");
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
