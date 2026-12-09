//! Client-side parameters and variables in an editor script:
//! `:name`, `?`, `&var` / `&&var` and `${var}`. They are found only in code — never inside a
//! string, a comment or a quoted identifier — and replaced by the text the user gave before the
//! statement reaches the engine.
//!
//! Strategy pattern: how a value is written ([`ParameterValue`]) is chosen per parameter by the
//! user (a text literal, a number, raw SQL, NULL), and [`substitute`] only splices the result.

use crate::tokenizer::{TokenKind, tokenize};
use gogosql_abstractions::SplitterOptions;
use std::collections::HashMap;

/// How a parameter is written in the script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParameterStyle {
    /// `:name` (Oracle-style binds).
    Named,
    /// `?`, numbered from one in order of appearance.
    Positional,
    /// `&name` or `&&name` (Oracle script substitution variables).
    Ampersand,
    /// `${name}` (variables, templates).
    Template,
}

/// One occurrence of a parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parameter {
    /// The name the user is asked about; a positional parameter is named `1`, `2`, …
    pub name: String,
    pub style: ParameterStyle,
    /// Byte range of the whole reference (`:name`, `${x}`) in the scanned text.
    pub start: usize,
    pub end: usize,
}

/// What the user typed for a parameter, and how it is to be written.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ParameterKind {
    /// A quoted, escaped string literal.
    #[default]
    Text,
    /// Written as typed, after checking it is a number.
    Number,
    /// Spliced as typed: an expression, a list, a table name.
    Raw,
    /// `NULL`, whatever was typed.
    Null,
}

/// A value for one parameter.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParameterValue {
    pub text: String,
    pub kind: ParameterKind,
}

impl ParameterValue {
    /// The SQL the value becomes; `escape` writes a whole string literal, quotes and prefix
    /// included (the dialect's `escape_literal`: `N'…'` on SQL Server, `E'…'` where needed).
    pub fn render(&self, escape: &dyn Fn(&str) -> String) -> Result<String, String> {
        match self.kind {
            ParameterKind::Null => Ok("NULL".into()),
            ParameterKind::Raw => Ok(self.text.clone()),
            ParameterKind::Number => {
                let t = self.text.trim();
                // `inf`, `NaN` and `infinity` parse as floats but an engine reads them as names.
                if t.parse::<f64>().is_ok_and(f64::is_finite) {
                    // A negative number glued to a minus (`x -:n`) would start a `--` comment.
                    Ok(if t.starts_with('-') {
                        format!("({t})")
                    } else {
                        t.to_string()
                    })
                } else {
                    Err(t.to_string())
                }
            }
            ParameterKind::Text => Ok(escape(&self.text)),
        }
    }
}

/// Words after which a `?` is a value and not an operator (PostgreSQL's jsonb `?` is one).
const VALUE_POSITION_WORDS: &[&str] = &[
    "SELECT", "WHERE", "AND", "OR", "NOT", "IN", "LIKE", "ILIKE", "BETWEEN", "VALUES", "SET",
    "THEN", "ELSE", "WHEN", "LIMIT", "OFFSET", "IS", "RETURN", "TOP", "FETCH", "ON", "HAVING",
    "CASE", "BY",
];

