//! Per-column filters with several conditions joined by AND or OR: =, ≠, <, ≤, >, ≥, IN, BETWEEN, LIKE, contains, starts/ends with, NULL.
//! The grid evaluates them on the rows it has; the same conditions are written as a WHERE
//! clause for the SQL preview and for the data editor, and can be saved per table.

use super::aggregates::number;
use super::copy::full_text;
use super::grid::compare_values;
use crate::i18n::t;
use crate::workbench::prefs::{SavedCondition, SavedFilter};
use gogosql_abstractions::{ResultColumn, Value};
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
            Self::Contains => t("Filter_Contains"),
            Self::StartsWith => t("Filter_StartsWith"),
            Self::EndsWith => t("Filter_EndsWith"),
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

/// The value a typed text means for comparison with `cell`.
fn typed(text: &str, cell: &Value) -> Value {
    match cell {
        Value::Int(_) | Value::UInt(_) | Value::Float(_) | Value::Decimal(_) => text
            .trim()
            .parse::<f64>()
            .map(Value::Float)
            .unwrap_or_else(|_| Value::Text(text.to_string())),
        _ => Value::Text(text.to_string()),
    }
}

fn cmp(cell: &Value, text: &str) -> std::cmp::Ordering {
    let other = typed(text, cell);
    match (number(cell), number(&other)) {
        (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal),
        _ => {
            let a = full_text(cell).unwrap_or_default();
            if matches!(cell, Value::Text(_)) {
                a.to_lowercase().cmp(&text.to_lowercase())
            } else {
                compare_values(cell, &other)
            }
        }
    }
}

fn list(text: &str) -> Vec<String> {
    text.split(',')
        .map(|s| s.trim().trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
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

    /// Whether a cell passes. Text tests ignore case, as the SQL written from them does.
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

    /// The condition as SQL on `column` (already quoted). Every text literal goes through one
    /// quoting rule (the dialect's when given); the text tests compare `LOWER` of both sides,
    /// so the server returns the rows the grid's case-insensitive test kept.
    pub fn sql(&self, column: &str, numeric: bool, dialect: Option<&dyn Dialect>) -> String {
        let quote = |v: &str| match dialect {
            Some(d) => d.escape_literal(v),
            None => format!("'{}'", v.replace('\'', "''")),
        };
        let lit = |v: &str| {
            if numeric && v.trim().parse::<f64>().is_ok() {
                v.trim().to_string()
            } else {
                quote(v)
            }
        };
        let like = |pattern: &str| format!("LOWER({column}) LIKE LOWER({})", quote(pattern));
        let like_text = |prefix: &str, suffix: &str| {
            format!(
                "LOWER({column}) LIKE LOWER({}) ESCAPE {}",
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
                let not = if self.operator == Operator::NotIn {
                    "NOT "
                } else {
                    ""
                };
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
            Operator::IsNull => format!("{column} IS NULL"),
            Operator::IsNotNull => format!("{column} IS NOT NULL"),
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
        self.conditions.iter().any(|c| c.enabled)
    }

    /// The filter prepared for testing rows (call once per pass over the rows).
    pub fn compile(&self) -> CompiledFilter<'_> {
        CompiledFilter {
            any: self.any,
            conditions: self
                .conditions
                .iter()
                .filter(|c| c.enabled)
                .map(|c| (c, c.prepare()))
                .collect(),
        }
    }

    /// The WHERE clause body (without `WHERE`).
    pub fn where_sql(&self, columns: &[ResultColumn], dialect: Option<&dyn Dialect>) -> String {
        let joiner = if self.any { " OR " } else { " AND " };
        self.conditions
            .iter()
            .filter(|c| c.enabled)
            .filter_map(|c| {
                let column = columns.get(c.column)?;
                let name = match dialect {
                    Some(d) => d.quote_identifier(&column.name),
                    None => format!("\"{}\"", column.name),
                };
                Some(c.sql(&name, column.kind.is_numeric(), dialect))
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
            cond(Operator::In, "1,2").sql("\"a\"", true, None),
            "\"a\" IN (1, 2)"
        );
        assert_eq!(
            cond(Operator::Contains, "o'k").sql("a", false, None),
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
            cond(Operator::Eq, "abc").sql("\"n\"", false, Some(d.as_ref())),
            "\"n\" = 'abc'"
        );
        assert_eq!(
            cond(Operator::Eq, "x' OR 1=1 --").sql("n", false, Some(d.as_ref())),
            "n = 'x'' OR 1=1 --'"
        );
        assert_eq!(
            cond(Operator::Like, "a%").sql("n", false, Some(d.as_ref())),
            "LOWER(n) LIKE LOWER('a%')"
        );
        // An engine with a prefix and an extra wildcard: both kept, the bracket escaped.
        let prefixed = dialects
            .iter()
            .find(|d| d.like_wildcards().contains('['))
            .expect("an engine with bracket wildcards");
        let lit = prefixed.escape_literal("[x");
        assert_eq!(
            cond(Operator::StartsWith, "[x").sql("n", false, Some(prefixed.as_ref())),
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
            cond(Operator::Contains, "50%_!").sql("n", false, None),
            "LOWER(n) LIKE LOWER('%50!%!_!!%') ESCAPE '!'"
        );
        assert!(!cond(Operator::Contains, "a_b").matches(&Value::Text("axb".into())));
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
