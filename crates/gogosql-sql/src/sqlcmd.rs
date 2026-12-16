//! SQLCMD mode for SQL Server scripts: `:setvar NAME value`, `$(NAME)`,
//! `:r file`, `:on error exit|ignore`, and `GO n` to run a batch n times.
//!
//! The script is expanded on the client into plain T-SQL batches separated by `GO`, which the
//! SQL Server splitter already understands; the engine never sees a directive.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use gogosql_abstractions::{ErrorDetail, GgsError, StatementInfo, StatementRepeat};

use crate::Dialect;

/// How deep `:r` includes may nest before the script is refused.
pub const MAX_INCLUDE_DEPTH: usize = 32;

/// The most times `GO n` repeats a batch.
pub const MAX_REPEAT: usize = 10_000;

/// One batch of an expanded script and how many times `GO n` runs it. The copies are never
/// written out: the runner repeats the batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlcmdBatch {
    pub text: String,
    pub repeat: usize,
}

/// What an expanded script says beyond its text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SqlcmdScript {
    /// The T-SQL batches in order, directives removed and variables substituted.
    pub batches: Vec<SqlcmdBatch>,
    /// `:on error exit` (the default) stops at the first error; `ignore` goes on.
    pub stop_on_error: bool,
    pub variables: HashMap<String, String>,
}

impl SqlcmdScript {
    /// The statements to run and the `GO n` repeats over them: each batch is split once and
    /// kept once, so the runner repeats it instead of holding n copies.
    pub fn statements(&self, dialect: &dyn Dialect) -> (Vec<StatementInfo>, Vec<StatementRepeat>) {
        let mut statements = Vec::new();
        let mut repeats = Vec::new();
        for batch in &self.batches {
            let first = statements.len();
            statements.extend(dialect.split_script(&batch.text).statements);
            let count = statements.len() - first;
            if batch.repeat > 1 && count > 0 {
                repeats.push(StatementRepeat {
                    first,
                    count,
                    times: batch.repeat,
                });
            }
        }
        for (index, s) in statements.iter_mut().enumerate() {
            s.index = index;
        }
        (statements, repeats)
    }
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
    IncludeTooDeep {
        path: String,
        line: usize,
    },
    Unsupported {
        directive: String,
        line: usize,
    },
    /// `GO n` with n above [`MAX_REPEAT`].
    RepeatTooLarge {
        line: usize,
    },
}

impl SqlcmdError {
    /// The stable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::UndefinedVariable { .. } => "GGS-SQLCMD-0001",
            Self::IncludeFailed { .. } => "GGS-SQLCMD-0002",
            Self::IncludeCycle { .. } => "GGS-SQLCMD-0003",
            Self::IncludeTooDeep { .. } => "GGS-SQLCMD-0004",
            Self::Unsupported { .. } => "GGS-SQLCMD-0005",
            Self::RepeatTooLarge { .. } => "GGS-SQLCMD-0006",
        }
    }

    /// The localization key of the message; its arguments come from [`SqlcmdError::detail`].
    pub fn message_key(&self) -> &'static str {
        match self {
            Self::UndefinedVariable { .. } => "Sqlcmd_UndefinedVariable",
            Self::IncludeFailed { .. } => "Sqlcmd_IncludeFailed",
            Self::IncludeCycle { .. } => "Sqlcmd_IncludeCycle",
            Self::IncludeTooDeep { .. } => "Sqlcmd_IncludeTooDeep",
            Self::Unsupported { .. } => "Sqlcmd_Unsupported",
            Self::RepeatTooLarge { .. } => "Sqlcmd_RepeatTooLarge",
        }
    }

    /// The error as the reporting funnel takes it: code, localization key and arguments, the
    /// English text kept as the technical message.
    pub fn detail(&self) -> ErrorDetail {
        let detail = ErrorDetail::new(self.message_key())
            .code(self.code())
            .technical(self.to_string());
        match self {
            Self::UndefinedVariable { name, line } => detail.arg(line).arg(name),
            Self::IncludeFailed {
                path,
                line,
                message,
            } => detail.arg(line).arg(path).arg(message),
            Self::IncludeCycle { path } => detail.arg(path),
            Self::IncludeTooDeep { path, line } => {
                detail.arg(line).arg(path).arg(MAX_INCLUDE_DEPTH)
            }
            Self::Unsupported { directive, line } => detail.arg(line).arg(directive),
            Self::RepeatTooLarge { line } => detail.arg(line).arg(MAX_REPEAT),
        }
    }
}

