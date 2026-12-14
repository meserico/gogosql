//! Cell values. The engine drivers each have
//! their own types, so every provider converts into this one closed set and nothing above the
//! providers ever sees a driver type.

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
use serde::{Deserialize, Serialize};
use std::fmt;

/// The kind of value a column holds, which decides how the grid shows, sorts and exports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ValueKind {
    /// Anything the provider could not map more precisely; shown and written as text.
    #[default]
    Text,
    Bool,
    Int,
    UInt,
    Float,
    /// An exact number, carried as its canonical text so no precision is lost.
    Decimal,
    Bytes,
    Date,
    Time,
    DateTime,
    DateTimeTz,
    Uuid,
    /// A duration or interval.
    Interval,
}

impl ValueKind {
    /// Whether values of this kind are numbers, used to right-align them.
    pub fn is_numeric(self) -> bool {
        matches!(self, Self::Int | Self::UInt | Self::Float | Self::Decimal)
    }
}

/// One cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    /// An exact number in invariant culture, for example `-12.50`.
    Decimal(String),
    Text(String),
    Bytes(Vec<u8>),
    Date(NaiveDate),
    Time(NaiveTime),
    DateTime(NaiveDateTime),
    DateTimeTz(DateTime<FixedOffset>),
    Uuid(uuid::Uuid),
    /// An interval: months, days and microseconds kept apart, as PostgreSQL and DuckDB keep them,
    /// because a month (and, across DST, a day) has no fixed length.
    Interval(Interval),
}

impl Value {
    /// A single-precision float, widened through its shortest text so `0.1f32` reads back as
    /// 0.1 and not as the f64 nearest to the f32 nearest to 0.1. Every engine's `real` decoder
    /// goes through here.
    pub fn from_f32(f: f32) -> Self {
        Value::Float(f.to_string().parse::<f64>().unwrap_or(f64::from(f)))
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// The kind this value belongs to; `Null` reports `Text`.
    pub fn kind(&self) -> ValueKind {
        match self {
            Value::Null | Value::Text(_) => ValueKind::Text,
            Value::Bool(_) => ValueKind::Bool,
            Value::Int(_) => ValueKind::Int,
            Value::UInt(_) => ValueKind::UInt,
            Value::Float(_) => ValueKind::Float,
            Value::Decimal(_) => ValueKind::Decimal,
            Value::Bytes(_) => ValueKind::Bytes,
            Value::Date(_) => ValueKind::Date,
            Value::Time(_) => ValueKind::Time,
            Value::DateTime(_) => ValueKind::DateTime,
            Value::DateTimeTz(_) => ValueKind::DateTimeTz,
            Value::Uuid(_) => ValueKind::Uuid,
            Value::Interval(_) => ValueKind::Interval,
        }
    }

    /// Invariant, round-trippable text: ISO 8601 for dates, base64 for bytes, `true`/`false`.
    /// This is what delimited and text formats write, and what the grid shows.
    pub fn to_invariant_string(&self) -> Option<String> {
        use base64_lite::encode;
        Some(match self {
            Value::Null => return None,
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::UInt(u) => u.to_string(),
            Value::Float(f) => format_float(*f),
            Value::Decimal(d) => d.clone(),
            Value::Text(s) => s.clone(),
            Value::Bytes(b) => encode(b),
            Value::Date(d) => d.format("%Y-%m-%d").to_string(),
            Value::Time(t) => t.format("%H:%M:%S%.f").to_string(),
            Value::DateTime(dt) => dt.format("%Y-%m-%dT%H:%M:%S%.f").to_string(),
            Value::DateTimeTz(dt) => dt.to_rfc3339(),
            Value::Uuid(u) => u.to_string(),
            Value::Interval(iv) => iv.to_string(),
        })
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.to_invariant_string() {
            Some(s) => f.write_str(&s),
            None => f.write_str("NULL"),
        }
    }
}

/// Writes a float in its round-trip form: the shortest text that reads back equal.
pub fn format_float(value: f64) -> String {
    if value.is_nan() {
        "NaN".into()
    } else if value.is_infinite() {
        if value > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        }
    } else {
        format!("{value}")
    }
}

const MICROS_PER_DAY: i64 = 86_400_000_000;

/// An interval in the three separate fields PostgreSQL and DuckDB use. MySQL `TIME`, Oracle
/// `INTERVAL DAY TO SECOND` and plain duration values have no months and fill only `days`/`micros`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
pub struct Interval {
    pub months: i32,
    pub days: i32,
    pub micros: i64,
}

