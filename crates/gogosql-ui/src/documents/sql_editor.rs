//! The SQL editor document: the text,
//! the session it runs against, execution of everything / the selection / the statement under
//! the caret, cancel, explain, format, manual-commit mode with Commit and Rollback, and the
//! results area below.
//!
//! A run streams: each statement's outcome is handed over on the background thread as soon as it
//! exists and shown on the next frame, so a long script fills in tab by tab, and a cancelled run
//! keeps what had already finished.

use super::{Document, DocumentId, DocumentStatus};
use crate::commands::{AppCommand, EditorAction, ExecuteScope};
use crate::editor::{CodeEditor, EditorEnv, Keywords, text_ops};
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::confirmation::Confirmation;
use crate::results::grid::GridEvent;
use crate::results::{PaneEvent, ResultsPane, cards::CardEvent};
use crate::state::AppState;
use crate::stores::HistoryItem;
use crate::tasks::{Pending, take_finished};
use crate::theme::Palette;
use crate::widgets::{self, AccentButton, IconButton};
use egui::{Id, RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ExecutionOptions, ExecutionPlan,
    ExecutionRequest, GgsError, NotificationSeverity, RowChange, RowChangeResult, StatementInfo,
    StatementResult,
};
use gogosql_data::Session;
use gogosql_sql::Dialect;
use gogosql_sql::splitter::ScriptRun;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod source_map;
mod studio;
pub use studio::{apply_with_expressions, list_sql_files, use_statement};

/// Where the tab's caption comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum TitleSource {
    /// "Query {n}".
    Untitled(usize),
    /// "Script: {name}".
    Script(String),
    /// The file's name.
    File(PathBuf),
    /// A caption given by whoever opened the editor.
    Custom(String),
}

struct Execution {
    pending: Pending<()>,
    collector: Arc<Mutex<Vec<StatementResult>>>,
    started: Instant,
    rows: usize,
    session: Arc<Session>,
}

struct Apply {
    tab: u64,
    pending: Pending<RowChangeResult>,
    count: usize,
}

pub struct SqlEditorDocument {
    id: DocumentId,
    title: TitleSource,
    pub editor: CodeEditor,
    saved_text: String,
    pub path: Option<PathBuf>,
    session: Option<Arc<Session>>,
    keywords: Keywords,
    keywords_for: Option<uuid::Uuid>,
    results: ResultsPane,
    execution: Option<Execution>,
    explain: Option<(Pending<ExecutionPlan>, String)>,
    apply: Option<Apply>,
    transaction: Option<Pending<()>>,
    last_run: Option<(usize, Duration)>,
    marked_line: Option<usize>,
    caret: (usize, usize),
    run_on_open: bool,
    studio: studio::Studio,
    /// This editor's own "Maximum rows per result"; `None` follows Preferences.
    row_limit: Option<usize>,
    /// When the text of a file-backed editor last changed without a revision being kept since.
    history_due: Option<Instant>,
    /// The session combo's caption and what it was made for (the session, and the "no
    /// connection" text of the current language): built on a change, not every frame.
    session_caption: Option<(SessionCaptionKey, String)>,
}

type SessionCaptionKey = (Option<(uuid::Uuid, usize)>, usize);

/// How long a file-backed editor waits after the last keystroke before keeping a revision in
/// the local history (the store keeps a bounded number per file and skips identical texts).
pub const LOCAL_HISTORY_IDLE: Duration = Duration::from_secs(20);

/// Whether a revision is due: the text changed and has been left alone for `idle`.
pub fn local_history_due(changed_at: Option<Instant>, now: Instant, idle: Duration) -> bool {
    changed_at.is_some_and(|t| now.saturating_duration_since(t) >= idle)
}

/// The row limits offered by the editor's toolbar besides the preference and a typed value.
pub const ROW_LIMIT_PRESETS: &[usize] = &[100, 1_000, 10_000, 100_000, MAX_GRID_ROWS];

/// The row limit a run uses: the editor's own when set, the preference otherwise.
pub fn effective_row_limit(own: Option<usize>, preference: usize) -> usize {
    own.unwrap_or(preference).clamp(1, MAX_GRID_ROWS)
}

/// The most rows a result grid holds in memory; more are written by Export, which streams.
pub const MAX_GRID_ROWS: usize = 1_000_000;

/// The rows a "Load more" (`limit`) or "Load all" (`0`) reads again, bounded by
/// [`MAX_GRID_ROWS`]; "Load all" also says where to go for the rest.
pub fn load_more_rows(limit: usize, state: &mut AppState) -> usize {
    if limit == 0 {
        state.notify_simple(
            gogosql_abstractions::NotificationSeverity::Information,
            "Grid_LoadAllCapped",
            Some("Grid_LoadAllCappedDetail"),
            &[MAX_GRID_ROWS.to_string()],
        );
        MAX_GRID_ROWS
    } else {
        limit.min(MAX_GRID_ROWS)
    }
}

impl SqlEditorDocument {
    pub fn new(
        id: DocumentId,
        title: TitleSource,
        text: String,
        session: Option<Arc<Session>>,
    ) -> Self {
        let saved = match title {
            // A buffer opened from a file or a generated script starts unchanged; an untitled one
            // with text in it (history, snippets) is work that exists nowhere else.
            TitleSource::File(_) => text.clone(),
            _ => String::new(),
        };
        Self {
            id,
            title,
            editor: CodeEditor::new(Id::unique(("sql_editor", id)), text),
            saved_text: saved,
            path: None,
            session,
            keywords: Keywords::new(std::iter::empty()),
            keywords_for: None,
            results: ResultsPane::new(Id::unique(("results", id))),
            execution: None,
            explain: None,
            apply: None,
            transaction: None,
            last_run: None,
            marked_line: None,
            caret: (1, 1),
            run_on_open: false,
            // The names of a buffer opened with text are checked once it is first drawn.
            studio: studio::Studio::checking_names(),
            row_limit: None,
            history_due: None,
            session_caption: None,
        }
    }

    /// Runs the text as soon as the editor is first drawn (row previews from the explorer).
    pub fn run_on_open(mut self) -> Self {
        self.run_on_open = true;
        self
    }

