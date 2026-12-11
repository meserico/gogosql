//! The routine debugger: steps through a stored function or procedure on the server.
//!
//! The protocol lives in the data layer ([`gogosql_data::debugger`]); this document asks for
//! the input parameters, starts a [`DebugController`] on two private connections of the session,
//! and shows the source with a breakpoint gutter and the current line, the call stack, the
//! variables (editable while paused) and what the call returned.

use super::{Document, DocumentId};
use crate::commands::{AppCommand, DebuggerAction};
use crate::gestures;
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets;
use egui::{Align, FontId, Key, Layout, RichText, Sense, Ui, vec2};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, CancellationToken, MetadataNode,
    MetadataNodeKind, NotificationSeverity, RoutineDefinition, RoutineParameter,
    RoutineParameterDirection,
};
use gogosql_data::Session;
use gogosql_data::debugger::{
    DebugCall, DebugCommand, DebugController, DebugPhase, DebugSnapshot, DebugVariable,
    RoutineDebugger, VariableClass,
};
use std::sync::Arc;

/// Whether the session's engine can debug routines: `Err` holds the localization key of why not.
pub fn availability(session: &Session) -> Result<(), &'static str> {
    session.provider().debugger().map(|_| ())
}

enum Stage {
    /// Reading the routine's parameters: a task of the task service (listed in the Task
    /// Center, cancelled when the tab closes); `None` until the first frame starts it.
    Loading(Option<Pending<Option<RoutineDefinition>>>),
    /// Asking for the input values.
    Parameters,
    Debugging(DebugController),
    /// The session was closed. Nothing is read from it: the routine is read again once a
    /// session of the same connection is open (the same one reopened, or a new one connected
    /// with "Reconnect"). `seen` is the connection list's revision last looked at, so the list
    /// is searched only when it changes, never on every frame.
    Closed {
        seen: Option<u64>,
    },
}

pub struct RoutineDebuggerDocument {
    id: DocumentId,
    session: Arc<Session>,
    node: MetadataNode,
    debugger: Result<Arc<dyn RoutineDebugger>, &'static str>,
    stage: Option<Stage>,
    definition: Option<RoutineDefinition>,
    parameters: Vec<RoutineParameter>,
    values: Vec<String>,
    /// The call written for the values typed in; `None` once they or the definition change.
    call_text: Option<String>,
    /// The shown routine's source, tabs expanded, split again only when the routine or the
    /// debugger's snapshot changes (a recompiled routine comes with a new snapshot, whatever
    /// its length): `(routine id, snapshot revision, lines)`.
    source_lines: Option<(String, u64, Vec<String>)>,
    load_error: Option<String>,
    snapshot: DebugSnapshot,
    /// The frame whose source is shown (`None`: the innermost).
    selected_frame: Option<usize>,
    /// Variable being edited: its index in the snapshot and the text typed.
    editing: Option<(usize, String)>,
    scroll_to_line: Option<i64>,
    /// Values restored from a work session, applied once the parameters are read.
    restored_values: Option<Vec<String>>,
    /// The remembered breakpoints to set when debugging starts, the debugged routine's and
    /// those of routines stepped into (read on the first frame).
    saved_lines: Option<SavedLines>,
    /// A breakpoint the user toggled this frame, to remember.
    toggled: Option<(String, i64)>,
    /// Routines whose saved breakpoints were checked against their source this session.
    anchored: std::collections::HashSet<String>,
}

/// The remembered breakpoints handed to a session: the debugged routine's by routine id, and
/// the nested routines' by their stable key (see [`BreakpointStore::nested`]).
type SavedLines = (Vec<(String, i64)>, Vec<(String, Vec<i64>)>);

/// A remembered breakpoint: its line and the text of that line when it was set, so it can be
/// found again once the routine's source changed. Older files hold bare line numbers.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(from = "SavedRaw")]
pub struct SavedBreakpoint {
    pub line: i64,
    /// The trimmed text of the line; `None` for a breakpoint saved before anchoring existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum SavedRaw {
    Line(i64),
    Anchored { line: i64, text: Option<String> },
}

impl From<SavedRaw> for SavedBreakpoint {
    fn from(raw: SavedRaw) -> Self {
        match raw {
            SavedRaw::Line(line) => Self { line, text: None },
            SavedRaw::Anchored { line, text } => Self { line, text },
        }
    }
}

/// The trimmed text of a 1-based line of `source`.
fn line_text(source: &str, line: i64) -> Option<&str> {
    usize::try_from(line - 1)
        .ok()
        .and_then(|i| source.lines().nth(i))
        .map(str::trim)
}

/// Re-locates saved breakpoints against the routine's current source: one whose line still
/// reads the same stays, one whose text moved goes to the nearest line with that text, one
/// whose text is gone is dropped. A breakpoint without text adopts its line's text. Answers
/// the breakpoints kept (sorted, without duplicates) and those dropped.
pub fn relocate(
    saved: &[SavedBreakpoint],
    source: &str,
) -> (Vec<SavedBreakpoint>, Vec<SavedBreakpoint>) {
    let lines: Vec<&str> = source.lines().map(str::trim).collect();
    let (mut kept, mut dropped) = (Vec::<SavedBreakpoint>::new(), Vec::new());
    for bp in saved {
        let found = match &bp.text {
            None => line_text(source, bp.line).map(|t| SavedBreakpoint {
                line: bp.line,
                text: Some(t.to_string()),
            }),
            Some(text) if line_text(source, bp.line) == Some(text.as_str()) => Some(bp.clone()),
            Some(text) => lines
                .iter()
                .enumerate()
                .filter(|(_, l)| *l == text)
                .map(|(i, _)| i as i64 + 1)
                .filter(|l| !kept.iter().any(|k| k.line == *l))
                .min_by_key(|l| (l - bp.line).abs())
                .map(|line| SavedBreakpoint {
                    line,
                    text: Some(text.clone()),
                }),
        };
        match found {
            Some(f) if !kept.iter().any(|k| k.line == f.line) => kept.push(f),
            Some(_) => {}
            None => dropped.push(bp.clone()),
        }
    }
    kept.sort_by_key(|b| b.line);
    (kept, dropped)
}

