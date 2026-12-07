//! The composite formatting the string tables use: placeholders
//! `{index[,alignment][:format]}`, `{{`/`}}` escapes, and the numeric formats `N`, `F`, `D`, `P`,
//! `G`, `X` plus simple custom patterns such as `0.##` and `#,##0.00`, and the plural
//! placeholder `{index, plural, one {...} other {...}}`.
//!
//! Arguments arrive as strings (the notification and error models carry them that way); a
//! numeric format is applied when the argument parses as a number, otherwise the text is used
//! as-is.

/// Number separators of a culture.
struct NumberStyle {
    group: &'static str,
    decimal: &'static str,
    percent_space: bool,
}

fn style(culture: &str) -> NumberStyle {
    match culture {
        "it" => NumberStyle {
            group: ".",
            decimal: ",",
            percent_space: false,
        },
        "es" => NumberStyle {
            group: ".",
            decimal: ",",
            percent_space: true,
        },
        "de" => NumberStyle {
            group: ".",
            decimal: ",",
            percent_space: true,
        },
        // French groups digits with the narrow no-break space (as ICU does).
        "fr" => NumberStyle {
            group: "\u{202F}",
            decimal: ",",
            percent_space: true,
        },
        _ => NumberStyle {
            group: ",",
            decimal: ".",
            percent_space: false,
        },
    }
}

/// Formats a composite template. Returns `None` for a malformed template or a placeholder that
/// names a missing argument, so the caller can fall back to the raw
/// template.
///
/// Besides the plain placeholders, a template can choose its words by the count an argument
/// holds with a plural placeholder, `{0, plural, one {# row} other {# rows}}`: see
/// [`crate::plural`] for the categories each culture uses.
pub fn format_composite<S: AsRef<str>>(
    template: &str,
    args: &[S],
    culture: &str,
) -> Option<String> {
    let mut out = String::with_capacity(template.len() + 16);
    write_composite(template, args, culture, None, &mut out)?;
    Some(out)
}

/// Appends a formatted template to `out`. `count` is the argument a plural branch is being
/// written for: inside a branch `#` stands for it.
fn write_composite<S: AsRef<str>>(
    template: &str,
    args: &[S],
    culture: &str,
    count: Option<&str>,
    out: &mut String,
) -> Option<()> {
    let mut chars = template.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '{' => {
                if chars.peek().map(|(_, c)| *c) == Some('{') {
                    chars.next();
                    out.push('{');
                    continue;
                }
                // The body runs to the matching brace: a plural placeholder nests its branches.
                let start = at + 1;
                let mut depth = 1usize;
                let mut end = None;
                for (inner_at, inner) in chars.by_ref() {
                    match inner {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = Some(inner_at);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let body = &template[start..end?];
                match plural_parts(body) {
                    Some((index, branches)) => write_plural(index, branches, args, culture, out)?,
                    None => out.push_str(&render_placeholder(body, args, culture)?),
                }
            }
            '}' => {
                if chars.peek().map(|(_, c)| *c) == Some('}') {
                    chars.next();
                    out.push('}');
                } else {
                    return None;
                }
            }
            // `#` is the count, grouped the way `{0:N0}` groups it; a count that is not an
            // integer is written as it came.
            '#' if count.is_some() => {
                let count = count.unwrap_or_default();
                if count.parse::<i64>().is_ok() {
                    out.push_str(&format_value(count, "N0", culture));
                } else {
                    out.push_str(count);
                }
            }
            other => out.push(other),
        }
    }
    Some(())
}

/// Splits `0, plural, one {...} other {...}` into the argument index text and the branches;
/// `None` when the body is not a plural placeholder.
fn plural_parts(body: &str) -> Option<(&str, &str)> {
    let (index, rest) = body.split_once(',')?;
    let (kind, branches) = rest.split_once(',')?;
    (kind.trim() == "plural").then_some((index, branches))
}

/// Writes the branch of a plural placeholder that matches its argument: an exact `=N` branch
/// first, then the culture's category, then `other`, which every plural placeholder must have.
fn write_plural<S: AsRef<str>>(
    index: &str,
    branches: &str,
    args: &[S],
    culture: &str,
    out: &mut String,
) -> Option<()> {
    let index: usize = index.trim().parse().ok()?;
    let argument = args.get(index)?.as_ref();
    let parsed = parse_branches(branches)?;
    let exact = parsed.iter().find(|(selector, _)| {
        selector
            .strip_prefix('=')
            .is_some_and(|n| n.trim() == argument.trim())
    });
    let category = crate::plural::category(culture, argument).keyword();
    let branch = exact
        .or_else(|| parsed.iter().find(|(selector, _)| *selector == category))
        .or_else(|| parsed.iter().find(|(selector, _)| *selector == "other"))?;
    write_composite(branch.1, args, culture, Some(argument.trim()), out)
}

