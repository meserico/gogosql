//! The activity monitor: an Overview of small charts (connections, transactions per second,
//! I/O) sampled from the engine's statistics views, the sessions of the server as the engine
//! lists them (`Session::activity`, the provider's own `activity_query`), and the engine's
//! locks, expensive queries and waits views as tabs, all read again on one interval. A session
//! can be ended from the Sessions and Locks tabs (on Locks, the blocking one) — after asking,
//! never on a read-only connection (the session refuses it itself), and only where the engine's
//! kill statement takes the id shown. Engines that cannot list their sessions (SQLite, DuckDB)
//! do not offer the document at all.
//!
//! **State** (GoF): the tab in view ([`MonitorView`]) decides what a refresh reads and what is
//! drawn; the overview counters are sampled on every refresh whatever the tab, into a bounded
//! ring buffer, so the charts have a history when the Overview is opened.

use super::{Document, DocumentId};
use crate::commands::AppCommand;
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::confirmation::Confirmation;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, Notification, NotificationSeverity,
};
use gogosql_data::Session;
use gogosql_data::monitor::{Counters, Sample};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

const KILL: &str = "kill";

/// How many overview samples are kept: ten minutes at the default 5-second pace (four minutes
/// to an hour over the choices of [`INTERVALS`]).
pub const HISTORY: usize = 120;

/// What one refresh reads: the tab's rows (`None` for the Overview, which has none) and the
/// overview counters (`None` where the engine has none or the login cannot read them).
struct Reading {
    rows: Option<Option<gogosql_data::RowSet>>,
    counters: Option<Counters>,
}

/// How often the list is read again; zero is "only when asked".
pub const INTERVALS: [u64; 5] = [0, 2, 5, 10, 30];

/// The rows shown and what they are filtered by, recomputed only when the rows or the filter
/// change (never per frame): each row's cells are lower-cased once per reading.
#[derive(Default)]
struct RowFilter {
    /// Each row's cells, lower-cased, joined by a separator no filter contains.
    lowered: Vec<String>,
    /// Indices of the rows that match `filter`.
    visible: Vec<usize>,
    /// The filter `visible` was computed for; `None` after the rows changed.
    filter: Option<String>,
}

impl RowFilter {
    /// New rows were read: lower-case them once.
    fn set_rows(&mut self, rows: &[Vec<String>]) {
        self.lowered = rows
            .iter()
            .map(|r| r.join("\u{1}").to_lowercase())
            .collect();
        self.filter = None;
    }

    /// The indices of the rows whose text contains `filter`, without case.
    fn visible(&mut self, filter: &str) -> &[usize] {
        if self.filter.as_deref() != Some(filter) {
            self.visible = filter_indices(&self.lowered, filter);
            self.filter = Some(filter.to_string());
        }
        &self.visible
    }
}

/// The indices of the lower-cased rows that contain `filter`, without case.
pub fn filter_indices(lowered: &[String], filter: &str) -> Vec<usize> {
    let needle = filter.trim().to_lowercase();
    lowered
        .iter()
        .enumerate()
        .filter(|(_, r)| needle.is_empty() || r.contains(&needle))
        .map(|(i, _)| i)
        .collect()
}

/// The column that identifies a server session (what Kill takes): found by name, as every
/// provider names it (`pid`, `session_id`, `id`, `spid`, `sid`); the first column otherwise.
pub fn id_column(columns: &[String]) -> usize {
    // On the Locks view the session to end is the one blocking the others.
    const NAMES: [&str; 11] = [
        "blocking_pid",
        "blocking_session",
        "blocking_sid",
        "blocking_thread",
        "session_id",
        "pid",
        "spid",
        "id",
        "sid",
        "waiting_thread",
        "blocked_pid",
    ];
    NAMES
        .iter()
        .find_map(|name| columns.iter().position(|c| c.eq_ignore_ascii_case(name)))
        .unwrap_or(0)
}

