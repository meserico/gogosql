//! Project rule: GoGoSql has one implementation, this one. No document, code, comment, script,
//! test or string table may describe it in terms of an earlier implementation on another
//! platform: behaviour is described as it is, and compatibility with older files is worded as
//! "files written by earlier versions".

mod common;

use common::{root, walk};
use std::path::Path;

/// Matched exactly as written (the casing matters: `windows.net` in a URL is not `.NET`).
const FORBIDDEN_EXACT: &[&str] = &[
    "C#",
    ".NET",
    "Avalonia",
    "WPF",
    "ViewModel",
    "System.Text.Json",
    "0.1.x",
    "CLR",
    "CultureInfo",
    "Serilog",
    "TimeSpan",
    "SqlClient",
    "MySqlConnector",
];

/// Matched in any case, as whole words.
const FORBIDDEN_WORDS: &[&str] = &[
    "csharp",
    "dotnet",
    "legacy",
    "ported",
    "avalonia",
    "parity plan",
];

/// The file types checked.
const EXTENSIONS: &[&str] = &["md", "rs", "py", "json", "toml", "yml", "yaml", "iss"];

fn is_word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// Whether `name` occurs in `text` with no word character glued to an edge that is itself a
/// word character (`ADO.NET` still contains `.NET`; `exported` does not contain `ported`).
fn occurs(text: &str, name: &str) -> bool {
    let first = name.chars().next();
    let last = name.chars().next_back();
    text.match_indices(name).any(|(at, _)| {
        (!is_word(first) || !is_word(text[..at].chars().next_back()))
            && (!is_word(last) || !is_word(text[at + name.len()..].chars().next()))
    })
}

/// The first forbidden term in `line`.
fn forbidden_in(line: &str) -> Option<&'static str> {
    if let Some(term) = FORBIDDEN_EXACT.iter().copied().find(|t| occurs(line, t)) {
        return Some(term);
    }
    let lower = line.to_lowercase();
    FORBIDDEN_WORDS.iter().copied().find(|t| occurs(&lower, t))
}

#[test]
fn no_file_refers_to_an_earlier_implementation() {
    let root = root();
    let mut files = Vec::new();
    walk(&root, &mut files);
    let this_file = Path::new(file!()).file_name().expect("a file name");
    let mut found = Vec::new();
    for path in files {
        // The lists above are the one place the terms may appear.
        if path.file_name() == Some(this_file) || path.file_name() == Some("Cargo.lock".as_ref()) {
            continue;
        }
        let Some(extension) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !EXTENSIONS.contains(&extension) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (number, line) in text.lines().enumerate() {
            if let Some(term) = forbidden_in(line) {
                let shown = path.strip_prefix(&root).unwrap_or(&path).display();
                found.push(format!("{shown}:{}: \"{term}\"", number + 1));
            }
        }
    }
    assert!(
        found.is_empty(),
        "files refer to an earlier implementation:\n{}",
        found.join("\n")
    );
}

#[test]
fn terms_match_as_written() {
    assert_eq!(forbidden_in("as ADO.NET did"), Some(".NET"));
    assert_eq!(forbidden_in("https://database.windows.net/.default"), None);
    assert_eq!(forbidden_in("the C# app"), Some("C#"));
    assert_eq!(forbidden_in("a Legacy store"), Some("legacy"));
    assert_eq!(forbidden_in("SHA1_FOR_LEGACY_USE_ONLY"), None);
    assert_eq!(forbidden_in("exported and supported"), None);
    assert_eq!(forbidden_in("ported from elsewhere"), Some("ported"));
}
