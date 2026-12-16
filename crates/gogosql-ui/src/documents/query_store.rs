//! SQL Server's Query Store as its own document: regressed queries,
//! top resource consumers by a chosen metric, and forced plans. Picking a query lists its plans
//! with their runtime statistics; a plan can be shown (the stored showplan XML, read by the same
//! parser as an estimated plan) and forced or unforced (`sp_query_store_force_plan` /
//! `sp_query_store_unforce_plan`), never on a read-only connection.

use super::{Document, DocumentId};
use crate::i18n::{t, tf};
use crate::icons;
use crate::results::plan::PlanView;
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use crate::workbench::{self, Engine, query};
use egui::{Id, RichText, Ui};
use egui_extras::{Column, TableBuilder};
use gogosql_abstractions::{ExecutionPlan, StatementResult};
use gogosql_data::Session;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum View {
    Regressed,
    TopConsumers,
    Forced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Metric {
    Duration,
    Cpu,
    LogicalReads,
    Executions,
}

impl Metric {
    const ALL: [Metric; 4] = [
        Metric::Duration,
        Metric::Cpu,
        Metric::LogicalReads,
        Metric::Executions,
    ];

    fn key(self) -> &'static str {
        match self {
            Metric::Duration => "QueryStore_MetricDuration",
            Metric::Cpu => "QueryStore_MetricCpu",
            Metric::LogicalReads => "QueryStore_MetricReads",
            Metric::Executions => "QueryStore_MetricExecutions",
        }
    }

    /// The total the list is ordered by, over runtime-stats rows `rs`.
    fn total(self) -> &'static str {
        match self {
            Metric::Duration => "SUM(rs.avg_duration * rs.count_executions) / 1000.0",
            Metric::Cpu => "SUM(rs.avg_cpu_time * rs.count_executions) / 1000.0",
            Metric::LogicalReads => "SUM(rs.avg_logical_io_reads * rs.count_executions)",
            Metric::Executions => "SUM(rs.count_executions)",
        }
    }
}

/// The list's SQL. Every list has `query_id` first and, where it is about one plan, `plan_id`.
pub fn list_sql(view: View, metric: Metric, hours: u32) -> String {
    let since = format!("DATEADD(HOUR, -{hours}, SYSUTCDATETIME())");
    match view {
        View::Regressed => format!(
            "WITH recent AS (SELECT p.query_id, p.plan_id, AVG(rs.avg_duration) AS avg_duration \
             FROM sys.query_store_plan p JOIN sys.query_store_runtime_stats rs ON rs.plan_id = p.plan_id \
             JOIN sys.query_store_runtime_stats_interval i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id \
             WHERE i.start_time >= {since} GROUP BY p.query_id, p.plan_id), \
             history AS (SELECT p.query_id, p.plan_id, AVG(rs.avg_duration) AS avg_duration \
             FROM sys.query_store_plan p JOIN sys.query_store_runtime_stats rs ON rs.plan_id = p.plan_id \
             JOIN sys.query_store_runtime_stats_interval i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id \
             WHERE i.start_time < {since} GROUP BY p.query_id, p.plan_id) \
             SELECT TOP 100 r.query_id, r.plan_id AS recent_plan_id, h.plan_id AS historic_plan_id, \
             CAST(h.avg_duration / 1000.0 AS decimal(18,2)) AS historic_avg_ms, \
             CAST(r.avg_duration / 1000.0 AS decimal(18,2)) AS recent_avg_ms, \
             CAST(r.avg_duration / NULLIF(h.avg_duration, 0) AS decimal(18,2)) AS regression, \
             SUBSTRING(qt.query_sql_text, 1, 300) AS query_text \
             FROM recent r JOIN history h ON h.query_id = r.query_id AND h.plan_id <> r.plan_id \
             JOIN sys.query_store_query q ON q.query_id = r.query_id \
             JOIN sys.query_store_query_text qt ON qt.query_text_id = q.query_text_id \
             WHERE r.avg_duration > h.avg_duration ORDER BY regression DESC"
        ),
        View::TopConsumers => format!(
            "SELECT TOP 50 q.query_id, CAST({total} AS decimal(18,1)) AS total, SUM(rs.count_executions) AS executions, \
             COUNT(DISTINCT p.plan_id) AS plans, OBJECT_NAME(q.object_id) AS object_name, \
             SUBSTRING(qt.query_sql_text, 1, 300) AS query_text \
             FROM sys.query_store_query q JOIN sys.query_store_query_text qt ON qt.query_text_id = q.query_text_id \
             JOIN sys.query_store_plan p ON p.query_id = q.query_id \
             JOIN sys.query_store_runtime_stats rs ON rs.plan_id = p.plan_id \
             JOIN sys.query_store_runtime_stats_interval i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id \
             WHERE i.start_time >= {since} \
             GROUP BY q.query_id, q.object_id, qt.query_sql_text ORDER BY total DESC",
            total = metric.total()
        ),
        View::Forced => "SELECT p.query_id, p.plan_id, p.force_failure_count, p.last_force_failure_reason_desc, \
             p.plan_forcing_type_desc, p.last_execution_time, SUBSTRING(qt.query_sql_text, 1, 300) AS query_text \
             FROM sys.query_store_plan p JOIN sys.query_store_query q ON q.query_id = p.query_id \
             JOIN sys.query_store_query_text qt ON qt.query_text_id = q.query_text_id \
             WHERE p.is_forced_plan = 1 ORDER BY p.query_id"
            .to_string(),
    }
}

