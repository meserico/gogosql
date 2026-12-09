//! SQL formatter.
//!
//! Lays a statement out one clause per line. It works on the tokenizer's output and only ever
//! replaces whitespace: literals, comments, quoted identifiers and the case of anything that is
//! not a keyword are written back exactly as the user typed them.

//!
//! The buffer is first cut into statements by [`crate::splitter::split`], with the dialect's own
//! options, and each statement is laid out on its own. Whatever lies between two statements — the
//! terminator, a batch separator line (`GO`, Oracle's `/`), a `DELIMITER` directive — is written
//! back exactly as typed, on its own line: those lines only mean something when they stand alone,
//! and gluing them to the SQL around them would change what runs. SQLCMD lines (`:setvar`, `:r`…)
//! are kept verbatim the same way where `GO` is the batch separator.

use crate::Dialect;
use crate::splitter;
use crate::tokenizer::{Token, TokenKind, tokenize};
use gogosql_abstractions::SplitterOptions;

const LINE_BREAK_BEFORE: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "GROUP",
    "HAVING",
    "ORDER",
    "LIMIT",
    "UNION",
    "EXCEPT",
    "INTERSECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "SET",
    "VALUES",
    "RETURNING",
    "FETCH",
    "JOIN",
    "INNER",
    "LEFT",
    "RIGHT",
    "FULL",
    "CROSS",
    "OUTER",
];

/// Words after which the next word names a table.
const NAME_INTRODUCERS: &[&str] = &["FROM", "JOIN", "INTO", "UPDATE", "TABLE"];

/// Keywords that may stand between [`NAME_INTRODUCERS`] and the name (`DROP TABLE IF EXISTS`,
/// `FROM ONLY t`, `SELECT … INTO TEMP t`, `JOIN LATERAL`, `UPDATE STATISTICS`): still keywords.
const NAME_PREFIX_KEYWORDS: &[&str] = &[
    "IF",
    "ONLY",
    "LATERAL",
    "TEMP",
    "TEMPORARY",
    "UNLOGGED",
    "OUTFILE",
    "DUMPFILE",
    "STATISTICS",
];

const INDENTED_BREAK_BEFORE: &[&str] = &["AND", "OR", "ON"];

/// How keywords are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum KeywordCase {
    #[default]
    Upper,
    Lower,
    /// As the user typed them.
    Preserve,
}

/// Where the commas of a top-level list go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CommaStyle {
    /// `a, b, c` on one line.
    #[default]
    Inline,
    /// One item per line, comma at the end of the line.
    Trailing,
    /// One item per line, comma at the start of the next line.
    Leading,
}

/// What the formatter can be told: keyword case, indent width and where
/// list commas go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FormatOptions {
    pub keyword_case: KeywordCase,
    pub indent: usize,
    pub commas: CommaStyle,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            keyword_case: KeywordCase::Upper,
            indent: 4,
            commas: CommaStyle::Inline,
        }
    }
}

pub fn format(sql: &str, dialect: &dyn Dialect) -> String {
    format_with(sql, dialect, &FormatOptions::default())
}

/// [`format`] with the user's options.
pub fn format_with(sql: &str, dialect: &dyn Dialect, options: &FormatOptions) -> String {
    let splitter_options = dialect.splitter_options();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut cursor = 0;
    for statement in splitter::split(sql, splitter_options) {
        let start = statement.start_offset;
        push_between(&mut out, &sql[cursor..start]);
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        format_statement(
            &mut out,
            &statement.text,
            dialect,
            splitter_options,
            options,
        );
        cursor = start + statement.length;
    }
    push_between(&mut out, &sql[cursor..]);

    let mut result = out.trim_end().to_string();
    if sql.ends_with('\n') {
        result.push('\n');
    }
    result
}

/// Writes back the text between two statements (terminators, separator and directive lines,
/// comments) exactly as typed, line by line. A terminator on the statement's own line stays
/// glued to it; anything after a line break keeps its own line.
fn push_between(out: &mut String, between: &str) {
    let content = between.trim();
    if content.is_empty() {
        return;
    }
    let leading = &between[..between.len() - between.trim_start().len()];
    if leading.contains('\n') && !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    for (n, line) in content.lines().enumerate() {
        if n > 0 {
            out.push('\n');
        }
        out.push_str(line.trim_end());
    }
    out.push('\n');
}

