//! Finding a text anywhere in a table's rows: the one filter shared by the interface's data
//! search and the MCP `search_data` tool. Every column that can hold text is read as text by the
//! dialect (**Template Method**: `Dialect::cast_to_text`, `case_fold`, `like_wildcards` are the
//! engine hooks), so a uuid or a number column never breaks the statement, and the wildcards of
//! the text are escaped with a stated `ESCAPE` clause, so `50%` matches literally.

use gogosql_abstractions::ColumnDefinition;
use gogosql_sql::Dialect;

/// The LIKE operand finding `text` anywhere in a value: its wildcards and the escape character
/// escaped with `!` (never a backslash, a string escape on some engines), the literal spelled by
/// the dialect, and the `ESCAPE` clause stated. Lower-cased when the search ignores case.
pub fn contains_pattern(dialect: &dyn Dialect, text: &str, match_case: bool) -> String {
    const ESCAPE: char = '!';
    let wildcards = dialect.like_wildcards();
    let mut raw = String::with_capacity(text.len() + 4);
    raw.push('%');
    for c in text.chars() {
        if c == ESCAPE || wildcards.contains(c) {
            raw.push(ESCAPE);
        }
        raw.push(c);
    }
    raw.push('%');
    if !match_case {
        raw = dialect.case_fold_text(&raw);
    }
    format!(
        "{} ESCAPE {}",
        dialect.escape_literal(&raw),
        dialect.escape_literal("!")
    )
}

/// The test finding `pattern` in one column: the column read as text by the dialect, its case
/// folded the way the pattern was when the search ignores case.
pub fn column_condition(
    dialect: &dyn Dialect,
    column: &str,
    pattern: &str,
    match_case: bool,
) -> String {
    let cast = dialect.cast_to_text(&dialect.quote_identifier(column));
    if match_case {
        format!("{cast} LIKE {pattern}")
    } else {
        format!("{} LIKE {pattern}", dialect.case_fold(&cast))
    }
}

/// The one "find this text in a table" filter, shared by the data search and the MCP
/// `search_data` tool: every column that is not binary, read as text by the dialect, tested
/// against `pattern` (from [`contains_pattern`]). `None` when no column can hold text.
pub fn table_text_filter(
    dialect: &dyn Dialect,
    columns: &[ColumnDefinition],
    pattern: &str,
    match_case: bool,
) -> Option<String> {
    let conditions: Vec<String> = columns
        .iter()
        .filter(|c| !is_binary(&c.type_name))
        .map(|c| column_condition(dialect, &c.name, pattern, match_case))
        .collect();
    (!conditions.is_empty()).then(|| conditions.join(" OR "))
}

pub fn is_binary(type_name: &str) -> bool {
    let t = type_name.to_ascii_lowercase();
    [
        "blob",
        "binary",
        "bytea",
        "image",
        "raw",
        "geometry",
        "geography",
        "hierarchyid",
        "xml",
        "json",
    ]
    .iter()
    .any(|b| t.contains(b))
        || t == "bit"
}
