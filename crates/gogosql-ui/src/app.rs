//! The application shell:
//! the frameless window's layout — title bar, dock, status bar, overlays, toasts — the global
//! shortcuts, and the one place every [`AppCommand`] is dispatched.

use crate::commands::{AppCommand, EditorRequest, ExecuteScope};
use crate::docking::{self, ShellTabViewer, Tab, ToolKind};
use crate::documents::data_editor::DataEditorDocument;
use crate::documents::sql_editor::{SqlEditorDocument, TitleSource};
use crate::documents::welcome::WelcomeDocument;
use crate::documents::{Document, DocumentId, DocumentIds};
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::gestures;
use crate::i18n::{t, tf};
use crate::overlays::OverlayStack;
use crate::overlays::confirmation::Confirmation;
use crate::phase2::{self, Phase2Outcome};
use crate::shell::{resize, statusbar, titlebar, toasts};
use crate::state::AppState;
use crate::stores::Stores;
use crate::tasks::Pending;
use crate::theme::{self, Palette};
use crate::tools::Tools;
use egui::{CornerRadius, Rect, UiBuilder, ViewportCommand};
use egui_dock::{DockArea, DockState};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ConnectionDescriptor, MetadataNode,
    NotificationSeverity, ScriptKind, WindowPlacement,
};
use gogosql_core::AppPaths;
use gogosql_data::Session;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

struct ScriptJob {
    pending: Pending<Option<String>>,
    session: Arc<Session>,
    node: MetadataNode,
    kind: ScriptKind,
}

/// Scripted screenshots (GOGOSQL_DEMO), only in builds with the `demo` feature.
#[cfg(feature = "demo")]
pub(crate) mod demo;

pub(crate) mod closing;
/// Work sessions and the rest of the workbench's shell side.
pub(crate) mod work;

/// Saving, forgetting and reloading connections, off the interface thread.
mod saved_connections;

pub struct GoGoSqlApp {
    state: AppState,
    dock: DockState<Tab>,
    tools: Tools,
    tab_titles: docking::TabTitles,
    overlays: OverlayStack,
    toasts: toasts::ToastQueue,
    ids: DocumentIds,
    untitled: usize,
    dialogs: Vec<PendingDialog>,
    connecting: Vec<(uuid::Uuid, Pending<Arc<Session>>)>,
    scripting: Vec<ScriptJob>,
    disconnecting: Vec<(uuid::Uuid, Pending<()>)>,
    /// Script files being read or written in the background.
    file_jobs: Vec<FileJob>,
    active_document: Option<DocumentId>,
    known_sessions: HashSet<uuid::Uuid>,
    /// Last frame's set, reused to build the next one without allocating.
    session_scratch: HashSet<uuid::Uuid>,
    /// The localization version the dock's splitter name was set for.
    splitter_culture: Option<u64>,
    quitting: bool,
    /// The quit in progress (**State**, GoF): resolving open transactions, then closing the
    /// connections, both in the background so a dead network never freezes the window.
    quit: QuitState,
    placement: Option<WindowPlacement>,
    work: work::WorkState,
    /// Documents waiting for their save before they close.
    closing: closing::Closing,
    /// Changes to the saved connections, run in the background one batch at a time.
    saved_connections: saved_connections::SavedConnections,
    /// The explorer layout the Connections panel was last matched to (`None`: not yet), and
    /// where that panel was when a layout listing connections hid it.
    connections_panel: (
        Option<gogosql_abstractions::ExplorerLayout>,
        Option<docking::HiddenTool>,
    ),
    /// The minimized tool panel sliding over the workspace, if any.
    peek: Option<ToolKind>,
    #[cfg(feature = "demo")]
    demo: Option<demo::Demo>,
}

impl GoGoSqlApp {
    pub fn new(cc: &eframe::CreationContext<'_>, paths: AppPaths, stores: Stores) -> Self {
        let ctx = cc.egui_ctx.clone();
        ctx.set_fonts(crate::fonts::definitions());
        theme::install(&ctx);
        let placement = stores.load_window_placement();
        let mut state = AppState::new(ctx, paths, stores);
        let mut saved_connections = saved_connections::SavedConnections::default();
        match state.stores.load_connections() {
            Ok(saved) => {
                state.set_saved_connections(saved);
                saved_connections.mark_loaded(state.stores.connections_file());
            }
            Err(error) => {
                state.report(&error, "Connection_SavedLoadFailed");
            }
        }
        let mut ids = DocumentIds::default();
        let welcome: Box<dyn Document> = Box::new(WelcomeDocument::new(ids.next_id()));
        // The layout of the last run, when there is one that reads; the default otherwise.
        let saved_layout =
            std::fs::read_to_string(state.paths.user_data_dir().join(docking::LAYOUT_FILE)).ok();
        let dock = match saved_layout {
            Some(json) => docking::layout_from_json(&json, vec![welcome])
                .unwrap_or_else(docking::default_layout),
            None => docking::default_layout(vec![welcome]),
        };
        Self {
            state,
            dock,
            tools: Tools::default(),
            tab_titles: docking::TabTitles::default(),
            overlays: OverlayStack::default(),
            toasts: toasts::ToastQueue::default(),
            ids,
            untitled: 0,
            dialogs: Vec::new(),
            connecting: Vec::new(),
            scripting: Vec::new(),
            disconnecting: Vec::new(),
            file_jobs: Vec::new(),
            active_document: None,
            known_sessions: HashSet::new(),
            session_scratch: HashSet::new(),
            splitter_culture: None,
            quitting: false,
            quit: QuitState::Running,
            placement,
            work: work::WorkState::default(),
            closing: closing::Closing::default(),
            saved_connections,
            connections_panel: (None, None),
            peek: None,
            #[cfg(feature = "demo")]
            demo: demo::Demo::from_env(),
        }
        .started()
    }

    /// Hides the Connections panel while the explorer layout lists the connections itself, and
    /// puts it back where it was on returning to the default layout. Acts only when the layout
    /// changes, so a panel the user opens by hand meanwhile stays open.
    fn sync_connections_panel(&mut self) {
        let layout = self.state.settings.ext.explorer_layout;
        let previous = self.connections_panel.0.replace(layout);
        if previous == Some(layout) {
            return;
        }
        if crate::tools::explorer::lists_connections(layout) {
            if let Some(hidden) = docking::hide_tool(&mut self.dock, ToolKind::Connections) {
                self.connections_panel.1 = Some(hidden);
            }
        } else if previous.is_some() {
            // At startup the saved dock is left as the user arranged it.
            let hidden = self.connections_panel.1.take();
            docking::restore_tool(&mut self.dock, ToolKind::Connections, hidden);
        }
    }

    /// Brings a tool panel forward: a minimized one slides out of its strip, a closed one is
    /// docked again.
    fn show_tool(&mut self, kind: ToolKind) {
        if docking::minimized_index(&self.dock, kind).is_some() {
            self.peek = Some(kind);
        } else {
            docking::show_tool(&mut self.dock, kind);
        }
    }

    /// The update steps of a start: "Updated to", "Retry", or the check when it is on. Only the
    /// real app calls it (`run`), so tests never reach the network.
    pub fn start_updates(&mut self) {
        crate::updates::on_start(&mut self.state);
    }

    /// Restores the last work session once the shell exists.
    fn started(mut self) -> Self {
        work::startup(&mut self);
        self
    }

    // ---- documents -------------------------------------------------------------------------

    fn open(&mut self, document: Box<dyn Document>) {
        work::before_open(self);
        self.active_document = Some(document.id());
        docking::open_document(&mut self.dock, document);
    }

    fn active_doc_mut(&mut self) -> Option<&mut Box<dyn Document>> {
        let id = self.active_document?;
        docking::document_mut(&mut self.dock, id)
    }

    fn active_editor(&mut self) -> Option<&mut SqlEditorDocument> {
        self.active_doc_mut().and_then(|d| d.as_sql_editor())
    }