/// Whether the line holding `start` is a SQLCMD directive: it begins (after indentation) at
/// `start` with `:` and a letter. Such a line is never T-SQL.
fn is_sqlcmd_line(sql: &str, start: usize) -> bool {
    let at_line_start = sql[..start]
        .bytes()
        .rev()
        .find(|b| !matches!(b, b' ' | b'\t'))
        .is_none_or(|b| b == b'\n' || b == b'\r');
    at_line_start
        && sql[start..].starts_with(':')
        && sql[start + 1..].starts_with(|c: char| c.is_ascii_alphabetic())
}

/// Lays out one statement into `out`.
fn format_statement(
    out: &mut String,
    sql: &str,
    dialect: &dyn Dialect,
    splitter_options: &SplitterOptions,
    options: &FormatOptions,
) {
    let indent = options.indent.clamp(1, 12);
    let keywords = dialect.keywords();
    let is_keyword = |word: &str| keywords.iter().any(|k| k.eq_ignore_ascii_case(word));
    let sqlcmd = splitter_options
        .batch_separator_word
        .is_some_and(|w| w.eq_ignore_ascii_case("GO"));
    let base = out.len();
    let mut depth = 0usize;
    let mut at_line_start = true;
    let mut previous_was_break = false;

    // Whether the original had whitespace before the current token, and what came before it.
    // Two tokens the user wrote side by side stay side by side where a space would change the
    // meaning: a function and its bracket (MySQL rejects COUNT (*)), and the parts of a qualified
    // name ("s"."t").
    let mut had_space = false;
    // Whether the whitespace before the token held a line break.
    let mut had_newline = false;
    let mut previous: Option<Token<'_>> = None;

    let tokens = tokenize(sql, Some(splitter_options));
    // Client-side parameters (`${name}`, `&name`) are several tokens that only mean something
    // side by side: a space inside one hides it from `params::find`.
    let parameters: Vec<(usize, usize)> = crate::params::find(sql, Some(splitter_options))
        .into_iter()
        .filter(|p| p.end - p.start > 1)
        .map(|p| (p.start, p.end))
        .collect();
    let inside_parameter = |at: usize| {
        parameters
            .iter()
            .any(|&(start, end)| start < at && at < end)
    };
    let mut verbatim_until = 0;
    for (position, token) in tokens.iter().cloned().enumerate() {
        if token.start < verbatim_until {
            continue;
        }
        if sqlcmd && token.text.starts_with(':') && is_sqlcmd_line(sql, token.start) {
            let end = sql[token.start..]
                .find('\n')
                .map_or(sql.len(), |n| token.start + n);
            if out.len() > base && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(sql[token.start..end].trim_end());
            out.push('\n');
            at_line_start = true;
            previous_was_break = false;
            had_space = true;
            previous = None;
            verbatim_until = end;
            continue;
        }
        if token.kind == TokenKind::Whitespace {
            // Whitespace is the only thing the formatter is free to replace, so it is dropped
            // here and put back where the layout calls for it.
            had_space = true;
            had_newline |= token.text.contains('\n');
            continue;
        }

        // PostgreSQL concatenates adjacent string constants only across a line break: two
        // literals on different lines stay on different lines.
        let literal_on_new_line = had_newline
            && token.kind == TokenKind::Literal
            && previous
                .as_ref()
                .is_some_and(|before| before.kind == TokenKind::Literal);
        had_newline = false;

        // A word right after FROM, JOIN, INTO, UPDATE or TABLE is a name, whatever the keyword
        // list says: table names are case-sensitive on some engines (MySQL on Linux).
        let names_a_table = !NAME_PREFIX_KEYWORDS
            .iter()
            .any(|w| w.eq_ignore_ascii_case(token.text))
            && previous.as_ref().is_some_and(|before| {
                before.kind == TokenKind::Word
                    && NAME_INTRODUCERS
                        .iter()
                        .any(|w| w.eq_ignore_ascii_case(before.text))
            });
        let glued = !had_space
            && (inside_parameter(token.start)
                || previous.as_ref().is_some_and(|before| {
                    token.text == "."
                        || before.text == "."
                        || (token.text == "("
                            && matches!(before.kind, TokenKind::Word | TokenKind::QuotedIdentifier))
                }));

        previous = Some(token.clone());
        had_space = false;

        if glued && token.kind != TokenKind::Comment {
            out.push_str(token.text);
            at_line_start = false;
            previous_was_break = false;
            if token.text == "(" {
                depth += 1;
            }
            continue;
        }

        match (token.kind, token.text) {
            (TokenKind::Comment, text) => {
                append_break(out, &mut at_line_start, depth, true, indent);
                out.push_str(text);
                // A line comment swallows whatever follows it on the line, so the newline that
                // ends it is not the formatter's to remove.
                if !text.starts_with("/*") {
                    out.push('\n');
                    at_line_start = true;
                }
            }
            (TokenKind::Word, text) => {
                let keyword = !names_a_table && is_keyword(text);
                let upper = text.to_uppercase();
                // LEFT(x, 3) and RIGHT(x, 3) are functions, not joins: a word followed by its
                // bracket is a call and never starts a clause.
                let is_call = tokens[position + 1..]
                    .iter()
                    .find(|t| t.kind != TokenKind::Whitespace)
                    .is_some_and(|t| t.text == "(");
                let breaks = keyword
                    && !(is_call && matches!(upper.as_str(), "LEFT" | "RIGHT"))
                    && LINE_BREAK_BEFORE.contains(&upper.as_str());

                if breaks && depth == 0 {
                    append_break(out, &mut at_line_start, depth, !previous_was_break, indent);
                } else if keyword && INDENTED_BREAK_BEFORE.contains(&upper.as_str()) {
                    append_break(out, &mut at_line_start, depth + 1, true, indent);
                } else {
                    append_space(out, &mut at_line_start);
                }

                // Only a keyword is rewritten. Anything else may be a name the engine treats as
                // case-sensitive, and changing it would point the statement elsewhere.
                let written = match (keyword, options.keyword_case) {
                    (false, _) | (true, KeywordCase::Preserve) => text.to_string(),
                    (true, KeywordCase::Upper) => upper.clone(),
                    (true, KeywordCase::Lower) => text.to_lowercase(),
                };
                out.push_str(&written);
                previous_was_break = breaks;
            }
            (TokenKind::Punctuation, "(") => {
                append_space(out, &mut at_line_start);
                out.push('(');
                depth += 1;
                previous_was_break = false;
            }
            (TokenKind::Punctuation, ")") => {
                out.push(')');
                depth = depth.saturating_sub(1);
                at_line_start = false;
                previous_was_break = false;
            }
            (TokenKind::Punctuation, ",") if depth == 0 && options.commas != CommaStyle::Inline => {
                if options.commas == CommaStyle::Trailing {
                    out.push_str(",\n");
                    out.push_str(&" ".repeat(indent));
                } else {
                    out.push('\n');
                    out.push_str(&" ".repeat(indent.saturating_sub(2)));
                    out.push_str(", ");
                }
                at_line_start = false;
                previous_was_break = false;
                continue;
            }
            (TokenKind::Punctuation, ",") => {
                out.push(',');
                at_line_start = false;
                previous_was_break = false;
            }
            (TokenKind::Punctuation, ";") => {
                out.push_str(";\n");
                at_line_start = true;
                depth = 0;
                previous_was_break = false;
            }
            (_, text) if literal_on_new_line => {
                out.push('\n');
                out.push_str(&" ".repeat(indent));
                out.push_str(text);
                at_line_start = false;
                previous_was_break = false;
            }
            (_, text) => {
                append_space(out, &mut at_line_start);
                out.push_str(text);
                previous_was_break = false;
            }
        }
    }

    let kept = out.trim_end().len().max(base);
    out.truncate(kept);
}

