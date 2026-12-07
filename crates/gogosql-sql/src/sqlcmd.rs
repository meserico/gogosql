//! SQLCMD mode for SQL Server scripts: `:setvar NAME value`, `$(NAME)`,
//! `:r file`, `:on error exit|ignore`, and `GO n` to run a batch n times.
//!
//! The script is expanded on the client into plain T-SQL batches separated by `GO`, which the
//! SQL Server splitter already understands; the engine never sees a directive.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// What an expanded script says beyond its text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SqlcmdScript {
    pub text: String,
    /// `:on error exit` (the default) stops at the first error; `ignore` goes on.
    pub stop_on_error: bool,
    pub variables: HashMap<String, String>,
}

/// Why a script could not be expanded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlcmdError {
    UndefinedVariable {
        name: String,
        line: usize,
    },
    IncludeFailed {
        path: String,
        line: usize,
        message: String,
    },
    IncludeCycle {
        path: String,
    },
    Unsupported {
        directive: String,
        line: usize,
    },
}

impl std::fmt::Display for SqlcmdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UndefinedVariable { name, line } => {
                write!(f, "Line {line}: the variable $({name}) is not defined.")
            }
            Self::IncludeFailed {
                path,
                line,
                message,
            } => write!(f, "Line {line}: {path} could not be read: {message}"),
            Self::IncludeCycle { path } => write!(f, "{path} includes itself."),
            Self::Unsupported { directive, line } => {
                write!(
                    f,
                    "Line {line}: the directive {directive} is not supported."
                )
            }
        }
    }
}

/// Expands `script`. `base` is the folder `:r` paths are relative to; `read` reads a file (a
/// seam so the expansion is testable without a disk).
pub fn expand(
    script: &str,
    base: Option<&Path>,
    read: &dyn Fn(&Path) -> std::io::Result<String>,
) -> Result<SqlcmdScript, SqlcmdError> {
    let mut out = SqlcmdScript {
        stop_on_error: true,
        ..Default::default()
    };
    let mut stack: Vec<PathBuf> = Vec::new();
    let mut text = String::new();
    expand_into(script, base, read, &mut out, &mut stack, &mut text)?;
    out.text = text;
    Ok(out)
}

fn expand_into(
    script: &str,
    base: Option<&Path>,
    read: &dyn Fn(&Path) -> std::io::Result<String>,
    out: &mut SqlcmdScript,
    stack: &mut Vec<PathBuf>,
    text: &mut String,
) -> Result<(), SqlcmdError> {
    // The batch since the last GO, so `GO n` can repeat it.
    let mut batch = String::new();
    for (index, raw) in script.lines().enumerate() {
        let line_no = index + 1;
        let trimmed = raw.trim();
        if let Some(rest) = strip_directive(trimmed, ":setvar") {
            let rest = rest.trim();
            let (name, value) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let value = value.trim().trim_matches('"').to_string();
            out.variables.insert(name.to_ascii_uppercase(), value);
            continue;
        }
        if let Some(rest) = strip_directive(trimmed, ":on") {
            let rest = rest.trim().to_ascii_lowercase();
            if let Some(action) = rest.strip_prefix("error") {
                out.stop_on_error = action.trim() != "ignore";
            }
            continue;
        }
        if let Some(rest) = strip_directive(trimmed, ":r") {
            let name = substitute(rest.trim().trim_matches('"'), &out.variables, line_no)?;
            let path = match base {
                Some(b) if Path::new(&name).is_relative() => b.join(&name),
                _ => PathBuf::from(&name),
            };
            if stack.contains(&path) {
                return Err(SqlcmdError::IncludeCycle {
                    path: path.display().to_string(),
                });
            }
            let included = read(&path).map_err(|e| SqlcmdError::IncludeFailed {
                path: path.display().to_string(),
                line: line_no,
                message: e.to_string(),
            })?;
            stack.push(path.clone());
            let mut inner = String::new();
            expand_into(&included, path.parent(), read, out, stack, &mut inner)?;
            stack.pop();
            batch.push_str(&inner);
            if !inner.ends_with('\n') {
                batch.push('\n');
            }
            continue;
        }
        if trimmed.starts_with(':')
            && trimmed.len() > 1
            && trimmed.as_bytes()[1].is_ascii_alphabetic()
        {
            let word = trimmed.split_whitespace().next().unwrap_or(trimmed);
            if matches!(
                word.to_ascii_lowercase().as_str(),
                ":connect"
                    | ":out"
                    | ":error"
                    | ":perftrace"
                    | ":exit"
                    | ":quit"
                    | ":!!"
                    | ":serverlist"
                    | ":listvar"
                    | ":help"
                    | ":ed"
                    | ":reset"
                    | ":xml"
            ) {
                return Err(SqlcmdError::Unsupported {
                    directive: word.to_string(),
                    line: line_no,
                });
            }
        }
        // GO [n]
        let mut words = trimmed.split_whitespace();
        if words.next().is_some_and(|w| w.eq_ignore_ascii_case("GO")) {
            let count = words
                .next()
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 10_000);
            if words.next().is_none() {
                for _ in 0..count {
                    text.push_str(&batch);
                    text.push_str("GO\n");
                }
                batch.clear();
                continue;
            }
        }
        batch.push_str(&substitute(raw, &out.variables, line_no)?);
        batch.push('\n');
    }
    text.push_str(&batch);
    Ok(())
}

