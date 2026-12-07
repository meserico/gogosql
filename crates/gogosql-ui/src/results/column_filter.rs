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

fn parse_like(value: &str, pattern: &str) -> bool {
    // SQL LIKE: % any run, _ one character; case-insensitive as most collations are.
    fn go(v: &[char], p: &[char]) -> bool {
        match p.first() {
            None => v.is_empty(),
            Some('%') => (0..=v.len()).any(|i| go(&v[i..], &p[1..])),
            Some('_') => !v.is_empty() && go(&v[1..], &p[1..]),
            Some(c) => v.first().is_some_and(|x| x == c) && go(&v[1..], &p[1..]),
        }
    }
    let v: Vec<char> = value.to_lowercase().chars().collect();
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    go(&v, &p)
}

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

impl Condition {
    /// Whether a cell passes.
    pub fn matches(&self, cell: &Value) -> bool {
        use std::cmp::Ordering::*;
        let text = || full_text(cell).unwrap_or_default().to_lowercase();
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
            Operator::In => list(&self.value).iter().any(|v| cmp(cell, v) == Equal),
            Operator::NotIn => !list(&self.value).iter().any(|v| cmp(cell, v) == Equal),
            Operator::Between => {
                cmp(cell, &self.value) != Less && cmp(cell, &self.value2) != Greater
            }
            Operator::Like => parse_like(&text(), &self.value),
            Operator::Contains => text().contains(&self.value.to_lowercase()),
            Operator::StartsWith => text().starts_with(&self.value.to_lowercase()),
            Operator::EndsWith => text().ends_with(&self.value.to_lowercase()),
        }
    }

    /// The condition as SQL on `column` (already quoted).
    pub fn sql(&self, column: &str, numeric: bool, dialect: Option<&dyn Dialect>) -> String {
        let lit = |v: &str| {
            if numeric && v.trim().parse::<f64>().is_ok() {
                v.trim().to_string()
            } else {
                let escaped = match dialect {
                    Some(d) => d.escape_literal(v),
                    None => v.replace('\'', "''"),
                };
                format!("'{escaped}'")
            }
        };
        let like = |pattern: String| {
            let escaped = match dialect {
                Some(d) => d.escape_literal(&pattern),
                None => pattern.replace('\'', "''"),
            };
            format!("{column} LIKE '{escaped}'")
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
            Operator::Like => like(self.value.clone()),
            Operator::Contains => like(format!("%{}%", self.value)),
            Operator::StartsWith => like(format!("{}%", self.value)),
            Operator::EndsWith => like(format!("%{}", self.value)),
            Operator::IsNull => format!("{column} IS NULL"),
            Operator::IsNotNull => format!("{column} IS NOT NULL"),
        }
    }
}

impl ColumnFilter {
    pub fn is_active(&self) -> bool {
        self.conditions.iter().any(|c| c.enabled)
    }

    /// Whether a row passes.
    pub fn matches(&self, row: impl Fn(usize) -> Value) -> bool {
        let active: Vec<&Condition> = self.conditions.iter().filter(|c| c.enabled).collect();
        if active.is_empty() {
            return true;
        }
        let test = |c: &&Condition| c.matches(&row(c.column));
        if self.any {
            active.iter().any(test)
        } else {
            active.iter().all(test)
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
            "a LIKE '%o''k%'"
        );
    }
}
