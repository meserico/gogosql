//! Conversion between PostgreSQL's binary wire format and [`Value`].
//!
//! Every column is read as raw bytes and decoded here, so no type the driver crate lacks an
//! implementation for (numeric, money, inet, arrays, ranges, enums, domains) makes a result fail
//! to read. Parameters go the other way as *text*, which the server parses into whatever type the
//! statement expects: a grid edit of an `int4` column with an `i64` would otherwise be refused.

use bytes::BytesMut;
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
use gogosql_abstractions::{Interval, Value, ValueKind, format_float};
use postgres::types::{FromSql, IsNull, Kind, ToSql, Type, to_sql_checked};
use std::error::Error;

type BoxError = Box<dyn Error + Sync + Send>;

/// A column read as its raw bytes; `None` is SQL NULL.
pub struct Raw<'a>(pub Option<&'a [u8]>);

impl<'a> FromSql<'a> for Raw<'a> {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, BoxError> {
        Ok(Raw(Some(raw)))
    }
    fn from_sql_null(_: &Type) -> Result<Self, BoxError> {
        Ok(Raw(None))
    }
    fn accepts(_: &Type) -> bool {
        true
    }
}

/// A parameter sent as text, whatever type the server asks for.
#[derive(Debug)]
pub struct PgParam(pub Value);

impl ToSql for PgParam {
    fn to_sql(&self, _ty: &Type, out: &mut BytesMut) -> Result<IsNull, BoxError> {
        match parameter_text(&self.0) {
            None => Ok(IsNull::Yes),
            Some(text) => {
                out.extend_from_slice(text.as_bytes());
                Ok(IsNull::No)
            }
        }
    }
    fn accepts(_: &Type) -> bool {
        true
    }
    fn encode_format(&self, _ty: &Type) -> postgres::types::Format {
        postgres::types::Format::Text
    }
    to_sql_checked!();
}

/// The text PostgreSQL's input functions read back as the same value.
pub fn parameter_text(value: &Value) -> Option<String> {
    Some(match value {
        Value::Null => return None,
        Value::Bytes(b) => format!(
            "\\x{}",
            b.iter().map(|x| format!("{x:02x}")).collect::<String>()
        ),
        Value::DateTime(dt) => dt.format("%Y-%m-%d %H:%M:%S%.f").to_string(),
        Value::DateTimeTz(dt) => dt.format("%Y-%m-%d %H:%M:%S%.f%:z").to_string(),
        Value::Interval(iv) => format!(
            "{} months {} days {} microseconds",
            iv.months, iv.days, iv.micros
        ),
        other => other.to_invariant_string()?,
    })
}

/// The kind of value a column of this type holds.
pub fn kind_of(ty: &Type) -> ValueKind {
    if let Kind::Domain(base) = ty.kind() {
        return kind_of(base);
    }
    match *ty {
        Type::BOOL => ValueKind::Bool,
        Type::INT2 | Type::INT4 | Type::INT8 | Type::OID => ValueKind::Int,
        Type::FLOAT4 | Type::FLOAT8 => ValueKind::Float,
        Type::NUMERIC | Type::MONEY => ValueKind::Decimal,
        Type::BYTEA => ValueKind::Bytes,
        Type::DATE => ValueKind::Date,
        Type::TIME => ValueKind::Time,
        Type::TIMESTAMP => ValueKind::DateTime,
        Type::TIMESTAMPTZ => ValueKind::DateTimeTz,
        Type::UUID => ValueKind::Uuid,
        Type::INTERVAL => ValueKind::Interval,
        _ => ValueKind::Text,
    }
}

