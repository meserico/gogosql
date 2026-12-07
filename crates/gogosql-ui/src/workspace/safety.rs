//! Safety rules per connection (connection types, safe mode,
//! the "UPDATE without WHERE" warning): what a run must be asked about or is refused, checked before
//! the statements reach the session.

use crate::commands::{AppCommand, ExecuteScope};
use crate::i18n::{t, tf};
use crate::overlays::confirmation::Confirmation;
use crate::state::AppState;
use gogosql_abstractions::SplitterOptions;
use gogosql_abstractions::{
    ConfirmStatements, ConnectionDescriptor, NotificationSeverity, SafetyRules, StatementInfo,
    StatementKind,
};
use gogosql_data::Session;
use gogosql_sql::Dialect;
use std::sync::Arc;

/// The rules in force for a connection.
pub fn rules(state: &AppState, descriptor: &ConnectionDescriptor) -> SafetyRules {
    state.settings.ext.environments.effective(descriptor)
}

/// The text with comments, quoted literals and quoted names blanked, upper-cased: enough to
/// look for words. The dialect says whether `[name]` is a quoted name and whether a backslash
/// escapes the next character inside a literal.
fn words_only(sql: &str, options: &SplitterOptions) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    let mut previous = ' ';
    while let Some(c) = chars.next() {
        let quote = match c {
            '\'' | '"' => Some(c),
            '`' if options.supports_backtick_identifiers => Some(c),
            '[' if options.supports_bracket_identifiers => Some(']'),
            _ => None,
        };
        if let Some(close) = quote {
            // Backslashes escape in every literal of the dialect, or only in `E'…'`.
            let backslash = c == '\''
                && (options.supports_backslash_escapes
                    || (options.supports_escape_string_prefix
                        && previous.eq_ignore_ascii_case(&'e')));
            while let Some(d) = chars.next() {
                if backslash && d == '\\' {
                    chars.next();
                } else if d == close {
                    // A doubled quote is an escaped quote, not the end.
                    if close != ']' && chars.peek() == Some(&close) {
                        chars.next();
                    } else {
                        break;
                    }
                }
            }
            out.push(' ');
            previous = ' ';
            continue;
        }
        previous = c;
        match c {
            '-' if chars.peek() == Some(&'-') => {
                for d in chars.by_ref() {
                    if d == '\n' {
                        break;
                    }
                }
                out.push(' ');
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for d in chars.by_ref() {
                    if last == '*' && d == '/' {
                        break;
                    }
                    last = d;
                }
                out.push(' ');
            }
            _ => out.push(c.to_ascii_uppercase()),
        }
    }
    out
}

/// The words of a text outside any parentheses, in order.
fn top_level_words(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut depth = 0usize;
    let mut start = None;
    for (i, c) in text.char_indices() {
        let word_char = c.is_alphanumeric() || c == '_';
        if word_char {
            if start.is_none() && depth == 0 {
                start = Some(i);
            }
            continue;
        }
        if let Some(s) = start.take() {
            words.push(&text[s..i]);
        }
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    if let Some(s) = start {
        words.push(&text[s..]);
    }
    words
}

/// Whether a statement is an UPDATE or DELETE that touches every row (no WHERE of its own).
/// Behind a CTE list (`WITH x AS (...) DELETE ...`) the main verb is the first statement verb
/// outside the CTE bodies, and only a WHERE outside parentheses counts: a WHERE inside a CTE
/// or a sub-query does not bound the write, and `FOR UPDATE` on a read is not a write.
pub fn is_unbounded_write(sql: &str, options: &SplitterOptions) -> bool {
    let text = words_only(sql, options);
    let words = top_level_words(&text);
    let Some(first) = words.first() else {
        return false;
    };
    let verb_at = if *first == "WITH" {
        words.iter().position(|w| {
            matches!(
                *w,
                "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "VALUES"
            )
        })
    } else {
        Some(0)
    };
    let Some(verb_at) = verb_at else {
        return false;
    };
    if !matches!(words[verb_at], "UPDATE" | "DELETE") {
        return false;
    }
    !words[verb_at..]
        .iter()
        .any(|w| *w == "WHERE" || *w == "CURRENT")
}

/// The one-based lines of the unbounded writes of a script, for the warning while typing.
pub fn unbounded_lines(dialect: &dyn Dialect, text: &str) -> Vec<usize> {
    let options = dialect.splitter_options();
    dialect
        .split(text)
        .iter()
        .filter(|s| is_unbounded_write(&s.text, options))
        .map(|s| s.start_line)
        .collect()
}

fn is_write(kind: StatementKind) -> bool {
    matches!(
        kind,
        StatementKind::DataModification | StatementKind::SchemaChange | StatementKind::Other
    )
}

const BYPASS: &str = "gogosql_safety_bypass";

/// What a confirmation approved: the session and the exact statements. A run that does not
/// match (another connection, other text) is never let through by it.
pub fn approval_key(session: &Session, statements: &[StatementInfo], scope: ExecuteScope) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    session.id().hash(&mut h);
    std::mem::discriminant(&scope).hash(&mut h);
    for s in statements {
        s.text.hash(&mut h);
    }
    h.finish()
}

