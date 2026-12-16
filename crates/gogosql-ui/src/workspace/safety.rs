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
use gogosql_sql::tokenizer::{TokenKind, tokenize_checked};
use std::sync::Arc;

/// The rules in force for a connection.
pub fn rules(state: &AppState, descriptor: &ConnectionDescriptor) -> SafetyRules {
    state.settings.ext.environments.effective(descriptor)
}

/// The upper-cased words of each parenthesised scope of a statement, innermost scopes first
/// and the top level last (`nested == false`). The dialect's own tokenizer (the one owner of SQL
/// lexing) drops comments, literals and quoted names, so a `WHERE` inside any of them (`#`
/// comments, dollar quotes, nested comments included) never counts. Also says whether every
/// comment, string and quote was closed under that reading.
fn scopes(sql: &str, options: &SplitterOptions) -> (Vec<(Vec<String>, bool)>, bool) {
    let (tokens, complete) = tokenize_checked(sql, Some(options));
    let mut open: Vec<Vec<String>> = vec![Vec::new()];
    let mut done = Vec::new();
    for token in tokens {
        match token.kind {
            TokenKind::Word => {
                if let Some(scope) = open.last_mut() {
                    scope.push(token.text.to_ascii_uppercase());
                }
            }
            TokenKind::Punctuation if token.text == "(" => open.push(Vec::new()),
            TokenKind::Punctuation if token.text == ")" && open.len() > 1 => {
                if let Some(scope) = open.pop() {
                    done.push((scope, true));
                }
            }
            _ => {}
        }
    }
    // Unclosed parentheses close at the end of the text, the top level last.
    while let Some(scope) = open.pop() {
        let nested = !open.is_empty();
        done.push((scope, nested));
    }
    (done, complete)
}

/// Whether a statement is an UPDATE or DELETE that touches every row (no WHERE of its own).
/// Behind a CTE list (`WITH x AS (...) DELETE ...`) the main verb is the first statement verb
/// outside the CTE bodies, and only a WHERE in the write's own scope counts: a WHERE inside a
/// CTE or a sub-query does not bound the write, and `FOR UPDATE` on a read is not a write.
/// A data-modifying CTE body (`WITH d AS (DELETE FROM t RETURNING *) SELECT …`) is a write of
/// its own and is checked the same way.
///
/// Fail-closed: the statement is flagged when any reading the server could make of it
/// ([`gogosql_sql::lexer::readings`]: session-dependent backslashes and `"` quotes) is an
/// unbounded write, or when a reading leaves something open.
pub fn is_unbounded_write(sql: &str, options: &SplitterOptions) -> bool {
    gogosql_sql::lexer::readings(options)
        .iter()
        .any(|reading| unbounded_in(sql, reading))
}

fn unbounded_in(sql: &str, options: &SplitterOptions) -> bool {
    let (scopes, complete) = scopes(sql, options);
    scopes
        .iter()
        .any(|(words, nested)| unbounded_scope(words, *nested, complete))
}

/// One scope's verdict: its statement verb (after a CTE list) is UPDATE or DELETE and no WHERE
/// (or `WHERE CURRENT OF`) of the same scope bounds it. A nested scope counts only as a whole
/// statement (`DELETE … FROM`, `UPDATE … SET`), never a bare word such as a privilege list.
fn unbounded_scope(words: &[String], nested: bool, complete: bool) -> bool {
    let Some(first) = words.first() else {
        return false;
    };
    let verb_at = if first == "WITH" {
        words.iter().position(|w| {
            matches!(
                w.as_str(),
                "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "VALUES"
            )
        })
    } else {
        Some(0)
    };
    let Some(verb_at) = verb_at else {
        return false;
    };
    let verb = words[verb_at].as_str();
    if !matches!(verb, "UPDATE" | "DELETE") {
        return false;
    }
    let rest = &words[verb_at + 1..];
    if nested
        && !rest
            .iter()
            .any(|w| w == if verb == "UPDATE" { "SET" } else { "FROM" })
    {
        return false;
    }
    // A write whose text leaves something open is flagged: its WHERE may be read otherwise.
    !complete || !rest.iter().any(|w| w == "WHERE" || w == "CURRENT")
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
pub fn approval_key(runs: &[(&Arc<Session>, &[StatementInfo])], scope: ExecuteScope) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::mem::discriminant(&scope).hash(&mut h);
    for (session, statements) in runs {
        session.id().hash(&mut h);
        statements.len().hash(&mut h);
        for s in *statements {
            s.text.hash(&mut h);
        }
    }
    h.finish()
}

