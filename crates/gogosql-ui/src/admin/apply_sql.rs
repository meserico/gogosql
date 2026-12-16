//! "Apply directly": generated SQL is shown, editable, and run on the
//! connection only after the user says so. Every destructive action of the explorer, the table
//! designer's Apply, maintenance and the SQL dump import go through this one dialog, so the rules
//! live in one place:
//!
//! - a read-only connection cannot run a change (the button is disabled with the reason);
//! - the connection's safety rules ([`safety::gate`], the one gate of every operation) refuse
//!   what they block (structure changes, imports, data changes: the button is disabled with
//!   the reason) and, on a connection that confirms writes (Production by default), need an
//!   explicit acknowledgement before the button enables;
//! - "continue after errors" turns the batch into a dump import that reports every failure;
//! - a script larger than [`LARGE_SCRIPT_BYTES`] is never put in a text box: a read-only preview
//!   is shown and the script runs a window at a time ([`super::script_stream`]), with progress;
//! - SQL that holds a secret (a password) is shown masked, cannot be edited, copied or opened in
//!   an editor, and runs as prepared.
//!
//! Command pattern: what to run is data (the SQL text), what to do afterwards is a list of
//! [`AppCommand`]s sent once the run succeeded.

use crate::commands::{AppCommand, EditorRequest};
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use crate::workspace::safety::{self, Gate, Operation};
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ConnectionEnvironment, ExecutionOptions,
    ExecutionRequest, StatementInfo, StatementResult,
};
use gogosql_data::Session;
use std::sync::Arc;

use super::run_log::RunLog;
use super::script_stream::{
    LARGE_SCRIPT_BYTES, PREVIEW_BYTES, ScriptSource, StreamProgress, preview_of,
};

/// Rebuilds the SQL from what the user typed in the dialog's input (rename, new schema…).
pub type SqlBuilder = Box<dyn Fn(&str) -> Option<String>>;

/// Statements holding a secret, each with the masked text that stands for it. It is the one
/// place that decides what of such a run is shown: the run log, its errors and anything copied
/// from the log see only the masked text, while the server gets the real one.
#[derive(Clone, Default)]
pub struct SecretMask {
    /// `(real, masked)` per prepared statement, by index.
    statements: Arc<[(String, String)]>,
    /// The secrets themselves, each with its spellings (as typed, and with `'` doubled as a
    /// SQL literal writes it): a driver error that quotes only a fragment of a statement is
    /// still scrubbed.
    secrets: Arc<[String]>,
}

impl SecretMask {
    /// `real` and `masked` are the same statements, in the same order.
    pub fn new(real: &[String], masked: Vec<String>, secret: &str) -> Self {
        let mut secrets: Vec<String> = Vec::new();
        if !secret.is_empty() {
            let escaped = secret.replace('\'', "''");
            // The longer spelling first, so its doubled quotes are not left half replaced.
            if escaped != secret {
                secrets.push(escaped);
            }
            secrets.push(secret.to_string());
        }
        Self {
            statements: real.iter().cloned().zip(masked).collect(),
            secrets: secrets.into(),
        }
    }

    fn is_empty(&self) -> bool {
        self.statements.is_empty()
    }

    /// The text to show for statement `index`, whose real text is `real`.
    fn shown<'a>(&'a self, index: usize, real: &'a str) -> &'a str {
        match self.statements.get(index) {
            Some((r, masked)) if core(r) == core(real) => masked,
            _ => real,
        }
    }

    /// `text` (an error, a message) with every real statement replaced by its masked text.
    fn scrub(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (real, masked) in self.statements.iter() {
            let real = core(real);
            if !real.is_empty() && out.contains(real) {
                out = out.replace(real, core(masked));
            }
        }
        for secret in self.secrets.iter() {
            if out.contains(secret.as_str()) {
                out = out.replace(secret.as_str(), MASK);
            }
        }
        out
    }
}

/// What a secret is replaced with in any text shown.
const MASK: &str = "********";

/// A statement without surrounding blanks or its terminator, as drivers report it.
fn core(statement: &str) -> &str {
    statement.trim().trim_end_matches(';').trim_end()
}

#[derive(Clone, Default)]
struct RunOutcome {
    log: RunLog,
    failed: usize,
    succeeded: usize,
    /// Statements went in whole batches: a batch that failed may have changed something first.
    batches: bool,
    mask: SecretMask,
}