/// The type's name as PostgreSQL's own `format_type` spells it, rather than the internal one.
pub fn type_name(ty: &Type) -> String {
    if let Kind::Array(element) = ty.kind() {
        return format!("{}[]", type_name(element));
    }
    match *ty {
        Type::BOOL => "boolean",
        Type::INT2 => "smallint",
        Type::INT4 => "integer",
        Type::INT8 => "bigint",
        Type::FLOAT4 => "real",
        Type::FLOAT8 => "double precision",
        Type::VARCHAR => "character varying",
        Type::BPCHAR => "character",
        Type::TIMESTAMP => "timestamp without time zone",
        Type::TIMESTAMPTZ => "timestamp with time zone",
        Type::TIME => "time without time zone",
        Type::TIMETZ => "time with time zone",
        Type::VARBIT => "bit varying",
        _ => return ty.name().to_string(),
    }
    .to_string()
}

fn epoch() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2000, 1, 1)
        .unwrap_or_default()
        .and_hms_opt(0, 0, 0)
        .unwrap_or_default()
}

/// Decodes one binary column value. Anything malformed or unknown falls back to text (or bytes
/// when it is not text), so a strange value never fails a whole result.
///
/// `money_scale` is the number of decimals of the session's `lc_monetary` (see
/// [`uses_money`]): a `money` value travels as an integer count of the currency's smallest unit.
pub fn decode(ty: &Type, raw: Option<&[u8]>, money_scale: u32) -> Value {
    let Some(raw) = raw else { return Value::Null };
    decode_value(ty, raw, money_scale).unwrap_or_else(|| fallback(raw))
}

fn fallback(raw: &[u8]) -> Value {
    match std::str::from_utf8(raw) {
        Ok(s) => Value::Text(s.to_string()),
        Err(_) => Value::Bytes(raw.to_vec()),
    }
}

