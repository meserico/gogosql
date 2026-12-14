//! Text rules shared by the formats: how a value is written into a text file, what XML can hold,
//! how sheets are named.

use chrono::{NaiveDateTime, NaiveTime, Timelike};
use gogosql_abstractions::{Interval, Value, base64_lite};
use std::collections::HashSet;

/// The platform's own line break, so the files read naturally on each system.
pub const NEW_LINE: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// How a missing value is shown by the formats written for people to read (the HTML and
/// Markdown tables), so it never looks like an empty text.
pub const NULL_DISPLAY: &str = "NULL";

/// Formats a value for a text file. One spelling whatever the machine (a dot as the decimal
/// separator, no digit grouping) is deliberate: a file whose numbers and dates depend on the
/// machine that produced it cannot be read back reliably anywhere else. Timestamps are written as
/// `yyyy-mm-ddThh:mm:ss.fffffff`, seven fractional digits.
pub fn format_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Int(i) => i.to_string(),
        Value::UInt(u) => u.to_string(),
        Value::Float(f) => format_double(*f),
        Value::Decimal(d) => d.clone(),
        Value::Text(s) => s.clone(),
        Value::Bytes(b) => base64_lite::encode(b),
        Value::Date(d) => d.format("%Y-%m-%d").to_string(),
        Value::Time(t) => format_time_round_trip(t),
        Value::DateTime(dt) => format_datetime_round_trip(dt),
        Value::DateTimeTz(dt) => {
            format!(
                "{}{}",
                format_datetime_round_trip(&dt.naive_local()),
                dt.format("%:z")
            )
        }
        Value::Uuid(u) => u.to_string(),
        Value::Interval(iv) => format_interval_text(iv),
    }
}

/// `yyyy-MM-ddTHH:mm:ss.fffffff`, the round-trip shape for a date and time of no particular zone.
pub fn format_datetime_round_trip(value: &NaiveDateTime) -> String {
    format!(
        "{}T{}",
        value.format("%Y-%m-%d"),
        format_time_round_trip(&value.time())
    )
}

/// `HH:mm:ss.fffffff`, the round-trip shape for a time of day.
pub fn format_time_round_trip(value: &NaiveTime) -> String {
    let ticks = value.nanosecond() % 1_000_000_000 / 100;
    format!("{}.{ticks:07}", value.format("%H:%M:%S"))
}

/// An interval as text: a fixed duration as `[-][d.]hh:mm:ss`, one with months in
/// PostgreSQL-style words (`1 year 2 months 3 days 04:05:06`), which [`parse_interval`] reads back.
pub fn format_interval_text(value: &Interval) -> String {
    match value.as_duration_micros() {
        Some(us) => format_time_span(us),
        None => value.to_words(),
    }
}

/// Reads what [`format_interval_text`] writes (and a bare number of days), keeping a day part
/// apart from the time, so PostgreSQL and DuckDB intervals survive an export and import.
pub fn parse_interval(text: &str) -> Option<Interval> {
    Interval::parse(text).or_else(|| parse_time_span(text).map(Interval::from_micros))
}

/// A duration as `[-][d.]hh:mm:ss[.fffffff]`: an optional sign, an optional day count, the time.
pub fn format_time_span(micros: i64) -> String {
    let negative = micros < 0;
    let total = micros.unsigned_abs();
    let ticks = (total % 1_000_000) * 10;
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
    if ticks > 0 {
        out.push_str(&format!(".{ticks:07}"));
    }
    out
}

/// Writes a double as the shortest text that reads back equal, switching to
/// `E` notation from 1E-05 down and from 1E+15 up.
pub fn format_double(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    // Rust's `{:e}` gives the shortest round-trip digits: "1.2345e-5".
    let sci = format!("{value:e}");
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-4..15).contains(&exponent) {
        // Rust's plain formatting is also shortest round-trip and never uses an exponent.
        return format!("{value}");
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{mantissa}E{sign}{:02}", exponent.abs())
}

