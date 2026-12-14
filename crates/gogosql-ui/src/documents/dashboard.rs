//! Dashboards and periodic monitors: tiles each running a query on a connection and showing a chart, a small table
//! or one value; refreshed by hand or every N seconds, single values keeping a history drawn as
//! a sparkline (a monitor). Saved as JSON in the profile's `dashboards` folder.

use super::{Document, DocumentId, DocumentStatus};
use crate::i18n::{t, tf};
use crate::icons;
use crate::results::aggregates::number;
use crate::results::chart::{self, ChartState};
use crate::results::copy::display;
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use crate::workbench::query;
use egui::{Id, RichText, Ui, Vec2};
use gogosql_abstractions::{ResultSet, StatementResult};
use gogosql_data::Session;
use gogosql_sql::directives::ChartDirective;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A tile as saved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct TileSpec {
    pub title: String,
    pub sql: String,
    /// `chart`, `table`, `value`.
    pub view: String,
    /// A chart directive body (`line x=at y=sessions`).
    pub chart: String,
    /// Two columns wide.
    pub wide: bool,
    /// The saved connection to run on (its descriptor id); `None`: the dashboard's.
    pub connection: Option<uuid::Uuid>,
}

/// A dashboard as saved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct DashboardSpec {
    pub name: String,
    /// Seconds between refreshes; zero refreshes by hand only.
    pub refresh_seconds: u64,
    pub tiles: Vec<TileSpec>,
    /// Drop-down variables the tiles' SQL refers to as `${name}` or `:name`.
    pub variables: Vec<VariableSpec>,
    /// The saved connection the dashboard runs on (its descriptor id). When it closes the
    /// tiles say so and wait for it: they never move to another connection.
    pub connection: Option<uuid::Uuid>,
}

/// A dashboard variable: a drop-down list whose choice is written into every tile that names it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct VariableSpec {
    pub name: String,
    /// How the choice is written: `text` (a quoted literal), `number`, `raw` (as is).
    pub kind: String,
    /// Fixed choices; used when `query` is empty.
    pub values: Vec<String>,
    /// A query whose first column gives the choices (run on the dashboard's connection).
    pub query: String,
    /// The current choice (saved with the dashboard).
    pub selected: String,
}

/// A variable's choices as loaded.
#[derive(Default)]
struct VariableState {
    pending: Option<Pending<Vec<StatementResult>>>,
    options: Vec<String>,
    error: Option<String>,
    /// The tiles naming it run once its choices are in (it was just added or edited), whether
    /// or not the value changes: one refresh, never one on OK and another on load.
    refresh_on_load: bool,
}

/// The SQL of a tile with its variables written in. A parameter that is not a variable is left
/// as written; `Err(name)` names a variable used without a value chosen.
///
/// **Strategy** (GoF): each variable's `kind` picks how its value is rendered (literal, number,
/// raw SQL), through the same [`ParameterValue`](gogosql_sql::params::ParameterValue) the editor
/// uses.
pub fn expand_variables(
    sql: &str,
    variables: &[VariableSpec],
    dialect: Option<&dyn gogosql_sql::Dialect>,
) -> Result<String, String> {
    use gogosql_sql::params;
    let found = params::find(sql, dialect.map(|d| d.splitter_options()));
    if found.is_empty() {
        return Ok(sql.to_string());
    }
    let escape = |s: &str| match dialect {
        Some(d) => d.escape_literal(s),
        None => format!("'{}'", s.replace('\'', "''")),
    };
    let mut values = std::collections::HashMap::new();
    for name in params::distinct_names(&found) {
        let Some(v) = variables
            .iter()
            .find(|v| v.name.eq_ignore_ascii_case(&name))
        else {
            continue;
        };
        if v.selected.is_empty() && v.kind != "raw" {
            return Err(v.name.clone());
        }
        let value = params::ParameterValue {
            text: v.selected.clone(),
            kind: crate::workbench::param_prompt::kind_of(&v.kind),
        };
        let rendered = value.render(&escape).map_err(|_| v.name.clone())?;
        values.insert(name, rendered);
    }
    Ok(params::substitute(sql, &found, &values))
}

/// Whether a tile's SQL names the variable, read with the same lexical rules
/// [`expand_variables`] writes it with (the dialect's, where there is one).
fn uses_variable(sql: &str, name: &str, dialect: Option<&dyn gogosql_sql::Dialect>) -> bool {
    gogosql_sql::params::find(sql, dialect.map(|d| d.splitter_options()))
        .iter()
        .any(|p| p.name.eq_ignore_ascii_case(name))
}

pub fn dashboards_dir(user_data_dir: &Path) -> PathBuf {
    user_data_dir.join("dashboards")
}

/// The refresh choices of dashboards and monitors, in seconds (0: by hand).
pub const EVERY: [u64; 7] = [0, 2, 5, 10, 30, 60, 300];

/// A refresh choice as the drop-downs show it.
pub fn refresh_label(seconds: u64) -> String {
    if seconds == 0 {
        t("Dashboard_Manual").to_string()
    } else {
        tf("Common_SecondsShort", &[&seconds])
    }
}

/// A refresh interval read from a file or a work session, as one of [`EVERY`]: an unknown value
/// becomes "by hand" rather than a pace the drop-down cannot show.
pub fn known_interval(seconds: u64) -> u64 {
    if EVERY.contains(&seconds) { seconds } else { 0 }
}

/// How many rows a table tile shows.
const TABLE_ROWS: usize = 200;

/// How many points a value tile keeps.
const HISTORY: usize = 120;

#[derive(Default)]
struct TileState {
    pending: Option<Pending<Vec<StatementResult>>>,
    result: Option<ResultSet>,
    error: Option<String>,
    chart: Option<ChartState>,
    history: Vec<f64>,
    /// A table tile's first rows formatted once per result, not every frame.
    cells: Vec<Vec<String>>,
    refreshed: Option<chrono::DateTime<chrono::Local>>,
}