impl Interval {
    pub const fn new(months: i32, days: i32, micros: i64) -> Self {
        Self {
            months,
            days,
            micros,
        }
    }

    /// A plain duration.
    pub const fn from_micros(micros: i64) -> Self {
        Self::new(0, 0, micros)
    }

    /// The interval as a fixed duration (days of 24 hours), or `None` when it has months, which
    /// have no fixed length, or it overflows.
    pub fn as_duration_micros(&self) -> Option<i64> {
        if self.months != 0 {
            return None;
        }
        i64::from(self.days)
            .checked_mul(MICROS_PER_DAY)?
            .checked_add(self.micros)
    }

    /// An approximate length in microseconds (a month counted as 30 days), for sorting and charts.
    pub fn approx_micros(&self) -> f64 {
        (f64::from(self.months) * 30.0 + f64::from(self.days)) * MICROS_PER_DAY as f64
            + self.micros as f64
    }

    /// Reads what [`Interval`]'s `Display` writes: either the constant duration shape
    /// `[-][d.]hh:mm[:ss[.fffffff]]`, or PostgreSQL/DuckDB words such as
    /// `1 year 2 months -3 days 04:05:06.5`.
    pub fn parse(text: &str) -> Option<Self> {
        let t = text.trim();
        if t.is_empty() {
            return None;
        }
        if let Some(iv) = parse_clock_span(t) {
            return Some(iv);
        }
        let mut months: i64 = 0;
        let mut days: i64 = 0;
        let mut micros: i64 = 0;
        let mut tokens = t.split_whitespace().peekable();
        let mut any = false;
        while let Some(token) = tokens.next() {
            if token.contains(':') {
                let iv = parse_clock_span(token)?;
                if iv.days != 0 {
                    return None;
                }
                micros = micros.checked_add(iv.micros)?;
                any = true;
                continue;
            }
            let n: i64 = token.strip_prefix('+').unwrap_or(token).parse().ok()?;
            let unit = tokens.next()?.trim_end_matches(',').to_ascii_lowercase();
            let unit = unit.strip_suffix('s').unwrap_or(&unit).to_string();
            match unit.as_str() {
                "year" => months = months.checked_add(n.checked_mul(12)?)?,
                "mon" | "month" => months = months.checked_add(n)?,
                "week" => days = days.checked_add(n.checked_mul(7)?)?,
                "day" => days = days.checked_add(n)?,
                "hour" => micros = micros.checked_add(n.checked_mul(3_600_000_000)?)?,
                "minute" | "min" => micros = micros.checked_add(n.checked_mul(60_000_000)?)?,
                "second" | "sec" => micros = micros.checked_add(n.checked_mul(1_000_000)?)?,
                "millisecond" | "m" => micros = micros.checked_add(n.checked_mul(1000)?)?,
                "microsecond" | "u" => micros = micros.checked_add(n)?,
                _ => return None,
            }
            any = true;
        }
        if !any {
            return None;
        }
        Some(Self::new(
            i32::try_from(months).ok()?,
            i32::try_from(days).ok()?,
            micros,
        ))
    }
}

/// `[-][d.]hh:mm[:ss[.fffffff]]`; the day part goes to `days`, the clock to `micros`.
fn parse_clock_span(text: &str) -> Option<Interval> {
    let (negative, t) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (first, _) = t.split_once(':')?;
    let (days, clock) = if first.contains('.') {
        let (d, rest) = t.split_once('.')?;
        (d.parse::<i64>().ok()?, rest)
    } else {
        (0, t)
    };
    let parts: Vec<&str> = clock.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(parts[0]) || !digits(parts[1]) {
        return None;
    }
    let h: i64 = parts[0].parse().ok()?;
    let m: i64 = parts[1].parse().ok()?;
    let (s, frac) = match parts.get(2) {
        Some(sec) => {
            let (s, f) = sec.split_once('.').unwrap_or((sec, ""));
            if !digits(s) {
                return None;
            }
            (s.parse::<i64>().ok()?, f)
        }
        None => (0, ""),
    };
    // With a day part the clock is a time of day; without, PostgreSQL allows `26:00:00`.
    if (days != 0 && h > 23) || m > 59 || s > 59 || frac.len() > 7 {
        return None;
    }
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let micros_frac = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<7}")[..6].parse::<i64>().ok()?
    };
    let clock = h
        .checked_mul(60)?
        .checked_add(m)?
        .checked_mul(60)?
        .checked_add(s)?
        .checked_mul(1_000_000)?
        .checked_add(micros_frac)?;
    let days = i32::try_from(days).ok()?;
    Some(if negative {
        Interval::new(0, -days, -clock)
    } else {
        Interval::new(0, days, clock)
    })
}

