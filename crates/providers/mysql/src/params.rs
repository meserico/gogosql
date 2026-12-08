//! Named parameters. The rest of the application writes a placeholder as `@name` (the dialect's
//! `parameter_reference`), as saved scripts use it; the binary protocol knows only `?`, so each
//! bound name is rewritten here into a positional marker, outside strings, quoted identifiers
//! and comments. A `@name` that names no bound parameter is a user variable and is left alone.

/// Strips the sigil a binding name may carry, leaving the bare name.
pub fn bare_name(name: &str) -> &str {
    name.strip_prefix(['@', ':', '?']).unwrap_or(name)
}

/// Rewrites bound `@name`s into `?` and returns the parameter index each `?` stands for, in
/// order (a name used twice is bound twice).
pub fn rewrite_named(sql: &str, names: &[String]) -> (String, Vec<usize>) {
    if names.is_empty() {
        return (sql.to_string(), Vec::new());
    }
    let bare: Vec<&str> = names.iter().map(|n| bare_name(n)).collect();
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut order = Vec::new();
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            q @ (b'\'' | b'"' | b'`') => i = skip_quoted(bytes, i, q),
            b'-' if starts_dash_comment(&bytes[i..]) => i = skip_line(bytes, i),
            b'#' => i = skip_line(bytes, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = sql[i + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |p| i + 2 + p + 2);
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
                    out.push('?');
                    order.push(index);
                    copied = end;
                }
                i = end.max(i + 1);
            }
            _ => i += 1,
        }
    }
    out.push_str(&sql[copied..]);
    (out, order)
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

fn skip_line(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

/// Skips a quoted run; a backslash escapes the next character in strings (the default mode; a
/// session without backslash escapes binds no parameters through text the user typed).
fn skip_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && quote != b'`' {
            i += 2;
            continue;
        }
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

/// Whether a statement only reads, so stopping it once enough rows have arrived loses nothing.
///
/// Conservative: a SELECT may call a stored function that writes, and killing it half way
/// would leave that work half done, so any call other than a known built-in that cannot write
/// makes the statement not a plain read. Text with more than one statement is not one either:
/// the kill would reach the statements after it.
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
        && !words
            .iter()
            .any(|w| matches!(*w, "INSERT" | "UPDATE" | "DELETE" | "INTO" | "CALL" | "FOR"))
        && !calls_unknown_function(&upper)
        && is_single_statement(sql)
}

/// Words that may stand before a parenthesis without being a call that could write: keywords
/// and built-in functions.
const SAFE_BEFORE_PAREN: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "IN",
    "EXISTS",
    "ANY",
    "ALL",
    "SOME",
    "AS",
    "ON",
    "USING",
    "JOIN",
    "VALUES",
    "ROW",
    "OVER",
    "PARTITION",
    "BY",
    "HAVING",
    "UNION",
    "EXCEPT",
    "INTERSECT",
    "WITH",
    "RECURSIVE",
    "LATERAL",
    "TABLE",
    "WHEN",
    "THEN",
    "ELSE",
    "CASE",
    "IS",
    "LIKE",
    "BETWEEN",
    "COUNT",
    "SUM",
    "MIN",
    "MAX",
    "AVG",
    "GROUP_CONCAT",
    "CAST",
    "CONVERT",
    "COALESCE",
    "IFNULL",
    "NULLIF",
    "IF",
    "CONCAT",
    "CONCAT_WS",
    "LOWER",
    "UPPER",
    "LENGTH",
    "CHAR_LENGTH",
    "SUBSTRING",
    "SUBSTR",
    "TRIM",
    "REPLACE",
    "ROUND",
    "FLOOR",
    "CEIL",
    "CEILING",
    "ABS",
    "NOW",
    "CURDATE",
    "CURTIME",
    "DATE",
    "YEAR",
    "MONTH",
    "DAY",
    "DATE_FORMAT",
    "DATEDIFF",
    "ROW_NUMBER",
    "RANK",
    "DENSE_RANK",
    "LAG",
    "LEAD",
    "JSON_EXTRACT",
    "JSON_OBJECT",
    "JSON_ARRAY",
    "DECIMAL",
    "CHAR",
    "VARCHAR",
    "INTERVAL",
    "LIMIT",
];

