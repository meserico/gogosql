//! CLDR cardinal plural rules for the shipped cultures, used by the plural placeholder
//! `{0, plural, one {# row} other {# rows}}` of the string tables.
//!
//! The rules follow CLDR (operands: `i` integer digits, `v` count of visible fraction digits):
//!
//! | Culture | `one` | `many` |
//! |---|---|---|
//! | en, de | `i = 1 and v = 0` | — |
//! | it | `i = 1 and v = 0` | `i != 0 and i % 1000000 = 0 and v = 0` |
//! | es | `n = 1` | `i != 0 and i % 1000000 = 0 and v = 0` |
//! | fr | `i = 0,1` | `i != 0 and i % 1000000 = 0 and v = 0` |
//!
//! Everything else is `other`. A template need not write a `many` branch: the formatter falls
//! back to `other`.

/// The category keywords a plural placeholder may name (CLDR's full set, so a translation can
/// never be rejected for naming one its culture does not use).
pub const KEYWORDS: [&str; 6] = ["zero", "one", "two", "few", "many", "other"];

/// A CLDR plural category, limited to those the shipped cultures produce.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluralCategory {
    One,
    Many,
    Other,
}

impl PluralCategory {
    /// The keyword a plural placeholder uses for this category.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::One => "one",
            Self::Many => "many",
            Self::Other => "other",
        }
    }
}

/// The category of a count written as text (`"1"`, `"1.5"`, `"-3"`) in a culture. Text that is
/// not a plain decimal number is `other`.
pub fn category(culture: &str, number: &str) -> PluralCategory {
    let text = number.trim().trim_start_matches(['-', '+']);
    let (integer, fraction) = text.split_once('.').unwrap_or((text, ""));
    if integer.is_empty() || !integer.chars().all(|c| c.is_ascii_digit()) {
        return PluralCategory::Other;
    }
    if !fraction.chars().all(|c| c.is_ascii_digit()) {
        return PluralCategory::Other;
    }
    let integer = match integer.trim_start_matches('0') {
        "" => "0",
        digits => digits,
    };
    // `i` saturates for huge counts: they are never 0 or 1, and the million test uses the digits.
    let i: u64 = integer.parse().unwrap_or(u64::MAX);
    let v = fraction.len();
    let million = v == 0 && i != 0 && integer.ends_with("000000");
    match culture {
        "fr" if i <= 1 => PluralCategory::One,
        "es" if i == 1 && fraction.chars().all(|c| c == '0') => PluralCategory::One,
        "en" | "de" | "it" if i == 1 && v == 0 => PluralCategory::One,
        "it" | "es" | "fr" if million => PluralCategory::Many,
        _ => PluralCategory::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::PluralCategory::{Many, One, Other};
    use super::*;

    #[test]
    fn categories_per_culture() {
        // (culture, 0, 1, 2, 5, 1000000, 1.5)
        let cases = [
            ("en", [Other, One, Other, Other, Other, Other]),
            ("de", [Other, One, Other, Other, Other, Other]),
            ("it", [Other, One, Other, Other, Many, Other]),
            ("es", [Other, One, Other, Other, Many, Other]),
            ("fr", [One, One, Other, Other, Many, One]),
        ];
        for (culture, expected) in cases {
            let got = ["0", "1", "2", "5", "1000000", "1.5"].map(|n| category(culture, n));
            assert_eq!(got, expected, "{culture}");
        }
    }

    #[test]
    fn decimals_and_text() {
        assert_eq!(category("en", "1.0"), Other);
        assert_eq!(category("es", "1.0"), One);
        assert_eq!(category("it", "-1"), One);
        assert_eq!(category("en", "abc"), Other);
        assert_eq!(category("it", "2000000"), Many);
        assert_eq!(category("it", "1000001"), Other);
        assert_eq!(category("fr", "99999999999999999999000000"), Many);
    }
}
