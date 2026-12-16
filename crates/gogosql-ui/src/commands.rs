//! **Command** pattern (GoF): every action the user can take, as a value. Menus, toolbars,
//! context menus, shortcuts and overlays never act directly; they queue an [`AppCommand`] on the
//! [`crate::state::AppState`], and the shell dispatches the queue once per frame in one place
//! (`app.rs`). This keeps each view free of the dock and of every other view, and gives
//! confirmations a natural way to carry "what to do if the user says yes".
//!
//! The phase-2 variants (designers, wizards, diagram, monitor, server properties) are already
//! here; they are routed to [`crate::phase2`], whose functions phase 2 replaces.

use crate::docking::ToolKind;
use gogosql_abstractions::{ConnectionDescriptor, ExportSource, MetadataNode, ScriptKind};
use gogosql_data::Session;
use std::path::PathBuf;
use std::sync::Arc;

/// How much of the editor's text a run covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecuteScope {
    /// The selection when there is one, else the whole script (F5).
    Default,
    /// Only the selection; nothing happens without one.
    Selection,
    /// The statement under the caret (Ctrl+Enter).
    CurrentStatement,
    /// The whole script, whatever is selected (Ctrl+Shift+Enter).
    Script,
}

/// What to do with the user's named panel layouts. The default one is not among them: it is
/// brought back by [`AppCommand::ResetLayout`] and never changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelLayoutAction {
    /// Keeps the panels as they are now under this name, replacing a layout that has it.
    Save(String),
    Apply(String),
    Rename {
        from: String,
        to: String,
    },
    Delete(String),
    /// Opens the window that manages them.
    Manage,
}

/// What a scope of the ER diagram covers.
#[derive(Debug, Clone, PartialEq)]
pub enum ErScope {
    /// Every table of a schema (or of the database when the engine has no schemas).
    Schema(Option<String>),
    /// Just these tables.
    Tables(Vec<MetadataNode>),
}

/// Editing actions the Edit menu sends to the editor in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorAction {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Find,
    Replace,
    GoToLine,
    ToggleComment,
    UpperCase,
    LowerCase,
    Complete,
}

/// What the routine debugger in front is asked to do (its toolbar and its shortcuts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebuggerAction {
    StepInto,
    StepOver,
    Continue,
    Stop,
}

/// A request to open a SQL editor.
#[derive(Clone, Default)]
pub struct EditorRequest {
    pub session: Option<Arc<Session>>,
    pub sql: Option<String>,
    pub title: Option<String>,
    /// Run the text as soon as the editor opens (row previews only: everything else is a change
    /// the user must read first).
    pub run: bool,
    pub path: Option<PathBuf>,
}

impl EditorRequest {
    /// The command that opens (and, with `run`, runs) the request. A run against a production
    /// connection is asked about first: the text runs only after the user says yes, as every
    /// change to production is.
    pub fn into_command(self) -> AppCommand {
        let production = self.session.as_ref().is_some_and(|s| {
            s.descriptor().environment == gogosql_abstractions::ConnectionEnvironment::Production
        });
        if !(self.run && production) {
            return AppCommand::NewQuery(self);
        }
        let name = self
            .session
            .as_ref()
            .map(|s| crate::workspace::connection_name(s.descriptor()))
            .unwrap_or_default();
        let review = EditorRequest {
            run: false,
            ..self.clone()
        };
        let confirmation = crate::overlays::confirmation::Confirmation::new(
            crate::i18n::t("Execution_ProductionTitle"),
            crate::i18n::tf("Execution_ProductionMessage", &[&name]),
            crate::i18n::t("Execution_RunAnyway"),
            vec![AppCommand::NewQuery(self)],
        )
        .alternative(
            crate::i18n::t("Execution_OpenWithoutRunning"),
            vec![AppCommand::NewQuery(review)],
        );
        AppCommand::ShowConfirmation(Box::new(confirmation))
    }
}