impl From<SqlcmdError> for GgsError {
    fn from(error: SqlcmdError) -> Self {
        GgsError::detailed(error.detail())
    }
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
            Self::IncludeTooDeep { path, line } => write!(
                f,
                "Line {line}: {path} is nested more than {MAX_INCLUDE_DEPTH} includes deep."
            ),
            Self::Unsupported { directive, line } => {
                write!(
                    f,
                    "Line {line}: the directive {directive} is not supported."
                )
            }
            Self::RepeatTooLarge { line } => write!(
                f,
                "Line {line}: GO can repeat a batch at most {MAX_REPEAT} times."
            ),
        }
    }
}

/// Expands `script`. `file` is the script's own file, if it has one: `:r` paths are relative
/// to its folder and including it again is a cycle. `read` reads a file (a seam so the
/// expansion is testable without a disk). Reads files: run it off the interface thread.
pub fn expand(
    script: &str,
    file: Option<&Path>,
    read: &dyn Fn(&Path) -> std::io::Result<String>,
) -> Result<SqlcmdScript, SqlcmdError> {
    let mut out = SqlcmdScript {
        stop_on_error: true,
        ..Default::default()
    };
    let mut stack: Vec<PathBuf> = file.map(identity).into_iter().collect();
    let base = file.and_then(Path::parent);
    let mut batch = String::new();
    expand_into(script, base, read, &mut out, &mut stack, &mut batch)?;
    push_batch(&mut out, &mut batch, 1);
    Ok(out)
}

/// The path that identifies a file for cycle detection: canonical where the file exists (links
/// and `..` resolved), else normalized by hand.
fn identity(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        let mut out = PathBuf::new();
        for part in path.components() {
            match part {
                Component::ParentDir => {
                    if !out.pop() {
                        out.push("..");
                    }
                }
                Component::CurDir => {}
                other => out.push(other),
            }
        }
        out
    })
}

fn push_batch(out: &mut SqlcmdScript, batch: &mut String, repeat: usize) {
    if !batch.trim().is_empty() {
        out.batches.push(SqlcmdBatch {
            text: std::mem::take(batch),
            repeat,
        });
    }
    batch.clear();
}

/// Directives this mode reads; every other `:word` (or `:!!`) is refused, never sent to the
/// server as T-SQL.
const DIRECTIVES: &[&str] = &[":setvar", ":on", ":r"];

