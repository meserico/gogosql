//! The SQL workbench: editor operations, run options,
//! templates, dedicated sessions, filtered tables from the grid, dashboards and reports. One
//! [`StudioCommand`] travels in one `AppCommand::Studio` variant and [`dispatch`] answers it
//! like the phase-2 entry points do.

pub mod menus;
pub mod param_prompt;
pub mod prefs;
pub mod query;
pub mod shared;
pub mod templates;

use crate::commands::{AppCommand, EditorRequest};
use crate::documents::DocumentId;
use crate::documents::sql_editor::SqlEditorDocument;
use crate::phase2::Phase2Outcome;
use crate::state::AppState;
use gogosql_abstractions::{MetadataNode, NotificationSeverity, PlanOptions};
use gogosql_data::Session;
use std::path::PathBuf;
use std::sync::Arc;

/// What the SQL editor in front is asked to do.
#[derive(Debug, Clone, PartialEq)]
pub enum EditorOp {
    InsertUuid,
    DuplicateLine,
    RunInNewTab,
    /// Show the results one under the other (or in tabs), in every editor from now on.
    StackResults(bool),
    ExplainWith(PlanOptions),
    ExpandStar,
    SuggestJoins,
    ToggleSqlcmd,
    PickDatabase,
    PickSchema,
    ManageVariables,
    ToggleSidePanel,
    ShowStatistics,
    InsertText(String),
    /// Writes the editor's text to this saved-query file, replacing it (the user confirmed).
    OverwriteSavedQuery(PathBuf),
    /// Deletes this saved-query file (the user confirmed).
    DeleteSavedQuery(PathBuf),
}

pub enum StudioCommand {
    Editor(EditorOp),
    /// A SQL editor with its own connection to the active session's server.
    NewDedicatedQuery,
    ShowRunOptions,
    ShowFormatterOptions,
    ManageTemplates,
    OpenSavedQuery(PathBuf),
    /// The data editor of a table, already filtered (follow a foreign key from the grid).
    OpenTableFiltered {
        session: uuid::Uuid,
        node: Box<MetadataNode>,
        filter: String,
    },
    NewDashboard,
    /// Reads a dashboard file on a background task; [`StudioCommand::DashboardLoaded`] opens it.
    OpenDashboard(PathBuf),
    /// A saved query read in the background, ready to open in an editor.
    SavedQueryLoaded {
        path: PathBuf,
        text: String,
    },
    /// A dashboard file read and parsed in the background, ready to open.
    DashboardLoaded {
        path: PathBuf,
        spec: Box<crate::documents::dashboard::DashboardSpec>,
    },
    /// A monitor: one query on several connections side by side, differences highlighted.
    NewMonitor,
    /// Reports: per-engine health reports, SQL Server's Query Store, the user's own.
    OpenReports,
    /// SQL Server's Query Store: regressed queries, top consumers, forced plans.
    OpenQueryStore(uuid::Uuid),
    /// The routine debugger on a function or procedure (PostgreSQL through pldebugger).
    DebugRoutine {
        session: uuid::Uuid,
        node: Box<MetadataNode>,
    },
}

impl StudioCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Editor(_) => "Studio.Editor",
            Self::NewDedicatedQuery => "Studio.NewDedicatedQuery",
            Self::ShowRunOptions => "Studio.ShowRunOptions",
            Self::ShowFormatterOptions => "Studio.ShowFormatterOptions",
            Self::ManageTemplates => "Studio.ManageTemplates",
            Self::OpenSavedQuery(_) => "Studio.OpenSavedQuery",
            Self::SavedQueryLoaded { .. } => "Studio.SavedQueryLoaded",
            Self::OpenTableFiltered { .. } => "Studio.OpenTableFiltered",
            Self::NewDashboard => "Studio.NewDashboard",
            Self::NewMonitor => "Studio.NewMonitor",
            Self::OpenDashboard(_) => "Studio.OpenDashboard",
            Self::DashboardLoaded { .. } => "Studio.DashboardLoaded",
            Self::OpenReports => "Studio.OpenReports",
            Self::OpenQueryStore(_) => "Studio.OpenQueryStore",
            Self::DebugRoutine { .. } => "Studio.DebugRoutine",
        }
    }
}

/// The application command carrying `command`.
pub fn cmd(command: StudioCommand) -> AppCommand {
    AppCommand::Studio(command)
}

/// The application command for an editor operation.
pub fn op(op: EditorOp) -> AppCommand {
    AppCommand::Studio(StudioCommand::Editor(op))
}

/// The engine family of a session: the one classification in [`gogosql_data::admin::Engine`].
pub use gogosql_data::admin::Engine;

/// The engine of `session`, classified by [`Engine::of`], the one place that reads provider ids.
pub fn engine_of(session: &Session) -> Engine {
    Engine::of(&session.provider().id())
}

/// The session the menus act on.
pub fn active_session(state: &AppState) -> Option<Arc<Session>> {
    state
        .active_session
        .or(state.explorer_session)
        .and_then(|id| state.find_session(id))
        .filter(|s| s.is_open())
}

