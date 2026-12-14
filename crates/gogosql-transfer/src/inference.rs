//! Works out what each column of a file holds by looking at its values,
//! and reads text back as the type a target column holds.
//!
//! The inference rule is deliberately one-directional: a column starts at the narrowest type its
//! first value fits and only ever widens, ending at text, which accepts everything. Narrowing would
//! mean a later row could no longer be stored in a column an earlier row had already been written
//! to. Nulls never constrain the type; they only mark the column as nullable.

use crate::text::{parse_decimal, parse_interval, parse_long};
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use gogosql_abstractions::{
    DataRow, DataSchema, InferredColumn, InferredColumnType, Value, ValueKind, base64_lite,
};

/// Infers the columns of a sample.
pub fn infer(schema: &DataSchema, rows: &[DataRow]) -> Vec<InferredColumn> {
    let count = schema.columns.len();
    let mut types: Vec<Option<InferredColumnType>> = vec![None; count];
    let mut nullable = vec![false; count];

    for row in rows {
        for index in 0..count {
            let value = row.get(index).unwrap_or(&Value::Null);
            if value.is_null() || matches!(value, Value::Text(t) if t.is_empty()) {
                nullable[index] = true;
                continue;
            }
            let seen = classify(value);
            types[index] = Some(match types[index] {
                Some(current) => widen(current, seen),
                None => seen,
            });
        }
    }

    schema
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| InferredColumn {
            name: column.name.clone(),
            kind: types[index].unwrap_or(InferredColumnType::Text),
            // A column whose every value was missing is nullable by definition, and a column no
            // row filled in is treated the same way.
            is_nullable: nullable[index] || types[index].is_none(),
            type_name: None,
            source_index: Some(index),
        })
        .collect()
}

/// Decides what a single value looks like.
fn classify(value: &Value) -> InferredColumnType {
    match value {
        Value::Bool(_) => InferredColumnType::Boolean,
        Value::Int(_) | Value::UInt(_) => InferredColumnType::WholeNumber,
        Value::Float(_) | Value::Decimal(_) => InferredColumnType::FractionalNumber,
        Value::Date(_) => InferredColumnType::Date,
        Value::DateTime(_) => InferredColumnType::DateTime,
        Value::DateTimeTz(_) => InferredColumnType::ZonedDateTime,
        Value::Text(text) => classify_text(text),
        _ => InferredColumnType::Text,
    }
}

fn classify_text(text: &str) -> InferredColumnType {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return InferredColumnType::Text;
    }
    // A value whose spelling carries meaning a number would drop is text: a ZIP code 00123, a
    // product code 007, a phone number +39…, or a value padded with spaces. Stored as a number,
    // each comes back as something else.
    if trimmed.len() != text.len() || has_significant_spelling(trimmed) {
        return InferredColumnType::Text;
    }
    if trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("false") {
        return InferredColumnType::Boolean;
    }
    // One spelling (a dot as decimal separator, no grouping) is deliberate: a file's meaning must not depend on the machine
    // reading it, and a comma decimal separator would otherwise turn "1,5" into an integer on one
    // machine and text on another.
    if parse_long(trimmed).is_some() {
        return InferredColumnType::WholeNumber;
    }
    if parse_decimal(trimmed).is_some() {
        return InferredColumnType::FractionalNumber;
    }
    // Only unambiguous shapes are accepted, because a loose parse reads "1,5" as a date and reads
    // a full timestamp as a date, silently dropping the time of day when the value is later stored
    // in a date column.
    if NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").is_ok() && trimmed.len() == 10 {
        return InferredColumnType::Date;
    }
    if let Some((_, offset)) = parse_timestamp_shape(trimmed, true) {
        return match offset {
            Some(_) => InferredColumnType::ZonedDateTime,
            None => InferredColumnType::DateTime,
        };
    }
    InferredColumnType::Text
}

