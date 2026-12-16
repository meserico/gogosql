//! The results area of an editor: one tab per statement outcome (grid, rows affected, schema
//! change, messages, error) plus plans. A run of several statements keeps a tab per grid and
//! gathers everything else in one. Tabs can be pinned so the next run keeps them.

pub mod aggregates;
pub mod cards;
pub mod chart;
pub mod column_filter;
pub mod compare;
pub mod copy;
pub mod file_io;
pub mod geometry;
pub mod grid;
pub mod grid_tools;
pub mod map_tiles;
pub mod plan;
pub mod plan_graph;
pub mod record_view;
pub mod referenced;
pub mod script_log;
pub mod statistics;
pub mod text_formats;
pub mod value_viewer;
mod view;

use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use egui::Id;
use gogosql_abstractions::{ErrorDetail, ExecutionPlan, StatementInfo, StatementResult};
use grid::{GridEvent, ResultGrid};
use plan::PlanView;
use std::time::Duration;

/// The grid tabs that can be compared, with their captions (written as they are walked).
fn grids(tabs: &[ResultTab]) -> impl Iterator<Item = (u64, String)> + '_ {
    tabs.iter()
        .filter(|t| matches!(t.content, ResultContent::Grid(_)))
        .map(|t| (t.id, t.title()))
}

/// The text format a `/*csv*/`-style comment asked for, the dialect its SQL is written in, and
/// the session that produced the result (the rows still behind its cursor are read through it).
pub type TextHint = (
    gogosql_sql::directives::FormatHint,
    Option<std::sync::Arc<dyn gogosql_sql::Dialect>>,
    Option<std::sync::Arc<gogosql_data::Session>>,
);

/// What one tab shows.
pub enum ResultContent {
    Grid(Box<ResultGrid>),
    Affected {
        statement: StatementInfo,
        elapsed: Duration,
        affected: i64,
    },
    SchemaChange {
        statement: StatementInfo,
        elapsed: Duration,
    },
    Messages {
        statement: StatementInfo,
        elapsed: Duration,
        messages: Vec<String>,
    },
    Error {
        statement: StatementInfo,
        error: ErrorDetail,
    },
    /// What the statements of a script did, besides their grids.
    Script(script_log::ScriptLog),
    Plan(PlanView),
    /// A result written as text by a `/*csv*/`-style hint.
    Text {
        statement: StatementInfo,
        text: text_formats::TextResult,
    },
    /// Client statistics of the editor's runs.
    Statistics(statistics::StatisticsView),
    /// Two results compared.
    Compare(Box<compare::CompareView>),
}

pub struct ResultTab {
    pub content: ResultContent,
    pub pinned: bool,
    /// A caption from the statement's `-- title:` comment.
    pub custom_title: Option<String>,
    /// The session that produced the result: edits, previews and exports go back to it even if
    /// the editor has since been pointed at another connection.
    pub source: Option<uuid::Uuid>,
    number: usize,
    id: u64,
}

impl ResultContent {
    /// The server-side cursor the tab owns, if any: a grid keeps its result's for "Load more".
    /// A hinted text never owns one: its writer reads the rest and closes it
    /// ([`text_formats::drain`]). The one place that says which tab holds a cursor.
    fn cursor(&self) -> Option<u64> {
        match self {
            ResultContent::Grid(grid) => grid.result.rows.cursor,
            _ => None,
        }
    }
}

impl ResultTab {
    /// Closes the server-side cursor the tab owns, off the UI thread (it waits for the
    /// connection).
    pub fn close_cursor(&self, state: &AppState) {
        if let Some(cursor) = self.content.cursor()
            && let Some(session) = self.source.and_then(|id| state.find_session(id))
            && session.has_cursor(cursor)
        {
            std::thread::spawn(move || session.close_cursor(cursor));
        }
    }