fn expand_into(
    script: &str,
    base: Option<&Path>,
    read: &dyn Fn(&Path) -> std::io::Result<String>,
    out: &mut SqlcmdScript,
    stack: &mut Vec<PathBuf>,
    batch: &mut String,
) -> Result<(), SqlcmdError> {
    let options = gogosql_abstractions::SplitterOptions::sqlserver();
    // Where the comment, string or quoted name left open by an earlier line ends (a byte offset
    // into `script`), and whether it is a comment. It is found once, with one scan from its
    // start, so a long multi-line comment costs one pass. A line that starts inside one is text,
    // never a directive or a GO; inside a comment no variable is substituted.
    let mut open: Option<(usize, bool)> = None;
    let mut line_start = 0;
    for (index, piece) in script.split_inclusive('\n').enumerate() {
        let start = line_start;
        line_start += piece.len();
        let raw = piece.strip_suffix('\n').unwrap_or(piece);
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let line_no = index + 1;
        if let Some((end, comment)) = open.take() {
            let inside = &raw[..end.saturating_sub(start).min(raw.len())];
            if comment {
                batch.push_str(inside);
            } else {
                batch.push_str(&substitute(inside, &out.variables, line_no)?);
            }
            if inside.len() < raw.len() {
                // The construct closes on this line: what follows it is code again.
                open = push_code(
                    batch,
                    script,
                    start,
                    raw,
                    inside.len(),
                    &out.variables,
                    line_no,
                    &options,
                )?;
            } else if end > start + raw.len() {
                open = Some((end, comment));
            }
            batch.push('\n');
            continue;
        }
        let trimmed = raw.trim();
        if let Some(rest) = strip_directive(trimmed, ":setvar") {
            let rest = rest.trim();
            let (name, value) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let value = value.trim().trim_matches('"').to_string();
            out.variables.insert(name.to_ascii_uppercase(), value);
            continue;
        }
        if let Some(rest) = strip_directive(trimmed, ":on") {
            // `:on error exit|ignore`; anything else is refused, never silently skipped.
            let words: Vec<String> = rest
                .split_whitespace()
                .map(str::to_ascii_lowercase)
                .collect();
            match words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["error", "exit"] => out.stop_on_error = true,
                ["error", "ignore"] => out.stop_on_error = false,
                _ => {
                    return Err(SqlcmdError::Unsupported {
                        directive: trimmed.to_string(),
                        line: line_no,
                    });
                }
            }
            continue;
        }
        if let Some(rest) = strip_directive(trimmed, ":r") {
            let name = substitute(rest.trim().trim_matches('"'), &out.variables, line_no)?;
            let path = match base {
                Some(b) if Path::new(&name).is_relative() => b.join(&name),
                _ => PathBuf::from(&name),
            };
            let id = identity(&path);
            if stack.contains(&id) {
                return Err(SqlcmdError::IncludeCycle {
                    path: path.display().to_string(),
                });
            }
            if stack.len() > MAX_INCLUDE_DEPTH {
                return Err(SqlcmdError::IncludeTooDeep {
                    path: path.display().to_string(),
                    line: line_no,
                });
            }
            let included = read(&path).map_err(|e| SqlcmdError::IncludeFailed {
                path: path.display().to_string(),
                line: line_no,
                message: e.to_string(),
            })?;
            stack.push(id);
            expand_into(&included, path.parent(), read, out, stack, batch)?;
            stack.pop();
            if !batch.is_empty() && !batch.ends_with('\n') {
                batch.push('\n');
            }
            continue;
        }
        let mut chars = trimmed.chars();
        if chars.next() == Some(':') && chars.next().is_some_and(|c| c.is_alphabetic() || c == '!')
        {
            let word = trimmed.split_whitespace().next().unwrap_or(trimmed);
            if !DIRECTIVES.iter().any(|d| d.eq_ignore_ascii_case(word)) {
                return Err(SqlcmdError::Unsupported {
                    directive: word.to_string(),
                    line: line_no,
                });
            }
        }
        // GO [n] [-- comment]
        if let Some(count) = crate::splitter::batch_separator_line(trimmed, "GO") {
            // A count past the bound (even one too long for an integer) is refused, never cut.
            let count = match count {
                Some(n) => match n.parse::<usize>() {
                    Ok(n) if n <= MAX_REPEAT => n.max(1),
                    _ => return Err(SqlcmdError::RepeatTooLarge { line: line_no }),
                },
                None => 1,
            };
            push_batch(out, batch, count);
            continue;
        }
        open = push_code(
            batch,
            script,
            start,
            raw,
            0,
            &out.variables,
            line_no,
            &options,
        )?;
        batch.push('\n');
    }
    Ok(())
}