    /// Restores the text as last saved, so a restored buffer is marked modified exactly when it
    /// was (work sessions).
    pub fn with_saved_text(mut self, saved: String) -> Self {
        self.saved_text = saved;
        self
    }

    /// This editor's own row limit (`None`: the preference).
    pub fn with_row_limit(mut self, limit: Option<usize>) -> Self {
        self.row_limit = limit.map(|l| l.clamp(1, MAX_GRID_ROWS));
        self
    }

    /// This editor's own row limit, if it has one.
    pub fn row_limit(&self) -> Option<usize> {
        self.row_limit
    }

    pub fn with_path(mut self, path: PathBuf) -> Self {
        self.title = TitleSource::File(path.clone());
        self.saved_text = self.editor.text().to_string();
        self.path = Some(path);
        self
    }

    pub fn session_ref(&self) -> Option<&Arc<Session>> {
        self.session.as_ref()
    }

    pub fn set_session(&mut self, session: Option<Arc<Session>>) {
        self.session = session;
        self.catalogue_changed();
    }

    /// Another catalogue (another session, or another database or schema of the same one):
    /// the keywords, hover cards and name warnings of the old one are dropped and the names
    /// are checked again.
    pub(super) fn catalogue_changed(&mut self) {
        self.keywords_for = None;
        self.studio.unknown.clear();
        self.studio.diagnostics_dirty = true;
        self.studio.unknown_due = Some(Instant::now());
        self.studio.forget_session_caches();
    }

    pub fn is_executing(&self) -> bool {
        self.execution.is_some() || self.explain.is_some()
    }

    pub fn text(&self) -> &str {
        self.editor.text()
    }

    /// The suggested file name for Save As.
    pub fn suggested_file_name(&self) -> String {
        match &self.title {
            TitleSource::File(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "query.sql".into()),
            _ => format!("{}.sql", sanitize(&self.title())),
        }
    }

    /// The text was written to `path`.
    /// The file at `path` now holds `text` (written in the background: what the user typed
    /// meanwhile stays unsaved).
    pub fn mark_saved(&mut self, path: PathBuf, text: String) {
        self.saved_text = text;
        self.title = TitleSource::File(path.clone());
        self.path = Some(path);
    }

    pub fn apply_action(&mut self, action: EditorAction) {
        self.editor.apply(action);
    }

    /// The results pane (plugins read the grid in front).
    pub fn results(&self) -> &ResultsPane {
        &self.results
    }

    pub fn insert_snippet(&mut self, body: &str) {
        self.editor.insert(body);
    }

    /// The dialect of the session, or of the first installed engine when there is none (so an
    /// unconnected editor still formats and colours sensibly).
    fn dialect(&self, state: &AppState) -> Option<Arc<dyn Dialect>> {
        match &self.session {
            Some(s) => Some(s.dialect()),
            None => state.registry.providers().first().map(|p| p.dialect()),
        }
    }

    pub fn format(&mut self, state: &AppState) {
        let Some(dialect) = self.dialect(state) else {
            return;
        };
        crate::workbench::prefs::ensure(state);
        let options = crate::workbench::prefs::read(|p| p.format_options());
        match self.editor.selected_text() {
            Some(selected) => {
                let formatted =
                    gogosql_sql::formatter::format_with(&selected, dialect.as_ref(), &options);
                self.editor.insert(&formatted);
            }
            None => {
                let formatted = gogosql_sql::formatter::format_with(
                    self.editor.text(),
                    dialect.as_ref(),
                    &options,
                );
                self.editor.replace_text_keep_caret(formatted);
            }
        }
    }

    /// The statements a scope covers, with offsets into the whole buffer.
    fn statements_for(&self, scope: ExecuteScope, dialect: &dyn Dialect) -> Vec<StatementInfo> {
        let text = self.editor.text();
        let (s, e) = self.editor.selection();
        let has_selection = s != e;
        match scope {
            ExecuteScope::Selection if !has_selection => Vec::new(),
            ExecuteScope::Selection | ExecuteScope::Default if has_selection => {
                let start = text_ops::byte_of_char(text, s);
                let end = text_ops::byte_of_char(text, e);
                let base_line = text_ops::line_col(text, s).0;
                dialect
                    .split(&text[start..end])
                    .into_iter()
                    .map(|mut st| {
                        // Offsets back into the whole buffer, so an error card finds its statement.
                        st.start_offset += start;
                        st.start_line += base_line - 1;
                        st
                    })
                    .collect()
            }
            ExecuteScope::CurrentStatement => {
                let all = dialect.split(text);
                text_ops::statement_at(&all, self.editor.caret_byte())
                    .cloned()
                    .into_iter()
                    .collect()
            }
            _ => dialect.split(text),
        }
    }

    /// The text a scope covers and where it starts in the buffer (byte, line above).
    fn text_for(&self, scope: ExecuteScope, dialect: &dyn Dialect) -> Option<(&str, usize, usize)> {
        let text = self.editor.text();
        let (s, e) = self.editor.selection();
        match scope {
            ExecuteScope::Selection if s == e => None,
            ExecuteScope::Selection | ExecuteScope::Default if s != e => {
                let start = text_ops::byte_of_char(text, s);
                let end = text_ops::byte_of_char(text, e);
                Some((&text[start..end], start, text_ops::line_col(text, s).0 - 1))
            }
            ExecuteScope::CurrentStatement => {
                let all = dialect.split(text);
                let st = text_ops::statement_at(&all, self.editor.caret_byte())?;
                let end = st.start_offset + st.length;
                Some((
                    &text[st.start_offset..end],
                    st.start_offset,
                    st.start_line - 1,
                ))
            }
            _ => Some((text, 0, 0)),
        }
    }

    /// What running `scope` sends to the server ([`Dialect::split_script`]), with offsets into
    /// the whole buffer.
    fn script_for(&self, scope: ExecuteScope, dialect: &dyn Dialect) -> ScriptRun {
        let Some((text, start, line)) = self.text_for(scope, dialect) else {
            return ScriptRun::default();
        };
        let mut run = dialect.split_script(text);
        for s in &mut run.statements {
            s.start_offset += start;
            s.start_line += line;
        }
        run
    }

