//! Per-column filters with several conditions joined by AND or OR: =, ≠, <, ≤, >, ≥, IN, BETWEEN, LIKE, contains, starts/ends with, NULL.
//! The grid evaluates them on the rows it has; the same conditions are written as a WHERE
//! clause for the SQL preview and for the data editor, and can be saved per table.
//!
//! One rule owns case: on a text column every test (=, ≠, <, >, IN, BETWEEN, LIKE, contains,
//! starts/ends with) ignores case, in the grid and in the SQL (`LOWER` of both sides); numbers
//! compare as numbers; any other column (dates, times, …) compares its text exactly.

use super::aggregates::number;
use super::copy::full_text;
use crate::i18n::t;
use crate::workbench::prefs::{SavedCondition, SavedFilter};
use gogosql_abstractions::{ResultColumn, Value, ValueKind};
use gogosql_sql::Dialect;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operator {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    NotIn,
    Between,
    Like,
    Contains,
    StartsWith,
    EndsWith,
    IsNull,
    IsNotNull,
}

impl Operator {
    pub const ALL: [Operator; 15] = [
        Self::Eq,
        Self::Ne,
        Self::Lt,
        Self::Le,
        Self::Gt,
        Self::Ge,
        Self::In,
        Self::NotIn,
        Self::Between,
        Self::Like,
        Self::Contains,
        Self::StartsWith,
        Self::EndsWith,
        Self::IsNull,
        Self::IsNotNull,
    ];

    pub fn symbol(self) -> String {
        match self {
            Self::Eq => "=".into(),
            Self::Ne => "≠".into(),
            Self::Lt => "<".into(),
            Self::Le => "≤".into(),
            Self::Gt => ">".into(),
            Self::Ge => "≥".into(),
            Self::In => "IN".into(),
            Self::NotIn => "NOT IN".into(),
            Self::Between => "BETWEEN".into(),
            Self::Like => "LIKE".into(),
            Self::Contains => t("Filter_Contains").to_string(),
            Self::StartsWith => t("Filter_StartsWith").to_string(),
            Self::EndsWith => t("Filter_EndsWith").to_string(),
            Self::IsNull => "IS NULL".into(),
            Self::IsNotNull => "IS NOT NULL".into(),
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Ne => "ne",
            Self::Lt => "lt",
            Self::Le => "le",
            Self::Gt => "gt",
            Self::Ge => "ge",
            Self::In => "in",
            Self::NotIn => "notin",
            Self::Between => "between",
            Self::Like => "like",
            Self::Contains => "contains",
            Self::StartsWith => "starts",
            Self::EndsWith => "ends",
            Self::IsNull => "null",
            Self::IsNotNull => "notnull",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|o| o.key() == key)
    }

    pub fn takes_value(self) -> bool {
        !matches!(self, Self::IsNull | Self::IsNotNull)
    }
}

impl Condition {
    /// Whether the condition filters: it is enabled and, when its operator takes a value, one
    /// was typed. A condition just added (no value yet) changes nothing until it has one.
    pub fn is_applied(&self) -> bool {
        self.enabled && (!self.operator.takes_value() || !self.value.trim().is_empty())
    }
}

/// One condition.
#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    pub column: usize,
    pub operator: Operator,
    pub value: String,
    /// The upper bound of BETWEEN.
    pub value2: String,
    pub enabled: bool,
}

/// The conditions of a grid.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ColumnFilter {
    pub conditions: Vec<Condition>,
    /// OR instead of AND.
    pub any: bool,
}

/// SQL LIKE on an already lowercased value and pattern: `%` any run, `_` one character.
/// Greedy with a single backtrack point, so it runs in O(value × pattern) whatever the
/// pattern, with no allocation.
fn like_match(value: &str, pattern: &[char]) -> bool {
    let (mut vi, mut pi) = (0usize, 0usize);
    // The pattern position after the last `%` and the value position it was tried at.
    let mut star: Option<(usize, usize)> = None;
    while let Some(c) = value[vi..].chars().next() {
        match pattern.get(pi) {
            Some('%') => {
                star = Some((pi + 1, vi));
                pi += 1;
                continue;
            }
            Some('_') => {
                vi += c.len_utf8();
                pi += 1;
                continue;
            }
            Some(&x) if x == c => {
                vi += c.len_utf8();
                pi += 1;
                continue;
            }
            _ => {}
        }
        let Some((sp, sv)) = star else {
            return false;
        };
        let skipped = value[sv..].chars().next().map_or(1, char::len_utf8);
        star = Some((sp, sv + skipped));
        pi = sp;
        vi = sv + skipped;
    }
    pattern[pi..].iter().all(|&c| c == '%')
}