    fn title(&self) -> String {
        if let Some(title) = &self.custom_title {
            return title.clone();
        }
        match &self.content {
            ResultContent::Grid(_) => tf("Results_Tab", &[&self.number]),
            ResultContent::Affected { affected, .. } => tf("Results_AffectedRows", &[affected]),
            ResultContent::SchemaChange { .. } => t("Results_SchemaChangeTab").to_string(),
            ResultContent::Messages { .. } => t("Panel_Messages").to_string(),
            ResultContent::Error { .. } => t("Results_Failed").to_string(),
            ResultContent::Script(_) => t("Results_ScriptTab").to_string(),
            ResultContent::Plan(_) => t("Plan_Tab").to_string(),
            ResultContent::Text { .. } => t("Results_TextTab").to_string(),
            ResultContent::Statistics(_) => t("Stats_Tab").to_string(),
            ResultContent::Compare(_) => t("Compare_Tab").to_string(),
        }
    }

    fn icon(&self) -> &'static str {
        match &self.content {
            ResultContent::Grid(_) => icons::TABLE,
            ResultContent::Affected { .. } | ResultContent::SchemaChange { .. } => icons::SUCCESS,
            ResultContent::Messages { .. } => icons::MESSAGES,
            ResultContent::Error { .. } => icons::ERROR,
            ResultContent::Script(log) if log.failed() => icons::ERROR,
            ResultContent::Script(_) => icons::MESSAGES,
            ResultContent::Plan(_) => icons::EXPLAIN,
            ResultContent::Text { .. } => icons::TEXT,
            ResultContent::Statistics(_) => egui_phosphor::regular::CHART_BAR,
            ResultContent::Compare(_) => egui_phosphor::regular::GIT_DIFF,
        }
    }

    /// The statement the tab came from.
    pub fn statement(&self) -> Option<&StatementInfo> {
        match &self.content {
            ResultContent::Grid(g) => Some(&g.result.statement),
            ResultContent::Affected { statement, .. }
            | ResultContent::SchemaChange { statement, .. }
            | ResultContent::Messages { statement, .. }
            | ResultContent::Error { statement, .. }
            | ResultContent::Text { statement, .. } => Some(statement),
            ResultContent::Script(_)
            | ResultContent::Plan(_)
            | ResultContent::Statistics(_)
            | ResultContent::Compare(_) => None,
        }
    }
}

/// What the pane asks of its document.
#[derive(Debug, Clone, PartialEq)]
pub enum PaneEvent {
    Grid {
        tab: u64,
        event: GridEvent,
    },
    Card(cards::CardEvent),
    /// Write a `-- chart:` comment above the statement that ran at this byte offset (found
    /// again by its text when the script was edited since).
    SaveChart {
        statement_offset: usize,
        statement: String,
        directive: String,
    },
    /// Open a SQL editor with this text (plan or result helpers).
    OpenSql(String),
    /// Show the results one under the other, or in tabs.
    Stack(bool),
}

pub struct ResultsPane {
    id: Id,
    pub tabs: Vec<ResultTab>,
    selected: Option<u64>,
    next_id: u64,
    next_number: usize,
    /// The session stamped on tabs added from now on.
    source: Option<uuid::Uuid>,
    /// The run has several statements: what is not a grid goes to one tab.
    gathers: bool,
    /// That tab, once something was written in it.
    log: Option<u64>,
    /// The grid the toolbar above the stacked results acts on: the last one selected.
    tool_grid: Option<u64>,
    /// Stacked: go back to the top (a run started), or to this result, on the next frame.
    to_top: bool,
    scroll_to: Option<u64>,
}

impl ResultsPane {
    pub fn new(id: Id) -> Self {
        Self {
            id,
            tabs: Vec::new(),
            selected: None,
            next_id: 0,
            next_number: 0,
            source: None,
            gathers: false,
            log: None,
            tool_grid: None,
            to_top: false,
            scroll_to: None,
        }
    }