/// Breakpoints remembered per routine, kept in `<user data>/debugger_breakpoints.json`. The
/// debugged routine is keyed `<connection id>/<node id>`, a routine stepped into
/// `<connection id>/routine:<routine id>`.
#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct BreakpointStore {
    pub routines: std::collections::BTreeMap<String, Vec<SavedBreakpoint>>,
}

impl BreakpointStore {
    pub fn key(connection: uuid::Uuid, node: &MetadataNode) -> String {
        format!("{connection}/{}", node.id)
    }

    /// The key of a routine other than the debugged one, by its stable key (PostgreSQL:
    /// `schema.name(argument types)`, so a dropped and re-created routine keeps its
    /// breakpoints; older files hold the oid) or, where the engine has none, its routine id.
    pub fn routine_key(connection: uuid::Uuid, routine_id: &str) -> String {
        format!("{connection}/routine:{routine_id}")
    }

    pub fn lines(&self, key: &str) -> Vec<i64> {
        self.saved(key).iter().map(|b| b.line).collect()
    }

    pub fn saved(&self, key: &str) -> &[SavedBreakpoint] {
        self.routines
            .get(key)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// The routines stepped into on this connection with breakpoints: key → lines.
    pub fn nested(&self, connection: uuid::Uuid) -> Vec<(String, Vec<i64>)> {
        let prefix = Self::routine_key(connection, "");
        self.routines
            .iter()
            .filter_map(|(k, v)| k.strip_prefix(&prefix).map(|id| (id, v)))
            .map(|(id, v)| (id.to_string(), v.iter().map(|b| b.line).collect()))
            .collect()
    }

    /// Adds the line (with its text), or removes it when it is there; an empty routine is
    /// forgotten.
    pub fn toggle(&mut self, key: &str, line: i64, text: Option<&str>) {
        let saved = self.routines.entry(key.to_string()).or_default();
        if let Some(i) = saved.iter().position(|b| b.line == line) {
            saved.remove(i);
        } else {
            saved.push(SavedBreakpoint {
                line,
                text: text.map(|t| t.trim().to_string()),
            });
            saved.sort_by_key(|b| b.line);
        }
        if saved.is_empty() {
            self.routines.remove(key);
        }
    }

    /// Replaces the breakpoints of a routine (after [`relocate`]).
    pub fn replace(&mut self, key: &str, saved: Vec<SavedBreakpoint>) {
        if saved.is_empty() {
            self.routines.remove(key);
        } else {
            self.routines.insert(key.to_string(), saved);
        }
    }

    fn path(state: &AppState) -> std::path::PathBuf {
        state
            .paths
            .user_data_dir()
            .join("debugger_breakpoints.json")
    }

    /// Runs `work` on the remembered breakpoints. The file is read once per data folder on a
    /// background thread and then kept in memory, shared by every debugger document, so the
    /// interface never waits on the disk and two documents never overwrite each other's
    /// changes. `None` while the file is still being read: the caller asks again on a later
    /// frame (a repaint is requested when it arrives).
    pub fn with<R>(
        state: &AppState,
        ctx: &egui::Context,
        work: impl FnOnce(&mut BreakpointStore) -> R,
    ) -> Option<R> {
        type Shared = Option<(std::path::PathBuf, Option<BreakpointStore>)>;
        static SHARED: parking_lot::Mutex<Shared> = parking_lot::Mutex::new(None);
        let path = Self::path(state);
        let mut shared = SHARED.lock();
        match &mut *shared {
            Some((p, Some(store))) if *p == path => return Some(work(store)),
            Some((p, None)) if *p == path => return None,
            _ => {}
        }
        *shared = Some((path.clone(), None));
        drop(shared);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let store = Self::read(&path);
            if let Some((p, slot @ None)) = &mut *SHARED.lock()
                && *p == path
            {
                *slot = Some(store);
            }
            ctx.request_repaint();
        });
        None
    }

    /// Reads the file; a missing or unreadable one is an empty store.
    fn read(path: &std::path::Path) -> Self {
        crate::results::file_io::read_limited(path, 16 * 1024 * 1024)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Writes the breakpoints on a background thread, through a temporary file renamed into
    /// place. Each thread writes the latest set asked for, so a slow write never lands after a
    /// newer one.
    pub fn save(&self, state: &AppState) {
        static LATEST: parking_lot::Mutex<Option<(std::path::PathBuf, Vec<u8>)>> =
            parking_lot::Mutex::new(None);
        static WRITING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
        let Ok(text) = serde_json::to_vec_pretty(self) else {
            return;
        };
        *LATEST.lock() = Some((Self::path(state), text));
        std::thread::spawn(|| {
            let _turn = WRITING.lock();
            let Some((path, text)) = LATEST.lock().take() else {
                return;
            };
            if let Err(e) = gogosql_persistence::write_atomic(&path, &text) {
                tracing::warn!(
                    "GGS-GEN-0003: breakpoints not saved to {}: {e}",
                    path.display()
                );
            }
        });
    }
}

