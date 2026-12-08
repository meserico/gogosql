//! Project rule: every error carries a code (`GGS-xxx-nnnn`), and one code names one error. This
//! test reads every `ErrorDetail::new("Key")…code("GGS-…")` chain of the non-test sources and
//! fails when one code is given to errors with different message keys.

mod common;

use common::{root, walk};
use std::collections::{BTreeMap, BTreeSet};

const NEW: &str = "ErrorDetail::new(";
const CODE: &str = ".code(";
/// How far back from `.code(` the chain's `ErrorDetail::new` is looked for.
const CHAIN_REACH: usize = 600;

/// The first string literal at the start of `text` (after spaces), if any.
fn leading_literal(text: &str) -> Option<&str> {
    let text = text.trim_start().strip_prefix('"')?;
    Some(&text[..text.find('"')?])
}

/// Every (code, message key) pair of one source, test code left out.
fn pairs(source: &str) -> Vec<(String, String)> {
    let source = source.split("#[cfg(test)]").next().unwrap_or_default();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = source[from..].find(CODE) {
        let at = from + at;
        from = at + CODE.len();
        let Some(code) = leading_literal(&source[from..]).filter(|c| c.starts_with("GGS-")) else {
            continue;
        };
        let mut start = at.saturating_sub(CHAIN_REACH);
        while !source.is_char_boundary(start) {
            start -= 1;
        }
        let key = source[start..at]
            .rfind(NEW)
            .and_then(|i| leading_literal(&source[start + i + NEW.len()..at]))
            .unwrap_or("?");
        found.push((code.to_string(), key.to_string()));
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