/// Lets the run with this [`approval_key`] through without asking (the user accepted the
/// confirmation). Any other run consumes it without being let through.
pub fn approve_next_run(ctx: &egui::Context, key: u64) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(BYPASS), key));
}

/// What the safety rules say about a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// It may start now.
    Run,
    /// A rule refuses it (a notification said so); asking again changes nothing.
    Refused,
    /// A confirmation was queued: accepting it sends the run's `rerun` command.
    Asked,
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
    review(state, &[(session, statements)], scope, rerun) == Verdict::Run
}

/// **Proxy** (GoF) in front of every run of SQL the user wrote, whatever starts it (the editor,
/// a monitor over several connections, a report, a dashboard tile): the one place the rules of
/// each connection are read. A refusal on any connection refuses the whole run; the
/// connections that ask are asked about together, in one confirmation, and accepting it sends
/// `rerun`, which lets exactly these statements on these connections through once.
pub fn review(
    state: &mut AppState,
    runs: &[(&Arc<Session>, &[StatementInfo])],
    scope: ExecuteScope,
    rerun: AppCommand,
) -> Verdict {
    let key = approval_key(runs, scope);
    let bypass = state
        .ctx
        .data_mut(|d| d.remove_temp::<u64>(egui::Id::unique(BYPASS)))
        == Some(key);
    let mut refused = false;
    let mut parts: Vec<String> = Vec::new();
    for (session, statements) in runs {
        let descriptor = session.descriptor();
        let rules = rules(state, descriptor);
        // A batch is read statement by statement: its first word says nothing of the others.
        let dialect = session.dialect();
        let statements = dialect.statements_within(statements);
        // Blocks are never lifted by a confirmation. The one rule of every operation decides
        // ([`Operation::of_run`], [`Gate`]): an unclassified statement (`EXEC`, `CALL`) counts
        // as a structure change, as everywhere else.
        if let Some(refusal) = Gate::of(Operation::of_run(&statements), &rules).refusal {
            state.notify_simple(
                NotificationSeverity::Warning,
                "Safety_BlockedTitle",
                Some(refusal),
                &[crate::workspace::connection_name(descriptor)],
            );
            refused = true;
            continue;
        }
        if bypass || refused {
            continue;
        }
        let unbounded: Vec<&StatementInfo> = if state.settings.ext.warn_unbounded_writes {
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
        if ask {
            parts.push(tf(
                "Safety_ConfirmMessage",
                &[
                    &statements.len(),
                    &writes,
                    &crate::workspace::connection_name(descriptor),
                    &t(descriptor.environment.key()),
                ],
            ));
        }
        if !unbounded.is_empty() {
            let lines = unbounded
                .iter()
                .map(|s| s.start_line.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(tf("Safety_UnboundedMessage", &[&lines]));
        }
    }
    if refused {
        return Verdict::Refused;
    }
    if bypass || parts.is_empty() {
        return Verdict::Run;
    }
    let confirmation = Confirmation::new(
        t("Safety_ConfirmTitle"),
        parts.join("\n\n"),
        t("Execution_RunAnyway"),
        vec![
            crate::workspace::wb(crate::workspace::WorkbenchCommand::ApproveNextRun(key)),
            rerun,
        ],
    );
    state.send(AppCommand::ShowConfirmation(Box::new(confirmation)));
    Verdict::Asked
}

/// What an operation that is not a typed script does to a connection (the deployment cart's
/// "Copy to", "Transfer data", the "Apply directly" dialog and everything built on it): the same
/// rules as a run decide whether it is refused or asked about. [`gate`] is the one place that
/// reads the rules for it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Operation {
    /// Creates or changes objects.
    pub structure: bool,
    /// Loads rows in bulk.
    pub import: bool,
    /// Runs several statements the user wrote (pre/post scripts).
    pub scripts: bool,
    /// Changes rows (generated UPDATE, DELETE, TRUNCATE).
    pub data: bool,
}

impl Operation {
    /// An operation that loads rows in bulk.
    pub const IMPORT: Self = Self {
        structure: false,
        import: true,
        scripts: false,
        data: false,
    };

    /// What generated statements do, read from their kinds: schema changes change structure,
    /// data modifications change rows, anything the classifier cannot place counts as a
    /// structure change (fail-closed).
    pub fn of_kinds(kinds: impl IntoIterator<Item = StatementKind>) -> Self {
        let mut op = Self::default();
        for kind in kinds {
            match kind {
                StatementKind::SchemaChange | StatementKind::Other => op.structure = true,
                StatementKind::DataModification => op.data = true,
                StatementKind::Query | StatementKind::TransactionControl => {}
            }
        }
        op
    }

    /// What a typed run does: its statements' kinds, and several statements count as a script.
    pub fn of_run(statements: &[StatementInfo]) -> Self {
        Self {
            scripts: statements.len() > 1,
            ..Self::of_kinds(statements.iter().map(|s| s.kind))
        }
    }

    /// Whether it changes anything at all (a read-only maintenance check does not).
    pub fn writes(&self) -> bool {
        self.structure || self.import || self.scripts || self.data
    }

    /// The block of `rules` that refuses this operation, as its message key.
    pub fn refusal(&self, rules: &SafetyRules) -> Option<&'static str> {
        if self.structure && rules.block_structure {
            Some("Safety_BlockedStructure")
        } else if self.import && rules.block_import {
            Some("Safety_BlockedImport")
        } else if self.scripts && rules.block_scripts {
            Some("Safety_BlockedScripts")
        } else if self.data && rules.block_data_edit {
            Some("Safety_BlockedData")
        } else {
            None
        }
    }
}