/// The debugger's id of the node's routine: the oid on PostgreSQL, `schema.name` elsewhere
/// (Oracle, MySQL, SQL Server; not an Oracle package, whose members are not nodes of their own).
fn routine_id(node: &MetadataNode) -> Option<String> {
    if let Some(oid) = node.attributes.get("oid").filter(|o| !o.is_empty()) {
        return Some(oid.clone());
    }
    let schema = node.schema_name.as_deref().filter(|s| !s.is_empty())?;
    let routine = matches!(
        node.kind,
        MetadataNodeKind::Procedure | MetadataNodeKind::Function
    ) && node.annotation.as_deref() != Some("PACKAGE");
    routine.then(|| format!("{schema}.{}", node.name))
}

impl RoutineDebuggerDocument {
    pub fn new(id: DocumentId, session: Arc<Session>, node: MetadataNode) -> Self {
        let debugger = session.provider().debugger();
        Self {
            id,
            session,
            node,
            debugger,
            stage: Some(Stage::Loading(None)),
            definition: None,
            parameters: Vec::new(),
            values: Vec::new(),
            call_text: None,
            source_lines: None,
            load_error: None,
            snapshot: DebugSnapshot::default(),
            selected_frame: None,
            editing: None,
            scroll_to_line: None,
            restored_values: None,
            saved_lines: None,
            toggled: None,
            anchored: Default::default(),
        }
    }

    /// Restores the values typed in the parameter form (from a work session).
    pub fn with_values(mut self, values: Vec<String>) -> Self {
        self.restored_values = Some(values).filter(|v| !v.is_empty());
        self
    }

    /// Where the breakpoints of a routine are remembered: the debugged routine under its node,
    /// a routine stepped into under its own routine id.
    fn store_key(&self, routine: &str) -> String {
        let connection = super::connection_id(&self.session);
        if Some(routine) == routine_id(&self.node).as_deref() {
            BreakpointStore::key(connection, &self.node)
        } else {
            let key = self.snapshot.key(routine).unwrap_or(routine);
            BreakpointStore::routine_key(connection, key)
        }
    }

    /// The remembered breakpoints to set at start: this routine's and the nested ones'.
    fn saved_breakpoints(&self, store: &BreakpointStore) -> SavedLines {
        let connection = super::connection_id(&self.session);
        let out: Vec<(String, i64)> = match routine_id(&self.node) {
            Some(routine) => store
                .lines(&BreakpointStore::key(connection, &self.node))
                .into_iter()
                .map(|l| (routine.clone(), l))
                .collect(),
            None => Vec::new(),
        };
        (out, store.nested(connection))
    }

    /// Once a routine's source is known (and the remembered breakpoints were set), checks its
    /// saved breakpoints against it: moved lines follow their text, vanished ones are dropped
    /// and the user is told.
    fn anchor(&mut self, state: &AppState, ctx: &egui::Context) {
        if !self.snapshot.breakpoints_restored {
            return;
        }
        let fresh: Vec<(String, String)> = self
            .snapshot
            .sources
            .iter()
            .filter(|(id, _)| !self.anchored.contains(id))
            .cloned()
            .collect();
        if fresh.is_empty() {
            return;
        }
        let Some(mut store) = BreakpointStore::with(state, ctx, |s| s.clone()) else {
            return;
        };
        let mut changed = false;
        for (routine, source) in fresh {
            self.anchored.insert(routine.clone());
            let key = self.store_key(&routine);
            let saved = store.saved(&key).to_vec();
            if saved.is_empty() {
                continue;
            }
            let (kept, dropped) = relocate(&saved, &source);
            if kept == saved {
                continue;
            }
            let is_set = |line: i64| {
                self.snapshot
                    .breakpoints
                    .iter()
                    .any(|(r, l)| *r == routine && *l == line)
            };
            let old: Vec<i64> = saved.iter().map(|b| b.line).collect();
            let new: Vec<i64> = kept.iter().map(|b| b.line).collect();
            for line in old.iter().filter(|l| !new.contains(l) && is_set(**l)) {
                self.send(DebugCommand::ToggleBreakpoint {
                    routine_id: routine.clone(),
                    line: *line,
                });
            }
            for line in new.iter().filter(|l| !old.contains(l) && !is_set(**l)) {
                self.send(DebugCommand::ToggleBreakpoint {
                    routine_id: routine.clone(),
                    line: *line,
                });
            }
            if !dropped.is_empty() {
                let name = self
                    .snapshot
                    .stack
                    .iter()
                    .find(|f| f.routine_id == routine)
                    .map(|f| f.routine_name.clone())
                    .unwrap_or_else(|| routine.clone());
                state.notify_simple(
                    NotificationSeverity::Warning,
                    "Debugger_BreakpointsDropped",
                    Some("Debugger_BreakpointsDroppedText"),
                    &[dropped.len().to_string(), name],
                );
            }
            store.replace(&key, kept);
            changed = true;
        }
        if changed {
            store.save(state);
            self.saved_lines = Some(self.saved_breakpoints(&store));
            BreakpointStore::with(state, ctx, |shared| *shared = store);
        }
    }

    fn controller(&self) -> Option<&DebugController> {
        match &self.stage {
            Some(Stage::Debugging(c)) => Some(c),
            _ => None,
        }
    }

    fn send(&self, command: DebugCommand) {
        if let Some(c) = self.controller() {
            c.send(command);
        }
    }

    /// The call for the values typed in, written again only after they or the definition
    /// change.
    fn call_sql(&mut self) -> &str {
        let (definition, parameters, values, session) = (
            &self.definition,
            &self.parameters,
            &self.values,
            &self.session,
        );
        self.call_text.get_or_insert_with(|| match definition {
            Some(d) => session
                .dialect()
                .write_routine_call(d, &super::object_editor::call_arguments(parameters, values)),
            None => String::new(),
        })
    }