/// Removes the characters XML 1.0 cannot represent.
///
/// XML 1.0 cannot hold most control characters at all, escaped or not. A single NUL in a text
/// column used to fail a whole XML or OpenDocument export; such characters are dropped instead,
/// which is the only thing XML allows.
pub fn xml_sanitize(value: &str) -> std::borrow::Cow<'_, str> {
    if value.chars().all(is_xml_char) {
        std::borrow::Cow::Borrowed(value)
    } else {
        std::borrow::Cow::Owned(value.chars().filter(|c| is_xml_char(*c)).collect())
    }
}

fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..)
}

/// Escapes text content with line breaks entitized: a CR is
/// written as an entity, because written raw the reader's line-ending normalization turns every
/// `\r\n` in the data into `\n`.
pub fn xml_escape_text(value: &str, out: &mut String) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            _ => out.push(c),
        }
    }
}

/// Escapes an attribute value: quotes, and every line break and tab, which attribute-value
/// normalization would otherwise turn into spaces.
pub fn xml_escape_attribute(value: &str, out: &mut String) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#xD;"),
            '\n' => out.push_str("&#xA;"),
            '\t' => out.push_str("&#x9;"),
            _ => out.push(c),
        }
    }
}

/// Characters a spreadsheet refuses in a sheet name.
const REFUSED_IN_SHEET_NAMES: &str = "[]:*?/\\";

