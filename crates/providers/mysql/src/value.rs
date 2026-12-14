//! Conversion between the MySQL protocol's values and [`Value`].
//!
//! The text protocol (an editor statement) hands every value over as bytes; the binary protocol
//! (a statement with parameters) as typed values. Both are read with the column's type, so a
//! value reads the same whichever way the statement ran.

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use gogosql_abstractions::{Interval, Value, ValueKind, format_float};
use mysql::Value as MyValue;
use mysql::consts::{ColumnFlags, ColumnType};

/// The collation id MySQL reports for binary data (`binary`), which is bytes rather than text.
pub const BINARY_CHARSET: u16 = 63;

/// What a column's values are, read from its protocol description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnShape {
    pub ty: ColumnType,
    pub flags: ColumnFlags,
    pub charset: u16,
    pub length: u32,
}

impl ColumnShape {
    pub fn of(column: &mysql::Column) -> Self {
        Self {
            ty: column.column_type(),
            flags: column.flags(),
            charset: column.character_set(),
            length: column.column_length(),
        }
    }

    fn unsigned(&self) -> bool {
        self.flags.contains(ColumnFlags::UNSIGNED_FLAG)
    }

    /// TINYINT(1) is how MySQL spells a boolean; it is read as one.
    fn is_boolean(&self) -> bool {
        self.ty == ColumnType::MYSQL_TYPE_TINY && self.length == 1
    }

    fn is_binary(&self) -> bool {
        self.charset == BINARY_CHARSET
    }
}

pub fn kind_of(shape: &ColumnShape) -> ValueKind {
    use ColumnType::*;
    match shape.ty {
        _ if shape.is_boolean() => ValueKind::Bool,
        MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_INT24 | MYSQL_TYPE_LONG
        | MYSQL_TYPE_LONGLONG | MYSQL_TYPE_YEAR => {
            if shape.unsigned() && shape.ty == MYSQL_TYPE_LONGLONG {
                ValueKind::UInt
            } else {
                ValueKind::Int
            }
        }
        MYSQL_TYPE_BIT => ValueKind::UInt,
        MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE => ValueKind::Float,
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => ValueKind::Decimal,
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => ValueKind::Date,
        MYSQL_TYPE_DATETIME
        | MYSQL_TYPE_DATETIME2
        | MYSQL_TYPE_TIMESTAMP
        | MYSQL_TYPE_TIMESTAMP2 => ValueKind::DateTime,
        // MySQL's TIME is a duration (it runs to 838 hours), so it is an interval.
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => ValueKind::Interval,
        MYSQL_TYPE_GEOMETRY | MYSQL_TYPE_VECTOR => ValueKind::Bytes,
        MYSQL_TYPE_TINY_BLOB
        | MYSQL_TYPE_MEDIUM_BLOB
        | MYSQL_TYPE_LONG_BLOB
        | MYSQL_TYPE_BLOB
        | MYSQL_TYPE_VAR_STRING
        | MYSQL_TYPE_STRING
        | MYSQL_TYPE_VARCHAR
            if shape.is_binary() =>
        {
            ValueKind::Bytes
        }
        _ => ValueKind::Text,
    }
}