/// The verdict of the rules on an [`Operation`]: refused (the message key), or allowed and
/// whether the user must confirm it first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Gate {
    pub refusal: Option<&'static str>,
    pub confirm: bool,
}

impl Gate {
    /// The verdict of `rules` on `operation`.
    pub fn of(operation: Operation, rules: &SafetyRules) -> Self {
        Self {
            refusal: operation.refusal(rules),
            confirm: operation.writes() && rules.confirm != ConfirmStatements::Never,
        }
    }

    /// The refusal as the text shown beside a disabled button.
    pub fn refusal_text(&self, descriptor: &ConnectionDescriptor) -> Option<String> {
        self.refusal
            .map(|key| tf(key, &[&crate::workspace::connection_name(descriptor)]))
    }
}

/// The label of the acknowledgement a dialog asks for when [`Gate::confirm`] is set.
pub fn acknowledgement(descriptor: &ConnectionDescriptor) -> String {
    tf(
        "Safety_Acknowledge",
        &[
            &crate::workspace::connection_name(descriptor),
            &t(descriptor.environment.key()),
        ],
    )
}

/// The one gate of every operation: the rules of `descriptor` applied to `operation`. Dialogs
/// that are themselves the confirmation ("Transfer data", "Apply directly") show the refusal
/// as the reason their button is disabled and the acknowledgement when `confirm` is set;
/// commands go through [`approve_operation`], which queues the confirmation.
pub fn gate(state: &AppState, descriptor: &ConnectionDescriptor, operation: Operation) -> Gate {
    Gate::of(operation, &rules(state, descriptor))
}