    /// Brings the editor already bound to `path` to the front; `false` when none is open.
    /// Every way of opening a script file goes through here, so a file is never open twice.
    pub(crate) fn focus_open_file(&mut self, path: &std::path::Path) -> bool {
        let open = docking::documents(&self.dock)
            .find(|d| d.file_path() == Some(path))
            .map(|d| d.id());
        match open {
            Some(id) => {
                docking::focus_document(&mut self.dock, id);
                self.active_document = Some(id);
                true
            }
            None => false,
        }
    }

    fn new_query(&mut self, request: EditorRequest) {
        if let Some(path) = &request.path
            && self.focus_open_file(path)
        {
            return;
        }
        let session = request.session.clone().or_else(|| {
            self.state
                .active_session
                .or(self.state.explorer_session)
                .and_then(|id| self.state.find_session(id))
        });
        let id = self.ids.next_id();
        let title = match (&request.title, &request.path) {
            (_, Some(path)) => TitleSource::File(path.clone()),
            (Some(title), None) => TitleSource::Custom(title.clone()),
            (None, None) => {
                self.untitled += 1;
                TitleSource::Untitled(self.untitled)
            }
        };
        let mut doc =
            SqlEditorDocument::new(id, title, request.sql.clone().unwrap_or_default(), session);
        if let Some(path) = request.path.clone() {
            doc = doc.with_path(path);
        }
        if request.run {
            doc = doc.run_on_open();
        }
        self.open(Box::new(doc));
    }

    /// Takes a document away for good, without asking: the question is asked before, by
    /// [`closing`].
    fn remove_document(&mut self, id: DocumentId) {
        work::on_close_document(self, id);
        let Some(doc) = docking::document_mut(&mut self.dock, id) else {
            return;
        };
        doc.on_close(&mut self.state);
        if let Some(path) = self.dock.find_tab_from(|t| t.document_id() == Some(id)) {
            self.dock.remove_tab(path);
        }
        if self.active_document == Some(id) {
            self.active_document = None;
        }
    }

    /// Whether the shell is writing an SQL editor's file, or waits for its Save dialog.
    fn saving_file(&self, id: DocumentId) -> bool {
        self.file_jobs
            .iter()
            .any(|j| matches!(j, FileJob::Save { document, .. } if *document == id))
            || self
                .dialogs
                .iter()
                .any(|d| d.purpose == DialogPurpose::SaveScript { document: id })
    }

    /// Writes the dock layout for the next run (at exit; a layout is a preference, so a
    /// failure is only logged). The write is atomic, so a kill during exit never leaves a
    /// truncated file behind.
    /// Arranges the panels around the open documents: as `saved`, or as by default.
    fn arrange(&mut self, saved: Option<&str>) {
        let front = self.active_document;
        let old = std::mem::replace(&mut self.dock, DockState::new(Vec::new()));
        let mut documents: Vec<Box<dyn Document>> = into_tabs(old)
            .into_iter()
            .filter_map(|tab| match tab {
                Tab::Document(d) => Some(d),
                Tab::Tool(_) => None,
            })
            .collect();
        if documents.is_empty() {
            documents.push(Box::new(WelcomeDocument::new(self.ids.next_id())));
        }
        self.dock = match saved {
            Some(json) => {
                docking::layout_from_json(json, documents).unwrap_or_else(docking::default_layout)
            }
            None => docking::default_layout(documents),
        };
        if let Some(id) = front {
            docking::focus_document(&mut self.dock, id);
        }
        self.peek = None;
    }

    /// **Memento** (GoF): the panels' arrangement kept by name in the settings, and put back.
    fn panel_layout(&mut self, action: crate::commands::PanelLayoutAction) {
        use crate::commands::PanelLayoutAction as A;
        use crate::overlays::panel_layouts::{PanelLayouts, position};
        let layouts = &mut self.state.settings.ext.panel_layouts;
        match action {
            A::Manage => {
                let now = self.state.ctx.input(|i| i.time);
                self.overlays.push(Box::new(PanelLayouts), now);
                return;
            }
            A::Apply(name) => {
                if let Some(at) = position(layouts, &name) {
                    let dock = layouts[at].dock.clone();
                    self.arrange(Some(&dock));
                }
                return;
            }
            A::Save(name) => {
                let Some(dock) = docking::layout_to_json(&self.dock) else {
                    return;
                };
                match position(layouts, &name) {
                    Some(at) => layouts[at].dock = dock,
                    None => layouts.push(gogosql_abstractions::PanelLayout { name, dock }),
                }
            }
            A::Rename { from, to } => {
                let taken = position(layouts, &to);
                match position(layouts, &from) {
                    Some(at) if taken.is_none_or(|t| t == at) => layouts[at].name = to,
                    _ => return,
                }
            }
            A::Delete(name) => match position(layouts, &name) {
                Some(at) => {
                    layouts.remove(at);
                }
                None => return,
            },
        }
        self.state.save_settings();
    }

    fn save_layout(&self) {
        let Some(json) = docking::layout_to_json(&self.dock) else {
            return;
        };
        let path = self.state.paths.user_data_dir().join(docking::LAYOUT_FILE);
        if let Err(error) = gogosql_persistence::write_atomic(&path, json.as_bytes()) {
            tracing::warn!(target: "gogosql_ui", "The layout could not be saved to {}: {error}", path.display());
        }
    }

    fn now(&self) -> f64 {
        self.state.ctx.input(|i| i.time)
    }

    /// Writes an editor's text to `path` on a background task (atomically: a failed write
    /// leaves the previous file whole); the editor is marked saved when the write lands.
    fn write_editor(&mut self, id: DocumentId, path: PathBuf) {
        let Some(doc) = docking::document_mut(&mut self.dock, id) else {
            return;
        };
        let Some(editor) = doc.as_sql_editor() else {
            return;
        };
        let text = editor.text().to_string();
        let target = path.clone();
        let task = BackgroundTaskDescriptor::new("File_Saving").args(&[&path.display()]);
        let pending = self.state.spawn(task, move |_, _| {
            gogosql_persistence::write_atomic(&target, text.as_bytes())
                .map_err(gogosql_abstractions::GgsError::from)?;
            Ok(text)
        });
        self.file_jobs.push(FileJob::Save {
            document: id,
            path,
            pending,
        });
    }

    /// Opens a script file in a new editor, read on a background task within the editor's size
    /// limit; `line` puts the caret at the start of that line (1-based).
    pub(crate) fn open_script(&mut self, path: PathBuf, line: Option<usize>) {
        let source = path.clone();
        let task = BackgroundTaskDescriptor::new("File_Opening").args(&[&path.display()]);
        let pending = self.state.spawn(task, move |_, _| {
            crate::script_files::read_script(&source).map_err(gogosql_abstractions::GgsError::from)
        });
        self.file_jobs.push(FileJob::Open {
            path,
            line,
            pending,
        });
    }

    /// Finishes the script reads and writes that completed (failures were reported by the
    /// task service).
    fn poll_file_jobs(&mut self) {
        let mut done = Vec::new();
        let mut i = 0;
        while i < self.file_jobs.len() {
            if self.file_jobs[i].is_finished() {
                done.push(self.file_jobs.swap_remove(i));
            } else {
                i += 1;
            }
        }
        for job in done {
            match job {
                FileJob::Open {
                    path,
                    line,
                    pending,
                } => {
                    if let Some(Ok(text)) = pending.poll() {
                        self.new_query(EditorRequest {
                            sql: Some(text),
                            path: Some(path),
                            ..Default::default()
                        });
                        if let (Some(line), Some(editor)) = (line, self.active_editor()) {
                            let char_index = editor
                                .text()
                                .split_inclusive('\n')
                                .take(line.saturating_sub(1))
                                .map(|l| l.chars().count())
                                .sum();
                            editor.editor.select(char_index, char_index);
                        }
                    }
                }
                FileJob::Save {
                    document,
                    path,
                    pending,
                } => {
                    let Some(Ok(text)) = pending.poll() else {
                        continue;
                    };
                    if let Some(editor) = docking::document_mut(&mut self.dock, document)
                        .and_then(|d| d.as_sql_editor())
                    {
                        editor.mark_saved(path.clone(), text.clone());
                    }
                    work::on_saved_file(self, path, text);
                }
            }
        }
    }