impl RunOutcome {
    fn masked(mask: SecretMask) -> Self {
        Self {
            mask,
            ..Default::default()
        }
    }

    fn record(&mut self, r: &StatementResult) {
        let (ok, text) = describe(r, &self.mask);
        let text = if self.mask.is_empty() {
            text
        } else {
            self.mask.scrub(&text)
        };
        if ok {
            self.succeeded += 1;
        } else {
            self.failed += 1;
        }
        self.log.push(ok, &text);
    }

    /// The run failed, yet statements before the failure ran and stayed: nothing rolled them
    /// back (no atomic run, no rollback on error).
    fn partly_applied(&self, rolled_back: bool) -> bool {
        self.failed > 0 && (self.succeeded > 0 || self.batches) && !rolled_back
    }

    fn fail(&mut self, text: &str) {
        self.failed += 1;
        let text = self.mask.scrub(text);
        self.log.push(false, &text);
    }
}

/// A script too large for a text box: what the dialog shows of it, and where it runs from.
struct LargeScript {
    preview: String,
    size: u64,
    /// Streamed when run; `None` when the dialog holds the statements (prepared).
    source: Option<ScriptSource>,
}

/// How an "Apply directly" dialog ended, as its caller reads it ([`ApplySql::report_to`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    /// Still open, or running.
    Pending,
    /// Closed without running, or closed while running (the run was interrupted).
    NotRun,
    /// The run ended with an error.
    Failed,
    /// Every statement ran.
    Succeeded,
}

/// A shared [`RunState`]: the dialog writes it, the caller polls it.
#[derive(Debug, Clone, Default)]
pub struct RunSignal(Arc<std::sync::atomic::AtomicU8>);

impl RunSignal {
    pub fn get(&self) -> RunState {
        match self.0.load(std::sync::atomic::Ordering::SeqCst) {
            1 => RunState::NotRun,
            2 => RunState::Failed,
            3 => RunState::Succeeded,
            _ => RunState::Pending,
        }
    }

    fn set(&self, state: RunState) {
        let value = match state {
            RunState::Pending => 0,
            RunState::NotRun => 1,
            RunState::Failed => 2,
            RunState::Succeeded => 3,
        };
        self.0.store(value, std::sync::atomic::Ordering::SeqCst);
    }
}

/// However the dialog goes (Close, Escape, its caller's overlay closing), a caller still
/// waiting is told that nothing ran.
impl Drop for ApplySql {
    fn drop(&mut self) {
        if let Some(signal) = &self.report
            && signal.get() == RunState::Pending
        {
            signal.set(RunState::NotRun);
        }
    }
}

pub struct ApplySql {
    title: String,
    message: Option<String>,
    session: Arc<Session>,
    sql: String,
    input: Option<(String, String, SqlBuilder)>,
    /// The action only reads (maintenance CHECK): allowed on a read-only connection.
    read_only_ok: bool,
    destructive: bool,
    continue_on_error: bool,
    acknowledged: bool,
    running: Option<Pending<RunOutcome>>,
    outcome: Option<RunOutcome>,
    after: Vec<AppCommand>,
    /// Sent when the run stopped on an error after statements that stayed applied (DDL on an
    /// engine where it is not transactional): the caller reads the objects again, so the next
    /// script diffs against what the server has now.
    after_partial: Vec<AppCommand>,
    succeeded: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Kept alive until the run ends (or the dialog goes without running): a database session
    /// held closed while its database is dropped.
    hold: Option<Box<dyn std::any::Any + Send>>,
    /// Told how the dialog ended: a run that succeeded or failed, or no run at all (closed
    /// before running, or interrupted by closing).
    report: Option<RunSignal>,
    /// Statements already cut into complete batches, with the text they were shown as: run one
    /// by one as long as the text is not edited (routine bodies must not be split again).
    prepared: Option<(String, Vec<String>)>,
    /// The prepared statements run as one transaction: all of them or none (a trigger replaced
    /// by DROP and CREATE on an engine with transactional DDL).
    atomic: bool,
    /// Whether the run in flight (or the last one) really ran as one transaction: an edited
    /// text runs as an ordinary script even when [`Self::atomic`] was asked.
    ran_atomic: bool,
    /// The script opens its own transaction (a table rebuild): it stops at the first error and
    /// the transaction is rolled back, the foreign-key switch put back.
    rollback_on_error: bool,
    /// The statements open and end a transaction of their own (a SQL Server Agent job change):
    /// refused while the user has one open (see
    /// [`gogosql_abstractions::ExecutionOptions::own_transaction`]).
    own_transaction: bool,
    /// Set for a script too large to show whole.
    large: Option<LargeScript>,
    /// Set when the shown text is masked: it is read-only, never copied or opened in an
    /// editor, and the run is logged with the masked statements.
    mask: Option<SecretMask>,
    /// How far a streamed run got.
    progress: Option<Arc<StreamProgress>>,
    /// What the run does, when the caller said so (a data load); otherwise read from the
    /// statements' kinds.
    operation: Option<Operation>,
    /// The verdict of the safety rules on the text as it is, cleared when the text changes.
    gate: Option<Gate>,
}

