//! Named parameters. The rest of the application writes a placeholder as `@name` (the dialect's
//! `parameter_reference`), as Npgsql accepted; the wire protocol knows only `$n`, so the names are
//! rewritten here, outside strings, quoted identifiers, comments and dollar-quoted bodies.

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
    let mut replacements = Vec::new();
    if names.is_empty() {
        return (sql.to_string(), replacements);
    }
    let bare: Vec<&str> = names.iter().map(|n| bare_name(n)).collect();
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    let mut copied = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'\'' | b'"' => {
                i = skip_quoted(bytes, i, c);
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = skip_block_comment(bytes, i);
            }
            b'$' => {
                i = skip_dollar_quote(sql, i);
            }
            b'@' if i == 0 || (bytes[i - 1] != b'@' && !is_ident(bytes[i - 1])) => {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && is_ident(bytes[end]) {
                    end += 1;
                }
                let word = &sql[start..end];
                if let Some(index) = bare
                    .iter()
                    .position(|n| !n.is_empty() && n.eq_ignore_ascii_case(word))
                {
                    out.push_str(&sql[copied..i]);
                    let out_start = out.len();
                    out.push_str(&format!("${}", index + 1));
                    replacements.push(Replacement {
                        out_start,
                        out_end: out.len(),
                        orig_start: i,
                        orig_end: end,
                    });
                    copied = end;
                }
                i = end.max(i + 1);
            }
            _ => i += 1,
        }
    }
    out.push_str(&sql[copied..]);
    (out, replacements)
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
    let bytes = sql.as_bytes();
    let mut i = 0;
    let mut last_word: Option<(usize, usize, bool)> = None; // (start, end, quoted)
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'\'' => {
                i = skip_quoted(bytes, i, c);
                last_word = None;
            }
            b'"' => {
                let end = skip_quoted(bytes, i, c);
                last_word = Some((i, end, true));
                i = end;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = skip_block_comment(bytes, i),
            b'$' => {
                let next = skip_dollar_quote(sql, i);
                if next > i + 1 {
                    last_word = None;
                }
                i = next;
            }
            b'(' => {
                if let Some((start, end, quoted)) = last_word
                    && (quoted
                        || !READS
                            .iter()
                            .any(|k| k.eq_ignore_ascii_case(&sql[start..end])))
                {
                    return true;
                }
                last_word = None;
                i += 1;
            }
            _ if c.is_ascii_whitespace() => i += 1,
            _ if is_ident(c) => {
                let start = i;
                while i < bytes.len() && (is_ident(bytes[i]) || bytes[i] == b'$') {
                    i += 1;
                }
                last_word = Some((start, i, false));
            }
            _ => {
                last_word = None;
                i += 1;
            }
        }
    }
    false
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

fn skip_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_block_comment(bytes: &[u8], start: usize) -> usize {
    let mut depth = 0usize;
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    bytes.len()
}

/// Skips `$tag$ … $tag$`; a `$` that does not open a tag (`$1`) is a single character.
fn skip_dollar_quote(sql: &str, start: usize) -> usize {
    let bytes = sql.as_bytes();
    let mut end = start + 1;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphabetic()
            || bytes[end] == b'_'
            || (end > start + 1 && bytes[end].is_ascii_digit()))
    {
        end += 1;
    }
    if bytes.get(end) != Some(&b'$') || (start > 0 && is_ident(bytes[start - 1])) {
        return start + 1;
    }
    let tag = &sql[start..=end];
    match sql[end + 1..].find(tag) {
        Some(p) => end + 1 + p + tag.len(),
        None => bytes.len(),
    }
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
    fn leaves_unknown_names_and_longer_words_alone() {
        let names = vec!["@p1".to_string()];
        assert_eq!(
            rewrite_named("SELECT @p10, @p1, @other", &names),
            "SELECT @p10, $1, @other"
        );
    }
}