/// Gives a table a sheet name no other sheet of the file has.
///
/// Spreadsheets refuse a few characters in a sheet name, and Excel a name longer than 31
/// characters or differing from another only by case: a workbook breaking those rules does not
/// open at all. Two tables called the same in different schemas get a number. `taken` holds the
/// names already given, lower-cased; `max_length` of zero means no limit.
pub fn unique_sheet_name(name: &str, taken: &mut HashSet<String>, max_length: usize) -> String {
    let replaced: String = name
        .chars()
        .map(|c| {
            if c.is_control() || REFUSED_IN_SHEET_NAMES.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut cleaned = replaced.trim().trim_matches('\'').to_string();
    if cleaned.is_empty() {
        cleaned = "Sheet".into();
    }

    let mut candidate = cut(&cleaned, max_length);
    let mut suffix = 2;
    while !taken.insert(candidate.to_lowercase()) {
        let tail = format!(" ({suffix})");
        let room = if max_length > 0 {
            max_length.saturating_sub(tail.chars().count())
        } else {
            0
        };
        candidate = cut(&cleaned, room) + &tail;
        suffix += 1;
    }
    candidate
}

fn cut(text: &str, max_length: usize) -> String {
    if max_length > 0 && text.chars().count() > max_length {
        text.chars()
            .take(max_length)
            .collect::<String>()
            .trim_end()
            .to_string()
    } else {
        text.to_string()
    }
}

/// Whether `c` may start an XML 1.0 name (the NameStartChar production, without `:`, which
/// would make the name a namespace prefix).
fn is_xml_name_start(c: char) -> bool {
    matches!(c,
        'A'..='Z' | '_' | 'a'..='z'
        | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}'
        | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}'
        | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

/// Whether `c` may follow the first character of an XML 1.0 name (NameChar, without `:`).
fn is_xml_name_char(c: char) -> bool {
    is_xml_name_start(c)
        || matches!(c,
            '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

/// Turns a column name into a legal XML element name: by the XML 1.0 productions, not by what
/// Unicode calls alphanumeric (`²` is a digit to Unicode and no name character to XML).
pub fn to_element_name(name: &str) -> String {
    if name.is_empty() {
        return "column".into();
    }
    let mut out: String = name
        .chars()
        .map(|c| if is_xml_name_char(c) { c } else { '_' })
        .collect();
    // An XML name may not start with a digit, a dot, a hyphen or a combining mark.
    if !out.chars().next().is_some_and(is_xml_name_start) {
        out.insert(0, '_');
    }
    out
}

/// Reads a decimal number written with a dot as the decimal separator and no grouping (optional sign, digits,
/// optional fraction, optional exponent, surrounding spaces) and returns its plain spelling, or
/// `None` when it is not one or does not fit a 96-bit decimal (28 to 29 significant digits): the
/// rule for inferring a decimal column from text.
pub fn parse_decimal(text: &str) -> Option<String> {
    plain_decimal(text, 28, 29)
}

/// [`parse_decimal`] without the 96-bit bound: any exact number up to
/// [`EXACT_DECIMAL_DIGITS`] digits on either side of the point, for values that already are
/// numbers (a JSON number, a `NUMERIC(38, x)` value) and must never be rounded through a double.
pub fn parse_exact_decimal(text: &str) -> Option<String> {
    plain_decimal(text, EXACT_DECIMAL_DIGITS, EXACT_DECIMAL_DIGITS)
}

/// The most digits [`parse_exact_decimal`] keeps on either side of the point; past it the
/// spelling stays text.
pub const EXACT_DECIMAL_DIGITS: usize = 1000;

fn plain_decimal(text: &str, max_fraction: usize, max_significant: usize) -> Option<String> {
    let t = text.trim();
    let (negative, body) = match t.as_bytes().first()? {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], body[i + 1..].parse::<i32>().ok()?),
        None => (body, 0),
    };
    let (whole, fraction) = match mantissa.split_once('.') {
        Some((w, f)) => (w, f),
        None => (mantissa, ""),
    };
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    if !whole.bytes().all(|b| b.is_ascii_digit()) || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Shift the decimal point by the exponent over the digit string.
    let digits: String = format!("{whole}{fraction}");
    let mut point = whole.len() as i64 + i64::from(exponent);
    // Bound the shift before padding with zeros: a huge exponent must not allocate gigabytes.
    // Out of range it can only be zero (all digits zero) or not fit a decimal.
    let limit = (digits.len() + max_significant + 1) as i64;
    if point > limit || point < -((max_fraction + 1) as i64) {
        if digits.bytes().all(|b| b == b'0') {
            point = point.clamp(0, digits.len() as i64);
        } else {
            return None;
        }
    }
    let mut digits = digits;
    if point < 0 {
        digits = "0".repeat((-point) as usize) + &digits;
        point = 0;
    }
    let point = point as usize;
    if point > digits.len() {
        digits.push_str(&"0".repeat(point - digits.len()));
    }
    let (int_part, frac_part) = digits.split_at(point);
    let int_part = int_part.trim_start_matches('0');
    let int_part = if int_part.is_empty() { "0" } else { int_part };
    let significant = format!("{int_part}{frac_part}")
        .trim_start_matches('0')
        .len();
    if frac_part.len() > max_fraction
        || significant > max_significant
        || int_part.len() > max_significant
    {
        return None;
    }
    let mut out = String::new();
    if negative && (int_part != "0" || frac_part.bytes().any(|b| b != b'0')) {
        out.push('-');
    }
    out.push_str(int_part);
    if !frac_part.is_empty() {
        out.push('.');
        out.push_str(frac_part);
    }
    Some(out)
}

/// The number of digits after the decimal point of a decimal's spelling.
pub fn decimal_scale(text: &str) -> usize {
    text.split_once('.').map(|(_, f)| f.len()).unwrap_or(0)
}

/// Reads a signed 64-bit integer, surrounding spaces and a sign allowed.
pub fn parse_long(text: &str) -> Option<i64> {
    let t = text.trim();
    let t = t.strip_prefix('+').unwrap_or(t);
    t.parse::<i64>().ok()
}

/// Reads a duration in its constant shape `[-][d.]hh:mm[:ss[.fffffff]]` into microseconds.
pub fn parse_time_span(text: &str) -> Option<i64> {
    let t = text.trim();
    let (negative, t) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t),
    };
    let (days, clock) = match t.split_once(':') {
        Some((first, _)) if first.contains('.') => {
            let (d, rest) = t.split_once('.')?;
            (i64::try_from(d.parse::<u64>().ok()?).ok()?, rest)
        }
        Some(_) => (0, t),
        None => {
            // A bare number is a number of days.
            return t
                .parse::<i64>()
                .ok()?
                .checked_mul(86_400_000_000)
                .map(|d| if negative { -d } else { d });
        }
    };
    let parts: Vec<&str> = clock.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    // Unsigned parts: a sign belongs only in front of the whole span.
    let h = i64::from(parts[0].parse::<u32>().ok()?);
    let m = i64::from(parts[1].parse::<u32>().ok()?);
    let (s, frac) = match parts.get(2) {
        Some(sec) => match sec.split_once('.') {
            Some((s, f)) => (i64::from(s.parse::<u32>().ok()?), f),
            None => (i64::from(sec.parse::<u32>().ok()?), ""),
        },
        None => (0, ""),
    };
    if h > 23 || m > 59 || s > 59 || frac.len() > 7 || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let micros_frac = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<7}")[..6].parse::<i64>().ok()?
    };
    let total = days
        .checked_mul(24)?
        .checked_add(h)?
        .checked_mul(60)?
        .checked_add(m)?
        .checked_mul(60)?
        .checked_add(s)?
        .checked_mul(1_000_000)?
        .checked_add(micros_frac)?;
    Some(if negative { -total } else { total })
}