    fn save_editor(&mut self, id: DocumentId, save_as: bool) {
        let Some(doc) = docking::document_mut(&mut self.dock, id) else {
            return;
        };
        let Some(editor) = doc.as_sql_editor() else {
            // Designers and object editors save themselves (a view or routine to the database).
            doc.on_action("save", &mut self.state);
            return;
        };
        match (&editor.path, save_as) {
            (Some(path), false) => {
                let path = path.clone();
                self.write_editor(id, path);
            }
            _ => {
                let suggested = editor.suggested_file_name();
                let dialog = file_dialogs::save_file(
                    &self.state.ctx,
                    DialogPurpose::SaveScript { document: id },
                    t("File_SaveScript").to_string(),
                    suggested,
                    vec![("SQL".into(), vec!["sql".into()])],
                );
                self.dialogs.push(dialog);
            }
        }
    }

    // ---- sessions ------------------------------------------------------------------------------

    fn connect(&mut self, descriptor: ConnectionDescriptor) {
        if let Some(existing) = self
            .state
            .sessions()
            .iter()
            .find(|&s| s.descriptor().id == descriptor.id)
            .cloned()
        {
            // Already open: show it rather than opening a second session.
            self.state.explorer_session = Some(existing.id());
            docking::show_tool(&mut self.dock, ToolKind::Explorer);
            return;
        }
        // A double-click (or a second Connect) while the first is still opening must not open a
        // second session.
        if !self.state.connects_in_flight.insert(descriptor.id) {
            return;
        }
        let id = descriptor.id;
        let pending = self.state.open_connection(descriptor);
        self.connecting.push((id, pending));
    }

    fn connected(&mut self, session: Arc<Session>, open_editor: bool) {
        let quiet = work::take_quiet(self, &session);
        work::on_connected(self, &session);
        self.state.sessions_version += 1;
        self.state.explorer_session = Some(session.id());
        self.state.add_message(
            crate::workspace::connection_name(session.descriptor()),
            tf(
                "Connection_Connected",
                &[&crate::workspace::connection_name(session.descriptor())],
            ),
            false,
        );
        if let Some(info) = session.server_info() {
            self.state.report_connection_notices(
                &crate::workspace::connection_name(session.descriptor()),
                &info,
            );
        }
        docking::show_tool(&mut self.dock, ToolKind::Explorer);
        if work::bind_front_editor(self, &session, quiet) {
            return;
        }
        if open_editor && !quiet {
            self.new_query(EditorRequest {
                session: Some(session),
                ..Default::default()
            });
        }
    }

    fn disconnect(&mut self, session_id: uuid::Uuid) {
        // A database session of the explorer disconnects with its connection.
        let Some(session) = self.state.connections.connection_of(session_id) else {
            return;
        };
        if self.state.find_session(session.id()).is_none() {
            return;
        }
        let session_id = session.id();
        for database in session.database_sessions() {
            self.session_gone(database.id());
            self.state.tasks.cancel_owned_by(&database.id().to_string());
        }
        self.session_gone(session_id);
        // Hidden from every view at once; the manager drops it when the close finishes.
        self.state.mark_closing(session_id);
        let manager = self.state.connections.clone();
        let task = BackgroundTaskDescriptor::new("Connection_Closing")
            .category(BackgroundTaskCategory::Connection)
            .args(&[&crate::workspace::connection_name(session.descriptor())])
            .not_cancellable();
        self.state.tasks.cancel_owned_by(&session_id.to_string());
        self.disconnecting.push((
            session_id,
            self.state.spawn(task, move |_, _| {
                manager.disconnect(session_id);
                Ok(())
            }),
        ));
    }

    /// The open sessions of saved connection `id` in the work session in front.
    fn open_sessions_of(&self, id: uuid::Uuid) -> Vec<uuid::Uuid> {
        self.state
            .sessions()
            .iter()
            .filter(|s| s.descriptor().id == id)
            .map(|s| s.id())
            .collect()
    }

    /// Everything that held a session lets go of it.
    fn session_gone(&mut self, session_id: uuid::Uuid) {
        for (_, tab) in self.dock.iter_all_tabs_mut() {
            if let Tab::Document(d) = tab {
                d.on_session_closed(session_id);
            }
        }
        self.tools.session_closed(session_id);
        if self.state.explorer_session == Some(session_id) {
            self.state.explorer_session = None;
        }
        self.state.sessions_version += 1;
    }

    fn poll_background(&mut self) {
        self.poll_file_jobs();
        closing::poll(self);
        self.saved_connections.poll(&mut self.state);
        self.poll_quit();
        let mut connected = Vec::new();
        let mut failed = Vec::new();
        let in_flight = &mut self.state.connects_in_flight;
        self.connecting
            .retain(|(id, pending)| match pending.poll() {
                Some(Ok(session)) => {
                    in_flight.remove(id);
                    connected.push(session);
                    false
                }
                // The task service reported the failure.
                Some(Err(_)) => {
                    in_flight.remove(id);
                    failed.push(*id);
                    false
                }
                None => true,
            });
        for connection in failed {
            work::connect_abandoned(self, connection);
        }
        for session in connected {
            self.connected(session, true);
        }
        crate::workbench::poll_pending(&mut self.state);
        let mut abandoned = std::mem::take(&mut self.state.abandoned_connects);
        let mut unwanted = Vec::new();
        abandoned.retain(|pending| match pending.poll() {
            Some(Ok(session)) => {
                unwanted.push(session.id());
                false
            }
            Some(Err(_)) => false,
            None => true,
        });
        self.state.abandoned_connects = abandoned;
        // Closed in the background like any other disconnect (a close can wait on the network).
        for id in unwanted {
            self.disconnect(id);
        }
        let mut closed = Vec::new();
        self.disconnecting.retain(|(id, p)| {
            let running = p.poll().is_none();
            if !running {
                closed.push(*id);
            }
            running
        });
        for id in closed {
            self.state.closed(id);
        }

        let mut finished = Vec::new();
        self.scripting.retain(|job| match job.pending.poll() {
            Some(outcome) => {
                finished.push((outcome, job.session.clone(), job.node.clone(), job.kind));
                false
            }
            None => true,
        });
        for (outcome, session, node, kind) in finished {
            match outcome {
                Ok(Some(sql)) => self.new_query(EditorRequest {
                    session: Some(session),
                    sql: Some(sql),
                    title: Some(tf("Editor_ScriptTitle", &[&node.name])),
                    // A SELECT runs straight away; CREATE and DROP are read first.
                    run: kind == ScriptKind::SelectRows,
                    path: None,
                }),
                Ok(None) => self.state.notify_simple(
                    NotificationSeverity::Warning,
                    "Explorer_ScriptUnavailable",
                    None,
                    &[],
                ),
                Err(_) => {}
            }
        }

        let mut answered = Vec::new();
        self.dialogs.retain(|d| match d.poll() {
            Some(answer) => {
                answered.push((d.purpose.clone(), answer));
                false
            }
            None => true,
        });
        for (purpose, answer) in answered {
            let Some(path) = answer else { continue };
            match purpose {
                DialogPurpose::OpenScript => self.open_script(path, None),
                DialogPurpose::SaveScript { document } => self.write_editor(document, path),
                DialogPurpose::Other(_) => {}
            }
        }

        self.state.relabel_sessions();
        // Sessions that closed by themselves (a dropped connection) are let go of everywhere.
        // One look at the sessions per frame, into a set reused from frame to frame.
        let mut current = std::mem::take(&mut self.session_scratch);
        current.clear();
        let mut reconnected = Vec::new();
        for session in self.state.all_sessions().iter() {
            if session.is_open() {
                current.insert(session.id());
            }
            // A session that reopened a lost connection on its own says so, once.
            if session.take_reconnected() {
                reconnected.push(crate::workspace::connection_name(session.descriptor()));
            }
        }
        for name in reconnected {
            self.state.notify_simple(
                NotificationSeverity::Information,
                "Session_ReconnectedTitle",
                Some("Session_Reconnected"),
                &[name],
            );
        }
        if current != self.known_sessions {
            let gone: Vec<uuid::Uuid> = self.known_sessions.difference(&current).copied().collect();
            for id in gone {
                self.session_gone(id);
            }
            self.state.sessions_version += 1;
        }
        self.session_scratch = std::mem::replace(&mut self.known_sessions, current);
    }