/// The plans of one query with their statistics.
pub fn plans_sql(query_id: i64) -> String {
    format!(
        "SELECT p.plan_id, p.is_forced_plan, SUM(rs.count_executions) AS executions, \
         CAST(AVG(rs.avg_duration) / 1000.0 AS decimal(18,2)) AS avg_duration_ms, \
         CAST(AVG(rs.avg_cpu_time) / 1000.0 AS decimal(18,2)) AS avg_cpu_ms, \
         CAST(AVG(rs.avg_logical_io_reads) AS decimal(18,1)) AS avg_reads, \
         MAX(rs.last_execution_time) AS last_execution \
         FROM sys.query_store_plan p LEFT JOIN sys.query_store_runtime_stats rs ON rs.plan_id = p.plan_id \
         WHERE p.query_id = {query_id} GROUP BY p.plan_id, p.is_forced_plan ORDER BY avg_duration_ms"
    )
}

#[derive(Default)]
struct Table {
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
}

impl Table {
    fn from(results: Vec<StatementResult>) -> Result<Self, String> {
        Ok(match query::first_result_set(results)? {
            Some(set) => Table {
                columns: set.columns.iter().map(|c| c.name.clone()).collect(),
                rows: set
                    .rows
                    .rows
                    .iter()
                    .map(|r| r.iter().map(crate::results::copy::display).collect())
                    .collect(),
            },
            None => Table::default(),
        })
    }

    fn column(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.eq_ignore_ascii_case(name))
    }

    fn number(&self, row: usize, name: &str) -> Option<i64> {
        self.rows
            .get(row)?
            .get(self.column(name)?)?
            .trim()
            .parse()
            .ok()
    }

    /// Draws the rows; returns the clicked row.
    fn show(&self, ui: &mut Ui, salt: Id, selected: Option<usize>) -> Option<usize> {
        let mut clicked = None;
        let mut builder = TableBuilder::new(ui)
            .id_salt(salt)
            .striped(true)
            .sense(egui::Sense::click())
            .auto_shrink([false, true]);
        for _ in 0..self.columns.len().saturating_sub(1) {
            builder = builder.column(Column::auto().at_least(60.0).resizable(true));
        }
        builder
            .column(Column::remainder().at_least(120.0))
            .header(20.0, |mut h| {
                for c in &self.columns {
                    h.col(|ui| {
                        crate::widgets::header_band(ui);
                        ui.strong(c);
                    });
                }
            })
            .body(|body| {
                body.rows(20.0, self.rows.len(), |mut row| {
                    let i = row.index();
                    row.set_selected(selected == Some(i));
                    for cell in &self.rows[i] {
                        row.col(|ui| {
                            ui.add(egui::Label::new(cell).truncate().selectable(false));
                        });
                    }
                    if row.response().clicked() {
                        clicked = Some(i);
                    }
                });
            });
        clicked
    }
}

#[derive(Clone, Copy)]
enum Action {
    Force(i64, i64),
    Unforce(i64, i64),
}