    /// A run starts; with `several` statements, all they do besides returning rows is told in
    /// one tab.
    pub fn begin_run(&mut self, several: bool) {
        self.gathers = several;
        self.log = None;
        self.to_top = true;
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// Closes every cursor the grids keep open (the editor is closing).
    pub fn close_cursors(&self, state: &AppState) {
        for tab in &self.tabs {
            tab.close_cursor(state);
        }
    }

    /// Drops every tab that is not pinned, closing the server-side cursors of the grids it
    /// drops; a new run starts its numbering again.
    pub fn clear_unpinned(&mut self, state: &AppState) {
        for tab in self.tabs.iter().filter(|t| !t.pinned) {
            tab.close_cursor(state);
        }
        self.tabs.retain(|t| t.pinned);
        self.next_number = self
            .tabs
            .iter()
            .filter(|t| matches!(t.content, ResultContent::Grid(_)))
            .map(|t| t.number)
            .max()
            .unwrap_or(0);
        if self
            .selected
            .is_some_and(|s| !self.tabs.iter().any(|t| t.id == s))
        {
            self.selected = None;
        }
    }

    fn add(&mut self, content: ResultContent, select: bool) -> u64 {
        self.next_id += 1;
        if matches!(content, ResultContent::Grid(_)) {
            self.next_number += 1;
        }
        let id = self.next_id;
        self.tabs.push(ResultTab {
            content,
            pinned: false,
            custom_title: None,
            source: self.source,
            number: self.next_number,
            id,
        });
        if select || self.selected.is_none() {
            self.selected = Some(id);
            self.scroll_to = Some(id);
        }
        id
    }

    /// Adds one statement outcome. The first tab is selected, except that an error always comes
    /// to the front: the reason a script stopped must not hide behind an earlier grid.
    pub fn push(&mut self, result: StatementResult) {
        self.push_from(None, result);
    }

    /// Adds one statement outcome, remembering the session that produced it.
    pub fn push_from(&mut self, source: Option<uuid::Uuid>, result: StatementResult) {
        self.source = source;
        let first_of_run = self.tabs.iter().all(|t| t.pinned);
        match result {
            StatementResult::ResultSet(set) => {
                let mut grid = ResultGrid::new(self.id.with(("grid", self.next_id + 1)), set);
                grid.session_id = source;
                self.add(ResultContent::Grid(Box::new(grid)), first_of_run);
            }
            StatementResult::AffectedRows {
                statement,
                elapsed,
                affected_rows,
            } => {
                self.add(
                    ResultContent::Affected {
                        statement,
                        elapsed,
                        affected: affected_rows,
                    },
                    first_of_run,
                );
            }
            StatementResult::SchemaChange { statement, elapsed } => {
                self.add(
                    ResultContent::SchemaChange { statement, elapsed },
                    first_of_run,
                );
            }
            StatementResult::Messages {
                statement,
                elapsed,
                messages,
            } => {
                self.add(
                    ResultContent::Messages {
                        statement,
                        elapsed,
                        messages,
                    },
                    first_of_run,
                );
            }
            StatementResult::Error {
                statement, error, ..
            } => {
                self.add(ResultContent::Error { statement, error }, true);
            }
        }
    }

    /// Adds one outcome with the extras a script asked for in comments: a tab title, a text
    /// format (written on a background thread), a chart.
    pub fn push_decorated(
        &mut self,
        source: Option<uuid::Uuid>,
        result: StatementResult,
        title: Option<String>,
        hint: Option<TextHint>,
        chart: Option<gogosql_sql::directives::ChartDirective>,
    ) {
        if self.gathers && !matches!(result, StatementResult::ResultSet(_)) {
            self.gather(source, result, title);
            return;
        }
        // The first grid comes to the front even when the script wrote something before it.
        let log_in_front = self.log.is_some() && self.selected == self.log;
        let before = self.next_id;
        match (result, hint) {
            (StatementResult::ResultSet(set), Some((hint, dialect, session))) => {
                self.source = source;
                let first_of_run = self.tabs.iter().all(|t| t.pinned);
                // Written on a background thread: a large result never stalls the window.
                let text = text_formats::TextResult::spawn(hint, &set, dialect, session);
                self.add(
                    ResultContent::Text {
                        statement: set.statement,
                        text,
                    },
                    first_of_run,
                );
            }
            (result, _) => {
                self.push_from(source, result);
                if let Some(chart) = chart
                    && let Some(tab) = self.tabs.last_mut()
                    && let ResultContent::Grid(g) = &mut tab.content
                {
                    g.show_chart(chart);
                }
            }
        }
        if self.next_id != before
            && let Some(tab) = self.tabs.last_mut()
        {
            tab.custom_title = title;
            if log_in_front {
                self.selected = Some(tab.id);
            }
            self.keep_log_last();
        }
    }

    /// Writes an outcome that is not a grid in the run's one tab. The first error also gets its
    /// card, in front.
    fn gather(
        &mut self,
        source: Option<uuid::Uuid>,
        result: StatementResult,
        title: Option<String>,
    ) {
        let known = self
            .log
            .filter(|id| self.tabs.iter().any(|t| t.id == *id && !t.pinned));
        let id = known.unwrap_or_else(|| {
            self.source = source;
            let first_of_run = self.tabs.iter().all(|t| t.pinned);
            self.add(ResultContent::Script(Default::default()), first_of_run)
        });
        self.log = Some(id);
        let mut first_error = false;
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id)
            && let ResultContent::Script(log) = &mut tab.content
        {
            first_error = result.is_error() && !log.failed();
            log.push(&result, title);
        }
        if first_error {
            self.push_from(source, result);
        }
        self.keep_log_last();
    }

