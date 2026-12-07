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
mod demo;

/// Work sessions and the rest of the workbench's shell side.
pub(crate) mod work;

pub struct GoGoSqlApp {
    state: AppState,
    dock: DockState<Tab>,
    tools: Tools,
    overlays: OverlayStack,
    toasts: toasts::ToastQueue,
    ids: DocumentIds,
    untitled: usize,
    icon: Option<egui::TextureHandle>,
    dialogs: Vec<PendingDialog>,
    connecting: Vec<(uuid::Uuid, Pending<Arc<Session>>)>,
    scripting: Vec<ScriptJob>,
    disconnecting: Vec<(uuid::Uuid, Pending<()>)>,
    active_document: Option<DocumentId>,
    known_sessions: HashSet<uuid::Uuid>,
    quitting: bool,
    placement: Option<WindowPlacement>,
    work: work::WorkState,
    /// The explorer layout the Connections panel was last matched to (`None`: not yet), and
    /// where that panel was when a layout listing connections hid it.
    connections_panel: (
        Option<gogosql_abstractions::ExplorerLayout>,
        Option<docking::HiddenTool>,
    ),
    #[cfg(feature = "demo")]
    demo: Option<demo::Demo>,
}

impl GoGoSqlApp {
    pub fn new(cc: &eframe::CreationContext<'_>, paths: AppPaths, stores: Stores) -> Self {
        let ctx = cc.egui_ctx.clone();
        ctx.set_fonts(crate::fonts::definitions());
        theme::install(&ctx);
        let icon = crate::icon_image()
            .map(|image| ctx.load_texture("gogosql-icon", image, egui::TextureOptions::LINEAR));
        let placement = stores.load_window_placement();
        let mut state = AppState::new(ctx, paths, stores);
        match state.stores.load_connections() {
            Ok(saved) => state.saved_connections = saved,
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
            overlays: OverlayStack::default(),
            toasts: toasts::ToastQueue::default(),
            ids,
            untitled: 0,
            icon,
            dialogs: Vec::new(),
            connecting: Vec::new(),
            scripting: Vec::new(),
            disconnecting: Vec::new(),
            active_document: None,
            known_sessions: HashSet::new(),
            quitting: false,
            placement,
            work: work::WorkState::default(),
            connections_panel: (None, None),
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

    fn new_query(&mut self, request: EditorRequest) {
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

    fn close_document(&mut self, id: DocumentId, force: bool) {
        let Some(doc) = docking::document_mut(&mut self.dock, id) else {
            return;
        };
        if !force && doc.has_unsaved_work() {
            let name = doc.title();
            let confirmation = Confirmation::new(
                t("Shell_CloseUnsavedTitle"),
                tf("Shell_CloseUnsavedMessage", &[&name]),
                t("Shell_DiscardAndClose"),
                vec![AppCommand::CloseDocument { id, force: true }],
            );
            let confirmation = if doc.as_sql_editor().is_some() {
                confirmation
                    .alternative(t("Common_Save"), vec![AppCommand::SaveAndCloseDocument(id)])
            } else {
                // Views, routines and designers save to the database in the background: Save
                // starts that (with its own confirmation) and leaves the document open.
                confirmation.alternative(
                    t("Common_Save"),
                    vec![AppCommand::DocumentAction { id, action: "save" }],
                )
            };
            self.overlays.push(Box::new(confirmation), self.now());
            return;
        }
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

    /// Writes the dock layout for the next run (at exit; a layout is a preference, so a
    /// failure is only logged).
    fn save_layout(&self) {
        let Some(json) = docking::layout_to_json(&self.dock) else {
            return;
        };
        let path = self.state.paths.user_data_dir().join(docking::LAYOUT_FILE);
        if let Err(error) = std::fs::write(&path, json) {
            tracing::warn!(target: "gogosql_ui", "The layout could not be saved to {}: {error}", path.display());
        }
    }

    fn unsaved_count(&self) -> usize {
        docking::documents(&self.dock)
            .filter(|d| d.has_unsaved_work())
            .count()
    }

    fn now(&self) -> f64 {
        self.state.ctx.input(|i| i.time)
    }

    fn write_editor(&mut self, id: DocumentId, path: PathBuf, close_after: bool) {
        let Some(doc) = docking::document_mut(&mut self.dock, id) else {
            return;
        };
        let Some(editor) = doc.as_sql_editor() else {
            return;
        };
        let text = editor.text().to_string();
        match std::fs::write(&path, &text) {
            Ok(()) => {
                editor.mark_saved(path.clone());
                work::on_saved_file(self, &path, &text);
                if close_after {
                    self.close_document(id, true);
                }
            }
            Err(error) => {
                self.state.report(&error.into(), "File_SaveFailed");
            }
        }
    }

    fn save_editor(&mut self, id: DocumentId, save_as: bool, close_after: bool) {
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
                self.write_editor(id, path, close_after);
            }
            _ => {
                let suggested = editor.suggested_file_name();
                let dialog = file_dialogs::save_file(
                    &self.state.ctx,
                    DialogPurpose::SaveScript {
                        document: id,
                        close_after,
                    },
                    t("File_SaveScript"),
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
            .into_iter()
            .find(|s| s.descriptor().id == descriptor.id)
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
        let manager = self.state.connections.clone();
        let task = BackgroundTaskDescriptor::new("Connection_Opening")
            .category(BackgroundTaskCategory::Connection)
            .args(&[&descriptor.display_name]);
        self.connecting.push((
            id,
            self.state
                .spawn(task, move |_, cancel| manager.connect(&descriptor, cancel)),
        ));
    }

    fn connected(&mut self, session: Arc<Session>, open_editor: bool) {
        let open_editor = open_editor && !work::take_quiet(self, &session);
        work::on_connected(self, &session);
        self.state.sessions_version += 1;
        self.state.explorer_session = Some(session.id());
        self.state.add_message(
            session.descriptor().display_name.clone(),
            tf(
                "Connection_Connected",
                &[&session.descriptor().display_name],
            ),
            false,
        );
        docking::show_tool(&mut self.dock, ToolKind::Explorer);
        // An editor in front without a connection takes the new one, as a user would expect.
        if let Some(editor) = self.active_editor()
            && editor.session_ref().is_none()
        {
            editor.set_session(Some(session));
            return;
        }
        if open_editor {
            self.new_query(EditorRequest {
                session: Some(session),
                ..Default::default()
            });
        }
    }

    fn disconnect(&mut self, session_id: uuid::Uuid) {
        let Some(session) = self.state.find_session(session_id) else {
            return;
        };
        self.session_gone(session_id);
        // Hidden from every view at once; the manager drops it when the close finishes.
        self.state.closing_sessions.insert(session_id);
        let manager = self.state.connections.clone();
        let task = BackgroundTaskDescriptor::new("Connection_Closing")
            .category(BackgroundTaskCategory::Connection)
            .args(&[&session.descriptor().display_name])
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
        let mut connected = Vec::new();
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
                    false
                }
                None => true,
            });
        for session in connected {
            self.connected(session, true);
        }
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
        let closing = &mut self.state.closing_sessions;
        self.disconnecting.retain(|(id, p)| {
            let running = p.poll().is_none();
            if !running {
                closing.remove(id);
            }
            running
        });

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
                DialogPurpose::OpenScript => match read_script(&path) {
                    Ok(text) => self.new_query(EditorRequest {
                        sql: Some(text),
                        path: Some(path),
                        ..Default::default()
                    }),
                    Err(error) => {
                        self.state.report(&error.into(), "File_OpenFailed");
                    }
                },
                DialogPurpose::SaveScript {
                    document,
                    close_after,
                } => self.write_editor(document, path, close_after),
                DialogPurpose::Other(_) => {}
            }
        }

        // Sessions that closed by themselves (a dropped connection) are let go of everywhere.
        let current: HashSet<uuid::Uuid> = self
            .state
            .sessions()
            .iter()
            .filter(|s| s.is_open())
            .map(|s| s.id())
            .collect();
        let gone: Vec<uuid::Uuid> = self.known_sessions.difference(&current).copied().collect();
        for id in gone {
            self.session_gone(id);
        }
        if current != self.known_sessions {
            self.state.sessions_version += 1;
        }
        self.known_sessions = current;
    }