/// Lets the run with this [`approval_key`] through without asking (the user accepted the
/// confirmation). Any other run consumes it without being let through.
pub fn approve_next_run(ctx: &egui::Context, key: u64) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(BYPASS), key));
}

/// Checks a run against the connection's rules. Returns `false` when the run must not start now:
/// it was refused (with a notification) or a confirmation was queued that sends `rerun` (the
/// same run again: an execution, or an EXPLAIN ANALYZE, which runs the statement too).
pub fn approve(
    state: &mut AppState,
    session: &Arc<Session>,
    statements: &[StatementInfo],
    scope: ExecuteScope,
    rerun: AppCommand,
) -> bool {
    let key = approval_key(session, statements, scope);
    let bypass = state
        .ctx
        .data_mut(|d| d.remove_temp::<u64>(egui::Id::unique(BYPASS)))
        == Some(key);
    let descriptor = session.descriptor();
    let rules = rules(state, descriptor);
    let refuse = |state: &AppState, key: &str| {
        state.notify_simple(
            NotificationSeverity::Warning,
            "Safety_BlockedTitle",
            Some(key),
            std::slice::from_ref(&descriptor.display_name),
        );
        false
    };
    // Blocks are never lifted by a confirmation.
    if rules.block_scripts && statements.len() > 1 {
        return refuse(state, "Safety_BlockedScripts");
    }
    if rules.block_data_edit
        && statements
            .iter()
            .any(|s| s.kind == StatementKind::DataModification)
    {
        return refuse(state, "Safety_BlockedData");
    }
    if rules.block_structure
        && statements
            .iter()
            .any(|s| s.kind == StatementKind::SchemaChange)
    {
        return refuse(state, "Safety_BlockedStructure");
    }
    if bypass {
        return true;
    }
    let unbounded: Vec<&StatementInfo> = if state.settings.ext.warn_unbounded_writes {
        let dialect = session.dialect();
        let options = dialect.splitter_options();
        statements
            .iter()
            .filter(|s| is_unbounded_write(&s.text, options))
            .collect()
    } else {
        Vec::new()
    };
    let writes = statements.iter().filter(|s| is_write(s.kind)).count();
    let ask = match rules.confirm {
        ConfirmStatements::Never => false,
        ConfirmStatements::Writes => writes > 0,
        ConfirmStatements::All => true,
    };
    if !ask && unbounded.is_empty() {
        return true;
    }
    let mut message = if ask {
        tf(
            "Safety_ConfirmMessage",
            &[
                &statements.len(),
                &writes,
                &descriptor.display_name,
                &t(descriptor.environment.key()),
            ],
        )
    } else {
        String::new()
    };
    if !unbounded.is_empty() {
        if !message.is_empty() {
            message.push_str("\n\n");
        }
        let lines = unbounded
            .iter()
            .map(|s| s.start_line.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        message.push_str(&tf("Safety_UnboundedMessage", &[&lines]));
    }
    let confirmation = Confirmation::new(
        t("Safety_ConfirmTitle"),
        message,
        t("Execution_RunAnyway"),
        vec![
            crate::workspace::wb(crate::workspace::WorkbenchCommand::ApproveNextRun(key)),
            rerun,
        ],
    );
    state.send(AppCommand::ShowConfirmation(Box::new(confirmation)));
    false
}

/// What a bulk operation that is not a typed script (the deployment cart's "Copy to") does to
/// a connection: the same rules as a run decide whether it is refused or asked about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Operation {
    /// Creates or changes objects.
    pub structure: bool,
    /// Loads rows in bulk.
    pub import: bool,
    /// Runs several statements the user wrote (pre/post scripts).
    pub scripts: bool,
}

impl Operation {
    /// The block of `rules` that refuses this operation, as its message key.
    pub fn refusal(&self, rules: &SafetyRules) -> Option<&'static str> {
        if self.structure && rules.block_structure {
            Some("Safety_BlockedStructure")
        } else if self.import && rules.block_import {
            Some("Safety_BlockedImport")
        } else if self.scripts && rules.block_scripts {
            Some("Safety_BlockedScripts")
        } else {
            None
        }
    }
}

