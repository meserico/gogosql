//! Project rule: every error carries a code (`GGS-xxx-nnnn`), and one code names one error. This
//! test finds every code literal of the non-test sources of every crate, with the message key it
//! is paired with, and fails when one code is given to errors with different message keys.
//!
//! A code is paired with its key in any of the ways the sources build errors:
//! - `ErrorDetail::new("Key")…code("GGS-…")`, the chain;
//! - `helper("GGS-…", "Key")` or `helper("Key", "GGS-…")`, a factory taking both;
//! - otherwise the nearest key-like literal (`Error_…`) before it in the same statement.
//!
//! A code with no key in reach (a code only compared against, say) names nothing new.

mod common;

use common::{root, walk};
use std::collections::{BTreeMap, BTreeSet};

const NEW: &str = "ErrorDetail::new(";
/// How far back from a code its chain's `ErrorDetail::new` or key literal is looked for.
const CHAIN_REACH: usize = 600;

/// The first string literal at the start of `text` (after spaces), if any.
fn leading_literal(text: &str) -> Option<&str> {
    let text = text.trim_start().strip_prefix('"')?;
    Some(&text[..text.find('"')?])
}

/// The string literal ending `text` (before trailing spaces), if any.
fn trailing_literal(text: &str) -> Option<&str> {
    let text = text.trim_end().strip_suffix('"')?;
    Some(&text[text.rfind('"')? + 1..])
}

/// Whether `text` is a code: `GGS-` then capitals, `-`, four digits.
fn is_code(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("GGS-") else {
        return false;
    };
    let Some((area, number)) = rest.split_once('-') else {
        return false;
    };
    !area.is_empty()
        && area.bytes().all(|b| b.is_ascii_uppercase())
        && number.len() == 4
        && number.bytes().all(|b| b.is_ascii_digit())
}

/// Whether `text` looks like a localization key of an error (`Error_Something`).
fn is_key(text: &str) -> bool {
    text.starts_with("Error_")
        && text.len() > 6
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The start of a char boundary at most `reach` bytes before `at`.
fn back(source: &str, at: usize, reach: usize) -> usize {
    let mut start = at.saturating_sub(reach);
    while !source.is_char_boundary(start) {
        start -= 1;
    }
    start
}

/// The key a code literal (its quotes from `open` to `close`) is paired with, if any.
fn key_of(source: &str, open: usize, close: usize) -> Option<String> {
    // A factory taking the key after the code: `detail("GGS-…", "Key")`.
    if let Some(next) = source[close..].trim_start().strip_prefix(',')
        && let Some(key) = leading_literal(next).filter(|k| is_key(k))
    {
        return Some(key.to_string());
    }
    let before = &source[back(source, open, CHAIN_REACH)..open];
    // … or before it: `detail("Key", "GGS-…")`.
    if let Some(prev) = before.trim_end().strip_suffix(',')
        && let Some(key) = trailing_literal(prev).filter(|k| is_key(k))
    {
        return Some(key.to_string());
    }
    // The statement the code is in: nothing before its last `;` or block start.
    let statement = &before[before.rfind([';', '{']).map_or(0, |i| i + 1)..];
    if let Some(i) = statement.rfind(NEW)
        && let Some(key) = leading_literal(&statement[i + NEW.len()..])
    {
        return Some(key.to_string());
    }
    // The nearest key-like literal of the statement.
    statement
        .split('"')
        .enumerate()
        .filter(|(i, _)| i % 2 == 1)
        .map(|(_, t)| t)
        .filter(|t| is_key(t))
        .last()
        .map(str::to_string)
}

/// Every (code, message key) pair of one source, test code left out.
fn pairs(source: &str) -> Vec<(String, String)> {
    let source = source.split("#[cfg(test)]").next().unwrap_or_default();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = source[from..].find("\"GGS-") {
        let open = from + at;
        let body = open + 1;
        let Some(len) = source[body..].find('"') else {
            break;
        };
        let close = body + len + 1;
        from = close;
        let code = &source[body..body + len];
        if !is_code(code) {
            continue;
        }
        if let Some(key) = key_of(source, open, close) {
            found.push((code.to_string(), key));
        }
    }
    found
}

#[test]
fn one_code_names_one_error() {
    let mut files = Vec::new();
    walk(&root().join("crates"), &mut files);
    let mut keys: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for file in files.iter().filter(|f| {
        f.extension().is_some_and(|e| e == "rs")
            && !f.components().any(|c| c.as_os_str() == "tests")
            && f.file_name().is_some_and(|n| n != "tests.rs")
    }) {
        let Ok(source) = std::fs::read_to_string(file) else {
            continue;
        };
        for (code, key) in pairs(&source) {
            keys.entry(code).or_default().insert(key);
        }
    }
    let shared: Vec<String> = keys
        .iter()
        .filter(|(_, k)| k.len() > 1)
        .map(|(code, k)| format!("{code}: {k:?}"))
        .collect();
    assert!(
        shared.is_empty(),
        "error codes given to different errors:\n{}",
        shared.join("\n")
    );
}

#[test]
fn a_shared_code_is_found() {
    let source = r#"
        ErrorDetail::new("Error_A").code("GGS-X-0001");
        ErrorDetail::new("Error_B").arg(1).code("GGS-X-0001");
    "#;
    assert_eq!(
        pairs(source),
        vec![
            ("GGS-X-0001".to_string(), "Error_A".to_string()),
            ("GGS-X-0001".to_string(), "Error_B".to_string())
        ]
    );
}

#[test]
fn codes_built_through_helpers_are_paired_with_their_keys() {
    let source = r#"
        E::A => detail("GGS-Y-0001", "Error_A").arg(1),
        E::B => make("Error_B", "GGS-Y-0002"),
        let d = with_code(Error::new("Error_C"), "GGS-Y-0003");
        if code == "GGS-Y-0004" { return; }
        let other = "GGS-not-a-code";
    "#;
    assert_eq!(
        pairs(source),
        vec![
            ("GGS-Y-0001".to_string(), "Error_A".to_string()),
            ("GGS-Y-0002".to_string(), "Error_B".to_string()),
            ("GGS-Y-0003".to_string(), "Error_C".to_string()),
        ]
    );
}