    /// Runs the statements of `scope`. Unapplied grid edits are asked about first unless `force`.
    pub fn execute(&mut self, scope: ExecuteScope, force: bool, state: &mut AppState) {
        self.run(scope, false, force, state);
    }

    /// Runs the statements of `scope`; `new_tab` keeps the tabs already there. The flag travels
    /// with the run itself (values window, SQLCMD expansion, confirmations), so a run that never
    /// starts leaves nothing behind for the next one.
    pub fn run(&mut self, scope: ExecuteScope, new_tab: bool, force: bool, state: &mut AppState) {
        if self.execution.is_some() {
            return;
        }
        let Some(session) = self.session.clone().filter(|s| s.is_open()) else {
            state.notify_simple(
                NotificationSeverity::Warning,
                "Execution_NoConnection",
                None,
                &[],
            );
            return;
        };
        if !force && self.results.has_pending_edits() {
            state.send(AppCommand::ShowConfirmation(Box::new(Confirmation::new(
                t("Grid_DiscardTitle"),
                t("Grid_DiscardMessage"),
                t("Grid_DiscardAndRun"),
                vec![self.forced_run(scope, new_tab)],
            ))));
            return;
        }
        let dialect = session.dialect();
        let script = self.script_for(scope, dialect.as_ref());
        if script.statements.is_empty() {
            state.notify_simple(
                NotificationSeverity::Information,
                "Execution_NoStatements",
                None,
                &[],
            );
            return;
        }
        // SQLCMD expanded and parameters replaced (the values window may be asked first).
        crate::workbench::prefs::ensure(state);
        let Some(studio::PreparedRun {
            statements,
            repeats,
            stop_on_error,
        }) = self.prepare_run(scope, new_tab, script, dialect.as_ref(), force, state)
        else {
            return;
        };
        // The connection's safety rules (confirmations, blocks, UPDATE/DELETE without WHERE).
        if !crate::workspace::safety::approve(
            state,
            &session,
            &statements,
            scope,
            self.forced_run(scope, new_tab),
        ) {
            self.awaiting_confirmation();
            return;
        }
        self.begin_run(new_tab);
        self.results.clear_unpinned(state);
        let several = statements.len() > 1
            || !repeats.is_empty()
            || dialect.statements_within(&statements).len() > 1;
        self.results.begin_run(several);
        self.marked_line = None;
        let request = ExecutionRequest {
            statements,
            options: ExecutionOptions {
                max_rows: effective_row_limit(self.row_limit, state.settings.result_row_limit),
                command_timeout_seconds: crate::workspace::safety::timeout_seconds(state),
                stop_on_error,
                commit_every: crate::workbench::prefs::read(|p| p.commit_every),
                keep_cursor: true,
                rollback_on_error: false,
                own_transaction: false,
            },
            repeats,
        };
        let collector: Arc<Mutex<Vec<StatementResult>>> = Arc::default();
        let sink = collector.clone();
        let worker_session = session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Execution_Task")
            .category(BackgroundTaskCategory::Query)
            .owner(session.id().to_string())
            .args(&[&crate::workspace::connection_name(session.descriptor())]);
        let pending = state.spawn(descriptor, move |ctx, cancel| {
            worker_session.execute(&request, ctx, cancel, &mut |result| {
                sink.lock().push(result)
            })
        });
        self.execution = Some(Execution {
            pending,
            collector,
            started: Instant::now(),
            rows: 0,
            session,
        });
    }

    /// The command that runs `scope` again in this editor, forced (see
    /// [`AppCommand::ExecuteForced`]).
    pub fn forced_run(&self, scope: ExecuteScope, new_tab: bool) -> AppCommand {
        AppCommand::ExecuteForced {
            document: self.id,
            scope,
            new_tab,
        }
    }

    pub fn cancel(&mut self) {
        if let Some(execution) = &self.execution {
            execution.pending.cancel();
        }
        if let Some((pending, _)) = &self.explain {
            pending.cancel();
        }
    }

    /// Explains the selection, or the statement under the caret.
    pub fn explain(&mut self, state: &mut AppState) {
        if self.explain.is_some() {
            return;
        }
        let Some(session) = self.session.clone().filter(|s| s.is_open()) else {
            state.notify_simple(
                NotificationSeverity::Warning,
                "Execution_NoConnection",
                None,
                &[],
            );
            return;
        };
        if !session.can_explain() {
            state.notify_simple(
                NotificationSeverity::Information,
                "Plan_Unsupported",
                None,
                &[],
            );
            return;
        }
        let dialect = session.dialect();
        let scope = if self.editor.selected_text().is_some() {
            ExecuteScope::Selection
        } else {
            ExecuteScope::CurrentStatement
        };
        let statements = self.statements_for(scope, dialect.as_ref());
        // Only a single statement can be explained: a plan for a script
        // would be several plans the engine never runs together.
        let Some(statement) = statements.into_iter().next() else {
            state.notify_simple(
                NotificationSeverity::Information,
                "Execution_NoStatements",
                None,
                &[],
            );
            return;
        };
        let options = self.studio.explain_options.take().unwrap_or_default();
        // EXPLAIN ANALYZE runs the statement for real: it meets the same safety rules
        // (blocks, confirmations) as running it, and a confirmation explains it again.
        if options.analyze
            && !crate::workspace::safety::approve(
                state,
                &session,
                std::slice::from_ref(&statement),
                scope,
                crate::workbench::op(crate::workbench::EditorOp::ExplainWith(options)),
            )
        {
            return;
        }
        let sql = statement.text.clone();
        let worker = session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Plan_Task")
            .category(BackgroundTaskCategory::Query)
            .owner(session.id().to_string())
            .args(&[&crate::workspace::connection_name(session.descriptor())]);
        let timeout = crate::workspace::safety::timeout_seconds(state);
        let pending = state.spawn(descriptor, move |_, cancel| {
            worker.explain_with(&sql, options, cancel, timeout)
        });
        self.explain = Some((pending, statement.text));
    }

