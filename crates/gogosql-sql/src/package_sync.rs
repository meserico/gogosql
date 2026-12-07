//! Oracle package specification ↔ body synchronisation: every procedure and function the
//! specification declares and the body does not implement gets a stub in the body.

use regex::Regex;
use std::sync::LazyLock;

static DECLARATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)\b(PROCEDURE|FUNCTION)\s+([A-Za-z_][\w$#]*|\x22[^\x22]+\x22)([^;]*?);")
        .expect("valid pattern")
});

/// A subprogram declared by a specification: its kind, name and full heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subprogram {
    pub is_function: bool,
    pub name: String,
    pub heading: String,
}

/// The procedures and functions declared in `spec`.
pub fn declarations(spec: &str) -> Vec<Subprogram> {
    DECLARATION
        .captures_iter(spec)
        .map(|c| Subprogram {
            is_function: c[1].eq_ignore_ascii_case("FUNCTION"),
            name: c[2].to_string(),
            heading: format!("{} {}{}", c[1].to_uppercase(), &c[2], c[3].trim_end()),
        })
        .collect()
}

fn implemented(body: &str, name: &str) -> bool {
    let pattern = format!(r"(?i)\b(PROCEDURE|FUNCTION)\s+{}\b", regex::escape(name));
    Regex::new(&pattern).is_ok_and(|r| r.is_match(body))
}

/// The names declared in `spec` that `body` does not implement.
pub fn missing(spec: &str, body: &str) -> Vec<Subprogram> {
    declarations(spec)
        .into_iter()
        .filter(|d| !implemented(body, &d.name))
        .collect()
}

/// `body` with a stub for every missing subprogram, inserted before the body's final END. A
/// body that is empty is written from scratch for the package `name`.
pub fn sync_body(name: &str, spec: &str, body: &str) -> String {
    let missing = missing(spec, body);
    let stubs: String = missing
        .iter()
        .map(|d| {
            let ret = if d.is_function {
                "RETURN NULL;"
            } else {
                "NULL;"
            };
            format!(
                "\n    {} IS\n    BEGIN\n        {ret} -- TODO\n    END {};\n",
                d.heading, d.name
            )
        })
        .collect();
    if body.trim().is_empty() {
        return format!("CREATE OR REPLACE PACKAGE BODY {name} AS\n{stubs}\nEND {name};\n");
    }
    if stubs.is_empty() {
        return body.to_string();
    }
    static END: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)\bEND\b[^;]*;\s*/?\s*$").expect("valid pattern"));
    match END.find(body) {
        Some(m) => format!("{}{stubs}\n{}", &body[..m.start()], &body[m.start()..]),
        None => format!("{body}{stubs}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_the_missing_subprograms() {
        let spec = "CREATE OR REPLACE PACKAGE p AS\n  PROCEDURE a(x IN NUMBER);\n  FUNCTION b RETURN NUMBER;\nEND p;";
        let body = "CREATE OR REPLACE PACKAGE BODY p AS\n  PROCEDURE a(x IN NUMBER) IS BEGIN NULL; END a;\nEND p;";
        let synced = sync_body("p", spec, body);
        assert!(synced.contains("FUNCTION b RETURN NUMBER IS"));
        assert!(synced.trim_end().ends_with("END p;"));
    }
}