/// Checks an [`Operation`] on `session` against its rules, like [`approve`] does for a run.
/// Returns `true` when it may start now; otherwise it was refused (with the notification) or a
/// confirmation was queued (on a connection whose rules ask before writes, Production by
/// default) that approves `key` and sends `rerun`.
pub fn approve_operation(
    state: &mut AppState,
    session: &Session,
    operation: Operation,
    key: u64,
    message: String,
    rerun: AppCommand,
) -> bool {
    let descriptor = session.descriptor();
    let rules = rules(state, descriptor);
    if let Some(refusal) = operation.refusal(&rules) {
        state.notify_simple(
            NotificationSeverity::Warning,
            "Safety_BlockedTitle",
            Some(refusal),
            std::slice::from_ref(&descriptor.display_name),
        );
        return false;
    }
    let bypass = state
        .ctx
        .data_mut(|d| d.remove_temp::<u64>(egui::Id::unique(BYPASS)))
        == Some(key);
    if bypass || rules.confirm == ConfirmStatements::Never {
        return true;
    }
    let confirmation = Confirmation::new(
        t("Safety_ConfirmTitle"),
        message,
        t("Execution_RunAnyway"),
        vec![
            crate::workspace::wb(crate::workspace::WorkbenchCommand::ApproveNextRun(key)),
            rerun,
        ],
    );
    state.send(AppCommand::ShowConfirmation(Box::new(confirmation)));
    false
}

/// The statement timeout of the preferences (0 = none).
pub fn timeout_seconds(state: &AppState) -> u32 {
    state.settings.ext.statement_timeout_seconds
}

#[cfg(test)]
mod tests {
    use super::is_unbounded_write;
    use gogosql_abstractions::SplitterOptions;

    fn u(sql: &str) -> bool {
        is_unbounded_write(sql, &SplitterOptions::ansi())
    }

    #[test]
    fn operations_are_refused_by_the_matching_block() {
        use super::Operation;
        use gogosql_abstractions::SafetyRules;
        let copy = Operation {
            structure: true,
            import: true,
            scripts: false,
        };
        let free = SafetyRules::default();
        assert_eq!(copy.refusal(&free), None);
        let rules = SafetyRules {
            block_import: true,
            ..SafetyRules::default()
        };
        assert_eq!(copy.refusal(&rules), Some("Safety_BlockedImport"));
        let rules = SafetyRules {
            block_scripts: true,
            ..SafetyRules::default()
        };
        assert_eq!(copy.refusal(&rules), None);
        let scripted = Operation {
            scripts: true,
            ..Operation::default()
        };
        assert_eq!(scripted.refusal(&rules), Some("Safety_BlockedScripts"));
    }

    #[test]
    fn writes_without_where_are_found() {
        assert!(u("DELETE FROM t"));
        assert!(u("update t set a = 1 -- where x"));
        assert!(!u("UPDATE t SET a = 'where' WHERE id = 1"));
        assert!(!u("SELECT * FROM t"));
        assert!(!u("DELETE FROM t WHERE CURRENT OF c"));
        // A read behind a CTE that locks its rows is not a write.
        assert!(!u(
            "WITH x AS (SELECT id FROM t) SELECT * FROM x FOR UPDATE"
        ));
        // A WHERE inside the CTE does not bound the DELETE.
        assert!(u("WITH x AS (SELECT id FROM t WHERE a = 1) DELETE FROM t"));
        assert!(!u(
            "WITH x AS (SELECT id FROM t) DELETE FROM t WHERE id IN (SELECT id FROM x)"
        ));
        assert!(u("UPDATE t SET a = (SELECT b FROM s WHERE s.id = 1)"));
        // A bracketed name is a name where the dialect quotes with brackets.
        let brackets = SplitterOptions {
            supports_bracket_identifiers: true,
            ..SplitterOptions::ansi()
        };
        assert!(is_unbounded_write("UPDATE t SET [where] = 1", &brackets));
        assert!(!is_unbounded_write(
            "UPDATE t SET [a] = 1 WHERE id = 2",
            &brackets
        ));
        // A backslash escape does not end the literal where the dialect honours it.
        let backslash = SplitterOptions {
            supports_backslash_escapes: true,
            ..SplitterOptions::ansi()
        };
        assert!(is_unbounded_write(
            "UPDATE t SET a = 'it\\' where'",
            &backslash
        ));
        assert!(!is_unbounded_write(
            "UPDATE t SET a = 'it\\'s' WHERE id = 1",
            &backslash
        ));
        // A doubled quote stays inside the literal.
        assert!(u("UPDATE t SET a = 'it''s where'"));
    }
}
