//! Safety rules per connection (connection types, safe mode,
//! the "UPDATE without WHERE" warning): what a run must be asked about or is refused, checked before
//! the statements reach the session.

use crate::commands::{AppCommand, ExecuteScope};
use crate::i18n::{t, tf};
use crate::overlays::confirmation::Confirmation;
use crate::state::AppState;
use gogosql_abstractions::{
    ConfirmStatements, ConnectionDescriptor, NotificationSeverity, SafetyRules, StatementInfo,
    StatementKind,
};
use gogosql_data::Session;
use std::sync::Arc;

/// The rules in force for a connection.
pub fn rules(state: &AppState, descriptor: &ConnectionDescriptor) -> SafetyRules {
    state.settings.ext.environments.effective(descriptor)
}

/// The text with comments and quoted literals blanked, upper-cased: enough to look for words.
fn words_only(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' | '`' => {
                let close = c;
                for d in chars.by_ref() {
                    if d == close {
                        break;
                    }
                }
                out.push(' ');
            }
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

/// Whether a statement is an UPDATE or DELETE that touches every row (no WHERE at all).
pub fn is_unbounded_write(sql: &str) -> bool {
    let text = words_only(sql);
    let mut words = text
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty());
    // A CTE in front (WITH x AS (...) DELETE ...): the main verb is the first UPDATE/DELETE.
    let first = words.next().unwrap_or("");
    let verb_is_write = matches!(first, "UPDATE" | "DELETE")
        || (first == "WITH"
            && text
                .split_whitespace()
                .any(|w| w == "UPDATE" || w == "DELETE"));
    if !verb_is_write {
        return false;
    }
    !text
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|w| w == "WHERE" || w == "CURRENT")
}

/// The one-based lines of the unbounded writes of a script, for the warning while typing.
pub fn unbounded_lines(statements: &[StatementInfo]) -> Vec<usize> {
    statements
        .iter()
        .filter(|s| is_unbounded_write(&s.text))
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

/// Lets the next run through without asking (the user accepted the confirmation).
pub fn approve_next_run(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(BYPASS), true));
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
    let bypass = state
        .ctx
        .data_mut(|d| d.remove_temp::<bool>(egui::Id::unique(BYPASS)))
        .unwrap_or(false);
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
        statements
            .iter()
            .filter(|s| is_unbounded_write(&s.text))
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
            crate::workspace::wb(crate::workspace::WorkbenchCommand::ApproveNextRun(scope)),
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
    use super::is_unbounded_write as u;

    #[test]
    fn writes_without_where_are_found() {
        assert!(u("DELETE FROM t"));
        assert!(u("update t set a = 1 -- where x"));
        assert!(!u("UPDATE t SET a = 'where' WHERE id = 1"));
        assert!(!u("SELECT * FROM t"));
        assert!(!u("DELETE FROM t WHERE CURRENT OF c"));
    }
}
