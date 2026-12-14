//! Project rule: no `*.md` file and no code comment names another SQL suite or database tool.
//! This test walks the repository (not `target/`, the vendored crates or `.git`) and fails on
//! any such name, so one cannot come back unnoticed.
//!
//! The database engines (PostgreSQL, Oracle, SQL Server, MySQL, DuckDB, SQLite…) are not tools:
//! naming them is fine. Neither are the command-line clients the app itself starts (`psql`,
//! `sqlcmd`, …), nor syntax named after them, such as SQL Server's SQLCMD mode.

mod common;

use common::{root, walk};
use std::path::Path;

/// Lower-case names, matched as whole words (letters, digits and `_` around them end a match).
const FORBIDDEN: &[&str] = &[
    "adminer",
    "apexsql",
    "aqua data studio",
    "arctype",
    "azure data studio",
    "beekeeper",
    "chat2db",
    // Libraries of the platform some behaviour came from: describe the behaviour instead.
    "csvhelper",
    "enum.tryparse",
    "microsoft.data.sqlite",
    "npgsql",
    "sqlclient",
    "datagrip",
    "dbeaver",
    "dbforge",
    "dbgate",
    "dbschema",
    "dbvisualizer",
    "devart",
    "heidisql",
    "intellij",
    "jetbrains",
    "management studio",
    "numberstyles",
    "miniexcel",
    "mysql workbench",
    "navicat",
    "omnidb",
    "pgadmin",
    "phpmyadmin",
    "pl/sql developer",
    "popsql",
    "postico",
    "querious",
    "razorsql",
    "redgate",
    "sequel ace",
    "sequel pro",
    "sql developer",
    "sql*plus",
    "sqldeveloper",
    "sqlectron",
    "sqlitestudio",
    "sqlpad",
    "sqlyog",
    "squirrel sql",
    "streamreader",
    "ssms",
    "tableplus",
    "toad",
    "valentina studio",
    "visual studio",
    "vs code",
    "vscode",
];

/// The part of `line` that is a comment, for the languages of the repository; the whole line for
/// Markdown. `None` when the line holds no comment.
fn comment_of<'a>(extension: &str, line: &'a str) -> Option<&'a str> {
    match extension {
        "md" => Some(line),
        "rs" => line.find("//").map(|at| &line[at..]).or_else(|| {
            let t = line.trim_start();
            (t.starts_with("/*") || t.starts_with('*')).then_some(t)
        }),
        "py" | "sh" | "yml" | "yaml" | "toml" => line.find('#').map(|at| &line[at..]),
        _ => None,
    }
}

fn is_word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// The first forbidden name in `text` (already lower-case), as a whole word.
fn forbidden_in(text: &str) -> Option<&'static str> {
    FORBIDDEN.iter().copied().find(|name| {
        text.match_indices(name).any(|(at, _)| {
            !is_word(text[..at].chars().next_back())
                && !is_word(text[at + name.len()..].chars().next())
        })
    })
}

#[test]
fn no_other_sql_tool_is_named_in_docs_or_comments() {
    let root = root();
    let mut files = Vec::new();
    walk(&root, &mut files);
    let this_file = Path::new(file!()).file_name().expect("a file name");
    let mut found = Vec::new();
    for path in files {
        // The list above is the one place the names may appear.
        if path.file_name() == Some(this_file) {
            continue;
        }
        let Some(extension) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (number, line) in text.lines().enumerate() {
            let Some(comment) = comment_of(extension, line) else {
                continue;
            };
            if let Some(name) = forbidden_in(&comment.to_lowercase()) {
                let shown = path.strip_prefix(&root).unwrap_or(&path).display();
                found.push(format!("{shown}:{}: \"{name}\"", number + 1));
            }
        }
    }
    assert!(
        found.is_empty(),
        "other SQL tools are named in docs or comments:\n{}",
        found.join("\n")
    );
}

#[test]
fn names_match_only_as_whole_words() {
    assert_eq!(forbidden_in("opened in toad"), Some("toad"));
    assert_eq!(forbidden_in("a toadstool"), None);
    assert_eq!(forbidden_in("unlike ssms."), Some("ssms"));
    assert_eq!(forbidden_in("the workbench shell"), None);
}