fn strip_directive<'a>(line: &'a str, directive: &str) -> Option<&'a str> {
    let head = line.get(..directive.len())?;
    if !head.eq_ignore_ascii_case(directive) {
        return None;
    }
    let rest = &line[directive.len()..];
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some(rest)
}

/// Replaces every `$(NAME)` with its value.
pub fn substitute(
    line: &str,
    variables: &HashMap<String, String>,
    line_no: usize,
) -> Result<String, SqlcmdError> {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find("$(") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        match after.find(')') {
            Some(close) => {
                let name = &after[..close];
                match variables.get(&name.to_ascii_uppercase()) {
                    Some(v) => out.push_str(v),
                    None => {
                        return Err(SqlcmdError::UndefinedVariable {
                            name: name.to_string(),
                            line: line_no,
                        });
                    }
                }
                rest = &after[close + 1..];
            }
            None => {
                out.push_str(&rest[at..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// Whether a script uses any SQLCMD syntax (to suggest turning the mode on).
pub fn looks_like_sqlcmd(script: &str) -> bool {
    script.lines().any(|l| {
        let t = l.trim_start();
        strip_directive(t, ":setvar").is_some()
            || strip_directive(t, ":r").is_some()
            || strip_directive(t, ":on").is_some()
    }) || script.contains("$(")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_files(_: &Path) -> std::io::Result<String> {
        Err(std::io::Error::other("none"))
    }

    #[test]
    fn sets_and_substitutes_variables() {
        let s = expand(":setvar DB sales\nuse $(DB)\nGO", None, &no_files).unwrap();
        assert_eq!(s.text, "use sales\nGO\n");
    }

    #[test]
    fn repeats_a_batch() {
        let s = expand("insert t default values\nGO 3", None, &no_files).unwrap();
        assert_eq!(s.text.matches("insert").count(), 3);
    }

    #[test]
    fn includes_files_and_refuses_undefined_variables() {
        let read = |p: &Path| -> std::io::Result<String> {
            assert!(p.ends_with("inc.sql"));
            Ok("select 2".into())
        };
        let s = expand("select 1\n:r inc.sql", Some(Path::new("/x")), &read).unwrap();
        assert!(s.text.contains("select 2"));
        assert!(matches!(
            expand("select $(X)", None, &no_files),
            Err(SqlcmdError::UndefinedVariable { .. })
        ));
    }

    #[test]
    fn reads_on_error() {
        let s = expand(":on error ignore\nselect 1", None, &no_files).unwrap();
        assert!(!s.stop_on_error);
    }
}