pub struct ActivityMonitorDocument {
    id: DocumentId,
    session: Arc<Session>,
    loading: Option<Pending<Reading>>,
    killing: Option<(String, Pending<()>)>,
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
    interval: u64,
    last_read: Option<Instant>,
    filter: String,
    selected: Option<String>,
    pending_kill: Option<String>,
    unsupported: bool,
    /// The column holding the session id.
    id_column: usize,
    /// The interval in use before a failed read stopped the refresh; restored once a read works.
    suspended_interval: Option<u64>,
    /// What is listed: the sessions, or one of the engine's administration views.
    view: MonitorView,
    /// The overview points of the last reads, oldest first (a ring buffer of [`HISTORY`]).
    history: VecDeque<Sample>,
    /// The rows that pass the filter, cached per reading and filter.
    row_filter: RowFilter,
    /// The counters of the last read and when they were read, to work out rates.
    last_counters: Option<(Instant, Counters)>,
}

/// The tabs of the monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorView {
    Overview,
    Sessions,
    Locks,
    Expensive,
    Waits,
}

impl MonitorView {
    const ALL: [MonitorView; 5] = [
        Self::Overview,
        Self::Sessions,
        Self::Locks,
        Self::Expensive,
        Self::Waits,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Overview => "Activity_Tab_Overview",
            Self::Sessions => "Activity_Tab_Sessions",
            Self::Locks => "Admin_View_Locks",
            Self::Expensive => "Admin_View_Expensive",
            Self::Waits => "Admin_View_Waits",
        }
    }

    fn admin_view(self) -> Option<gogosql_data::admin::AdminView> {
        use gogosql_data::admin::AdminView;
        match self {
            Self::Overview | Self::Sessions => None,
            Self::Locks => Some(AdminView::Locks),
            Self::Expensive => Some(AdminView::ExpensiveQueries),
            Self::Waits => Some(AdminView::Waits),
        }
    }
}

impl ActivityMonitorDocument {
    pub fn new(id: DocumentId, session: Arc<Session>) -> Self {
        Self {
            id,
            session,
            loading: None,
            killing: None,
            columns: Vec::new(),
            rows: Vec::new(),
            interval: 5,
            last_read: None,
            filter: String::new(),
            selected: None,
            pending_kill: None,
            unsupported: false,
            id_column: 0,
            suspended_interval: None,
            view: MonitorView::Sessions,
            history: VecDeque::with_capacity(HISTORY),
            row_filter: RowFilter::default(),
            last_counters: None,
        }
    }