    fn start(&mut self, ctx: &egui::Context) {
        let (Ok(debugger), Some(routine)) = (self.debugger.clone(), routine_id(&self.node)) else {
            return;
        };
        let session = self.session.clone();
        let server_host =
            Some(session.descriptor().parameter("Host", "")).filter(|h| !h.trim().is_empty());
        let repaint = ctx.clone();
        let (breakpoints, nested) = self.saved_lines.clone().unwrap_or_default();
        let controller = DebugController::start(
            debugger,
            Box::new(move || session.open_private_connection(&CancellationToken::none())),
            DebugCall {
                routine_id: routine,
                call_sql: self.call_sql().to_string(),
                server_host,
                breakpoints,
                nested,
            },
            Box::new(move || repaint.request_repaint()),
        );
        self.snapshot = DebugSnapshot::default();
        self.source_lines = None;
        self.anchored.clear();
        self.selected_frame = None;
        self.editing = None;
        self.stage = Some(Stage::Debugging(controller));
    }

    fn poll(&mut self, state: &AppState) {
        match &mut self.stage {
            Some(Stage::Loading(slot @ None)) => {
                let (session, node) = (self.session.clone(), self.node.clone());
                let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
                    .category(BackgroundTaskCategory::Metadata)
                    .owner(session.id().to_string());
                *slot =
                    Some(state.spawn(descriptor, move |_, _| session.routine_definition(&node)));
            }
            Some(Stage::Loading(slot)) => {
                if let Some(answer) = take_finished(slot) {
                    let answer = answer.map_err(|e| e.to_string());
                    match answer {
                        Ok(definition) => {
                            let parameters: Vec<RoutineParameter> = definition
                                .as_ref()
                                .map(|d| {
                                    let mut p: Vec<_> = d
                                        .parameters
                                        .iter()
                                        .filter(|p| {
                                            p.direction != RoutineParameterDirection::Return
                                        })
                                        .cloned()
                                        .collect();
                                    p.sort_by_key(|p| p.position);
                                    p
                                })
                                .unwrap_or_default();
                            self.values = match self.restored_values.take() {
                                Some(v) if v.len() == parameters.len() => v,
                                _ => vec![String::new(); parameters.len()],
                            };
                            self.parameters = parameters;
                            self.definition = definition;
                            self.call_text = None;
                        }
                        Err(e) => self.load_error = Some(e),
                    }
                    self.stage = Some(Stage::Parameters);
                }
            }
            Some(Stage::Closed { seen }) => {
                if let Some(session) = reopened(state, &self.session, seen) {
                    self.session = session;
                    self.load_error = None;
                    self.stage = Some(Stage::Loading(None));
                }
            }
            Some(Stage::Debugging(c)) if c.revision() != self.snapshot.revision => {
                let fresh = c.snapshot();
                let before = self.current_line();
                self.snapshot = fresh;
                if self.current_line() != before {
                    self.selected_frame = None;
                    self.scroll_to_line = self.current_line().map(|(_, l)| l);
                }
            }
            _ => {}
        }
    }

    /// The routine and line shown: the selected frame's, else where the target stopped.
    fn current_line(&self) -> Option<(String, i64)> {
        if let Some(frame) = self.selected_frame.and_then(|i| self.snapshot.stack.get(i)) {
            return Some((frame.routine_id.clone(), frame.line));
        }
        match &self.snapshot.phase {
            DebugPhase::Paused(l) => Some((l.routine_id.clone(), l.line)),
            _ => None,
        }
    }

    fn parameters_ui(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        if let Some(error) = &self.load_error {
            widgets::field_error(ui, error.clone());
        }
        if self.definition.is_none() {
            widgets::placeholder(ui, t("Designer_CannotRead"));
            return;
        }
        if routine_id(&self.node).is_none() {
            widgets::placeholder(ui, t("Debugger_NoRoutineId"));
            return;
        }
        let mut start = false;
        egui::Frame::new().inner_margin(16.0).show(ui, |ui| {
            widgets::section_header(ui, t("Debugger_Parameters"));
            if !self
                .parameters
                .iter()
                .any(|p| p.direction != RoutineParameterDirection::Out)
            {
                ui.label(RichText::new(t("Routine_NoParameters")).color(p.ink_muted));
            }
            let mut changed = false;
            egui::Grid::new(("debug_params", self.id))
                .num_columns(3)
                .spacing(vec2(12.0, 6.0))
                .show(ui, |ui| {
                    for (parameter, value) in self.parameters.iter().zip(self.values.iter_mut()) {
                        if parameter.direction == RoutineParameterDirection::Out {
                            continue;
                        }
                        let name = if parameter.name.is_empty() {
                            tf("Routine_PositionalParameter", &[&parameter.position])
                        } else {
                            parameter.name.clone()
                        };
                        let label = ui.label(name);
                        ui.label(RichText::new(&parameter.type_name).color(p.ink_muted));
                        if ui
                            .add(egui::TextEdit::singleline(value).desired_width(260.0))
                            .labelled_by(label.id)
                            .changed()
                        {
                            changed = true;
                        }
                        ui.end_row();
                    }
                });
            widgets::hint(ui, t("Routine_ValueHint"));
            ui.add_space(8.0);
            if changed {
                self.call_text = None;
            }
            ui.label(
                RichText::new(self.call_sql())
                    .monospace()
                    .color(p.ink_muted),
            );
            ui.add_space(8.0);
            // The remembered breakpoints are set at start, so it waits for them to be read.
            if widgets::button_enabled(
                ui,
                self.saved_lines.is_some(),
                Some(icons::PLAY),
                t("Debugger_Start"),
            )
            .clicked()
            {
                start = true;
            }
        });
        if start {
            self.start(ui.ctx());
        }
    }