/// Every action of the application.
pub enum AppCommand {
    // ---- files and documents ---------------------------------------------------------------
    NewQuery(EditorRequest),
    OpenFile,
    SaveActive,
    SaveActiveAs,
    /// Saves an export definition as a repeatable task (the scheduler writes it off the
    /// interface thread).
    SaveExportAsTask(Box<gogosql_persistence::scheduler::SavedExport>),
    /// Stops a running plugin invocation (cancels its token and any query it is waiting on).
    StopPluginRun(u64),
    /// Closes documents; `force` skips the unsaved-work question (the user already answered).
    CloseDocuments {
        ids: Vec<crate::documents::DocumentId>,
        force: bool,
    },
    /// Closes every document but this one (asking about unsaved work).
    CloseOtherDocuments(crate::documents::DocumentId),
    /// Closes every document (asking about unsaved work).
    CloseAllDocuments,
    /// Stops waiting for a document's save to close its tab (the save itself goes on).
    CancelClose(crate::documents::DocumentId),
    /// Saves documents and closes each once its save succeeded; `quit` quits after the last.
    SaveAndClose {
        ids: Vec<crate::documents::DocumentId>,
        quit: bool,
    },
    Quit,
    /// Quits without asking again (the user already said yes).
    ForceQuit,

    // ---- connections -----------------------------------------------------------------------
    NewConnection,
    EditConnection(uuid::Uuid),
    DuplicateConnection(uuid::Uuid),
    /// Asks, then forgets a saved connection.
    DeleteConnection(uuid::Uuid),
    DeleteConnectionConfirmed(uuid::Uuid),
    /// Saves (or replaces) a connection in the background, then reloads the list.
    SaveConnection(Box<ConnectionDescriptor>),
    /// Opens a session for a saved descriptor.
    Connect(ConnectionDescriptor),
    /// A session finished opening (from the connection editor or a saved entry).
    Connected {
        session: Arc<Session>,
        open_editor: bool,
    },
    Disconnect(uuid::Uuid),
    DisconnectActive,
    /// Reads the saved connections again, in the background.
    ReloadSavedConnections,

    // ---- explorer and objects --------------------------------------------------------------
    RefreshExplorer,
    /// Drops cached catalogue below a node (or everything) and reloads what is shown.
    InvalidateExplorer {
        session_id: uuid::Uuid,
    },
    /// Adds databases to the explorer tree of a saved connection (engines that list several
    /// databases of a server: SQL Server). Saved with the connection.
    /// Sets the databases a connection's explorer tree lists beside its own (in order), and
    /// whether it lists every database of the server instead ("Show all databases"). Saved
    /// with the connection; the server is not touched.
    SetExplorerDatabases {
        connection: uuid::Uuid,
        databases: Vec<String>,
        show_all: bool,
    },
    /// Drops a database added to a connection's explorer tree, through the connection (the
    /// explorer's session positioned on it lets go first, when idle). `session` is that
    /// database's session.
    DropListedDatabase {
        session: Arc<Session>,
        node: MetadataNode,
    },
    /// Takes an added database out of a connection's explorer tree; the server is not touched.
    RemoveExplorerDatabase {
        connection: uuid::Uuid,
        database: String,
    },
    ShowProperties {
        session: Arc<Session>,
        node: MetadataNode,
    },
    Script {
        session: Arc<Session>,
        node: MetadataNode,
        kind: ScriptKind,
    },
    OpenDataEditor {
        session: Arc<Session>,
        node: MetadataNode,
    },
    SelectExplorerSession(uuid::Uuid),

    // ---- editor ------------------------------------------------------------------------------
    Execute(ExecuteScope),
    /// Runs `document` again once the user said so: a SQL editor without asking about
    /// unapplied grid edits (the user already said to discard them, confirmed the run, or its
    /// SQLCMD expansion finished); a page that runs SQL (monitor, report, dashboard) through
    /// its `Document::execute` after a confirmation. It names its document: by the time it is
    /// handled another one may be the active one.
    ExecuteForced {
        document: crate::documents::DocumentId,
        scope: ExecuteScope,
        /// The run keeps the tabs already there ("Run in new tab").
        new_tab: bool,
    },
    CancelExecution,
    Explain,
    Format,
    Editor(EditorAction),
    InsertSnippet(String),
    OpenHistoryEntry {
        sql: String,
        connection_id: Option<uuid::Uuid>,
        /// The database it ran in, when the explorer added it beside the connection's own.
        database: Option<String>,
    },
    ClearHistory,
    /// Sent to the routine debugger in front; nothing happens when another document is.
    Debugger(DebuggerAction),