pub struct DashboardDocument {
    id: DocumentId,
    spec: DashboardSpec,
    path: Option<PathBuf>,
    saved: DashboardSpec,
    tiles: Vec<TileState>,
    session: Option<Arc<Session>>,
    /// The name of the dashboard's connection as last seen, for the "not connected" notice
    /// when it is not a saved connection.
    connection_label: Option<String>,
    last_refresh: Option<Instant>,
    editing: Option<(Option<usize>, TileSpec)>,
    /// The timer and its stops (paused, waiting for a confirmation, refused).
    auto: query::AutoRefresh,
    /// The first run after opening or picking a connection: it waits for the variables' choices,
    /// so the tiles run (and the safety rules ask) once.
    first_run: FirstRun,
    /// The tiles of the run waiting for the user's confirmation: accepting it runs these again
    /// ([`Document::execute`]), so the run let through is the one asked about.
    asked: Vec<usize>,
    variables: Vec<VariableState>,
    /// The variable being edited.
    editing_variable: Option<VariableEditor>,
    /// The file being written in the background, with the spec it holds.
    saving: Option<(Pending<PathBuf>, DashboardSpec)>,
}

/// Where the first run after opening (or picking a connection) is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FirstRun {
    /// The variables' choices are to be loaded.
    Load,
    /// They are loading; the tiles run once they are in.
    Waiting,
    Done,
}

impl DashboardDocument {
    pub fn new(id: DocumentId, spec: Option<DashboardSpec>) -> Self {
        let mut spec = spec.unwrap_or_else(|| DashboardSpec {
            name: t("Dashboard_Untitled").to_string(),
            refresh_seconds: 0,
            tiles: Vec::new(),
            variables: Vec::new(),
            connection: None,
        });
        spec.refresh_seconds = known_interval(spec.refresh_seconds);
        let tiles = spec.tiles.iter().map(|_| TileState::default()).collect();
        let variables = spec
            .variables
            .iter()
            .map(|v| VariableState {
                options: v.values.clone(),
                ..Default::default()
            })
            .collect();
        Self {
            id,
            saved: spec.clone(),
            spec,
            path: None,
            tiles,
            session: None,
            connection_label: None,
            last_refresh: None,
            editing: None,
            auto: query::AutoRefresh::default(),
            first_run: FirstRun::Load,
            asked: Vec::new(),
            variables,
            editing_variable: None,
            saving: None,
        }
    }

    /// Opens a saved dashboard (a small JSON file, read with the size cap of every load).
    /// Reads and parses a dashboard file; run on a background task (see
    /// `workbench::StudioCommand::OpenDashboard`).
    pub fn load(path: &std::path::Path) -> gogosql_abstractions::GgsResult<DashboardSpec> {
        use crate::results::file_io;
        let bytes = file_io::read_limited(path, file_io::MAX_LOAD_BYTES)?;
        serde_json::from_slice(&bytes).map_err(|e| {
            gogosql_abstractions::GgsError::detailed(
                gogosql_abstractions::ErrorDetail::new("Dashboard_Unreadable")
                    .code("GGS-DASH-0001")
                    .technical(e.to_string()),
            )
        })
    }

    /// A dashboard read from `path` (by [`Self::load`]).
    pub fn from_spec(id: DocumentId, path: PathBuf, spec: DashboardSpec) -> Self {
        let mut doc = Self::new(id, Some(spec));
        doc.path = Some(path);
        doc
    }

    /// A dashboard restored from a work session: `spec` as it stood, `saved` the spec as last
    /// saved when it differed (the tab then restores as modified).
    pub fn restored(
        id: DocumentId,
        path: Option<PathBuf>,
        spec: DashboardSpec,
        saved: Option<DashboardSpec>,
    ) -> Self {
        let mut doc = Self::new(id, Some(spec));
        doc.path = path;
        if let Some(saved) = saved {
            doc.saved = saved;
        }
        doc
    }

    /// Starts writing the dashboard in the background; it counts as saved once written (a
    /// failure is reported, with its code, by the task service).
    fn save(&mut self, state: &AppState) {
        let spec = self.spec.clone();
        let written = spec.clone();
        let build = move || {
            serde_json::to_vec_pretty(&written)
                .map_err(|e| gogosql_abstractions::GgsError::other(e.to_string()))
        };
        use crate::results::file_io;
        // A dashboard saved for the first time never replaces another one's file.
        let job = match &self.path {
            Some(p) => file_io::spawn_write_with(state, p.clone(), build),
            None => file_io::spawn_write_new(
                state,
                dashboards_dir(state.paths.user_data_dir()),
                self.spec.name.clone(),
                "dashboard",
                "json",
                build,
            ),
        };
        self.saving = Some((job, spec));
    }

    fn poll_save(&mut self) {
        let Some((job, _)) = &self.saving else {
            return;
        };
        let Some(outcome) = job.poll() else {
            return;
        };
        if let Some((_, spec)) = self.saving.take()
            && let Ok(path) = outcome
        {
            self.path = Some(path);
            self.saved = spec;
        }
    }

    /// The session a tile runs on, or the message its tile shows instead. A tile pinned to a
    /// connection runs only there: when that connection is not open it says so, and never
    /// falls back to another connection (its numbers would come from the wrong server).
    fn session_for(&self, tile: &TileSpec, state: &AppState) -> Result<Arc<Session>, String> {
        if let Some(conn) = tile.connection {
            return state
                .sessions()
                .iter()
                .find(|&s| s.descriptor().id == conn && s.is_open())
                .cloned()
                .ok_or_else(|| {
                    let name = state
                        .saved_connections
                        .iter()
                        .find(|d| d.id == conn)
                        .map(crate::workspace::connection_name)
                        .unwrap_or_else(|| conn.to_string());
                    tf("Dashboard_TileConnectionClosed", &[&name])
                });
        }
        self.dashboard_session(state)
    }