    /// The overview query of the connection's engine, where it has one.
    fn overview_query(&self) -> Option<&'static str> {
        gogosql_data::monitor::overview_query(gogosql_data::admin::Engine::of(
            &self.session.provider().id(),
        ))
    }

    /// Whether a tab can be shown on this engine.
    fn supports(&self, view: MonitorView) -> bool {
        match view {
            MonitorView::Overview => self.overview_query().is_some(),
            MonitorView::Sessions => true,
            other => other
                .admin_view()
                .is_some_and(|a| self.session.provider().admin().view_query(a).is_some()),
        }
    }

    /// Adds the counters of a read to the overview history.
    fn sample(&mut self, counters: Counters) {
        let now = Instant::now();
        if let Some((at, before)) = self.last_counters {
            if self.history.len() == HISTORY {
                self.history.pop_front();
            }
            self.history.push_back(Sample::between(
                &before,
                &counters,
                now.duration_since(at).as_secs_f64(),
            ));
        }
        self.last_counters = Some((now, counters));
    }

    /// Why the selected session cannot be ended, if it cannot.
    fn kill_blocked(&self) -> Option<String> {
        if self.session.descriptor().is_read_only {
            return Some(t("Activity_ReadOnly").to_string());
        }
        if !matches!(self.view, MonitorView::Sessions | MonitorView::Locks) {
            return Some(t("Activity_KillOnlySessions").to_string());
        }
        let selected = self.selected.as_deref()?;
        self.session
            .provider()
            .kill_session_sql(selected)
            .is_none()
            .then(|| t("Activity_KillUnsupported").to_string())
    }

    fn read(&mut self, state: &AppState) {
        if self.loading.is_some() || !self.session.is_open() {
            return;
        }
        let session = self.session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Activity_Reading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        let view = self.view;
        let view_sql = view
            .admin_view()
            .map(|v| session.provider().admin().view_query(v));
        let overview = self.overview_query();
        self.loading = Some(state.spawn(descriptor, move |_, _| {
            // A login that cannot read the statistics still sees its tab: the sample is simply
            // missing.
            let counters = overview.and_then(|sql| {
                session
                    .with_connection(|c| c.query(sql, &[]))
                    .ok()
                    .and_then(|(columns, rows)| {
                        let names: Vec<String> = columns.into_iter().map(|c| c.name).collect();
                        let rows: Vec<Vec<Option<String>>> = rows
                            .iter()
                            .map(|r| r.iter().map(|v| v.to_invariant_string()).collect())
                            .collect();
                        Counters::from_rows(&names, &rows)
                    })
            });
            let rows = match (view, view_sql) {
                (MonitorView::Overview, _) => None,
                (_, None) => Some(session.activity()?),
                (_, Some(None)) => Some(None),
                (_, Some(Some(sql))) => {
                    Some(session.with_connection(|c| c.query(&sql, &[])).map(Some)?)
                }
            };
            Ok(Reading { rows, counters })
        }));
        self.last_read = Some(Instant::now());
    }

    fn ask_kill(&mut self, state: &mut AppState, session_id: String) {
        self.pending_kill = Some(session_id.clone());
        state.send(AppCommand::ShowConfirmation(Box::new(Confirmation::new(
            t("Activity_KillTitle"),
            tf(
                "Activity_KillMessage",
                &[
                    &session_id,
                    &crate::workspace::connection_name(self.session.descriptor()),
                ],
            ),
            t("Activity_Kill"),
            vec![AppCommand::DocumentAction {
                id: self.id,
                action: KILL,
            }],
        ))));
    }

    fn kill(&mut self, state: &AppState) {
        let Some(target) = self.pending_kill.take() else {
            return;
        };
        let session = self.session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Activity_Killing")
            .category(BackgroundTaskCategory::Query)
            .owner(session.id().to_string())
            .args(&[&target]);
        let id = target.clone();
        self.killing = Some((
            target,
            state.spawn(descriptor, move |_, _| session.kill_session(&id)),
        ));
    }
}

