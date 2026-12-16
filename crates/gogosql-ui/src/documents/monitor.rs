//! Monitors: one query run on several connections at once, the results side by side with what
//! differs from the first connection highlighted, refreshed by hand or every N seconds. Useful to
//! watch the same figure on primary and replica, test and production, or every shard.
//!
//! **Observer**-style polling: each connection's run is a background task the document polls
//! once per frame; the differences are computed once when a result arrives (never per frame).

use super::{Document, DocumentId, DocumentStatus};
use crate::i18n::{t, tf};
use crate::icons;
use crate::results::copy::display;
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use crate::workbench::query;
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use gogosql_abstractions::{ResultSet, StatementResult};
use gogosql_data::Session;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Rows read per connection.
const MONITOR_ROWS: usize = 1000;
use super::dashboard::{EVERY, refresh_label};

/// What differs in one result compared with the baseline (the first connection's).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Differences {
    /// Cells (row, column) of this result whose value differs from the baseline's.
    pub cells: HashSet<(usize, usize)>,
    /// Rows of this result the baseline does not have.
    pub extra_rows: HashSet<usize>,
    /// Rows of the baseline this result does not have.
    pub missing_rows: usize,
    /// Columns of this result the baseline does not have.
    pub extra_columns: HashSet<usize>,
}

impl Differences {
    pub fn count(&self) -> usize {
        self.cells.len() + self.extra_rows.len() + self.missing_rows + self.extra_columns.len()
    }
}

/// Compares `other` with `base`: columns are matched by name (case ignored); rows by position,
/// or, with `by_key`, by the value of their first column (the order then does not matter;
/// rows sharing a key are paired in the order they come, each base row used once).
pub fn differences(base: &ResultSet, other: &ResultSet, by_key: bool) -> Differences {
    let mut out = Differences::default();
    let column_in_base: Vec<Option<usize>> = other
        .columns
        .iter()
        .map(|c| {
            base.columns
                .iter()
                .position(|b| b.name.eq_ignore_ascii_case(&c.name))
        })
        .collect();
    for (i, c) in column_in_base.iter().enumerate() {
        if c.is_none() {
            out.extra_columns.insert(i);
        }
    }
    let base_rows = &base.rows.rows;
    let other_rows = &other.rows.rows;
    // Full values, never the grid's display text: that one cuts binary values short and shows
    // NULL and '' alike, and the monitor exists to tell such values apart.
    let text = |v: &gogosql_abstractions::Value| v.to_invariant_string();
    let key = |row: &[gogosql_abstractions::Value]| row.first().and_then(text);
    let mut index: HashMap<Option<String>, VecDeque<usize>> = HashMap::new();
    if by_key {
        for (i, r) in base_rows.iter().enumerate() {
            index.entry(key(r)).or_default().push_back(i);
        }
    }
    let mut matched = 0;
    for (r, row) in other_rows.iter().enumerate() {
        let base_row = if by_key {
            index
                .get_mut(&key(row))
                .and_then(VecDeque::pop_front)
                .map(|i| &base_rows[i])
        } else {
            base_rows.get(r)
        };
        let Some(base_row) = base_row else {
            out.extra_rows.insert(r);
            continue;
        };
        matched += 1;
        for (c, value) in row.iter().enumerate() {
            if let Some(Some(bc)) = column_in_base.get(c)
                && base_row.get(*bc).map(text) != Some(text(value))
            {
                out.cells.insert((r, c));
            }
        }
    }
    out.missing_rows = base_rows.len().saturating_sub(matched);
    out
}

/// One connection's column of the monitor.
struct Lane {
    session: Arc<Session>,
    pending: Option<Pending<Vec<StatementResult>>>,
    result: Option<ResultSet>,
    error: Option<String>,
    refreshed: Option<chrono::DateTime<chrono::Local>>,
    /// Against the baseline; `None` for the baseline itself or before both have results.
    diff: Option<Differences>,
    /// The result's cells formatted once when it arrives, never per frame.
    cells: Vec<Vec<String>>,
}

pub struct MonitorDocument {
    id: DocumentId,
    sql: String,
    lanes: Vec<Lane>,
    refresh_seconds: u64,
    /// The timer and its stops (paused, waiting for a confirmation, refused).
    auto: query::AutoRefresh,
    by_key: bool,
    last_run: Option<Instant>,
    /// Saved connections a restored monitor still waits for, in lane order; their lanes join
    /// once they open (checked at most once a second).
    awaiting: Vec<uuid::Uuid>,
    awaiting_checked: Option<Instant>,
}