    fn set_auto_commit(&mut self, auto: bool, state: &mut AppState) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if self.transaction.is_some() {
            return;
        }
        let descriptor = BackgroundTaskDescriptor::new(if auto {
            "Transaction_AutoCommitOn"
        } else {
            "Transaction_AutoCommitOff"
        })
        .category(BackgroundTaskCategory::Query)
        .owner(session.id().to_string());
        self.transaction = Some(state.spawn(descriptor, move |_, _| session.set_auto_commit(auto)));
    }

    fn end_transaction(&mut self, commit: bool, state: &mut AppState) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if self.transaction.is_some() {
            return;
        }
        let descriptor = BackgroundTaskDescriptor::new(if commit {
            "Transaction_Committing"
        } else {
            "Transaction_RollingBack"
        })
        .category(BackgroundTaskCategory::Query)
        .owner(session.id().to_string())
        .args(&[&crate::workspace::connection_name(session.descriptor())]);
        self.transaction = Some(state.spawn(descriptor, move |_, cancel| {
            session.end_transaction_cancellable(commit, cancel)
        }));
    }

    /// Takes in what the background work produced since the last frame.
    fn poll(&mut self, state: &mut AppState) {
        if let Some(execution) = &mut self.execution {
            let mut arrived_here: Vec<StatementResult> = Vec::new();
            let arrived: Vec<StatementResult> = std::mem::take(&mut *execution.collector.lock());
            let mut schema_changed = false;
            for result in arrived {
                record(state, &execution.session, &result);
                schema_changed |= changes_schema(&execution.session, &result);
                match &result {
                    StatementResult::ResultSet(r) => execution.rows += r.rows.rows.len(),
                    StatementResult::AffectedRows { affected_rows, .. } => {
                        execution.rows += (*affected_rows).max(0) as usize
                    }
                    StatementResult::Error { statement, .. } => {
                        self.marked_line = Some(statement.start_line);
                    }
                    StatementResult::SchemaChange { .. } | StatementResult::Messages { .. } => {}
                }
                arrived_here.push(result);
            }
            let source = execution.session.id();
            let mut finished = None;
            if let Some(outcome) = execution.pending.poll() {
                // Results handed over just before the end are still in the collector.
                let rest: Vec<StatementResult> = std::mem::take(&mut *execution.collector.lock());
                for result in rest {
                    record(state, &execution.session, &result);
                    schema_changed |= changes_schema(&execution.session, &result);
                    if let StatementResult::Error { statement, .. } = &result {
                        self.marked_line = Some(statement.start_line);
                    }
                    arrived_here.push(result);
                }
                self.last_run = Some((execution.rows, execution.started.elapsed()));
                finished = Some(execution.started.elapsed());
                match outcome {
                    Ok(()) => {}
                    Err(GgsError::Cancelled) => {
                        state.add_message(t("Editor_Stop"), t("Execution_Cancelled"), false)
                    }
                    // The task service has already reported the failure.
                    Err(error) => state.add_message(self.title(), error.to_string(), true),
                }
                self.execution = None;
            }
            if schema_changed {
                // The catalogue changed under the explorer; it reloads what it shows.
                state.send(AppCommand::InvalidateExplorer { session_id: source });
            }
            for result in arrived_here {
                self.push_result(source, result, state);
            }
            if let Some(elapsed) = finished {
                self.end_run(elapsed);
            }
        }
        self.poll_studio(state);
        if let Some((pending, statement)) = &self.explain
            && let Some(outcome) = pending.poll()
        {
            if let Ok(plan) = outcome {
                self.results.push_plan(plan, statement.clone());
            }
            self.explain = None;
        }
        if let Some(apply) = &self.apply
            && let Some(outcome) = apply.pending.poll()
        {
            let (tab, count) = (apply.tab, apply.count);
            self.apply = None;
            // The outcome is reported even when its grid is gone (the tab was cleared by a run
            // the user confirmed meanwhile); only the grid's own state needs the grid.
            let title = self.title();
            let grid = self.results.grid_mut(tab);
            let applied = outcome.is_ok();
            if let Some(grid) = grid {
                grid.end_apply(applied.then_some(count));
            }
            match outcome {
                Ok(result) => {
                    for statement in result.statements {
                        state.add_message(title.clone(), statement, false);
                    }
                }
                Err(error) if !error.is_cancelled() => {
                    state.report(&error, "Grid_ApplyFailed");
                }
                Err(_) => {}
            }
        }
        let _ = take_finished(&mut self.transaction);
    }

    fn handle_pane_events(&mut self, events: Vec<PaneEvent>, state: &mut AppState) {
        for event in events {
            match event {
                PaneEvent::Card(CardEvent::GoTo { start, end }) => {
                    self.editor.select_bytes(start, end)
                }
                PaneEvent::Grid { tab, event } => self.handle_grid_event(tab, event, state),
                PaneEvent::Stack(stack) => {
                    self.workbench_op(crate::workbench::EditorOp::StackResults(stack), state)
                }
                PaneEvent::SaveChart {
                    statement_offset,
                    statement,
                    directive,
                } => self.save_chart(statement_offset, &statement, &directive),
                PaneEvent::OpenSql(sql) => {
                    state.send(AppCommand::NewQuery(crate::commands::EditorRequest {
                        session: self.session.clone(),
                        sql: Some(sql),
                        title: None,
                        run: false,
                        path: None,
                    }))
                }
            }
        }
    }

    fn handle_grid_event(&mut self, tab: u64, event: GridEvent, state: &mut AppState) {
        // The grid acts on the connection that produced it, never on whatever the combo now shows.
        let source = self.results.source_of(tab);
        let Some(session) = source
            .and_then(|id| state.find_session(id))
            .filter(|s| s.is_open())
        else {
            state.notify_simple(NotificationSeverity::Warning, "Grid_SessionGone", None, &[]);
            return;
        };
        match event {
            GridEvent::Preview(changes) => {
                if let Some(grid) = self.results.grid_mut(tab) {
                    show_preview(state, &session, &grid.result, &changes);
                }
            }
            GridEvent::Apply(changes) => {
                if self.apply.is_some() {
                    return;
                }
                if let Some(grid) = self.results.grid_mut(tab) {
                    grid.begin_apply();
                    let result = grid.result.clone();
                    let count = changes.len();
                    self.apply = Some(Apply {
                        tab,
                        pending: spawn_apply(state, session, result, changes),
                        count,
                    });
                }
            }
            GridEvent::Export => {
                if let Some(grid) = self.results.grid_mut(tab) {
                    // The export reads the first result of the query it runs.
                    let set = &grid.result;
                    if set.result_set_index > 0 || !runs_again(&session, &set.statement) {
                        state.notify_simple(
                            NotificationSeverity::Warning,
                            "Grid_BatchNotRerun",
                            None,
                            &[],
                        );
                        return;
                    }
                    let source = gogosql_abstractions::ExportSource::Query {
                        sql: grid.result.statement.text.clone(),
                        display_name: self.title(),
                    };
                    state.send(AppCommand::ExportWizard {
                        session: Some(session),
                        sources: vec![source],
                    });
                }
            }
            GridEvent::LoadMore(limit) => self.load_more(tab, limit, session, state),
            GridEvent::SaveChart(directive) => {
                let (offset, statement) = self
                    .results
                    .grid_mut(tab)
                    .map(|g| {
                        (
                            g.result.statement.start_offset,
                            g.result.statement.text.clone(),
                        )
                    })
                    .unwrap_or_default();
                self.save_chart(offset, &statement, &directive);
            }
            GridEvent::OpenSql(sql) => {
                state.send(AppCommand::NewQuery(crate::commands::EditorRequest {
                    session: Some(session),
                    sql: Some(sql),
                    title: None,
                    run: false,
                    path: None,
                }))
            }
        }
    }

    /// The editor's own "Maximum rows per result": the preference, a preset or a typed value.
    fn row_limit_picker(&mut self, ui: &mut Ui, state: &AppState) {
        let preference = state.settings.result_row_limit.max(1);
        let caption = match self.row_limit {
            None => tf("Editor_RowLimitDefault", &[&preference]),
            Some(n) => tf("Editor_RowLimitValue", &[&n]),
        };
        let mut chosen: Option<Option<usize>> = None;
        let name = t("Editor_RowLimit");
        let picker = egui::ComboBox::from_id_salt(("editor_row_limit", self.id))
            .selected_text(caption)
            .width(150.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(
                        self.row_limit.is_none(),
                        tf("Editor_RowLimitDefault", &[&preference]),
                    )
                    .clicked()
                {
                    chosen = Some(None);
                }
                for &n in ROW_LIMIT_PRESETS {
                    if ui
                        .selectable_label(
                            self.row_limit == Some(n),
                            tf("Editor_RowLimitValue", &[&n]),
                        )
                        .clicked()
                    {
                        chosen = Some(Some(n));
                    }
                }
            });
        crate::widgets::name_combo(&picker.response, name);
        picker.response.on_hover_text(t("Editor_RowLimitTip"));
        if let Some(limit) = chosen {
            self.row_limit = limit;
        }
        if let Some(n) = self.row_limit.as_mut() {
            let r = ui.add(egui::DragValue::new(n).range(1..=MAX_GRID_ROWS).speed(10.0));
            let label = name;
            r.widget_info(move || egui::WidgetInfo::labeled(egui::Role::SpinButton, true, label));
        }
    }

    /// Keeps a revision of the file in the local history once the text has been left alone for
    /// [`LOCAL_HISTORY_IDLE`]; the write happens on a background thread.
    fn keep_local_history(&mut self, ctx: &egui::Context, state: &AppState) {
        let Some(changed) = self.history_due else {
            return;
        };
        let Some(path) = self.path.clone() else {
            self.history_due = None;
            return;
        };
        let now = Instant::now();
        if !local_history_due(Some(changed), now, LOCAL_HISTORY_IDLE) {
            ctx.request_repaint_after(LOCAL_HISTORY_IDLE.saturating_sub(now - changed));
            return;
        }
        self.history_due = None;
        let store = state.stores.local_history.clone();
        let text = self.editor.text().to_string();
        std::thread::spawn(move || {
            if let Err(error) = store.add(&path, &text) {
                tracing::warn!(target: "gogosql_ui", "The local history could not be written: {error}");
            }
        });
    }

    /// The session combo's caption, made again only when the session, its name or the language
    /// changed.
    fn session_caption(&mut self) -> String {
        let none = t("Editor_NoConnection");
        let key = (
            self.session
                .as_ref()
                .map(|s| (s.id(), s.descriptor_version())),
            none.as_ptr() as usize,
        );
        if self.session_caption.as_ref().is_none_or(|(k, _)| *k != key) {
            let caption = match &self.session {
                Some(s) => format!(
                    "{}  {}",
                    icons::DATABASE,
                    crate::workspace::connection_name(s.descriptor())
                ),
                None => format!("{}  {none}", icons::DISCONNECT),
            };
            self.session_caption = Some((key, caption));
        }
        self.session_caption
            .as_ref()
            .map(|(_, c)| c.clone())
            .unwrap_or_default()
    }

    /// Execute, with the other ways to run in the menu of its arrow.
    fn execute_button(&mut self, ui: &mut Ui, can_run: bool, state: &mut AppState) {
        use crate::gestures as g;
        let spacing = std::mem::replace(&mut ui.spacing_mut().item_spacing.x, 1.0);
        let button = AccentButton::new(t("Editor_Execute")).run().joined();
        if ui.add(button.enabled(can_run)).clicked() {
            self.execute(ExecuteScope::Default, false, state);
        }
        let selection = self.editor.selected_text().is_some();
        widgets::run_menu(ui, t("Editor_ExecuteMenu"), can_run, |ui| {
            for (key, shortcut, scope, enabled) in [
                (
                    "Menu_Query_ExecuteCurrent",
                    g::EXECUTE_CURRENT,
                    ExecuteScope::CurrentStatement,
                    true,
                ),
                (
                    "Menu_Query_ExecuteScript",
                    g::EXECUTE_SCRIPT,
                    ExecuteScope::Script,
                    true,
                ),
                (
                    "Menu_Query_ExecuteSelection",
                    g::EXECUTE_SELECTION,
                    ExecuteScope::Selection,
                    selection,
                ),
            ] {
                let item =
                    egui::Button::new(t(key)).shortcut_text(g::text(&g::effective(&shortcut)));
                if ui.add_enabled(enabled, item).clicked() {
                    self.execute(scope, false, state);
                    ui.close();
                }
            }
            ui.separator();
            if ui.button(t("Editor_RunInNewTab")).clicked() {
                self.run(ExecuteScope::Default, true, false, state);
                ui.close();
            }
        });
        ui.spacing_mut().item_spacing.x = spacing;
        ui.add_space(spacing);
    }

    fn toolbar(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        let executing = self.execution.is_some();
        widgets::toolbar(ui, |ui| {
            // The session this editor runs against.
            let sessions = state.sessions();
            let current = self.session.as_ref().map(|s| s.id());
            let label = self.session_caption();
            let mut chosen = None;
            let picker = egui::ComboBox::from_id_salt(("editor_session", self.id))
                .selected_text(label)
                .width(190.0)
                .show_ui(ui, |ui| {
                    for s in sessions.iter() {
                        if ui
                            .selectable_label(
                                current == Some(s.id()),
                                crate::workspace::connection_name(s.descriptor()),
                            )
                            .clicked()
                        {
                            chosen = Some(s.clone());
                        }
                        // The databases of the connection the explorer opened (an editor
                        // positioned on one of them runs there).
                        for d in s.database_sessions() {
                            if ui
                                .selectable_label(
                                    current == Some(d.id()),
                                    format!(
                                        "    {}",
                                        crate::workspace::connection_name(d.descriptor())
                                    ),
                                )
                                .clicked()
                            {
                                chosen = Some(d);
                            }
                        }
                    }
                    if sessions.is_empty() {
                        ui.label(RichText::new(t("Connection_None")).color(p.ink_muted));
                    }
                });
            crate::widgets::name_combo(&picker.response, t("Editor_SessionPicker"));
            // Not while a run or an EXPLAIN is pending: its outcome belongs to this session.
            if let Some(s) = chosen
                && !self.is_executing()
            {
                self.set_session(Some(s));
            }
            if let Some(s) = &self.session {
                let env = s.descriptor().environment;
                ui.painter().circle_filled(
                    ui.cursor().min + egui::vec2(4.0, 13.0),
                    4.0,
                    p.environment(env),
                );
                ui.add_space(10.0);
            }
            widgets::toolbar_separator(ui);

            let can_run = self.session.as_ref().is_some_and(|s| s.is_open()) && !executing;
            self.execute_button(ui, can_run, state);
            if ui
                .add(
                    IconButton::new(icons::EXPLAIN, t("Menu_Query_Explain"))
                        .brand()
                        .enabled(can_run && self.explain.is_none()),
                )
                .clicked()
            {
                self.explain(state);
            }
            if ui
                .add(
                    IconButton::new(icons::STOP, t("Editor_Stop"))
                        .danger()
                        .enabled(self.is_executing()),
                )
                .clicked()
            {
                self.cancel();
            }
            widgets::toolbar_separator(ui);
            if ui
                .add(IconButton::new(icons::FORMAT, t("Menu_Query_Format")))
                .clicked()
            {
                self.format(state);
            }
            if ui
                .add(IconButton::new(icons::SCRIPT, t("Menu_Edit_ToggleComment")))
                .clicked()
            {
                self.editor.apply(EditorAction::ToggleComment);
            }
            ui.menu_button(RichText::new(icons::SNIPPET).size(16.0), |ui| {
                for snippet in crate::editor::snippets::SNIPPETS {
                    if ui
                        .button(snippet.label)
                        .on_hover_text(snippet.body)
                        .clicked()
                    {
                        self.editor.insert(snippet.body);
                        ui.close();
                    }
                }
            })
            .response
            .on_hover_text(t("Editor_Snippets"))
            // The button shows a glyph only: its name is said, not the glyph.
            .widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, t("Editor_Snippets"))
            });
            if ui
                .add(IconButton::new(icons::SEARCH, t("Menu_Edit_Find")))
                .clicked()
            {
                self.editor.apply(EditorAction::Find);
            }

            widgets::toolbar_separator(ui);
            widgets::toolbar_room(ui, 160.0);
            self.row_limit_picker(ui, state);

            // Manual-commit mode: the transaction stays open until Commit or Rollback.
            if let Some(session) = self.session.clone().filter(|s| s.is_open()) {
                widgets::toolbar_separator(ui);
                let mut auto = session.auto_commit();
                let busy = self.transaction.is_some() || executing;
                let r = ui.add_enabled(
                    !busy,
                    egui::Checkbox::new(&mut auto, t("Transaction_AutoCommit")),
                );
                if r.on_hover_text(t("Transaction_AutoCommitTip")).changed() {
                    self.set_auto_commit(auto, state);
                }
                if !session.auto_commit() {
                    let pending = session.has_pending_transaction();
                    if ui
                        .add(
                            IconButton::new(icons::COMMIT, t("Transaction_Commit"))
                                .enabled(pending && !busy)
                                .color(p.success),
                        )
                        .clicked()
                    {
                        self.end_transaction(true, state);
                    }
                    if ui
                        .add(
                            IconButton::new(icons::ROLLBACK, t("Transaction_Rollback"))
                                .enabled(pending && !busy)
                                .color(p.danger),
                        )
                        .clicked()
                    {
                        self.end_transaction(false, state);
                    }
                    if pending {
                        widgets::soft_badge(ui, t("StatusBar_PendingTransaction"), p.warning)
                            .on_hover_text(t("StatusBar_PendingTransactionTip"));
                    }
                }
            }

            widgets::toolbar_separator(ui);
            self.studio_toolbar(ui, state);

            if let Some(execution) = &self.execution {
                widgets::toolbar_end(ui, |ui| {
                    ui.label(
                        RichText::new(crate::i18n::format_elapsed(execution.started.elapsed()))
                            .size(12.0)
                            .color(p.ink_muted),
                    );
                    widgets::indeterminate_bar(ui, 80.0, 4.0);
                });
            }
        });
    }
}