impl Document for ActivityMonitorDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        Some(super::snapshot::DocumentSnapshot::ActivityMonitor {
            connection_id: super::connection_id(&self.session),
            database: super::database_of(&self.session),
        })
    }

    fn title(&self) -> String {
        tf(
            "Activity_Title_For",
            &[&crate::workspace::connection_name(
                self.session.descriptor(),
            )],
        )
    }

    fn icon(&self) -> &'static str {
        icons::MONITOR
    }

    fn session(&self) -> Option<Arc<Session>> {
        Some(self.session.clone())
    }

    fn on_close(&mut self, _state: &mut AppState) {
        if let Some(p) = self.loading.take() {
            p.cancel();
        }
    }

    fn on_action(&mut self, action: &str, state: &mut AppState) {
        if action == KILL {
            self.kill(state);
        }
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        if let Some(result) = take_finished(&mut self.loading) {
            let result = match result {
                Ok(reading) => {
                    if let Some(counters) = reading.counters {
                        self.sample(counters);
                    }
                    match reading.rows {
                        Some(rows) => Ok(rows),
                        None => Ok(Some((Vec::new(), Vec::new()))),
                    }
                }
                Err(e) => Err(e),
            };
            match result {
                Ok(Some(_)) if self.view == MonitorView::Overview => {
                    if let Some(interval) = self.suspended_interval.take()
                        && self.interval == 0
                    {
                        self.interval = interval;
                    }
                }
                Ok(Some((columns, rows))) => {
                    self.columns = columns.into_iter().map(|c| c.name).collect();
                    self.id_column = id_column(&self.columns);
                    if let Some(interval) = self.suspended_interval.take()
                        && self.interval == 0
                    {
                        self.interval = interval;
                    }
                    self.rows = rows
                        .iter()
                        .map(|r| r.iter().map(crate::results::copy::display).collect())
                        .collect();
                    self.row_filter.set_rows(&self.rows);
                    if self.selected.as_ref().is_some_and(|s| {
                        !self.rows.iter().any(|r| r.get(self.id_column) == Some(s))
                    }) {
                        self.selected = None;
                    }
                }
                Ok(None) if self.view != MonitorView::Sessions => {
                    self.columns = vec![t("Admin_NotSupported").to_string()];
                    self.rows.clear();
                    self.row_filter.set_rows(&self.rows);
                }
                Ok(None) => self.unsupported = true,
                Err(error) if !error.is_cancelled() => {
                    state.report(&error, "Activity_ReadFailed");
                    // A list that cannot be read is not read again every few seconds; the
                    // interval comes back once a manual refresh works.
                    if self.interval > 0 {
                        self.suspended_interval = Some(self.interval);
                    }
                    self.interval = 0;
                }
                Err(_) => {}
            }
        }
        if let Some((target, pending)) = &self.killing
            && let Some(result) = pending.poll()
        {
            match result {
                Ok(()) => state.notify(
                    Notification::new("Activity_KilledTitle", NotificationSeverity::Success)
                        .message("Activity_Killed", &[target])
                        .dismiss_after(Duration::from_secs(4)),
                ),
                Err(error) => {
                    state.report(&error, "Activity_KillFailed");
                }
            }
            self.killing = None;
            if let Some(stale) = self.loading.take() {
                stale.cancel();
            }
            self.read(state);
        }
        let due = match self.last_read {
            None => true,
            Some(at) => self.interval > 0 && at.elapsed() >= Duration::from_secs(self.interval),
        };
        if due && !self.unsupported {
            self.read(state);
        }
        if self.interval > 0 || self.loading.is_some() || self.killing.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        if self.unsupported {
            widgets::placeholder(ui, t("Activity_Unsupported"));
            return;
        }

        let mut kill = None;
        let mut refresh = false;
        let mut switched = false;
        widgets::toolbar(ui, |ui| {
            for v in MonitorView::ALL {
                let supported = self.supports(v);
                if ui
                    .add_enabled(
                        supported,
                        egui::Button::selectable(self.view == v, t(v.key())),
                    )
                    .on_disabled_hover_text(t("Admin_NotSupported"))
                    .clicked()
                    && self.view != v
                {
                    self.view = v;
                    switched = true;
                }
            }
            widgets::toolbar_separator(ui);
            ui.label(
                RichText::new(t("Activity_Refresh"))
                    .size(12.0)
                    .color(p.ink_muted),
            );
            widgets::combo(
                ui,
                ("activity_interval", self.id),
                t("A11y_RefreshInterval"),
                &mut self.interval,
                &INTERVALS,
                120.0,
                |s| {
                    if *s == 0 {
                        t("Activity_Manual").to_string()
                    } else {
                        tf("Activity_Every", &[s])
                    }
                },
            );
            if widgets::button_enabled(
                ui,
                self.loading.is_none(),
                Some(icons::REFRESH),
                t("Activity_RefreshNow"),
            )
            .clicked()
            {
                refresh = true;
            }
            if self.loading.is_some() {
                widgets::indeterminate_bar(ui, 60.0, 4.0);
            }
            if self.view == MonitorView::Overview {
                return;
            }
            widgets::toolbar_separator(ui);
            widgets::search_field(ui, &mut self.filter, t("Activity_Filter"), 200.0);
            let blocked = self.kill_blocked();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_kill =
                    self.selected.is_some() && self.killing.is_none() && blocked.is_none();
                let label = if self.view == MonitorView::Locks {
                    t("Activity_KillBlocking")
                } else {
                    t("Activity_Kill")
                };
                let button = ui.add(AccentButton::new(label).icon(icons::STOP).enabled(can_kill));
                let button = match &blocked {
                    Some(reason) => button.on_disabled_hover_text(reason),
                    None if self.selected.is_none() => {
                        button.on_disabled_hover_text(t("Activity_SelectSession"))
                    }
                    None => button,
                };
                if button.clicked() {
                    kill = self.selected.clone();
                }
                ui.label(
                    RichText::new(tf("Activity_Count", &[&self.rows.len()]))
                        .size(12.0)
                        .color(p.ink_muted),
                );
            });
        });
        if switched {
            self.selected = None;
            self.columns.clear();
            self.rows.clear();
            self.row_filter.set_rows(&self.rows);
            if let Some(stale) = self.loading.take() {
                stale.cancel();
            }
            refresh = true;
        }
        if refresh {
            self.read(state);
        }
        if let Some(target) = kill {
            self.ask_kill(state, target);
        }
        if self.view == MonitorView::Overview {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| overview_charts(ui, &self.history));
            return;
        }

        let visible = self.row_filter.visible(&self.filter);
        let id_col = self.id_column;
        egui::Frame::new()
            .inner_margin(egui::Margin::same(6))
            .show(ui, |ui| {
                if self.columns.is_empty() {
                    widgets::placeholder(ui, t("Metadata_Loading"));
                    return;
                }
                let mut table = TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .sense(egui::Sense::click())
                    .auto_shrink([false, false]);
                for _ in &self.columns {
                    table = table.column(Column::auto().at_least(70.0).clip(true));
                }
                table
                    .header(24.0, |mut header| {
                        for name in &self.columns {
                            header.col(|ui| {
                                crate::widgets::header_band(ui);
                                ui.label(
                                    RichText::new(name)
                                        .family(theme::semibold_family())
                                        .size(12.0),
                                );
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(22.0, visible.len(), |mut row| {
                            let Some(values) = self.rows.get(visible[row.index()]) else {
                                return;
                            };
                            let selected = self
                                .selected
                                .as_ref()
                                .is_some_and(|s| values.get(id_col) == Some(s));
                            row.set_selected(selected);
                            for value in values {
                                row.col(|ui| {
                                    ui.label(RichText::new(value).size(12.0));
                                });
                            }
                            if row.response().clicked() {
                                // A row with no session to end (a lock nobody blocks: the id
                                // cell is empty) selects nothing, so Kill stays disabled.
                                self.selected =
                                    values.get(id_col).filter(|v| !v.trim().is_empty()).cloned();
                            }
                        });
                    });
            });
    }
}

/// One series of a chart: its legend key, colour and value.
type Series<'a> = (&'a str, egui::Color32, fn(&Sample) -> f32);