/// The largest integer a double holds exactly (2^53).
pub(crate) const MAX_EXACT: u64 = 1 << 53;

/// Whether a decimal written as a spreadsheet number keeps every digit: at most 15 significant
/// digits and no exponent. Longer ones stay text, as the database has them.
pub(crate) fn decimal_fits_double(text: &str) -> bool {
    let t = text.trim().trim_start_matches(['-', '+']);
    if t.contains(['e', 'E']) {
        return false;
    }
    let digits: String = t.chars().filter(|c| *c != '.').collect();
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    digits.trim_start_matches('0').trim_end_matches('0').len() <= 15
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huge_exponents_and_spans_do_not_blow_up() {
        assert_eq!(parse_decimal("1e2147483647"), None);
        assert_eq!(parse_decimal("1e-2147483648"), None);
        assert_eq!(parse_decimal("0e999999999"), Some("0".into()));
        assert_eq!(parse_decimal("1.5e2"), Some("150".into()));
        assert_eq!(parse_time_span("9223372036854775807"), None);
        assert_eq!(parse_time_span("99999999999999.23:59:59"), None);
        assert_eq!(parse_time_span("1.00:00:01"), Some(86_401_000_000));
        assert_eq!(parse_time_span("00:-5:00"), None);
        assert_eq!(parse_time_span("1.-3:00:00"), None);
        assert_eq!(parse_time_span("-1.-3:00:00"), None);
    }

    #[test]
    fn doubles_are_written_in_their_shortest_round_trip_form() {
        assert_eq!(format_double(12.5), "12.5");
        assert_eq!(format_double(1.0), "1");
        assert_eq!(format_double(1e21), "1E+21");
        assert_eq!(format_double(1e15), "1E+15");
        assert_eq!(format_double(123456789012345.0), "123456789012345");
        assert_eq!(format_double(0.0001), "0.0001");
        assert_eq!(format_double(0.00001), "1E-05");
        assert_eq!(format_double(f64::NAN), "NaN");
    }

    #[test]
    fn decimals_parse_with_a_dot_and_no_grouping() {
        assert_eq!(parse_decimal("1.50").as_deref(), Some("1.50"));
        assert_eq!(parse_decimal("1e3").as_deref(), Some("1000"));
        assert_eq!(parse_decimal("-0.25").as_deref(), Some("-0.25"));
        assert_eq!(parse_decimal("1.5e-2").as_deref(), Some("0.015"));
        assert_eq!(parse_decimal("1,5"), None);
        assert_eq!(parse_decimal("abc"), None);
        assert_eq!(parse_decimal("."), None);
    }

    #[test]
    fn intervals_with_months_round_trip_as_text() {
        for iv in [
            Interval::new(14, -3, 5_000_001),
            Interval::new(0, 2, 3_600_000_000),
            Interval::new(-1, 0, 0),
            Interval::from_micros(-90_000_000),
        ] {
            assert_eq!(parse_interval(&format_interval_text(&iv)), Some(iv));
        }
        assert_eq!(
            parse_interval("3"),
            Some(Interval::from_micros(3 * 86_400_000_000))
        );
    }

    #[test]
    fn time_spans_round_trip() {
        for micros in [0, 1, 3_600_000_000, -86_400_000_001, 90_061_500_000] {
            assert_eq!(parse_time_span(&format_time_span(micros)), Some(micros));
        }
    }

    #[test]
    fn xml_drops_what_it_cannot_hold() {
        assert_eq!(xml_sanitize("ab\0c"), "abc");
        assert_eq!(xml_sanitize("a\tb\r\n"), "a\tb\r\n");
        assert_eq!(xml_sanitize("emoji \u{1F600}"), "emoji \u{1F600}");
    }

    #[test]
    fn element_names_are_legal() {
        assert_eq!(to_element_name("order total"), "order_total");
        assert_eq!(to_element_name("2024"), "_2024");
        assert_eq!(to_element_name(""), "column");
        assert_eq!(to_element_name("name"), "name");
        // Unicode digits and symbols that XML does not take as name characters.
        assert_eq!(to_element_name("m²"), "m_");
        assert_eq!(to_element_name("½x"), "_x");
        assert_eq!(to_element_name("città"), "città");
        assert_eq!(to_element_name("\u{300}a"), "_\u{300}a");
    }

    #[test]
    fn sheet_names_are_valid_and_unique() {
        let mut taken = HashSet::new();
        assert_eq!(unique_sheet_name("a/b", &mut taken, 31), "a_b");
        assert_eq!(unique_sheet_name("A/B", &mut taken, 31), "A_B (2)");
        assert_eq!(unique_sheet_name("'quoted'", &mut taken, 31), "quoted");
        assert_eq!(unique_sheet_name("   ", &mut taken, 31), "Sheet");
        let long = "x".repeat(40);
        let first = unique_sheet_name(&long, &mut taken, 31);
        assert_eq!(first.len(), 31);
        let second = unique_sheet_name(&long, &mut taken, 31);
        assert_eq!(second, format!("{} (2)", "x".repeat(27)));
        assert_eq!(second.len(), 31);
        // Without a limit nothing is cut.
        let mut open = HashSet::new();
        assert_eq!(unique_sheet_name(&long, &mut open, 0), long);
    }
}