/// Answers a studio command; `editor` is the SQL editor in front, if any.
pub fn dispatch(
    state: &mut AppState,
    id: DocumentId,
    editor: Option<&mut SqlEditorDocument>,
    command: StudioCommand,
) -> Phase2Outcome {
    prefs::ensure(state);
    match command {
        StudioCommand::Editor(operation) => {
            match editor {
                Some(editor) => editor.workbench_op(operation, state),
                None => state.notify_simple(
                    NotificationSeverity::Information,
                    "Workbench_NoEditor",
                    None,
                    &[],
                ),
            }
            Phase2Outcome::Nothing
        }
        StudioCommand::NewDedicatedQuery => {
            let Some(session) = editor
                .and_then(|e| e.session_ref().cloned())
                .or_else(|| active_session(state))
            else {
                state.notify_simple(
                    NotificationSeverity::Warning,
                    "Execution_NoConnection",
                    None,
                    &[],
                );
                return Phase2Outcome::Nothing;
            };
            Phase2Outcome::Document(Box::new(SqlEditorDocument::dedicated(id, session, state)))
        }
        StudioCommand::ShowRunOptions => {
            Phase2Outcome::Overlay(Box::new(prefs::RunOptionsOverlay::default()))
        }
        StudioCommand::ShowFormatterOptions => {
            Phase2Outcome::Overlay(Box::new(prefs::FormatterOverlay::new(state)))
        }
        StudioCommand::ManageTemplates => {
            Phase2Outcome::Overlay(Box::new(templates::TemplatesOverlay::new(state)))
        }
        StudioCommand::OpenSavedQuery(path) => {
            let descriptor =
                gogosql_abstractions::BackgroundTaskDescriptor::new("Task_ReadingFile")
                    .category(gogosql_abstractions::BackgroundTaskCategory::Import);
            // A read failure is reported by the task service.
            let pending = state.spawn(descriptor, move |_, _| {
                use crate::results::file_io;
                let bytes = file_io::read_limited(&path, file_io::MAX_LOAD_BYTES)?;
                let text = String::from_utf8_lossy(&bytes).into_owned();
                Ok(StudioCommand::SavedQueryLoaded { path, text })
            });
            state.pending_studio.push(pending);
            Phase2Outcome::Nothing
        }
        StudioCommand::SavedQueryLoaded { path, text } => Phase2Outcome::Editor(EditorRequest {
            session: active_session(state),
            sql: Some(text),
            title: None,
            run: false,
            path: Some(path),
        }),
        StudioCommand::OpenTableFiltered {
            session,
            node,
            filter,
        } => {
            let Some(session) = state.find_session(session).filter(|s| s.is_open()) else {
                state.notify_simple(NotificationSeverity::Warning, "Grid_SessionGone", None, &[]);
                return Phase2Outcome::Nothing;
            };
            Phase2Outcome::Document(Box::new(
                crate::documents::data_editor::DataEditorDocument::new(id, session, *node)
                    .with_filter(filter, String::new()),
            ))
        }
        StudioCommand::NewDashboard => Phase2Outcome::Document(Box::new(
            crate::documents::dashboard::DashboardDocument::new(id, None),
        )),
        StudioCommand::NewMonitor => Phase2Outcome::Document(Box::new(
            crate::documents::monitor::MonitorDocument::new(id, active_session(state)),
        )),
        StudioCommand::OpenDashboard(path) => {
            use crate::documents::dashboard::DashboardDocument;
            let descriptor =
                gogosql_abstractions::BackgroundTaskDescriptor::new("Task_ReadingFile")
                    .category(gogosql_abstractions::BackgroundTaskCategory::Import);
            // A read or parse failure (GGS-DASH-0001) is reported by the task service.
            let pending = state.spawn(descriptor, move |_, _| {
                let spec = DashboardDocument::load(&path)?;
                Ok(StudioCommand::DashboardLoaded {
                    path,
                    spec: Box::new(spec),
                })
            });
            state.pending_studio.push(pending);
            Phase2Outcome::Nothing
        }
        StudioCommand::DashboardLoaded { path, spec } => Phase2Outcome::Document(Box::new(
            crate::documents::dashboard::DashboardDocument::from_spec(id, path, *spec),
        )),
        StudioCommand::OpenReports => {
            let session = active_session(state);
            Phase2Outcome::Document(Box::new(crate::documents::reports::ReportsDocument::new(
                id, session,
            )))
        }
        StudioCommand::OpenQueryStore(session) => {
            let session = state.find_session(session);
            Phase2Outcome::Document(Box::new(
                crate::documents::query_store::QueryStoreDocument::new(id, session),
            ))
        }
        StudioCommand::DebugRoutine { session, node } => {
            let Some(session) = state.find_session(session).filter(|s| s.is_open()) else {
                state.notify_simple(NotificationSeverity::Warning, "Grid_SessionGone", None, &[]);
                return Phase2Outcome::Nothing;
            };
            if let Err(key) = crate::documents::routine_debugger::availability(&session) {
                state.notify_simple(NotificationSeverity::Information, key, None, &[]);
                return Phase2Outcome::Nothing;
            }
            Phase2Outcome::Document(Box::new(
                crate::documents::routine_debugger::RoutineDebuggerDocument::new(
                    id, session, *node,
                ),
            ))
        }
    }
}

/// Sends the studio commands whose background preparation (a file read) has finished; called
/// once per frame by the shell.
pub fn poll_pending(state: &mut AppState) {
    // The workbench preferences are read off the interface thread, once, from the first frame.
    prefs::start_loading(state.paths.user_data_dir());
    if state.pending_studio.is_empty() {
        return;
    }
    let mut pending = std::mem::take(&mut state.pending_studio);
    pending.retain(|p| match p.poll() {
        Some(Ok(command)) => {
            state.send(cmd(command));
            false
        }
        // The task service reported the failure.
        Some(Err(_)) => false,
        None => true,
    });
    state.pending_studio.append(&mut pending);
}
