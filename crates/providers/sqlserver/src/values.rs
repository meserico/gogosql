//! Conversions between tiberius' wire values and the application's [`Value`].
//!
//! Exact numbers (decimal, numeric, money) become [`Value::Decimal`] text so no digit is lost on
//! the way to the grid or an export; xml is shown as its text; uniqueidentifier keeps its own
//! kind so a grid edit writes it back as one.

use chrono::{Duration, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
use gogosql_abstractions::{Value, ValueKind};
use std::borrow::Cow;
use tiberius::numeric::Numeric;
use tiberius::{ColumnData, ColumnType, IntoSql};

/// The engine's name for a column type, as far as the wire format tells it. TDS does not carry
/// the declared length, and reports `nvarchar` and `nchar` alike for the Unicode types.
pub fn type_name(column_type: ColumnType) -> &'static str {
    match column_type {
        ColumnType::Null => "sql_variant",
        ColumnType::Bit | ColumnType::Bitn => "bit",
        ColumnType::Int1 => "tinyint",
        ColumnType::Int2 => "smallint",
        ColumnType::Int4 => "int",
        ColumnType::Int8 => "bigint",
        ColumnType::Intn => "int",
        ColumnType::Datetime4 => "smalldatetime",
        ColumnType::Datetime | ColumnType::Datetimen => "datetime",
        ColumnType::Float4 => "real",
        ColumnType::Float8 | ColumnType::Floatn => "float",
        ColumnType::Money => "money",
        ColumnType::Money4 => "smallmoney",
        ColumnType::Guid => "uniqueidentifier",
        ColumnType::Decimaln => "decimal",
        ColumnType::Numericn => "numeric",
        ColumnType::Daten => "date",
        ColumnType::Timen => "time",
        ColumnType::Datetime2 => "datetime2",
        ColumnType::DatetimeOffsetn => "datetimeoffset",
        ColumnType::BigVarBin => "varbinary",
        ColumnType::BigVarChar => "varchar",
        ColumnType::BigBinary => "binary",
        ColumnType::BigChar => "char",
        ColumnType::NVarchar => "nvarchar",
        ColumnType::NChar => "nchar",
        ColumnType::Xml => "xml",
        ColumnType::Udt => "udt",
        ColumnType::Text => "text",
        ColumnType::Image => "image",
        ColumnType::NText => "ntext",
        ColumnType::SSVariant => "sql_variant",
    }
}

/// The application's kind for a column type.
pub fn value_kind(column_type: ColumnType) -> ValueKind {
    match column_type {
        ColumnType::Bit | ColumnType::Bitn => ValueKind::Bool,
        ColumnType::Int1
        | ColumnType::Int2
        | ColumnType::Int4
        | ColumnType::Int8
        | ColumnType::Intn => ValueKind::Int,
        ColumnType::Float4 | ColumnType::Float8 | ColumnType::Floatn => ValueKind::Float,
        ColumnType::Money | ColumnType::Money4 | ColumnType::Decimaln | ColumnType::Numericn => {
            ValueKind::Decimal
        }
        ColumnType::Guid => ValueKind::Uuid,
        ColumnType::Daten => ValueKind::Date,
        ColumnType::Timen => ValueKind::Time,
        ColumnType::Datetime4
        | ColumnType::Datetime
        | ColumnType::Datetimen
        | ColumnType::Datetime2 => ValueKind::DateTime,
        ColumnType::DatetimeOffsetn => ValueKind::DateTimeTz,
        ColumnType::BigVarBin | ColumnType::BigBinary | ColumnType::Image | ColumnType::Udt => {
            ValueKind::Bytes
        }
        _ => ValueKind::Text,
    }
}