pub struct QueryStoreDocument {
    id: DocumentId,
    session: Option<Arc<Session>>,
    view: View,
    metric: Metric,
    hours: u32,
    list: Table,
    list_pending: Option<Pending<Vec<StatementResult>>>,
    selected: Option<usize>,
    query_id: Option<i64>,
    plans: Table,
    plans_pending: Option<Pending<Vec<StatementResult>>>,
    plan_selected: Option<usize>,
    plan_pending: Option<Pending<Vec<StatementResult>>>,
    plan: Option<PlanView>,
    action_pending: Option<Pending<Vec<StatementResult>>>,
    error: Option<String>,
    status: Option<String>,
    started: bool,
    /// A force / unforce waiting for the user's confirmation, the session it was asked on, and
    /// the flag the dialog raises.
    confirming: Option<(Action, uuid::Uuid, Arc<std::sync::atomic::AtomicBool>)>,
}

impl QueryStoreDocument {
    pub fn new(id: DocumentId, session: Option<Arc<Session>>) -> Self {
        Self {
            id,
            session: session.filter(|s| workbench::engine_of(s) == Engine::SqlServer),
            view: View::Regressed,
            metric: Metric::Duration,
            hours: 24,
            list: Table::default(),
            list_pending: None,
            selected: None,
            query_id: None,
            plans: Table::default(),
            plans_pending: None,
            plan_selected: None,
            plan_pending: None,
            plan: None,
            action_pending: None,
            error: None,
            status: None,
            started: false,
            confirming: None,
        }
    }

    /// Reopens with the view, metric and window a work session kept.
    pub fn with_settings(mut self, view: View, metric: Metric, hours: u32) -> Self {
        self.view = view;
        self.metric = metric;
        self.hours = hours.clamp(1, 24 * 90);
        self
    }

    fn open_session(&self) -> Option<Arc<Session>> {
        self.session.clone().filter(|s| s.is_open())
    }

    fn refresh(&mut self, state: &AppState) {
        let Some(session) = self.open_session() else {
            return;
        };
        // The plans and the plan being read belong to the list being replaced: they stop
        // rather than arrive under the new one.
        for p in [
            self.list_pending.take(),
            self.plans_pending.take(),
            self.plan_pending.take(),
        ]
        .into_iter()
        .flatten()
        {
            p.cancel();
        }
        self.error = None;
        self.status = None;
        self.selected = None;
        self.plan_selected = None;
        self.query_id = None;
        self.plans = Table::default();
        self.plan = None;
        let sql = list_sql(self.view, self.metric, self.hours);
        self.list_pending = Some(query::run(state, session, &sql, 1000, "QueryStore_Reading"));
    }

    fn load_plans(&mut self, state: &AppState, query_id: i64) {
        self.error = None;
        let Some(session) = self.open_session() else {
            return;
        };
        // The reads started for the query picked before stop: their plans list (or plan)
        // would otherwise land under this one.
        for p in [self.plans_pending.take(), self.plan_pending.take()]
            .into_iter()
            .flatten()
        {
            p.cancel();
        }
        self.query_id = Some(query_id);
        self.plan_selected = None;
        self.plan = None;
        self.plans_pending = Some(query::run(
            state,
            session,
            &plans_sql(query_id),
            1000,
            "QueryStore_Reading",
        ));
    }

    fn load_plan(&mut self, state: &AppState, plan_id: i64) {
        self.error = None;
        let Some(session) = self.open_session() else {
            return;
        };
        let sql = format!(
            "SELECT CAST(query_plan AS nvarchar(max)) AS query_plan FROM sys.query_store_plan WHERE plan_id = {plan_id}"
        );
        if let Some(previous) = self.plan_pending.take() {
            previous.cancel();
        }
        self.plan_pending = Some(query::run(state, session, &sql, 1, "QueryStore_Reading"));
    }

