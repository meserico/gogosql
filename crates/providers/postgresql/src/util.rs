//! Small readers for catalogue rows, which arrive as [`Value`]s through the driver.

use gogosql_abstractions::{GgsResult, Value};
use gogosql_data::DriverConnection;

/// One catalogue row.
pub struct Row(pub Vec<Value>);

impl Row {
    /// The cell as text; NULL reads as empty.
    pub fn text(&self, i: usize) -> String {
        self.0
            .get(i)
            .and_then(Value::to_invariant_string)
            .unwrap_or_default()
    }
    /// The cell as text, or `None` when NULL.
    pub fn opt_text(&self, i: usize) -> Option<String> {
        self.0.get(i).and_then(Value::to_invariant_string)
    }
    pub fn is_null(&self, i: usize) -> bool {
        self.0.get(i).is_none_or(Value::is_null)
    }
    pub fn flag(&self, i: usize) -> bool {
        match self.0.get(i) {
            Some(Value::Bool(b)) => *b,
            Some(Value::Int(n)) => *n != 0,
            Some(Value::UInt(n)) => *n != 0,
            Some(Value::Text(s)) => matches!(s.as_str(), "t" | "true" | "1" | "YES" | "yes"),
            _ => false,
        }
    }
    pub fn int(&self, i: usize) -> Option<i64> {
        match self.0.get(i) {
            Some(Value::Int(n)) => Some(*n),
            Some(Value::UInt(n)) => i64::try_from(*n).ok(),
            Some(Value::Decimal(s) | Value::Text(s)) => s.parse().ok(),
            Some(Value::Float(f)) => Some(*f as i64),
            _ => None,
        }
    }
}

/// Runs a catalogue query with positional `@p0…` parameters.
pub fn query(conn: &mut dyn DriverConnection, sql: &str, args: &[&str]) -> GgsResult<Vec<Row>> {
    let params: Vec<(String, Value)> = args
        .iter()
        .enumerate()
        .map(|(i, a)| (format!("@p{i}"), Value::Text((*a).to_string())))
        .collect();
    let (_, rows) = conn.query(sql, &params)?;
    Ok(rows.into_iter().map(Row).collect())
}