/// Complete statements as an execution request's statement list, unsplit: each is run as one
/// command, so routine bodies, SQL Server batches and PL/SQL blocks reach the server whole.
pub fn prepared(session: &Session, statements: &[String]) -> Vec<StatementInfo> {
    let dialect = session.dialect();
    let mut line = 1;
    let mut offset = 0;
    statements
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let info = StatementInfo {
                index,
                text: text.clone(),
                start_offset: offset,
                length: text.len(),
                start_line: line,
                kind: gogosql_sql::classifier::classify(text, Some(dialect.splitter_options())),
            };
            line += text.lines().count() + 1;
            offset += text.len() + 1;
            info
        })
        .collect()
}

impl ApplySql {
    /// SQL to show and run; a text larger than [`LARGE_SCRIPT_BYTES`] is kept out of the text
    /// box and streamed when run.
    pub fn new(session: Arc<Session>, title: impl Into<String>, sql: impl Into<String>) -> Self {
        let sql: String = sql.into();
        if sql.len() > LARGE_SCRIPT_BYTES {
            let preview = preview_of(&sql, PREVIEW_BYTES).to_string();
            let size = sql.len() as u64;
            let mut dialog = Self::new(session, title, String::new());
            dialog.large = Some(LargeScript {
                preview,
                size,
                source: Some(ScriptSource::Text(Arc::from(sql))),
            });
            return dialog;
        }
        Self {
            title: title.into(),
            message: None,
            session,
            sql,
            input: None,
            read_only_ok: false,
            destructive: false,
            continue_on_error: false,
            acknowledged: false,
            running: None,
            outcome: None,
            after: Vec::new(),
            after_partial: Vec::new(),
            succeeded: None,
            hold: None,
            report: None,
            prepared: None,
            atomic: false,
            ran_atomic: false,
            rollback_on_error: false,
            own_transaction: false,
            large: None,
            mask: None,
            progress: None,
            operation: None,
            gate: None,
        }
    }

    /// A script file of `size` bytes, run from the file a window at a time; `preview` is its
    /// start, shown read-only. Smaller files are better given as text, which can be edited.
    pub fn file(
        session: Arc<Session>,
        title: impl Into<String>,
        path: std::path::PathBuf,
        size: u64,
        preview: String,
    ) -> Self {
        Self::streamed(session, title, ScriptSource::File(path), size, preview)
    }

    /// A large script of `size` bytes read from `source` as it runs; `preview` is its start,
    /// shown read-only.
    pub fn streamed(
        session: Arc<Session>,
        title: impl Into<String>,
        source: ScriptSource,
        size: u64,
        preview: String,
    ) -> Self {
        let mut dialog = Self::new(session, title, String::new());
        dialog.large = Some(LargeScript {
            preview,
            size,
            source: Some(source),
        });
        dialog
    }

    /// Statements holding a secret: `masked` is the text shown (with the secret masked),
    /// `statements` the real ones that run and `masked_statements` the same statements masked,
    /// which stand for them in the run log. The text cannot be edited, copied or opened in an
    /// editor.
    pub fn secret_statements(
        self,
        masked: String,
        statements: Vec<String>,
        masked_statements: Vec<String>,
        secret: &str,
    ) -> Self {
        let mask = SecretMask::new(&statements, masked_statements, secret);
        let mut dialog = self.statements(masked, statements);
        dialog.mask = Some(mask);
        dialog
    }

    fn sensitive(&self) -> bool {
        self.mask.is_some()
    }

    /// Runs the prepared statements in one transaction, rolled back whole when one fails.
    pub fn atomic(mut self, value: bool) -> Self {
        self.atomic = value;
        self
    }