/// Escapes the LIKE wildcards of a literal text (`wildcards`, the engine's) with [`LIKE_ESCAPE`].
fn escape_like(text: &str, wildcards: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for c in text.chars() {
        if c == LIKE_ESCAPE || wildcards.contains(c) {
            out.push(LIKE_ESCAPE);
        }
        out.push(c);
    }
    out
}

/// The escape character of the LIKE patterns written for contains / starts / ends with. Not a
/// backslash, which some engines also treat as a string escape.
const LIKE_ESCAPE: char = '!';

/// The number a typed text is, when it is a plain finite number (`12`, `-3.5`, `1e3`): `inf`,
/// `NaN` and the like parse as `f64` but are not numbers SQL can take unquoted.
fn numeric_literal(text: &str) -> Option<f64> {
    let t = text.trim();
    let plain = !t.is_empty()
        && t.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E'))
        && t.chars().any(|c| c.is_ascii_digit());
    t.parse::<f64>().ok().filter(|n| plain && n.is_finite())
}

/// Compares a cell with a typed text under the module's case rule.
fn cmp(cell: &Value, text: &str) -> std::cmp::Ordering {
    let is_number = matches!(
        cell,
        Value::Int(_) | Value::UInt(_) | Value::Float(_) | Value::Decimal(_)
    );
    if is_number && let (Some(a), Some(b)) = (number(cell), numeric_literal(text)) {
        return a.total_cmp(&b);
    }
    let a = full_text(cell).unwrap_or_default();
    if matches!(cell, Value::Text(_)) {
        a.to_lowercase().cmp(&text.to_lowercase())
    } else {
        a.as_str().cmp(text)
    }
}

/// The items of an IN list: separated by commas, each one plain (trimmed) or quoted with `'`
/// (`''` inside for a quote), so a value holding a comma survives. [`join_list`] writes them.
pub fn list(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        let Some(&first) = chars.peek() else { break };
        let mut item = String::new();
        if first == '\'' {
            chars.next();
            while let Some(c) = chars.next() {
                if c == '\'' {
                    if chars.next_if_eq(&'\'').is_some() {
                        item.push('\'');
                    } else {
                        break;
                    }
                } else {
                    item.push(c);
                }
            }
            // Anything up to the next comma after the closing quote is ignored.
            for c in chars.by_ref() {
                if c == ',' {
                    break;
                }
            }
            out.push(item);
        } else {
            for c in chars.by_ref() {
                if c == ',' {
                    break;
                }
                item.push(c);
            }
            let item = item.trim();
            if !item.is_empty() {
                out.push(item.to_string());
            }
        }
    }
    out
}