/// The `selector {text}` pairs of a plural placeholder. A selector is a CLDR category keyword
/// or `=N`; a missing `other` branch, an unknown keyword or an unbalanced brace is malformed.
fn parse_branches(branches: &str) -> Option<Vec<(&str, &str)>> {
    let mut parsed = Vec::with_capacity(3);
    let mut rest = branches.trim_start();
    while !rest.is_empty() {
        let open = rest.find('{')?;
        let selector = rest[..open].trim();
        let valid = crate::plural::KEYWORDS.contains(&selector)
            || selector
                .strip_prefix('=')
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        if !valid {
            return None;
        }
        let mut depth = 0usize;
        let mut close = None;
        for (at, c) in rest[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + at);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close = close?;
        parsed.push((selector, &rest[open + 1..close]));
        rest = rest[close + 1..].trim_start();
    }
    parsed
        .iter()
        .any(|(selector, _)| *selector == "other")
        .then_some(parsed)
}

fn render_placeholder<S: AsRef<str>>(body: &str, args: &[S], culture: &str) -> Option<String> {
    let (head, spec) = match body.split_once(':') {
        Some((head, spec)) => (head, spec),
        None => (body, ""),
    };
    let (index, alignment) = match head.split_once(',') {
        Some((index, alignment)) => (index, Some(alignment.trim().parse::<i32>().ok()?)),
        None => (head, None),
    };
    let index: usize = index.trim().parse().ok()?;
    let argument = args.get(index)?.as_ref();
    let text = if spec.is_empty() {
        argument.to_owned()
    } else {
        format_value(argument, spec, culture)
    };
    Some(match alignment {
        Some(width) if width > 0 => format!("{text:>width$}", width = width as usize),
        Some(width) if width < 0 => format!("{text:<width$}", width = (-width) as usize),
        _ => text,
    })
}

/// Applies a format specifier to one argument.
pub fn format_value(argument: &str, spec: &str, culture: &str) -> String {
    let Ok(number) = argument.trim().parse::<f64>() else {
        return argument.to_owned();
    };
    if !number.is_finite() {
        return argument.to_owned();
    }
    let style = style(culture);
    let mut letters = spec.chars();
    let letter = letters.next().unwrap_or('G');
    let rest: String = letters.collect();
    let precision = if rest.is_empty() {
        None
    } else if let Ok(p) = rest.parse::<usize>() {
        Some(p.min(30))
    } else {
        return custom(number, spec, &style);
    };
    match letter.to_ascii_uppercase() {
        'N' => fixed(number, precision.unwrap_or(2), true, &style),
        'F' => fixed(number, precision.unwrap_or(2), false, &style),
        'D' if number.fract() == 0.0 => {
            // {:.0} writes every digit of the value, where a cast to u128 saturated past 3.4e38.
            let digits = format!("{:.0}", number.abs());
            let padded = format!("{digits:0>width$}", width = precision.unwrap_or(0));
            if number < 0.0 {
                format!("-{padded}")
            } else {
                padded
            }
        }
        'X' if number.fract() == 0.0 && number >= 0.0 && number < u128::MAX as f64 => {
            let hex = if letter == 'x' {
                format!("{:x}", number as u128)
            } else {
                format!("{:X}", number as u128)
            };
            format!("{hex:0>width$}", width = precision.unwrap_or(0))
        }
        'P' => {
            let body = fixed(number * 100.0, precision.unwrap_or(2), true, &style);
            if style.percent_space {
                format!("{body}\u{00A0}%")
            } else {
                format!("{body}%")
            }
        }
        'G' => general(argument.trim(), number, &style),
        _ => custom(number, spec, &style),
    }
}

/// Rounds half away from zero, as the numeric formats do.
fn round_away(number: f64, decimals: usize) -> f64 {
    let factor = 10f64.powi(i32::try_from(decimals).unwrap_or(i32::MAX));
    let scaled = number * factor;
    // Past 2^53 a float has no fraction left to round, and scaling a huge value overflowed to
    // infinity: such a value is already as rounded as it can be.
    if !scaled.is_finite() || scaled.abs() >= 9_007_199_254_740_992.0 {
        return number;
    }
    scaled.round() / factor
}