impl fmt::Display for Interval {
    /// The constant duration format (`[-]d.hh:mm:ss[.ffffff]`) when it reads back as the same
    /// fields: no months, a clock under 24 hours, and days and clock of the same sign.
    /// Otherwise PostgreSQL-style words both PostgreSQL and DuckDB read back, such as
    /// `1 year 2 months 3 days 04:05:06` or `25:00:00` (25 hours are not one day and one hour
    /// across a daylight-saving change).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let same_sign = self.days == 0 || self.micros == 0 || (self.days > 0) == (self.micros > 0);
        match self.as_duration_micros() {
            Some(total) if same_sign && self.micros.abs() < MICROS_PER_DAY => {
                f.write_str(&format_interval(total))
            }
            _ => f.write_str(&self.to_words()),
        }
    }
}

impl Interval {
    /// PostgreSQL-style words both PostgreSQL and DuckDB read as an interval, whatever the
    /// fields hold: `1 year 2 months -3 days 04:05:06.5`.
    pub fn to_words(&self) -> String {
        let mut parts = Vec::new();
        let unit =
            |n: i64, word: &str| format!("{n} {word}{}", if n.abs() == 1 { "" } else { "s" });
        let (years, months) = (self.months / 12, self.months % 12);
        if years != 0 {
            parts.push(unit(years.into(), "year"));
        }
        if months != 0 {
            parts.push(unit(months.into(), "month"));
        }
        if self.days != 0 {
            parts.push(unit(self.days.into(), "day"));
        }
        if self.micros != 0 || parts.is_empty() {
            parts.push(format_clock(self.micros));
        }
        parts.join(" ")
    }
}

/// `[-]hh:mm:ss[.ffffff]` with hours unbounded, as PostgreSQL writes the time part.
fn format_clock(micros: i64) -> String {
    let total = micros.unsigned_abs();
    let frac = total % 1_000_000;
    let secs = total / 1_000_000;
    let mut out = format!(
        "{}{:02}:{:02}:{:02}",
        if micros < 0 { "-" } else { "" },
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    );
    if frac > 0 {
        out.push_str(&format!(".{frac:06}"));
    }
    out
}

impl<'de> Deserialize<'de> for Interval {
    /// Also reads the old form, a bare number of microseconds.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Micros(i64),
            Parts {
                #[serde(default)]
                months: i32,
                #[serde(default)]
                days: i32,
                #[serde(default)]
                micros: i64,
            },
        }
        Ok(match Repr::deserialize(deserializer)? {
            Repr::Micros(us) => Interval::from_micros(us),
            Repr::Parts {
                months,
                days,
                micros,
            } => Interval::new(months, days, micros),
        })
    }
}

/// Writes a duration as `[-]d.hh:mm:ss[.ffffff]`, the constant duration format.
pub fn format_interval(micros: i64) -> String {
    let negative = micros < 0;
    let total = micros.unsigned_abs();
    let frac = total % 1_000_000;
    let secs = total / 1_000_000;
    let (d, h, m, s) = (
        secs / 86_400,
        (secs / 3600) % 24,
        (secs / 60) % 60,
        secs % 60,
    );
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if d > 0 {
        out.push_str(&format!("{d}."));
    }
    out.push_str(&format!("{h:02}:{m:02}:{s:02}"));
    if frac > 0 {
        out.push_str(&format!(".{frac:06}"));
    }
    out
}