    // ---- shortcuts -------------------------------------------------------------------------------

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.overlays.is_open() {
            return;
        }
        let debugger_focused = self
            .active_doc_mut()
            .is_some_and(|d| d.as_debugger().is_some());
        consume_shell_shortcuts(ctx, debugger_focused, |command| self.state.send(command));
    }

    // ---- dispatch --------------------------------------------------------------------------------

    fn dispatch(&mut self, command: AppCommand) {
        tracing::debug!(target: "gogosql_ui", "Command {}", command.name());
        let Some(command) = work::filter(self, command) else {
            return;
        };
        let now = self.now();
        match command {
            AppCommand::NewQuery(request) => self.new_query(request),
            AppCommand::OpenFile => {
                let dialog = file_dialogs::open_file(
                    &self.state.ctx,
                    DialogPurpose::OpenScript,
                    t("File_OpenScript").to_string(),
                    vec![("SQL".into(), vec!["sql".into(), "txt".into()])],
                );
                self.dialogs.push(dialog);
            }
            AppCommand::StopPluginRun(job) => crate::workspace::plugins::stop_run(job),
            AppCommand::SaveExportAsTask(export) => {
                crate::admin::scheduler::add_saved_export(&self.state, *export);
            }
            AppCommand::SaveActive | AppCommand::SaveActiveAs => {
                let save_as = matches!(command, AppCommand::SaveActiveAs);
                // SQL editors write their file; object editors and designers save to the
                // database through their own "save" action.
                if let Some(id) = self.active_document {
                    self.save_editor(id, save_as);
                }
            }
            AppCommand::CloseDocuments { ids, force } => closing::request(self, ids, force),
            AppCommand::CloseOtherDocuments(keep) => {
                let ids = docking::documents(&self.dock)
                    .map(|d| d.id())
                    .filter(|&id| id != keep)
                    .collect();
                closing::request(self, ids, false);
            }
            AppCommand::CloseAllDocuments => {
                let ids = docking::documents(&self.dock).map(|d| d.id()).collect();
                closing::request(self, ids, false);
            }
            AppCommand::DocumentAction { id, action } => {
                if let Some(doc) = docking::document_mut(&mut self.dock, id) {
                    doc.on_action(action, &mut self.state);
                }
            }
            AppCommand::SaveAndClose { ids, quit } => closing::save_and_close(self, ids, quit),
            AppCommand::CancelClose(id) => closing::cancel(self, id),
            AppCommand::Quit => work::on_quit(self),
            AppCommand::ForceQuit => self.shutdown_sequence(),
            AppCommand::NewConnection => {
                let editor = crate::overlays::connection_editor::ConnectionEditor::new_connection(
                    &self.state,
                );
                self.overlays.push(Box::new(editor), now);
            }
            AppCommand::EditConnection(id) | AppCommand::DuplicateConnection(id) => {
                let edit = matches!(command, AppCommand::EditConnection(_));
                if let Some(descriptor) = self
                    .state
                    .saved_connections
                    .iter()
                    .find(|d| d.id == id)
                    .cloned()
                {
                    let editor =
                        crate::overlays::connection_editor::ConnectionEditor::from_descriptor(
                            &self.state,
                            &descriptor,
                            edit,
                        );
                    self.overlays.push(Box::new(editor), now);
                }
            }
            AppCommand::DeleteConnection(id) => {
                if let Some(d) = self.state.saved_connections.iter().find(|d| d.id == id) {
                    // An open connection is closed with it: the question says so.
                    let message = if self.open_sessions_of(id).is_empty() {
                        "Connection_ForgetMessage"
                    } else {
                        "Connection_ForgetOpenMessage"
                    };
                    let confirmation = Confirmation::new(
                        t("Connection_ForgetTitle"),
                        tf(message, &[&crate::workspace::connection_name(d)]),
                        t("Connection_Forget"),
                        vec![AppCommand::DeleteConnectionConfirmed(id)],
                    );
                    self.overlays.push(Box::new(confirmation), now);
                }
            }
            AppCommand::DeleteConnectionConfirmed(id) => {
                // Forgetting a connection closes it first (as Disconnect does): an open session
                // of a forgotten connection would stay in the tree as an unsaved one. Every
                // forget (one connection, a folder's contents) comes through here.
                for session in self.open_sessions_of(id) {
                    self.disconnect(session);
                }
                self.saved_connections
                    .push(&self.state, saved_connections::Change::Delete(id))
            }
            AppCommand::SaveConnection(descriptor) => self
                .saved_connections
                .push(&self.state, saved_connections::Change::Save(descriptor)),
            AppCommand::Connect(descriptor) => self.connect(descriptor),
            AppCommand::Connected {
                session,
                open_editor,
            } => self.connected(session, open_editor),
            AppCommand::Disconnect(id) => self.disconnect(id),
            AppCommand::DisconnectActive => {
                if let Some(id) = self.state.active_session.or(self.state.explorer_session) {
                    self.disconnect(id);
                }
            }
            AppCommand::ReloadSavedConnections => self
                .saved_connections
                .push(&self.state, saved_connections::Change::Reload),
            AppCommand::RefreshExplorer => {
                if let Some(id) = self.state.explorer_session.or(self.state.active_session) {
                    self.tools.explorer.invalidate(&self.state, id);
                }
            }
            AppCommand::InvalidateExplorer { session_id } => {
                self.tools.explorer.invalidate(&self.state, session_id)
            }
            AppCommand::SetExplorerDatabases {
                connection,
                databases,
                show_all,
            } => work::change_explorer_databases(self, connection, |list, all| {
                *list = databases;
                *all = show_all;
            }),
            AppCommand::DropListedDatabase { session, node } => {
                if let Some(connection) = self.state.connections.connection_of(session.id()) {
                    // The explorer's own connection to the database would keep it in use: it
                    // is closed, and kept closed (nothing reads the tree into it again) until
                    // the drop has run or the dialog goes.
                    let hold = node
                        .database_name()
                        .and_then(|name| connection.hold_database_closed(name));
                    let admin = connection.provider().admin();
                    let mut dialog = crate::admin::explorer_menu::drop_dialog(
                        &connection,
                        admin.as_ref(),
                        std::slice::from_ref(&node),
                    );
                    if let Some(hold) = hold {
                        dialog = dialog.holding(Box::new(hold));
                    }
                    self.dispatch(dialog.boxed());
                }
            }
            AppCommand::RemoveExplorerDatabase {
                connection,
                database,
            } => work::change_explorer_databases(self, connection, |list, _| {
                list.retain(|d| !d.eq_ignore_ascii_case(&database))
            }),
            AppCommand::ShowProperties { session, node } => {
                self.tools.properties.show_node(&self.state, session, node);
            }
            AppCommand::Script {
                session,
                node,
                kind,
            } => {
                let worker = session.clone();
                let target = node.clone();
                let task = BackgroundTaskDescriptor::new("Explorer_Scripting")
                    .category(BackgroundTaskCategory::Metadata)
                    .args(&[&node.name]);
                let pending = self
                    .state
                    .spawn(task, move |_, _| worker.script(&target, kind));
                self.scripting.push(ScriptJob {
                    pending,
                    session,
                    node,
                    kind,
                });
            }
            AppCommand::OpenDataEditor { session, node } => {
                let id = self.ids.next_id();
                self.open(Box::new(DataEditorDocument::new(id, session, node)));
            }
            AppCommand::SelectExplorerSession(id) => self.state.explorer_session = Some(id),
            AppCommand::Execute(scope) => {
                if let Some(id) = self.active_document
                    && let Some(doc) = docking::document_mut(&mut self.dock, id)
                {
                    match doc.as_sql_editor() {
                        Some(editor) => editor.execute(scope, false, &mut self.state),
                        None => {
                            doc.execute(&mut self.state);
                        }
                    }
                }
            }
            // Only the document the run belongs to, whichever is active now.
            AppCommand::ExecuteForced {
                document,
                scope,
                new_tab,
            } => {
                if let Some(doc) = docking::document_mut(&mut self.dock, document) {
                    match doc.as_sql_editor() {
                        Some(editor) => editor.run(scope, new_tab, true, &mut self.state),
                        None => {
                            doc.execute(&mut self.state);
                        }
                    }
                }
            }
            AppCommand::Debugger(action) => {
                if let Some(debugger) = self.active_doc_mut().and_then(|d| d.as_debugger()) {
                    debugger.debug_action(action);
                }
            }
            AppCommand::CancelExecution => {
                if let Some(editor) = self.active_editor() {
                    editor.cancel();
                }
            }
            AppCommand::Explain => {
                if let Some(id) = self.active_document
                    && let Some(doc) = docking::document_mut(&mut self.dock, id)
                    && let Some(editor) = doc.as_sql_editor()
                {
                    editor.explain(&mut self.state);
                }
            }
            AppCommand::Format => {
                if let Some(id) = self.active_document
                    && let Some(doc) = docking::document_mut(&mut self.dock, id)
                    && let Some(editor) = doc.as_sql_editor()
                {
                    editor.format(&self.state);
                }
            }
            AppCommand::Editor(action) => {
                if let Some(editor) = self.active_editor() {
                    editor.apply_action(action);
                }
            }
            AppCommand::InsertSnippet(body) => {
                if let Some(editor) = self.active_editor() {
                    editor.insert_snippet(&body);
                }
            }
            AppCommand::OpenHistoryEntry {
                sql,
                connection_id,
                database,
            } => {
                // Back on the database it ran in; never the connection's own in its place.
                let session = connection_id
                    .and_then(|id| {
                        self.state
                            .sessions()
                            .iter()
                            .find(|&s| s.descriptor().id == id)
                            .cloned()
                    })
                    .and_then(|s| match &database {
                        Some(database) => s.database_session(database),
                        None => Some(s),
                    });
                self.new_query(EditorRequest {
                    session,
                    sql: Some(sql),
                    ..Default::default()
                });
            }
            AppCommand::ClearHistory => {
                self.state.stores.clear_history();
                self.state.history_version += 1;
            }
            AppCommand::ShowTool(kind) => self.show_tool(kind),
            AppCommand::MinimizeTool(kind) => {
                docking::minimize_tool(&mut self.dock, kind);
            }
            AppCommand::RestoreTool(kind) => {
                docking::restore_minimized(&mut self.dock, kind);
                self.peek = self.peek.filter(|k| *k != kind);
            }
            AppCommand::CloseTool(kind) => {
                if !docking::close_minimized(&mut self.dock, kind) {
                    docking::hide_tool(&mut self.dock, kind);
                }
                self.peek = self.peek.filter(|k| *k != kind);
            }
            AppCommand::MoveTool(kind) => docking::start_move(&mut self.dock, kind),
            AppCommand::PeekTool(kind) => {
                self.peek = kind.filter(|k| docking::minimized_index(&self.dock, *k).is_some());
            }
            AppCommand::ListenNotify(session) => {
                self.show_tool(crate::docking::ToolKind::PgListen);
                let ctx = self.state.ctx.clone();
                self.tools.pg_listen.listen_on(&session, &ctx, &self.state);
            }
            AppCommand::SetExplorerLayout(layout) => {
                self.state.set_explorer_layout(layout);
                self.show_tool(crate::docking::ToolKind::Explorer);
            }
            AppCommand::PanelLayout(action) => self.panel_layout(action),
            AppCommand::ResetLayout => {
                self.arrange(None);
                // The default layout has every panel: match it to the explorer layout again.
                self.connections_panel = (None, None);
            }
            AppCommand::ShowPreferences => {
                let prefs = crate::overlays::preferences::Preferences::new(&self.state);
                self.overlays.push(Box::new(prefs), now);
            }
            AppCommand::Update(action) => crate::updates::handle(&mut self.state, action),
            AppCommand::ShowAbout => {
                self.overlays
                    .push(Box::new(crate::overlays::about::About), now);
            }
            AppCommand::ShowWelcome => {
                let welcome =
                    crate::overlays::welcome::Welcome::new(self.state.settings.ext.explorer_layout);
                self.overlays.push(Box::new(welcome), now);
            }
            AppCommand::OpenLogFolder => open_folder(self.state.paths.log_dir()),
            AppCommand::SetCulture(code) => {
                gogosql_localization::set_culture(&code);
                self.state.settings.culture = Some(code);
                self.state.save_settings();
                for (_, tab) in self.dock.iter_all_tabs_mut() {
                    if let Tab::Document(d) = tab {
                        d.relocalize();
                    }
                }
            }
            AppCommand::ShowConfirmation(confirmation) => {
                self.overlays.push(confirmation, now);
            }
            AppCommand::ShowOverlay(overlay) => {
                self.overlays.push(overlay, now);
            }
            AppCommand::ClearNotifications => {
                self.state.notifications.clear();
                self.toasts.dismiss_all(now);
            }
            AppCommand::CancelAllTasks => {
                for task in self.state.tasks.active() {
                    self.state.tasks.cancel(task.id);
                }
            }
            AppCommand::CopyToClipboard(text) => self.state.ctx.copy_text(text),

            // ---- phase 2 -------------------------------------------------------------------
            AppCommand::OpenTableDesigner { session, node, tab } => {
                self.phase2(|s, id| phase2::open_table_designer(s, id, session, node, tab))
            }
            AppCommand::NewTable { session, schema } => {
                self.phase2(|s, id| phase2::new_table(s, id, session, schema))
            }
            AppCommand::OpenViewEditor { session, node } => {
                self.phase2(|s, id| phase2::open_view_editor(s, id, session, node))
            }
            AppCommand::NewView { session, schema } => {
                self.phase2(|s, id| phase2::new_view(s, id, session, schema))
            }
            AppCommand::OpenRoutineEditor { session, node } => {
                self.phase2(|s, id| phase2::open_routine_editor(s, id, session, node))
            }
            AppCommand::NewRoutine { session, schema } => {
                self.phase2(|s, id| phase2::new_routine(s, id, session, schema))
            }
            AppCommand::OpenTriggerEditor { session, node } => {
                self.phase2(|s, id| phase2::open_trigger_editor(s, id, session, node))
            }
            AppCommand::OpenQueryBuilder { session, node } => {
                self.phase2(|s, id| phase2::open_query_builder(s, id, session, node))
            }
            AppCommand::OpenErDiagram { session, scope } => {
                self.phase2(|s, id| phase2::open_er_diagram(s, id, session, scope))
            }
            AppCommand::ExportWizard { session, sources } => {
                self.phase2(|s, _| phase2::export_wizard(s, session, sources))
            }
            AppCommand::ImportWizard { session, target } => {
                self.phase2(|s, _| phase2::import_wizard(s, session, target))
            }
            AppCommand::GenerateScripts { session, scope } => {
                self.phase2(|s, _| phase2::generate_scripts(s, session, scope))
            }
            AppCommand::ActivityMonitor(session) => {
                self.phase2(|s, id| phase2::activity_monitor(s, id, session))
            }
            AppCommand::ServerProperties(session) => {
                self.phase2(|s, id| phase2::server_properties(s, id, session))
            }
            AppCommand::Workbench(command) => work::dispatch(self, command),
            AppCommand::Studio(command) => {
                let id = self.ids.next_id();
                let editor = self
                    .active_document
                    .and_then(|d| docking::document_mut(&mut self.dock, d))
                    .and_then(|d| d.as_sql_editor());
                let outcome = crate::workbench::dispatch(&mut self.state, id, editor, command);
                self.phase2(move |_, _| outcome);
            }
        }
    }

    /// Runs a phase-2 entry point and shows what it hands back.
    fn phase2(
        &mut self,
        entry: impl FnOnce(&mut AppState, crate::documents::DocumentId) -> Phase2Outcome,
    ) {
        let id = self.ids.next_id();
        match entry(&mut self.state, id) {
            Phase2Outcome::Nothing => {}
            Phase2Outcome::Document(document) => self.open(document),
            Phase2Outcome::Overlay(overlay) => {
                let now = self.now();
                self.overlays.push(overlay, now);
            }
            Phase2Outcome::Editor(request) => self.new_query(request),
        }
    }

    fn track_active_document(&mut self) {
        if let Some((_, tab)) = self.dock.find_active_focused()
            && let Tab::Document(d) = tab
        {
            self.active_document = Some(d.id());
        }
        if self
            .active_document
            .is_some_and(|id| docking::document_mut(&mut self.dock, id).is_none())
        {
            self.active_document = None;
        }
        if self.active_document.is_none() {
            // The first document of the dock is what the menus act on.
            self.active_document = docking::documents(&self.dock)
                .find(|d| !d.is_welcome())
                .map(|d| d.id());
        }
        self.state.active_session = self
            .active_document
            .and_then(|id| docking::document_mut(&mut self.dock, id))
            .and_then(|d| d.session())
            .map(|s| s.id());
    }

    /// The one way the application quits (File ▸ Exit and closing the window): saves the work
    /// session, placement and layout, cancels the running tasks and closes every connection in
    /// the background; the window closes when that is done or [`CLOSE_TIMEOUT`] has passed.
    fn shutdown_sequence(&mut self) {
        if self.quitting {
            return;
        }
        work::save(self);
        crate::tools::cart::flush_now(&self.state);
        if let Some(p) = self.placement {
            self.state.stores.save_window_placement(p);
        }
        // The quit waits for the queued store writes (work sessions and placement above,
        // history, local history): local disk, unlike the connections below.
        self.state.stores.flush_writes();
        self.quitting = true;
        self.save_layout();
        for task in self.state.tasks.active() {
            self.state.tasks.cancel(task.id);
        }
        let manager = self.state.connections.clone();
        let task = BackgroundTaskDescriptor::new("Quit_Closing")
            .category(BackgroundTaskCategory::Connection)
            .not_cancellable();
        let pending = self.state.spawn(task, move |_, _| {
            manager.disconnect_all();
            Ok(())
        });
        self.quit = QuitState::Closing {
            pending,
            deadline: std::time::Instant::now() + CLOSE_TIMEOUT,
        };
        self.state.ctx.request_repaint();
    }

    /// Commits (or rolls back) every open transaction in the background, then quits; a failure
    /// stops the quit, reported, so the user can look.
    pub(crate) fn quit_resolving(&mut self, commit: bool) {
        if !matches!(self.quit, QuitState::Running) {
            return;
        }
        let sessions: Vec<Arc<Session>> = self
            .state
            .all_sessions()
            .iter()
            .filter(|&s| s.has_pending_transaction())
            .cloned()
            .collect();
        let key = if commit {
            "Quit_Committing"
        } else {
            "Quit_RollingBack"
        };
        let task = BackgroundTaskDescriptor::new(key)
            .category(BackgroundTaskCategory::Connection)
            .not_cancellable();
        let pending = self.state.spawn(task, move |_, _| {
            for s in sessions {
                if commit { s.commit() } else { s.rollback() }?;
            }
            Ok(())
        });
        self.quit = QuitState::Resolving(pending);
    }

    /// Moves the quit forward when its background step finished.
    fn poll_quit(&mut self) {
        match &self.quit {
            QuitState::Running => {}
            QuitState::Resolving(pending) => match pending.poll() {
                None => self.state.ctx.request_repaint_after(QUIT_POLL),
                Some(Ok(())) => {
                    self.quit = QuitState::Running;
                    self.shutdown_sequence();
                }
                // Reported by the task service; nothing is lost silently.
                Some(Err(_)) => self.quit = QuitState::Running,
            },
            QuitState::Closing { pending, deadline } => {
                if pending.is_finished() || std::time::Instant::now() >= *deadline {
                    self.quit = QuitState::Closed;
                    self.state.ctx.send_viewport_cmd(ViewportCommand::Close);
                } else {
                    self.state.ctx.request_repaint_after(QUIT_POLL);
                }
            }
            QuitState::Closed => {}
        }
    }

    fn record_placement(&mut self, ctx: &egui::Context) {
        let (rect, maximized) = ctx.input(|i| {
            (
                i.viewport().outer_rect,
                i.viewport().maximized.unwrap_or(false),
            )
        });
        match (rect, maximized) {
            (Some(rect), false) => {
                self.placement = Some(WindowPlacement {
                    x: rect.min.x.round() as i32,
                    y: rect.min.y.round() as i32,
                    width: rect.width(),
                    height: rect.height(),
                    is_maximized: false,
                });
            }
            (_, true) => {
                if let Some(p) = &mut self.placement {
                    p.is_maximized = true;
                }
            }
            _ => {}
        }
    }
}