/// The type's SQL name, as `SHOW COLUMNS` would spell it.
pub fn type_name(shape: &ColumnShape) -> String {
    use ColumnType::*;
    let base = match shape.ty {
        _ if shape.is_boolean() => "TINYINT(1)",
        MYSQL_TYPE_TINY => "TINYINT",
        MYSQL_TYPE_SHORT => "SMALLINT",
        MYSQL_TYPE_INT24 => "MEDIUMINT",
        MYSQL_TYPE_LONG => "INT",
        MYSQL_TYPE_LONGLONG => "BIGINT",
        MYSQL_TYPE_YEAR => "YEAR",
        MYSQL_TYPE_BIT => "BIT",
        MYSQL_TYPE_FLOAT => "FLOAT",
        MYSQL_TYPE_DOUBLE => "DOUBLE",
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => "DECIMAL",
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => "DATE",
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => "DATETIME",
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => "TIMESTAMP",
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => "TIME",
        MYSQL_TYPE_JSON => "JSON",
        MYSQL_TYPE_ENUM => "ENUM",
        MYSQL_TYPE_SET => "SET",
        MYSQL_TYPE_GEOMETRY => "GEOMETRY",
        MYSQL_TYPE_VECTOR => "VECTOR",
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB => {
            if shape.is_binary() {
                "BLOB"
            } else {
                "TEXT"
            }
        }
        MYSQL_TYPE_VAR_STRING | MYSQL_TYPE_VARCHAR => {
            if shape.is_binary() {
                "VARBINARY"
            } else {
                "VARCHAR"
            }
        }
        MYSQL_TYPE_STRING if shape.flags.contains(ColumnFlags::ENUM_FLAG) => "ENUM",
        MYSQL_TYPE_STRING if shape.flags.contains(ColumnFlags::SET_FLAG) => "SET",
        MYSQL_TYPE_STRING => {
            if shape.is_binary() {
                "BINARY"
            } else {
                "CHAR"
            }
        }
        _ => "VARCHAR",
    };
    if shape.unsigned() && !shape.is_boolean() && kind_of(shape).is_numeric() {
        format!("{base} UNSIGNED")
    } else {
        base.to_string()
    }
}

/// A value no calendar holds — `0000-00-00`, `2024-00-00` — reads as the text the server
/// sent rather than as a made-up date: rewritten to `0001-01-01` it would be saved back as a
/// different value than the row held.
fn invalid_date_text(
    (y, m, d): (u16, u8, u8),
    (h, i, s, us): (u8, u8, u8, u32),
    date_only: bool,
) -> Value {
    let mut text = format!("{y:04}-{m:02}-{d:02}");
    if !date_only {
        text.push_str(&format!(" {h:02}:{i:02}:{s:02}"));
        if us > 0 {
            text.push_str(&format!(".{us:06}"));
        }
    }
    Value::Text(text)
}

/// Converts one protocol value of a column.
pub fn convert(shape: &ColumnShape, value: MyValue) -> Value {
    use ColumnType::*;
    match value {
        MyValue::NULL => Value::Null,
        MyValue::Int(i) if shape.is_boolean() => Value::Bool(i != 0),
        MyValue::Int(i) => Value::Int(i),
        MyValue::UInt(u) if shape.is_boolean() => Value::Bool(u != 0),
        MyValue::UInt(u) => i64::try_from(u)
            .ok()
            .filter(|_| kind_of(shape) == ValueKind::Int)
            .map_or(Value::UInt(u), Value::Int),
        MyValue::Float(f) => Value::from_f32(f),
        MyValue::Double(d) => Value::Float(d),
        MyValue::Date(y, m, d, h, i, s, us) => {
            let date_only = matches!(shape.ty, MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE);
            let Some(date) =
                NaiveDate::from_ymd_opt(i32::from(y), u32::from(m), u32::from(d)).filter(|_| y > 0)
            else {
                return invalid_date_text((y, m, d), (h, i, s, us), date_only);
            };
            if date_only {
                Value::Date(date)
            } else {
                let time =
                    NaiveTime::from_hms_micro_opt(u32::from(h), u32::from(i), u32::from(s), us)
                        .unwrap_or_default();
                Value::DateTime(NaiveDateTime::new(date, time))
            }
        }
        MyValue::Time(negative, days, h, i, s, us) => {
            let micros =
                ((i64::from(days) * 24 + i64::from(h)) * 3600 + i64::from(i) * 60 + i64::from(s))
                    * 1_000_000
                    + i64::from(us);
            Value::Interval(Interval::from_micros(if negative {
                -micros
            } else {
                micros
            }))
        }
        MyValue::Bytes(bytes) => from_text(shape, bytes),
    }
}