    fn is_paused(&self) -> bool {
        matches!(self.snapshot.phase, DebugPhase::Paused(_))
    }

    /// A session is running or paused (Stop applies).
    fn is_live(&self) -> bool {
        matches!(
            self.snapshot.phase,
            DebugPhase::Paused(_) | DebugPhase::Running | DebugPhase::Starting
        ) && self.controller().is_some()
    }

    /// Carries out a debugger action, from the toolbar or a shortcut
    /// ([`crate::commands::AppCommand::Debugger`]). An action the current phase does not allow
    /// (stepping while running) does nothing, and keys do nothing while a variable is being
    /// edited.
    pub fn debug_action(&mut self, action: DebuggerAction) {
        let allowed = match action {
            DebuggerAction::Stop => self.is_live(),
            _ => self.is_paused(),
        };
        if !allowed || self.editing.is_some() {
            return;
        }
        self.send(match action {
            DebuggerAction::StepInto => DebugCommand::StepInto,
            DebuggerAction::StepOver => DebugCommand::StepOver,
            DebuggerAction::Continue => DebugCommand::Continue,
            DebuggerAction::Stop => DebugCommand::Stop,
        });
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        let (paused, live) = (self.is_paused(), self.is_live());
        let mut command = None;
        let mut restart = false;
        widgets::toolbar(ui, |ui| {
            ui.label(RichText::new(&self.node.name).family(theme::semibold_family()));
            if self.debugger.as_ref().is_ok_and(|d| d.is_emulated()) {
                ui.label(
                    RichText::new(t("Debugger_Emulated")).color(Palette::of(ui.ctx()).warning),
                )
                .on_hover_text(t("Debugger_EmulatedHint"));
            }
            widgets::toolbar_separator(ui);
            if widgets::button_enabled(ui, paused, Some(icons::ARROW_DOWN), t("Debugger_StepInto"))
                .on_hover_text(shortcut(&gestures::DEBUG_STEP_INTO))
                .clicked()
            {
                command = Some(DebuggerAction::StepInto);
            }
            if widgets::button_enabled(
                ui,
                paused,
                Some(egui_phosphor::regular::ARROW_ARC_RIGHT),
                t("Debugger_StepOver"),
            )
            .on_hover_text(shortcut(&gestures::DEBUG_STEP_OVER))
            .clicked()
            {
                command = Some(DebuggerAction::StepOver);
            }
            if widgets::button_enabled(ui, paused, Some(icons::PLAY), t("Debugger_Continue"))
                .on_hover_text(shortcut(&gestures::DEBUG_CONTINUE))
                .clicked()
            {
                command = Some(DebuggerAction::Continue);
            }
            if widgets::button_enabled(ui, live, Some(icons::STOP), t("Debugger_Stop"))
                .on_hover_text(shortcut(&gestures::DEBUG_STOP))
                .clicked()
            {
                command = Some(DebuggerAction::Stop);
            }
            widgets::toolbar_separator(ui);
            if widgets::button_enabled(ui, !live, Some(icons::REFRESH), t("Debugger_Restart"))
                .clicked()
            {
                restart = true;
            }
            widgets::toolbar_separator(ui);
            let p = Palette::of(ui.ctx());
            let (text, color) = match &self.snapshot.phase {
                DebugPhase::Starting => (t("Debugger_Waiting").to_string(), p.ink_muted),
                DebugPhase::Running => (t("Debugger_Running").to_string(), p.accent),
                DebugPhase::Paused(l) => (tf("Debugger_PausedAt", &[&l.line]), p.warning),
                DebugPhase::Finished => (t("Debugger_Finished").to_string(), p.success),
                DebugPhase::Failed(_) | DebugPhase::Unavailable { .. } => {
                    (t("Debugger_Failed").to_string(), p.danger)
                }
            };
            widgets::soft_badge(ui, &text, color);
        });
        if let Some(action) = command {
            self.debug_action(action);
        }
        if restart {
            self.stage = Some(Stage::Parameters);
            self.snapshot = DebugSnapshot::default();
        }
    }