    /// The script brackets itself in a transaction that must apply whole: the first error
    /// rolls it back (see [`gogosql_abstractions::ExecutionOptions::rollback_on_error`]).
    pub fn rollback_on_error(mut self, value: bool) -> Self {
        self.rollback_on_error = value;
        self
    }

    /// The statements bracket themselves in a transaction of their own, which would end the
    /// user's open one too: the run is refused while one is open.
    pub fn own_transaction(mut self, value: bool) -> Self {
        self.own_transaction = value;
        self
    }

    /// Runs `statements` one by one, unsplit, while the shown text (`shown`) is left as it is;
    /// an edited text is split by the dialect as usual.
    pub fn statements(mut self, shown: String, statements: Vec<String>) -> Self {
        if shown.len() > LARGE_SCRIPT_BYTES {
            self.large = Some(LargeScript {
                preview: preview_of(&shown, PREVIEW_BYTES).to_string(),
                size: shown.len() as u64,
                source: None,
            });
        }
        self.sql = shown.clone();
        self.prepared = Some((shown, statements));
        self
    }

    /// Tells `signal` how the dialog ended (a caller that reads what the run left behind, such
    /// as compiler errors, does it only after a run, and is told when there was none).
    pub fn report_to(mut self, signal: RunSignal) -> Self {
        self.report = Some(signal);
        self
    }

    /// Raised once the statements ran without an error (the designer reloads its table then).
    pub fn signal(mut self, flag: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.succeeded = Some(flag);
        self
    }

    pub fn message(mut self, text: impl Into<String>) -> Self {
        self.message = Some(text.into());
        self
    }

    /// A text field whose value rebuilds the SQL as it is typed.
    pub fn input(
        mut self,
        label: impl Into<String>,
        initial: impl Into<String>,
        build: SqlBuilder,
    ) -> Self {
        let initial = initial.into();
        if let Some(sql) = build(&initial) {
            self.sql = sql;
        }
        self.input = Some((label.into(), initial, build));
        self
    }

    /// What the run does, for the safety rules, when its statements do not say it (a bulk
    /// load of generated INSERTs is an import; a large script cannot be read in advance).
    pub fn operation(mut self, operation: Operation) -> Self {
        self.operation = Some(operation);
        self
    }

    /// What the run does: as the caller said, nothing for a read-only check, otherwise read
    /// from the statements (a script too large to read counts as changing structure and data).
    fn operation_now(&self) -> Operation {
        if let Some(op) = self.operation {
            return op;
        }
        if self.read_only_ok {
            return Operation::default();
        }
        if self.large.is_some() {
            return Operation {
                structure: true,
                data: true,
                ..Operation::default()
            };
        }
        let dialect = self.session.dialect();
        match &self.prepared {
            Some((shown, statements)) if *shown == self.sql => {
                Operation::of_kinds(prepared(&self.session, statements).iter().map(|s| s.kind))
            }
            _ => Operation::of_kinds(dialect.split(&self.sql).iter().map(|s| s.kind)),
        }
    }

    /// The safety rules' verdict on the text as it is, computed once per change of the text.
    fn gate(&mut self, state: &AppState) -> Gate {
        if let Some(gate) = self.gate {
            return gate;
        }
        let gate = safety::gate(state, self.session.descriptor(), self.operation_now());
        self.gate = Some(gate);
        gate
    }

    pub fn read_only_ok(mut self) -> Self {
        self.read_only_ok = true;
        self
    }

    /// Drops or empties something: the run button turns red.
    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    pub fn continue_on_error(mut self, value: bool) -> Self {
        self.continue_on_error = value;
        self
    }

    /// Sent after a successful run (besides refreshing the explorer).
    /// Keeps `hold` alive until the run ends, or the dialog closes without running.
    pub fn holding(mut self, hold: Box<dyn std::any::Any + Send>) -> Self {
        self.hold = Some(hold);
        self
    }

    pub fn then(mut self, commands: Vec<AppCommand>) -> Self {
        self.after = commands;
        self
    }

    /// Sent when the run failed after some statements were applied and kept (see
    /// [`RunOutcome::partly_applied`]).
    pub fn on_partial(mut self, commands: Vec<AppCommand>) -> Self {
        self.after_partial = commands;
        self
    }

    pub fn boxed(self) -> AppCommand {
        AppCommand::ShowOverlay(Box::new(self))
    }