/// Takes every tab out of a dock state.
fn into_tabs(mut dock: DockState<Tab>) -> Vec<Tab> {
    let mut out = Vec::new();
    while let Some(path) = dock.find_tab_from(|_| true) {
        match dock.remove_tab(path) {
            Some(tab) => out.push(tab),
            None => break,
        }
    }
    out
}

/// Opens a folder in the platform's file manager. The launcher is waited for on a thread of
/// its own, so it is reaped (no zombie per click) without the interface waiting on it.
fn open_folder(path: &std::path::Path) {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    match std::process::Command::new(program).arg(path).spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(error) => {
            tracing::warn!(target: "gogosql_ui", "Could not open {}: {error}", path.display());
        }
    }
}

impl eframe::App for GoGoSqlApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        crate::workspace::keyboard::raw_input_hook(ctx, raw_input);
        #[cfg(feature = "demo")]
        if let Some(demo) = self.demo.as_mut() {
            demo.inject(raw_input);
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Fully see-through where the app paints nothing: the shadow band around the window.
        [0.0; 4]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.record_placement(&ctx);

        // Closing the window asks about unsaved work like File ▸ Exit does.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            if work::quit_dialog_open(self) || !matches!(self.quit, QuitState::Running) {
                // Already asking (or committing before the quit): a second close adds nothing.
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            } else if work::blocks_window_close(self) {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.state.send(AppCommand::Quit);
            } else {
                // Held open until the connections are closed (see `shutdown_sequence`).
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.shutdown_sequence();
            }
        }

        self.poll_background();
        crate::tools::cart::tick(&self.state);
        crate::admin::scheduler::tick(&mut self.state);
        work::frame(self, &ctx);
        work::first_run_welcome(self);
        self.shortcuts(&ctx);
        self.track_active_document();
        self.sync_connections_panel();

        let p = Palette::of(&ctx);
        let window = ui.max_rect();
        let full = crate::shell::window_frame::content_rect(ui, window, p);
        let corner = crate::shell::window_frame::radius(ui);
        ui.painter()
            .rect_filled(full, CornerRadius::same(corner), p.surface_sunken);
        let title_rect =
            Rect::from_min_size(full.min, egui::vec2(full.width(), theme::TITLE_BAR_HEIGHT));
        let status_rect = Rect::from_min_max(
            egui::pos2(full.left(), full.bottom() - theme::STATUS_BAR_HEIGHT),
            full.max,
        );
        let middle = Rect::from_min_max(title_rect.left_bottom(), status_rect.right_top());

        // ---- title bar -------------------------------------------------------------------
        let has_editor = self.active_editor().is_some();
        let is_executing = self.active_editor().is_some_and(|e| e.is_executing());
        let menu = titlebar::MenuContext {
            has_editor,
            can_save: has_editor,
            has_session: self.state.active_session.is_some() || !self.known_sessions.is_empty(),
            is_executing,
        };
        titlebar::show(ui, title_rect, &mut self.state, &menu);

        // ---- the dock (or the work sessions page over it) ------------------------------------
        let mut dock_ui = ui.new_child(UiBuilder::new().max_rect(middle));
        let style = docking::dock_style(&dock_ui);
        self.tools.notifications_visible = false;
        let opacity = work::main_area_opacity(self, ui.ctx());
        if opacity < 1.0 {
            dock_ui.multiply_opacity(opacity);
        }
        if !work::page(self, &mut dock_ui) {
            // A work-session switch or a restore may have taken the panel off its strip.
            self.peek = self
                .peek
                .filter(|k| docking::minimized_index(&self.dock, *k).is_some());
            let (dock_rect, strips) = crate::shell::minimized::strips(
                &mut dock_ui,
                middle,
                &self.dock,
                self.peek,
                &mut self.state,
            );
            let mut dock_ui = dock_ui.new_child(UiBuilder::new().max_rect(dock_rect));
            let mut viewer = ShellTabViewer {
                state: &mut self.state,
                tools: &mut self.tools,
                titles: &mut self.tab_titles,
            };
            // Dock labels (vendored egui_dock patch): re-set when the culture changes, or when the
            // dock was replaced (a reset or a work-session switch brings English defaults).
            let culture = gogosql_localization::version();
            if self.splitter_culture != Some(culture)
                || self.dock.translations.accessibility.splitter != t("Dock_Splitter")
            {
                self.splitter_culture = Some(culture);
                self.dock.translations.accessibility.splitter = t("Dock_Splitter").to_string();
                self.dock.translations.accessibility.minimize_button =
                    t("Dock_Minimize").to_string();
                self.dock.translations.accessibility.scroll_tabs_left =
                    t("Dock_ScrollLeft").to_string();
                self.dock.translations.accessibility.scroll_tabs_right =
                    t("Dock_ScrollRight").to_string();
                self.dock.translations.tab_context_menu.close_button =
                    t("Common_Close").to_string();
            }
            DockArea::new(&mut self.dock)
                .id(egui::Id::unique("gogosql_dock"))
                .style(style)
                .show_leaf_collapse_buttons(false)
                .show_leaf_close_all_buttons(false)
                .show_inside(&mut dock_ui, &mut viewer);
            crate::shell::minimized::overlay(
                &ctx,
                dock_rect,
                &strips,
                &self.dock,
                self.peek,
                &mut self.tools,
                &mut self.state,
            );
        }

        // ---- status bar -------------------------------------------------------------------
        let status = self
            .active_document
            .and_then(|id| docking::document_mut(&mut self.dock, id))
            .map(|d| d.status())
            .unwrap_or_default();
        statusbar::show(ui, status_rect, &mut self.state, &status);

        resize::handles(ui, crate::shell::window_frame::resize_rect(window, full));
        // A document capturing its own pixels this frame keeps dialogs and toasts out of it,
        // never the lock screen: a locked workspace is covered in every frame, captures too.
        let suppressed = crate::shell::take_overlay_suppression(&ctx);
        if !suppressed || work::is_locked(self) {
            self.overlays.show(&ctx, full, &mut self.state);
            // Notifications wait behind the lock screen: they would show query text,
            // connection names and results over the cover.
            if !work::is_locked(self) {
                toasts::show(&ctx, middle, &mut self.toasts, &mut self.state);
                crate::updates::show(&ctx, middle, &mut self.state);
            }
        }
        if suppressed {
            ctx.request_repaint();
        }

        // ---- commands, in the order they were sent ---------------------------------------------
        for _ in 0..8 {
            let commands = self.state.take_commands();
            if commands.is_empty() {
                break;
            }
            for command in commands {
                self.dispatch(command);
            }
        }
        // Commands sent by the last round wait for the next frame, which must come.
        if self.state.has_commands() {
            ctx.request_repaint();
        }
        if self.state.tasks.active_count() > 0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        #[cfg(feature = "demo")]
        if let Some(mut demo) = self.demo.take() {
            demo.step(self, &ctx);
            self.demo = Some(demo);
        }
    }

    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        if let Some(p) = self.placement {
            self.state.stores.save_window_placement(p);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Err(error) = self.state.updates.launch_on_exit() {
            tracing::error!("The update could not start: {error}");
            // Offered again ("Retry") at the next start.
            self.state.settings.ext.updates.failed_version =
                self.state.updates.pending_version().unwrap_or_default();
            self.state.save_settings();
        }
        self.state.stores.shutdown();
        crate::documents::er_print::delete_temp_files();
    }
}