    fn source_ui(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        let Some((routine, line)) = self
            .current_line()
            .or_else(|| self.snapshot.sources.first().map(|(id, _)| (id.clone(), 0)))
        else {
            widgets::placeholder(ui, t("Debugger_NoSource"));
            return;
        };
        let source = self.snapshot.source(&routine).unwrap_or_default();
        let fresh = self
            .source_lines
            .as_ref()
            .is_some_and(|(r, revision, _)| *r == routine && *revision == self.snapshot.revision);
        if !fresh {
            let lines = source.lines().map(|l| l.replace('\t', "    ")).collect();
            self.source_lines = Some((routine.clone(), self.snapshot.revision, lines));
        }
        let lines = self
            .source_lines
            .as_ref()
            .map(|(_, _, lines)| lines.as_slice())
            .unwrap_or_default();
        let breakpoints: Vec<i64> = self
            .snapshot
            .breakpoints
            .iter()
            .filter(|(r, _)| *r == routine)
            .map(|(_, l)| *l)
            .collect();
        let font = FontId::monospace(13.0);
        let row_height = ui.fonts_mut(|f| f.row_height(&font)) + 2.0;
        let stride = row_height + ui.spacing().item_spacing.y;
        let mut toggle = None;
        let mut area = egui::ScrollArea::both()
            .id_salt(("debug_source", self.id))
            .auto_shrink([false, false]);
        if let Some(target) = self.scroll_to_line.take() {
            // Only the rows in view are laid out, so the line is reached by its offset.
            let offset = stride * (target - 1).max(0) as f32 - ui.available_height() / 2.0;
            area = area.vertical_scroll_offset(offset.max(0.0));
        }
        area.show_rows(ui, row_height, lines.len(), |ui, range| {
            for index in range {
                let text = lines[index].as_str();
                let number = index as i64 + 1;
                let (rect, _) = ui.allocate_exact_size(
                    vec2(ui.available_width().max(600.0), row_height),
                    Sense::hover(),
                );
                let gutter = egui::Rect::from_min_size(rect.min, vec2(22.0, row_height));
                let gutter_response =
                    ui.interact(gutter, ui.scope_id().with(("bp", number)), Sense::click());
                if gutter_response.clicked() {
                    toggle = Some(number);
                }
                let painter = ui.painter_at(rect);
                if number == line {
                    painter.rect_filled(rect, 0.0, p.warning.gamma_multiply(0.25));
                }
                if breakpoints.contains(&number) {
                    painter.circle_filled(gutter.center(), 5.0, p.danger);
                } else if gutter_response.hovered() {
                    painter.circle_stroke(gutter.center(), 5.0, (1.0, p.danger));
                }
                painter.text(
                    rect.min + vec2(26.0, 1.0),
                    egui::Align2::LEFT_TOP,
                    format!("{number:>4}"),
                    font.clone(),
                    p.ink_muted,
                );
                let color = if number == line {
                    p.ink
                } else {
                    p.ink.gamma_multiply(0.9)
                };
                painter.text(
                    rect.min + vec2(70.0, 1.0),
                    egui::Align2::LEFT_TOP,
                    text,
                    font.clone(),
                    color,
                );
            }
        });
        if let Some(number) = toggle {
            self.toggled = Some((routine.clone(), number));
            self.send(DebugCommand::ToggleBreakpoint {
                routine_id: routine,
                line: number,
            });
        }
    }

    fn side_ui(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        let paused = matches!(self.snapshot.phase, DebugPhase::Paused(_));
        widgets::section_header(ui, t("Debugger_CallStack"));
        let mut select = None;
        for (index, frame) in self.snapshot.stack.iter().enumerate() {
            let selected = self.selected_frame.unwrap_or(0) == index;
            if widgets::list_row(ui, selected, 22.0, &frame.routine_name, |ui| {
                ui.label(format!("{}  :{}", frame.routine_name, frame.line));
            })
            .on_hover_text(&frame.arguments)
            .clicked()
            {
                select = Some(index);
            }
        }
        if let Some(i) = select {
            self.selected_frame = Some(i);
            self.scroll_to_line = self.snapshot.stack.get(i).map(|f| f.line);
        }
        ui.add_space(8.0);
        widgets::section_header(ui, t("Debugger_Variables"));
        if paused {
            widgets::hint(ui, t("Debugger_EditHint"));
        }
        let mut deposit: Option<(DebugVariable, String)> = None;
        egui::Grid::new(("debug_vars", self.id))
            .num_columns(3)
            .striped(true)
            .show(ui, |ui| {
                for (index, variable) in self.snapshot.variables.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(&variable.name);
                        match variable.class {
                            VariableClass::Argument => {
                                ui.label(
                                    RichText::new(t("Debugger_Argument"))
                                        .size(11.0)
                                        .color(p.ink_muted),
                                );
                            }
                            VariableClass::Local => {}
                            VariableClass::Other => {
                                ui.label(RichText::new("·").color(p.ink_muted));
                            }
                        }
                    });
                    ui.label(RichText::new(&variable.type_name).color(p.ink_muted));
                    match &mut self.editing {
                        Some((i, text)) if *i == index => {
                            let response = widgets::name_field(
                                ui.add(egui::TextEdit::singleline(text).desired_width(140.0)),
                                &variable.name,
                            );
                            if response.lost_focus() {
                                if ui.input(|i| i.key_pressed(Key::Enter)) {
                                    deposit = Some((variable.clone(), text.clone()));
                                }
                                self.editing = None;
                            } else {
                                response.request_focus();
                            }
                        }
                        _ => {
                            let shown = variable.value.as_deref().unwrap_or("NULL");
                            let color = if variable.value.is_none() {
                                p.ink_faint
                            } else {
                                p.ink
                            };
                            let response = ui.add(
                                egui::Label::new(RichText::new(shown).monospace().color(color))
                                    .sense(Sense::click()),
                            );
                            if paused && !variable.is_const && response.double_clicked() {
                                self.editing =
                                    Some((index, variable.value.clone().unwrap_or_default()));
                            }
                        }
                    }
                    ui.end_row();
                }
            });
        if let Some((variable, value)) = deposit {
            self.send(DebugCommand::Deposit { variable, value });
        }
        if let Some(notice) = &self.snapshot.notice {
            widgets::field_error(ui, crate::results::cards::coded_error_text(notice));
        }
    }

    fn outcome_ui(&self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        match &self.snapshot.phase {
            DebugPhase::Failed(error) => {
                widgets::field_error(ui, crate::results::cards::coded_error_text(error));
            }
            DebugPhase::Unavailable { reason_key, hint } => {
                ui.label(RichText::new(t(reason_key)).color(p.danger));
                if let Some(hint) = hint {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(hint).monospace());
                        if ui.small_button(icons::COPY).clicked() {
                            ui.ctx().copy_text(hint.clone());
                        }
                    });
                }
            }
            _ => {}
        }
        let Some(outcome) = &self.snapshot.outcome else {
            return;
        };
        widgets::section_header(ui, t("Debugger_Result"));
        if let Some(error) = &outcome.error {
            widgets::field_error(ui, crate::results::cards::coded_error_text(error));
        }
        for message in &outcome.messages {
            ui.label(RichText::new(message).color(p.ink_muted));
        }
        for (set, (columns, rows)) in outcome.row_sets.iter().enumerate() {
            egui::Grid::new(("debug_result", self.id, set))
                .striped(true)
                .show(ui, |ui| {
                    for c in columns {
                        ui.label(RichText::new(c).family(theme::semibold_family()));
                    }
                    ui.end_row();
                    for row in rows.iter().take(200) {
                        for cell in row {
                            ui.label(RichText::new(cell).monospace());
                        }
                        ui.end_row();
                    }
                });
        }
    }
}