/// Writes values as an IN list [`list`] reads back exactly: plain when they hold no comma,
/// quote or edge space, quoted otherwise.
pub fn join_list<S: AsRef<str>>(values: &[S]) -> String {
    values
        .iter()
        .map(|v| {
            let v = v.as_ref();
            if v.is_empty() || v.contains([',', '\'']) || v.trim() != v {
                format!("'{}'", v.replace('\'', "''"))
            } else {
                v.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// What a condition needs at every row, worked out once when the filter is applied: the
/// lowercased text, the LIKE pattern as characters, the IN list.
enum Prepared {
    None,
    Lower(String),
    Like(Vec<char>),
    List(Vec<String>),
}

impl Condition {
    fn prepare(&self) -> Prepared {
        match self.operator {
            Operator::Like => Prepared::Like(self.value.to_lowercase().chars().collect()),
            Operator::Contains | Operator::StartsWith | Operator::EndsWith => {
                Prepared::Lower(self.value.to_lowercase())
            }
            Operator::In | Operator::NotIn => Prepared::List(list(&self.value)),
            _ => Prepared::None,
        }
    }

    /// Whether a cell passes, under the module's case rule (as the SQL written from it).
    pub fn matches(&self, cell: &Value) -> bool {
        self.matches_prepared(&self.prepare(), cell)
    }

    fn matches_prepared(&self, prepared: &Prepared, cell: &Value) -> bool {
        use std::cmp::Ordering::*;
        let text = || full_text(cell).unwrap_or_default().to_lowercase();
        let lower = || match prepared {
            Prepared::Lower(s) => s.as_str(),
            _ => "",
        };
        let in_list = || match prepared {
            Prepared::List(items) => items.iter().any(|v| cmp(cell, v) == Equal),
            _ => false,
        };
        match self.operator {
            Operator::IsNull => cell.is_null(),
            Operator::IsNotNull => !cell.is_null(),
            _ if cell.is_null() => false,
            Operator::Eq => cmp(cell, &self.value) == Equal,
            Operator::Ne => cmp(cell, &self.value) != Equal,
            Operator::Lt => cmp(cell, &self.value) == Less,
            Operator::Le => cmp(cell, &self.value) != Greater,
            Operator::Gt => cmp(cell, &self.value) == Greater,
            Operator::Ge => cmp(cell, &self.value) != Less,
            Operator::In => in_list(),
            Operator::NotIn => !in_list(),
            Operator::Between => {
                cmp(cell, &self.value) != Less && cmp(cell, &self.value2) != Greater
            }
            Operator::Like => match prepared {
                Prepared::Like(p) => like_match(&text(), p),
                _ => false,
            },
            Operator::Contains => text().contains(lower()),
            Operator::StartsWith => text().starts_with(lower()),
            Operator::EndsWith => text().ends_with(lower()),
        }
    }

    /// The condition as SQL on `column` (already quoted) of kind `kind`. Every text literal
    /// goes through one quoting rule (the dialect's when given). On a text column every test
    /// compares `LOWER` of both sides, so the server returns the rows the grid's
    /// case-insensitive test kept. The text tests (LIKE, contains, starts and ends with) read a
    /// column of another type as text through the dialect's cast first, as the grid does.
    pub fn sql(&self, column: &str, kind: ValueKind, dialect: Option<&dyn Dialect>) -> String {
        let quote = |v: &str| match dialect {
            Some(d) => d.escape_literal(v),
            None => format!("'{}'", v.replace('\'', "''")),
        };
        let lit = |v: &str| {
            if kind.is_numeric() && numeric_literal(v).is_some() {
                v.trim().to_string()
            } else if kind == ValueKind::Text {
                format!("LOWER({})", quote(v))
            } else {
                quote(v)
            }
        };
        let plain_column = column;
        let compared = if kind == ValueKind::Text {
            format!("LOWER({column})")
        } else {
            column.to_string()
        };
        let column = compared.as_str();
        let as_text = if kind == ValueKind::Text {
            plain_column.to_string()
        } else {
            match dialect {
                Some(d) => d.cast_to_text(plain_column),
                None => gogosql_sql::dialect::ansi_cast_to_text(plain_column),
            }
        };
        let like = |pattern: &str| format!("LOWER({as_text}) LIKE LOWER({})", quote(pattern));
        let like_text = |prefix: &str, suffix: &str| {
            format!(
                "LOWER({as_text}) LIKE LOWER({}) ESCAPE {}",
                quote(&format!(
                    "{prefix}{}{suffix}",
                    escape_like(&self.value, dialect.map_or("%_", |d| d.like_wildcards()))
                )),
                quote(LIKE_ESCAPE.encode_utf8(&mut [0; 4]))
            )
        };
        match self.operator {
            Operator::Eq => format!("{column} = {}", lit(&self.value)),
            Operator::Ne => format!("{column} <> {}", lit(&self.value)),
            Operator::Lt => format!("{column} < {}", lit(&self.value)),
            Operator::Le => format!("{column} <= {}", lit(&self.value)),
            Operator::Gt => format!("{column} > {}", lit(&self.value)),
            Operator::Ge => format!("{column} >= {}", lit(&self.value)),
            Operator::In | Operator::NotIn => {
                let items: Vec<String> = list(&self.value).iter().map(|v| lit(v)).collect();
                let not = self.operator == Operator::NotIn;
                // An empty list: nothing is in it, and every value (never NULL) is not in it,
                // as the grid's test says; `IN ()` would be a syntax error.
                if items.is_empty() {
                    return if not {
                        format!("{plain_column} IS NOT NULL")
                    } else {
                        "1 = 0".to_string()
                    };
                }
                let not = if not { "NOT " } else { "" };
                format!("{column} {not}IN ({})", items.join(", "))
            }
            Operator::Between => format!(
                "{column} BETWEEN {} AND {}",
                lit(&self.value),
                lit(&self.value2)
            ),
            Operator::Like => like(&self.value),
            Operator::Contains => like_text("%", "%"),
            Operator::StartsWith => like_text("", "%"),
            Operator::EndsWith => like_text("%", ""),
            Operator::IsNull => format!("{plain_column} IS NULL"),
            Operator::IsNotNull => format!("{plain_column} IS NOT NULL"),
        }
    }
}

/// A filter ready to test many rows: each enabled condition with what it needs prepared once.
pub struct CompiledFilter<'a> {
    any: bool,
    conditions: Vec<(&'a Condition, Prepared)>,
}

impl CompiledFilter<'_> {
    /// Whether a row passes; `row` borrows the cell of a column.
    pub fn matches<'v>(&self, row: impl Fn(usize) -> &'v Value) -> bool {
        if self.conditions.is_empty() {
            return true;
        }
        let test = |(c, p): &(&Condition, Prepared)| c.matches_prepared(p, row(c.column));
        if self.any {
            self.conditions.iter().any(test)
        } else {
            self.conditions.iter().all(test)
        }
    }
}

impl ColumnFilter {
    pub fn is_active(&self) -> bool {
        self.conditions.iter().any(Condition::is_applied)
    }

    /// The filter prepared for testing rows (call once per pass over the rows).
    pub fn compile(&self) -> CompiledFilter<'_> {
        CompiledFilter {
            any: self.any,
            conditions: self
                .conditions
                .iter()
                .filter(|c| c.is_applied())
                .map(|c| (c, c.prepare()))
                .collect(),
        }
    }

    /// The WHERE clause body (without `WHERE`).
    pub fn where_sql(&self, columns: &[ResultColumn], dialect: Option<&dyn Dialect>) -> String {
        let joiner = if self.any { " OR " } else { " AND " };
        self.conditions
            .iter()
            .filter(|c| c.is_applied())
            .filter_map(|c| {
                let column = columns.get(c.column)?;
                let name = match dialect {
                    Some(d) => d.quote_identifier(&column.name),
                    None => gogosql_sql::dialect::ansi_quote_identifier(&column.name),
                };
                Some(c.sql(&name, column.kind, dialect))
            })
            .collect::<Vec<_>>()
            .join(joiner)
    }

    /// The filter as saved in the preferences (by column name, so it survives a reordering).
    pub fn to_saved(&self, name: &str, columns: &[ResultColumn]) -> SavedFilter {
        SavedFilter {
            name: name.to_string(),
            any: self.any,
            conditions: self
                .conditions
                .iter()
                .filter_map(|c| {
                    Some(SavedCondition {
                        column: columns.get(c.column)?.name.clone(),
                        operator: c.operator.key().into(),
                        value: c.value.clone(),
                        value2: c.value2.clone(),
                    })
                })
                .collect(),
        }
    }

    pub fn from_saved(saved: &SavedFilter, columns: &[ResultColumn]) -> Self {
        Self {
            any: saved.any,
            conditions: saved
                .conditions
                .iter()
                .filter_map(|c| {
                    Some(Condition {
                        column: columns
                            .iter()
                            .position(|col| col.name.eq_ignore_ascii_case(&c.column))?,
                        operator: Operator::from_key(&c.operator)?,
                        value: c.value.clone(),
                        value2: c.value2.clone(),
                        enabled: true,
                    })
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cond(op: Operator, v: &str) -> Condition {
        Condition {
            column: 0,
            operator: op,
            value: v.into(),
            value2: "10".into(),
            enabled: true,
        }
    }

    #[test]
    fn a_condition_without_its_value_filters_nothing() {
        let mut f = ColumnFilter::default();
        f.conditions.push(cond(Operator::Eq, ""));
        assert!(!f.is_active());
        assert!(f.compile().matches(|_| &Value::Int(3)));
        assert_eq!(f.where_sql(&[], None), "");
        f.conditions.push(cond(Operator::IsNull, ""));
        assert!(f.is_active());
    }

    #[test]
    fn conditions_test_cells() {
        assert!(cond(Operator::Gt, "2").matches(&Value::Int(3)));
        assert!(cond(Operator::Between, "1").matches(&Value::Int(10)));
        assert!(cond(Operator::Like, "a%c").matches(&Value::Text("ABC".into())));
        assert!(cond(Operator::In, "1, 2").matches(&Value::Int(2)));
        assert!(!cond(Operator::Eq, "x").matches(&Value::Null));
        assert!(cond(Operator::IsNull, "").matches(&Value::Null));
    }

    #[test]
    fn writes_sql() {
        assert_eq!(
            cond(Operator::In, "1,2").sql("\"a\"", ValueKind::Int, None),
            "\"a\" IN (1, 2)"
        );
        assert_eq!(
            cond(Operator::Contains, "o'k").sql("a", ValueKind::Text, None),
            "LOWER(a) LIKE LOWER('%o''k%') ESCAPE '!'"
        );
    }

    #[test]
    fn dialect_literals_are_quoted_once() {
        let dialects: Vec<_> = gogosql_providers::all()
            .iter()
            .map(|p| p.dialect())
            .collect();
        let d = dialects
            .iter()
            .find(|d| d.escape_literal("abc") == "'abc'")
            .expect("a plain dialect");
        assert_eq!(
            cond(Operator::Eq, "abc").sql("\"n\"", ValueKind::Text, Some(d.as_ref())),
            "LOWER(\"n\") = LOWER('abc')"
        );
        assert_eq!(
            cond(Operator::Eq, "x' OR 1=1 --").sql("n", ValueKind::Text, Some(d.as_ref())),
            "LOWER(n) = LOWER('x'' OR 1=1 --')"
        );
        assert_eq!(
            cond(Operator::Like, "a%").sql("n", ValueKind::Text, Some(d.as_ref())),
            "LOWER(n) LIKE LOWER('a%')"
        );
        // An engine with a prefix and an extra wildcard: both kept, the bracket escaped.
        let prefixed = dialects
            .iter()
            .find(|d| d.like_wildcards().contains('['))
            .expect("an engine with bracket wildcards");
        let lit = prefixed.escape_literal("[x");
        assert_eq!(
            cond(Operator::StartsWith, "[x").sql("n", ValueKind::Text, Some(prefixed.as_ref())),
            format!(
                "LOWER(n) LIKE LOWER({}) ESCAPE {}",
                prefixed.escape_literal("![x%"),
                prefixed.escape_literal("!")
            )
        );
        assert!(lit.ends_with("'[x'"));
    }

    #[test]
    fn text_tests_escape_wildcards() {
        assert_eq!(
            cond(Operator::Contains, "50%_!").sql("n", ValueKind::Text, None),
            "LOWER(n) LIKE LOWER('%50!%!_!!%') ESCAPE '!'"
        );
        assert!(!cond(Operator::Contains, "a_b").matches(&Value::Text("axb".into())));
    }

    #[test]
    fn one_case_rule_for_grid_and_sql() {
        // Text: case ignored on both sides.
        assert!(cond(Operator::Eq, "abc").matches(&Value::Text("ABC".into())));
        assert_eq!(
            cond(Operator::In, "a, b").sql("n", ValueKind::Text, None),
            "LOWER(n) IN (LOWER('a'), LOWER('b'))"
        );
        // Other kinds: exact text, no LOWER (it does not exist for dates on every engine).
        let date = Value::Date(chrono::NaiveDate::from_ymd_opt(2024, 1, 2).unwrap());
        assert!(cond(Operator::Eq, "2024-01-02").matches(&date));
        assert!(cond(Operator::Lt, "2024-02-01").matches(&date));
        assert_eq!(
            cond(Operator::Eq, "2024-01-02").sql("d", ValueKind::Date, None),
            "d = '2024-01-02'"
        );
    }

    #[test]
    fn text_tests_on_other_kinds_cast_to_text() {
        for kind in [
            ValueKind::Date,
            ValueKind::Int,
            ValueKind::Float,
            ValueKind::Bool,
        ] {
            let sql = cond(Operator::Contains, "2024").sql("d", kind, None);
            assert!(
                sql.starts_with("LOWER(CAST(d AS VARCHAR(4000))) LIKE"),
                "{kind:?}: {sql}"
            );
            let sql = cond(Operator::Like, "2024%").sql("d", kind, None);
            assert_eq!(sql, "LOWER(CAST(d AS VARCHAR(4000))) LIKE LOWER('2024%')");
        }
        let date = Value::Date(chrono::NaiveDate::from_ymd_opt(2024, 1, 2).unwrap());
        assert!(cond(Operator::Contains, "2024").matches(&date));
    }

    #[test]
    fn empty_in_lists_write_valid_sql() {
        assert_eq!(
            cond(Operator::In, " , ").sql("n", ValueKind::Int, None),
            "1 = 0"
        );
        assert_eq!(
            cond(Operator::NotIn, "").sql("n", ValueKind::Int, None),
            "n IS NOT NULL"
        );
        assert!(!cond(Operator::In, "").matches(&Value::Int(1)));
        assert!(cond(Operator::NotIn, "").matches(&Value::Int(1)));
        assert!(!cond(Operator::NotIn, "").matches(&Value::Null));
    }

    #[test]
    fn preview_quotes_names_with_quotes() {
        let mut f = ColumnFilter::default();
        f.conditions.push(cond(Operator::IsNull, ""));
        let column = ResultColumn {
            ordinal: 0,
            name: "a\"b".into(),
            engine_type_name: "int".into(),
            kind: ValueKind::Int,
            hidden: false,
        };
        assert_eq!(
            f.where_sql(std::slice::from_ref(&column), None),
            "\"a\"\"b\" IS NULL"
        );
    }

    #[test]
    fn non_finite_numbers_are_quoted() {
        assert_eq!(
            cond(Operator::Eq, "inf").sql("n", ValueKind::Int, None),
            "n = 'inf'"
        );
        assert_eq!(
            cond(Operator::Eq, "NaN").sql("n", ValueKind::Float, None),
            "n = 'NaN'"
        );
        assert_eq!(
            cond(Operator::Eq, " 12 ").sql("n", ValueKind::Int, None),
            "n = 12"
        );
    }

    #[test]
    fn in_lists_keep_commas_and_quotes() {
        let values = ["a,b", "it's", " x", "plain", ""];
        let joined = join_list(&values);
        assert_eq!(list(&joined), values.to_vec());
        assert_eq!(list("1, 2 ,3"), vec!["1", "2", "3"]);
        assert!(cond(Operator::In, &joined).matches(&Value::Text("A,B".into())));
    }

    #[test]
    fn like_is_linear_and_handles_wildcards() {
        assert!(like_match("abc", &['%', 'b', '_']));
        assert!(like_match("aé", &['_', 'é']));
        assert!(!like_match("abc", &['a', 'b']));
        assert!(like_match("", &['%', '%']));
        let value = "a".repeat(5000);
        let pattern: Vec<char> = "%a%a%a%a%a%a%a%b".chars().collect();
        assert!(!like_match(&value, &pattern));
    }

    #[test]
    fn compiled_filter_joins_conditions() {
        let mut f = ColumnFilter::default();
        f.conditions.push(cond(Operator::Gt, "2"));
        f.conditions.push(cond(Operator::Lt, "1"));
        let row = [Value::Int(3)];
        assert!(!f.compile().matches(|c| &row[c]));
        f.any = true;
        assert!(f.compile().matches(|c| &row[c]));
    }
}