/// Writes a scaled integer as invariant decimal text: `-1234` at scale 2 is `-12.34`.
pub fn scaled_to_text(value: i128, scale: u8) -> String {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let scale = scale as usize;
    let mut out = String::with_capacity(digits.len() + 3);
    if negative {
        out.push('-');
    }
    if scale == 0 {
        out.push_str(&digits);
    } else if digits.len() > scale {
        out.push_str(&digits[..digits.len() - scale]);
        out.push('.');
        out.push_str(&digits[digits.len() - scale..]);
    } else {
        out.push_str("0.");
        out.push_str(&"0".repeat(scale - digits.len()));
        out.push_str(&digits);
    }
    out
}

/// Money arrives as a float divided by 10 000 (that is how tiberius decodes it); four decimals
/// is its own exact scale, so it is written back with exactly those.
pub fn money_to_text(value: f64) -> String {
    let scaled = (value * 10_000.0).round() as i128;
    scaled_to_text(scaled, 4)
}

fn days_from(start_year: i32, days: i64) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(start_year, 1, 1)?.checked_add_signed(Duration::days(days))
}

fn time_from_increments(increments: u64, scale: u8) -> Option<NaiveTime> {
    let nanos = (increments as i64).checked_mul(10i64.pow(9u32.saturating_sub(scale as u32)))?;
    NaiveTime::from_hms_opt(0, 0, 0)?
        .overflowing_add_signed(Duration::nanoseconds(nanos))
        .0
        .into()
}

/// Converts one cell. `column_type` decides between a float and money, which TDS hands over the
/// same way.
pub fn to_value(column_type: ColumnType, data: &ColumnData<'_>) -> Value {
    match data {
        ColumnData::U8(v) => v.map_or(Value::Null, |v| Value::Int(i64::from(v))),
        ColumnData::I16(v) => v.map_or(Value::Null, |v| Value::Int(i64::from(v))),
        ColumnData::I32(v) => v.map_or(Value::Null, |v| Value::Int(i64::from(v))),
        ColumnData::I64(v) => v.map_or(Value::Null, Value::Int),
        ColumnData::F32(v) => v.map_or(Value::Null, |v| Value::Float(f64::from(v))),
        ColumnData::F64(v) => match (v, column_type) {
            (None, _) => Value::Null,
            (Some(v), ColumnType::Money | ColumnType::Money4) => Value::Decimal(money_to_text(*v)),
            (Some(v), _) => Value::Float(*v),
        },
        ColumnData::Bit(v) => v.map_or(Value::Null, Value::Bool),
        ColumnData::String(v) => v
            .as_ref()
            .map_or(Value::Null, |s| Value::Text(s.to_string())),
        ColumnData::Guid(v) => v.map_or(Value::Null, Value::Uuid),
        ColumnData::Binary(v) => v.as_ref().map_or(Value::Null, |b| Value::Bytes(b.to_vec())),
        ColumnData::Numeric(v) => v.map_or(Value::Null, |n| {
            Value::Decimal(scaled_to_text(n.value(), n.scale()))
        }),
        ColumnData::Xml(v) => v
            .as_ref()
            .map_or(Value::Null, |x| Value::Text(x.to_string())),
        ColumnData::DateTime(v) => v.map_or(Value::Null, |dt| {
            // Days since 1900-01-01 and 1/300ths of a second since midnight.
            let date = days_from(1900, i64::from(dt.days()));
            let nanos = i64::from(dt.seconds_fragments()) * 1_000_000_000 / 300;
            match date {
                Some(d) => Value::DateTime(
                    NaiveDateTime::new(d, NaiveTime::MIN) + Duration::nanoseconds(nanos),
                ),
                None => Value::Null,
            }
        }),
        ColumnData::SmallDateTime(v) => v.map_or(Value::Null, |dt| {
            match days_from(1900, i64::from(dt.days())) {
                Some(d) => Value::DateTime(
                    NaiveDateTime::new(d, NaiveTime::MIN)
                        + Duration::minutes(i64::from(dt.seconds_fragments())),
                ),
                None => Value::Null,
            }
        }),
        ColumnData::Time(v) => v.map_or(Value::Null, |t| {
            time_from_increments(t.increments(), t.scale()).map_or(Value::Null, Value::Time)
        }),
        ColumnData::Date(v) => v.map_or(Value::Null, |d| {
            days_from(1, i64::from(d.days())).map_or(Value::Null, Value::Date)
        }),
        ColumnData::DateTime2(v) => v.map_or(Value::Null, |dt| {
            match (
                days_from(1, i64::from(dt.date().days())),
                time_from_increments(dt.time().increments(), dt.time().scale()),
            ) {
                (Some(d), Some(t)) => Value::DateTime(NaiveDateTime::new(d, t)),
                _ => Value::Null,
            }
        }),
        ColumnData::DateTimeOffset(v) => v.map_or(Value::Null, |dto| {
            let dt = dto.datetime2();
            let utc = match (
                days_from(1, i64::from(dt.date().days())),
                time_from_increments(dt.time().increments(), dt.time().scale()),
            ) {
                (Some(d), Some(t)) => NaiveDateTime::new(d, t),
                _ => return Value::Null,
            };
            // The wire carries UTC plus the offset the value was written with.
            match FixedOffset::east_opt(i32::from(dto.offset()) * 60) {
                Some(offset) => {
                    Value::DateTimeTz(chrono::DateTime::from_naive_utc_and_offset(utc, offset))
                }
                None => Value::Null,
            }
        }),
    }
}