/// Every parameter of `sql`, in order. `options` are the dialect's lexical rules, so `?` inside
/// a `$$` body or `:x` inside a string is never taken for one.
pub fn find(sql: &str, options: Option<&SplitterOptions>) -> Vec<Parameter> {
    let tokens = tokenize(sql, options);
    let mut out = Vec::new();
    let mut positional = 0usize;
    let mut previous_significant: Option<(TokenKind, &str)> = None;
    // Square brackets open (an array subscript or slice where they are not identifier quotes):
    // `arr[1:n]` and `arr[:n]` are slice bounds, not a `:n` parameter.
    let mut subscript_depth = 0usize;
    let mut i = 0;
    while i < tokens.len() {
        let token = &tokens[i];
        if token.kind == TokenKind::Punctuation {
            match token.text {
                "[" => subscript_depth += 1,
                "]" => subscript_depth = subscript_depth.saturating_sub(1),
                _ => {}
            }
        }
        // `${name}` as separate tokens: `$`, `{`, word, `}` (the `$` may lex as a word).
        if token.text == "$"
            && let Some(open) = tokens.get(i + 1)
            && open.text == "{"
            && open.start == token.start + 1
            && let Some(word) = tokens.get(i + 2)
            && word.kind == TokenKind::Word
            && word.start == open.start + 1
            && let Some(close) = tokens.get(i + 3)
            && close.text == "}"
            && close.start == word.start + word.text.len()
        {
            out.push(Parameter {
                name: word.text.to_string(),
                style: ParameterStyle::Template,
                start: token.start,
                end: close.start + 1,
            });
            previous_significant = Some((TokenKind::Word, word.text));
            i += 4;
            continue;
        }
        match token.kind {
            TokenKind::Whitespace | TokenKind::Comment => {
                i += 1;
                continue;
            }
            TokenKind::Literal | TokenKind::QuotedIdentifier => {}
            TokenKind::Word => {
                let text = token.text;
                if let Some(name) = text.strip_prefix(':')
                    && !name.is_empty()
                    && subscript_depth == 0
                {
                    // PL/SQL trigger pseudo-records (`:new.id`, `:old.id`) are not parameters.
                    // The tokenizer may keep `:new.id` as one word or split off the `.`.
                    let (head, dotted) = match name.split_once('.') {
                        Some((head, _)) => (head, true),
                        None => (
                            name,
                            tokens.get(i + 1).is_some_and(|t| {
                                t.text.starts_with('.') && t.start == token.start + text.len()
                            }),
                        ),
                    };
                    let pseudo = dotted
                        && (head.eq_ignore_ascii_case("new") || head.eq_ignore_ascii_case("old"));
                    if !pseudo {
                        out.push(Parameter {
                            name: name.to_string(),
                            style: ParameterStyle::Named,
                            start: token.start,
                            end: token.start + text.len(),
                        });
                    }
                } else if let Some(rest) = text.strip_prefix("${")
                    && let Some(name) = rest.strip_suffix('}')
                {
                    out.push(Parameter {
                        name: name.to_string(),
                        style: ParameterStyle::Template,
                        start: token.start,
                        end: token.start + text.len(),
                    });
                }
            }
            TokenKind::Punctuation => {
                let text = token.text;
                if (text == "&" || text == "&&")
                    && let Some(word) = tokens.get(i + 1)
                    && word.kind == TokenKind::Word
                    && word.start == token.start + text.len()
                    && operand_position(previous_significant)
                {
                    out.push(Parameter {
                        name: word.text.to_string(),
                        style: ParameterStyle::Ampersand,
                        start: token.start,
                        end: word.start + word.text.len(),
                    });
                    previous_significant = Some((TokenKind::Word, word.text));
                    i += 2;
                    continue;
                } else if text == "?" && operand_position(previous_significant) {
                    positional += 1;
                    out.push(Parameter {
                        name: positional.to_string(),
                        style: ParameterStyle::Positional,
                        start: token.start,
                        end: token.start + 1,
                    });
                }
            }
        }
        previous_significant = Some((token.kind, token.text));
        i += 1;
    }
    out
}

/// Whether a value can stand where the previous token leaves off (so `?` / `&` is a parameter,
/// not an operator).
fn operand_position(previous: Option<(TokenKind, &str)>) -> bool {
    match previous {
        None => true,
        Some((TokenKind::Punctuation, p)) => p != ")" && p != "]",
        Some((TokenKind::Word, w)) => VALUE_POSITION_WORDS
            .iter()
            .any(|k| k.eq_ignore_ascii_case(w)),
        _ => false,
    }
}

/// The distinct names, in order of first appearance.
pub fn distinct_names(parameters: &[Parameter]) -> Vec<String> {
    let mut seen = Vec::<String>::new();
    for p in parameters {
        if !seen.iter().any(|s| s == &p.name) {
            seen.push(p.name.clone());
        }
    }
    seen
}

/// `sql` with each parameter replaced by its rendered value; a parameter without a value is left
/// as written.
pub fn substitute(sql: &str, parameters: &[Parameter], values: &HashMap<String, String>) -> String {
    substitute_mapped(sql, parameters, values).0
}

/// One replaced parameter: the byte range it covers in the executed text and the range of the
/// reference it replaced in the source text (both relative to the statement).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Splice {
    pub executed: (usize, usize),
    pub source: (usize, usize),
}

/// [`substitute`] together with the splices it made, in order, so a position in the executed
/// text can be mapped back to the source text ([`source_offset`]).
pub fn substitute_mapped(
    sql: &str,
    parameters: &[Parameter],
    values: &HashMap<String, String>,
) -> (String, Vec<Splice>) {
    let mut out = String::with_capacity(sql.len());
    let mut splices = Vec::new();
    let mut last = 0;
    for p in parameters {
        if p.start < last || p.end > sql.len() {
            continue;
        }
        if let Some(v) = values.get(&p.name) {
            out.push_str(&sql[last..p.start]);
            let at = out.len();
            out.push_str(v);
            splices.push(Splice {
                executed: (at, out.len()),
                source: (p.start, p.end),
            });
            last = p.end;
        }
    }
    out.push_str(&sql[last..]);
    (out, splices)
}

