//! Named parameters. The rest of the application writes a placeholder as `@name` (the dialect's
//! `parameter_reference`); the wire protocol knows only `$n`, so the names are
//! rewritten here, outside strings, quoted identifiers, comments and dollar-quoted bodies, as
//! the shared tokenizer places them with PostgreSQL's rules.

use gogosql_sql::tokenizer::TokenKind;

/// Strips the sigil a binding name may carry, leaving the bare name.
pub fn bare_name(name: &str) -> &str {
    name.strip_prefix(['@', ':', '$']).unwrap_or(name)
}

/// Rewrites every `@name` that names a bound parameter into `$n` (one-based index of the
/// parameter). A name used twice refers to the same `$n`. Text the scanner cannot place (an
/// unterminated string) is copied as is.
pub fn rewrite_named(sql: &str, names: &[String]) -> String {
    rewrite_named_mapped(sql, names).0
}

/// One `@name` that became `$n`: its byte range in the rewritten and in the original text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Replacement {
    pub out_start: usize,
    pub out_end: usize,
    pub orig_start: usize,
    pub orig_end: usize,
}

/// [`rewrite_named`], also returning where each replacement sits, so an error position the
/// server reports against the rewritten text can be carried back to what the user wrote.
pub fn rewrite_named_mapped(sql: &str, names: &[String]) -> (String, Vec<Replacement>) {
    rewrite_named_with(sql, names, |index| format!("${}", index + 1))
}

/// Writes every bound `@name` as the literal of its value (`NULL`, or the text PostgreSQL's input
/// function reads back), for the simple protocol, which takes no parameters. The replacements
/// carry the server's error positions back to the original text.
pub fn inline_named(
    sql: &str,
    names: &[String],
    values: &[crate::value::PgParam],
) -> (String, Vec<Replacement>) {
    use gogosql_sql::Dialect;
    let dialect = crate::dialect::PostgreSqlDialect::instance();
    rewrite_named_with(sql, names, |index| {
        match values
            .get(index)
            .and_then(|v| crate::value::parameter_text(&v.0))
        {
            Some(text) => dialect.escape_literal(&text),
            None => "NULL".to_string(),
        }
    })
}

/// Whether the tokenizer reads `sql` as more than one statement: a `;` followed by anything
/// significant.
pub fn has_several_statements(sql: &str) -> bool {
    let mut ended = false;
    for token in tokens(sql) {
        if !token.is_significant() {
            continue;
        }
        if ended {
            return true;
        }
        ended = token.text == ";";
    }
    false
}