/// A parameter value as tiberius binds it.
pub struct Bound(pub ColumnData<'static>);

impl<'a> IntoSql<'a> for Bound {
    fn into_sql(self) -> ColumnData<'a> {
        self.0
    }
}

/// Parses invariant decimal text into a numeric; `None` when it is not one or does not fit.
pub fn parse_numeric(text: &str) -> Option<Numeric> {
    let text = text.trim();
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (whole, fraction) = body.split_once('.').unwrap_or((body, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    if !whole
        .chars()
        .chain(fraction.chars())
        .all(|c| c.is_ascii_digit())
        || fraction.len() > 37
    {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    if digits.trim_start_matches('0').len() > 38 {
        return None;
    }
    let mut value: i128 = if digits.is_empty() {
        0
    } else {
        digits.parse().ok()?
    };
    if negative {
        value = -value;
    }
    Some(Numeric::new_with_scale(value, fraction.len() as u8))
}

/// Turns an application value into a bound parameter.
pub fn to_parameter(value: &gogosql_abstractions::Value) -> Bound {
    use gogosql_abstractions::Value as V;
    Bound(match value {
        V::Null => ColumnData::String(None),
        V::Bool(b) => ColumnData::Bit(Some(*b)),
        V::Int(i) => ColumnData::I64(Some(*i)),
        V::UInt(u) => match i64::try_from(*u) {
            Ok(i) => ColumnData::I64(Some(i)),
            Err(_) => ColumnData::Numeric(Some(Numeric::new_with_scale(i128::from(*u), 0))),
        },
        V::Float(f) => ColumnData::F64(Some(*f)),
        V::Decimal(d) => match parse_numeric(d) {
            Some(n) => ColumnData::Numeric(Some(n)),
            // Something the wire numeric cannot carry goes as text, which SQL Server converts.
            None => ColumnData::String(Some(Cow::Owned(d.clone()))),
        },
        V::Text(s) => ColumnData::String(Some(Cow::Owned(s.clone()))),
        V::Bytes(b) => ColumnData::Binary(Some(Cow::Owned(b.clone()))),
        V::Date(d) => d.into_sql(),
        V::Time(t) => t.into_sql(),
        V::DateTime(dt) => dt.into_sql(),
        V::DateTimeTz(dt) => dt.into_sql(),
        V::Uuid(u) => ColumnData::Guid(Some(*u)),
        V::Interval(_) => ColumnData::String(value.to_invariant_string().map(Cow::Owned)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scaled_integer_keeps_every_digit() {
        assert_eq!(scaled_to_text(-1234, 2), "-12.34");
        assert_eq!(scaled_to_text(5, 3), "0.005");
        assert_eq!(scaled_to_text(-5, 3), "-0.005");
        assert_eq!(scaled_to_text(42, 0), "42");
        assert_eq!(
            scaled_to_text(i128::from(i64::MAX) * 1000, 3),
            format!("{}.000", i64::MAX)
        );
    }

    #[test]
    fn money_is_written_with_its_four_decimals() {
        assert_eq!(money_to_text(12.5), "12.5000");
        assert_eq!(money_to_text(-0.0001), "-0.0001");
        // tiberius divides the 64-bit integer by 10 000 as an f64; every integer below 2^53
        // survives that and the rounding back exactly, which covers money to about 9e11.
        for raw in [
            1_i64,
            123_456_789_012_i64,
            (1_i64 << 53) - 1,
            -(1_i64 << 53) + 1,
        ] {
            assert_eq!(
                money_to_text(raw as f64 / 10_000.0),
                scaled_to_text(i128::from(raw), 4)
            );
        }
    }

    #[test]
    fn decimal_text_parses_into_a_numeric() {
        let n = parse_numeric("-12.50").unwrap();
        assert_eq!((n.value(), n.scale()), (-1250, 2));
        assert!(parse_numeric("abc").is_none());
        assert!(parse_numeric("1e5").is_none());
        assert_eq!(parse_numeric(".5").unwrap().value(), 5);
    }

    #[test]
    fn cells_convert_to_their_kind() {
        assert_eq!(
            to_value(ColumnType::Money, &ColumnData::F64(Some(3.25))),
            Value::Decimal("3.2500".into())
        );
        assert_eq!(
            to_value(ColumnType::Float8, &ColumnData::F64(Some(3.25))),
            Value::Float(3.25)
        );
        assert_eq!(
            to_value(
                ColumnType::Numericn,
                &ColumnData::Numeric(Some(Numeric::new_with_scale(-1250, 2)))
            ),
            Value::Decimal("-12.50".into())
        );
        let uuid = uuid::Uuid::nil();
        assert_eq!(
            to_value(ColumnType::Guid, &ColumnData::Guid(Some(uuid))),
            Value::Uuid(uuid)
        );
        assert_eq!(
            to_value(ColumnType::NVarchar, &ColumnData::String(None)),
            Value::Null
        );
        assert_eq!(value_kind(ColumnType::Decimaln), ValueKind::Decimal);
        assert_eq!(
            value_kind(ColumnType::DatetimeOffsetn),
            ValueKind::DateTimeTz
        );
    }

    #[test]
    fn wire_dates_and_times_round_trip_through_tiberius() {
        let dt = NaiveDate::from_ymd_opt(2024, 1, 2)
            .unwrap()
            .and_hms_micro_opt(3, 4, 5, 120_000)
            .unwrap();
        let data = dt.into_sql();
        assert_eq!(to_value(ColumnType::Datetime2, &data), Value::DateTime(dt));

        let tz = FixedOffset::east_opt(2 * 3600).unwrap();
        let dto = chrono::DateTime::<FixedOffset>::from_naive_utc_and_offset(dt, tz);
        assert_eq!(
            to_value(ColumnType::DatetimeOffsetn, &dto.into_sql()),
            Value::DateTimeTz(dto)
        );

        let date = NaiveDate::from_ymd_opt(1999, 12, 31).unwrap();
        assert_eq!(
            to_value(ColumnType::Daten, &date.into_sql()),
            Value::Date(date)
        );
        let time = NaiveTime::from_hms_opt(23, 59, 1).unwrap();
        assert_eq!(
            to_value(ColumnType::Timen, &time.into_sql()),
            Value::Time(time)
        );
    }
}