/// Whether an outcome says the catalogue may have changed: a schema change, or a batch that
/// failed and may have made one before that.
fn changes_schema(session: &Session, result: &StatementResult) -> bool {
    match result {
        StatementResult::SchemaChange { .. } => true,
        StatementResult::Error { .. } => session.dialect().splitter_options().whole_batches,
        _ => false,
    }
}

/// Whether the statement behind a grid may run again to read more of it. A batch that may
/// change something never does: it would change it twice.
fn runs_again(session: &Session, statement: &StatementInfo) -> bool {
    let dialect = session.dialect();
    let options = dialect.splitter_options();
    gogosql_sql::splitter::batch_parts(statement, options).is_empty()
        || !gogosql_sql::classifier::may_change(
            &statement.text,
            gogosql_sql::mcp_guard::McpEngine::from_provider(dialect.provider_id().as_str()),
            options,
        )
}

/// Records a statement in the query history and its engine messages in the Messages tool.
fn record(state: &mut AppState, session: &Arc<Session>, result: &StatementResult) {
    let statement = result.statement();
    let (rows, error) = match result {
        StatementResult::ResultSet(r) => (Some(r.rows.rows.len() as i64), None),
        StatementResult::AffectedRows { affected_rows, .. } => (Some(*affected_rows), None),
        StatementResult::Error { error, .. } => {
            (None, Some(crate::results::cards::error_text(error)))
        }
        _ => (None, None),
    };
    let descriptor = session.descriptor();
    state.stores.add_history(HistoryItem {
        id: uuid::Uuid::new_v4(),
        sql: statement.text.clone(),
        connection_id: Some(descriptor.id),
        connection_name: descriptor.display_name.clone(),
        executed_at: chrono::Local::now(),
        duration: result.elapsed(),
        rows,
        succeeded: !result.is_error(),
        error: error.clone(),
        database: super::database_of(session),
    });
    state.history_version += 1;
    if let StatementResult::Messages { messages, .. } = result {
        for m in messages {
            state.add_message(
                crate::workspace::connection_name(descriptor),
                m.clone(),
                false,
            );
        }
    }
    if let Some(e) = error {
        state.add_message(crate::workspace::connection_name(descriptor), e, true);
    }
}