fn calls_unknown_function(upper: &str) -> bool {
    let bytes = upper.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            // The word before the parenthesis, past spaces and a closing backtick.
            let mut end = i;
            while end > 0 && (bytes[end - 1].is_ascii_whitespace() || bytes[end - 1] == b'`') {
                end -= 1;
            }
            let mut start = end;
            while start > 0 && is_ident(bytes[start - 1]) {
                start -= 1;
            }
            let word = &upper[start..end];
            let qualified = start > 0 && matches!(bytes[start - 1], b'.' | b'`');
            if !word.is_empty() && (qualified || !SAFE_BEFORE_PAREN.contains(&word)) {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Whether a statement is DDL that may change a table's key (the cached key sizes are then
/// forgotten).
pub fn changes_schema(sql: &str) -> bool {
    first_word(sql).is_some_and(|w| {
        ["ALTER", "CREATE", "DROP", "RENAME"]
            .iter()
            .any(|k| w.eq_ignore_ascii_case(k))
    })
}

/// The first word of a statement, past leading space and comments.
fn first_word(sql: &str) -> Option<&str> {
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b if b.is_ascii_whitespace() => i += 1,
            b'-' if starts_dash_comment(&bytes[i..]) => i = skip_line(bytes, i),
            b'#' => i = skip_line(bytes, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = sql[i + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |p| i + 2 + p + 2);
            }
            _ => break,
        }
    }
    let rest = &sql[i..];
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

/// Whether the text holds one statement, a trailing semicolon aside.
pub fn is_single_statement(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            q @ (b'\'' | b'"' | b'`') => i = skip_quoted(bytes, i, q),
            b'-' if starts_dash_comment(&bytes[i..]) => i = skip_line(bytes, i),
            b'#' => i = skip_line(bytes, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = sql[i + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |p| i + 2 + p + 2);
            }
            b';' => {
                return sql[i + 1..]
                    .trim_matches(|c: char| c == ';' || c.is_whitespace())
                    .is_empty();
            }
            _ => i += 1,
        }
    }
    true
}

/// Whether `rest` starts a `-- ` line comment. MySQL needs whitespace (or the end of input)
/// after the two dashes: `x--y` is an expression, not a comment. Shared by every lexer of the
/// crate so they cannot drift apart.
pub(crate) fn starts_dash_comment(rest: &[u8]) -> bool {
    rest.starts_with(b"--") && rest.get(2).is_none_or(|c| c.is_ascii_whitespace())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ddl_is_recognised_past_comments() {
        assert!(changes_schema("ALTER TABLE t DROP PRIMARY KEY"));
        assert!(changes_schema("  /* x */ -- y\n drop table t"));
        assert!(changes_schema("# note\nRENAME TABLE a TO b"));
        assert!(!changes_schema("SELECT 1"));
        assert!(!changes_schema("ALTERNATE"));
        assert!(!changes_schema(""));
    }

    #[test]
    fn bound_names_become_positional_markers() {
        let names = vec!["@p0".to_string(), "@p1".to_string()];
        let (sql, order) = rewrite_named(
            "SELECT * FROM t WHERE a = @p1 AND b = @p0 OR c = @p1",
            &names,
        );
        assert_eq!(sql, "SELECT * FROM t WHERE a = ? AND b = ? OR c = ?");
        assert_eq!(order, vec![1, 0, 1]);
    }

    #[test]
    fn strings_comments_user_and_system_variables_are_left_alone() {
        let names = vec!["@p0".to_string()];
        let (sql, order) = rewrite_named(
            "SELECT '@p0', 'it\\'s @p0', `@p0`, @@p0, @other # @p0\n, @p0 -- @p0",
            &names,
        );
        assert_eq!(
            sql,
            "SELECT '@p0', 'it\\'s @p0', `@p0`, @@p0, @other # @p0\n, ? -- @p0"
        );
        assert_eq!(order, vec![0]);
    }

    #[test]
    fn only_plain_reads_may_be_cut_short() {
        assert!(is_plain_read("select * from t"));
        assert!(!is_plain_read("SELECT * FROM t FOR UPDATE"));
        assert!(!is_plain_read("SELECT 1 INTO @x"));
        assert!(is_plain_read(
            "SELECT COUNT(*), MAX(a) FROM t WHERE b IN (1, 2);"
        ));
        assert!(!is_plain_read("SELECT audit_and_return(id) FROM t"));
        assert!(!is_plain_read("SELECT db.f (id) FROM t"));
        assert!(!is_plain_read("SELECT `f`(id) FROM t"));
        assert!(!is_plain_read("SELECT * FROM t; SELECT * FROM u"));
        assert!(is_plain_read("SELECT ';' FROM t -- ; x"));
    }
}