impl MonitorDocument {
    /// A monitor over `session` (more connections are added from the toolbar).
    pub fn new(id: DocumentId, session: Option<Arc<Session>>) -> Self {
        Self {
            id,
            sql: String::new(),
            lanes: session.into_iter().map(Self::lane).collect(),
            refresh_seconds: 0,
            auto: query::AutoRefresh::default(),
            by_key: false,
            last_run: None,
            awaiting: Vec::new(),
            awaiting_checked: None,
        }
    }

    /// A monitor restored from a work session: the query, the connections (opened as they
    /// connect), the refresh interval and the matching rule.
    pub fn restored(
        id: DocumentId,
        sql: String,
        connection_ids: Vec<uuid::Uuid>,
        refresh_seconds: u64,
        by_key: bool,
    ) -> Self {
        let mut doc = Self::new(id, None);
        doc.sql = sql;
        doc.awaiting = connection_ids;
        doc.refresh_seconds = super::dashboard::known_interval(refresh_seconds);
        doc.by_key = by_key;
        doc
    }

    /// Adds the lanes of awaited connections that are open now, keeping the saved order.
    fn join_awaiting(&mut self, state: &AppState) {
        if self.awaiting.is_empty()
            || self
                .awaiting_checked
                .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.awaiting_checked = Some(Instant::now());
        let open = state.sessions();
        let before = self.lanes.len();
        self.awaiting.retain(|wanted| {
            match open
                .iter()
                .find(|s| s.descriptor().id == *wanted && s.is_open())
            {
                Some(s) => {
                    self.lanes.push(Self::lane(s.clone()));
                    false
                }
                None => true,
            }
        });
        if self.lanes.len() != before {
            self.compare();
        }
    }

    fn lane(session: Arc<Session>) -> Lane {
        Lane {
            session,
            pending: None,
            result: None,
            error: None,
            refreshed: None,
            diff: None,
            cells: Vec::new(),
        }
    }

    /// Runs the query on every connection, once the safety rules of all of them let it
    /// (one confirmation for the lanes that ask; a refusal on any lane runs none).
    fn run_all(&mut self, state: &mut AppState, tick: bool) {
        self.last_run = Some(Instant::now());
        if self.sql.trim().is_empty() {
            return;
        }
        let mut lanes = Vec::new();
        let mut runs = Vec::new();
        for (i, lane) in self.lanes.iter_mut().enumerate() {
            if lane.pending.is_some() {
                continue;
            }
            if !lane.session.is_open() {
                lane.error = Some(t("Execution_NoConnection").to_string());
                continue;
            }
            lanes.push(i);
            runs.push(query::UserRun::new(lane.session.clone(), &self.sql));
        }
        if runs.is_empty() {
            return;
        }
        // Refused or waiting for the user: the timer holds, so no tick asks again.
        if self.auto.review(state, &runs, self.id, tick) != crate::workspace::safety::Verdict::Run {
            return;
        }
        for (i, run) in lanes.into_iter().zip(runs) {
            self.lanes[i].pending = Some(run.start(state, MONITOR_ROWS, "Monitor_Running"));
        }
    }

    fn poll(&mut self) {
        let mut arrived = false;
        for lane in &mut self.lanes {
            let Some(outcome) = lane.pending.as_ref().and_then(|p| p.poll()) else {
                continue;
            };
            lane.pending = None;
            lane.refreshed = Some(chrono::Local::now());
            arrived = true;
            match outcome
                .map_err(|e| query::failure_text(&e))
                .and_then(query::first_result_set)
            {
                Ok(set) => {
                    lane.cells = set
                        .as_ref()
                        .map(|s| {
                            s.rows
                                .rows
                                .iter()
                                .map(|r| r.iter().map(display).collect())
                                .collect()
                        })
                        .unwrap_or_default();
                    lane.result = set;
                    lane.error = None;
                }
                Err(e) => {
                    lane.result = None;
                    lane.cells = Vec::new();
                    lane.error = Some(e);
                }
            }
        }
        if arrived {
            self.compare();
        }
    }