    // ---- shortcuts -------------------------------------------------------------------------------

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.overlays.is_open() {
            return;
        }
        use gestures as g;
        // egui matches shortcuts ignoring extra Shift/Alt, so the more specific ones go first.
        let table: [(egui::KeyboardShortcut, fn() -> AppCommand); 21] = [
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
            (g::UPPER_CASE, || {
                AppCommand::Editor(crate::commands::EditorAction::UpperCase)
            }),
            (g::LOWER_CASE, || {
                AppCommand::Editor(crate::commands::EditorAction::LowerCase)
            }),
            (g::FIND, || {
                AppCommand::Editor(crate::commands::EditorAction::Find)
            }),
            (g::REPLACE, || {
                AppCommand::Editor(crate::commands::EditorAction::Replace)
            }),
            (g::GO_TO_LINE, || {
                AppCommand::Editor(crate::commands::EditorAction::GoToLine)
            }),
            (g::TOGGLE_COMMENT, || {
                AppCommand::Editor(crate::commands::EditorAction::ToggleComment)
            }),
            (g::COMPLETE, || {
                AppCommand::Editor(crate::commands::EditorAction::Complete)
            }),
            (g::EXPLAIN, || AppCommand::Explain),
            (g::PREFERENCES, || AppCommand::ShowPreferences),
        ];
        for (shortcut, make) in table {
            let shortcut = gestures::effective(&shortcut);
            if ctx.input_mut(|i| i.consume_shortcut(&shortcut)) {
                self.state.send(make());
            }
        }
        // The workbench's own shortcuts.
        use crate::workspace::{WorkbenchCommand as W, wb};
        let more: [(egui::KeyboardShortcut, fn() -> AppCommand); 9] = [
            (g::OPEN_ANYTHING, || wb(W::OpenAnything)),
            (g::REOPEN_CLOSED_TAB, || wb(W::ReopenClosedTab)),
            (g::NEXT_PANEL, || wb(W::NextPanel)),
            (g::TOGGLE_BOOKMARK, || wb(W::ToggleBookmark)),
            (g::SEARCH_DATA, || wb(W::SearchData)),
            (g::SWITCH_WORK_SESSION, || wb(W::ShowWorkSessions)),
            (g::LOCK, || wb(W::Lock)),
            (g::ASSISTANT, || wb(W::ShowAssistant)),
            (g::LOCAL_HISTORY, || wb(W::LocalHistory)),
        ];
        for (shortcut, make) in more {
            let shortcut = gestures::effective(&shortcut);
            if ctx.input_mut(|i| i.consume_shortcut(&shortcut)) {
                self.state.send(make());
            }
        }
        for (index, shortcut) in g::GO_TO_TAB.iter().enumerate() {
            if ctx.input_mut(|i| i.consume_shortcut(shortcut)) {
                self.state.send(wb(W::GoToTab(index)));
            }
        }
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
                    t("File_OpenScript"),
                    vec![("SQL".into(), vec!["sql".into(), "txt".into()])],
                );
                self.dialogs.push(dialog);
            }
            AppCommand::SaveActive | AppCommand::SaveActiveAs => {
                let save_as = matches!(command, AppCommand::SaveActiveAs);
                // SQL editors write their file; object editors and designers save to the
                // database through their own "save" action.
                if let Some(id) = self.active_document {
                    self.save_editor(id, save_as, false);
                }
            }
            AppCommand::CloseDocument { id, force } => self.close_document(id, force),
            AppCommand::DocumentAction { id, action } => {
                if let Some(doc) = docking::document_mut(&mut self.dock, id) {
                    doc.on_action(action, &mut self.state);
                }
            }
            AppCommand::SaveAndCloseDocument(id) => self.save_editor(id, false, true),
            AppCommand::Quit if work::on_quit(self) => {}
            AppCommand::Quit => {
                // Every unsaved document is counted, not only the one in front .
                let count = self.unsaved_count();
                if count == 0 {
                    self.dispatch(AppCommand::ForceQuit);
                } else {
                    let confirmation = Confirmation::new(
                        t("Shell_UnsavedTitle"),
                        tf("Shell_UnsavedMessage", &[&count]),
                        t("Shell_DiscardAndQuit"),
                        vec![AppCommand::ForceQuit],
                    );
                    self.overlays.push(Box::new(confirmation), now);
                }
            }
            AppCommand::ForceQuit => {
                work::save(self);
                self.quitting = true;
                if let Some(p) = self.placement {
                    self.state.stores.save_window_placement(p);
                }
                self.save_layout();
                for task in self.state.tasks.active() {
                    self.state.tasks.cancel(task.id);
                }
                self.state.connections.disconnect_all();
                self.state.ctx.send_viewport_cmd(ViewportCommand::Close);
            }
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
                    let confirmation = Confirmation::new(
                        t("Connection_ForgetTitle"),
                        tf("Connection_ForgetMessage", &[&d.display_name]),
                        t("Connection_Forget"),
                        vec![AppCommand::DeleteConnectionConfirmed(id)],
                    );
                    self.overlays.push(Box::new(confirmation), now);
                }
            }
            AppCommand::DeleteConnectionConfirmed(id) => {
                if let Err(error) = self.state.stores.delete_connection(id) {
                    self.state.report(&error, "Connection_ForgetFailed");
                }
                self.dispatch(AppCommand::ReloadSavedConnections);
            }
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
            AppCommand::ReloadSavedConnections => match self.state.stores.load_connections() {
                Ok(saved) => self.state.saved_connections = saved,
                Err(error) => {
                    self.state.report(&error, "Connection_SavedLoadFailed");
                }
            },
            AppCommand::RefreshExplorer => {
                if let Some(id) = self.state.explorer_session.or(self.state.active_session) {
                    self.tools.explorer.invalidate(&self.state, id);
                }
            }
            AppCommand::InvalidateExplorer { session_id } => {
                self.tools.explorer.invalidate(&self.state, session_id)
            }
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
            AppCommand::Execute(scope) | AppCommand::ExecuteForced(scope) => {
                let force = matches!(command, AppCommand::ExecuteForced(_));
                if let Some(id) = self.active_document
                    && let Some(doc) = docking::document_mut(&mut self.dock, id)
                    && let Some(editor) = doc.as_sql_editor()
                {
                    editor.execute(scope, force, &mut self.state);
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
            AppCommand::OpenHistoryEntry { sql, connection_id } => {
                let session = connection_id.and_then(|id| {
                    self.state
                        .sessions()
                        .into_iter()
                        .find(|s| s.descriptor().id == id)
                });
                self.new_query(EditorRequest {
                    session,
                    sql: Some(sql),
                    ..Default::default()
                });
            }
            AppCommand::ClearHistory => {
                if let Err(error) = self.state.stores.clear_history() {
                    self.state.report(&error, "Error_IoFailure");
                }
                self.state.history_version += 1;
            }
            AppCommand::ShowTool(kind) => docking::show_tool(&mut self.dock, kind),
            AppCommand::ResetLayout => {
                let mut documents: Vec<Box<dyn Document>> = Vec::new();
                let old = std::mem::replace(&mut self.dock, DockState::new(Vec::new()));
                for tab in into_tabs(old) {
                    if let Tab::Document(d) = tab {
                        documents.push(d);
                    }
                }
                if documents.is_empty() {
                    documents.push(Box::new(WelcomeDocument::new(self.ids.next_id())));
                }
                self.dock = docking::default_layout(documents);
                // The default layout has every panel: match it to the explorer layout again.
                self.connections_panel = (None, None);
            }
            AppCommand::ShowPreferences => {
                let prefs = crate::overlays::preferences::Preferences::new(&self.state);
                self.overlays.push(Box::new(prefs), now);
            }
            AppCommand::ShowAbout => self
                .overlays
                .push(Box::new(crate::overlays::about::About), now),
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
            AppCommand::ShowConfirmation(confirmation) => self.overlays.push(confirmation, now),
            AppCommand::ShowOverlay(overlay) => self.overlays.push(overlay, now),
            AppCommand::CloseOverlay => self.overlays.pop(),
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
            AppCommand::OpenTableDesigner { session, node } => {
                self.phase2(|s, id| phase2::open_table_designer(s, id, session, node))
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
            AppCommand::ExportHistory => self.phase2(|s, _| phase2::export_history(s)),
            AppCommand::ImportHistory => self.phase2(|s, _| phase2::import_history(s)),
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

/// Opens a folder in the platform's file manager.
fn open_folder(path: &std::path::Path) {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    if let Err(error) = std::process::Command::new(program).arg(path).spawn() {
        tracing::warn!(target: "gogosql_ui", "Could not open {}: {error}", path.display());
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
            if work::blocks_window_close(self) {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.state.send(AppCommand::Quit);
            } else {
                work::save(self);
                self.quitting = true;
                if let Some(p) = self.placement {
                    self.state.stores.save_window_placement(p);
                }
                self.save_layout();
                self.state.connections.disconnect_all();
            }
        }

        self.poll_background();
        crate::admin::scheduler::tick(&mut self.state);
        work::frame(self, &ctx);
        self.shortcuts(&ctx);
        self.track_active_document();
        self.sync_connections_panel();

        let p = Palette::of(&ctx);
        let window = ui.max_rect();
        let full = crate::shell::window_frame::content_rect(ui, window, p);
        let corner = crate::shell::window_frame::radius(ui);
        ui.painter()
            .rect_filled(full, CornerRadius::same(corner), p.workbench);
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
            has_session: self.state.active_session.is_some() || !self.state.sessions().is_empty(),
            is_executing,
        };
        titlebar::show(ui, title_rect, &mut self.state, &menu, self.icon.as_ref());

        // ---- the dock (or the work sessions page over it) ------------------------------------
        let mut dock_ui = ui.new_child(UiBuilder::new().max_rect(middle));
        let style = docking::dock_style(&dock_ui);
        self.tools.notifications_visible = false;
        let opacity = work::main_area_opacity(self, ui.ctx());
        if opacity < 1.0 {
            dock_ui.multiply_opacity(opacity);
        }
        if !work::page(self, &mut dock_ui) {
            let mut viewer = ShellTabViewer {
                state: &mut self.state,
                tools: &mut self.tools,
            };
            // Named splitters (vendored egui_dock patch); only re-set when the culture changes.
            let splitter = t("Dock_Splitter");
            if self.dock.translations.accessibility.splitter != splitter {
                self.dock.translations.accessibility.splitter = splitter;
            }
            DockArea::new(&mut self.dock)
                .id(egui::Id::unique("gogosql_dock"))
                .style(style)
                .show_leaf_collapse_buttons(false)
                .show_leaf_close_all_buttons(false)
                .show_inside(&mut dock_ui, &mut viewer);
        }

        // ---- status bar -------------------------------------------------------------------
        let status = self
            .active_document
            .and_then(|id| docking::document_mut(&mut self.dock, id))
            .map(|d| d.status())
            .unwrap_or_default();
        statusbar::show(ui, status_rect, &mut self.state, &status);

        resize::handles(ui, crate::shell::window_frame::resize_rect(window, full));
        // A document capturing its own pixels this frame keeps dialogs and toasts out of it.
        if !crate::shell::take_overlay_suppression(&ctx) {
            self.overlays.show(&ctx, full, &mut self.state);
            toasts::show(&ctx, middle, &mut self.toasts, &mut self.state);
        } else {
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
        // A session that reopened a lost connection on its own says so, once.
        for session in self.state.sessions() {
            if session.take_reconnected() {
                self.state.notify_simple(
                    NotificationSeverity::Information,
                    "Session_ReconnectedTitle",
                    Some("Session_Reconnected"),
                    &[session.descriptor().display_name.clone()],
                );
            }
        }
        // Commands sent by the last round wait for the next frame, which must come.
        if self.state.has_commands() {
            ctx.request_repaint();
        }
        if !self.state.tasks.active().is_empty() {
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
        self.state.stores.shutdown();
        crate::documents::er_print::delete_temp_files();
    }
}

/// The largest script the editor opens: the editor keeps the whole text in memory and lays it
/// out every frame, so a multi-gigabyte dump would freeze the UI.
pub const MAX_SCRIPT_BYTES: u64 = 32 * 1024 * 1024;

/// Reads a script, refusing one too large for the editor.
fn read_script(path: &std::path::Path) -> std::io::Result<String> {
    let size = std::fs::metadata(path)?.len();
    if size > MAX_SCRIPT_BYTES {
        return Err(std::io::Error::other(tf(
            "File_TooLarge",
            &[&(size / (1024 * 1024)), &(MAX_SCRIPT_BYTES / (1024 * 1024))],
        )));
    }
    std::fs::read_to_string(path)
}