fn append_space(out: &mut String, at_line_start: &mut bool) {
    if *at_line_start {
        *at_line_start = false;
        return;
    }
    if out
        .chars()
        .next_back()
        .is_some_and(|c| !matches!(c, ' ' | '\n' | '('))
    {
        out.push(' ');
    }
}

fn append_break(
    out: &mut String,
    at_line_start: &mut bool,
    depth: usize,
    force: bool,
    indent: usize,
) {
    if !*at_line_start && force && !out.is_empty() {
        out.push('\n');
        *at_line_start = true;
    }
    if *at_line_start {
        out.push_str(&" ".repeat(depth * indent));
        *at_line_start = false;
    } else {
        append_space(out, at_line_start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestDialect;

    /// Audit cycle 32: `${name}` and `&name` stay whole, so they are still parameters.
    #[test]
    fn client_parameters_stay_whole() {
        let out = format(
            "select * from t where a = ${x} and b = &y",
            &TestDialect::mysql(),
        );
        assert!(out.contains("= ${x}"), "{out}");
        assert!(out.contains("= &y"), "{out}");
        assert_eq!(crate::params::find(&out, None).len(), 2, "{out}");
    }

    #[test]
    fn a_table_named_like_a_keyword_keeps_its_case() {
        let out = format(
            "select * from Returning join Fetch on 1 = 1",
            &TestDialect::mysql(),
        );
        assert!(out.contains("FROM Returning"), "{out}");
        assert!(out.contains("JOIN Fetch"), "{out}");
    }

    /// Audit cycle 18: keywords that follow a name introducer stay keywords.
    #[test]
    fn keywords_after_a_name_introducer_are_still_upper_cased() {
        let d = TestDialect::mysql();
        let keywords = d.keywords();
        let is_keyword = |w: &str| keywords.iter().any(|k| k.eq_ignore_ascii_case(w));
        for (sql, word) in [
            ("drop table if exists t", "if"),
            ("select * from only t", "only"),
            ("select * from t join lateral f on 1 = 1", "lateral"),
            ("select a into temp t from u", "temp"),
        ] {
            let out = format(sql, &d);
            // Cased as any keyword would be: the name rule leaves it alone.
            let expected = if is_keyword(word) {
                word.to_uppercase()
            } else {
                word.to_string()
            };
            assert!(out.contains(&format!(" {expected} ")), "{sql} -> {out}");
        }
        assert!(NAME_PREFIX_KEYWORDS.iter().any(|w| is_keyword(w)));
    }

    fn fmt(sql: &str) -> String {
        format(sql, &TestDialect::ansi())
    }

    #[test]
    fn adjacent_literals_on_separate_lines_stay_apart() {
        let out = fmt("SELECT 'a'\n'b' FROM t");
        assert!(out.contains("'a'\n"), "{out}");
        assert!(!out.contains("'a' 'b'"), "{out}");
    }

    #[test]
    fn options_change_case_indent_and_commas() {
        let options = FormatOptions {
            keyword_case: KeywordCase::Lower,
            indent: 2,
            commas: CommaStyle::Leading,
        };
        let out = format_with("SELECT a, b FROM t", &TestDialect::ansi(), &options);
        assert_eq!(out, "select a\n, b\nfrom t");
        let options = FormatOptions {
            commas: CommaStyle::Trailing,
            ..Default::default()
        };
        let out = format_with("select a, b from t", &TestDialect::ansi(), &options);
        assert_eq!(out, "SELECT a,\n    b\nFROM t");
    }

    #[test]
    fn left_and_right_functions_do_not_start_a_clause() {
        let out = fmt("select left(name, 3), right(name, 2) from t left join u on 1 = 1");
        assert!(
            out.starts_with("SELECT LEFT(name, 3), RIGHT(name, 2)\nFROM t\nLEFT JOIN"),
            "{out}"
        );
    }

    #[test]
    fn keywords_are_upper_cased_and_clauses_get_their_own_line() {
        assert_eq!(
            fmt("select id, name from people where id = 1 order by name"),
            "SELECT id, name\nFROM people\nWHERE id = 1\nORDER BY name"
        );
    }

    #[test]
    fn literals_comments_and_quoted_names_are_left_exactly_as_they_were() {
        assert!(fmt("select 'select from where' as t").contains("'select from where'"));
        let quoted = fmt("select \"Order\" from \"MyTable\"");
        assert!(quoted.contains("\"Order\"") && quoted.contains("\"MyTable\""));
        assert!(fmt("SELECT * FROM people").contains("people"));
        assert!(fmt("select /* select from where */ 1").contains("/* select from where */"));
    }

    #[test]
    fn a_line_comment_keeps_the_newline_that_ends_it() {
        let formatted = fmt("select 1 -- the answer\nfrom people");
        assert!(formatted.contains("-- the answer\n"));
        assert!(formatted.contains("FROM people"));
    }

    #[test]
    fn conditions_are_indented_under_their_clause() {
        let formatted = fmt("select * from people where a = 1 and b = 2 or c = 3");
        assert!(formatted.contains("\n    AND b = 2"));
        assert!(formatted.contains("\n    OR c = 3"));
    }

    #[test]
    fn a_join_and_its_condition_are_readable_separately() {
        let formatted = fmt("select * from a inner join b on a.id = b.id");
        assert!(formatted.contains("\nINNER JOIN b"), "{formatted}");
        assert!(formatted.contains("\n    ON a.id = b.id"), "{formatted}");
    }

    #[test]
    fn a_clause_inside_parentheses_does_not_start_a_new_line() {
        let formatted = fmt("select * from people where id in (select id from pets)");
        assert!(formatted.contains("(SELECT id FROM pets)"), "{formatted}");
    }

    #[test]
    fn each_statement_of_a_script_ends_its_own_line() {
        assert_eq!(fmt("select 1; select 2;"), "SELECT 1;\nSELECT 2;");
    }

    #[test]
    fn a_go_line_stays_a_separator_of_its_own() {
        let out = format("select 1\nGO\nselect 2", &TestDialect::sqlserver());
        assert_eq!(out, "SELECT 1\nGO\nSELECT 2");
        let out = format(
            "create procedure p as select 1;\ngo\nexec p",
            &TestDialect::sqlserver(),
        );
        assert!(out.contains("\ngo\n"), "{out}");
        assert_eq!(format(&out, &TestDialect::sqlserver()), out);
    }

    #[test]
    fn a_delimiter_directive_is_written_back_as_typed() {
        let sql = "DELIMITER $$\ncreate procedure p() begin select 1; select 2; end $$\nDELIMITER ;\nselect 3;";
        let out = format(sql, &TestDialect::mysql());
        assert!(out.starts_with("DELIMITER $$\n"), "{out}");
        assert!(out.contains("$$\nDELIMITER ;\nSELECT 3;"), "{out}");
        let statements = crate::splitter::split(&out, TestDialect::mysql().splitter_options());
        assert_eq!(statements.len(), 2, "{out}");
    }

    #[test]
    fn an_oracle_slash_line_is_kept_alone() {
        let sql = "begin null; end;\n/\ncreate table t (a int)";
        let out = format(sql, &TestDialect::oracle());
        assert!(out.contains("\n/\nCREATE"), "{out}");
    }

    #[test]
    fn sqlcmd_lines_are_kept_verbatim() {
        let sql = ":setvar DB   sales\nselect * from t\n:r  other.sql\nGO";
        let out = format(sql, &TestDialect::sqlserver());
        assert!(out.starts_with(":setvar DB   sales\nSELECT"), "{out}");
        assert!(out.contains("\n:r  other.sql\nGO"), "{out}");
    }

    #[test]
    fn formatting_twice_changes_nothing_the_second_time() {
        let once = fmt("select id, name from people where id = 1 and name like '%a%' order by id");
        assert_eq!(fmt(&once), once);
    }

    #[test]
    fn nothing_is_lost_from_the_statement() {
        let formatted = fmt("select a,b from t where x='q''uote' and y like '%_%' -- note\n");
        assert!(formatted.contains("'q''uote'"));
        assert!(formatted.contains("'%_%'"));
        assert!(formatted.contains("-- note"));
        assert!(formatted.ends_with('\n'));
        assert!(fmt("select 'oops").contains("'oops"));
        assert_eq!(fmt(""), "");
    }

    #[test]
    fn a_function_and_a_qualified_name_stay_glued() {
        let formatted = fmt("select count(*) from \"s\".\"t\"");
        assert!(formatted.contains("COUNT(*)"), "{formatted}");
        assert!(formatted.contains("\"s\".\"t\""), "{formatted}");
        // A space the user typed before a bracket is kept as a space.
        assert!(fmt("select a from t where b in (1, 2)").contains("IN (1, 2)"));
    }

    #[test]
    fn a_dialect_comment_rule_is_honoured() {
        let formatted = format("select 1 # note\nfrom t", &TestDialect::mysql());
        assert!(formatted.contains("# note\n"), "{formatted}");
    }

    #[test]
    fn the_tokenizer_rebuilds_what_it_was_given() {
        let sql = "select /*c*/ 'a''b', \"X\", [Y], `z` from t; -- end\n";
        let rebuilt: String = crate::tokenizer::tokenize(sql, None)
            .iter()
            .map(|t| t.text)
            .collect();
        assert_eq!(rebuilt, sql);
    }
}