    /// Recomputes every lane's differences against the first lane.
    fn compare(&mut self) {
        let Some((first, rest)) = self.lanes.split_first_mut() else {
            return;
        };
        first.diff = None;
        for lane in rest {
            lane.diff = match (&first.result, &lane.result) {
                (Some(base), Some(other)) => Some(differences(base, other, self.by_key)),
                _ => None,
            };
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, state: &mut AppState) {
        let mut run = false;
        widgets::toolbar(ui, |ui| {
            let open = state.sessions();
            ui.menu_button(
                format!(
                    "{}  {}",
                    icons::DATABASE,
                    tf("Monitor_Connections", &[&self.lanes.len()])
                ),
                |ui| {
                    if open.is_empty() {
                        ui.label(t("Editor_NoConnection"));
                    }
                    for s in open.iter() {
                        let mut on = self.lanes.iter().any(|l| l.session.id() == s.id());
                        let name = crate::workspace::connection_name(s.descriptor());
                        if ui.checkbox(&mut on, name).changed() {
                            if on {
                                self.lanes.push(Self::lane(s.clone()));
                            } else {
                                self.lanes.retain(|l| l.session.id() != s.id());
                            }
                            run = true;
                        }
                    }
                },
            );
            widgets::toolbar_separator(ui);
            if ui
                .add(IconButton::new(icons::PLAY, t("Monitor_Run")))
                .clicked()
            {
                run = true;
            }
            ui.label(t("Dashboard_Every"));
            let mut secs = self.refresh_seconds;
            widgets::combo(
                ui,
                ("monitor_every", self.id),
                t("Dashboard_Every"),
                &mut secs,
                &EVERY,
                80.0,
                |s| refresh_label(*s),
            );
            if secs != self.refresh_seconds {
                self.auto.restart();
            }
            self.refresh_seconds = secs;
            if secs > 0 {
                let (icon, key) = if !self.auto.is_running() {
                    (icons::PLAY, "Dashboard_Resume")
                } else {
                    (icons::STOP, "Dashboard_Pause")
                };
                if ui.add(IconButton::new(icon, t(key))).clicked() {
                    self.auto.toggle();
                }
            }
            widgets::toolbar_separator(ui);
            if ui
                .checkbox(&mut self.by_key, t("Monitor_ByKey"))
                .on_hover_text(t("Monitor_ByKeyHint"))
                .changed()
            {
                self.compare();
            }
            if self.lanes.iter().any(|l| l.pending.is_some()) {
                widgets::indeterminate_bar(ui, 60.0, 4.0);
            }
        });
        if run {
            // A lane added or removed (the baseline among them) changes what every other lane
            // is compared with: the highlights follow at once, not when the next results come.
            self.compare();
            self.run_all(state, false);
        }
    }

    fn lane_ui(&self, ui: &mut Ui, i: usize, width: f32, p: &Palette) {
        let lane = &self.lanes[i];
        egui::Frame::new()
            .fill(p.surface_raised)
            .stroke(egui::Stroke::new(1.0, p.border))
            .corner_radius(8)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(crate::workspace::connection_name(lane.session.descriptor()))
                            .family(crate::theme::semibold_family()),
                    );
                    if let Some(at) = lane.refreshed {
                        ui.label(
                            RichText::new(at.format("%H:%M:%S").to_string())
                                .size(10.5)
                                .color(p.ink_muted),
                        );
                    }
                });
                let summary = if i == 0 {
                    RichText::new(t("Monitor_Baseline")).color(p.ink_muted)
                } else {
                    match &lane.diff {
                        Some(d) if d.count() == 0 => {
                            RichText::new(t("Monitor_Same")).color(p.success)
                        }
                        Some(d) => {
                            let mut text = tf("Monitor_Differences", &[&d.count()]);
                            if d.missing_rows > 0 {
                                text.push_str(&format!(
                                    "  ·  {}",
                                    tf("Monitor_Missing", &[&d.missing_rows])
                                ));
                            }
                            RichText::new(text).color(p.warning)
                        }
                        None => RichText::new(""),
                    }
                };
                ui.label(summary.size(12.0));
                if let Some(e) = &lane.error {
                    ui.add(egui::Label::new(RichText::new(e).color(p.danger).size(12.0)).wrap());
                    return;
                }
                let Some(set) = &lane.result else {
                    if lane.pending.is_some() {
                        widgets::hint(ui, t("Metadata_Loading"));
                    }
                    return;
                };
                let highlight = p.warning.gamma_multiply(0.35);
                let diff = lane.diff.as_ref();
                let changed = |r: usize, c: usize| {
                    diff.is_some_and(|d| {
                        d.extra_rows.contains(&r)
                            || d.cells.contains(&(r, c))
                            || d.extra_columns.contains(&c)
                    })
                };
                // Virtualized: only the rows on screen are laid out, from cells formatted once.
                ui.push_id(("monitor_lane", self.id, i), |ui| {
                    let height = ui.available_height().max(200.0);
                    let mut table = TableBuilder::new(ui)
                        .striped(true)
                        .resizable(true)
                        .max_scroll_height(height)
                        .auto_shrink([false, true]);
                    for _ in &set.columns {
                        table = table.column(Column::auto().at_least(60.0).clip(true));
                    }
                    table
                        .header(22.0, |mut header| {
                            for (c, col) in set.columns.iter().enumerate() {
                                header.col(|ui| {
                                    crate::widgets::header_band(ui);
                                    let mut text = RichText::new(&col.name).strong();
                                    if diff.is_some_and(|d| d.extra_columns.contains(&c)) {
                                        text = text.background_color(highlight);
                                    }
                                    ui.label(text);
                                });
                            }
                        })
                        .body(|body| {
                            body.rows(20.0, lane.cells.len(), |mut row| {
                                let r = row.index();
                                for (c, value) in lane.cells[r].iter().enumerate() {
                                    row.col(|ui| {
                                        let mut text = RichText::new(value).size(12.0);
                                        if changed(r, c) {
                                            text = text.background_color(highlight);
                                        }
                                        ui.label(text);
                                    });
                                }
                            });
                        });
                });
            });
    }
}

