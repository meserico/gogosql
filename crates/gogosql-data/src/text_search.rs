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
    let mut raw = like_contains(dialect, text);
    if !match_case {
        raw = dialect.case_fold_text(&raw);
    }
    format!(
        "{} ESCAPE {}",
        dialect.escape_literal(&raw),
        dialect.escape_literal(&LIKE_ESCAPE.to_string())
    )
}

/// The character escaping a wildcard in every pattern the application writes.
pub const LIKE_ESCAPE: char = '!';

/// The bare LIKE pattern finding `text` anywhere: `%`, the text with the dialect's wildcards
/// ([`Dialect::like_wildcards`]) and the escape character escaped by [`LIKE_ESCAPE`], `%`. The
/// one escaping rule shared by the data search and the object search
/// ([`crate::provider::run_find_query`]); the statement states `ESCAPE '!'`.
pub fn like_contains(dialect: &dyn Dialect, text: &str) -> String {
    let wildcards = dialect.like_wildcards();
    let mut raw = String::with_capacity(text.len() + 4);
    raw.push('%');
    for c in text.chars() {
        if c == LIKE_ESCAPE || wildcards.contains(c) {
            raw.push(LIKE_ESCAPE);
        }
        raw.push(c);
    }
    raw.push('%');
    raw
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDialect;

    /// SQL Server's `[` wildcard, for the escaping rule.
    struct Brackets;
    impl Dialect for Brackets {
        fn like_wildcards(&self) -> &'static str {
            "%_["
        }
        fn provider_id(&self) -> gogosql_abstractions::ProviderId {
            TestDialect.provider_id()
        }
        fn splitter_options(&self) -> &gogosql_abstractions::SplitterOptions {
            TestDialect.splitter_options()
        }
        fn keywords(&self) -> &[&'static str] {
            TestDialect.keywords()
        }
        fn ddl(&self) -> &dyn gogosql_sql::DdlGenerator {
            TestDialect.ddl()
        }
    }

    #[test]
    fn typed_wildcards_are_escaped_by_the_dialects_rule() {
        assert_eq!(like_contains(&TestDialect, "order_lines"), "%order!_lines%");
        assert_eq!(like_contains(&TestDialect, "50%!"), "%50!%!!%");
        assert_eq!(like_contains(&TestDialect, "[x]"), "%[x]%");
        assert_eq!(like_contains(&Brackets, "[x]"), "%![x]%");
    }
}