    /// The dashboard's own session: the one picked, or the open session of the saved
    /// connection. When neither is open it says so and never takes another connection.
    fn dashboard_session(&self, state: &AppState) -> Result<Arc<Session>, String> {
        if let Some(session) = self.session.as_ref().filter(|s| s.is_open()) {
            return Ok(session.clone());
        }
        let Some(conn) = self.spec.connection else {
            return Err(t("Execution_NoConnection").to_string());
        };
        state
            .sessions()
            .iter()
            .find(|&s| s.descriptor().id == conn && s.is_open())
            .cloned()
            .ok_or_else(|| {
                let name = state
                    .saved_connections
                    .iter()
                    .find(|d| d.id == conn)
                    .map(crate::workspace::connection_name)
                    .or_else(|| self.connection_label.clone())
                    .unwrap_or_else(|| conn.to_string());
                tf("Dashboard_ConnectionClosed", &[&name])
            })
    }

    /// Binds the dashboard to `session` and remembers its connection.
    fn use_session(&mut self, session: Arc<Session>) {
        self.spec.connection = Some(session.descriptor().id);
        self.connection_label = Some(crate::workspace::connection_name(session.descriptor()));
        self.session = Some(session);
    }

    fn refresh(&mut self, i: usize, state: &mut AppState) {
        self.refresh_tiles(&[i], state, false);
    }

    /// Runs the queries of `indices` (a tile already running is left alone), once the safety
    /// rules of their connections let them: asked about together, a refusal runs none. A run
    /// that was refused or waits for the user stops the timer, so no tick asks again.
    fn refresh_tiles(&mut self, indices: &[usize], state: &mut AppState, tick: bool) {
        let mut tiles = Vec::new();
        let mut runs = Vec::new();
        for &i in indices {
            if let Some((run, rows)) = self.prepare(i, state) {
                tiles.push((i, rows));
                runs.push(run);
            }
        }
        if runs.is_empty() {
            return;
        }
        if self.auto.review(state, &runs, self.id, tick) != crate::workspace::safety::Verdict::Run {
            self.asked = tiles.into_iter().map(|(i, _)| i).collect();
            return;
        }
        self.asked.clear();
        for ((i, rows), run) in tiles.into_iter().zip(runs) {
            self.tiles[i].pending = Some(run.start(state, rows, "Dashboard_Refreshing"));
        }
    }

    /// Tile `i`'s query with its variables filled in, and the rows it reads; `None` (with the
    /// tile's error set when something is missing) when it does not run now.
    fn prepare(&mut self, i: usize, state: &AppState) -> Option<(query::UserRun, usize)> {
        let spec = self.spec.tiles.get(i)?;
        let tile = self.tiles.get(i)?;
        if tile.pending.is_some() || spec.sql.trim().is_empty() {
            return None;
        }
        let session = match self.session_for(spec, state) {
            Ok(session) => session,
            Err(message) => {
                self.tiles[i].error = Some(message);
                return None;
            }
        };
        let dialect = session.dialect();
        let sql = match expand_variables(&spec.sql, &self.spec.variables, Some(dialect.as_ref())) {
            Ok(sql) => sql,
            Err(name) => {
                self.tiles[i].error = Some(tf("Dashboard_ChooseValue", &[&name]));
                return None;
            }
        };
        let rows = if spec.view == "value" { 1 } else { 5000 };
        Some((query::UserRun::new(session, &sql), rows))
    }

    /// Loads the choices of the variables that come from a query.
    fn load_variables(&mut self, state: &AppState) {
        for i in 0..self.spec.variables.len() {
            self.load_variable(i, state);
        }
    }

    fn load_variable(&mut self, i: usize, state: &AppState) {
        let Some(spec) = self.spec.variables.get(i) else {
            return;
        };
        let Some(var) = self.variables.get_mut(i) else {
            return;
        };
        if spec.query.trim().is_empty() {
            var.options = spec.values.clone();
            var.error = None;
            return;
        }
        let session = match self.dashboard_session(state) {
            Ok(session) => session,
            Err(message) => {
                if let Some(var) = self.variables.get_mut(i) {
                    var.error = Some(message);
                }
                return;
            }
        };
        let (Some(spec), Some(var)) = (self.spec.variables.get(i), self.variables.get_mut(i))
        else {
            return;
        };
        if let Some(p) = var.pending.take() {
            p.cancel();
        }
        var.pending = Some(query::run(
            state,
            session,
            &spec.query,
            1000,
            "Dashboard_LoadingChoices",
        ));
    }

    /// Takes the loaded choices; a variable whose choice is gone (or never made) takes the first.
    /// Returns the variables whose value changed.
    fn poll_variables(&mut self) -> Vec<usize> {
        let mut changed = Vec::new();
        for (i, var) in self.variables.iter_mut().enumerate() {
            let Some(outcome) = var.pending.as_ref().and_then(|p| p.poll()) else {
                continue;
            };
            var.pending = None;
            let refresh = std::mem::take(&mut var.refresh_on_load);
            match outcome
                .map_err(|e| query::failure_text(&e))
                .and_then(query::first_result_set)
            {
                Ok(Some(set)) => {
                    var.options = set
                        .rows
                        .rows
                        .iter()
                        .filter_map(|r| r.first())
                        .filter(|v| !v.is_null())
                        .map(display)
                        .collect();
                    var.error = None;
                }
                Ok(None) => var.options.clear(),
                Err(e) => var.error = Some(e),
            }
            let spec = &mut self.spec.variables[i];
            if !var.options.contains(&spec.selected)
                && let Some(first) = var.options.first()
            {
                spec.selected = first.clone();
                changed.push(i);
            } else if refresh {
                changed.push(i);
            }
        }
        changed
    }