/// Text made safe for a `--` comment of a written script: every line break (CR, LF, NEL and the
/// Unicode line and paragraph separators) becomes a space, so a name that holds one cannot end the
/// comment and put the rest of itself on an executable line. The one rule for every comment a
/// script writer or the INSERT sink emits.
pub(crate) fn comment_text(text: &str) -> std::borrow::Cow<'_, str> {
    const BREAKS: [char; 5] = ['\r', '\n', '\u{85}', '\u{2028}', '\u{2029}'];
    if !text.contains(BREAKS) {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(text.replace("\r\n", " ").replace(BREAKS, " "))
}

#[cfg(test)]
mod exact_tests {
    use super::*;

    #[test]
    fn exact_decimals_keep_every_digit() {
        let big = "12345678901234567890123456789012345678";
        assert_eq!(parse_decimal(big), None);
        assert_eq!(parse_exact_decimal(big).as_deref(), Some(big));
        assert_eq!(
            parse_exact_decimal("-0.12345678901234567890123456789012345").as_deref(),
            Some("-0.12345678901234567890123456789012345")
        );
        assert_eq!(parse_exact_decimal("1e999999999"), None);
    }

    #[test]
    fn comment_text_has_no_line_break() {
        assert_eq!(
            comment_text("x\nDROP TABLE t;\u{2028}y\r\nz"),
            "x DROP TABLE t; y z"
        );
        assert!(matches!(
            comment_text("plain"),
            std::borrow::Cow::Borrowed(_)
        ));
    }
}