fn fixed(number: f64, decimals: usize, grouped: bool, style: &NumberStyle) -> String {
    let rounded = round_away(number, decimals);
    let text = format!("{:.*}", decimals, rounded.abs());
    let (integer, fraction) = match text.split_once('.') {
        Some((integer, fraction)) => (integer.to_owned(), Some(fraction.to_owned())),
        None => (text, None),
    };
    let integer = if grouped {
        group(&integer, style.group)
    } else {
        integer
    };
    let mut out = String::new();
    if rounded < 0.0 && rounded != 0.0 {
        out.push('-');
    }
    out.push_str(&integer);
    if let Some(fraction) = fraction {
        out.push_str(style.decimal);
        out.push_str(&fraction);
    }
    out
}

fn group(digits: &str, separator: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    let len = digits.len();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push_str(separator);
        }
        out.push(c);
    }
    out
}

fn general(original: &str, number: f64, style: &NumberStyle) -> String {
    // Keep the shortest round-trip text, only swapping the decimal separator.
    let text = if original.contains(['e', 'E']) {
        format!("{number}")
    } else {
        original.to_owned()
    };
    let text = text.trim_start_matches('+');
    text.replace('.', style.decimal)
}

/// Custom numeric patterns: `0` (required digit), `#` (optional digit), `.` (decimal point),
/// `,` (grouping, when between digit placeholders), `%` (percent) and literal text around them.
/// A `;` section separator picks the negative section for negative numbers.
fn custom(number: f64, spec: &str, style: &NumberStyle) -> String {
    let sections: Vec<&str> = spec.split(';').collect();
    let (pattern, negative_section) =
        if number < 0.0 && sections.len() > 1 && !sections[1].is_empty() {
            (sections[1], true)
        } else {
            (sections[0], false)
        };
    let is_placeholder = |c: char| matches!(c, '0' | '#' | '.' | ',');
    let first = pattern.find(['0', '#']);
    let Some(first) = first else {
        return pattern.to_owned();
    };
    let last = pattern.rfind(|c: char| is_placeholder(c)).unwrap_or(first);
    let prefix = &pattern[..first];
    let core = &pattern[first..=last];
    let suffix = &pattern[last + 1..];

    let (integer_part, fraction_part) = match core.split_once('.') {
        Some((integer, fraction)) => (integer, fraction),
        None => (core, ""),
    };
    let grouped = integer_part.trim_end_matches(',').contains(',');
    let min_integer = integer_part.chars().filter(|c| *c == '0').count();
    let min_fraction = fraction_part.chars().filter(|c| *c == '0').count();
    let max_fraction = fraction_part
        .chars()
        .filter(|c| *c == '0' || *c == '#')
        .count();

    let mut value = number.abs();
    if pattern.contains('%') {
        value *= 100.0;
    }
    let rounded = round_away(value, max_fraction);
    let text = format!("{:.*}", max_fraction, rounded);
    let (integer, fraction) = match text.split_once('.') {
        Some((integer, fraction)) => (integer.to_owned(), fraction.to_owned()),
        None => (text, String::new()),
    };
    let mut fraction = fraction;
    while fraction.len() > min_fraction && fraction.ends_with('0') {
        fraction.pop();
    }
    let mut integer = if integer == "0" && min_integer == 0 {
        String::new()
    } else {
        integer
    };
    while integer.len() < min_integer {
        integer.insert(0, '0');
    }
    if grouped {
        integer = group(&integer, style.group);
    }

    let mut out = String::new();
    if number < 0.0 && !negative_section && (rounded != 0.0) {
        out.push('-');
    }
    out.push_str(prefix);
    out.push_str(&integer);
    if !fraction.is_empty() {
        out.push_str(style.decimal);
        out.push_str(&fraction);
    }
    out.push_str(suffix);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huge_numbers_keep_their_digits() {
        assert_eq!(round_away(1e300, 2), 1e300);
        assert!(!format_value("1e300", "N2", "en").contains("inf"));
        assert_eq!(format_value("1e40", "D", "en"), format!("{:.0}", 1e40));
        assert!(!format_value("1e40", "X", "en").starts_with("FFFF"));
    }

    fn f(template: &str, args: &[&str], culture: &str) -> Option<String> {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        format_composite(template, &args, culture)
    }

    #[test]
    fn plain_placeholders_and_escapes() {
        assert_eq!(
            f("{0} rows in {1}", &["5", "t"], "en").unwrap(),
            "5 rows in t"
        );
        assert_eq!(f("{{literal}} {0}", &["x"], "en").unwrap(), "{literal} x");
        assert_eq!(f("[{0,4}|{0,-4}]", &["ab"], "en").unwrap(), "[  ab|ab  ]");
    }

    #[test]
    fn malformed_templates_fail() {
        assert!(f("{0", &["a"], "en").is_none());
        assert!(f("a } b", &["a"], "en").is_none());
        assert!(f("{1}", &["a"], "en").is_none());
        assert!(f("{x}", &["a"], "en").is_none());
        assert!(f("{0, plural, one {# row}}", &["1"], "en").is_none());
        assert!(f("{0, plural, single {a} other {b}}", &["1"], "en").is_none());
        assert!(f("{0, plural, one {a} other {b}", &["1"], "en").is_none());
    }

    #[test]
    fn plural_placeholders_pick_the_branch_of_the_count() {
        let rows = "{0, plural, one {# row} other {# rows}}";
        assert_eq!(f(rows, &["1"], "en").unwrap(), "1 row");
        assert_eq!(f(rows, &["0"], "en").unwrap(), "0 rows");
        assert_eq!(f(rows, &["2"], "en").unwrap(), "2 rows");
        // French puts 0 in "one"; a non-number falls to "other".
        assert_eq!(f(rows, &["0"], "fr").unwrap(), "0 row");
        assert_eq!(f(rows, &["n/a"], "en").unwrap(), "n/a rows");
        // Exact branches win, nested placeholders and escapes work inside a branch.
        let tables = "{0, plural, =0 {none} one {one of {1:N0}} other {# of {1:N0} {{x}}}}";
        assert_eq!(f(tables, &["0", "1500"], "en").unwrap(), "none");
        assert_eq!(f(tables, &["1", "1500"], "de").unwrap(), "one of 1.500");
        assert_eq!(f(tables, &["3", "1500"], "en").unwrap(), "3 of 1,500 {x}");
        // `#` outside a plural branch stays literal.
        assert_eq!(f("# {0}", &["1"], "en").unwrap(), "# 1");
        // "many" falls back to "other" when a template has no such branch.
        assert_eq!(f(rows, &["1000000"], "it").unwrap(), "1.000.000 rows");
        assert_eq!(
            f(
                "{0, plural, one {a} many {m} other {o}}",
                &["1000000"],
                "es"
            )
            .unwrap(),
            "m"
        );
    }

    #[test]
    fn numeric_formats_follow_culture() {
        assert_eq!(f("{0:N0}", &["1234567"], "en").unwrap(), "1,234,567");
        assert_eq!(f("{0:N0}", &["1234567"], "de").unwrap(), "1.234.567");
        assert_eq!(f("{0:N2}", &["1234.5"], "it").unwrap(), "1.234,50");
        assert_eq!(f("{0:N2}", &["-0.125"], "en").unwrap(), "-0.13");
        assert_eq!(f("{0:F1}", &["2.25"], "en").unwrap(), "2.3");
        assert_eq!(f("{0:D5}", &["42"], "en").unwrap(), "00042");
        assert_eq!(f("{0:X}", &["255"], "en").unwrap(), "FF");
        assert_eq!(f("{0:P0}", &["0.5"], "en").unwrap(), "50%");
        assert_eq!(
            f("{0:N0}", &["not a number"], "en").unwrap(),
            "not a number"
        );
    }

    #[test]
    fn custom_patterns() {
        assert_eq!(f("{0:0.##}", &["3.14159"], "en").unwrap(), "3.14");
        assert_eq!(f("{0:0.##}", &["3"], "en").unwrap(), "3");
        assert_eq!(f("{0:0.##}", &["3.5"], "it").unwrap(), "3,5");
        assert_eq!(f("{0:#,##0.00}", &["1234.5"], "en").unwrap(), "1,234.50");
        assert_eq!(f("{0:0.0} MB", &["1.25"], "en").unwrap(), "1.3 MB");
        assert_eq!(f("{0:0.##}", &["-2.5"], "en").unwrap(), "-2.5");
    }
}
