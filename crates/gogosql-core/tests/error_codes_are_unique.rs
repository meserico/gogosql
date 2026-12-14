//! Project rule: every error carries a code (`GGS-xxx-nnnn`), and one code names one error. This
//! test finds every code of the non-test sources of every crate, with the message key it is
//! paired with, and fails when one code is given to errors with different message keys.
//!
//! The sources are read as Rust tokens (comments skipped, string literals whole, so a `{` or `;`
//! inside a format string is text, not structure). A key is any string literal that names a key
//! of `en.json`. A code is a `"GGS-…"` literal, or a constant holding one (`const C: &str =
//! "GGS-…"`) wherever it is named. A code is paired with its key in any of the ways the sources
//! build errors:
//! - `helper("GGS-…", "Key")` or `helper("Key", "GGS-…")`, a factory taking both;
//! - `ErrorDetail::new("Key")…code("GGS-…")`, the chain;
//! - otherwise the nearest key before it in the same statement.
//!
//! A code with no key in reach (a code only compared against, say) names nothing new.

mod common;

use common::{root, walk};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// One token of a Rust source.
#[derive(Debug, Clone, PartialEq)]
enum Tok<'a> {
    /// A string literal's contents (escapes left as written).
    Str(&'a str),
    Ident(&'a str),
    Punct(u8),
}

/// The tokens of `source`: comments, blanks, numbers and char literals dropped.
fn tokens(source: &str) -> Vec<Tok<'_>> {
    let b = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            // Rust block comments nest.
            let mut depth = 0;
            while i < b.len() {
                if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if let Some((hashes, open)) = raw_string_start(b, i) {
            let body = open;
            let mut end = body;
            loop {
                if end >= b.len() {
                    break;
                }
                if b[end] == b'"'
                    && b[end + 1..].iter().take_while(|&&h| h == b'#').count() >= hashes
                {
                    break;
                }
                end += 1;
            }
            let end = end.min(b.len());
            out.push(Tok::Str(&source[body..end]));
            i = (end + 1 + hashes).min(b.len());
        } else if c == b'"' || (c == b'b' && b.get(i + 1) == Some(&b'"')) {
            let body = if c == b'"' { i + 1 } else { i + 2 };
            let mut end = body;
            while end < b.len() && b[end] != b'"' {
                end += if b[end] == b'\\' { 2 } else { 1 };
            }
            let end = end.min(b.len());
            out.push(Tok::Str(&source[body..end]));
            i = end + 1;
        } else if c == b'\'' {
            // A char literal ('x', '\n', '"'), or a lifetime ('a), which is skipped like a word.
            if b.get(i + 1) == Some(&b'\\') {
                // Past the backslash and the escaped character, then to the closing quote.
                i += 3;
                while i < b.len() && b[i] != b'\'' {
                    i += 1;
                }
                i += 1;
            } else if let Some(len) = source[i + 1..].chars().next().map(char::len_utf8)
                && b.get(i + 1 + len) == Some(&b'\'')
            {
                i += len + 2;
            } else {
                i += 1;
                while i < b.len() && ident(b[i]) {
                    i += 1;
                }
            }
        } else if ident(c) {
            let start = i;
            while i < b.len() && ident(b[i]) {
                i += 1;
            }
            let word = &source[start..i];
            if !word.as_bytes()[0].is_ascii_digit() {
                out.push(Tok::Ident(word));
            }
        } else if c.is_ascii_whitespace() {
            i += 1;
        } else {
            out.push(Tok::Punct(c));
            i += 1;
        }
    }
    out
}

/// A raw string (`r"`, `r#"`, `br#"`…) starting at `i`: its number of `#` and where its text
/// starts.
fn raw_string_start(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_') {
        return None;
    }
    let mut j = i;
    if b.get(j) == Some(&b'b') {
        j += 1;
    }
    if b.get(j) != Some(&b'r') {
        return None;
    }
    j += 1;
    let hashes = b[j..].iter().take_while(|&&h| h == b'#').count();
    j += hashes;
    (b.get(j) == Some(&b'"')).then_some((hashes, j + 1))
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

/// The constants of a source that hold a code: `const NAME: &str = "GGS-…";`.
fn code_constants(toks: &[Tok<'_>], into: &mut HashMap<String, String>) {
    for (i, t) in toks.iter().enumerate() {
        if *t != Tok::Ident("const") {
            continue;
        }
        let Some(Tok::Ident(name)) = toks.get(i + 1) else {
            continue;
        };
        let value = toks[i + 2..]
            .iter()
            .take_while(|t| **t != Tok::Punct(b';'))
            .skip_while(|t| **t != Tok::Punct(b'='))
            .find_map(|t| match t {
                Tok::Str(s) if is_code(s) => Some(*s),
                _ => None,
            });
        if let Some(code) = value {
            into.insert((*name).to_string(), code.to_string());
        }
    }
}

/// Every (code, message key) pair of one source, test code left out.
fn pairs(
    source: &str,
    is_key: &dyn Fn(&str) -> bool,
    constants: &HashMap<String, String>,
) -> Vec<(String, String)> {
    let source = source.split("#[cfg(test)]").next().unwrap_or_default();
    let toks = tokens(source);
    let key_at = |i: usize| match toks.get(i) {
        Some(Tok::Str(s)) if is_key(s) => Some((*s).to_string()),
        _ => None,
    };
    let comma = |i: usize| toks.get(i) == Some(&Tok::Punct(b','));
    let mut found = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        let code = match t {
            Tok::Str(s) if is_code(s) => (*s).to_string(),
            Tok::Ident(name) => match constants.get(*name) {
                // Its own definition pairs with nothing.
                Some(code) if i == 0 || toks[i - 1] != Tok::Ident("const") => code.clone(),
                _ => continue,
            },
            _ => continue,
        };
        // A factory taking the key after the code, or before it.
        let key = if comma(i + 1) && key_at(i + 2).is_some() {
            key_at(i + 2)
        } else if i >= 2 && comma(i - 1) && key_at(i - 2).is_some() {
            key_at(i - 2)
        } else {
            // The statement the code is in: nothing before its last `;` or block edge.
            let start = toks[..i]
                .iter()
                .rposition(|t| matches!(t, Tok::Punct(b';' | b'{' | b'}')))
                .map_or(0, |p| p + 1);
            let statement = start..i;
            let chain = statement.clone().find_map(|j| {
                (toks[j] == Tok::Ident("ErrorDetail")
                    && toks.get(j + 1) == Some(&Tok::Punct(b':'))
                    && toks.get(j + 2) == Some(&Tok::Punct(b':'))
                    && toks.get(j + 3) == Some(&Tok::Ident("new"))
                    && toks.get(j + 4) == Some(&Tok::Punct(b'(')))
                .then(|| key_at(j + 5))
                .flatten()
            });
            chain.or_else(|| statement.rev().find_map(key_at))
        };
        if let Some(key) = key {
            found.push((code, key));
        }
    }
    found
}