/// The debugger's shortcuts, taken before the shell's while a routine debugger is in front:
/// F5 continues there instead of running a script.
const DEBUGGER_SHORTCUTS: [ShortcutEntry; 4] = {
    use crate::commands::DebuggerAction as D;
    use gestures as g;
    [
        (g::DEBUG_STOP, || AppCommand::Debugger(D::Stop)),
        (g::DEBUG_CONTINUE, || AppCommand::Debugger(D::Continue)),
        (g::DEBUG_STEP_INTO, || AppCommand::Debugger(D::StepInto)),
        (g::DEBUG_STEP_OVER, || AppCommand::Debugger(D::StepOver)),
    ]
};

/// Consumes the shell's shortcuts pressed this frame (the user's bindings in force) and hands
/// each command to `send`. The most specific shortcut wins: `Ctrl+Alt+L` locks, it never runs
/// the `Ctrl+L` command. With a routine debugger in front (`debugger_focused`) its own keys are
/// taken first.
pub fn consume_shell_shortcuts(
    ctx: &egui::Context,
    debugger_focused: bool,
    mut send: impl FnMut(AppCommand),
) {
    if debugger_focused {
        consume_table(ctx, DEBUGGER_SHORTCUTS, &mut send);
    }
    consume_table(ctx, SHELL_SHORTCUTS, &mut send);
}

