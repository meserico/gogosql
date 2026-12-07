//! Aggregates of the selected cells: count,
//! distinct, NULLs, and for numbers sum, average, minimum, maximum and median.

use super::copy::display;
use super::grid::compare_values;
use gogosql_abstractions::Value;
use std::collections::HashSet;

/// One value as the distinct count tells values apart.
#[derive(Hash, PartialEq, Eq)]
enum Distinct<'a> {
    Bytes(&'a [u8]),
    Text(&'a str),
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Aggregates {
    pub count: usize,
    pub nulls: usize,
    pub distinct: usize,
    pub numbers: usize,
    pub sum: Option<f64>,
    pub avg: Option<f64>,
    pub min: Option<String>,
    pub max: Option<String>,
    pub median: Option<f64>,
}

pub fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::UInt(u) => Some(*u as f64),
        Value::Float(f) => Some(*f),
        Value::Decimal(d) => d.parse().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// The aggregates of `values`.
pub fn compute(values: &[&Value]) -> Aggregates {
    let mut a = Aggregates {
        count: values.len(),
        ..Default::default()
    };
    let mut distinct = HashSet::new();
    let mut numbers: Vec<f64> = Vec::new();
    let mut min: Option<&Value> = None;
    let mut max: Option<&Value> = None;
    for v in values {
        if v.is_null() {
            a.nulls += 1;
            continue;
        }
        distinct.insert(match v {
            // Borrowed and whole: blobs compared byte by byte, text never copied.
            Value::Bytes(b) => Distinct::Bytes(b),
            Value::Text(t) => Distinct::Text(t),
            other => Distinct::Other(display(other)),
        });
        if let Some(n) = number(v).filter(|_| !matches!(v, Value::Bool(_))) {
            numbers.push(n);
        }
        if min.is_none_or(|m| compare_values(v, m).is_lt()) {
            min = Some(v);
        }
        if max.is_none_or(|m| compare_values(v, m).is_gt()) {
            max = Some(v);
        }
    }
    a.distinct = distinct.len();
    a.numbers = numbers.len();
    a.min = min.map(display);
    a.max = max.map(display);
    if !numbers.is_empty() {
        let sum: f64 = numbers.iter().sum();
        a.sum = Some(sum);
        a.avg = Some(sum / numbers.len() as f64);
        // The median needs only the middle values: a selection, not a full sort, under the
        // same total order as every other sort (NaN has a place).
        let mid = numbers.len() / 2;
        let even = numbers.len().is_multiple_of(2);
        let (lower, upper, _) = numbers.select_nth_unstable_by(mid, f64::total_cmp);
        let upper = *upper;
        a.median = Some(if even {
            let below = lower
                .iter()
                .copied()
                .max_by(f64::total_cmp)
                .unwrap_or(upper);
            (below + upper) / 2.0
        } else {
            upper
        });
    }
    a
}

/// A number written compactly for the status line.
pub fn short(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{n:.0}")
    } else {
        let s = format!("{n:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_the_usual_aggregates() {
        let vals = [
            Value::Int(1),
            Value::Int(3),
            Value::Null,
            Value::Int(3),
            Value::Int(5),
        ];
        let refs: Vec<&Value> = vals.iter().collect();
        let a = compute(&refs);
        assert_eq!(a.count, 5);
        assert_eq!(a.nulls, 1);
        assert_eq!(a.distinct, 3);
        assert_eq!(a.sum, Some(12.0));
        assert_eq!(a.median, Some(3.0));
        assert_eq!(a.min.as_deref(), Some("1"));
        assert_eq!(a.max.as_deref(), Some("5"));
    }

    #[test]
    fn distinct_blobs_count_apart_past_their_prefix() {
        let a = vec![1u8; 100];
        let mut b = a.clone();
        b[99] = 2;
        let vals = [Value::Bytes(a.clone()), Value::Bytes(b), Value::Bytes(a)];
        let refs: Vec<&Value> = vals.iter().collect();
        assert_eq!(compute(&refs).distinct, 2);
    }

    #[test]
    fn median_is_total_with_nan_and_even_counts() {
        let vals = [Value::Int(4), Value::Int(1), Value::Int(3), Value::Int(2)];
        let refs: Vec<&Value> = vals.iter().collect();
        assert_eq!(compute(&refs).median, Some(2.5));
        let vals = [
            Value::Float(f64::NAN),
            Value::Int(1),
            Value::Text("9".into()),
        ];
        let refs: Vec<&Value> = vals.iter().collect();
        let a = compute(&refs);
        assert_eq!(a.numbers, 2);
        assert!(a.median.is_some_and(f64::is_nan));
    }
}
