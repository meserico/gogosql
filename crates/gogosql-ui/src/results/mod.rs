//! The results area of an editor: one tab per statement outcome (grid, rows affected, schema
//! change, messages, error) plus plans. Tabs can be pinned so the next run keeps them.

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
pub mod statistics;
pub mod text_formats;
pub mod value_viewer;

use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use egui::{Id, RichText, Sense, Ui, Vec2};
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
            ResultContent::Plan(_) | ResultContent::Statistics(_) | ResultContent::Compare(_) => {
                None
            }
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
}

pub struct ResultsPane {
    id: Id,
    pub tabs: Vec<ResultTab>,
    selected: Option<u64>,
    next_id: u64,
    next_number: usize,
    /// The session stamped on tabs added from now on.
    source: Option<uuid::Uuid>,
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
        }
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

    pub fn show(&mut self, ui: &mut Ui, state: &mut AppState) -> Vec<PaneEvent> {
        let p = Palette::of(ui.ctx());
        let mut events = Vec::new();
        if self.tabs.is_empty() {
            widgets::placeholder(ui, t("Results_Empty"));
            return events;
        }
        if self
            .selected
            .is_none_or(|s| !self.tabs.iter().any(|t| t.id == s))
        {
            self.selected = self.tabs.first().map(|t| t.id);
        }

        // ---- the tab strip -------------------------------------------------------------------
        let mut close: Option<u64> = None;
        let mut compare_request: Option<(u64, u64)> = None;
        egui::Frame::new()
            .fill(p.chrome)
            .inner_margin(egui::Margin {
                left: 6,
                right: 6,
                top: 4,
                bottom: 0,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::horizontal()
                    .id_salt(self.id.with("strip"))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            for index in 0..self.tabs.len() {
                                let tab = &mut self.tabs[index];
                                let selected = Some(tab.id) == self.selected;
                                let fill = if selected {
                                    p.surface
                                } else {
                                    egui::Color32::TRANSPARENT
                                };
                                let frame = egui::Frame::new()
                                    .fill(fill)
                                    .corner_radius(egui::CornerRadius {
                                        nw: 8,
                                        ne: 8,
                                        sw: 0,
                                        se: 0,
                                    })
                                    .inner_margin(egui::Margin {
                                        left: 10,
                                        right: 4,
                                        top: 4,
                                        bottom: 4,
                                    });
                                // The tab's own click sense is registered before its buttons (the
                                // scope senses its background), so Pin and Close stay on top: a
                                // sense added after them covered them and swallowed their clicks.
                                let strip = ui.scope_builder(
                                    egui::UiBuilder::new().sense(Sense::click()),
                                    |ui| {
                                        frame
                                            .show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 4.0;
                                                    let color = match &tab.content {
                                                        ResultContent::Error { .. } => p.danger,
                                                        ResultContent::Affected { .. }
                                                        | ResultContent::SchemaChange { .. } => {
                                                            p.success
                                                        }
                                                        _ => {
                                                            if selected {
                                                                p.tab_selected_fg
                                                            } else {
                                                                p.tab_fg
                                                            }
                                                        }
                                                    };
                                                    let label = ui.add(
                                                        egui::Label::new(
                                                            RichText::new(format!(
                                                                "{}  {}",
                                                                tab.icon(),
                                                                tab.title()
                                                            ))
                                                            .color(color)
                                                            .size(12.5),
                                                        )
                                                        .sense(Sense::click()),
                                                    );
                                                    let pin = ui.add(
                                                        IconButton::new(
                                                            if tab.pinned {
                                                                icons::PIN
                                                            } else {
                                                                icons::UNPIN
                                                            },
                                                            if tab.pinned {
                                                                t("Results_Unpin")
                                                            } else {
                                                                t("Results_Pin")
                                                            },
                                                        )
                                                        .selected(tab.pinned)
                                                        .size(Vec2::new(20.0, 18.0)),
                                                    );
                                                    if pin.clicked() {
                                                        tab.pinned = !tab.pinned;
                                                    }
                                                    if ui
                                                        .add(
                                                            IconButton::new(
                                                                icons::CLOSE,
                                                                t("Common_Close"),
                                                            )
                                                            .size(Vec2::new(20.0, 18.0)),
                                                        )
                                                        .clicked()
                                                    {
                                                        close = Some(tab.id);
                                                    }
                                                    label
                                                })
                                                .inner
                                            })
                                            .inner
                                    },
                                );
                                let inner = strip.inner;
                                if inner.clicked() || strip.response.clicked() {
                                    self.selected = Some(tab.id);
                                }
                                if matches!(tab.content, ResultContent::Grid(_)) {
                                    let this = tab.id;
                                    // The other grids' titles are only written while the menu
                                    // is open, never on every frame.
                                    let tabs = &self.tabs;
                                    let menu = |ui: &mut Ui| {
                                        ui.label(
                                            RichText::new(t("Compare_With"))
                                                .color(p.muted)
                                                .size(12.0),
                                        );
                                        let mut others =
                                            grids(tabs).filter(|(id, _)| *id != this).peekable();
                                        if others.peek().is_none() {
                                            ui.label(t("Compare_NoOther"));
                                        }
                                        for (id, title) in others {
                                            if ui.button(title).clicked() {
                                                compare_request = Some((this, id));
                                                ui.close();
                                            }
                                        }
                                    };
                                    inner.context_menu(menu);
                                }
                            }
                        });
                    });
            });
        if let Some((a, b)) = compare_request {
            self.compare(a, b);
        }
        if let Some(id) = close {
            // Closing a grid with unapplied edits drops them; the edits are the user's to keep, so
            // only the Apply/Revert buttons decide — the close button skips grids with edits.
            let keep = self.tabs.iter().any(|t| {
                t.id == id && matches!(&t.content, ResultContent::Grid(g) if g.pending_count() > 0)
            });
            if keep {
                state.notify_simple(
                    gogosql_abstractions::NotificationSeverity::Warning,
                    "Grid_DiscardTitle",
                    Some("Results_CloseHasEdits"),
                    &[],
                );
            } else {
                if let Some(tab) = self.tabs.iter().find(|t| t.id == id) {
                    tab.close_cursor(state);
                }
                self.tabs.retain(|t| t.id != id);
                if self.selected == Some(id) {
                    self.selected = self.tabs.last().map(|t| t.id);
                }
            }
        }

        // ---- the tab in front ----------------------------------------------------------------
        let Some(selected) = self.selected else {
            return events;
        };
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == selected) else {
            return events;
        };
        let tab_id = tab.id;
        match &mut tab.content {
            ResultContent::Grid(g) => {
                for event in g.show(ui, state) {
                    match event {
                        GridEvent::SaveChart(directive) => events.push(PaneEvent::SaveChart {
                            statement_offset: g.result.statement.start_offset,
                            statement: g.result.statement.text.clone(),
                            directive,
                        }),
                        GridEvent::OpenSql(sql) => events.push(PaneEvent::OpenSql(sql)),
                        event => events.push(PaneEvent::Grid { tab: tab_id, event }),
                    }
                }
            }
            ResultContent::Affected {
                statement,
                elapsed,
                affected,
            } => cards::affected_rows(ui, statement, *elapsed, *affected),
            ResultContent::SchemaChange { statement, elapsed } => {
                cards::schema_change(ui, statement, *elapsed)
            }
            ResultContent::Messages {
                statement,
                elapsed,
                messages,
            } => cards::messages(ui, statement, *elapsed, messages),
            ResultContent::Error { statement, error } => {
                if let Some(e) = cards::error(ui, statement, error) {
                    events.push(PaneEvent::Card(e));
                }
            }
            ResultContent::Plan(plan) => {
                if let Some(sql) = plan.show(ui, state) {
                    events.push(PaneEvent::OpenSql(sql));
                }
            }
            ResultContent::Text { statement, text } => {
                text.poll(ui.ctx());
                cards::text_result(ui, statement, text);
            }
            ResultContent::Statistics(view) => view.show(ui),
            ResultContent::Compare(view) => view.show(ui, state),
        }
        events
    }
}