/// Whether a statement starting with WITH holds a data-modifying common table expression, which
/// PostgreSQL accepts only at the top level and so never inside another WITH.
fn has_data_modifying_cte(significant: &[gogosql_sql::Token<'_>]) -> bool {
    significant
        .first()
        .is_some_and(|t| t.text.eq_ignore_ascii_case("WITH"))
        && significant.iter().any(|t| {
            t.kind == TokenKind::Word
                && ["INSERT", "UPDATE", "DELETE", "MERGE"]
                    .iter()
                    .any(|w| t.text.eq_ignore_ascii_case(w))
        })
}

/// The one scan both rewrites share: every `@name` naming a bound parameter (outside strings,
/// quoted identifiers, comments and dollar-quoted bodies) becomes `replace(index)`.
fn rewrite_named_with(
    sql: &str,
    names: &[String],
    replace: impl Fn(usize) -> String,
) -> (String, Vec<Replacement>) {
    let mut replacements = Vec::new();
    if names.is_empty() {
        return (sql.to_string(), replacements);
    }
    let bare: Vec<&str> = names.iter().map(|n| bare_name(n)).collect();
    let mut out = String::with_capacity(sql.len());
    let mut copied = 0;
    // The shared tokenizer with PostgreSQL's rules places strings (E'…' escapes included),
    // quoted identifiers, nested comments and dollar-quoted bodies; `@name` is one word in it.
    for token in tokens(sql) {
        if token.kind != TokenKind::Word {
            continue;
        }
        let Some(rest) = token.text.strip_prefix('@') else {
            continue;
        };
        if rest.starts_with('@') {
            continue; // @@name is a server variable elsewhere, never a parameter
        }
        let word = rest
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .next()
            .unwrap_or_default();
        let Some(index) = bare
            .iter()
            .position(|n| !n.is_empty() && n.eq_ignore_ascii_case(word))
        else {
            continue;
        };
        let start = token.start;
        let end = start + 1 + word.len();
        out.push_str(&sql[copied..start]);
        let out_start = out.len();
        out.push_str(&replace(index));
        replacements.push(Replacement {
            out_start,
            out_end: out.len(),
            orig_start: start,
            orig_end: end,
        });
        copied = end;
    }
    out.push_str(&sql[copied..]);
    (out, replacements)
}

/// The name of the common table expression [`text_rendering`] wraps a statement in.
const TEXT_RENDERING_CTE: &str = "ggs_text";

/// A statement whose result holds types the binary decoder cannot read, rewritten so the server
/// renders those columns as text: `WITH ggs_text(c1, …) AS (<statement>) SELECT c1 AS "a",
/// c2::text AS "b" … FROM ggs_text`. The other columns keep their type (and where they come
/// from). `columns` gives each column's name and whether it must become text. `None` when the
/// statement cannot stand inside a WITH (a FETCH, SHOW, CALL, MERGE…, or a WITH holding an
/// INSERT, UPDATE, DELETE or MERGE, which must stay at the top level): the caller reads it
/// through the simple protocol instead.
pub fn text_rendering(sql: &str, columns: &[(&str, bool)]) -> Option<String> {
    let significant: Vec<gogosql_sql::Token<'_>> = tokens(sql)
        .into_iter()
        .filter(|t| t.is_significant())
        .collect();
    let first = significant.first()?;
    let wrappable = [
        "SELECT", "WITH", "VALUES", "TABLE", "INSERT", "UPDATE", "DELETE",
    ]
    .iter()
    .any(|w| first.text.eq_ignore_ascii_case(w));
    if !wrappable || columns.is_empty() || has_data_modifying_cte(&significant) {
        return None;
    }
    // A trailing semicolon would end the statement inside the parentheses.
    let body = match significant.last() {
        Some(last) if last.text == ";" => &sql[..last.start],
        _ => sql,
    };
    let aliases: Vec<String> = (1..=columns.len()).map(|i| format!("c{i}")).collect();
    let select: Vec<String> = columns
        .iter()
        .zip(&aliases)
        .map(|((name, as_text), alias)| {
            let name = format!("\"{}\"", name.replace('"', "\"\""));
            if *as_text {
                format!("{alias}::text AS {name}")
            } else {
                format!("{alias} AS {name}")
            }
        })
        .collect();
    Some(format!(
        "WITH {TEXT_RENDERING_CTE}({}) AS (\n{body}\n) SELECT {} FROM {TEXT_RENDERING_CTE}",
        aliases.join(", "),
        select.join(", ")
    ))
}

/// Carries a byte offset in the rewritten text back to the original one; an offset inside a
/// `$n` lands on the start of the `@name` it replaced.
pub fn original_offset(offset: usize, replacements: &[Replacement]) -> usize {
    let mut shift: isize = 0;
    for r in replacements {
        if offset < r.out_start {
            break;
        }
        if offset < r.out_end {
            return r.orig_start;
        }
        shift = r.orig_end as isize - r.out_end as isize;
    }
    (offset as isize + shift).max(0) as usize
}

/// Whether a statement would lift the read-only guard a read-only connection relies on
/// (`default_transaction_read_only`, pushed as a session default): `BEGIN READ WRITE`,
/// `SET TRANSACTION READ WRITE`, `SET [SESSION] default_transaction_read_only`,
/// `set_config('transaction_read_only', …)` and the like. Deliberately broad: the name is
/// looked for even inside string literals, since `set_config` takes it as one.
pub fn defeats_read_only(sql: &str) -> bool {
    // The check lives in the shared classifier, so every engine's read-only guard applies it.
    gogosql_sql::classifier::lifts_read_only(sql)
}

/// Whether a statement only reads, so cancelling it once enough rows have arrived loses nothing.
/// Anything that might write (a data-modifying CTE, SELECT INTO) is not, since cancelling it
/// outside a transaction would roll back what the user just saw succeed. So is anything calling
/// a function (`SELECT f()`): the function may write, and the text cannot tell.
pub fn is_plain_read(sql: &str) -> bool {
    let upper = sql.to_ascii_uppercase();
    let words: Vec<&str> = upper
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    let starts = matches!(
        words.first().copied(),
        Some("SELECT" | "TABLE" | "VALUES" | "WITH" | "SHOW")
    );
    starts
        && !words.iter().any(|w| {
            matches!(
                *w,
                "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "INTO" | "CALL" | "COPY"
            )
        })
        && !calls_a_function(sql)
}

/// Whether a name (bare or quoted) is followed by `(` outside strings and comments, other than
/// the keywords and built-ins that only read.
fn calls_a_function(sql: &str) -> bool {
    const READS: &[&str] = &[
        "IN",
        "EXISTS",
        "ANY",
        "ALL",
        "SOME",
        "AS",
        "FROM",
        "JOIN",
        "VALUES",
        "SELECT",
        "WHERE",
        "ON",
        "AND",
        "OR",
        "NOT",
        "USING",
        "OVER",
        "FILTER",
        "WITHIN",
        "CAST",
        "COALESCE",
        "NULLIF",
        "GREATEST",
        "LEAST",
        "LATERAL",
        "ROW",
        "ARRAY",
        "BY",
        "WITH",
        "IS",
        "BETWEEN",
        "LIKE",
        "ILIKE",
        "COUNT",
        "SUM",
        "MIN",
        "MAX",
        "AVG",
        "GROUPING",
        "ROLLUP",
        "CUBE",
        "SETS",
        "THEN",
        "ELSE",
        "WHEN",
        "CASE",
        "UNION",
        "INTERSECT",
        "EXCEPT",
        "LIMIT",
        "OFFSET",
        "HAVING",
        "DISTINCT",
        "RECURSIVE",
        "MATERIALIZED",
        "EXTRACT",
        "OVERLAPS",
    ];
    // The last name seen: (text, quoted).
    let mut last_word: Option<(&str, bool)> = None;
    for token in tokens(sql) {
        match token.kind {
            TokenKind::Whitespace | TokenKind::Comment => {}
            TokenKind::Word => last_word = Some((token.text, false)),
            TokenKind::QuotedIdentifier => last_word = Some((token.text, true)),
            TokenKind::Punctuation if token.text == "(" => {
                if let Some((word, quoted)) = last_word {
                    // A qualified name is judged by its last part: s.count( is count(.
                    let name = word.rsplit('.').next().unwrap_or(word);
                    if quoted || !READS.iter().any(|k| k.eq_ignore_ascii_case(name)) {
                        return true;
                    }
                }
                last_word = None;
            }
            TokenKind::Literal | TokenKind::Punctuation => last_word = None,
        }
    }
    false
}

/// `sql` in tokens, read with PostgreSQL's own rules.
fn tokens(sql: &str) -> Vec<gogosql_sql::Token<'_>> {
    use gogosql_sql::Dialect;
    let dialect = crate::dialect::PostgreSqlDialect::instance();
    gogosql_sql::tokenizer::tokenize(sql, Some(dialect.splitter_options()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_names_outside_strings_and_bodies() {
        let names = vec!["@p0".to_string(), "p1".to_string()];
        assert_eq!(
            rewrite_named(
                "SELECT @p0, '@p0', \"@p1\", @p1 -- @p0\n, @p0 $$ @p1 $$",
                &names
            ),
            "SELECT $1, '@p0', \"@p1\", $2 -- @p0\n, $1 $$ @p1 $$"
        );
    }

    #[test]
    fn only_plain_reads_may_be_cut_short() {
        assert!(is_plain_read("SELECT * FROM t"));
        assert!(is_plain_read("  with x as (select 1) select * from x"));
        assert!(!is_plain_read(
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d"
        ));
        assert!(!is_plain_read("SELECT * INTO copy FROM t"));
        assert!(!is_plain_read("UPDATE t SET a = 1 RETURNING *"));
        // A function may write; cancelling it would roll the write back.
        assert!(!is_plain_read("SELECT audit_and_return(id) FROM t"));
        assert!(!is_plain_read("SELECT * FROM s.\"Writer\" (1)"));
        assert!(!is_plain_read("SELECT * FROM generate_series(1, 10)"));
        assert!(is_plain_read(
            "SELECT count(*), max(a) FROM t WHERE a IN (1, 2) AND EXISTS (SELECT 1)"
        ));
        assert!(is_plain_read("SELECT 'f(x)' -- g(y)\nFROM t"));
    }

    #[test]
    fn positions_in_the_rewritten_text_map_back_to_the_original() {
        let names = vec!["@long_name".to_string(), "@b".to_string()];
        let sql = "SELECT @long_name + @b, bad";
        let (text, reps) = rewrite_named_mapped(sql, &names);
        assert_eq!(text, "SELECT $1 + $2, bad");
        assert_eq!(
            original_offset(text.find("bad").unwrap(), &reps),
            sql.find("bad").unwrap()
        );
        assert_eq!(
            original_offset(text.find("$2").unwrap() + 1, &reps),
            sql.find("@b").unwrap()
        );
        assert_eq!(original_offset(3, &reps), 3);
    }

    #[test]
    fn statements_lifting_read_only_are_recognised() {
        assert!(defeats_read_only("BEGIN READ WRITE"));
        assert!(defeats_read_only(
            "start transaction isolation level serializable, read  write"
        ));
        assert!(defeats_read_only(
            "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE"
        ));
        assert!(defeats_read_only("set default_transaction_read_only = off"));
        assert!(defeats_read_only(
            "SELECT set_config('transaction_read_only', 'off', false)"
        ));
        assert!(!defeats_read_only("SELECT read, write FROM t"));
        assert!(!defeats_read_only("BEGIN READ ONLY"));
    }

    #[test]
    fn a_backslash_escaped_quote_in_an_e_string_does_not_end_it() {
        let names = vec!["@p0".to_string()];
        assert_eq!(
            rewrite_named(r"SELECT E'it\'s @p0', @p0", &names),
            r"SELECT E'it\'s @p0', $1"
        );
        // A call after such a literal is still seen, so the statement is not cut short.
        assert!(!is_plain_read(r"SELECT E'it\'s', write_audit(1)"));
        // Outside an E'' string a backslash is an ordinary character.
        assert_eq!(
            rewrite_named(r"SELECT 'a\', @p0", &names),
            r"SELECT 'a\', $1"
        );
    }

    #[test]
    fn undecodable_columns_are_rendered_as_text_by_the_server() {
        let wrapped = text_rendering(
            "SELECT oid::regclass, relname FROM pg_class; -- done",
            &[("oid", true), ("rel\"name", false)],
        )
        .unwrap();
        assert_eq!(
            wrapped,
            "WITH ggs_text(c1, c2) AS (\nSELECT oid::regclass, relname FROM pg_class\n) \
             SELECT c1::text AS \"oid\", c2 AS \"rel\"\"name\" FROM ggs_text"
        );
        assert!(text_rendering("FETCH FORWARD 10 FROM c", &[("a", true)]).is_none());
        assert!(text_rendering("SHOW search_path", &[("a", true)]).is_none());
        assert!(text_rendering("INSERT INTO t VALUES (1) RETURNING p", &[("p", true)]).is_some());
        // A data-modifying WITH must stay at the top level: never wrapped.
        assert!(
            text_rendering(
                "WITH d AS (DELETE FROM t RETURNING ctid) SELECT * FROM d",
                &[("ctid", true)]
            )
            .is_none()
        );
    }

    #[test]
    fn parameters_are_inlined_as_literals_for_the_simple_protocol() {
        use gogosql_abstractions::Value;
        let names = vec!["@a".to_string(), "@b".to_string()];
        let (inlined, replacements) = inline_named(
            "SELECT @a, '@a', @b, x",
            &names,
            &[
                crate::value::PgParam(Value::Text("it's".into())),
                crate::value::PgParam(Value::Null),
            ],
        );
        assert_eq!(inlined, "SELECT 'it''s', '@a', NULL, x");
        // An error the server reports at `x` points at `x` in what the user wrote.
        let at_x = inlined.find(", x").unwrap() + 2;
        assert_eq!(original_offset(at_x, &replacements), 21);
    }

    #[test]
    fn several_statements_are_told_apart_from_a_trailing_semicolon() {
        assert!(has_several_statements("SELECT 1; SELECT 2"));
        assert!(!has_several_statements("SELECT 1; -- done"));
        assert!(!has_several_statements("SELECT ';' || $$;$$"));
    }

    #[test]
    fn leaves_unknown_names_and_longer_words_alone() {
        let names = vec!["@p1".to_string()];
        assert_eq!(
            rewrite_named("SELECT @p10, @p1, @other", &names),
            "SELECT @p10, $1, @other"
        );
    }
}