    fn blocked_reason(&self, gate: &Gate) -> Option<String> {
        if self.session.descriptor().is_read_only && !self.read_only_ok {
            return Some(t("Admin_ReadOnlyBlocked").to_string());
        }
        if let Some(reason) = gate.refusal_text(self.session.descriptor()) {
            return Some(reason);
        }
        if self.large.is_none() && self.sql.trim().is_empty() {
            return Some(t("Admin_NothingToRun").to_string());
        }
        None
    }

    /// The text shown, and the statements run as prepared (for tests).
    #[cfg(test)]
    pub(crate) fn shown_and_prepared(&self) -> (&str, Option<&[String]>, bool) {
        (
            &self.sql,
            self.prepared.as_ref().map(|(_, s)| s.as_slice()),
            self.sensitive(),
        )
    }

    /// The run log `results` would leave, logged as a run of this dialog logs them (for
    /// tests).
    #[cfg(test)]
    pub(crate) fn log_of(&self, results: &[StatementResult], failure: Option<&str>) -> String {
        let mut out = RunOutcome::masked(self.mask.clone().unwrap_or_default());
        for r in results {
            out.record(r);
        }
        if let Some(text) = failure {
            out.fail(text);
        }
        out.log.text()
    }

    /// Why the text cannot be copied or opened in an editor, if it cannot.
    fn export_blocked(&self) -> Option<String> {
        if self.sensitive() {
            Some(t("Admin_SecretHidden").to_string())
        } else if self.large.as_ref().is_some_and(|l| l.source.is_some()) {
            Some(t("Admin_ScriptTooLarge").to_string())
        } else {
            None
        }
    }

    /// Streams a large script: each window's statements run as they are read.
    fn start_stream(&mut self, state: &AppState, source: ScriptSource) {
        let session = self.session.clone();
        let stop_on_error = !self.continue_on_error;
        let mask = self.mask.clone().unwrap_or_default();
        self.ran_atomic = false;
        let progress = Arc::new(StreamProgress::default());
        self.progress = Some(progress.clone());
        let descriptor = BackgroundTaskDescriptor::new("Admin_Running")
            .category(BackgroundTaskCategory::Ddl)
            .owner(session.id().to_string());
        self.outcome = None;
        self.running = Some(state.spawn(descriptor, move |context, cancel| {
            let mut out = RunOutcome::masked(mask);
            out.batches = session.dialect().splitter_options().whole_batches;
            let result = super::script_stream::run(
                &session,
                &source,
                stop_on_error,
                context,
                cancel,
                &progress,
                &mut |r| out.record(&r),
            );
            if let Err(e) = result {
                out.fail(&crate::results::file_io::error_text(&e));
            }
            Ok(out)
        }));
    }

    /// Whether a run started now goes as one transaction: only the statements as prepared do,
    /// an edited text is an ordinary script.
    fn runs_atomic(&self) -> bool {
        self.atomic && matches!(&self.prepared, Some((shown, _)) if *shown == self.sql)
    }

    /// Whether a failure of the last run left nothing applied: it ran as one transaction, or
    /// the script's own transaction is rolled back on the first error.
    fn rolled_back(&self) -> bool {
        self.rollback_on_error || self.ran_atomic
    }

    fn start(&mut self, state: &AppState) {
        if let Some(source) = self.large.as_ref().and_then(|l| l.source.clone()) {
            self.start_stream(state, source);
            return;
        }
        self.progress = None;
        let session = self.session.clone();
        let dialect = session.dialect();
        let mut repeats = Vec::new();
        let statements = match &self.prepared {
            Some((shown, statements)) if *shown == self.sql => prepared(&session, statements),
            _ => {
                let script = dialect.split_script(&self.sql);
                repeats = script.repeats;
                script.statements
            }
        };
        let batches = dialect.statements_within(&statements).len() > statements.len();
        let mask = self.mask.clone().unwrap_or_default();
        let stop_on_error = !self.continue_on_error || self.rollback_on_error;
        let rollback_on_error = self.rollback_on_error;
        let own_transaction = self.own_transaction;
        let atomic = self.runs_atomic();
        self.ran_atomic = atomic;
        let descriptor = BackgroundTaskDescriptor::new("Admin_Running")
            .category(BackgroundTaskCategory::Ddl)
            .owner(session.id().to_string());
        self.outcome = None;
        self.running = Some(state.spawn(descriptor, move |context, cancel| {
            let request = ExecutionRequest {
                repeats,
                statements,
                options: ExecutionOptions {
                    max_rows: 500,
                    command_timeout_seconds: 0,
                    stop_on_error,
                    rollback_on_error,
                    own_transaction,
                    ..Default::default()
                },
            };
            let mut out = RunOutcome::masked(mask);
            out.batches = batches;
            if atomic {
                run_atomic(&session, &request.statements, cancel, &mut out);
                return Ok(out);
            }
            let result = session.execute(&request, context, cancel, &mut |r| out.record(&r));
            if let Err(e) = result {
                out.fail(&crate::results::file_io::error_text(&e));
            }
            Ok(out)
        }));
    }
}