    // ---- shell -------------------------------------------------------------------------------
    ShowTool(ToolKind),
    /// Minimizes a docked tool panel to the strip on its edge.
    MinimizeTool(ToolKind),
    /// Docks a minimized tool panel back where it was.
    RestoreTool(ToolKind),
    /// Closes a minimized tool panel (docked ones close from their tab).
    CloseTool(ToolKind),
    /// Starts moving a docked tool panel: it follows the pointer until a click drops it.
    MoveTool(ToolKind),
    /// Slides a minimized tool panel over the workspace (`None` hides the one showing).
    PeekTool(Option<ToolKind>),
    /// The LISTEN/NOTIFY panel, listening on the session (PostgreSQL).
    ListenNotify(std::sync::Arc<gogosql_data::Session>),
    /// Switches the object explorer's layout, saves it and brings the explorer forward.
    SetExplorerLayout(gogosql_abstractions::ExplorerLayout),
    ResetLayout,
    /// Saves, restores or changes a named arrangement of the tool panels.
    PanelLayout(PanelLayoutAction),
    ShowPreferences,
    ShowAbout,
    /// A step of updating the application (Help → Check for updates, the update card).
    Update(UpdateAction),
    /// The Welcome dialog: choose the explorer layout with a drawn preview of each.
    ShowWelcome,
    OpenLogFolder,
    SetCulture(String),
    ShowConfirmation(Box<crate::overlays::confirmation::Confirmation>),
    ShowOverlay(Box<dyn crate::overlays::Overlay>),
    /// Hands an action back to a document (see [`crate::documents::Document::on_action`]).
    DocumentAction {
        id: crate::documents::DocumentId,
        action: &'static str,
    },
    ClearNotifications,
    CancelAllTasks,
    CopyToClipboard(String),

    // ---- phase 2 (routed to crate::phase2) ---------------------------------------------------
    /// Designs an existing table, opened on `tab`.
    OpenTableDesigner {
        session: Arc<Session>,
        node: MetadataNode,
        tab: crate::documents::table_designer::DesignerTab,
    },
    NewTable {
        session: Arc<Session>,
        schema: Option<String>,
    },
    OpenViewEditor {
        session: Arc<Session>,
        node: MetadataNode,
    },
    NewView {
        session: Arc<Session>,
        schema: Option<String>,
    },
    OpenRoutineEditor {
        session: Arc<Session>,
        node: MetadataNode,
    },
    NewRoutine {
        session: Arc<Session>,
        schema: Option<String>,
    },
    /// Opens an existing trigger in the trigger editor.
    OpenTriggerEditor {
        session: Arc<Session>,
        node: MetadataNode,
    },
    OpenQueryBuilder {
        session: Arc<Session>,
        node: Option<MetadataNode>,
    },
    OpenErDiagram {
        session: Arc<Session>,
        scope: ErScope,
    },
    ExportWizard {
        session: Option<Arc<Session>>,
        sources: Vec<ExportSource>,
    },
    ImportWizard {
        session: Option<Arc<Session>>,
        target: Option<MetadataNode>,
    },
    GenerateScripts {
        session: Arc<Session>,
        scope: Option<MetadataNode>,
    },
    ActivityMonitor(Arc<Session>),
    ServerProperties(Arc<Session>),

    // ---- connections, safety, work sessions, search, lock, assistant (crate::workspace) ----
    Workbench(crate::workspace::WorkbenchCommand),

    // ---- SQL editor, grid, charts, reports, dashboards (crate::workbench) ----
    Studio(crate::workbench::StudioCommand),
}