/// Maps a byte offset of the executed text back to the source text, given the splices of
/// [`substitute_mapped`]: an offset inside a replaced value lands on its reference's start.
pub fn source_offset(splices: &[Splice], executed: usize) -> usize {
    let mut shift: isize = 0;
    for s in splices {
        if executed < s.executed.0 {
            break;
        }
        if executed < s.executed.1 {
            return s.source.0;
        }
        shift = s.source.1 as isize - s.executed.1 as isize;
    }
    (executed as isize + shift).max(0) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit cycle 32: a negative number never forms `--` with the text before it.
    #[test]
    fn a_negative_number_is_bracketed() {
        let v = ParameterValue {
            text: "-5".into(),
            kind: ParameterKind::Number,
        };
        let escape = |s: &str| format!("'{s}'");
        assert_eq!(v.render(&escape).unwrap(), "(-5)");
    }

    #[test]
    fn array_slice_bounds_are_not_parameters() {
        let pg = SplitterOptions::postgresql();
        assert!(find("SELECT arr[1:n] FROM t", Some(&pg)).is_empty());
        assert!(find("SELECT arr[:n] FROM t", Some(&pg)).is_empty());
        assert_eq!(
            find("SELECT arr[1:2] FROM t WHERE a = :n", Some(&pg)).len(),
            1
        );
    }

    #[test]
    fn executed_offsets_map_back_to_the_source() {
        let sql = "SELECT :value, 'èè' FROM nope";
        let found = find(sql, None);
        let values = HashMap::from([("value".to_string(), "'x'".to_string())]);
        let (out, splices) = substitute_mapped(sql, &found, &values);
        assert_eq!(out, "SELECT 'x', 'èè' FROM nope");
        let nope = out.find("nope").unwrap();
        assert_eq!(source_offset(&splices, nope), sql.find("nope").unwrap());
        assert_eq!(source_offset(&splices, 8), 7);
        assert_eq!(source_offset(&splices, 2), 2);
    }

    #[test]
    fn finds_every_style_outside_strings_and_comments() {
        let sql = "select * from t where a = :id and b = ? and c = &code and d = ${x} -- :no\n and e = ':no'";
        let found = find(sql, None);
        let names: Vec<_> = found.iter().map(|p| (p.name.as_str(), p.style)).collect();
        assert_eq!(
            names,
            vec![
                ("id", ParameterStyle::Named),
                ("1", ParameterStyle::Positional),
                ("code", ParameterStyle::Ampersand),
                ("x", ParameterStyle::Template),
            ]
        );
    }

    #[test]
    fn casts_and_json_operators_are_not_parameters() {
        assert!(find("select a::int from t", None).is_empty());
        assert!(find("select data ? 'k' from t", None).is_empty());
        assert!(find("select :new.id from dual", None).is_empty());
    }

    #[test]
    fn substitutes_rendered_values() {
        let sql = "select :a, :a, ?";
        let params = find(sql, None);
        let mut values = HashMap::new();
        values.insert("a".to_string(), "'x'".to_string());
        values.insert("1".to_string(), "42".to_string());
        assert_eq!(substitute(sql, &params, &values), "select 'x', 'x', 42");
    }

    #[test]
    fn renders_by_kind() {
        let esc = |s: &str| format!("'{}'", s.replace('\'', "''"));
        let v = ParameterValue {
            text: "O'Brien".into(),
            kind: ParameterKind::Text,
        };
        assert_eq!(v.render(&esc).unwrap(), "'O''Brien'");
        let n = ParameterValue {
            text: "abc".into(),
            kind: ParameterKind::Number,
        };
        assert!(n.render(&esc).is_err());
        for word in ["inf", "NaN", "infinity", "-inf"] {
            let n = ParameterValue {
                text: word.into(),
                kind: ParameterKind::Number,
            };
            assert!(n.render(&esc).is_err(), "{word}");
        }
        let n = ParameterValue {
            text: " -1.5e3 ".into(),
            kind: ParameterKind::Number,
        };
        assert_eq!(n.render(&esc).unwrap(), "(-1.5e3)");
    }
}