    /// Variables' values changed: the tiles that name any of them run again, as one run (one
    /// confirmation when their connections ask).
    fn variables_changed(&mut self, changed: &[usize], state: &mut AppState) {
        let names: Vec<String> = changed
            .iter()
            .filter_map(|&i| self.spec.variables.get(i).map(|v| v.name.clone()))
            .collect();
        if names.is_empty() {
            return;
        }
        let mut tiles = Vec::new();
        for k in 0..self.spec.tiles.len() {
            let dialect = self
                .session_for(&self.spec.tiles[k], state)
                .ok()
                .map(|s| s.dialect());
            if names
                .iter()
                .any(|name| uses_variable(&self.spec.tiles[k].sql, name, dialect.as_deref()))
            {
                if let Some(p) = self.tiles[k].pending.take() {
                    p.cancel();
                }
                tiles.push(k);
            }
        }
        self.refresh_tiles(&tiles, state, false);
    }

    /// The variables bar: one drop-down per variable, with Edit / Remove, and Add variable.
    fn variables_bar(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        let mut changed = None;
        let mut edit = None;
        let mut remove = None;
        ui.horizontal_wrapped(|ui| {
            ui.add_space(8.0);
            for (i, spec) in self.spec.variables.iter_mut().enumerate() {
                let var = &self.variables[i];
                ui.label(RichText::new(&spec.name).color(p.ink_muted));
                // Borrowed for the frame: the value is only copied when an option is picked.
                let shown = if spec.selected.is_empty() {
                    t("Dashboard_NoValue")
                } else {
                    spec.selected.as_str()
                };
                let mut picked = None;
                let named = egui::ComboBox::from_id_salt(("dash_var", self.id, i))
                    .selected_text(shown)
                    .width(140.0)
                    .show_ui(ui, |ui| {
                        for (o, option) in var.options.iter().enumerate() {
                            if ui
                                .selectable_label(spec.selected == *option, option)
                                .clicked()
                            {
                                picked = Some(o);
                            }
                        }
                    });
                widgets::name_combo(&named.response, &spec.name);
                if let Some(o) = picked
                    && spec.selected != var.options[o]
                {
                    spec.selected.clone_from(&var.options[o]);
                    changed = Some(i);
                }
                if let Some(e) = &var.error {
                    named.response.on_hover_text(e.clone());
                    ui.colored_label(p.danger, icons::ERROR);
                }
                if ui
                    .add(IconButton::new(
                        icons::EDIT,
                        tf("Dashboard_EditVariable", &[&spec.name]),
                    ))
                    .clicked()
                {
                    edit = Some(i);
                }
                if ui
                    .add(IconButton::new(
                        icons::CLOSE,
                        tf("Dashboard_RemoveVariable", &[&spec.name]),
                    ))
                    .clicked()
                {
                    remove = Some(i);
                }
                ui.add_space(8.0);
            }
            if ui
                .button(format!("{}  {}", icons::PLUS, t("Dashboard_AddVariable")))
                .clicked()
            {
                self.editing_variable = Some(VariableEditor::new(
                    None,
                    VariableSpec {
                        name: format!("var{}", self.spec.variables.len() + 1),
                        kind: "text".into(),
                        ..Default::default()
                    },
                ));
            }
        });
        if let Some(i) = changed {
            self.variables_changed(&[i], state);
        }
        if let Some(i) = edit {
            let spec = self.spec.variables[i].clone();
            self.editing_variable = Some(VariableEditor::new(Some(i), spec));
        }
        if let Some(i) = remove {
            self.spec.variables.remove(i);
            self.variables.remove(i);
            // An open editor keeps pointing at the same variable, or closes with it.
            if let Some(editor) = &mut self.editing_variable {
                match shift_after_remove(editor.index, i) {
                    Some(moved) => editor.index = moved,
                    None => self.editing_variable = None,
                }
            }
        }
    }