/// Runs `statements` in one transaction through the session's gate: a failure rolls every one
/// of them back, and the log says so.
fn run_atomic(
    session: &Session,
    statements: &[StatementInfo],
    cancel: &gogosql_abstractions::CancellationToken,
    out: &mut RunOutcome,
) {
    let terminator = session.dialect().statement_terminator().to_string();
    let mut ran = Vec::with_capacity(statements.len());
    let options = gogosql_data::CommandOptions {
        in_transaction: true,
        ..Default::default()
    };
    let mask = out.mask.clone();
    let result = session.run_in_transaction(cancel, |conn| {
        for statement in statements {
            let text = statement.text.trim_end();
            // A statement sent through the driver is already one statement.
            let text = match text.strip_suffix(terminator.as_str()) {
                Some(rest) if !terminator.is_empty() => rest,
                _ => text,
            };
            conn.execute_with(text, &[], &options, cancel)?;
            ran.push(first_line(mask.shown(statement.index, &statement.text)));
        }
        Ok(())
    });
    match result {
        Ok(()) => {
            out.succeeded = ran.len();
            for text in ran {
                out.log.push(true, &text);
            }
        }
        Err(error) => out.fail(&format!("{error} — {}", t("Admin_RolledBack"))),
    }
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() > 90 {
        format!("{}…", line.chars().take(90).collect::<String>())
    } else {
        line.to_string()
    }
}

/// A one-line account of a statement's outcome; result sets are written out as text so the
/// output of CHECK TABLE, integrity checks and the like is readable in the log.
fn describe(r: &StatementResult, mask: &SecretMask) -> (bool, String) {
    let line = |s: &StatementInfo| first_line(mask.shown(s.index, &s.text));
    match r {
        StatementResult::ResultSet(set) => {
            let mut text = format!("✓ {}", line(&set.statement));
            let header: Vec<&str> = set.columns.iter().map(|c| c.name.as_str()).collect();
            text.push_str(&format!("\n    {}", header.join(" | ")));
            for row in set.rows.rows.iter().take(200) {
                let cells: Vec<String> = row
                    .iter()
                    .map(|v| v.to_invariant_string().unwrap_or_else(|| "NULL".into()))
                    .collect();
                text.push_str(&format!("\n    {}", cells.join(" | ")));
            }
            (true, text)
        }
        StatementResult::AffectedRows {
            statement,
            affected_rows,
            ..
        } => (
            true,
            format!(
                "✓ {} — {}",
                line(statement),
                tf("Admin_RowsAffected", &[affected_rows])
            ),
        ),
        StatementResult::SchemaChange { statement, .. } => (true, format!("✓ {}", line(statement))),
        StatementResult::Messages {
            statement,
            messages,
            ..
        } => (
            true,
            format!("✓ {}\n    {}", line(statement), messages.join("\n    ")),
        ),
        StatementResult::Error {
            statement, error, ..
        } => (
            false,
            format!(
                "× {} ({})\n    {}",
                line(statement),
                tf("Admin_AtLine", &[&statement.start_line]),
                crate::results::cards::error_text(error)
            ),
        ),
        #[allow(unreachable_patterns)]
        _ => (true, String::new()),
    }
}

impl Overlay for ApplySql {
    fn width(&self) -> f32 {
        720.0
    }