    /// Asks before forcing or unforcing a plan; on a Production connection the user must also
    /// tick that the change affects production.
    fn ask(&mut self, state: &mut AppState, action: Action) {
        let Some(session) = self.open_session() else {
            return;
        };
        let descriptor = session.descriptor();
        // The name every other part of the app shows for the connection.
        let name = crate::workspace::connection_name(descriptor);
        let (key, q, p) = match action {
            Action::Force(q, p) => ("QueryStore_ConfirmForce", q, p),
            Action::Unforce(q, p) => ("QueryStore_ConfirmUnforce", q, p),
        };
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut confirmation = crate::overlays::confirmation::Confirmation::new(
            t("QueryStore_ConfirmTitle"),
            tf(key, &[&p, &q, &name]),
            t(match action {
                Action::Force(..) => "QueryStore_Force",
                Action::Unforce(..) => "QueryStore_Unforce",
            }),
            Vec::new(),
        )
        .signal(flag.clone());
        if descriptor.environment == gogosql_abstractions::ConnectionEnvironment::Production {
            confirmation = confirmation.acknowledge(tf("QueryStore_ConfirmProduction", &[&name]));
        }
        self.confirming = Some((action, session.id(), flag));
        state.send(crate::commands::AppCommand::ShowConfirmation(Box::new(
            confirmation,
        )));
    }

    /// Runs a confirmed force / unforce, only on the session it was confirmed for: the ids
    /// belong to that server's Query Store.
    fn act(&mut self, state: &AppState, action: Action, asked_on: uuid::Uuid) {
        self.error = None;
        let Some(session) = self.open_session() else {
            return;
        };
        if session.id() != asked_on {
            self.error = Some(t("QueryStore_ConnectionChanged").to_string());
            return;
        }
        let sql = match action {
            Action::Force(q, p) => {
                format!("EXEC sys.sp_query_store_force_plan @query_id = {q}, @plan_id = {p}")
            }
            Action::Unforce(q, p) => {
                format!("EXEC sys.sp_query_store_unforce_plan @query_id = {q}, @plan_id = {p}")
            }
        };
        self.action_pending = Some(query::run(state, session, &sql, 1, "QueryStore_Forcing"));
    }