/// The shortcut in force for a debugger action, as the platform writes it.
fn shortcut(default: &egui::KeyboardShortcut) -> String {
    gestures::text(&gestures::effective(default))
}

impl Document for RoutineDebuggerDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn title(&self) -> String {
        tf("Debugger_Title", &[&self.node.name])
    }

    fn hash_title(&self, h: &mut dyn std::hash::Hasher) {
        h.write(self.node.name.as_bytes());
    }

    fn icon(&self) -> &'static str {
        egui_phosphor::regular::BUG
    }

    fn session(&self) -> Option<Arc<Session>> {
        Some(self.session.clone())
    }

    fn on_close(&mut self, _state: &mut AppState) {
        // Dropping the controller stops the target.
        self.stage = None;
    }

    fn on_session_closed(&mut self, session_id: uuid::Uuid) {
        // Whatever ran stops (dropping the controller stops the target, a read in progress
        // is cancelled), and the tab waits for the connection to be open again; the values
        // typed in are kept for the routine read then.
        if session_id != self.session.id() {
            return;
        }
        if let Some(Stage::Loading(Some(pending))) = &self.stage {
            pending.cancel();
        }
        if !self.values.is_empty() {
            self.restored_values = Some(self.values.clone());
        }
        self.stage = Some(Stage::Closed { seen: None });
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        Some(super::snapshot::DocumentSnapshot::RoutineDebugger {
            connection_id: super::connection_id(&self.session),
            database: super::database_of(&self.session),
            node: self.node.clone(),
            values: self.values.clone(),
        })
    }

    fn as_debugger(&mut self) -> Option<&mut RoutineDebuggerDocument> {
        Some(self)
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        if let Err(key) = &self.debugger {
            widgets::placeholder(ui, t(key));
            return;
        }
        let ctx = ui.ctx().clone();
        if self.saved_lines.is_none() {
            self.saved_lines =
                BreakpointStore::with(state, &ctx, |store| self.saved_breakpoints(store));
        }
        if let Some((routine, line)) = self.toggled.take() {
            let text = self
                .snapshot
                .source(&routine)
                .and_then(|s| line_text(s, line))
                .map(str::to_string);
            let key = self.store_key(&routine);
            let saved = BreakpointStore::with(state, &ctx, |store| {
                store.toggle(&key, line, text.as_deref());
                store.save(state);
                self.saved_breakpoints(store)
            });
            match saved {
                Some(saved) => self.saved_lines = Some(saved),
                // Still reading the file: the toggle is remembered on a later frame.
                None => self.toggled = Some((routine, line)),
            }
        }
        self.poll(state);
        self.anchor(state, &ctx);
        match &self.stage {
            Some(Stage::Loading(_)) | None => {
                ui.spinner();
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
            Some(Stage::Parameters) => self.parameters_ui(ui),
            Some(Stage::Closed { .. }) => {
                widgets::placeholder(ui, t("Debugger_SessionClosed"));
                ui.vertical_centered(|ui| {
                    if ui.button(t("Debugger_Reconnect")).clicked() {
                        state.send(AppCommand::Connect(self.session.descriptor().clone()));
                    }
                });
            }
            Some(Stage::Debugging(_)) => {
                self.toolbar(ui);
                let outcome_shown = self.snapshot.outcome.is_some()
                    || matches!(
                        self.snapshot.phase,
                        DebugPhase::Failed(_) | DebugPhase::Unavailable { .. }
                    );
                if outcome_shown {
                    egui::Panel::bottom(egui::Id::unique(("debug_outcome", self.id)))
                        .resizable(true)
                        .default_size(160.0)
                        .show(ui, |ui| {
                            egui::ScrollArea::both()
                                .id_salt(("debug_outcome_scroll", self.id))
                                .show(ui, |ui| self.outcome_ui(ui));
                        });
                }
                egui::Panel::right(egui::Id::unique(("debug_side", self.id)))
                    .resizable(true)
                    .default_size(320.0)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt(("debug_side_scroll", self.id))
                            .show(ui, |ui| self.side_ui(ui));
                    });
                ui.with_layout(Layout::top_down(Align::Min), |ui| self.source_ui(ui));
            }
        }
    }
}