    fn cancel(&mut self, _state: &mut AppState) -> bool {
        if let Some(p) = &self.running {
            p.cancel();
        }
        true
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        if let Some(done) = take_finished(&mut self.running) {
            self.hold = None;
            if let Some(signal) = &self.report {
                let ok = done.as_ref().is_ok_and(|o| o.failed == 0);
                signal.set(if ok {
                    RunState::Succeeded
                } else {
                    RunState::Failed
                });
            }
            match done {
                Ok(outcome) => {
                    let partly = outcome.partly_applied(self.rolled_back());
                    if outcome.failed == 0 || self.continue_on_error || partly {
                        state.send(AppCommand::InvalidateExplorer {
                            session_id: self.session.id(),
                        });
                    }
                    if outcome.failed == 0 {
                        if let Some(flag) = &self.succeeded {
                            flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                        for c in self.after.drain(..) {
                            state.send(c);
                        }
                    } else if partly {
                        for c in self.after_partial.drain(..) {
                            state.send(c);
                        }
                    }
                    self.outcome = Some(outcome);
                }
                Err(e) => {
                    // The error text can quote the statement: it is scrubbed like the log.
                    let mut outcome = RunOutcome::masked(self.mask.clone().unwrap_or_default());
                    outcome.fail(&crate::results::file_io::error_text(&e));
                    // A cancelled or failed run may have changed objects already.
                    state.send(AppCommand::InvalidateExplorer {
                        session_id: self.session.id(),
                    });
                    if !self.rolled_back() {
                        for c in self.after_partial.drain(..) {
                            state.send(c);
                        }
                    }
                    self.outcome = Some(outcome);
                }
            }
        }
        let busy = self.running.is_some();

        ui.horizontal(|ui| {
            ui.label(RichText::new(&self.title).font(crate::theme::font::title()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let d = self.session.descriptor();
                ui.label(
                    RichText::new(crate::workspace::connection_name(d))
                        .size(12.0)
                        .color(p.ink_muted),
                );
                if d.environment == ConnectionEnvironment::Production {
                    widgets::soft_badge(ui, t("Environment_Production"), p.danger);
                }
            });
        });
        if let Some(m) = &self.message {
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(m).color(p.ink_muted)).wrap());
        }
        ui.add_space(8.0);
        if let Some((label, value, build)) = &mut self.input {
            ui.horizontal(|ui| {
                ui.label(label.as_str());
                let r = crate::widgets::name_field(
                    ui.add_enabled(
                        !busy,
                        egui::TextEdit::singleline(value).desired_width(320.0),
                    ),
                    label.as_str(),
                );
                if r.changed() {
                    self.sql = build(value).unwrap_or_default();
                    self.gate = None;
                }
            });
            ui.add_space(6.0);
        }
        if let Some(large) = &self.large {
            ui.label(
                RichText::new(tf(
                    "Admin_LargeScript",
                    &[
                        &format!("{:.1}", large.size as f64 / (1024.0 * 1024.0)),
                        &(large.preview.len() / 1024),
                    ],
                ))
                .size(12.0)
                .color(p.ink_muted),
            );
            ui.add_space(4.0);
        }
        egui::Frame::new()
            .fill(p.surface_raised)
            .stroke(egui::Stroke::new(1.0, p.border))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                egui::ScrollArea::both()
                    .id_salt("apply_sql_text")
                    .max_height(260.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        // A large script shows only its start, a secret its masked text: both
                        // read-only.
                        let read_only = match &self.large {
                            Some(large) => Some(large.preview.as_str()),
                            None => self.sensitive().then_some(self.sql.as_str()),
                        };
                        let name = t("A11y_SqlText");
                        match read_only {
                            Some(mut shown) => crate::widgets::name_field(
                                ui.add(
                                    egui::TextEdit::multiline(&mut shown)
                                        .code_editor()
                                        .desired_width(f32::INFINITY)
                                        .desired_rows(6)
                                        .frame(egui::Frame::NONE),
                                ),
                                name,
                            ),
                            None => {
                                let edit = crate::widgets::name_field(
                                    ui.add_enabled(
                                        !busy,
                                        egui::TextEdit::multiline(&mut self.sql)
                                            .code_editor()
                                            .desired_width(f32::INFINITY)
                                            .desired_rows(6)
                                            .frame(egui::Frame::NONE),
                                    ),
                                    name,
                                );
                                // An edited text is judged again by the safety rules.
                                if edit.changed() {
                                    self.gate = None;
                                }
                                edit
                            }
                        };
                    });
            });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_enabled(
                !busy,
                egui::Checkbox::new(&mut self.continue_on_error, t("Admin_ContinueOnError")),
            );
        });
        let gate = self.gate(state);
        // The rules ask before writes (Production by default).
        let needs_ack = gate.confirm;
        if needs_ack {
            ui.add_enabled(
                !busy,
                egui::Checkbox::new(
                    &mut self.acknowledged,
                    safety::acknowledgement(self.session.descriptor()),
                ),
            );
        }

        if let Some(outcome) = &self.outcome {
            ui.add_space(8.0);
            let summary = tf("Admin_RunSummary", &[&outcome.succeeded, &outcome.failed]);
            ui.label(
                RichText::new(summary)
                    .color(if outcome.failed == 0 {
                        p.success
                    } else {
                        p.danger
                    })
                    .family(theme::semibold_family()),
            );
            outcome.log.show(ui, "apply_sql_log", 200.0);
        } else if busy {
            ui.add_space(8.0);
            match &self.progress {
                Some(progress) => {
                    let fraction = progress.fraction();
                    ui.add(
                        egui::ProgressBar::new(fraction).text(tf(
                            "Admin_StreamProgress",
                            &[
                                &progress
                                    .statements
                                    .load(std::sync::atomic::Ordering::Relaxed),
                                &((fraction * 100.0).round() as u32),
                            ],
                        )),
                    );
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(200));
                }
                None => {
                    widgets::indeterminate_bar(ui, ui.available_width(), 4.0);
                }
            }
        }

        ui.add_space(12.0);
        let blocked = self.blocked_reason(&gate);
        let export_blocked = self.export_blocked();
        ui.horizontal(|ui| {
            let copy = ui
                .add_enabled_ui(export_blocked.is_none(), |ui| {
                    widgets::button(ui, Some(icons::COPY), t("Menu_Edit_Copy"))
                })
                .inner;
            let copy = match &export_blocked {
                Some(reason) => copy.on_disabled_hover_text(reason),
                None => copy,
            };
            if copy.clicked() {
                ui.ctx().copy_text(self.sql.clone());
            }
            // Closing the dialog would cancel a run half-way: the editor opens only when idle.
            let open_blocked = export_blocked
                .clone()
                .or_else(|| busy.then(|| t("Admin_WaitForRun").to_string()));
            let open = ui
                .add_enabled_ui(open_blocked.is_none(), |ui| {
                    widgets::button(ui, Some(icons::NEW_QUERY), t("Query_OpenInEditor"))
                })
                .inner;
            let open = match &open_blocked {
                Some(reason) => open.on_disabled_hover_text(reason),
                None => open,
            };
            if open.clicked() {
                state.send(AppCommand::NewQuery(EditorRequest {
                    session: Some(self.session.clone()),
                    sql: Some(self.sql.clone()),
                    title: Some(self.title.clone()),
                    ..Default::default()
                }));
                result = OverlayResult::Close;
            }
            if let Some(reason) = &blocked {
                ui.label(RichText::new(reason).size(12.0).color(p.warning));
            }
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    let done = self.outcome.as_ref().is_some_and(|o| o.failed == 0);
                    if done {
                        if ui
                            .add(AccentButton::new(t("Common_Close")).min_width(90.0))
                            .clicked()
                        {
                            result = OverlayResult::Close;
                        }
                        return;
                    }
                    let enabled = !busy && blocked.is_none() && (!needs_ack || self.acknowledged);
                    let label = if self.destructive {
                        t("Admin_RunDestructive")
                    } else {
                        t("Admin_Run")
                    };
                    let button = AccentButton::new(label)
                        .icon(icons::PLAY)
                        .enabled(enabled)
                        .min_width(110.0);
                    if ui.add(button).clicked() {
                        self.start(state);
                    }
                    if busy {
                        if ui.button(t("Common_Cancel")).clicked()
                            && let Some(p) = &self.running
                        {
                            p.cancel();
                        }
                    } else if ui.button(t("Common_Close")).clicked() {
                        result = OverlayResult::Close;
                    }
                },
            );
        });
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edited_atomic_script_is_not_taken_as_rolled_back() {
        let dir = tempfile::tempdir().unwrap();
        let session = super::super::test_support::sqlite(dir.path(), "a");
        let statements = vec![
            "CREATE TABLE a (x)".to_string(),
            "CREATE TABLE b (x)".to_string(),
        ];
        let shown = statements.join(";\n");
        let mut dialog = ApplySql::new(session, "t", String::new())
            .statements(shown, statements)
            .atomic(true);
        assert!(dialog.runs_atomic());
        dialog.ran_atomic = dialog.runs_atomic();
        assert!(dialog.rolled_back());
        // Edited, the text runs as an ordinary script: a failure keeps what ran before it.
        dialog.sql.push_str(";\nCREATE TABLE c (x)");
        assert!(!dialog.runs_atomic());
        dialog.ran_atomic = dialog.runs_atomic();
        assert!(!dialog.rolled_back());
    }
}