    /// The variable editor: name, kind, and its choices (fixed, one per line, or a query).
    fn variable_window(&mut self, ctx: &egui::Context, state: &mut AppState) {
        let Some(VariableEditor {
            index,
            mut spec,
            mut values,
            mut from_query,
        }) = self.editing_variable.take()
        else {
            return;
        };
        let mut open = true;
        let mut done = false;
        egui::Window::new(t("Dashboard_Variable"))
            .id(Id::unique(("var_edit", self.id)))
            .open(&mut open)
            .default_width(460.0)
            .show(ctx, |ui| {
                egui::Grid::new(("var_edit_grid", self.id))
                    .num_columns(2)
                    .show(ui, |ui| {
                        let label = ui.label(t("Dashboard_VariableName"));
                        ui.text_edit_singleline(&mut spec.name)
                            .labelled_by(label.id);
                        ui.end_row();
                        ui.label(t("Dashboard_VariableKind"));
                        let kinds = ["text", "number", "raw"];
                        widgets::combo(
                            ui,
                            ("var_kind", self.id),
                            t("Dashboard_VariableKind"),
                            &mut spec.kind,
                            &kinds.map(String::from),
                            120.0,
                            |k| match k.as_str() {
                                "number" => t("Params_Number").to_string(),
                                "raw" => t("Params_Raw").to_string(),
                                _ => t("Params_Text").to_string(),
                            },
                        );
                        ui.end_row();
                        ui.label(t("Dashboard_Choices"));
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut from_query, false, t("Dashboard_ChoicesFixed"));
                            ui.radio_value(&mut from_query, true, t("Dashboard_ChoicesQuery"));
                        });
                        ui.end_row();
                    });
                ui.label(
                    RichText::new(t("Dashboard_VariableHint"))
                        .size(12.0)
                        .color(Palette::of(ui.ctx()).ink_muted),
                );
                if from_query {
                    let label = ui.label(t("Dashboard_ChoicesQuery"));
                    ui.add(
                        egui::TextEdit::multiline(&mut spec.query)
                            .code_editor()
                            .desired_rows(4)
                            .desired_width(f32::INFINITY),
                    )
                    .labelled_by(label.id);
                } else {
                    let label = ui.label(t("Dashboard_ChoicesFixed"));
                    ui.add(
                        egui::TextEdit::multiline(&mut values)
                            .desired_rows(5)
                            .desired_width(f32::INFINITY),
                    )
                    .labelled_by(label.id);
                }
                if ui.add(widgets::AccentButton::new(t("Common_Ok"))).clicked()
                    && !spec.name.trim().is_empty()
                {
                    done = true;
                }
            });
        if done {
            // Only the choice kept on OK counts: switching back and forth keeps the query typed.
            if !from_query {
                spec.query.clear();
            }
            spec.name = spec.name.trim().to_string();
            spec.values = values
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect();
            if spec.query.is_empty() && !spec.values.contains(&spec.selected) {
                spec.selected = spec.values.first().cloned().unwrap_or_default();
            }
            let i = match index {
                Some(i) if i < self.spec.variables.len() => {
                    self.spec.variables[i] = spec;
                    i
                }
                _ => {
                    self.spec.variables.push(spec);
                    self.variables.push(VariableState::default());
                    self.spec.variables.len() - 1
                }
            };
            self.load_variable(i, state);
            match self.variables.get_mut(i) {
                // Choices from a query: the tiles run once they are in.
                Some(var) if var.pending.is_some() => var.refresh_on_load = true,
                _ => self.variables_changed(&[i], state),
            }
        } else if open {
            self.editing_variable = Some(VariableEditor {
                index,
                spec,
                values,
                from_query,
            });
        }
    }

    fn refresh_all(&mut self, state: &mut AppState, tick: bool) {
        let all: Vec<usize> = (0..self.tiles.len()).collect();
        self.refresh_tiles(&all, state, tick);
        self.last_refresh = Some(Instant::now());
    }

    fn poll(&mut self) {
        for (i, tile) in self.tiles.iter_mut().enumerate() {
            let Some(pending) = &tile.pending else {
                continue;
            };
            let Some(outcome) = pending.poll() else {
                continue;
            };
            tile.pending = None;
            tile.refreshed = Some(chrono::Local::now());
            match outcome
                .map_err(|e| query::failure_text(&e))
                .and_then(query::first_result_set)
            {
                Ok(Some(set)) => {
                    let spec = &self.spec.tiles[i];
                    if spec.view == "value"
                        && let Some(n) = set
                            .rows
                            .rows
                            .first()
                            .and_then(|r| r.first())
                            .and_then(number)
                    {
                        tile.history.push(n);
                        if tile.history.len() > HISTORY {
                            tile.history.remove(0);
                        }
                    }
                    if spec.view == "chart" {
                        let same = tile.chart.is_some()
                            && tile
                                .result
                                .as_ref()
                                .is_some_and(|r| r.columns.len() == set.columns.len());
                        if same {
                            // New rows for the same chart: lay it out again.
                            if let Some(chart) = &mut tile.chart {
                                chart.invalidate();
                            }
                        } else {
                            tile.chart = Some(match ChartDirective::parse(&spec.chart) {
                                Some(d) => {
                                    ChartState::from_directive(&d, &set.columns, &set.rows.rows)
                                }
                                None => ChartState::guess(&set.columns, &set.rows.rows),
                            });
                        }
                    }
                    tile.cells = if matches!(spec.view.as_str(), "chart" | "value") {
                        Vec::new()
                    } else {
                        set.rows
                            .rows
                            .iter()
                            .take(TABLE_ROWS)
                            .map(|row| row.iter().map(display).collect())
                            .collect()
                    };
                    tile.error = None;
                    tile.result = Some(set);
                }
                Ok(None) => tile.error = Some(t("Reports_NoRows").to_string()),
                Err(e) => tile.error = Some(e),
            }
        }
    }

    fn tile_ui(&mut self, ui: &mut Ui, i: usize, size: Vec2) -> Option<TileAction> {
        let p = Palette::of(ui.ctx());
        let spec = &self.spec.tiles[i];
        let mut action = None;
        egui::Frame::new()
            .fill(p.surface_raised)
            .stroke(egui::Stroke::new(1.0, p.border))
            .corner_radius(8)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_min_size(size - Vec2::splat(16.0));
                ui.set_max_size(size - Vec2::splat(16.0));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&spec.title).family(crate::theme::semibold_family()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(IconButton::new(icons::CLOSE, t("Dashboard_RemoveTile")))
                            .clicked()
                        {
                            action = Some(TileAction::Remove);
                        }
                        if ui
                            .add(IconButton::new(icons::EDIT, t("Dashboard_EditTile")))
                            .clicked()
                        {
                            action = Some(TileAction::Edit);
                        }
                        if ui
                            .add(IconButton::new(icons::REFRESH, t("Metadata_Refresh")))
                            .clicked()
                        {
                            action = Some(TileAction::Refresh);
                        }
                        let tile = &self.tiles[i];
                        if tile.pending.is_some() {
                            widgets::indeterminate_bar(ui, 30.0, 3.0);
                        } else if let Some(at) = tile.refreshed {
                            ui.label(
                                RichText::new(at.format("%H:%M:%S").to_string())
                                    .size(10.5)
                                    .color(p.ink_muted),
                            );
                        }
                    });
                });
                let tile = &mut self.tiles[i];
                if let Some(e) = &tile.error {
                    ui.add(egui::Label::new(RichText::new(e).color(p.danger).size(12.0)).wrap());
                    return;
                }
                let Some(set) = &tile.result else {
                    widgets::hint(ui, t("Metadata_Loading"));
                    return;
                };
                match spec.view.as_str() {
                    "value" => {
                        let value = set
                            .rows
                            .rows
                            .first()
                            .and_then(|r| r.first())
                            .map(display)
                            .unwrap_or_default();
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new(value).size(36.0).color(p.accent));
                        });
                        if tile.history.len() > 1 {
                            let (rect, _) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), ui.available_height().max(30.0)),
                                egui::Sense::hover(),
                            );
                            let lo = tile.history.iter().cloned().fold(f64::INFINITY, f64::min);
                            let hi = tile
                                .history
                                .iter()
                                .cloned()
                                .fold(f64::NEG_INFINITY, f64::max);
                            let span = (hi - lo).max(f64::EPSILON);
                            let n = tile.history.len();
                            let points: Vec<egui::Pos2> = tile
                                .history
                                .iter()
                                .enumerate()
                                .map(|(k, v)| {
                                    egui::pos2(
                                        rect.left() + rect.width() * k as f32 / (n - 1) as f32,
                                        rect.bottom()
                                            - ((v - lo) / span) as f32 * (rect.height() - 4.0)
                                            - 2.0,
                                    )
                                })
                                .collect();
                            ui.painter()
                                .add(egui::Shape::line(points, egui::Stroke::new(1.5, p.accent)));
                            ui.painter().text(
                                rect.left_top(),
                                egui::Align2::LEFT_TOP,
                                tf("Dashboard_Max", &[&crate::results::aggregates::short(hi)]),
                                egui::FontId::proportional(10.0),
                                p.ink_muted,
                            );
                            ui.painter().text(
                                rect.left_bottom(),
                                egui::Align2::LEFT_BOTTOM,
                                tf("Dashboard_Min", &[&crate::results::aggregates::short(lo)]),
                                egui::FontId::proportional(10.0),
                                p.ink_muted,
                            );
                        }
                    }
                    "chart" => {
                        let state_chart = tile
                            .chart
                            .get_or_insert_with(|| ChartState::guess(&set.columns, &set.rows.rows));
                        let size = ui.available_size();
                        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                        let scene = state_chart.scene(
                            &set.columns,
                            &set.rows.rows,
                            size,
                            [p.ink, p.ink_muted, p.border],
                        );
                        chart::paint(&ui.painter_at(rect), rect.min, scene);
                    }
                    _ => {
                        egui::ScrollArea::both()
                            .id_salt(("tile", self.id, i))
                            .show(ui, |ui| {
                                egui::Grid::new(("tile_grid", self.id, i))
                                    .striped(true)
                                    .show(ui, |ui| {
                                        for c in &set.columns {
                                            ui.strong(&c.name);
                                        }
                                        ui.end_row();
                                        for row in &tile.cells {
                                            for v in row {
                                                ui.label(RichText::new(v.as_str()).size(12.0));
                                            }
                                            ui.end_row();
                                        }
                                    });
                            });
                    }
                }
            });
        action
    }

    fn edit_window(&mut self, ctx: &egui::Context, state: &mut AppState) {
        let Some((index, mut spec)) = self.editing.take() else {
            return;
        };
        let mut open = true;
        let mut done = false;
        egui::Window::new(t("Dashboard_EditTile"))
            .id(Id::unique(("tile_edit", self.id)))
            .open(&mut open)
            .default_width(520.0)
            .show(ctx, |ui| {
                egui::Grid::new(("tile_edit_grid", self.id))
                    .num_columns(2)
                    .show(ui, |ui| {
                        let label = ui.label(t("Reports_Name"));
                        ui.text_edit_singleline(&mut spec.title)
                            .labelled_by(label.id);
                        ui.end_row();
                        ui.label(t("Reports_View"));
                        ui.horizontal(|ui| {
                            for (v, k) in [
                                ("chart", "Reports_ViewChart"),
                                ("table", "Reports_ViewGrid"),
                                ("value", "Reports_ViewValue"),
                            ] {
                                if ui.selectable_label(spec.view == v, t(k)).clicked() {
                                    spec.view = v.into();
                                }
                            }
                        });
                        ui.end_row();
                        if spec.view == "chart" {
                            ui.label(t("Reports_Chart"));
                            widgets::name_field(
                                ui.add(
                                    egui::TextEdit::singleline(&mut spec.chart)
                                        .hint_text(t("Reports_DashboardChartHint")),
                                ),
                                t("Reports_Chart"),
                            );
                            ui.end_row();
                        }
                        ui.label(t("Dashboard_Connection"));
                        let current = spec
                            .connection
                            .and_then(|id| state.saved_connections.iter().find(|d| d.id == id))
                            .map(crate::workspace::connection_name)
                            .unwrap_or_else(|| t("Dashboard_DashboardConnection").to_string());
                        let named = egui::ComboBox::from_id_salt(("tile_conn", self.id))
                            .selected_text(current)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut spec.connection,
                                    None,
                                    t("Dashboard_DashboardConnection"),
                                );
                                for d in state.saved_connections.iter() {
                                    ui.selectable_value(
                                        &mut spec.connection,
                                        Some(d.id),
                                        crate::workspace::connection_name(d),
                                    );
                                }
                            });
                        crate::widgets::name_combo(&named.response, t("Dashboard_Connection"));
                        ui.end_row();
                        ui.label("");
                        ui.checkbox(&mut spec.wide, t("Dashboard_Wide"));
                        ui.end_row();
                    });
                let label = ui.label(t("Dashboard_TileSql"));
                ui.add(
                    egui::TextEdit::multiline(&mut spec.sql)
                        .code_editor()
                        .desired_rows(6)
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(label.id);
                if ui.add(widgets::AccentButton::new(t("Common_Ok"))).clicked() {
                    done = true;
                }
            });
        if done {
            match index {
                Some(i) if i < self.spec.tiles.len() => {
                    self.spec.tiles[i] = spec;
                    self.tiles[i] = TileState::default();
                    self.refresh(i, state);
                }
                _ => {
                    self.spec.tiles.push(spec);
                    self.tiles.push(TileState::default());
                    self.refresh(self.tiles.len() - 1, state);
                }
            }
        } else if open {
            self.editing = Some((index, spec));
        }
    }
}