fn consume_table<const N: usize>(
    ctx: &egui::Context,
    table: [ShortcutEntry; N],
    send: &mut impl FnMut(AppCommand),
) {
    let mut table = table.map(|(s, make)| (gestures::effective(&s), make));
    sort_most_specific_first(&mut table);
    for (shortcut, make) in table {
        if ctx.input_mut(|i| i.consume_shortcut(&shortcut)) {
            send(make());
        }
    }
}

/// How long quitting waits for the connections to close before the window goes anyway.
const CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const QUIT_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// **State** (GoF): where a quit stands.
enum QuitState {
    Running,
    /// Committing or rolling back the open transactions.
    Resolving(Pending<()>),
    /// Closing the connections; the window closes when done or at the deadline.
    Closing {
        pending: Pending<()>,
        deadline: std::time::Instant,
    },
    /// The window was asked to close.
    Closed,
}

/// A script file read or written in the background.
enum FileJob {
    Open {
        path: PathBuf,
        line: Option<usize>,
        pending: Pending<String>,
    },
    /// The task hands back the text it wrote.
    Save {
        document: DocumentId,
        path: PathBuf,
        pending: Pending<String>,
    },
}

impl FileJob {
    fn is_finished(&self) -> bool {
        match self {
            Self::Open { pending, .. } => pending.is_finished(),
            Self::Save { pending, .. } => pending.is_finished(),
        }
    }
}

type ShortcutEntry = (egui::KeyboardShortcut, fn() -> AppCommand);