/// Reads a text-protocol value with its column's type.
fn from_text(shape: &ColumnShape, bytes: Vec<u8>) -> Value {
    use ColumnType::*;
    if kind_of(shape) == ValueKind::Bytes {
        return Value::Bytes(bytes);
    }
    if shape.ty == MYSQL_TYPE_BIT {
        // BIT is sent as its bytes, big-endian, in both protocols.
        let mut n: u64 = 0;
        for b in bytes.iter().take(8) {
            n = (n << 8) | u64::from(*b);
        }
        return Value::UInt(n);
    }
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) => return Value::Bytes(e.into_bytes()),
    };
    let parsed = match kind_of(shape) {
        ValueKind::Bool => text.trim().parse::<i64>().ok().map(|n| Value::Bool(n != 0)),
        ValueKind::Int => text.trim().parse::<i64>().ok().map(Value::Int),
        ValueKind::UInt => text.trim().parse::<u64>().ok().map(Value::UInt),
        ValueKind::Float => text.trim().parse::<f64>().ok().map(Value::Float),
        ValueKind::Decimal => Some(Value::Decimal(text.trim().to_string())),
        ValueKind::Date => parse_date(&text).map(Value::Date),
        ValueKind::DateTime => parse_datetime(&text).map(Value::DateTime),
        ValueKind::Interval => {
            parse_time(&text).map(|us| Value::Interval(Interval::from_micros(us)))
        }
        _ => None,
    };
    parsed.unwrap_or(Value::Text(text))
}

pub fn parse_date(text: &str) -> Option<NaiveDate> {
    let text = text.trim();
    NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
}

pub fn parse_datetime(text: &str) -> Option<NaiveDateTime> {
    let text = text.trim();
    NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f").ok()
}

/// `[-]HHH:MM:SS[.ffffff]` as microseconds.
pub fn parse_time(text: &str) -> Option<i64> {
    let text = text.trim();
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (clock, fraction) = body.split_once('.').unwrap_or((body, ""));
    let mut parts = clock.split(':');
    let h: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let s: i64 = parts.next()?.parse().ok()?;
    let micros: i64 = if fraction.is_empty() {
        0
    } else {
        format!("{fraction:0<6}").get(..6)?.parse().ok()?
    };
    let total = ((h * 60 + m) * 60 + s) * 1_000_000 + micros;
    Some(if negative { -total } else { total })
}

/// A parameter value for the binary protocol.
pub fn to_mysql(value: &Value) -> MyValue {
    match value {
        Value::Null => MyValue::NULL,
        Value::Bool(b) => MyValue::Int(i64::from(*b)),
        Value::Int(i) => MyValue::Int(*i),
        Value::UInt(u) => MyValue::UInt(*u),
        Value::Float(f) if f.is_finite() => MyValue::Double(*f),
        Value::Float(f) => MyValue::Bytes(format_float(*f).into_bytes()),
        Value::Decimal(d) | Value::Text(d) => MyValue::Bytes(d.clone().into_bytes()),
        Value::Bytes(b) => MyValue::Bytes(b.clone()),
        Value::Date(d) => date_value(&d.and_hms_opt(0, 0, 0).unwrap_or_default()),
        Value::DateTime(dt) => date_value(dt),
        // MySQL keeps no offset. The driver turns a zoned parameter into the session zone's
        // time first (`MySqlConnection::bind_values`); only a server that cannot say its zone
        // leaves one here, written in its own offset's time.
        Value::DateTimeTz(dt) => date_value(&dt.naive_local()),
        Value::Time(t) => {
            use chrono::Timelike;
            MyValue::Time(
                false,
                0,
                t.hour() as u8,
                t.minute() as u8,
                t.second() as u8,
                t.nanosecond() / 1000 % 1_000_000,
            )
        }
        Value::Uuid(u) => MyValue::Bytes(u.to_string().into_bytes()),
        // MySQL has no months: an interval with them can only travel as its text.
        Value::Interval(iv) if iv.as_duration_micros().is_none() => {
            MyValue::Bytes(iv.to_string().into_bytes())
        }
        Value::Interval(iv) => {
            let us = iv.as_duration_micros().unwrap_or_default();
            let negative = us < 0;
            let total = us.unsigned_abs();
            let micros = (total % 1_000_000) as u32;
            let secs = total / 1_000_000;
            let days = (secs / 86_400) as u32;
            MyValue::Time(
                negative,
                days,
                ((secs / 3600) % 24) as u8,
                ((secs / 60) % 60) as u8,
                (secs % 60) as u8,
                micros,
            )
        }
    }
}