/// Appends `raw[from..]` (code, the line starting at byte `line_start` of `script`) with its
/// variables substituted, and returns the end and kind of a construct it leaves open.
#[allow(clippy::too_many_arguments)]
fn push_code(
    batch: &mut String,
    script: &str,
    line_start: usize,
    raw: &str,
    from: usize,
    variables: &HashMap<String, String>,
    line_no: usize,
    options: &gogosql_abstractions::SplitterOptions,
) -> Result<Option<(usize, bool)>, SqlcmdError> {
    let code = &raw[from..];
    batch.push_str(&substitute_code(code, variables, line_no, options)?);
    Ok(
        crate::lexer::open_construct(code, options).map(|(at, comment)| {
            let at = line_start + from + at;
            (crate::lexer::construct_end(script, at, options), comment)
        }),
    )
}

fn strip_directive<'a>(line: &'a str, directive: &str) -> Option<&'a str> {
    let head = line.get(..directive.len())?;
    if !head.eq_ignore_ascii_case(directive) {
        return None;
    }
    let rest = &line[directive.len()..];
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some(rest)
}

/// [`substitute`] outside comments: `$(x)` in a comment is left as written.
fn substitute_code(
    line: &str,
    variables: &HashMap<String, String>,
    line_no: usize,
    options: &gogosql_abstractions::SplitterOptions,
) -> Result<String, SqlcmdError> {
    if !line.contains("$(") {
        return Ok(line.to_string());
    }
    let mut out = String::with_capacity(line.len());
    let mut code_from = 0;
    for token in crate::tokenizer::tokenize(line, Some(options)) {
        if token.kind == crate::TokenKind::Comment {
            out.push_str(&substitute(
                &line[code_from..token.start],
                variables,
                line_no,
            )?);
            out.push_str(token.text);
            code_from = token.start + token.text.len();
        }
    }
    out.push_str(&substitute(&line[code_from..], variables, line_no)?);
    Ok(out)
}