/// The keys of the English resource file.
fn localization_keys() -> HashSet<String> {
    let path = root().join("crates/gogosql-localization/resources/en.json");
    let text = std::fs::read_to_string(&path).expect("en.json");
    text.lines()
        .filter_map(|line| {
            let rest = line.trim_start().strip_prefix('"')?;
            let (key, after) = rest.split_once('"')?;
            after.trim_start().starts_with(':').then(|| key.to_string())
        })
        .collect()
}

#[test]
fn one_code_names_one_error() {
    let keys = localization_keys();
    assert!(keys.len() > 100, "en.json was not read");
    let mut files = Vec::new();
    walk(&root().join("crates"), &mut files);
    let sources: Vec<String> = files
        .iter()
        .filter(|f| {
            f.extension().is_some_and(|e| e == "rs")
                && !f.components().any(|c| c.as_os_str() == "tests")
                && f.file_name().is_some_and(|n| n != "tests.rs")
        })
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .collect();
    let mut constants = HashMap::new();
    for source in &sources {
        let source = source.split("#[cfg(test)]").next().unwrap_or_default();
        code_constants(&tokens(source), &mut constants);
    }
    let is_key = |k: &str| keys.contains(k);
    let mut paired: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for source in &sources {
        for (code, key) in pairs(source, &is_key, &constants) {
            paired.entry(code).or_default().insert(key);
        }
    }
    assert!(paired.len() > 100, "too few codes found: {}", paired.len());
    let shared: Vec<String> = paired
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

/// The self-tests' keys: anything shaped like `Area_Name`.
fn test_key(k: &str) -> bool {
    k.split_once('_').is_some_and(|(a, n)| {
        !a.is_empty() && !n.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

fn p(code: &str, key: &str) -> (String, String) {
    (code.to_string(), key.to_string())
}

#[test]
fn a_shared_code_is_found() {
    let source = r#"
        ErrorDetail::new("Error_A").code("GGS-X-0001");
        ErrorDetail::new("Error_B").arg(1).code("GGS-X-0001");
    "#;
    assert_eq!(
        pairs(source, &test_key, &HashMap::new()),
        vec![p("GGS-X-0001", "Error_A"), p("GGS-X-0001", "Error_B")]
    );
}

#[test]
fn codes_built_through_helpers_are_paired_with_their_keys() {
    let source = r#"
        E::A => detail("GGS-Y-0001", "Error_A").arg(1),
        E::B => make("DataError_B", "GGS-Y-0002"),
        let d = with_code(Error::new("Debugger_C"), "GGS-Y-0003");
        if code == "GGS-Y-0004" { return; }
        let other = "GGS-not-a-code";
    "#;
    assert_eq!(
        pairs(source, &test_key, &HashMap::new()),
        vec![
            p("GGS-Y-0001", "Error_A"),
            p("GGS-Y-0002", "DataError_B"),
            p("GGS-Y-0003", "Debugger_C"),
        ]
    );
}

#[test]
fn format_strings_and_comments_do_not_cut_the_statement() {
    let source = r##"
        // "GGS-Z-0009" in a comment is no code.
        let d = ErrorDetail::new("Error_F")
            .arg(format!("{x}; {y}"))
            .arg(r#"{"#)
            .code("GGS-Z-0001");
        let c = '{';
        let q = '\'';
        let e = ErrorDetail::new("Error_G").arg(c).code("GGS-Z-0002");
    "##;
    assert_eq!(
        pairs(source, &test_key, &HashMap::new()),
        vec![p("GGS-Z-0001", "Error_F"), p("GGS-Z-0002", "Error_G")]
    );
}

#[test]
fn codes_held_in_constants_are_followed() {
    let source = r#"
        pub const FAILED: &str = "GGS-C-0001";
        fn f() { ErrorDetail::new("Error_H").code(FAILED) }
        fn g() { raise(error("DataError_I", FAILED)) }
    "#;
    let mut constants = HashMap::new();
    code_constants(&tokens(source), &mut constants);
    assert_eq!(
        constants.get("FAILED").map(String::as_str),
        Some("GGS-C-0001")
    );
    assert_eq!(
        pairs(source, &test_key, &constants),
        vec![p("GGS-C-0001", "Error_H"), p("GGS-C-0001", "DataError_I")]
    );
}