fn be_i16(b: &[u8], at: usize) -> Option<i16> {
    Some(i16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn be_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn be_i32(b: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn be_i64(b: &[u8], at: usize) -> Option<i64> {
    Some(i64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

fn text(raw: &[u8]) -> Option<Value> {
    Some(Value::Text(String::from_utf8_lossy(raw).into_owned()))
}

fn decode_value(ty: &Type, raw: &[u8], money_scale: u32) -> Option<Value> {
    match ty.kind() {
        Kind::Domain(base) => return decode_value(base, raw, money_scale),
        Kind::Enum(_) => return text(raw),
        Kind::Array(element) => return Some(Value::Text(decode_array(element, raw, money_scale)?)),
        Kind::Range(subtype) => return Some(Value::Text(decode_range(subtype, raw, money_scale)?)),
        Kind::Composite(fields) => {
            let types: Vec<Type> = fields.iter().map(|f| f.type_().clone()).collect();
            return Some(Value::Text(decode_composite(&types, raw, money_scale)?));
        }
        _ => {}
    }
    Some(match *ty {
        Type::BOOL => Value::Bool(*raw.first()? != 0),
        Type::INT2 => Value::Int(i64::from(be_i16(raw, 0)?)),
        Type::INT4 => Value::Int(i64::from(be_i32(raw, 0)?)),
        Type::INT8 => Value::Int(be_i64(raw, 0)?),
        Type::OID | Type::XID | Type::CID => Value::Int(i64::from(be_u32(raw, 0)?)),
        Type::FLOAT4 => Value::from_f32(f32::from_be_bytes(raw.get(0..4)?.try_into().ok()?)),
        Type::FLOAT8 => Value::Float(f64::from_be_bytes(raw.get(0..8)?.try_into().ok()?)),
        Type::NUMERIC => decode_numeric(raw)?,
        Type::MONEY => Value::Decimal(money_text(be_i64(raw, 0)?, money_scale)),
        Type::BYTEA => Value::Bytes(raw.to_vec()),
        // `"char"` is one byte of the database encoding, read like any other text.
        Type::CHAR => return text(raw.get(..1)?),
        Type::DATE => {
            let days = be_i32(raw, 0)?;
            match days {
                i32::MAX => Value::Text("infinity".into()),
                i32::MIN => Value::Text("-infinity".into()),
                _ => Value::Date(
                    epoch()
                        .date()
                        .checked_add_signed(Duration::days(i64::from(days)))?,
                ),
            }
        }
        Type::TIME => Value::Time(time_from_micros(be_i64(raw, 0)?)?),
        Type::TIMETZ => {
            let time = time_from_micros(be_i64(raw, 0)?)?;
            // The offset is stored in seconds *west* of UTC.
            let offset = FixedOffset::west_opt(be_i32(raw, 8)?)?;
            Value::Text(format!(
                "{}{}",
                gogosql_sql::format_time_of_day(&time),
                offset
            ))
        }
        Type::TIMESTAMP => match be_i64(raw, 0)? {
            i64::MAX => Value::Text("infinity".into()),
            i64::MIN => Value::Text("-infinity".into()),
            us => Value::DateTime(epoch().checked_add_signed(Duration::microseconds(us))?),
        },
        Type::TIMESTAMPTZ => match be_i64(raw, 0)? {
            i64::MAX => Value::Text("infinity".into()),
            i64::MIN => Value::Text("-infinity".into()),
            us => {
                let utc = epoch().checked_add_signed(Duration::microseconds(us))?;
                Value::DateTimeTz(DateTime::from_naive_utc_and_offset(
                    utc,
                    FixedOffset::east_opt(0)?,
                ))
            }
        },
        Type::INTERVAL => decode_interval(raw)?,
        Type::UUID => Value::Uuid(uuid::Uuid::from_slice(raw.get(0..16)?).ok()?),
        Type::JSONB => {
            // A version byte, then the document as text.
            if raw.first() != Some(&1) {
                return None;
            }
            return text(&raw[1..]);
        }
        Type::INET | Type::CIDR => Value::Text(decode_inet(raw)?),
        Type::MACADDR | Type::MACADDR8 => Value::Text(
            raw.iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(":"),
        ),
        Type::BIT | Type::VARBIT => Value::Text(decode_bits(raw)?),
        Type::TEXT
        | Type::VARCHAR
        | Type::BPCHAR
        | Type::NAME
        | Type::UNKNOWN
        | Type::JSON
        | Type::XML => {
            return text(raw);
        }
        _ => return None,
    })
}

/// Whether [`decode`] reads every value of this type from the binary wire format, its elements
/// and fields included. A result holding any other type (`record`, `regclass`, `point`,
/// `tsvector`, `pg_lsn`, an extension's type…) is read through text instead (see
/// `crate::params::text_rendering`), so the server renders it and no binary bytes are shown.
pub fn has_binary_decoder(ty: &Type) -> bool {
    match ty.kind() {
        Kind::Domain(inner) | Kind::Array(inner) | Kind::Range(inner) => has_binary_decoder(inner),
        Kind::Composite(fields) => fields.iter().all(|f| has_binary_decoder(f.type_())),
        Kind::Enum(_) => true,
        Kind::Simple => matches!(
            *ty,
            Type::BOOL
                | Type::INT2
                | Type::INT4
                | Type::INT8
                | Type::OID
                | Type::XID
                | Type::CID
                | Type::FLOAT4
                | Type::FLOAT8
                | Type::NUMERIC
                | Type::MONEY
                | Type::BYTEA
                | Type::CHAR
                | Type::DATE
                | Type::TIME
                | Type::TIMETZ
                | Type::TIMESTAMP
                | Type::TIMESTAMPTZ
                | Type::INTERVAL
                | Type::UUID
                | Type::JSONB
                | Type::INET
                | Type::CIDR
                | Type::MACADDR
                | Type::MACADDR8
                | Type::BIT
                | Type::VARBIT
                | Type::TEXT
                | Type::VARCHAR
                | Type::BPCHAR
                | Type::NAME
                | Type::UNKNOWN
                | Type::JSON
                | Type::XML
        ),
        _ => false,
    }
}

fn time_from_micros(us: i64) -> Option<NaiveTime> {
    let secs = u32::try_from(us.div_euclid(1_000_000)).ok()?;
    let nanos = u32::try_from(us.rem_euclid(1_000_000)).ok()? * 1000;
    // 24:00:00 is a valid PostgreSQL time; chrono reads it as a leap second of 23:59:59.
    if secs >= 86_400 {
        return NaiveTime::from_hms_nano_opt(23, 59, 59, 1_000_000_000 + nanos.min(999_999_999));
    }
    NaiveTime::from_num_seconds_from_midnight_opt(secs, nanos)
}

/// Months, days and microseconds stay apart, exactly as PostgreSQL stores them.
fn decode_interval(raw: &[u8]) -> Option<Value> {
    let micros = be_i64(raw, 0)?;
    let days = be_i32(raw, 8)?;
    let months = be_i32(raw, 12)?;
    Some(Value::Interval(Interval::new(months, days, micros)))
}

/// Base-10000 digits with a weight and a display scale, written out as exact decimal text.
pub fn decode_numeric(raw: &[u8]) -> Option<Value> {
    let ndigits = usize::try_from(be_i16(raw, 0)?).ok()?;
    let weight = i32::from(be_i16(raw, 2)?);
    let sign = be_u16(raw, 4)?;
    let dscale = usize::from(be_u16(raw, 6)?);
    match sign {
        0xC000 => return Some(Value::Text("NaN".into())),
        0xD000 => return Some(Value::Text("Infinity".into())),
        0xF000 => return Some(Value::Text("-Infinity".into())),
        _ => {}
    }
    let mut digits = Vec::with_capacity(ndigits);
    for i in 0..ndigits {
        digits.push(be_i16(raw, 8 + i * 2)?);
    }
    let digit = |index: i32| -> i16 {
        if index < 0 {
            0
        } else {
            digits.get(index as usize).copied().unwrap_or(0)
        }
    };
    let mut out = String::new();
    if sign == 0x4000 {
        out.push('-');
    }
    if weight < 0 {
        out.push('0');
    } else {
        for i in 0..=weight {
            if i == 0 {
                out.push_str(&digit(i).to_string());
            } else {
                out.push_str(&format!("{:04}", digit(i)));
            }
        }
    }
    if dscale > 0 {
        let mut fraction = String::new();
        let mut index = weight + 1;
        while fraction.len() < dscale {
            fraction.push_str(&format!("{:04}", digit(index)));
            index += 1;
        }
        fraction.truncate(dscale);
        out.push('.');
        out.push_str(&fraction);
    }
    if out == "-0" || (out.starts_with("-0") && out[1..].chars().all(|c| c == '0' || c == '.')) {
        out.remove(0);
    }
    Some(Value::Decimal(out))
}

fn decode_inet(raw: &[u8]) -> Option<String> {
    let family = *raw.first()?;
    let bits = *raw.get(1)?;
    let is_cidr = *raw.get(2)? != 0;
    let len = usize::from(*raw.get(3)?);
    let addr = raw.get(4..4 + len)?;
    // The family byte and the address length must agree: a malformed value reads as unknown
    // instead of indexing past a short address.
    let (text, max) = if family == 2 || len == 4 {
        let octets: [u8; 4] = addr.try_into().ok()?;
        (std::net::Ipv4Addr::from(octets).to_string(), 32)
    } else {
        let octets: [u8; 16] = addr.try_into().ok()?;
        (std::net::Ipv6Addr::from(octets).to_string(), 128)
    };
    Some(if is_cidr || bits != max {
        format!("{text}/{bits}")
    } else {
        text
    })
}

fn decode_bits(raw: &[u8]) -> Option<String> {
    let len = usize::try_from(be_i32(raw, 0)?).ok()?;
    let data = raw.get(4..)?;
    Some(
        (0..len)
            .map(|i| {
                if data.get(i / 8).is_some_and(|b| b & (0x80 >> (i % 8)) != 0) {
                    '1'
                } else {
                    '0'
                }
            })
            .collect(),
    )
}

/// An element as it appears inside an array, range or row literal.
fn element_text(ty: &Type, raw: Option<&[u8]>, quote_special: &[char], money_scale: u32) -> String {
    let value = decode(ty, raw, money_scale);
    let text = match &value {
        Value::Null => return "NULL".into(),
        Value::Bytes(b) => format!(
            "\\\\x{}",
            b.iter().map(|x| format!("{x:02x}")).collect::<String>()
        ),
        Value::DateTime(dt) => dt.format("%Y-%m-%d %H:%M:%S%.f").to_string(),
        Value::DateTimeTz(dt) => dt.format("%Y-%m-%d %H:%M:%S%.f%:z").to_string(),
        Value::Float(f) => format_float(*f),
        other => other.to_invariant_string().unwrap_or_default(),
    };
    let needs_quotes = text.is_empty()
        || text.eq_ignore_ascii_case("NULL")
        || text
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '\\' || quote_special.contains(&c));
    if needs_quotes && !matches!(value, Value::Bytes(_)) {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        text
    }
}

/// Reads one length-prefixed element; returns it and the position after it.
fn read_element(raw: &[u8], at: usize) -> Option<(Option<&[u8]>, usize)> {
    let len = be_i32(raw, at)?;
    if len < 0 {
        return Some((None, at + 4));
    }
    let len = len as usize;
    Some((Some(raw.get(at + 4..at + 4 + len)?), at + 4 + len))
}

/// A (possibly multi-dimensional) array in PostgreSQL's own text form: `{1,2,NULL}`.
pub fn decode_array(element: &Type, raw: &[u8], money_scale: u32) -> Option<String> {
    let ndim = usize::try_from(be_i32(raw, 0)?).ok()?;
    if ndim == 0 {
        return Some("{}".into());
    }
    // Every dimension takes 8 header bytes and every element at least 4, so a header claiming
    // more than the buffer holds is refused before anything is allocated for it.
    if ndim > raw.len() / 8 {
        return None;
    }
    let mut dims = Vec::with_capacity(ndim);
    let mut bounds = Vec::with_capacity(ndim);
    for d in 0..ndim {
        dims.push(usize::try_from(be_i32(raw, 12 + d * 8)?).ok()?);
        bounds.push(be_i32(raw, 16 + d * 8)?);
    }
    let mut at = 12 + ndim * 8;
    let total = dims
        .iter()
        .try_fold(1usize, |product, d| product.checked_mul(*d))?;
    let mut items = Vec::with_capacity(total.min(raw.len() / 4));
    for _ in 0..total {
        let (value, next) = read_element(raw, at)?;
        items.push(element_text(element, value, &[',', '{', '}'], money_scale));
        at = next;
    }
    fn nest(items: &[String], dims: &[usize]) -> String {
        if dims.len() == 1 {
            return format!("{{{}}}", items.join(","));
        }
        let chunk = items.len() / dims[0].max(1);
        let parts: Vec<String> = items
            .chunks(chunk.max(1))
            .map(|c| nest(c, &dims[1..]))
            .collect();
        format!("{{{}}}", parts.join(","))
    }
    // Lower bounds other than 1 are part of the value; PostgreSQL writes them as a prefix.
    let prefix = if bounds.iter().all(|b| *b == 1) {
        String::new()
    } else {
        let ranges: String = bounds
            .iter()
            .zip(&dims)
            .map(|(lower, len)| format!("[{lower}:{}]", i64::from(*lower) + *len as i64 - 1))
            .collect();
        format!("{ranges}=")
    };
    Some(format!("{prefix}{}", nest(&items, &dims)))
}

fn decode_range(subtype: &Type, raw: &[u8], money_scale: u32) -> Option<String> {
    let flags = *raw.first()?;
    if flags & 0x01 != 0 {
        return Some("empty".into());
    }
    let mut at = 1;
    let mut lower = String::new();
    let mut upper = String::new();
    if flags & 0x08 == 0 {
        let (v, next) = read_element(raw, at)?;
        lower = element_text(subtype, v, &[',', '(', ')', '[', ']'], money_scale);
        at = next;
    }
    if flags & 0x10 == 0 {
        let (v, _) = read_element(raw, at)?;
        upper = element_text(subtype, v, &[',', '(', ')', '[', ']'], money_scale);
    }
    let open = if flags & 0x02 != 0 { '[' } else { '(' };
    let close = if flags & 0x04 != 0 { ']' } else { ')' };
    Some(format!("{open}{lower},{upper}{close}"))
}

fn decode_composite(types: &[Type], raw: &[u8], money_scale: u32) -> Option<String> {
    let count = usize::try_from(be_i32(raw, 0)?).ok()?;
    let mut at = 4;
    let mut parts = Vec::with_capacity(count);
    for i in 0..count {
        let (value, next) = read_element(raw, at + 4)?;
        at = next;
        parts.push(match (value, types.get(i)) {
            (None, _) => String::new(),
            (Some(v), Some(ty)) => element_text(ty, Some(v), &[',', '(', ')'], money_scale),
            (Some(v), None) => String::from_utf8_lossy(v).into_owned(),
        });
    }
    Some(format!("({})", parts.join(",")))
}

/// A `money` amount from its count of the smallest currency unit and the locale's decimals.
fn money_text(units: i64, scale: u32) -> String {
    let sign = if units < 0 { "-" } else { "" };
    let abs = units.unsigned_abs();
    match 10u64.checked_pow(scale) {
        Some(divisor) if scale > 0 => format!(
            "{sign}{}.{:0width$}",
            abs / divisor,
            abs % divisor,
            width = scale as usize
        ),
        _ => format!("{sign}{abs}"),
    }
}

/// Whether a value of this type holds `money` anywhere (itself, a domain over it, or an
/// element of an array, range or row), so the session's money scale must be known to decode it.
pub fn uses_money(ty: &Type) -> bool {
    if *ty == Type::MONEY {
        return true;
    }
    match ty.kind() {
        Kind::Domain(inner) | Kind::Array(inner) | Kind::Range(inner) => uses_money(inner),
        Kind::Composite(fields) => fields.iter().any(|f| uses_money(f.type_())),
        _ => false,
    }
}

/// Decodes the text a simple-protocol query returned; it carries no type, so it stays text.
pub fn simple_text(value: Option<&str>) -> Value {
    value.map_or(Value::Null, |s| Value::Text(s.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The decoder with the usual two-decimal money scale.
    fn decode(ty: &Type, raw: Option<&[u8]>) -> Value {
        super::decode(ty, raw, 2)
    }

    #[test]
    fn money_follows_the_locale_scale() {
        let raw = 1000i64.to_be_bytes();
        assert_eq!(
            super::decode(&Type::MONEY, Some(&raw), 0),
            Value::Decimal("1000".into())
        );
        assert_eq!(
            super::decode(&Type::MONEY, Some(&raw), 2),
            Value::Decimal("10.00".into())
        );
        assert_eq!(
            super::decode(&Type::MONEY, Some(&raw), 3),
            Value::Decimal("1.000".into())
        );
        let raw = (-5i64).to_be_bytes();
        assert_eq!(
            super::decode(&Type::MONEY, Some(&raw), 3),
            Value::Decimal("-0.005".into())
        );
        assert!(uses_money(&Type::MONEY_ARRAY));
        assert!(!uses_money(&Type::NUMERIC));
    }

    fn numeric(ndigits: i16, weight: i16, sign: u16, dscale: u16, digits: &[i16]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&ndigits.to_be_bytes());
        v.extend_from_slice(&weight.to_be_bytes());
        v.extend_from_slice(&sign.to_be_bytes());
        v.extend_from_slice(&dscale.to_be_bytes());
        for d in digits {
            v.extend_from_slice(&d.to_be_bytes());
        }
        v
    }

    #[test]
    fn malformed_inet_and_array_headers_read_as_unknown_without_a_panic() {
        // IPv4 family with a two-byte address.
        assert_eq!(decode_inet(&[2, 32, 0, 2, 10, 0]), None);
        assert_eq!(
            decode_inet(&[2, 32, 0, 4, 10, 0, 0, 1]).as_deref(),
            Some("10.0.0.1")
        );
        // Two dimensions whose sizes multiply past usize.
        let mut raw = Vec::new();
        for v in [2i32, 0, 23] {
            raw.extend_from_slice(&v.to_be_bytes());
        }
        for _ in 0..2 {
            raw.extend_from_slice(&i32::MAX.to_be_bytes());
            raw.extend_from_slice(&1i32.to_be_bytes());
        }
        assert_eq!(decode_array(&Type::INT4, &raw, 2), None);
        // A dimension count far beyond the buffer.
        let mut raw = Vec::new();
        for v in [i32::MAX, 0, 23] {
            raw.extend_from_slice(&v.to_be_bytes());
        }
        assert_eq!(decode_array(&Type::INT4, &raw, 2), None);
    }

    #[test]
    fn numeric_is_written_exactly() {
        // 12345.678 = [1, 2345, 6780], weight 1, scale 3
        assert_eq!(
            decode(&Type::NUMERIC, Some(&numeric(3, 1, 0, 3, &[1, 2345, 6780]))),
            Value::Decimal("12345.678".into())
        );
        assert_eq!(
            decode(&Type::NUMERIC, Some(&numeric(1, -1, 0x4000, 4, &[1]))),
            Value::Decimal("-0.0001".into())
        );
        assert_eq!(
            decode(&Type::NUMERIC, Some(&numeric(1, -2, 0, 8, &[1]))),
            Value::Decimal("0.00000001".into())
        );
        assert_eq!(
            decode(&Type::NUMERIC, Some(&numeric(0, 0, 0, 2, &[]))),
            Value::Decimal("0.00".into())
        );
        assert_eq!(
            decode(&Type::NUMERIC, Some(&numeric(1, 2, 0, 0, &[5]))),
            Value::Decimal("500000000".into())
        );
        assert_eq!(
            decode(&Type::NUMERIC, Some(&numeric(0, 0, 0xC000, 0, &[]))),
            Value::Text("NaN".into())
        );
    }

    #[test]
    fn integers_floats_and_bools() {
        assert_eq!(
            decode(&Type::INT4, Some(&(-7i32).to_be_bytes())),
            Value::Int(-7)
        );
        assert_eq!(
            decode(&Type::INT8, Some(&(1i64 << 40).to_be_bytes())),
            Value::Int(1 << 40)
        );
        assert_eq!(
            decode(&Type::FLOAT4, Some(&0.1f32.to_be_bytes())),
            Value::Float(0.1)
        );
        assert_eq!(decode(&Type::BOOL, Some(&[1])), Value::Bool(true));
        assert_eq!(decode(&Type::INT4, None), Value::Null);
    }

    #[test]
    fn dates_and_timestamps_count_from_2000() {
        assert_eq!(
            decode(&Type::DATE, Some(&1i32.to_be_bytes())),
            Value::Date(NaiveDate::from_ymd_opt(2000, 1, 2).unwrap())
        );
        let us: i64 = 86_400_000_000 + 1_500_000;
        let expected = NaiveDate::from_ymd_opt(2000, 1, 2)
            .unwrap()
            .and_hms_micro_opt(0, 0, 1, 500_000)
            .unwrap();
        assert_eq!(
            decode(&Type::TIMESTAMP, Some(&us.to_be_bytes())),
            Value::DateTime(expected)
        );
        match decode(&Type::TIMESTAMPTZ, Some(&us.to_be_bytes())) {
            Value::DateTimeTz(dt) => assert_eq!(dt.naive_utc(), expected),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            decode(&Type::DATE, Some(&i32::MAX.to_be_bytes())),
            Value::Text("infinity".into())
        );
    }

    #[test]
    fn intervals_keep_months_days_and_time_apart() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&3_600_000_000i64.to_be_bytes());
        raw.extend_from_slice(&1i32.to_be_bytes());
        raw.extend_from_slice(&0i32.to_be_bytes());
        assert_eq!(
            decode(&Type::INTERVAL, Some(&raw)),
            Value::Interval(Interval::new(0, 1, 3_600_000_000))
        );
        raw[12..16].copy_from_slice(&14i32.to_be_bytes());
        assert_eq!(
            decode(&Type::INTERVAL, Some(&raw)),
            Value::Interval(Interval::new(14, 1, 3_600_000_000))
        );
    }

    #[test]
    fn arrays_are_written_as_postgresql_text() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&1i32.to_be_bytes()); // ndim
        raw.extend_from_slice(&1i32.to_be_bytes()); // has nulls
        raw.extend_from_slice(&25u32.to_be_bytes()); // text
        raw.extend_from_slice(&3i32.to_be_bytes()); // length
        raw.extend_from_slice(&1i32.to_be_bytes()); // lower bound
        for item in [Some("a"), None, Some("b c")] {
            match item {
                Some(s) => {
                    raw.extend_from_slice(&(s.len() as i32).to_be_bytes());
                    raw.extend_from_slice(s.as_bytes());
                }
                None => raw.extend_from_slice(&(-1i32).to_be_bytes()),
            }
        }
        assert_eq!(
            decode(&Type::TEXT_ARRAY, Some(&raw)),
            Value::Text("{a,NULL,\"b c\"}".into())
        );
        // A lower bound other than one is kept, as PostgreSQL writes it.
        raw[16..20].copy_from_slice(&0i32.to_be_bytes());
        assert_eq!(
            decode(&Type::TEXT_ARRAY, Some(&raw)),
            Value::Text("[0:2]={a,NULL,\"b c\"}".into())
        );
    }

    #[test]
    fn types_without_a_binary_decoder_are_read_as_text() {
        assert!(has_binary_decoder(&Type::INT4_ARRAY));
        assert!(has_binary_decoder(&Type::TSTZ_RANGE));
        for ty in [
            Type::RECORD,
            Type::REGPROC,
            Type::REGCLASS,
            Type::POINT,
            Type::TS_VECTOR,
            Type::PG_LSN,
            Type::REGCLASS_ARRAY,
            Type::RECORD_ARRAY,
        ] {
            assert!(!has_binary_decoder(&ty), "{ty}");
        }
        // `"char"` is text of the database encoding, not a Latin-1 code point.
        assert_eq!(decode(&Type::CHAR, Some(b"a")), Value::Text("a".into()));
    }

    #[test]
    fn json_uuid_and_inet() {
        assert_eq!(
            decode(&Type::JSONB, Some(b"\x01{\"a\":1}")),
            Value::Text("{\"a\":1}".into())
        );
        assert_eq!(decode(&Type::JSON, Some(b"[1]")), Value::Text("[1]".into()));
        let id = uuid::Uuid::new_v4();
        assert_eq!(decode(&Type::UUID, Some(id.as_bytes())), Value::Uuid(id));
        assert_eq!(
            decode(&Type::INET, Some(&[2, 32, 0, 4, 10, 0, 0, 1])),
            Value::Text("10.0.0.1".into())
        );
        assert_eq!(
            decode(&Type::CIDR, Some(&[2, 24, 1, 4, 10, 0, 0, 0])),
            Value::Text("10.0.0.0/24".into())
        );
    }

    #[test]
    fn parameters_are_sent_as_text_the_server_parses() {
        assert_eq!(
            parameter_text(&Value::Bytes(vec![0xde, 0xad])).as_deref(),
            Some("\\xdead")
        );
        assert_eq!(parameter_text(&Value::Bool(true)).as_deref(), Some("true"));
        assert_eq!(parameter_text(&Value::Null), None);
        assert_eq!(
            parameter_text(&Value::Interval(Interval::new(14, -2, 5))).as_deref(),
            Some("14 months -2 days 5 microseconds")
        );
    }
}