/// The Overview: three small line charts over the samples kept (connections and active
/// sessions, transactions per second, reads and writes per second), each with its latest
/// values in the legend. Nothing is cached: at most [`HISTORY`] points per line are laid out,
/// and only while the tab is on screen.
pub fn overview_charts(ui: &mut Ui, history: &VecDeque<Sample>) {
    let p = Palette::of(ui.ctx());
    if history.is_empty() {
        widgets::placeholder(ui, t("Activity_OverviewWaiting"));
        return;
    }
    ui.add_space(6.0);
    chart(
        ui,
        "Activity_Chart_Connections",
        history,
        &[
            ("Activity_Series_Connections", p.accent, |s| s.connections),
            ("Activity_Series_Active", p.success, |s| s.active),
        ],
    );
    chart(
        ui,
        "Activity_Chart_Transactions",
        history,
        &[("Activity_Series_Transactions", p.accent, |s| {
            s.transactions_per_second
        })],
    );
    chart(
        ui,
        "Activity_Chart_Io",
        history,
        &[
            ("Activity_Series_Reads", p.accent, |s| s.reads_per_second),
            ("Activity_Series_Writes", p.warning, |s| s.writes_per_second),
        ],
    );
}

/// Formats a chart value: whole numbers as such, rates with one decimal.
fn amount(v: f32) -> String {
    if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

fn chart(ui: &mut Ui, title: &str, history: &VecDeque<Sample>, series: &[Series<'_>]) {
    let p = Palette::of(ui.ctx());
    let width = (ui.available_width() - 12.0).max(120.0);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 96.0), egui::Sense::hover());
    let legend: Vec<String> = series
        .iter()
        .map(|(key, _, value)| {
            let last = history.back().map(value).unwrap_or_default();
            format!("{} {}", t(key), amount(last))
        })
        .collect();
    let caption = format!("{}: {}", t(title), legend.join(", "));
    response.widget_info({
        let caption = caption.clone();
        move || egui::WidgetInfo::labeled(egui::Role::Label, true, caption.clone())
    });
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, p.surface_raised);
    painter.text(
        rect.left_top() + egui::vec2(8.0, 4.0),
        egui::Align2::LEFT_TOP,
        t(title),
        egui::FontId::new(11.5, theme::semibold_family()),
        p.ink,
    );
    let mut x = rect.right() - 8.0;
    for ((_, color, _), text) in series.iter().zip(&legend).rev() {
        let galley = painter.layout_no_wrap(text.clone(), egui::FontId::proportional(11.0), *color);
        x -= galley.size().x;
        painter.galley(egui::pos2(x, rect.top() + 4.0), galley, *color);
        x -= 12.0;
    }
    let max = series
        .iter()
        .flat_map(|(_, _, value)| history.iter().map(value))
        .fold(1.0_f32, f32::max);
    let n = (HISTORY - 1) as f32;
    let plot = egui::Rect::from_min_max(
        rect.left_top() + egui::vec2(8.0, 22.0),
        rect.right_bottom() - egui::vec2(8.0, 6.0),
    );
    // The newest point sits on the right edge; older ones move left as samples arrive.
    let offset = HISTORY - history.len();
    for (_, color, value) in series {
        let points: Vec<egui::Pos2> = history
            .iter()
            .enumerate()
            .map(|(i, s)| {
                egui::pos2(
                    plot.left() + plot.width() * (i + offset) as f32 / n,
                    plot.bottom() - plot.height() * value(s) / max,
                )
            })
            .collect();
        if points.len() == 1 {
            painter.circle_filled(points[0], 2.0, *color);
        } else {
            painter.add(egui::Shape::line(points, egui::Stroke::new(1.5, *color)));
        }
    }
    ui.add_space(8.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_matches_any_column_without_case() {
        let rows = vec![
            vec!["1".to_string(), "Alice".to_string()],
            vec!["2".to_string(), "bob".to_string()],
        ];
        let mut cache = RowFilter::default();
        cache.set_rows(&rows);
        assert_eq!(cache.visible("ALI"), &[0]);
        assert_eq!(cache.visible(" "), &[0, 1]);
        // A filter never matches across two cells.
        assert!(cache.visible("1alice").is_empty());
    }

    #[test]
    fn amounts_keep_decimals_only_for_rates() {
        assert_eq!(amount(12.0), "12");
        assert_eq!(amount(2.25), "2.2");
    }

    #[test]
    fn the_session_id_column_is_found_by_name() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(id_column(&names(&["user_name", "PID", "query"])), 1);
        assert_eq!(id_column(&names(&["login", "session_id"])), 1);
        assert_eq!(id_column(&names(&["a", "b"])), 0);
    }
}