/// Where the entry an editor holds (`index`; `None` for a new one) is after the entry at
/// `removed` was taken out: one place lower when it came after. `None` when it was the one
/// removed, and the editor closes rather than writing over another entry.
fn shift_after_remove(index: Option<usize>, removed: usize) -> Option<Option<usize>> {
    match index {
        Some(j) if j == removed => None,
        Some(j) if j > removed => Some(Some(j - 1)),
        other => Some(other),
    }
}

/// The variable editor's state between frames.
struct VariableEditor {
    /// The variable changed (`None`: a new one).
    index: Option<usize>,
    spec: VariableSpec,
    /// The fixed values, one per line.
    values: String,
    /// The choices come from the query (else from the fixed list). Kept apart from the query
    /// text, so switching to the list and back keeps the query typed until OK.
    from_query: bool,
}

impl VariableEditor {
    fn new(index: Option<usize>, spec: VariableSpec) -> Self {
        Self {
            index,
            values: spec.values.join("\n"),
            from_query: !spec.query.trim().is_empty(),
            spec,
        }
    }
}

enum TileAction {
    Refresh,
    Edit,
    Remove,
}

impl Document for DashboardDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn title(&self) -> String {
        self.spec.name.clone()
    }

    fn hash_title(&self, h: &mut dyn std::hash::Hasher) {
        h.write(self.spec.name.as_bytes());
    }

    fn icon(&self) -> &'static str {
        egui_phosphor::regular::SQUARES_FOUR
    }

    fn has_unsaved_work(&self) -> bool {
        self.spec != self.saved
    }

    fn save_work(&mut self, state: &mut AppState) -> bool {
        if self.saving.is_none() {
            self.save(state);
        }
        true
    }

    fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    fn poll_save(&mut self, _state: &mut AppState) {
        self.poll_save();
    }

    fn session(&self) -> Option<Arc<Session>> {
        self.session.clone()
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        Some(super::snapshot::DocumentSnapshot::Dashboard {
            path: self.path.clone(),
            spec: self.spec.clone(),
            saved: (self.spec != self.saved).then(|| self.saved.clone()),
        })
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        // A new dashboard takes the active connection once; after that it keeps its own.
        if self.session.is_none()
            && self.spec.connection.is_none()
            && let Some(active) = crate::workbench::active_session(state)
        {
            let id = active.descriptor().id;
            self.use_session(active);
            if self.saved.connection.is_none() {
                // Taking the active connection is not an edit to save.
                self.saved.connection = Some(id);
            }
        }
        if self.first_run == FirstRun::Load {
            self.load_variables(state);
            self.first_run = FirstRun::Waiting;
        }
        let changed = self.poll_variables();
        if self.first_run == FirstRun::Waiting {
            if self.variables.iter().all(|v| v.pending.is_none()) {
                self.first_run = FirstRun::Done;
                self.refresh_all(state, false);
            }
        } else if !changed.is_empty() {
            self.variables_changed(&changed, state);
        }
        self.poll();
        if self.spec.refresh_seconds > 0 && self.auto.is_running() {
            let every = Duration::from_secs(self.spec.refresh_seconds.max(1));
            if self.last_refresh.is_some_and(|at| at.elapsed() >= every) {
                self.refresh_all(state, true);
            }
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        if self.tiles.iter().any(|t| t.pending.is_some())
            || self.variables.iter().any(|v| v.pending.is_some())
        {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        self.edit_window(ui.ctx(), state);
        self.variable_window(ui.ctx(), state);
        widgets::toolbar(ui, |ui| {
            widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut self.spec.name)
                        .hint_text(t("Dashboard_Name"))
                        .desired_width(180.0),
                ),
                t("Dashboard_Name"),
            );
            let label = match self.session.as_ref().filter(|s| s.is_open()) {
                Some(s) => format!(
                    "{}  {}",
                    icons::DATABASE,
                    crate::workspace::connection_name(s.descriptor())
                ),
                None => format!("{}  {}", icons::DISCONNECT, t("Editor_NoConnection")),
            };
            let mut chosen = None;
            let named = egui::ComboBox::from_id_salt(("dash_session", self.id))
                .selected_text(label)
                .width(180.0)
                .show_ui(ui, |ui| {
                    for s in state.sessions().iter() {
                        if ui
                            .selectable_label(
                                false,
                                crate::workspace::connection_name(s.descriptor()),
                            )
                            .clicked()
                        {
                            chosen = Some(s.clone());
                        }
                    }
                });
            crate::widgets::name_combo(&named.response, t("Explorer_ConnectionPicker"));
            if let Some(s) = chosen {
                self.use_session(s);
                self.first_run = FirstRun::Load;
            }
            widgets::toolbar_separator(ui);
            if ui
                .add(IconButton::new(icons::PLUS, t("Dashboard_AddTile")))
                .clicked()
            {
                self.editing = Some((
                    None,
                    TileSpec {
                        title: tf("Dashboard_TileN", &[&(self.spec.tiles.len() + 1)]),
                        view: "chart".into(),
                        ..Default::default()
                    },
                ));
            }
            if ui
                .add(IconButton::new(icons::REFRESH, t("Metadata_Refresh")))
                .clicked()
            {
                self.refresh_all(state, false);
            }
            ui.label(t("Dashboard_Every"));
            let mut secs = self.spec.refresh_seconds;
            widgets::combo(
                ui,
                ("dash_every", self.id),
                t("Dashboard_Every"),
                &mut secs,
                &EVERY,
                80.0,
                |s| refresh_label(*s),
            );
            if secs != self.spec.refresh_seconds {
                self.auto.restart();
            }
            self.spec.refresh_seconds = secs;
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
            self.poll_save();
            if ui
                .add(IconButton::new(icons::SAVE, t("Common_Save")).enabled(self.saving.is_none()))
                .clicked()
            {
                self.save(state);
            }
        });
        if self.spec.refresh_seconds > 0 {
            self.auto.banner(ui);
        }
        self.variables_bar(ui, state);
        ui.add_space(4.0);
        let mut actions = Vec::new();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.spec.tiles.is_empty() {
                    widgets::placeholder(ui, t("Dashboard_Empty"));
                    return;
                }
                let width = ui.available_width();
                let column = ((width - 12.0) / 2.0).max(200.0);
                let height = 260.0;
                let mut i = 0;
                while i < self.spec.tiles.len() {
                    ui.horizontal(|ui| {
                        let wide = self.spec.tiles[i].wide;
                        let size =
                            Vec2::new(if wide { column * 2.0 + 8.0 } else { column }, height);
                        if let Some(a) = self.tile_ui(ui, i, size) {
                            actions.push((i, a));
                        }
                        i += 1;
                        if !wide && i < self.spec.tiles.len() && !self.spec.tiles[i].wide {
                            if let Some(a) = self.tile_ui(ui, i, size) {
                                actions.push((i, a));
                            }
                            i += 1;
                        }
                    });
                    ui.add_space(8.0);
                }
            });
        for (i, action) in actions.into_iter().rev() {
            match action {
                TileAction::Refresh => self.refresh(i, state),
                TileAction::Edit => self.editing = Some((Some(i), self.spec.tiles[i].clone())),
                TileAction::Remove => {
                    self.spec.tiles.remove(i);
                    self.tiles.remove(i);
                    // An open editor keeps pointing at the same tile, or closes with it.
                    if let Some((index, _)) = &mut self.editing {
                        match shift_after_remove(*index, i) {
                            Some(moved) => *index = moved,
                            None => self.editing = None,
                        }
                    }
                }
            }
        }
    }

    /// The run gestures refresh every tile; after a confirmation, the tiles it asked about.
    fn execute(&mut self, state: &mut AppState) -> bool {
        if self.asked.is_empty() {
            self.refresh_all(state, false);
        } else {
            let asked = std::mem::take(&mut self.asked);
            self.refresh_tiles(&asked, state, false);
        }
        true
    }

    fn on_close(&mut self, _state: &mut AppState) {
        for t in &self.tiles {
            if let Some(p) = &t.pending {
                p.cancel();
            }
        }
        for v in &self.variables {
            if let Some(p) = &v.pending {
                p.cancel();
            }
        }
    }

    fn status(&self) -> DocumentStatus {
        DocumentStatus::default()
    }

    fn on_session_closed(&mut self, session_id: uuid::Uuid) {
        if self.session.as_ref().is_some_and(|s| s.id() == session_id) {
            self.session = None;
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn an_unknown_refresh_interval_becomes_by_hand() {
        assert_eq!(known_interval(30), 30);
        assert_eq!(known_interval(15), 0);
        let spec = DashboardSpec {
            refresh_seconds: 7,
            ..Default::default()
        };
        assert_eq!(
            DashboardDocument::new(1, Some(spec)).spec.refresh_seconds,
            0
        );
    }
    use super::*;

    #[test]
    fn an_open_editor_follows_its_entry_when_another_is_removed() {
        assert_eq!(shift_after_remove(Some(3), 1), Some(Some(2)));
        assert_eq!(shift_after_remove(Some(0), 1), Some(Some(0)));
        // The entry being edited was removed: the editor closes.
        assert_eq!(shift_after_remove(Some(1), 1), None);
        // A new entry stays new.
        assert_eq!(shift_after_remove(None, 0), Some(None));
    }

    #[test]
    fn specs_round_trip_through_json() {
        let spec = DashboardSpec {
            name: "a".into(),
            refresh_seconds: 5,
            tiles: vec![TileSpec {
                title: "t".into(),
                sql: "select 1".into(),
                view: "value".into(),
                ..Default::default()
            }],
            variables: vec![VariableSpec {
                name: "region".into(),
                kind: "text".into(),
                values: vec!["North".into(), "South".into()],
                query: String::new(),
                selected: "South".into(),
            }],
            connection: Some(uuid::Uuid::new_v4()),
        };
        let text = serde_json::to_string(&spec).unwrap();
        assert_eq!(serde_json::from_str::<DashboardSpec>(&text).unwrap(), spec);
    }

    fn var(name: &str, kind: &str, selected: &str) -> VariableSpec {
        VariableSpec {
            name: name.into(),
            kind: kind.into(),
            selected: selected.into(),
            ..Default::default()
        }
    }

    #[test]
    fn variables_are_written_into_tile_sql_by_kind() {
        let vars = [
            var("region", "text", "North's"),
            var("year", "number", "2024"),
            var("cols", "raw", "a, b"),
        ];
        assert_eq!(
            expand_variables(
                "select ${cols} from t where r = ${region} and y = :year and z = ?",
                &vars,
                None
            )
            .unwrap(),
            "select a, b from t where r = 'North''s' and y = 2024 and z = ?"
        );
        // A variable without a value, or not the number it claims, is refused.
        assert_eq!(
            expand_variables("select :year", &[var("year", "number", "")], None).unwrap_err(),
            "year"
        );
        assert_eq!(
            expand_variables("select :year", &[var("year", "number", "x")], None).unwrap_err(),
            "year"
        );
        assert_eq!(
            expand_variables("select 1", &vars, None).unwrap(),
            "select 1"
        );
        assert!(uses_variable("select ${Region}", "region", None));
        assert!(!uses_variable("select '${region}'", "region", None));
    }

    #[test]
    fn old_dashboards_without_variables_still_load() {
        let spec: DashboardSpec =
            serde_json::from_str(r#"{"name":"a","refreshSeconds":0,"tiles":[]}"#).unwrap();
        assert!(spec.variables.is_empty());
    }
}