    fn poll(&mut self, state: &AppState) {
        if let Some(outcome) = self.list_pending.as_ref().and_then(|p| p.poll()) {
            self.list_pending = None;
            match outcome
                .map_err(|e| query::failure_text(&e))
                .and_then(Table::from)
            {
                Ok(table) => self.list = table,
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(outcome) = self.plans_pending.as_ref().and_then(|p| p.poll()) {
            self.plans_pending = None;
            match outcome
                .map_err(|e| query::failure_text(&e))
                .and_then(Table::from)
            {
                Ok(table) => self.plans = table,
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(outcome) = self.plan_pending.as_ref().and_then(|p| p.poll()) {
            self.plan_pending = None;
            match outcome
                .map_err(|e| query::failure_text(&e))
                .and_then(query::first_result_set)
            {
                Ok(Some(set)) => {
                    let xml = set
                        .rows
                        .rows
                        .first()
                        .and_then(|r| r.first())
                        .map(crate::results::copy::display)
                        .unwrap_or_default();
                    match gogosql_provider_sqlserver::plan::parse_showplan(&xml) {
                        Ok(roots) => {
                            let plan = ExecutionPlan {
                                text: gogosql_provider_sqlserver::plan::render(&roots),
                                roots,
                                is_estimated: true,
                                native: Some(xml),
                                ..Default::default()
                            };
                            self.plan = Some(PlanView::new(plan, String::new()));
                        }
                        Err(e) => self.error = Some(e.to_string()),
                    }
                }
                Ok(None) => self.error = Some(t("QueryStore_NoPlan").to_string()),
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(outcome) = self.action_pending.as_ref().and_then(|p| p.poll()) {
            self.action_pending = None;
            let failed = match outcome {
                Err(e) => Some(query::failure_text(&e)),
                Ok(results) => results.into_iter().find_map(|r| match r {
                    StatementResult::Error { error, .. } => {
                        Some(crate::results::cards::error_text(&error))
                    }
                    _ => None,
                }),
            };
            match failed {
                Some(e) => self.error = Some(e),
                None => {
                    self.status = Some(t("QueryStore_Done").to_string());
                    if let Some(q) = self.query_id {
                        self.load_plans(state, q);
                    }
                    if self.view == View::Forced {
                        self.refresh(state);
                    }
                }
            }
        }
    }

    fn busy(&self) -> bool {
        self.list_pending.is_some()
            || self.plans_pending.is_some()
            || self.plan_pending.is_some()
            || self.action_pending.is_some()
    }
}

impl Document for QueryStoreDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn title(&self) -> String {
        t("QueryStore_Title").to_string()
    }

    fn hash_title(&self, _h: &mut dyn std::hash::Hasher) {
        // A fixed localized caption: only the language changes it.
    }

    fn icon(&self) -> &'static str {
        egui_phosphor::regular::VAULT
    }

    fn session(&self) -> Option<Arc<Session>> {
        self.session.clone()
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        let session = self.session.as_ref()?;
        Some(super::snapshot::DocumentSnapshot::QueryStore {
            connection_id: super::connection_id(session),
            database: super::database_of(session),
            view: self.view,
            metric: self.metric,
            hours: self.hours,
        })
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        self.poll(state);
        if self.busy() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        if !self.started && self.open_session().is_some() {
            self.started = true;
            self.refresh(state);
        }
        let read_only = self
            .session
            .as_ref()
            .is_none_or(|s| s.descriptor().is_read_only);
        let mut refresh = false;
        widgets::toolbar(ui, |ui| {
            let label = match &self.session {
                Some(s) => format!(
                    "{}  {}",
                    icons::DATABASE,
                    crate::workspace::connection_name(s.descriptor())
                ),
                None => format!("{}  {}", icons::DISCONNECT, t("Editor_NoConnection")),
            };
            let named = egui::ComboBox::from_id_salt(("qs_session", self.id))
                .selected_text(label)
                .width(200.0)
                .show_ui(ui, |ui| {
                    for s in state
                        .sessions()
                        .iter()
                        .filter(|&s| workbench::engine_of(s) == Engine::SqlServer)
                        .cloned()
                    {
                        if ui
                            .selectable_label(
                                false,
                                crate::workspace::connection_name(s.descriptor()),
                            )
                            .clicked()
                        {
                            self.session = Some(s);
                            // A pending confirmation was for the other server's ids.
                            self.confirming = None;
                            refresh = true;
                        }
                    }
                });
            crate::widgets::name_combo(&named.response, t("Explorer_ConnectionPicker"));
            widgets::toolbar_separator(ui);
            for (v, key) in [
                (View::Regressed, "QueryStore_Regressed"),
                (View::TopConsumers, "QueryStore_TopConsumers"),
                (View::Forced, "QueryStore_Forced"),
            ] {
                if ui.selectable_label(self.view == v, t(key)).clicked() && self.view != v {
                    self.view = v;
                    refresh = true;
                }
            }
            if self.view == View::TopConsumers {
                let named = egui::ComboBox::from_id_salt(("qs_metric", self.id))
                    .selected_text(t(self.metric.key()))
                    .show_ui(ui, |ui| {
                        for m in Metric::ALL {
                            if ui.selectable_label(self.metric == m, t(m.key())).clicked() {
                                self.metric = m;
                                refresh = true;
                            }
                        }
                    });
                crate::widgets::name_combo(&named.response, t("A11y_Metric"));
            }
            if self.view != View::Forced {
                let label = ui.label(t("QueryStore_Hours"));
                refresh |= ui
                    .add(egui::DragValue::new(&mut self.hours).range(1..=24 * 90))
                    .labelled_by(label.id)
                    .lost_focus();
            }
            if ui
                .add(IconButton::new(icons::REFRESH, t("Metadata_Refresh")))
                .clicked()
            {
                refresh = true;
            }
            if self.busy() {
                widgets::indeterminate_bar(ui, 60.0, 4.0);
            }
        });
        if refresh {
            self.refresh(state);
        }
        if self.session.is_none() {
            widgets::placeholder(ui, t("QueryStore_NoSqlServer"));
            return;
        }
        if let Some(e) = &self.error {
            ui.colored_label(p.danger, format!("{}  {e}", icons::ERROR));
        }
        if let Some(s) = &self.status {
            ui.label(RichText::new(s).color(p.ink_muted));
        }
        // The plan of the chosen plan row, at the bottom.
        if let Some(view) = &mut self.plan {
            egui::Panel::bottom(Id::unique(("qs_plan", self.id)))
                .resizable(true)
                .default_size(320.0)
                .show(ui, |ui| {
                    if let Some(sql) = view.show(ui, state) {
                        state.send(crate::commands::AppCommand::NewQuery(
                            crate::commands::EditorRequest {
                                session: self.session.clone(),
                                sql: Some(sql),
                                title: None,
                                run: false,
                                path: None,
                            },
                        ));
                    }
                });
        }
        // The plans of the chosen query, with the force / unforce actions.
        let mut load_plan = None;
        let mut action = None;
        if let Some(query_id) = self.query_id {
            egui::Panel::bottom(Id::unique(("qs_plans", self.id)))
                .resizable(true)
                .default_size(180.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.strong(tf("QueryStore_PlansOf", &[&query_id.to_string()]));
                        let plan = self
                            .plan_selected
                            .and_then(|r| Some((r, self.plans.number(r, "plan_id")?)));
                        if let Some((row, plan_id)) = plan {
                            let forced = self.plans.number(row, "is_forced_plan").unwrap_or(0) != 0
                                || self.plans.rows[row]
                                    .get(self.plans.column("is_forced_plan").unwrap_or(usize::MAX))
                                    .is_some_and(|v| v.eq_ignore_ascii_case("true"));
                            if ui
                                .button(format!("{}  {}", icons::EXPLAIN, t("QueryStore_ShowPlan")))
                                .clicked()
                            {
                                load_plan = Some(plan_id);
                            }
                            let force = ui
                                .add_enabled(
                                    !read_only && !forced,
                                    egui::Button::new(format!(
                                        "{}  {}",
                                        egui_phosphor::regular::PUSH_PIN,
                                        t("QueryStore_Force")
                                    )),
                                )
                                .on_disabled_hover_text(if read_only {
                                    t("QueryStore_ReadOnly")
                                } else {
                                    t("QueryStore_AlreadyForced")
                                });
                            if force.clicked() {
                                action = Some(Action::Force(query_id, plan_id));
                            }
                            let unforce = ui
                                .add_enabled(
                                    !read_only && forced,
                                    egui::Button::new(format!(
                                        "{}  {}",
                                        egui_phosphor::regular::PUSH_PIN_SLASH,
                                        t("QueryStore_Unforce")
                                    )),
                                )
                                .on_disabled_hover_text(if read_only {
                                    t("QueryStore_ReadOnly")
                                } else {
                                    t("QueryStore_NotForced")
                                });
                            if unforce.clicked() {
                                action = Some(Action::Unforce(query_id, plan_id));
                            }
                        }
                    });
                    if let Some(row) = self.plans.show(
                        ui,
                        Id::unique(("qs_plans_table", self.id)),
                        self.plan_selected,
                    ) {
                        self.plan_selected = Some(row);
                    }
                });
        }
        if let Some(plan_id) = load_plan {
            self.load_plan(state, plan_id);
        }
        if let Some(action) = action {
            self.ask(state, action);
        }
        if let Some((action, asked_on, flag)) = &self.confirming
            && flag.load(std::sync::atomic::Ordering::SeqCst)
        {
            let (action, asked_on) = (*action, *asked_on);
            self.confirming = None;
            self.status = None;
            self.act(state, action, asked_on);
        }
        egui::CentralPanel::no_frame().show(ui, |ui| {
            if self.list.rows.is_empty() {
                if self.list_pending.is_some() {
                    widgets::placeholder(ui, t("Metadata_Loading"));
                } else {
                    widgets::placeholder(ui, t("QueryStore_Empty"));
                }
                return;
            }
            if let Some(row) = self
                .list
                .show(ui, Id::unique(("qs_list", self.id)), self.selected)
            {
                self.selected = Some(row);
                if let Some(q) = self.list.number(row, "query_id") {
                    self.load_plans(state, q);
                }
            }
        });
    }

    fn on_close(&mut self, _state: &mut AppState) {
        for p in [&self.list_pending, &self.plans_pending, &self.plan_pending]
            .into_iter()
            .flatten()
        {
            p.cancel();
        }
    }

    fn on_session_closed(&mut self, session_id: uuid::Uuid) {
        if self.session.as_ref().is_some_and(|s| s.id() == session_id) {
            self.session = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_start_with_the_query_id() {
        for v in [View::Regressed, View::TopConsumers, View::Forced] {
            for m in Metric::ALL {
                let sql = list_sql(v, m, 24);
                assert!(sql.contains("query_id"), "{sql}");
            }
        }
        assert!(plans_sql(7).contains("p.query_id = 7"));
    }
}