/// Opens the preview of the statements pending grid changes would run.
pub fn show_preview(
    state: &mut AppState,
    session: &Arc<Session>,
    result: &gogosql_abstractions::ResultSet,
    changes: &[RowChange],
) {
    let dialect = session.dialect();
    let options = write_options(state, session);
    match gogosql_data::writer::try_preview_with(dialect.as_ref(), result, changes, options) {
        Ok(statements) => {
            let overlay = crate::overlays::sql_preview::SqlPreview::new(
                t("Grid_Preview").to_string(),
                statements.join("\n"),
                Some(session.clone()),
            );
            state.send(AppCommand::ShowOverlay(Box::new(overlay)));
        }
        Err(error) => {
            state.report(&error, "Grid_ApplyFailed");
        }
    }
}

/// Writes grid changes on the background task service.
pub fn spawn_apply(
    state: &AppState,
    session: Arc<Session>,
    result: gogosql_abstractions::ResultSet,
    changes: Vec<RowChange>,
) -> Pending<RowChangeResult> {
    let descriptor = BackgroundTaskDescriptor::new("Grid_ApplyTask")
        .category(BackgroundTaskCategory::Query)
        .owner(session.id().to_string())
        .args(&[&changes.len()]);
    let expressions = changes.iter().any(|c| {
        c.changed_values
            .values()
            .any(|v| crate::results::grid_tools::as_expression(v).is_some())
    });
    let options = write_options(state, &session);
    let timeout_seconds = crate::workspace::safety::timeout_seconds(state);
    state.spawn(descriptor, move |_, cancel| {
        let limits = gogosql_data::writer::WriteLimits {
            cancel,
            timeout_seconds,
        };
        if expressions {
            apply_with_expressions(&session, &result, &changes, options, limits)
        } else {
            gogosql_data::writer::apply_limited(&session, &result, &changes, options, limits)
        }
    })
}