/// Every shortcut the shell handles itself, with the command it sends.
const SHELL_SHORTCUTS: [ShortcutEntry; 39] = {
    use crate::commands::EditorAction as E;
    use crate::workspace::{WorkbenchCommand as W, wb};
    use gestures as g;
    [
        (g::EXECUTE_SCRIPT, || {
            AppCommand::Execute(ExecuteScope::Script)
        }),
        (g::EXECUTE_CURRENT, || {
            AppCommand::Execute(ExecuteScope::CurrentStatement)
        }),
        (g::CANCEL_EXECUTION, || AppCommand::CancelExecution),
        (g::EXECUTE_SELECTION, || {
            AppCommand::Execute(ExecuteScope::Selection)
        }),
        (g::EXECUTE, || AppCommand::Execute(ExecuteScope::Default)),
        (g::NEW_CONNECTION, || AppCommand::NewConnection),
        (g::NEW_QUERY, || {
            AppCommand::NewQuery(EditorRequest::default())
        }),
        (g::SAVE_FILE_AS, || AppCommand::SaveActiveAs),
        (g::SAVE_FILE, || AppCommand::SaveActive),
        (g::OPEN_FILE, || AppCommand::OpenFile),
        (g::RESET_LAYOUT, || AppCommand::ResetLayout),
        (g::FORMAT, || AppCommand::Format),
        (g::UPPER_CASE, || AppCommand::Editor(E::UpperCase)),
        (g::LOWER_CASE, || AppCommand::Editor(E::LowerCase)),
        (g::FIND, || AppCommand::Editor(E::Find)),
        (g::REPLACE, || AppCommand::Editor(E::Replace)),
        (g::GO_TO_LINE, || AppCommand::Editor(E::GoToLine)),
        (g::TOGGLE_COMMENT, || AppCommand::Editor(E::ToggleComment)),
        (g::COMPLETE, || AppCommand::Editor(E::Complete)),
        (g::EXPLAIN, || AppCommand::Explain),
        (g::PREFERENCES, || AppCommand::ShowPreferences),
        (g::OPEN_ANYTHING, || wb(W::OpenAnything)),
        (g::REOPEN_CLOSED_TAB, || wb(W::ReopenClosedTab)),
        (g::NEXT_PANEL, || wb(W::NextPanel)),
        (g::TOGGLE_BOOKMARK, || wb(W::ToggleBookmark)),
        (g::SEARCH_DATA, || wb(W::SearchData)),
        (g::SWITCH_WORK_SESSION, || wb(W::ShowWorkSessions)),
        (g::LOCK, || wb(W::Lock)),
        (g::ASSISTANT, || wb(W::ShowAssistant)),
        (g::LOCAL_HISTORY, || wb(W::LocalHistory)),
        (g::GO_TO_TAB[0], || wb(W::GoToTab(0))),
        (g::GO_TO_TAB[1], || wb(W::GoToTab(1))),
        (g::GO_TO_TAB[2], || wb(W::GoToTab(2))),
        (g::GO_TO_TAB[3], || wb(W::GoToTab(3))),
        (g::GO_TO_TAB[4], || wb(W::GoToTab(4))),
        (g::GO_TO_TAB[5], || wb(W::GoToTab(5))),
        (g::GO_TO_TAB[6], || wb(W::GoToTab(6))),
        (g::GO_TO_TAB[7], || wb(W::GoToTab(7))),
        (g::GO_TO_TAB[8], || wb(W::GoToTab(8))),
    ]
};

/// egui matches a shortcut ignoring extra Shift and Alt, so `Ctrl+F` would also take
/// `Ctrl+Alt+F`. Shortcuts with more modifiers are therefore tried first; the sort is in place
/// and allocation-free, keeping the table order among equals.
fn sort_most_specific_first<T>(table: &mut [(egui::KeyboardShortcut, T)]) {
    let weight = |m: egui::Modifiers| u8::from(m.alt) + u8::from(m.shift);
    // Insertion sort: stable, no allocation, 39 entries.
    for i in 1..table.len() {
        let mut j = i;
        while j > 0 && weight(table[j - 1].0.modifiers) < weight(table[j].0.modifiers) {
            table.swap(j - 1, j);
            j -= 1;
        }
    }
}

/// Hooks for the headless interface tests: they drive the shell's own paths (restore binding,
/// connect completion) without a real work-session file or racing background connects.
#[doc(hidden)]
impl GoGoSqlApp {
    /// Opens an unconnected SQL editor restored with `connection` as its saved connection, and
    /// returns its id.
    pub fn test_restored_editor(&mut self, connection: uuid::Uuid) -> DocumentId {
        let id = self.ids.next_id();
        self.untitled += 1;
        let editor = SqlEditorDocument::new(
            id,
            TitleSource::Untitled(self.untitled),
            String::new(),
            None,
        );
        self.open(Box::new(editor));
        work::await_connection(self, id, connection);
        id
    }

    /// Opens any document (a test double) in front, with a fresh id from `make`.
    pub fn test_open(&mut self, make: impl FnOnce(DocumentId) -> Box<dyn Document>) -> DocumentId {
        let id = self.ids.next_id();
        self.open(make(id));
        id
    }

    /// Opens a real document in front: `make` gets the app's state and a fresh id.
    pub fn test_open_with(
        &mut self,
        make: impl FnOnce(&AppState, DocumentId) -> Box<dyn Document>,
    ) -> DocumentId {
        let id = self.ids.next_id();
        let doc = make(&self.state, id);
        self.open(doc);
        id
    }

    /// The text of the SQL editor in front.
    pub fn test_active_editor_text(&mut self) -> Option<String> {
        self.active_editor().map(|e| e.text().to_string())
    }

    /// Whether a document is still open.
    pub fn test_is_open(&self, id: DocumentId) -> bool {
        docking::documents(&self.dock).any(|d| d.id() == id)
    }

    /// The document in front.
    pub fn test_active_document(&self) -> Option<DocumentId> {
        self.active_document
    }

    /// Brings a document to the front.
    pub fn test_focus(&mut self, id: DocumentId) {
        docking::focus_document(&mut self.dock, id);
        self.active_document = Some(id);
    }

    /// Completes a connect as the background poll does; `quiet` marks it as a restore's.
    pub fn test_connected(&mut self, session: Arc<Session>, quiet: bool) {
        if quiet {
            work::mark_quiet(self, session.descriptor().id);
        }
        self.connected(session, true);
    }

    /// The saved connection id of the session a SQL editor is bound to.
    pub fn test_editor_connection(&mut self, id: DocumentId) -> Option<uuid::Uuid> {
        docking::document_mut(&mut self.dock, id)
            .and_then(|d| d.as_sql_editor())
            .and_then(|e| e.session_ref().map(|s| s.descriptor().id))
    }

    /// Runs a command as the shell does.
    pub fn test_dispatch(&mut self, command: AppCommand) {
        self.dispatch(command);
    }

    /// The documents bound to `path`.
    pub fn test_documents_on(&self, connection: uuid::Uuid) -> usize {
        docking::documents(&self.dock)
            .filter(|d| d.session().is_some_and(|s| s.descriptor().id == connection))
            .count()
    }

    pub fn test_documents_for(&self, path: &std::path::Path) -> Vec<DocumentId> {
        docking::documents(&self.dock)
            .filter(|d| d.file_path() == Some(path))
            .map(|d| d.id())
            .collect()
    }

    /// The tool panels minimized to the strips, in order.
    pub fn test_minimized(&self) -> Vec<ToolKind> {
        docking::minimized_tools(&self.dock)
            .map(|(k, ..)| k)
            .collect()
    }

    /// Whether a tool panel is docked (a tab of the dock).
    pub fn test_docked(&self, kind: ToolKind) -> bool {
        self.dock
            .find_tab_from(|t| matches!(t, Tab::Tool(k) if *k == kind))
            .is_some()
    }

    /// The minimized panel sliding over the workspace.
    pub fn test_peek(&self) -> Option<ToolKind> {
        self.peek
    }

    /// The tab being moved from the tab menu ("Move").
    pub fn test_moving(&self) -> bool {
        self.dock.tab_move().is_some()
    }

    /// The layout as saved at exit.
    pub fn test_layout_json(&self) -> Option<String> {
        docking::layout_to_json(&self.dock)
    }

    /// Rebuilds the dock from a saved layout, as a start-up does, keeping the open documents.
    pub fn test_load_layout(&mut self, json: &str) {
        self.arrange(Some(json));
    }

    /// The shared application state.
    pub fn test_state(&mut self) -> &mut AppState {
        &mut self.state
    }
}