fn has_significant_spelling(value: &str) -> bool {
    if value.starts_with('+') {
        return true;
    }
    let digits = value.strip_prefix('-').unwrap_or(value).as_bytes();
    // "0" and "0.5" are numbers; "007" and "00.5" are codes.
    digits.len() > 1 && digits[0] == b'0' && digits[1].is_ascii_digit()
}

/// Finds the narrowest type that accepts values of both kinds.
fn widen(current: InferredColumnType, seen: InferredColumnType) -> InferredColumnType {
    use InferredColumnType::*;
    if current == seen {
        return current;
    }
    // Whole numbers fit in a decimal column, and a date fits in a timestamp; a column mixing
    // zoned and plain timestamps is a plain timestamp, the only type every value fits. Nothing
    // else combines, so the column becomes text.
    match (current, seen) {
        (WholeNumber, FractionalNumber) | (FractionalNumber, WholeNumber) => FractionalNumber,
        (Date | DateTime | ZonedDateTime, Date | DateTime | ZonedDateTime) => DateTime,
        _ => Text,
    }
}

/// A timestamp of the shapes this application recognizes: `yyyy-MM-dd`, `T` or a space,
/// `HH:mm:ss`, an optional fraction of up to seven digits, and with `T` an optional `Z` or offset.
/// `strict` refuses anything else; otherwise a missing seconds part, a slash date separator and an
/// offset after a space are accepted too.
fn parse_timestamp_shape(text: &str, strict: bool) -> Option<(NaiveDateTime, Option<FixedOffset>)> {
    let bytes = text.as_bytes();
    if bytes.len() < 16 {
        return None;
    }
    let date_text = text.get(..10)?;
    let date = NaiveDate::parse_from_str(date_text, "%Y-%m-%d")
        .ok()
        .or_else(|| {
            if strict {
                None
            } else {
                NaiveDate::parse_from_str(date_text, "%Y/%m/%d").ok()
            }
        })?;
    let separator = bytes[10];
    if separator != b'T' && separator != b' ' {
        return None;
    }
    let rest = text.get(11..)?;
    // Split the time from a trailing zone.
    let zone_at = rest.find(['Z', 'z', '+']).or_else(|| rest.rfind('-'));
    let (clock, zone) = match zone_at {
        Some(i) => (&rest[..i], Some(&rest[i..])),
        None => (rest, None),
    };
    if strict && zone.is_some() && separator != b'T' {
        return None;
    }
    let (hms, fraction) = match clock.split_once('.') {
        Some((h, f)) => (h, Some(f)),
        None => (clock, None),
    };
    let parts: Vec<&str> = hms.split(':').collect();
    if !(parts.len() == 3 || (!strict && parts.len() == 2)) || parts.iter().any(|p| p.len() != 2) {
        return None;
    }
    let number = |p: &str| p.parse::<u32>().ok();
    let (h, m) = (number(parts[0])?, number(parts[1])?);
    let s = if parts.len() == 3 {
        number(parts[2])?
    } else {
        0
    };
    let nanos = match fraction {
        Some(f) if !f.is_empty() && f.len() <= 7 && f.bytes().all(|b| b.is_ascii_digit()) => {
            format!("{f:0<9}").parse::<u32>().ok()?
        }
        Some(_) => return None,
        None => 0,
    };
    let time = NaiveTime::from_hms_nano_opt(h, m, s, nanos)?;
    let offset = match zone {
        None => None,
        Some("Z" | "z") => Some(FixedOffset::east_opt(0)?),
        Some(z) => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let digits = z[1..].replace(':', "");
            if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let hours: i32 = digits[..2].parse().ok()?;
            let minutes: i32 = digits[2..].parse().ok()?;
            Some(FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60))?)
        }
    };
    Some((date.and_time(time), offset))
}