/// A tiny base64 encoder/decoder so this crate stays dependency-light.
pub mod base64_lite {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn encode(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            out.push(ALPHABET[(n >> 18) as usize & 63] as char);
            out.push(ALPHABET[(n >> 12) as usize & 63] as char);
            out.push(if chunk.len() > 1 {
                ALPHABET[(n >> 6) as usize & 63] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                ALPHABET[n as usize & 63] as char
            } else {
                '='
            });
        }
        out
    }

    pub fn decode(text: &str) -> Option<Vec<u8>> {
        let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        if !clean.len().is_multiple_of(4) {
            return None;
        }
        let mut out = Vec::with_capacity(clean.len() / 4 * 3);
        let last = clean.len() / 4;
        for (index, chunk) in clean.chunks(4).enumerate() {
            // Padding only ends the last group, and only its last one or two places: "=" in the
            // middle ("QQ=A", "AB==CDEF") is not base64.
            let padding = chunk.iter().rev().take_while(|&&c| c == b'=').count();
            if chunk[..4 - padding].contains(&b'=')
                || padding > 2
                || (padding > 0 && index + 1 != last)
            {
                return None;
            }
            let mut n = 0u32;
            let mut pad = 0;
            for &c in chunk {
                let v = match c {
                    b'A'..=b'Z' => c - b'A',
                    b'a'..=b'z' => c - b'a' + 26,
                    b'0'..=b'9' => c - b'0' + 52,
                    b'+' => 62,
                    b'/' => 63,
                    b'=' => {
                        pad += 1;
                        0
                    }
                    _ => return None,
                };
                n = (n << 6) | u32::from(v);
            }
            out.push((n >> 16) as u8);
            if pad < 2 {
                out.push((n >> 8) as u8);
            }
            if pad < 1 {
                out.push(n as u8);
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_real_is_widened_through_its_shortest_text() {
        assert_eq!(Value::from_f32(0.1), Value::Float(0.1));
        assert_eq!(Value::from_f32(-1.5e-7), Value::Float(-1.5e-7));
    }

    #[test]
    fn base64_refuses_padding_in_the_middle() {
        assert_eq!(base64_lite::decode("QQ=A"), None);
        assert_eq!(base64_lite::decode("QQ==QUJD"), None);
        assert_eq!(base64_lite::decode("Q==="), None);
        assert_eq!(base64_lite::decode("QQ==").unwrap(), b"A");
    }

    #[test]
    fn base64_round_trips() {
        for sample in [&b""[..], b"a", b"ab", b"abc", b"\x00\xff\x10binary"] {
            assert_eq!(
                base64_lite::decode(&base64_lite::encode(sample)).unwrap(),
                sample
            );
        }
    }

    #[test]
    fn intervals_keep_months_and_round_trip() {
        let iv = Interval::new(14, -3, 4 * 3_600_000_000 + 500_000);
        assert_eq!(iv.to_string(), "1 year 2 months -3 days 04:00:00.500000");
        assert_eq!(Interval::parse(&iv.to_string()), Some(iv));
        let neg = Interval::new(-1, 0, -1);
        assert_eq!(Interval::parse(&neg.to_string()), Some(neg));
        let plain = Interval::new(0, 2, 3_600_000_000);
        assert_eq!(plain.to_string(), "2.01:00:00");
        assert_eq!(Interval::parse("2.01:00:00"), Some(plain));
        assert_eq!(
            Interval::parse("-01:00:00"),
            Some(Interval::from_micros(-3_600_000_000))
        );
        assert_eq!(
            Interval::parse("3 mons 1 day"),
            Some(Interval::new(3, 1, 0))
        );
        assert_eq!(Interval::parse("abc"), None);
        assert_eq!(Interval::parse("1 fortnight"), None);
        // 25 hours are not 1 day and 1 hour: the text reads back as the same fields.
        let hours = Interval::new(0, 0, 25 * 3_600_000_000);
        assert_eq!(hours.to_string(), "25:00:00");
        assert_eq!(Interval::parse(&hours.to_string()), Some(hours));
        let mixed = Interval::new(0, 1, -3_600_000_000);
        assert_eq!(Interval::parse(&mixed.to_string()), Some(mixed));
        let negative = Interval::new(0, -1, -3_600_000_000);
        assert_eq!(negative.to_string(), "-1.01:00:00");
        assert_eq!(Interval::parse(&negative.to_string()), Some(negative));
    }

    #[test]
    fn interval_serde_reads_the_old_microsecond_form() {
        let old: Value = serde_json::from_str(r#"{"Interval":5}"#).unwrap();
        assert_eq!(old, Value::Interval(Interval::from_micros(5)));
        let new = Value::Interval(Interval::new(1, 2, 3));
        let json = serde_json::to_string(&new).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), new);
    }

    #[test]
    fn interval_uses_the_constant_duration_format() {
        assert_eq!(format_interval(3_600_000_000 + 1), "01:00:00.000001");
        assert_eq!(format_interval(-86_400_000_000), "-1.00:00:00");
    }
}