impl Document for MonitorDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn title(&self) -> String {
        t("Monitor_Title").to_string()
    }

    fn hash_title(&self, _h: &mut dyn std::hash::Hasher) {
        // A fixed localized caption: only the language changes it.
    }

    fn icon(&self) -> &'static str {
        egui_phosphor::regular::COLUMNS
    }

    fn session(&self) -> Option<Arc<Session>> {
        self.lanes.first().map(|l| l.session.clone())
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        let connection_ids = self
            .lanes
            .iter()
            .map(|l| super::connection_id(&l.session))
            .chain(self.awaiting.iter().copied())
            .collect();
        Some(super::snapshot::DocumentSnapshot::Monitor {
            sql: self.sql.clone(),
            connection_ids,
            refresh_seconds: self.refresh_seconds,
            by_key: self.by_key,
        })
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        self.join_awaiting(state);
        if !self.awaiting.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
        self.poll();
        if self.refresh_seconds > 0 && self.auto.is_running() {
            let every = Duration::from_secs(self.refresh_seconds);
            if self.last_run.is_none_or(|at| at.elapsed() >= every) {
                self.run_all(state, true);
            }
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        if self.lanes.iter().any(|l| l.pending.is_some()) {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        self.toolbar(ui, state);
        if self.refresh_seconds > 0 {
            self.auto.banner(ui);
        }
        let label = ui.label(
            RichText::new(t("Monitor_Query"))
                .size(12.0)
                .color(p.ink_muted),
        );
        ui.add(
            egui::TextEdit::multiline(&mut self.sql)
                .code_editor()
                .hint_text("SELECT count(*) AS sessions FROM …")
                .desired_rows(3)
                .desired_width(f32::INFINITY),
        )
        .labelled_by(label.id);
        // The run shortcuts (Execute, Execute current…) reach the monitor through the shell as
        // `AppCommand::Execute`, see [`Document::execute`].
        ui.add_space(6.0);
        if self.lanes.is_empty() {
            widgets::placeholder(ui, t("Monitor_PickConnections"));
            return;
        }
        let n = self.lanes.len() as f32;
        let width = ((ui.available_width() - 12.0 * n) / n).max(260.0);
        egui::ScrollArea::horizontal()
            .id_salt(("monitor_lanes", self.id))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    for i in 0..self.lanes.len() {
                        self.lane_ui(ui, i, width, p);
                    }
                });
            });
    }

    fn execute(&mut self, state: &mut AppState) -> bool {
        self.run_all(state, false);
        true
    }

    fn on_close(&mut self, _state: &mut AppState) {
        for lane in &self.lanes {
            if let Some(p) = &lane.pending {
                p.cancel();
            }
        }
    }

    fn status(&self) -> DocumentStatus {
        DocumentStatus::default()
    }

    fn on_session_closed(&mut self, session_id: uuid::Uuid) {
        self.lanes.retain(|l| l.session.id() != session_id);
        self.compare();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{ResultColumn, RowStore, StatementInfo, Value, ValueKind};

    #[test]
    fn full_values_are_compared_and_null_is_not_empty_text() {
        let long = |last: u8| {
            let mut b = vec![0u8; 100];
            b[99] = last;
            Value::Bytes(b)
        };
        let base = set(&["id", "v"], vec![vec![Value::Int(1), long(1)]]);
        let other = set(&["id", "v"], vec![vec![Value::Int(1), long(2)]]);
        assert!(differences(&base, &other, false).cells.contains(&(0, 1)));

        let base = set(&["id", "v"], vec![vec![Value::Int(1), Value::Null]]);
        let other = set(
            &["id", "v"],
            vec![vec![Value::Int(1), Value::Text(String::new())]],
        );
        assert!(differences(&base, &other, false).cells.contains(&(0, 1)));

        // By key, a NULL key and an empty-text key are two rows.
        let base = set(&["k"], vec![vec![Value::Null]]);
        let other = set(&["k"], vec![vec![Value::Text(String::new())]]);
        let d = differences(&base, &other, true);
        assert_eq!((d.extra_rows.len(), d.missing_rows), (1, 1));
    }

    fn set(columns: &[&str], rows: Vec<Vec<Value>>) -> ResultSet {
        ResultSet {
            statement: StatementInfo {
                index: 0,
                text: String::new(),
                start_offset: 0,
                length: 0,
                start_line: 1,
                kind: Default::default(),
            },
            elapsed: Duration::ZERO,
            result_set_index: 0,
            columns: columns
                .iter()
                .enumerate()
                .map(|(i, n)| ResultColumn {
                    ordinal: i,
                    name: (*n).into(),
                    engine_type_name: "t".into(),
                    kind: ValueKind::Text,
                    hidden: false,
                })
                .collect(),
            rows: Arc::new(RowStore {
                rows,
                is_truncated: false,
                cursor: None,
            }),
            identity: Default::default(),
        }
    }

    fn row(k: &str, v: i64) -> Vec<Value> {
        vec![Value::Text(k.into()), Value::Int(v)]
    }

    #[test]
    fn cells_rows_and_columns_that_differ_are_found() {
        let base = set(&["k", "v"], vec![row("a", 1), row("b", 2), row("c", 3)]);
        let same = set(&["K", "V"], vec![row("a", 1), row("b", 2), row("c", 3)]);
        assert_eq!(differences(&base, &same, false).count(), 0);
        let other = set(&["k", "v"], vec![row("a", 1), row("b", 5)]);
        let d = differences(&base, &other, false);
        assert_eq!(d.cells, HashSet::from([(1, 1)]));
        assert_eq!(d.missing_rows, 1);
        let wider = set(
            &["k", "v", "w"],
            vec![vec![Value::Text("a".into()), Value::Int(1), Value::Null]],
        );
        let d = differences(&base, &wider, false);
        assert_eq!(d.extra_columns, HashSet::from([2]));
        assert_eq!(d.missing_rows, 2);
    }

    #[test]
    fn duplicate_keys_pair_rows_in_order_and_count_what_is_missing() {
        let base = set(&["k", "v"], vec![row("a", 1), row("a", 2), row("b", 3)]);
        let same = set(&["k", "v"], vec![row("a", 1), row("a", 2), row("b", 3)]);
        assert_eq!(differences(&base, &same, true).count(), 0);
        let fewer = set(&["k", "v"], vec![row("a", 1), row("a", 2)]);
        let d = differences(&base, &fewer, true);
        assert!(d.cells.is_empty());
        assert_eq!(d.missing_rows, 1);
        let more = set(&["k", "v"], vec![row("a", 1), row("a", 2), row("a", 3)]);
        let d = differences(&base, &more, true);
        assert_eq!(d.extra_rows, HashSet::from([2]));
        assert_eq!(d.missing_rows, 1);
    }

    #[test]
    fn rows_can_be_matched_by_their_first_column() {
        let base = set(&["k", "v"], vec![row("a", 1), row("b", 2)]);
        let shuffled = set(&["k", "v"], vec![row("b", 2), row("a", 1), row("z", 9)]);
        let by_position = differences(&base, &shuffled, false);
        assert!(by_position.count() > 1);
        let by_key = differences(&base, &shuffled, true);
        assert!(by_key.cells.is_empty());
        assert_eq!(by_key.extra_rows, HashSet::from([2]));
        assert_eq!(by_key.missing_rows, 0);
    }
}
