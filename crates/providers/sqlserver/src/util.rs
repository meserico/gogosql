//! Reading catalogue cells whatever shape the wire gave them.

use gogosql_abstractions::Value;

/// The cell as text; `None` for a null or an empty string.
pub fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::to_invariant_string)
        .filter(|s| !s.is_empty())
}

/// The cell as a whole number, from whichever numeric type the catalogue used.
pub fn int(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Int(i) => Some(*i),
        Value::UInt(u) => i64::try_from(*u).ok(),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Float(f) => Some(*f as i64),
        Value::Decimal(d) | Value::Text(d) => {
            let d = d.trim();
            d.parse::<i64>()
                .ok()
                .or_else(|| d.split('.').next().and_then(|w| w.parse().ok()))
        }
        _ => None,
    }
}

/// The cell as a flag: a bit, a non-zero number, or `YES`/`Y`/`TRUE`.
pub fn flag(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Text(t)) => matches!(
            t.trim().to_ascii_uppercase().as_str(),
            "YES" | "Y" | "TRUE" | "1"
        ),
        other => int(other).is_some_and(|i| i != 0),
    }
}