/// Checks an [`Operation`] on `session` against its rules ([`gate`]), like [`approve`] does for
/// a run. Returns `true` when it may start now; otherwise it was refused (with the
/// notification) or a confirmation was queued (on a connection whose rules ask before writes,
/// Production by default) that approves `key` and sends `rerun`.
pub fn approve_operation(
    state: &mut AppState,
    session: &Session,
    operation: Operation,
    key: u64,
    message: String,
    rerun: AppCommand,
) -> bool {
    let descriptor = session.descriptor();
    let verdict = gate(state, descriptor, operation);
    if let Some(refusal) = verdict.refusal {
        state.notify_simple(
            NotificationSeverity::Warning,
            "Safety_BlockedTitle",
            Some(refusal),
            &[crate::workspace::connection_name(descriptor)],
        );
        return false;
    }
    let bypass = state
        .ctx
        .data_mut(|d| d.remove_temp::<u64>(egui::Id::unique(BYPASS)))
        == Some(key);
    if bypass || !verdict.confirm {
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
            ..Operation::default()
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
    fn the_gate_reads_kinds_blocks_and_confirmation() {
        use super::{Gate, Operation};
        use gogosql_abstractions::{
            ConfirmStatements, ConnectionEnvironment, SafetyRules, StatementKind,
        };
        let drop = Operation::of_kinds([StatementKind::SchemaChange]);
        assert!(drop.structure && !drop.data);
        let delete = Operation::of_kinds([StatementKind::DataModification]);
        assert!(delete.data && !delete.structure);
        assert!(!Operation::of_kinds([StatementKind::Query]).writes());
        let blocked = SafetyRules {
            block_data_edit: true,
            ..SafetyRules::default()
        };
        assert_eq!(
            Gate::of(delete, &blocked).refusal,
            Some("Safety_BlockedData")
        );
        let production = SafetyRules::for_environment(ConnectionEnvironment::Production);
        assert_ne!(production.confirm, ConfirmStatements::Never);
        assert!(Gate::of(drop, &production).confirm);
        // A read-only check is never asked about.
        assert!(!Gate::of(Operation::default(), &production).confirm);
        assert!(!Gate::of(drop, &SafetyRules::default()).confirm);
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
        // A data-modifying CTE is a write of its own, whatever the outer verb.
        assert!(u(
            "WITH d AS (DELETE FROM orders RETURNING *) SELECT count(*) FROM d"
        ));
        assert!(u(
            "WITH u AS (UPDATE t SET a = 1 RETURNING id) SELECT * FROM u"
        ));
        assert!(!u(
            "WITH d AS (DELETE FROM orders WHERE id = 1 RETURNING *) SELECT count(*) FROM d"
        ));
        assert!(u(
            "WITH a AS (SELECT 1), d AS (DELETE FROM t RETURNING *) SELECT * FROM d WHERE x = 1"
        ));
        // A privilege list is not a statement.
        assert!(!u("GRANT SELECT, UPDATE (a) ON t TO u"));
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
        // A literal left open hides whatever follows: flagged.
        assert!(u("UPDATE t SET a = 'x WHERE id = 1"));
        assert!(!u("SELECT 'open"));
        // `#` comments, dollar quotes and nested comments hide their WHERE where the dialect has them.
        let mysql = SplitterOptions {
            supports_hash_line_comments: true,
            supports_backtick_identifiers: true,
            ..SplitterOptions::ansi()
        };
        assert!(is_unbounded_write(
            "DELETE FROM orders # WHERE id = 5",
            &mysql
        ));
        let postgres = SplitterOptions {
            supports_dollar_quoting: true,
            supports_nested_block_comments: true,
            ..SplitterOptions::ansi()
        };
        assert!(is_unbounded_write(
            "UPDATE docs SET body = $$see where$$",
            &postgres
        ));
        assert!(is_unbounded_write(
            "UPDATE t SET a = 1 /* x /* y */ WHERE id = 1 */",
            &postgres
        ));
        assert!(!is_unbounded_write(
            "UPDATE docs SET body = $$x$$ WHERE id = 1",
            &postgres
        ));
    }
}