/// A date and time with or without a zone, read loosely in the shapes files carry (`yyyy-mm-dd`, then the time); a bare date is midnight.
pub fn parse_date_time_offset(text: &str) -> Option<(NaiveDateTime, Option<FixedOffset>)> {
    let t = text.trim();
    if t.len() == 10 {
        return NaiveDate::parse_from_str(t, "%Y-%m-%d")
            .or_else(|_| NaiveDate::parse_from_str(t, "%Y/%m/%d"))
            .ok()
            .map(|d| (d.and_time(NaiveTime::MIN), None));
    }
    parse_timestamp_shape(t, false)
}

/// A date and time as the clock reads it: an offset, when there is one, is converted to UTC.
pub fn parse_datetime_loose(text: &str) -> Option<NaiveDateTime> {
    parse_date_time_offset(text).map(|(dt, offset)| match offset {
        Some(o) => o
            .from_local_datetime(&dt)
            .single()
            .map(|z| z.naive_utc())
            .unwrap_or(dt),
        None => dt,
    })
}

/// Reads text from a file as the type its target column holds.
///
/// A text format yields only strings, and PostgreSQL has no implicit cast from text to a number, a
/// boolean or a date: every row of every typed column was refused (42804). The value is parsed with
/// a dot as the decimal separator and no grouping, which is how every export of this application writes it; text that does
/// not parse is passed on unchanged, so the engine's own refusal is what the user sees for that
/// row, rather than a guess. Values that are not text are bound as they are.
pub fn convert_for_column(value: Value, target: Option<(ValueKind, &str)>) -> Value {
    let (Some((kind, engine_type)), Value::Text(text)) = (target, &value) else {
        return value;
    };
    let trimmed = text.trim();
    let converted = match kind {
        ValueKind::Text => None,
        ValueKind::Bool => match trimmed.to_lowercase().as_str() {
            "true" | "1" | "yes" | "y" | "t" => Some(Value::Bool(true)),
            "false" | "0" | "no" | "n" | "f" => Some(Value::Bool(false)),
            _ => None,
        },
        ValueKind::Int => parse_long(trimmed).map(Value::Int),
        ValueKind::UInt => trimmed
            .strip_prefix('+')
            .unwrap_or(trimmed)
            .parse::<u64>()
            .ok()
            .map(Value::UInt),
        ValueKind::Decimal => parse_decimal(trimmed).map(Value::Decimal),
        ValueKind::Float => trimmed.parse::<f64>().ok().map(Value::Float),
        ValueKind::DateTime => {
            // A zoned column takes an instant, in UTC; a plain one takes the clock time as written,
            // with no zone attached. A value with an offset was otherwise shifted into the zone of
            // the machine running the import.
            let lower = engine_type.to_lowercase();
            let zoned = lower.contains("time zone") || lower.contains("tz");
            parse_date_time_offset(trimmed).map(|(dt, offset)| {
                if zoned {
                    let utc = offset
                        .and_then(|o| o.from_local_datetime(&dt).single())
                        .map(|z| z.naive_utc())
                        .unwrap_or(dt);
                    Value::DateTimeTz(DateTime::from_naive_utc_and_offset(
                        utc,
                        FixedOffset::east_opt(0).expect("zero offset"),
                    ))
                } else {
                    Value::DateTime(dt)
                }
            })
        }
        // Text without an offset is UTC, as the engine itself would read it — not the offset of
        // whichever machine happens to run the import.
        ValueKind::DateTimeTz => parse_date_time_offset(trimmed).and_then(|(dt, offset)| {
            let offset = offset.unwrap_or(FixedOffset::east_opt(0)?);
            offset
                .from_local_datetime(&dt)
                .single()
                .map(Value::DateTimeTz)
        }),
        ValueKind::Date => NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
            .or_else(|_| NaiveDate::parse_from_str(trimmed, "%Y/%m/%d"))
            .ok()
            .map(Value::Date),
        ValueKind::Time => ["%H:%M:%S%.f", "%H:%M:%S", "%H:%M"]
            .iter()
            .find_map(|f| NaiveTime::parse_from_str(trimmed, f).ok())
            .map(Value::Time),
        ValueKind::Interval => parse_interval(trimmed).map(Value::Interval),
        ValueKind::Uuid => uuid::Uuid::parse_str(trimmed).ok().map(Value::Uuid),
        // Binary values are exported as base64, so that is what is read back.
        ValueKind::Bytes => base64_lite::decode(trimmed).map(Value::Bytes),
    };
    converted.unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use InferredColumnType::*;
    use gogosql_abstractions::DataColumn;

    fn schema_of(names: &[&str]) -> DataSchema {
        DataSchema {
            columns: names
                .iter()
                .map(|n| DataColumn {
                    name: n.to_string(),
                    kind: ValueKind::Text,
                    is_nullable: true,
                })
                .collect(),
        }
    }

    fn infer_column(values: &[Option<&str>]) -> InferredColumn {
        let rows: Vec<DataRow> = values
            .iter()
            .map(|v| vec![v.map(|s| Value::Text(s.into())).unwrap_or(Value::Null)])
            .collect();
        infer(&schema_of(&["value"]), &rows).remove(0)
    }

    fn infer_kind(values: &[&str]) -> InferredColumnType {
        infer_column(&values.iter().map(|v| Some(*v)).collect::<Vec<_>>()).kind
    }

    #[test]
    fn whole_numbers_are_recognized() {
        assert_eq!(infer_kind(&["1", "42", "-7", "0"]), WholeNumber);
    }

    #[test]
    fn fractional_numbers_are_recognized() {
        assert_eq!(infer_kind(&["1.5", "-0.25", "1e3"]), FractionalNumber);
    }

    #[test]
    fn a_whole_number_and_a_fraction_widen_to_fractional() {
        assert_eq!(infer_kind(&["1", "2.5", "3"]), FractionalNumber);
    }

    #[test]
    fn booleans_are_recognized() {
        assert_eq!(infer_kind(&["true", "False", "TRUE"]), Boolean);
    }

    #[test]
    fn dates_are_recognized() {
        assert_eq!(infer_kind(&["2026-01-04", "1999-12-31"]), Date);
    }

    #[test]
    fn timestamps_are_recognized() {
        assert_eq!(
            infer_kind(&["2026-01-04T10:30:00", "2026-02-11T23:59:59"]),
            DateTime
        );
        assert_eq!(
            infer_kind(&["2026-01-04T10:30:00.1234567+02:00", "2026-01-04 10:30:00.5"]),
            DateTime
        );
        assert_eq!(
            infer_kind(&["2026-01-04T10:30:00Z", "2026-01-04T10:30:00+02:00"]),
            ZonedDateTime
        );
    }

    #[test]
    fn a_date_and_a_timestamp_widen_to_timestamp() {
        assert_eq!(infer_kind(&["2026-01-04", "2026-01-04T10:30:00"]), DateTime);
    }

    #[test]
    fn anything_that_disagrees_falls_back_to_text() {
        assert_eq!(infer_kind(&["1", "2", "not a number"]), Text);
        assert_eq!(infer_kind(&["true", "2026-01-04"]), Text);
    }

    #[test]
    fn nulls_never_decide_the_type_but_do_mark_the_column_nullable() {
        let inferred = infer_column(&[Some("1"), None, Some("2")]);
        assert_eq!(inferred.kind, WholeNumber);
        assert!(inferred.is_nullable);
    }

    #[test]
    fn an_empty_string_counts_as_missing_rather_than_as_text() {
        let inferred = infer_column(&[Some("1"), Some(""), Some("2")]);
        assert_eq!(inferred.kind, WholeNumber);
        assert!(inferred.is_nullable);
    }

    #[test]
    fn a_column_with_no_values_at_all_is_nullable_text() {
        let inferred = infer_column(&[None, None]);
        assert_eq!(inferred.kind, Text);
        assert!(inferred.is_nullable);
    }

    #[test]
    fn a_column_whose_values_are_all_present_is_not_nullable() {
        assert!(!infer_column(&[Some("1"), Some("2")]).is_nullable);
    }

    #[test]
    fn numbers_are_read_with_a_dot_and_no_grouping() {
        assert_eq!(infer_kind(&["1,5", "2,5"]), Text);
        assert_eq!(infer_kind(&["1.5", "2.5"]), FractionalNumber);
    }

    #[test]
    fn already_typed_values_are_used_directly() {
        let rows = vec![vec![Value::Int(1)], vec![Value::Int(2)]];
        assert_eq!(infer(&schema_of(&["value"]), &rows)[0].kind, WholeNumber);
    }

    #[test]
    fn every_column_is_inferred_independently() {
        let rows = vec![
            vec![
                Value::Text("1".into()),
                Value::Text("Ada".into()),
                Value::Text("true".into()),
            ],
            vec![
                Value::Text("2".into()),
                Value::Text("Grace".into()),
                Value::Text("false".into()),
            ],
        ];
        let inferred = infer(&schema_of(&["id", "name", "active"]), &rows);
        assert_eq!(inferred[0].kind, WholeNumber);
        assert_eq!(inferred[1].kind, Text);
        assert_eq!(inferred[2].kind, Boolean);
    }

    #[test]
    fn a_row_shorter_than_the_schema_does_not_fail() {
        let inferred = infer(&schema_of(&["a", "b"]), &[vec![Value::Text("1".into())]]);
        assert_eq!(inferred[0].kind, WholeNumber);
        assert_eq!(inferred[1].kind, Text);
    }

    #[test]
    fn no_rows_at_all_yields_nullable_text_columns() {
        let inferred = infer(&schema_of(&["a", "b"]), &[]);
        assert!(inferred.iter().all(|c| c.kind == Text && c.is_nullable));
    }

    #[test]
    fn a_value_whose_spelling_matters_stays_text() {
        for (value, expected) in [
            ("007", Text),
            ("+39", Text),
            (" 5", Text),
            ("00.5", Text),
            ("0", WholeNumber),
            ("-7", WholeNumber),
            ("0.5", FractionalNumber),
        ] {
            assert_eq!(infer_kind(&[value]), expected, "{value}");
        }
    }

    #[test]
    fn text_is_read_as_the_type_of_its_column() {
        let text = |s: &str| Value::Text(s.into());
        assert_eq!(
            convert_for_column(text(" 42 "), Some((ValueKind::Int, "INTEGER"))),
            Value::Int(42)
        );
        assert_eq!(
            convert_for_column(text("yes"), Some((ValueKind::Bool, "boolean"))),
            Value::Bool(true)
        );
        assert_eq!(
            convert_for_column(text("abc"), Some((ValueKind::Int, "INTEGER"))),
            text("abc")
        );
        assert_eq!(
            convert_for_column(text("1e3"), Some((ValueKind::Decimal, "numeric"))),
            Value::Decimal("1000".into())
        );
        assert_eq!(convert_for_column(text("x"), None), text("x"));
        let plain = convert_for_column(
            text("2024-01-02T03:04:05+02:00"),
            Some((ValueKind::DateTime, "timestamp")),
        );
        assert_eq!(
            plain,
            Value::DateTime(
                NaiveDate::from_ymd_opt(2024, 1, 2)
                    .unwrap()
                    .and_hms_opt(3, 4, 5)
                    .unwrap()
            )
        );
        let zoned = convert_for_column(
            text("2024-01-02T03:04:05+02:00"),
            Some((ValueKind::DateTime, "timestamptz")),
        );
        let Value::DateTimeTz(z) = zoned else {
            panic!("zoned")
        };
        assert_eq!(
            z.naive_utc(),
            NaiveDate::from_ymd_opt(2024, 1, 2)
                .unwrap()
                .and_hms_opt(1, 4, 5)
                .unwrap()
        );
        assert_eq!(
            convert_for_column(Value::Int(1), Some((ValueKind::Text, "text"))),
            Value::Int(1)
        );
    }
}