    /// The grids of a script stay together, before the tab that tells the rest.
    fn keep_log_last(&mut self) {
        if let Some(at) = self.tabs.iter().position(|t| Some(t.id) == self.log) {
            self.tabs[at..].rotate_left(1);
        }
    }

    /// Shows (or refreshes) the client statistics tab.
    pub fn push_statistics(&mut self, runs: Vec<statistics::RunStatistics>) {
        if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|t| matches!(t.content, ResultContent::Statistics(_)))
        {
            if let ResultContent::Statistics(view) = &mut tab.content {
                view.runs = runs;
            }
            let id = tab.id;
            self.selected = Some(id);
            self.scroll_to = Some(id);
            return;
        }
        self.add(
            ResultContent::Statistics(statistics::StatisticsView { runs }),
            true,
        );
        if let Some(tab) = self.tabs.last_mut() {
            tab.pinned = true;
        }
    }

    fn compare(&mut self, a: u64, b: u64) {
        let find = |id: u64| {
            self.tabs
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| match &t.content {
                    ResultContent::Grid(g) => {
                        Some((t.title(), g.result.without_hidden().into_owned()))
                    }
                    _ => None,
                })
        };
        if let (Some(left), Some(right)) = (find(a), find(b)) {
            self.add(
                ResultContent::Compare(Box::new(compare::CompareView::new(left, right))),
                true,
            );
        }
    }

    pub fn push_plan(&mut self, plan: ExecutionPlan, statement: String) {
        self.add(ResultContent::Plan(PlanView::new(plan, statement)), true);
    }

    /// Forgets the unapplied edits of every grid (quitting chose to discard them).
    pub fn discard_pending_edits(&mut self) {
        for tab in &mut self.tabs {
            if let ResultContent::Grid(g) = &mut tab.content {
                g.revert();
            }
        }
    }

    /// Whether any grid holds changes that were never written.
    pub fn has_pending_edits(&self) -> bool {
        self.tabs
            .iter()
            .any(|t| matches!(&t.content, ResultContent::Grid(g) if g.pending_count() > 0))
    }

    /// The session that produced a tab.
    pub fn source_of(&self, tab: u64) -> Option<uuid::Uuid> {
        self.tabs
            .iter()
            .find(|t| t.id == tab)
            .and_then(|t| t.source)
    }

    pub fn grid_mut(&mut self, tab: u64) -> Option<&mut ResultGrid> {
        self.tabs
            .iter_mut()
            .find(|t| t.id == tab)
            .and_then(|t| match &mut t.content {
                ResultContent::Grid(g) => Some(g.as_mut()),
                _ => None,
            })
    }

    /// The grid in front, if the tab in front is a grid.
    pub fn selected_grid(&self) -> Option<&ResultGrid> {
        let tab = self.tabs.iter().find(|t| Some(t.id) == self.selected)?;
        match &tab.content {
            ResultContent::Grid(g) => Some(g.as_ref()),
            _ => None,
        }
    }

    /// The grid in front, for the status bar.
    pub fn selected_rows(&self) -> Option<usize> {
        let tab = self.tabs.iter().find(|t| Some(t.id) == self.selected)?;
        match &tab.content {
            ResultContent::Grid(g) => Some(g.total_rows()),
            _ => None,
        }
    }
}