fn date_value(dt: &NaiveDateTime) -> MyValue {
    use chrono::{Datelike, Timelike};
    // A year the protocol cannot carry (before 0, past 65535) is sent as its text, for the
    // server to refuse, instead of silently becoming the zero date.
    let Ok(year) = u16::try_from(dt.year()) else {
        return MyValue::Bytes(dt.format("%Y-%m-%d %H:%M:%S%.f").to_string().into_bytes());
    };
    MyValue::Date(
        year,
        dt.month() as u8,
        dt.day() as u8,
        dt.hour() as u8,
        dt.minute() as u8,
        dt.second() as u8,
        dt.nanosecond() / 1000 % 1_000_000,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(ty: ColumnType, flags: ColumnFlags, charset: u16, length: u32) -> ColumnShape {
        ColumnShape {
            ty,
            flags,
            charset,
            length,
        }
    }

    const UTF8: u16 = 255;

    #[test]
    fn text_protocol_values_read_with_their_type() {
        let int = shape(ColumnType::MYSQL_TYPE_LONG, ColumnFlags::empty(), UTF8, 11);
        assert_eq!(
            convert(&int, MyValue::Bytes(b"-42".to_vec())),
            Value::Int(-42)
        );
        let dec = shape(
            ColumnType::MYSQL_TYPE_NEWDECIMAL,
            ColumnFlags::empty(),
            UTF8,
            10,
        );
        assert_eq!(
            convert(&dec, MyValue::Bytes(b"12.500".to_vec())),
            Value::Decimal("12.500".into())
        );
        let boolean = shape(ColumnType::MYSQL_TYPE_TINY, ColumnFlags::empty(), UTF8, 1);
        assert_eq!(
            convert(&boolean, MyValue::Bytes(b"1".to_vec())),
            Value::Bool(true)
        );
        let big = shape(
            ColumnType::MYSQL_TYPE_LONGLONG,
            ColumnFlags::UNSIGNED_FLAG,
            UTF8,
            20,
        );
        assert_eq!(
            convert(&big, MyValue::Bytes(b"18446744073709551615".to_vec())),
            Value::UInt(u64::MAX)
        );
        let text = shape(
            ColumnType::MYSQL_TYPE_VAR_STRING,
            ColumnFlags::empty(),
            UTF8,
            255,
        );
        assert_eq!(
            convert(&text, MyValue::Bytes(b"h\xc3\xa9".to_vec())),
            Value::Text("hé".into())
        );
        let blob = shape(
            ColumnType::MYSQL_TYPE_BLOB,
            ColumnFlags::BINARY_FLAG,
            BINARY_CHARSET,
            65535,
        );
        assert_eq!(
            convert(&blob, MyValue::Bytes(vec![0, 255])),
            Value::Bytes(vec![0, 255])
        );
        let bit = shape(
            ColumnType::MYSQL_TYPE_BIT,
            ColumnFlags::UNSIGNED_FLAG,
            BINARY_CHARSET,
            9,
        );
        assert_eq!(convert(&bit, MyValue::Bytes(vec![1, 2])), Value::UInt(258));
    }

    #[test]
    fn dates_times_and_zero_dates() {
        let date = shape(
            ColumnType::MYSQL_TYPE_DATE,
            ColumnFlags::empty(),
            BINARY_CHARSET,
            10,
        );
        assert_eq!(
            convert(&date, MyValue::Bytes(b"2024-02-29".to_vec())),
            Value::Date(NaiveDate::from_ymd_opt(2024, 2, 29).unwrap())
        );
        assert_eq!(
            convert(&date, MyValue::Bytes(b"0000-00-00".to_vec())),
            Value::Text("0000-00-00".into())
        );
        assert_eq!(
            convert(&date, MyValue::Date(0, 0, 0, 0, 0, 0, 0)),
            Value::Text("0000-00-00".into())
        );
        let dt = shape(
            ColumnType::MYSQL_TYPE_DATETIME,
            ColumnFlags::empty(),
            BINARY_CHARSET,
            26,
        );
        let expected = NaiveDate::from_ymd_opt(2024, 1, 2)
            .unwrap()
            .and_hms_micro_opt(3, 4, 5, 120_000)
            .unwrap();
        assert_eq!(
            convert(&dt, MyValue::Bytes(b"2024-01-02 03:04:05.12".to_vec())),
            Value::DateTime(expected)
        );
        assert_eq!(
            convert(&dt, MyValue::Date(2024, 1, 2, 3, 4, 5, 120_000)),
            Value::DateTime(expected)
        );
        assert_eq!(
            convert(&dt, MyValue::Date(2024, 0, 0, 0, 0, 0, 0)),
            Value::Text("2024-00-00 00:00:00".into())
        );
        assert_eq!(
            convert(&dt, MyValue::Bytes(b"0000-00-00 00:00:00".to_vec())),
            Value::Text("0000-00-00 00:00:00".into())
        );
        let time = shape(
            ColumnType::MYSQL_TYPE_TIME,
            ColumnFlags::empty(),
            BINARY_CHARSET,
            10,
        );
        assert_eq!(
            convert(&time, MyValue::Bytes(b"-838:59:59".to_vec())),
            Value::Interval(Interval::from_micros(
                -(838 * 3600 + 59 * 60 + 59) * 1_000_000
            ))
        );
        assert_eq!(
            convert(&time, MyValue::Time(false, 1, 2, 0, 0, 5)),
            Value::Interval(Interval::from_micros(26 * 3_600_000_000 + 5))
        );
    }

    #[test]
    fn type_names_read_like_show_columns() {
        assert_eq!(
            type_name(&shape(
                ColumnType::MYSQL_TYPE_LONG,
                ColumnFlags::UNSIGNED_FLAG,
                UTF8,
                10
            )),
            "INT UNSIGNED"
        );
        assert_eq!(
            type_name(&shape(
                ColumnType::MYSQL_TYPE_BLOB,
                ColumnFlags::empty(),
                UTF8,
                65535
            )),
            "TEXT"
        );
        assert_eq!(
            type_name(&shape(
                ColumnType::MYSQL_TYPE_TINY,
                ColumnFlags::empty(),
                UTF8,
                1
            )),
            "TINYINT(1)"
        );
    }

    #[test]
    fn parameters_keep_their_meaning() {
        assert_eq!(to_mysql(&Value::Bool(true)), MyValue::Int(1));
        assert_eq!(
            to_mysql(&Value::Decimal("1.50".into())),
            MyValue::Bytes(b"1.50".to_vec())
        );
        assert_eq!(
            to_mysql(&Value::Interval(Interval::from_micros(-1_000_001))),
            MyValue::Time(true, 0, 0, 0, 1, 1)
        );
        assert_eq!(
            to_mysql(&Value::Interval(Interval::new(0, 1, 5))),
            MyValue::Time(false, 1, 0, 0, 0, 5)
        );
        let bc = NaiveDate::from_ymd_opt(-5, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        assert!(matches!(to_mysql(&Value::DateTime(bc)), MyValue::Bytes(_)));
    }
}