impl AppCommand {
    /// A short name for logs.
    pub fn name(&self) -> &'static str {
        match self {
            Self::NewQuery(_) => "NewQuery",
            Self::OpenFile => "OpenFile",
            Self::SaveActive => "SaveActive",
            Self::SaveActiveAs => "SaveActiveAs",
            Self::SaveExportAsTask(_) => "SaveExportAsTask",
            Self::StopPluginRun(_) => "StopPluginRun",
            Self::CloseDocuments { .. } => "CloseDocuments",
            Self::CloseOtherDocuments(_) => "CloseOtherDocuments",
            Self::CloseAllDocuments => "CloseAllDocuments",
            Self::SaveAndClose { .. } => "SaveAndClose",
            Self::CancelClose(_) => "CancelClose",
            Self::Quit => "Quit",
            Self::ForceQuit => "ForceQuit",
            Self::NewConnection => "NewConnection",
            Self::EditConnection(_) => "EditConnection",
            Self::DuplicateConnection(_) => "DuplicateConnection",
            Self::DeleteConnection(_) => "DeleteConnection",
            Self::DeleteConnectionConfirmed(_) => "DeleteConnectionConfirmed",
            Self::SaveConnection(_) => "SaveConnection",
            Self::Connect(_) => "Connect",
            Self::Connected { .. } => "Connected",
            Self::Disconnect(_) => "Disconnect",
            Self::DisconnectActive => "DisconnectActive",
            Self::ReloadSavedConnections => "ReloadSavedConnections",
            Self::RefreshExplorer => "RefreshExplorer",
            Self::InvalidateExplorer { .. } => "InvalidateExplorer",
            Self::SetExplorerDatabases { .. } => "SetExplorerDatabases",
            Self::RemoveExplorerDatabase { .. } => "RemoveExplorerDatabase",
            Self::DropListedDatabase { .. } => "DropListedDatabase",
            Self::ShowProperties { .. } => "ShowProperties",
            Self::Script { .. } => "Script",
            Self::OpenDataEditor { .. } => "OpenDataEditor",
            Self::SelectExplorerSession(_) => "SelectExplorerSession",
            Self::Execute(_) => "Execute",
            Self::ExecuteForced { .. } => "ExecuteForced",
            Self::CancelExecution => "CancelExecution",
            Self::Explain => "Explain",
            Self::Format => "Format",
            Self::Editor(_) => "Editor",
            Self::InsertSnippet(_) => "InsertSnippet",
            Self::OpenHistoryEntry { .. } => "OpenHistoryEntry",
            Self::ClearHistory => "ClearHistory",
            Self::Debugger(DebuggerAction::StepInto) => "DebuggerStepInto",
            Self::Debugger(DebuggerAction::StepOver) => "DebuggerStepOver",
            Self::Debugger(DebuggerAction::Continue) => "DebuggerContinue",
            Self::Debugger(DebuggerAction::Stop) => "DebuggerStop",
            Self::ShowTool(_) => "ShowTool",
            Self::MinimizeTool(_) => "MinimizeTool",
            Self::RestoreTool(_) => "RestoreTool",
            Self::CloseTool(_) => "CloseTool",
            Self::MoveTool(_) => "MoveTool",
            Self::PeekTool(_) => "PeekTool",
            Self::ListenNotify(_) => "ListenNotify",
            Self::SetExplorerLayout(_) => "SetExplorerLayout",
            Self::ResetLayout => "ResetLayout",
            Self::PanelLayout(_) => "PanelLayout",
            Self::ShowPreferences => "ShowPreferences",
            Self::ShowAbout => "ShowAbout",
            Self::Update(_) => "Update",
            Self::ShowWelcome => "ShowWelcome",
            Self::OpenLogFolder => "OpenLogFolder",
            Self::SetCulture(_) => "SetCulture",
            Self::ShowConfirmation(_) => "ShowConfirmation",
            Self::ShowOverlay(_) => "ShowOverlay",
            Self::DocumentAction { .. } => "DocumentAction",
            Self::ClearNotifications => "ClearNotifications",
            Self::CancelAllTasks => "CancelAllTasks",
            Self::CopyToClipboard(_) => "CopyToClipboard",
            Self::OpenTableDesigner { .. } => "OpenTableDesigner",
            Self::NewTable { .. } => "NewTable",
            Self::OpenViewEditor { .. } => "OpenViewEditor",
            Self::NewView { .. } => "NewView",
            Self::OpenRoutineEditor { .. } => "OpenRoutineEditor",
            Self::NewRoutine { .. } => "NewRoutine",
            Self::OpenTriggerEditor { .. } => "OpenTriggerEditor",
            Self::OpenQueryBuilder { .. } => "OpenQueryBuilder",
            Self::OpenErDiagram { .. } => "OpenErDiagram",
            Self::ExportWizard { .. } => "ExportWizard",
            Self::ImportWizard { .. } => "ImportWizard",
            Self::GenerateScripts { .. } => "GenerateScripts",
            Self::ActivityMonitor(_) => "ActivityMonitor",
            Self::ServerProperties(_) => "ServerProperties",
            Self::Workbench(c) => c.name(),
            Self::Studio(c) => c.name(),
        }
    }
}

/// A step of updating the application ([`crate::updates`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateAction {
    /// Look for a newer release; `manual` reports "up to date" and failures.
    Check { manual: bool },
    /// Download and verify the offered release.
    Download,
    /// Open the release's page.
    ReleaseNotes,
    /// Do not offer this version at start again.
    Skip,
    /// Install the downloaded update and restart.
    RestartNow,
    /// Hide the "update ready" card.
    Later,
    /// Check and download again after a failed update.
    Retry,
    /// Close the card.
    Dismiss,
}