/// An open session of `closed`'s connection: `closed` itself when it was reopened, else one
/// in the connection list. The list is read only when its revision differs from `seen`.
fn reopened(
    state: &AppState,
    closed: &Arc<Session>,
    seen: &mut Option<u64>,
) -> Option<Arc<Session>> {
    if closed.is_open() {
        return Some(closed.clone());
    }
    let revision = state.connections.revision();
    if *seen == Some(revision) {
        return None;
    }
    *seen = Some(revision);
    let connection = super::connection_id(closed);
    state
        .connections
        .sessions()
        .into_iter()
        .find(|s| super::connection_id(s) == connection && s.is_open())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn debugger(provider: &str) -> RoutineDebuggerDocument {
        let registry = gogosql_providers::registry();
        let id = gogosql_abstractions::ProviderId::new(provider);
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "d".into(),
            provider_id: id.clone(),
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        let session = Arc::new(Session::new(
            registry.get_required(&id).expect("provider"),
            descriptor,
        ));
        let node = MetadataNode::new("f", "f", MetadataNodeKind::Function);
        RoutineDebuggerDocument::new(1, session, node)
    }

    #[test]
    fn a_closed_session_waits_and_a_reconnected_one_reads_the_routine_again() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::documents::test_support::state(dir.path());
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "d".into(),
            provider_id: gogosql_abstractions::ProviderId::new("sqlite"),
            parameters: [(
                "DataSource".to_string(),
                dir.path().join("d.db").to_string_lossy().into_owned(),
            )]
            .into_iter()
            .collect(),
            environment: Default::default(),
            is_read_only: false,
        };
        let first = state
            .connections
            .connect(&descriptor, &Default::default())
            .expect("sqlite opens");
        let node = MetadataNode::new("f", "f", MetadataNodeKind::Function);
        let mut doc = RoutineDebuggerDocument::new(1, first.clone(), node);
        doc.values = vec!["7".into()];
        state.connections.disconnect(first.id());
        doc.on_session_closed(first.id());
        assert!(matches!(doc.stage, Some(Stage::Closed { .. })));
        // Polled while closed: nothing is read, no error is shown, and it keeps waiting.
        for _ in 0..3 {
            doc.poll(&state);
        }
        assert!(matches!(doc.stage, Some(Stage::Closed { seen: Some(_) })));
        assert!(doc.load_error.is_none());
        // "Reconnect" connects the same connection again: the tab moves to the new session.
        let second = state
            .connections
            .connect(&descriptor, &Default::default())
            .expect("sqlite opens again");
        doc.poll(&state);
        assert_eq!(doc.session.id(), second.id());
        assert!(matches!(doc.stage, Some(Stage::Loading(None))));
        assert_eq!(doc.restored_values.as_deref(), Some(&["7".to_string()][..]));
    }

    #[test]
    fn another_session_closing_changes_nothing() {
        let mut doc = debugger("postgresql");
        doc.stage = Some(Stage::Parameters);
        doc.on_session_closed(uuid::Uuid::new_v4());
        assert!(matches!(doc.stage, Some(Stage::Parameters)));
    }

    #[test]
    fn breakpoints_toggle_per_routine_and_empty_routines_are_forgotten() {
        let mut store = BreakpointStore::default();
        store.toggle("c/f", 7, Some("  x := 1;"));
        store.toggle("c/f", 3, None);
        store.toggle("c/g", 1, None);
        assert_eq!(store.lines("c/f"), [3, 7]);
        assert_eq!(store.saved("c/f")[1].text.as_deref(), Some("x := 1;"));
        store.toggle("c/f", 7, None);
        assert_eq!(store.lines("c/f"), [3]);
        store.toggle("c/g", 1, None);
        assert!(!store.routines.contains_key("c/g"));
        let json = serde_json::to_string(&store).unwrap();
        assert_eq!(
            serde_json::from_str::<BreakpointStore>(&json).unwrap(),
            store
        );
    }

    #[test]
    fn nested_routines_are_remembered_under_their_own_id() {
        let c = uuid::Uuid::nil();
        let mut store = BreakpointStore::default();
        store.toggle(&BreakpointStore::routine_key(c, "1234"), 5, Some("y"));
        store.toggle(&BreakpointStore::routine_key(c, "99"), 2, Some("z"));
        store.toggle(&format!("{c}/node"), 1, Some("a"));
        store.toggle(
            &BreakpointStore::routine_key(uuid::Uuid::max(), "7"),
            1,
            None,
        );
        store.toggle(&BreakpointStore::routine_key(c, "1234"), 9, Some("w"));
        store.toggle(
            &BreakpointStore::routine_key(c, "it.f(integer)"),
            4,
            Some("v"),
        );
        assert_eq!(
            store.nested(c),
            [
                ("1234".to_string(), vec![5, 9]),
                ("99".to_string(), vec![2]),
                ("it.f(integer)".to_string(), vec![4])
            ]
        );
    }

    #[test]
    fn old_files_with_bare_lines_still_load() {
        let store: BreakpointStore =
            serde_json::from_str(r#"{"routines":{"c/f":[3,{"line":7,"text":"x"}]}}"#).unwrap();
        assert_eq!(store.lines("c/f"), [3, 7]);
        assert_eq!(store.saved("c/f")[0].text, None);
    }

    #[test]
    fn saved_breakpoints_follow_their_text_or_are_dropped() {
        let bp = |line, text: &str| SavedBreakpoint {
            line,
            text: Some(text.into()),
        };
        let source = "begin\n  a := 1;\n  b := 2;\n  c := 3;\n  b := 2;\nend";
        // Unchanged, moved (to the nearest copy), vanished, and one saved without its text (adopts it).
        let (kept, dropped) = relocate(
            &[
                bp(2, "a := 1;"),
                bp(6, "b := 2;"),
                bp(3, "gone;"),
                SavedBreakpoint {
                    line: 4,
                    text: None,
                },
            ],
            source,
        );
        assert_eq!(kept, [bp(2, "a := 1;"), bp(4, "c := 3;"), bp(5, "b := 2;")]);
        assert_eq!(dropped, [bp(3, "gone;")]);
        // A text-less line past the end is dropped too.
        let (kept, dropped) = relocate(
            &[SavedBreakpoint {
                line: 40,
                text: None,
            }],
            source,
        );
        assert!(kept.is_empty() && dropped.len() == 1);
    }
}