/// How grid changes are written on this connection (its safety rules).
fn write_options(state: &AppState, session: &Session) -> gogosql_data::writer::WriteOptions {
    gogosql_data::writer::WriteOptions {
        detect_concurrent_changes: crate::workspace::safety::rules(state, session.descriptor())
            .detect_concurrent_changes,
    }
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

impl Document for SqlEditorDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn title(&self) -> String {
        match &self.title {
            TitleSource::Untitled(n) => tf("Editor_NewQuery", &[n]),
            TitleSource::Script(name) => tf("Editor_ScriptTitle", &[name]),
            TitleSource::File(path) => path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            TitleSource::Custom(title) => title.clone(),
        }
    }

    fn hash_title(&self, h: &mut dyn std::hash::Hasher) {
        match &self.title {
            TitleSource::Untitled(n) => {
                h.write_u8(0);
                h.write_usize(*n);
            }
            TitleSource::Script(name) => {
                h.write_u8(1);
                h.write(name.as_bytes());
            }
            TitleSource::File(path) => {
                h.write_u8(2);
                h.write(path.as_os_str().as_encoded_bytes());
            }
            TitleSource::Custom(title) => {
                h.write_u8(3);
                h.write(title.as_bytes());
            }
        }
    }

    fn icon(&self) -> &'static str {
        icons::SQL_FILE
    }

    fn has_unsaved_work(&self) -> bool {
        self.editor.text() != self.saved_text
            && !(self.path.is_none() && self.editor.text().trim().is_empty())
    }

    fn session(&self) -> Option<Arc<Session>> {
        self.session.clone()
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        let (title, script) = match &self.title {
            TitleSource::Custom(t) => (Some(t.clone()), None),
            TitleSource::Script(name) => (None, Some(name.clone())),
            _ => (None, None),
        };
        Some(super::snapshot::DocumentSnapshot::SqlEditor {
            title,
            path: self.path.clone(),
            text: self.editor.text().to_string(),
            saved_text: self.saved_text.clone(),
            caret: self.editor.selection().1,
            connection_id: self.session.as_ref().map(|s| super::connection_id(s)),
            database: self.session.as_deref().and_then(super::database_of),
            row_limit: self.row_limit,
            script,
        })
    }

    /// The text travels in the snapshot and is restored with the tab.
    fn restores_unsaved_work(&self) -> bool {
        true
    }

    fn has_unapplied_grid_edits(&self) -> bool {
        self.results.has_pending_edits()
    }

    fn discard_grid_edits(&mut self) {
        self.results.discard_pending_edits();
    }

    fn file_path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    fn script_text(&self) -> Option<&str> {
        Some(self.editor.text())
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        self.poll(state);
        if self.is_executing() || self.apply.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        if self.session.as_ref().is_some_and(|s| !s.is_open()) {
            self.set_session(None);
        }
        // The dialect's keywords colour the text; read once per session.
        let session_id = self.session.as_ref().map(|s| s.id());
        if self.keywords_for != session_id || self.keywords.is_empty() {
            if let Some(dialect) = self.dialect(state) {
                self.keywords = Keywords::new(dialect.keywords().iter().copied());
            }
            self.keywords_for = session_id;
        }
        if std::mem::take(&mut self.run_on_open) {
            self.execute(ExecuteScope::Script, true, state);
        }

        self.toolbar(ui, state);
        self.studio_windows(ui.ctx(), state);
        self.studio_keys(ui, state);

        let total = ui.available_height();
        let mut pane_events = Vec::new();
        egui::Panel::bottom(Id::unique(("results_panel", self.id)))
            .resizable(true)
            .default_size((total * 0.45).max(120.0))
            .min_size(80.0)
            .max_size((total - 80.0).max(120.0))
            .frame(egui::Frame::new().fill(Palette::of(ui.ctx()).surface))
            .show(ui, |ui| {
                // The area keeps its height whatever it shows.
                ui.set_min_height(ui.available_height());
                pane_events = self.results.show(ui, state);
            });
        if self.studio.side {
            egui::Panel::right(Id::unique(("editor_side", self.id)))
                .resizable(true)
                .default_size(240.0)
                .frame(
                    egui::Frame::new()
                        .fill(Palette::of(ui.ctx()).surface_raised)
                        .inner_margin(egui::Margin::same(6)),
                )
                .show(ui, |ui| self.side_panel(ui, state));
        }
        self.decorate(state);
        let dialect = self.dialect(state);
        let splitter = dialect.as_ref().map(|d| d.splitter_options().clone());
        let env = EditorEnv {
            keywords: &self.keywords,
            splitter: splitter.as_ref(),
            session: self.session.clone().filter(|s| s.is_open()),
            show_line_numbers: state.settings.show_line_numbers,
            font_size: state.settings.editor_font_size,
            marked_line: self.marked_line,
        };
        let mut output = None;
        egui::CentralPanel::no_frame().show(ui, |ui| {
            output = Some(self.editor.show(ui, &env));
        });
        if let Some(output) = output {
            self.after_editor(&output, state);
            self.caret = output.caret;
            if output.changed {
                self.marked_line = None;
                if self.path.is_some() {
                    self.history_due = Some(Instant::now());
                }
            }
            self.keep_local_history(ui.ctx(), state);
            for command in output.commands {
                state.send(command);
            }
        }
        self.handle_pane_events(pane_events, state);
    }

    fn on_close(&mut self, state: &mut AppState) {
        // A closed tab must not keep running.
        self.cancel();
        self.results.close_cursors(state);
        // A dedicated connection belongs to this editor alone.
        if self.studio.owns_session
            && let Some(session) = self.session.take()
        {
            state.connections.disconnect(session.id());
            state.sessions_version += 1;
        }
    }

    fn status(&self) -> DocumentStatus {
        DocumentStatus {
            caret: Some(self.caret),
            last_run: self.last_run,
            pending_transaction: self
                .session
                .as_ref()
                .is_some_and(|s| s.is_open() && s.has_pending_transaction()),
        }
    }

    fn as_sql_editor(&mut self) -> Option<&mut SqlEditorDocument> {
        Some(self)
    }

    fn on_session_closed(&mut self, session_id: uuid::Uuid) {
        if self.session.as_ref().is_some_and(|s| s.id() == session_id) {
            self.cancel();
            self.set_session(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_untitled_editor_holds_no_work() {
        let doc = SqlEditorDocument::new(1, TitleSource::Untitled(1), String::new(), None);
        assert!(!doc.has_unsaved_work());
        let doc = SqlEditorDocument::new(2, TitleSource::Untitled(2), "select 1".into(), None);
        assert!(doc.has_unsaved_work());
        let doc = SqlEditorDocument::new(
            3,
            TitleSource::File("a.sql".into()),
            "select 1".into(),
            None,
        )
        .with_path("a.sql".into());
        assert!(!doc.has_unsaved_work());
    }

    #[test]
    fn file_names_are_sanitized() {
        assert_eq!(sanitize("Script: a/b"), "Script_ a_b");
    }
}

#[cfg(test)]
mod row_limit_and_history_tests {
    use super::*;

    #[test]
    fn the_editor_limit_wins_over_the_preference() {
        assert_eq!(effective_row_limit(None, 500), 500);
        assert_eq!(effective_row_limit(Some(100), 500), 100);
        assert_eq!(effective_row_limit(Some(0), 500), 1);
        assert_eq!(effective_row_limit(None, 0), 1);
        assert_eq!(effective_row_limit(Some(9_999_999), 500), MAX_GRID_ROWS);
    }

    #[test]
    fn a_revision_is_due_after_the_idle_time() {
        let start = Instant::now();
        let idle = Duration::from_secs(20);
        assert!(!local_history_due(None, start + idle, idle));
        assert!(!local_history_due(
            Some(start),
            start + Duration::from_secs(5),
            idle
        ));
        assert!(local_history_due(Some(start), start + idle, idle));
    }
}