/// Replaces every `$(NAME)` with its value; an undefined name is an error.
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

    /// Audit cycle 32: code after a multi-line comment closes still has its variables replaced,
    /// and a long comment is read once (not rescanned per line).
    #[test]
    fn code_after_a_multi_line_comment_is_substituted() {
        let script = ":setvar T orders\n/* a\n$(nope) */ SELECT * FROM $(T)\nGO\n";
        let out = expand(script, None, &no_files).unwrap();
        assert_eq!(
            out.batches[0].text,
            "/* a\n$(nope) */ SELECT * FROM orders\n"
        );
        let long = format!("/*\n{}*/\nSELECT 1\n", "x\n".repeat(200_000));
        let started = std::time::Instant::now();
        let out = expand(&long, None, &no_files).unwrap();
        assert!(out.batches[0].text.ends_with("*/\nSELECT 1\n"));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn directives_inside_comments_and_strings_are_text() {
        let script = "SELECT 1\n/*\nGO\n:r missing.sql\n$(Undefined)\n*/\nSELECT 'a\nGO\nb'\nSELECT 2 -- $(Nope)\nGO\n";
        let read =
            |_: &Path| -> std::io::Result<String> { Err(std::io::ErrorKind::NotFound.into()) };
        let mut out = SqlcmdScript::default();
        let mut stack = Vec::new();
        let mut batch = String::new();
        expand_into(script, None, &read, &mut out, &mut stack, &mut batch).unwrap();
        assert!(batch.is_empty(), "{batch}");
        assert_eq!(out.batches.len(), 1, "{:?}", out.batches);
        assert!(out.batches[0].text.contains(":r missing.sql"));
        assert!(out.batches[0].text.contains("$(Nope)"));
    }

    #[test]
    fn sets_and_substitutes_variables() {
        let s = expand(":setvar DB sales\nuse $(DB)\nGO", None, &no_files).unwrap();
        assert_eq!(
            s.batches,
            [SqlcmdBatch {
                text: "use sales\n".into(),
                repeat: 1
            }]
        );
    }

    #[test]
    fn repeats_a_batch() {
        let s = expand("insert t default values\nGO 3\nselect 1", None, &no_files).unwrap();
        // The batch is kept once with its count, never copied.
        assert_eq!(s.batches.len(), 2);
        assert_eq!(s.batches[0].repeat, 3);
        assert_eq!(s.batches[0].text.matches("insert").count(), 1);
        assert_eq!(s.batches[1].repeat, 1);
    }

    #[test]
    fn refuses_an_absurd_repeat() {
        let error = expand("select 1\nGO 10001", None, &no_files).unwrap_err();
        assert_eq!(error, SqlcmdError::RepeatTooLarge { line: 2 });
        assert_eq!(error.code(), "GGS-SQLCMD-0006");
        let error = expand("select 1\nGO 99999999999999999999999", None, &no_files).unwrap_err();
        assert_eq!(error, SqlcmdError::RepeatTooLarge { line: 2 });
        assert!(expand("select 1\nGO 10000", None, &no_files).is_ok());
    }

    #[test]
    fn includes_files_and_refuses_undefined_variables() {
        let read = |p: &Path| -> std::io::Result<String> {
            assert!(p.ends_with("inc.sql"));
            Ok("select 2".into())
        };
        let s = expand(
            "select 1\n:r inc.sql",
            Some(Path::new("/x/main.sql")),
            &read,
        )
        .unwrap();
        assert!(s.batches[0].text.contains("select 2"));
        assert!(matches!(
            expand("select $(X)", None, &no_files),
            Err(SqlcmdError::UndefinedVariable { .. })
        ));
    }

    #[test]
    fn reads_on_error() {
        let s = expand(":on error ignore\nselect 1", None, &no_files).unwrap();
        assert!(!s.stop_on_error);
        assert!(
            expand(":ON ERROR EXIT\nselect 1", None, &no_files)
                .unwrap()
                .stop_on_error
        );
        // A misspelt action is refused, never read as the default.
        for bad in [":on error ignor", ":on erro ignore", ":on"] {
            assert!(
                matches!(
                    expand(bad, None, &no_files),
                    Err(SqlcmdError::Unsupported { .. })
                ),
                "{bad}"
            );
        }
        assert!(!s.stop_on_error);
    }

    #[test]
    fn a_growing_include_path_is_a_cycle_not_a_stack_overflow() {
        // a.sql includes sub/../a.sql: the same file under a longer path every time.
        let read = |_: &Path| -> std::io::Result<String> { Ok(":r sub/../a.sql".into()) };
        assert!(matches!(
            expand(":r sub/../a.sql", Some(Path::new("/nowhere/a.sql")), &read),
            Err(SqlcmdError::IncludeCycle { .. })
        ));
        // Distinct files without end stop at the depth limit.
        let next = std::cell::Cell::new(0);
        let deeper = |_: &Path| -> std::io::Result<String> {
            next.set(next.get() + 1);
            Ok(format!(":r d{}.sql", next.get()))
        };
        assert!(matches!(
            expand(":r d0.sql", Some(Path::new("/nowhere/m.sql")), &deeper),
            Err(SqlcmdError::IncludeTooDeep { .. })
        ));
    }

    #[test]
    fn refuses_every_unknown_directive() {
        for script in [":!! dir", ":setvra X 1", ":connect s", ":EXIT"] {
            assert!(
                matches!(
                    expand(script, None, &no_files),
                    Err(SqlcmdError::Unsupported { .. })
                ),
                "{script}"
            );
        }
        // Not a directive: T-SQL that happens to start with a colon-free word.
        assert!(expand("select ':x'", None, &no_files).is_ok());
    }

    #[test]
    fn errors_carry_a_code_and_a_key() {
        let e = expand("select $(X)", None, &no_files).unwrap_err();
        let d = e.detail();
        assert_eq!(d.code.as_deref(), Some("GGS-SQLCMD-0001"));
        assert_eq!(d.message_key, "Sqlcmd_UndefinedVariable");
        assert_eq!(d.message_arguments, ["1", "X"]);
    }
}
