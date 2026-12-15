//! The shell side of the workbench: work sessions (named sets of tabs, connections and layout,
//! switched without losing anything and restored at the next start), reopening closed tabs,
//! Alt+1…9 and panel cycling, bookmarks, local history, the connection options that need the
//! shell (password asked each time, safety blocks, auto-commit default, idle transactions), the
//! lock screen and idle disconnection.
//!
//! A child of `app` so it can reach the dock and the shell's own operations; the shell calls it
//! from a handful of hooks (start-up, each frame, dispatch, close, quit, save, connect).

use super::GoGoSqlApp;
use crate::commands::{AppCommand, ErScope};
use crate::docking::{self, Tab, ToolKind};
use crate::documents::data_editor::DataEditorDocument;
use crate::documents::snapshot::DocumentSnapshot;
use crate::documents::sql_editor::{SqlEditorDocument, TitleSource};
use crate::documents::welcome::WelcomeDocument;
use crate::documents::{Document, DocumentId};
use crate::i18n::{t, tf};
use crate::overlays::confirmation::Confirmation;
use crate::state::simple_notification;
use crate::workspace::sessions_view;
use crate::workspace::{WorkbenchCommand as W, wb};
use egui_dock::DockState;
use gogosql_abstractions::connection_options as opts;
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ConnectionDescriptor, NotificationSeverity,
};
use gogosql_data::Session;
use gogosql_persistence::{WorkSessionRecord, WorkSessions};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod scope;

/// A SQL editor restored unconnected: the saved connection it had, and the database of that
/// connection's server it was positioned on when the explorer added one.
type Awaiting = (DocumentId, uuid::Uuid, Option<String>);

/// A work session that is not in front: its live dock (connections stay open while the app
/// runs), and the documents still waiting for their connection.
struct Parked {
    dock: DockState<Tab>,
    deferred: Vec<DocumentSnapshot>,
    awaiting: Vec<Awaiting>,
    active_document: Option<DocumentId>,
}

pub struct WorkState {
    sessions: WorkSessions,
    active: uuid::Uuid,
    parked: HashMap<uuid::Uuid, Parked>,
    /// Documents of the session in front that need a connection not open yet.
    deferred: Vec<DocumentSnapshot>,
    /// SQL editors restored unconnected, and the saved connection they had.
    awaiting: Vec<Awaiting>,
    /// The sessions version and the waiting counts `attach_sessions` last looked at.
    attach_mark: Option<(u64, usize, usize)>,
    /// Saved connections opened while each work session was in front.
    opened: HashMap<uuid::Uuid, HashSet<uuid::Uuid>>,
    /// Closed tabs, newest last (Ctrl+Shift+T).
    closed: Vec<DocumentSnapshot>,
    /// Connections opened by a restore: no new editor is opened for them.
    quiet: HashSet<uuid::Uuid>,
    /// A hash of the work sessions as last written: equal means nothing to write.
    last_saved: u64,
    /// What the autosave last looked at (the last input, the open sessions): when neither
    /// moved, nothing can have changed and the documents are not even snapshotted.
    autosave_mark: (Instant, u64),
    last_autosave: Instant,
    last_revisions: Instant,
    last_activity: Instant,
    locked: bool,
    /// The quit confirmation, while it may be open.
    pub(super) quit_dialog: Option<u64>,
    idle_disconnected: bool,
    /// For each session with an open transaction: the last activity the idle time was measured
    /// from, and whether that idle stretch was warned about.
    transactions: HashMap<uuid::Uuid, (Instant, bool)>,
    /// When open transactions were last looked at: their limits are in seconds, so once a
    /// second is enough (not a session list and the safety rules every frame).
    transactions_checked: Instant,
    /// The work session whose saved records were last turned into documents, and which
    /// document each record became (records skipped or waiting for a connection have none).
    built: (uuid::Uuid, Vec<(usize, DocumentId)>),
    unbounded_for: Option<UnboundedKey>,
    started: bool,
    /// A work session is loaded in the dock. `false` while the start page waits for a choice:
    /// nothing is saved then, so the placeholder dock never overwrites a session.
    loaded: bool,
    /// The work sessions page, when it covers the main area.
    page: Option<crate::shell::sessions_page::SessionsPage>,
    /// Bumped by every change the published sessions view shows.
    revision: u64,
    /// What the published view was built from; a different key rebuilds it.
    view_key: Option<ViewKey>,
    /// Today, refreshed once a minute (the "last used" texts are relative to it).
    today: (chrono::NaiveDate, Instant),
    /// The window title last sent to the system.
    window_title: String,
    /// What the main area showed last frame (the page, or which session) and since when: a
    /// change fades the main area in briefly.
    shown: Option<(bool, uuid::Uuid)>,
    shown_since: f64,
    /// Each session's own saved connections: the lists of the others, copies and deletions.
    scope: scope::Scope,
    /// The work session whose connections are offered for reconnecting once its saved list is
    /// read (the question looks them up there, never in the list of the session left).
    reconnect_for: Option<uuid::Uuid>,
}

/// The inputs of the published sessions view: it is rebuilt only when one of them moves.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ViewKey {
    revision: u64,
    culture: u64,
    privacy: bool,
    today: chrono::NaiveDate,
    documents: usize,
    connections: usize,
    /// The saved connections' revision: a renamed connection shows its new name on the cards.
    saved: u64,
    /// The open connections of every session (the status bar's parked indicator).
    open: crate::state::SessionsKey,
}

impl Default for WorkState {
    fn default() -> Self {
        Self {
            sessions: WorkSessions::default(),
            active: uuid::Uuid::nil(),
            parked: HashMap::new(),
            deferred: Vec::new(),
            awaiting: Vec::new(),
            attach_mark: None,
            opened: HashMap::new(),
            closed: Vec::new(),
            quiet: HashSet::new(),
            last_saved: 0,
            autosave_mark: (Instant::now(), 0),
            last_autosave: Instant::now(),
            last_revisions: Instant::now(),
            last_activity: Instant::now(),
            locked: false,
            quit_dialog: None,
            idle_disconnected: false,
            transactions: HashMap::new(),
            transactions_checked: Instant::now(),
            built: (uuid::Uuid::nil(), Vec::new()),
            unbounded_for: None,
            started: false,
            loaded: false,
            page: None,
            revision: 0,
            view_key: None,
            today: (chrono::Local::now().date_naive(), Instant::now()),
            window_title: String::new(),
            shown: None,
            shown_since: 0.0,
            scope: scope::Scope::default(),
            reconnect_for: None,
        }
    }
}

const AUTOSAVE: Duration = Duration::from_secs(20);
const REVISIONS: Duration = Duration::from_secs(300);
const CLOSED_KEEP: usize = 30;

// ---- start-up ----------------------------------------------------------------------------------

/// Loads the work sessions and shows the sessions page, the last session's card selected.
pub fn startup(app: &mut GoGoSqlApp) {
    if let Err(error) = app.state.connections.start_keep_alive() {
        app.state.report(&error, "DataError_KeepAliveNoThread");
    }
    crate::workspace::prefs::apply(&app.state.ctx, &app.state.settings);
    let mut sessions = app.state.stores.work.load();
    if sessions.sessions.is_empty() {
        sessions.sessions.push(WorkSessionRecord {
            id: uuid::Uuid::new_v4(),
            name: t("WorkSession_Default").to_string(),
            ..Default::default()
        });
    }
    let active = sessions
        .active
        .filter(|id| sessions.sessions.iter().any(|s| s.id == *id))
        .unwrap_or(sessions.sessions[0].id);
    sessions.active = Some(active);
    // Sessions saved before colours existed get one by position, kept from now on.
    for (position, record) in sessions.sessions.iter_mut().enumerate() {
        record.color = Some(sessions_view::color_of(record.color, position));
    }
    // The connections saved before each session had its own stay with the session that held
    // them then (the first, the default one), and so do the folders the explorer kept.
    let owner = sessions.connections_owner();
    sessions.connections_owner = owner;
    if let Some(record) = sessions
        .sessions
        .iter_mut()
        .find(|s| Some(s.id) == owner && s.folders.is_none())
    {
        record.folders = Some(crate::tools::explorer::legacy_folders(&app.state.paths));
    }
    app.work.sessions = sessions;
    app.work.active = active;
    scope::enter(app, active);
    scope::load_listings(app);
    if !demo_skips_page(app) {
        // The start page, always: the user picks the session to open (the last one is
        // preselected, so Enter carries on where they left off).
        app.work.page = Some(crate::shell::sessions_page::SessionsPage::opening());
        app.work.last_saved = fingerprint(&mut app.work.sessions);
        publish(app);
        return;
    }
    app.work.loaded = true;
    if let Some(record) = app
        .work
        .sessions
        .sessions
        .iter()
        .find(|s| s.id == active)
        .cloned()
        && !record.documents.is_empty()
    {
        let (dock, deferred, awaiting, front) = build_dock(app, &record);
        app.dock = dock;
        app.work.deferred = deferred;
        app.work.awaiting = awaiting;
        app.work.attach_mark = None;
        app.active_document = front;
        app.work.reconnect_for = Some(record.id);
    }
    app.work.last_saved = fingerprint(&mut app.work.sessions);
    publish(app);
}

/// Scripted screenshots of anything but the sessions page start inside the last session.
/// Opens the Welcome dialog once per profile, as soon as a work session is loaded and no other
/// dialog is up (so it never covers the start page). The flag is saved at once: closing the
/// dialog any way, or quitting, does not bring it back. Demo runs (screenshots) never show it.
pub fn first_run_welcome(app: &mut GoGoSqlApp) {
    if app.state.settings.ext.welcome_shown || !app.work.loaded || app.overlays.is_open() {
        return;
    }
    #[cfg(feature = "demo")]
    if app.demo.is_some() {
        return;
    }
    app.state.settings.ext.welcome_shown = true;
    app.state.save_settings();
    app.state.send(AppCommand::ShowWelcome);
}

fn demo_skips_page(app: &GoGoSqlApp) -> bool {
    #[cfg(feature = "demo")]
    {
        app.demo.as_ref().is_some_and(|d| !d.shows_sessions())
    }
    #[cfg(not(feature = "demo"))]
    {
        let _ = app;
        false
    }
}

/// Puts back the explorer layout a work session was left in (sessions saved before layouts
/// existed keep the current one).
fn restore_explorer_layout(app: &mut GoGoSqlApp, id: uuid::Uuid) {
    let layout = app
        .work
        .sessions
        .sessions
        .iter()
        .find(|s| s.id == id)
        .and_then(|r| r.explorer_layout.clone())
        .and_then(|v| serde_json::from_value(v).ok());
    if let Some(layout) = layout {
        app.state.set_explorer_layout(layout);
    }
}

/// Marks the published sessions view stale: the next frame rebuilds it.
fn publish(app: &mut GoGoSqlApp) {
    app.work.revision = app.work.revision.wrapping_add(1);
    let files: Vec<(uuid::Uuid, std::path::PathBuf)> = app
        .work
        .sessions
        .sessions
        .iter()
        .map(|s| {
            (
                s.id,
                app.work.sessions.connections_file(&app.state.paths, s.id),
            )
        })
        .collect();
    if *app.state.session_files != files {
        app.state.session_files = Arc::new(files);
        app.state.session_files_rev += 1;
    }
}

/// Rebuilds the sessions view when what it shows changed, and keeps the window title on the
/// session in front. Cheap when nothing moved: a few counters compared, nothing allocated.
fn refresh_view(app: &mut GoGoSqlApp, ctx: &egui::Context) {
    if app.work.today.1.elapsed() >= Duration::from_secs(60) {
        app.work.today = (chrono::Local::now().date_naive(), Instant::now());
    }
    let key = ViewKey {
        revision: app.work.revision,
        culture: gogosql_localization::version(),
        privacy: crate::workspace::prefs::privacy() || app.state.settings.ext.privacy_mode,
        today: app.work.today.0,
        documents: docking::documents(&app.dock).count(),
        connections: app
            .work
            .opened
            .get(&app.work.active)
            .map_or(0, HashSet::len),
        saved: app.state.saved_connections_rev,
        open: app.state.sessions_key(),
    };
    if app.work.view_key == Some(key) {
        return;
    }
    app.work.view_key = Some(key);
    let view = build_view(app, key.today);
    if view.window_title != app.work.window_title {
        app.work.window_title = view.window_title.clone();
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(view.window_title.clone()));
    }
    sessions_view::publish(ctx, view);
}

/// The summaries of every work session: live docks for the sessions open in this run, the
/// saved records for the others.
fn build_view(app: &GoGoSqlApp, today: chrono::NaiveDate) -> sessions_view::SessionsView {
    use sessions_view::{LastUsed, SessionSummary, TabRef, TabSummary};
    let mut sessions = Vec::with_capacity(app.work.sessions.sessions.len());
    let mut window_title = t("App_Title").to_string();
    for (position, record) in app.work.sessions.sessions.iter().enumerate() {
        let active = app.work.loaded && record.id == app.work.active;
        let live = if active {
            Some(&app.dock)
        } else {
            app.work.parked.get(&record.id).map(|p| &p.dock)
        };
        let mut tabs = Vec::new();
        match live {
            Some(dock) => {
                for d in docking::documents(dock).filter(|d| !d.is_welcome()) {
                    tabs.push(TabSummary::new(TabRef::Live(d.id()), d.icon(), d.title()));
                }
            }
            None => {
                for (index, value) in record.documents.iter().enumerate() {
                    let Ok(snapshot) = serde_json::from_value::<DocumentSnapshot>(value.clone())
                    else {
                        continue;
                    };
                    if matches!(snapshot, DocumentSnapshot::Welcome) {
                        continue;
                    }
                    tabs.push(TabSummary::new(
                        TabRef::Stored(index),
                        egui_phosphor::regular::FILE_TEXT,
                        snapshot.caption(),
                    ));
                }
            }
        }
        // A session's connections are its saved ones: counted and named on its card and in the
        // panel from the same list.
        let saved = scope::saved_names(app, record.id);
        let last_used = if active {
            LastUsed::Today
        } else {
            LastUsed::of(
                today,
                record
                    .updated
                    .map(|u| u.with_timezone(&chrono::Local).date_naive()),
            )
        };
        if active {
            window_title = tf("Sessions_WindowTitle", &[&record.name]);
        }
        sessions.push(SessionSummary {
            id: record.id,
            name: record.name.clone(),
            color: sessions_view::session_color(record.color, record.custom_color, position),
            active,
            last: record.id == app.work.active,
            counts: sessions_view::counts(saved.len(), tabs.len()),
            connections_line: if saved.is_empty() {
                t("Sessions_NoConnections").to_string()
            } else {
                saved
                    .iter()
                    .map(|(_, name)| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            },
            tabs,
            last_used: last_used.text(),
            saved,
        });
    }
    let parked = app
        .state
        .parked_connections()
        .into_iter()
        .map(|(owner, open)| sessions_view::ParkedConnections {
            session: app
                .work
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == owner)
                .map(|s| s.name.clone())
                .unwrap_or_default(),
            connections: open
                .iter()
                .map(|s| crate::workspace::connection_name(s.descriptor()))
                .collect(),
        })
        .collect();
    sessions_view::SessionsView {
        sessions,
        window_title,
        parked,
    }
}

/// Opens a work session from the start page, the selector or the panel: switches to it, or
/// loads it when the start page was shown before any session was.
fn open_session(app: &mut GoGoSqlApp, id: uuid::Uuid) {
    if !app.work.sessions.sessions.iter().any(|s| s.id == id) {
        return;
    }
    if app.work.loaded {
        switch_to(app, id);
    } else {
        let record = app
            .work
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .unwrap_or_default();
        let (dock, deferred, awaiting, front) = build_dock(app, &record);
        // The placeholder dock holds only the welcome page: dropping it loses nothing.
        app.dock = dock;
        app.work.deferred = deferred;
        app.work.awaiting = awaiting;
        app.work.attach_mark = None;
        app.active_document = front;
        app.work.active = id;
        app.work.sessions.active = Some(id);
        app.work.loaded = true;
        scope::enter(app, id);
        app.work.reconnect_for = Some(id);
        save(app);
    }
    app.work.page = None;
    publish(app);
}

/// The `sessions` demo scenario: three sample work sessions on the start page (in memory only:
/// nothing is saved while no session is loaded).
#[cfg(feature = "demo")]
pub(super) fn demo_sessions(app: &mut GoGoSqlApp) {
    use gogosql_abstractions::ProviderId;
    let connection = |name: &str, provider: &str| ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: name.into(),
        provider_id: ProviderId::new(provider),
        parameters: Default::default(),
        environment: Default::default(),
        is_read_only: false,
    };
    let connections = [
        connection("Acme production", "postgresql"),
        connection("Acme staging", "postgresql"),
        connection("Billing (SQL Server)", "sqlserver"),
        connection("Analytics warehouse", "duckdb"),
        connection("Local notes", "sqlite"),
    ];
    let editor = |title: &str, connection: uuid::Uuid| {
        serde_json::json!({
            "kind": "sqlEditor", "title": title, "path": null, "text": "", "savedText": "",
            "caret": 0, "connectionId": connection
        })
    };
    let ago = |days: i64| Some(chrono::Utc::now() - chrono::Duration::days(days));
    let sessions = vec![
        WorkSessionRecord {
            id: uuid::Uuid::new_v4(),
            name: "Acme migration".into(),
            connection_ids: vec![connections[0].id, connections[1].id],
            documents: vec![
                editor("schema diff", connections[0].id),
                editor("orders backfill", connections[1].id),
                editor("checks", connections[0].id),
            ],
            color: Some(0),
            updated: ago(0),
            ..Default::default()
        },
        WorkSessionRecord {
            id: uuid::Uuid::new_v4(),
            name: "Monthly billing".into(),
            connection_ids: vec![connections[2].id],
            documents: vec![
                editor("invoices", connections[2].id),
                editor("late payments", connections[2].id),
            ],
            color: Some(2),
            updated: ago(1),
            ..Default::default()
        },
        WorkSessionRecord {
            id: uuid::Uuid::new_v4(),
            name: "Analytics".into(),
            connection_ids: vec![connections[3].id, connections[4].id],
            documents: vec![editor("weekly cohorts", connections[3].id)],
            color: Some(6),
            updated: ago(5),
            ..Default::default()
        },
    ];
    // Each session owns its connections: the first is in front, the others' are listed.
    for session in &sessions[1..] {
        let listing = connections
            .iter()
            .filter(|c| session.connection_ids.contains(&c.id))
            .map(|c| (c.id, c.display_name.clone()))
            .collect();
        app.work.scope.listings.insert(session.id, listing);
    }
    app.state.saved_connections_mut().extend(
        connections
            .into_iter()
            .filter(|c| sessions[0].connection_ids.contains(&c.id)),
    );
    app.state.set_work_session(sessions[0].id);
    app.work.active = sessions[0].id;
    app.work.sessions = WorkSessions {
        active: Some(sessions[0].id),
        connections_owner: Some(sessions[0].id),
        sessions,
    };
    app.work.parked.clear();
    app.work.loaded = false;
    app.work.page = Some(crate::shell::sessions_page::SessionsPage::opening());
    publish(app);
}

/// A document is about to open: the start page gives way to the session in front (loading it
/// first when none was chosen yet), so the document lands in a real session.
pub fn before_open(app: &mut GoGoSqlApp) {
    if app.work.page.is_none() {
        return;
    }
    if !app.work.loaded {
        let active = app.work.active;
        open_session(app, active);
    }
    app.work.page = None;
}

/// The opacity of the main area this frame: switching session, or between the sessions page
/// and the session, fades it in from 60 % ([`crate::motion`], `Standard`). The first frame
/// shows at once.
pub fn main_area_opacity(app: &mut GoGoSqlApp, ctx: &egui::Context) -> f32 {
    let now = ctx.input(|i| i.time);
    let key = (app.work.page.is_some(), app.work.active);
    match app.work.shown {
        Some(shown) if shown == key => {}
        Some(_) => {
            app.work.shown = Some(key);
            app.work.shown_since = now;
        }
        None => {
            app.work.shown = Some(key);
            app.work.shown_since = f64::NEG_INFINITY;
            return 1.0;
        }
    }
    let t = crate::motion::since(
        ctx,
        now,
        app.work.shown_since,
        crate::motion::Speed::Standard,
    );
    0.6 + 0.4 * t
}

/// Draws the work sessions page over the main area when it is shown; `false` otherwise.
pub fn page(app: &mut GoGoSqlApp, ui: &mut egui::Ui) -> bool {
    let Some(page) = app.work.page.as_mut() else {
        return false;
    };
    let view = sessions_view::get(ui.ctx());
    page.ui(ui, &mut app.state, &view, app.work.loaded);
    true
}

/// The open session of a saved connection; positioned on `database` when a document worked on a
/// database the explorer added beside the connection's own (never the connection's own
/// database in its place).
fn open_session_for(
    app: &GoGoSqlApp,
    connection: uuid::Uuid,
    database: Option<&str>,
) -> Option<Arc<Session>> {
    let session = app
        .state
        .sessions()
        .iter()
        .find(|s| s.descriptor().id == connection && s.is_open())
        .cloned()?;
    match database {
        Some(database) => session.database_session(database),
        None => Some(session),
    }
}

/// A SQL editor from its snapshot.
fn sql_editor(
    app: &mut GoGoSqlApp,
    snapshot: &DocumentSnapshot,
    session: Option<Arc<Session>>,
) -> Option<SqlEditorDocument> {
    let DocumentSnapshot::SqlEditor {
        title,
        path,
        text,
        saved_text,
        caret,
        row_limit,
        script,
        ..
    } = snapshot
    else {
        return None;
    };
    let id = app.ids.next_id();
    let source = match (path, title, script) {
        (Some(p), _, _) => TitleSource::File(p.clone()),
        (None, Some(t), _) => TitleSource::Custom(t.clone()),
        (None, None, Some(name)) => TitleSource::Script(name.clone()),
        _ => {
            app.untitled += 1;
            TitleSource::Untitled(app.untitled)
        }
    };
    let mut doc = SqlEditorDocument::new(id, source, text.clone(), session);
    if let Some(p) = path {
        doc = doc.with_path(p.clone());
    }
    doc = doc
        .with_saved_text(saved_text.clone())
        .with_row_limit(*row_limit);
    let caret = (*caret).min(text.chars().count());
    doc.editor.select(caret, caret);
    Some(doc)
}

/// Any other document from its snapshot, on its session.
fn document_for(
    app: &mut GoGoSqlApp,
    snapshot: &DocumentSnapshot,
    session: Arc<Session>,
) -> Option<Box<dyn Document>> {
    let id = app.ids.next_id();
    Some(match snapshot.clone() {
        DocumentSnapshot::SqlEditor { .. } => Box::new(sql_editor(app, snapshot, Some(session))?),
        DocumentSnapshot::DataEditor {
            node,
            filter,
            order,
            pending,
            ..
        } => Box::new(
            DataEditorDocument::new(id, session, node)
                .with_filter(filter, order)
                .with_pending(pending),
        ),
        DocumentSnapshot::TableDesigner { node, schema, .. } => match node {
            Some(node) => Box::new(
                crate::documents::table_designer::TableDesignerDocument::open(
                    id,
                    session,
                    node,
                    crate::documents::table_designer::DesignerTab::Columns,
                ),
            ),
            None => Box::new(
                crate::documents::table_designer::TableDesignerDocument::new_table(
                    id, session, schema,
                ),
            ),
        },
        DocumentSnapshot::ViewEditor { node, .. } => Box::new(
            crate::documents::object_editor::ViewEditorDocument::new(id, session, node),
        ),
        DocumentSnapshot::RoutineEditor { node, .. } => Box::new(
            crate::documents::object_editor::RoutineEditorDocument::new(id, session, node),
        ),
        DocumentSnapshot::TriggerEditor { node, .. } => Box::new(
            crate::documents::trigger_editor::TriggerEditorDocument::new(id, session, node),
        ),
        DocumentSnapshot::QueryBuilder { .. } => {
            Box::new(crate::documents::query_builder::QueryBuilderDocument::new(
                &app.state, id, session, None,
            ))
        }
        DocumentSnapshot::ErDiagram {
            schema,
            tables,
            depth,
            ..
        } => {
            let scope = match tables {
                Some(tables) => ErScope::Tables(tables),
                None => ErScope::Schema(schema),
            };
            Box::new(crate::documents::er_diagram::ErDiagramDocument::with_depth(
                &app.state, id, session, scope, depth,
            ))
        }
        DocumentSnapshot::ActivityMonitor { .. } => {
            Box::new(crate::documents::activity_monitor::ActivityMonitorDocument::new(id, session))
        }
        DocumentSnapshot::RoutineDebugger { node, values, .. } => Box::new(
            crate::documents::routine_debugger::RoutineDebuggerDocument::new(id, session, node)
                .with_values(values),
        ),
        DocumentSnapshot::Welcome => Box::new(WelcomeDocument::new(id)),
        DocumentSnapshot::Dashboard { .. } | DocumentSnapshot::Monitor { .. } => {
            return offline_document(app, snapshot);
        }
        DocumentSnapshot::QueryStore {
            view,
            metric,
            hours,
            ..
        } => Box::new(
            crate::documents::query_store::QueryStoreDocument::new(id, Some(session))
                .with_settings(view, metric, hours),
        ),
    })
}

/// The documents that open without a connection and find their own: a dashboard (its spec
/// names its connection) and a monitor (its lanes join as their connections open).
fn offline_document(
    app: &mut GoGoSqlApp,
    snapshot: &DocumentSnapshot,
) -> Option<Box<dyn Document>> {
    let id = app.ids.next_id();
    Some(match snapshot.clone() {
        DocumentSnapshot::Dashboard { path, spec, saved } => Box::new(
            crate::documents::dashboard::DashboardDocument::restored(id, path, spec, saved),
        ),
        DocumentSnapshot::Monitor {
            sql,
            connection_ids,
            refresh_seconds,
            by_key,
        } => Box::new(crate::documents::monitor::MonitorDocument::restored(
            id,
            sql,
            connection_ids,
            refresh_seconds,
            by_key,
        )),
        DocumentSnapshot::Welcome => Box::new(WelcomeDocument::new(id)),
        _ => return None,
    })
}

type Built = (
    DockState<Tab>,
    Vec<DocumentSnapshot>,
    Vec<Awaiting>,
    Option<DocumentId>,
);

/// The dock of a saved work session: what can open now opens, the rest waits for its connection.
fn build_dock(app: &mut GoGoSqlApp, record: &WorkSessionRecord) -> Built {
    let mut documents: Vec<Box<dyn Document>> = Vec::new();
    let mut deferred = Vec::new();
    let mut awaiting = Vec::new();
    let mut front = None;
    let mut built = Vec::new();
    for (index, value) in record.documents.iter().enumerate() {
        let Ok(snapshot) = serde_json::from_value::<DocumentSnapshot>(value.clone()) else {
            continue;
        };
        let session = snapshot
            .connection_id()
            .and_then(|c| open_session_for(app, c, snapshot.database()));
        let doc: Option<Box<dyn Document>> = match (&snapshot, session) {
            (_, Some(session)) => document_for(app, &snapshot, session),
            (DocumentSnapshot::SqlEditor { connection_id, .. }, None) => {
                let doc = sql_editor(app, &snapshot, None);
                if let (Some(doc), Some(c)) = (&doc, connection_id) {
                    awaiting.push((doc.id(), *c, snapshot.database().map(str::to_string)));
                }
                doc.map(|d| Box::new(d) as Box<dyn Document>)
            }
            (
                DocumentSnapshot::Welcome
                | DocumentSnapshot::Dashboard { .. }
                | DocumentSnapshot::Monitor { .. },
                None,
            ) => offline_document(app, &snapshot),
            (_, None) => {
                deferred.push(snapshot.clone());
                None
            }
        };
        if let Some(doc) = doc {
            if record.active_document == Some(index) {
                front = Some(doc.id());
            }
            built.push((index, doc.id()));
            documents.push(doc);
        }
    }
    if documents.is_empty() {
        documents.push(Box::new(WelcomeDocument::new(app.ids.next_id())));
    }
    let mut dock = match &record.layout {
        Some(json) => {
            docking::layout_from_json(json, documents).unwrap_or_else(docking::default_layout)
        }
        None => docking::default_layout(documents),
    };
    if let Some(id) = front {
        docking::focus_document(&mut dock, id);
    }
    app.work.built = (record.id, built);
    (dock, deferred, awaiting, front)
}

/// Asks whether to reopen the saved session's connections (or follows the remembered answer).
/// A document on its way from one work session to another: live (its state as it is, its
/// connection included) or as a snapshot (a session not loaded in this run).
enum Moving {
    Live(Box<dyn Document>, Option<Awaiting>),
    Saved(Box<DocumentSnapshot>),
}

/// Whether a document works on saved connection `connection` (bound to it, or waiting for it).
fn works_on(doc: &dyn Document, connection: uuid::Uuid) -> bool {
    doc.session()
        .is_some_and(|s| s.descriptor().id == connection)
        || doc
            .snapshot()
            .and_then(|s| s.connection_id())
            .is_some_and(|c| c == connection)
}

/// Moves the tabs that work on `connection` from work session `from` to `to`, whether each
/// session is in front, parked or only saved: live documents keep their state (unsaved text,
/// results, their open connection), saved ones their snapshot.
pub(super) fn move_documents(
    app: &mut GoGoSqlApp,
    connection: uuid::Uuid,
    from: uuid::Uuid,
    to: uuid::Uuid,
) {
    let mut moving = Vec::new();
    // Out of `from`.
    let live = if from == app.work.active && app.work.loaded {
        Some((
            &mut app.dock,
            &mut app.work.deferred,
            &mut app.work.awaiting,
            &mut app.active_document,
        ))
    } else {
        app.work.parked.get_mut(&from).map(|p| {
            (
                &mut p.dock,
                &mut p.deferred,
                &mut p.awaiting,
                &mut p.active_document,
            )
        })
    };
    match live {
        Some((dock, deferred, awaiting, front)) => {
            let ids: Vec<DocumentId> = docking::documents(dock)
                .filter(|d| works_on(*d, connection))
                .map(|d| d.id())
                .collect();
            for id in ids {
                if let Some(doc) = docking::take_document(dock, id) {
                    let waits = awaiting.iter().position(|(d, _, _)| *d == id);
                    moving.push(Moving::Live(doc, waits.map(|i| awaiting.remove(i))));
                    if *front == Some(id) {
                        *front = None;
                    }
                }
            }
            let (kept, moved): (Vec<_>, Vec<_>) = std::mem::take(deferred)
                .into_iter()
                .partition(|s| s.connection_id() != Some(connection));
            *deferred = kept;
            moving.extend(moved.into_iter().map(|s| Moving::Saved(Box::new(s))));
        }
        None => {
            if let Some(record) = app.work.sessions.sessions.iter_mut().find(|r| r.id == from) {
                let documents = std::mem::take(&mut record.documents);
                for value in documents {
                    match serde_json::from_value::<DocumentSnapshot>(value.clone()) {
                        Ok(s) if s.connection_id() == Some(connection) => {
                            moving.push(Moving::Saved(Box::new(s)))
                        }
                        _ => record.documents.push(value),
                    }
                }
                record.active_document = None;
            }
        }
    }
    if moving.is_empty() {
        return;
    }
    // Into `to`.
    if to == app.work.active && app.work.loaded {
        for m in moving {
            match m {
                Moving::Live(doc, waits) => {
                    app.work.awaiting.extend(waits);
                    app.open(doc);
                }
                Moving::Saved(snapshot) => reopen(app, *snapshot),
            }
        }
    } else if app.work.parked.contains_key(&to) {
        // Saved documents are rebuilt first (that needs the whole app), then handed over.
        let mut docs = Vec::new();
        let mut waiting = Vec::new();
        let mut deferred = Vec::new();
        for m in moving {
            match m {
                Moving::Live(doc, waits) => {
                    waiting.extend(waits);
                    docs.push(doc);
                }
                Moving::Saved(snapshot) => match snapshot
                    .connection_id()
                    .and_then(|c| open_session_for(app, c, snapshot.database()))
                    .and_then(|session| document_for(app, &snapshot, session))
                {
                    Some(doc) => docs.push(doc),
                    None => deferred.push(*snapshot),
                },
            }
        }
        if let Some(parked) = app.work.parked.get_mut(&to) {
            for doc in docs {
                docking::open_document(&mut parked.dock, doc);
            }
            parked.awaiting.extend(waiting);
            parked.deferred.extend(deferred);
        }
    } else {
        let mut values = Vec::new();
        for m in moving {
            let snapshot = match m {
                Moving::Live(mut doc, _) => {
                    let snapshot = doc.snapshot();
                    doc.on_close(&mut app.state);
                    snapshot
                }
                Moving::Saved(snapshot) => Some(*snapshot),
            };
            if let Some(v) = snapshot.and_then(|s| serde_json::to_value(s).ok()) {
                values.push(v);
            }
        }
        if let Some(record) = app.work.sessions.sessions.iter_mut().find(|r| r.id == to) {
            record.documents.extend(values);
        }
    }
}

/// A work session always shows a tab: when the last document closes, the welcome page opens
/// in its place. (Walking the dock's tabs costs nothing next to drawing them.)
fn keep_a_tab(app: &mut GoGoSqlApp) {
    if !app.work.loaded || app.work.page.is_some() || docking::documents(&app.dock).next().is_some()
    {
        return;
    }
    let welcome = crate::documents::welcome::WelcomeDocument::new(app.ids.next_id());
    app.active_document = Some(welcome.id());
    docking::open_document(&mut app.dock, Box::new(welcome));
}

/// Asks about reconnecting the session in front once its saved connections are read.
fn offer_reconnect(app: &mut GoGoSqlApp) {
    let Some(id) = app.work.reconnect_for else {
        return;
    };
    if id != app.work.active {
        app.work.reconnect_for = None;
        return;
    }
    if !app
        .saved_connections
        .is_loaded(&app.state.stores.connections_file())
    {
        return;
    }
    app.work.reconnect_for = None;
    if let Some(record) = app
        .work
        .sessions
        .sessions
        .iter()
        .find(|s| s.id == id)
        .cloned()
    {
        ask_reconnect(app, &record);
    }
}

fn ask_reconnect(app: &mut GoGoSqlApp, record: &WorkSessionRecord) {
    let mut wanted: Vec<uuid::Uuid> = record.connection_ids.clone();
    for value in &record.documents {
        if let Ok(s) = serde_json::from_value::<DocumentSnapshot>(value.clone())
            && let Some(c) = s.connection_id()
            && !wanted.contains(&c)
        {
            wanted.push(c);
        }
    }
    let connections: Vec<ConnectionDescriptor> = wanted
        .iter()
        .filter(|c| !app.state.is_open_or_opening(**c))
        .filter_map(|c| {
            app.state
                .saved_connections
                .iter()
                .find(|d| d.id == *c)
                .cloned()
        })
        .collect();
    if connections.is_empty() {
        return;
    }
    match app.state.settings.ext.reconnect_answer.as_str() {
        "all" => dispatch(
            app,
            W::Reconnect {
                connections,
                remember: None,
            },
        ),
        "none" => {}
        _ => {
            let now = app.now();
            app.overlays.push(
                Box::new(crate::overlays::work_sessions::ReconnectPrompt::new(
                    record.name.clone(),
                    connections,
                )),
                now,
            );
        }
    }
}

// ---- saving ----------------------------------------------------------------------------------------

fn snapshots_of(
    dock: &DockState<Tab>,
    active: Option<DocumentId>,
) -> (Vec<serde_json::Value>, Option<usize>, HashSet<uuid::Uuid>) {
    let mut out = Vec::new();
    let mut front = None;
    let mut connections = HashSet::new();
    for doc in docking::documents(dock) {
        if let Some(snapshot) = doc.snapshot() {
            if let Some(c) = snapshot.connection_id() {
                connections.insert(c);
            }
            if Some(doc.id()) == active {
                front = Some(out.len());
            }
            if let Ok(v) = serde_json::to_value(&snapshot) {
                out.push(v);
            }
        }
    }
    (out, front, connections)
}

fn record_live(
    record: &mut WorkSessionRecord,
    dock: &DockState<Tab>,
    deferred: &[DocumentSnapshot],
    active: Option<DocumentId>,
    opened: Option<&HashSet<uuid::Uuid>>,
    open_now: &HashSet<uuid::Uuid>,
) {
    let (mut documents, front, used) = snapshots_of(dock, active);
    let mut connections: HashSet<uuid::Uuid> =
        used.into_iter().filter(|c| open_now.contains(c)).collect();
    for d in deferred {
        if let Ok(v) = serde_json::to_value(d) {
            documents.push(v);
        }
        if let Some(c) = d.connection_id() {
            connections.insert(c);
        }
    }
    if let Some(opened) = opened {
        connections.extend(opened.iter().filter(|c| open_now.contains(c)));
    }
    record.documents = documents;
    record.active_document = front;
    record.layout = docking::layout_to_json(dock);
    record.connection_ids = connections.into_iter().collect();
    record.connection_ids.sort();
}

/// Brings every live work session into the records and writes them when they changed.
pub fn save(app: &mut GoGoSqlApp) {
    if !app.work.loaded {
        return;
    }
    let open_now: HashSet<uuid::Uuid> = app
        .state
        .all_sessions()
        .iter()
        .map(|s| s.descriptor().id)
        .collect();
    let active = app.work.active;
    let active_document = app.active_document;
    let mut sessions = std::mem::take(&mut app.work.sessions);
    let explorer_layout = serde_json::to_value(app.state.settings.ext.explorer_layout).ok();
    let folders = scope::folders_of(app);
    for record in sessions.sessions.iter_mut() {
        if record.id == active {
            record.explorer_layout = explorer_layout.clone();
            record.folders = Some(folders.clone());
            record_live(
                record,
                &app.dock,
                &app.work.deferred,
                active_document,
                app.work.opened.get(&record.id),
                &open_now,
            );
        } else if let Some(parked) = app.work.parked.get(&record.id) {
            record_live(
                record,
                &parked.dock,
                &parked.deferred,
                parked.active_document,
                app.work.opened.get(&record.id),
                &open_now,
            );
        }
    }
    sessions.active = Some(active);
    let hash = fingerprint(&mut sessions);
    if hash != app.work.last_saved {
        app.work.revision = app.work.revision.wrapping_add(1);
        // Timestamps only for what really changed.
        for record in sessions.sessions.iter_mut() {
            if record.id == active {
                record.updated = Some(chrono::Utc::now());
            }
        }
        // The fingerprint leaves the timestamps out, so the new `updated` alone never makes
        // the next autosave write again.
        app.work.last_saved = hash;
        // Serialized and written by the stores' background writer, not on the UI thread.
        app.state.stores.save_work_sessions(sessions.clone());
    }
    app.work.sessions = sessions;
}

/// A hash of the work sessions' JSON, streamed into the hasher: no string the size of every
/// open script is built just to compare. The `updated` timestamps are left out (taken out for
/// the hash and put back): they change because of a save, never call for one.
fn fingerprint(sessions: &mut gogosql_persistence::WorkSessions) -> u64 {
    use std::hash::Hasher;
    struct HashWriter(std::collections::hash_map::DefaultHasher);
    impl std::io::Write for HashWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.write(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let stamps: Vec<_> = sessions
        .sessions
        .iter_mut()
        .map(|r| r.updated.take())
        .collect();
    let mut writer = HashWriter(std::collections::hash_map::DefaultHasher::new());
    let _ = serde_json::to_writer(&mut writer, &*sessions);
    for (record, stamp) in sessions.sessions.iter_mut().zip(stamps) {
        record.updated = stamp;
    }
    writer.0.finish()
}

// ---- hooks -------------------------------------------------------------------------------------------

/// A connection the shell is opening for a restore: no fresh editor is opened for it.
pub fn take_quiet(app: &mut GoGoSqlApp, session: &Session) -> bool {
    app.work.quiet.remove(&session.descriptor().id)
}

/// The one rule for handing a session that just opened to the SQL editor in front; `true` when
/// the editor took it.
///
/// An editor restored with a saved connection (listed in `awaiting`) only ever takes that
/// connection: a restore that opens another connection first must never bind a script written
/// for one server to another. A connection opened quietly by a restore binds no other editor.
/// Otherwise an editor in front without a connection takes the new one, as a user expects.
pub fn bind_front_editor(app: &mut GoGoSqlApp, session: &Arc<Session>, quiet: bool) -> bool {
    let Some(front) = app.active_document else {
        return false;
    };
    let connection = session.descriptor().id;
    let waiting_for = app
        .work
        .awaiting
        .iter()
        .find(|(d, ..)| *d == front)
        .map(|(_, c, database)| (*c, database.clone()));
    // An editor that was positioned on a database the explorer added goes back there.
    let session = match waiting_for {
        Some((c, _)) if c != connection => return false,
        Some((_, Some(database))) => match session.database_session(&database) {
            Some(scoped) => scoped,
            None => return false,
        },
        Some(_) => session.clone(),
        None if quiet => return false,
        None => session.clone(),
    };
    let Some(editor) = app.active_editor() else {
        return false;
    };
    if editor.session_ref().is_some() {
        return false;
    }
    editor.set_session(Some(session));
    app.work.awaiting.retain(|(d, ..)| *d != front);
    true
}

/// Marks a SQL editor as restored unconnected, waiting for its saved connection.
pub(super) fn await_connection(app: &mut GoGoSqlApp, document: DocumentId, connection: uuid::Uuid) {
    app.work.awaiting.push((document, connection, None));
}

/// Marks a connect as a restore's quiet reconnect.
pub(super) fn mark_quiet(app: &mut GoGoSqlApp, connection: uuid::Uuid) {
    app.work.quiet.insert(connection);
}

/// A connect will not happen: the quiet-reconnect marker and the documents a restore deferred
/// for it go, so a later manual connect opens its editor and nothing pops up unasked.
pub fn connect_abandoned(app: &mut GoGoSqlApp, connection: uuid::Uuid) {
    app.state.connects_prompting.remove(&connection);
    if app.work.quiet.remove(&connection) {
        app.work
            .deferred
            .retain(|s| s.connection_id() != Some(connection));
    }
}

/// A session opened: remembered for the work session, and its default auto-commit applied.
pub fn on_connected(app: &mut GoGoSqlApp, session: &Arc<Session>) {
    let id = session.descriptor().id;
    let owner = app.state.owner_of(id);
    app.work.opened.entry(owner).or_default().insert(id);
    let rules = crate::workspace::safety::rules(&app.state, session.descriptor());
    if !rules.auto_commit && session.auto_commit() {
        let worker = session.clone();
        let task = BackgroundTaskDescriptor::new("Safety_ManualCommit")
            .category(BackgroundTaskCategory::Connection)
            .owner(session.id().to_string())
            .args(&[&crate::workspace::connection_name(session.descriptor())]);
        app.state
            .spawn(task, move |_, _| worker.set_auto_commit(false))
            .detach();
    }
}

/// A document is about to close for good: kept for "reopen closed tab".
pub fn on_close_document(app: &mut GoGoSqlApp, id: DocumentId) {
    if let Some(doc) = docking::document_mut(&mut app.dock, id)
        && let Some(snapshot) = doc.snapshot()
        && snapshot != DocumentSnapshot::Welcome
    {
        app.work.closed.push(snapshot);
        if app.work.closed.len() > CLOSED_KEEP {
            app.work.closed.remove(0);
        }
    }
    app.work.awaiting.retain(|(d, ..)| *d != id);
}

/// A script was written to its file: kept in the local history.
pub fn on_saved_file(app: &GoGoSqlApp, path: std::path::PathBuf, text: String) {
    app.state.stores.add_local_history(path, text);
}

/// What quitting would lose, by kind: each needs its own answer.
#[derive(Default)]
struct Risks {
    /// The titles of every document or session whose state cannot come back as it is.
    titles: Vec<String>,
    /// Open database transactions (committed or rolled back before quitting).
    transactions: bool,
    /// The first document of the front work session holding grid edits never applied to the
    /// database (reviewed or discarded, never "committed": they are not a transaction).
    grid_edits: Option<DocumentId>,
    /// Some work session holds unapplied grid edits.
    any_grid_edits: bool,
    /// The documents of the front work session whose unsaved work would be lost: asked about
    /// through the shared close question, which can save them.
    unsaved: Vec<DocumentId>,
    /// A parked work session holds such a document (it can only be discarded from here).
    parked_unsaved: bool,
}

/// What quitting would lose: open transactions, unapplied grid edits, and documents whose unsaved
/// work does not travel in the work session (designers with unapplied changes).
fn at_risk(app: &GoGoSqlApp) -> Risks {
    let mut risks = Risks::default();
    let mut check = |dock: &DockState<Tab>, front: bool| {
        for d in docking::documents(dock) {
            let transaction = d.status().pending_transaction;
            let edits = d.has_unapplied_grid_edits();
            let unsaved = super::closing::loses_work(d);
            if transaction || edits || unsaved {
                risks.titles.push(d.title());
            }
            if unsaved {
                if front {
                    risks.unsaved.push(d.id());
                } else {
                    risks.parked_unsaved = true;
                }
            }
            risks.transactions |= transaction;
            if edits {
                risks.any_grid_edits = true;
                if front && risks.grid_edits.is_none() {
                    risks.grid_edits = Some(d.id());
                }
            }
        }
    };
    check(&app.dock, true);
    for parked in app.work.parked.values() {
        check(&parked.dock, false);
    }
    // A transaction opened outside any tab (a session in manual-commit mode).
    for s in app.state.all_sessions().iter() {
        if s.has_pending_transaction() {
            risks.transactions = true;
            let name = tf(
                "Quit_OpenTransaction",
                &[&crate::workspace::connection_name(s.descriptor())],
            );
            if !risks.titles.contains(&name) {
                risks.titles.push(name);
            }
        }
    }
    risks
}

/// Whether closing the window must be stopped to ask first.
pub fn blocks_window_close(app: &GoGoSqlApp) -> bool {
    !at_risk(app).titles.is_empty()
}

/// Whether the quit confirmation is already open (a second close request adds nothing).
pub fn quit_dialog_open(app: &GoGoSqlApp) -> bool {
    app.work
        .quit_dialog
        .is_some_and(|id| app.overlays.contains(id))
}

/// File ▸ Exit and closing the window. Work sessions keep unsaved scripts and data-editor edits,
/// so they are not asked about; only state that cannot come back is. Unapplied result-grid
/// edits come first (review them, or discard them), then open transactions (commit or roll
/// back), then anything else (discard and quit).
pub fn on_quit(app: &mut GoGoSqlApp) {
    if quit_dialog_open(app) {
        return;
    }
    let risks = at_risk(app);
    if risks.titles.is_empty() {
        app.dispatch(AppCommand::ForceQuit);
        return;
    }
    let message = |intro: &str| format!("{}\n\n• {}", t(intro), risks.titles.join("\n• "));
    let confirmation = if risks.any_grid_edits {
        let discard = if risks.transactions {
            t("Quit_DiscardEditsAndContinue")
        } else {
            t("Quit_DiscardEditsAndQuit")
        };
        let review = risks
            .grid_edits
            .map(|id| vec![wb(W::QuitReviewEdits(id))])
            .unwrap_or_default();
        Confirmation::new(
            t("Quit_UnappliedTitle"),
            message("Quit_UnappliedMessage"),
            discard,
            vec![wb(W::QuitDiscardEdits)],
        )
        .alternative(t("Quit_ReviewEdits"), review)
    } else if risks.transactions {
        Confirmation::new(
            t("Quit_UncommittedTitle"),
            message("Quit_UncommittedMessage"),
            t("Quit_CommitAndQuit"),
            vec![wb(W::QuitResolving(true))],
        )
        .alternative(t("Quit_RollbackAndQuit"), vec![wb(W::QuitResolving(false))])
    } else if !risks.parked_unsaved {
        // Only documents in front: the shared close question, which can save them.
        super::closing::ask(app, risks.unsaved, true);
        return;
    } else {
        Confirmation::new(
            t("Shell_UnsavedTitle"),
            message("Quit_UncommittedMessage"),
            t("Shell_DiscardAndQuit"),
            vec![AppCommand::ForceQuit],
        )
    };
    let now = app.now();
    app.work.quit_dialog = Some(app.overlays.push(Box::new(confirmation), now));
}

/// "Discard edits": every unapplied grid edit of every work session is forgotten, then the
/// quit carries on (asking about open transactions, if any).
fn quit_discarding_edits(app: &mut GoGoSqlApp) {
    let docks =
        std::iter::once(&mut app.dock).chain(app.work.parked.values_mut().map(|p| &mut p.dock));
    for dock in docks {
        for (_, tab) in dock.iter_all_tabs_mut() {
            if let Tab::Document(d) = tab {
                d.discard_grid_edits();
            }
        }
    }
    // The dialog that asked is closing: the next question must not be taken for it.
    app.work.quit_dialog = None;
    on_quit(app);
}

/// "Review edits": the quit stops and the first document with unapplied edits comes to the
/// front, where its grid's Apply and Revert decide.
fn quit_reviewing_edits(app: &mut GoGoSqlApp, id: DocumentId) {
    docking::focus_document(&mut app.dock, id);
    app.active_document = Some(id);
}

/// Intercepts commands the workbench has a say on; `None` when it took the command over.
pub fn filter(app: &mut GoGoSqlApp, command: AppCommand) -> Option<AppCommand> {
    use crate::workspace::safety::rules;
    let blocked = |app: &GoGoSqlApp, session: &Session, key: &str| {
        app.state.notify_simple(
            NotificationSeverity::Warning,
            "Safety_BlockedTitle",
            Some(key),
            &[crate::workspace::connection_name(session.descriptor())],
        );
    };
    match &command {
        // Its password is being asked for already: the prompt carries on.
        AppCommand::Connect(descriptor)
            if app.state.connects_prompting.contains(&descriptor.id) =>
        {
            None
        }
        AppCommand::Connect(descriptor)
            if !app.state.is_open_or_opening(descriptor.id)
                && app
                    .state
                    .registry
                    .find(&descriptor.provider_id)
                    .and_then(|p| {
                        gogosql_data::connection_setup::password_to_ask(p.as_ref(), descriptor)
                    })
                    .is_some() =>
        {
            app.state.connects_prompting.insert(descriptor.id);
            let now = app.now();
            app.overlays.push(
                Box::new(crate::overlays::password_prompt::PasswordPrompt::new(
                    &app.state,
                    descriptor.clone(),
                )),
                now,
            );
            None
        }
        AppCommand::OpenDataEditor { session, .. }
            if rules(&app.state, session.descriptor()).block_data_edit =>
        {
            blocked(app, session, "Safety_BlockedData");
            None
        }
        AppCommand::OpenTableDesigner { session, .. }
        | AppCommand::NewTable { session, .. }
        | AppCommand::OpenViewEditor { session, .. }
        | AppCommand::NewView { session, .. }
        | AppCommand::OpenRoutineEditor { session, .. }
        | AppCommand::OpenTriggerEditor { session, .. }
        | AppCommand::NewRoutine { session, .. }
            if rules(&app.state, session.descriptor()).block_structure =>
        {
            blocked(app, session, "Safety_BlockedStructure");
            None
        }
        AppCommand::ImportWizard {
            session: Some(session),
            ..
        } if rules(&app.state, session.descriptor()).block_import => {
            blocked(app, session, "Safety_BlockedImport");
            None
        }
        AppCommand::Disconnect(id) => {
            if let Some(s) = app.state.find_session(*id) {
                let c = s.descriptor().id;
                if let Some(set) = app.work.opened.get_mut(&app.work.active) {
                    set.remove(&c);
                }
            }
            Some(command)
        }
        _ => Some(command),
    }
}

/// Copies what a plugin may read (the active editor and its grid in front) and starts it.
fn run_plugin(app: &mut GoGoSqlApp, plugin: &str, entry: gogosql_plugins::Entry) {
    let mut context = crate::workspace::plugins::RunContext::default();
    if let Some(editor) = app.active_editor() {
        context.editor_selection = editor.editor.selected_text();
        context.editor_text = Some(editor.text().to_string());
        context.session = editor.session_ref().cloned();
        context.grid = editor.results().selected_grid().map(|g| {
            let shown = g.result.without_hidden();
            let names: Vec<String> = shown.columns.iter().map(|c| c.name.clone()).collect();
            crate::workspace::plugins::table_json(&names, &shown.rows.rows)
        });
    }
    if context.session.is_none() {
        context.session = app
            .state
            .active_session
            .or(app.state.explorer_session)
            .and_then(|id| app.state.find_session(id));
    }
    crate::workspace::plugins::run(&mut app.state, plugin, entry, context);
}

// ---- each frame --------------------------------------------------------------------------------------

pub fn frame(app: &mut GoGoSqlApp, ctx: &egui::Context) {
    if !app.work.started {
        app.work.started = true;
    }
    crate::workspace::prefs::apply(ctx, &app.state.settings);
    crate::workspace::mcp::frame(&mut app.state, ctx);
    crate::workspace::extensions::frame(&mut app.state, ctx);
    let plugin_texts = crate::workspace::plugins::frame(&mut app.state, ctx);
    // Panels a plugin opened (`"placement": "panel"`) become document tabs.
    for plugin in crate::workspace::plugins::take_new_panels() {
        let id = app.ids.next_id();
        app.open(Box::new(
            crate::documents::plugin_panel::PluginPanelDocument::new(id, plugin),
        ));
    }
    for text in plugin_texts {
        match app.active_editor() {
            Some(editor) => editor.insert_snippet(&text),
            None => app
                .state
                .send(AppCommand::NewQuery(crate::commands::EditorRequest {
                    sql: Some(text),
                    ..Default::default()
                })),
        }
    }
    scope::poll(app);
    offer_reconnect(app);
    keep_a_tab(app);
    attach_sessions(app);
    refresh_view(app, ctx);
    unbounded_warning(app);
    idle(app, ctx);
    idle_transactions(app);
    if app.work.last_autosave.elapsed() >= AUTOSAVE {
        app.work.last_autosave = Instant::now();
        let mark = (app.work.last_activity, app.state.sessions_version);
        if mark != app.work.autosave_mark {
            app.work.autosave_mark = mark;
            save(app);
        }
    }
    if app.work.last_revisions.elapsed() >= REVISIONS {
        app.work.last_revisions = Instant::now();
        // Only the scripts that changed are copied (no snapshot of every document).
        for doc in docking::documents(&app.dock) {
            if let (Some(path), Some(text)) = (doc.file_path(), doc.script_text())
                && doc.has_unsaved_work()
            {
                on_saved_file(app, path.to_path_buf(), text.to_string());
            }
        }
    }
    // Running tasks repaint on their own (the app asks every 250 ms while any runs); documents
    // waiting for a connection are re-checked when the sessions change, not on a timer.
    ctx.request_repaint_after(Duration::from_secs(5));
}

/// Restored documents get their connection as soon as it is open.
fn attach_sessions(app: &mut GoGoSqlApp) {
    if app.work.awaiting.is_empty() && app.work.deferred.is_empty() {
        return;
    }
    // Nothing can attach until a session opens (or the waiting lists change).
    let mark = (
        app.state.sessions_version,
        app.work.awaiting.len(),
        app.work.deferred.len(),
    );
    if app.work.attach_mark == Some(mark) {
        return;
    }
    let awaiting = std::mem::take(&mut app.work.awaiting);
    for (doc_id, connection, database) in awaiting {
        match open_session_for(app, connection, database.as_deref()) {
            Some(session) => {
                if let Some(doc) = docking::document_mut(&mut app.dock, doc_id)
                    && let Some(editor) = doc.as_sql_editor()
                    && editor.session_ref().is_none()
                {
                    editor.set_session(Some(session));
                }
            }
            None => app.work.awaiting.push((doc_id, connection, database)),
        }
    }
    let deferred = std::mem::take(&mut app.work.deferred);
    for snapshot in deferred {
        match snapshot
            .connection_id()
            .and_then(|c| open_session_for(app, c, snapshot.database()))
        {
            Some(session) => {
                let front = app.active_document;
                if let Some(doc) = document_for(app, &snapshot, session) {
                    app.open(doc);
                    // A restored document does not take the front from what the user is on.
                    if let Some(front) = front {
                        docking::focus_document(&mut app.dock, front);
                        app.active_document = Some(front);
                    }
                }
            }
            None => app.work.deferred.push(snapshot),
        }
    }
    app.work.attach_mark = Some((
        app.state.sessions_version,
        app.work.awaiting.len(),
        app.work.deferred.len(),
    ));
}

/// The "UPDATE/DELETE without WHERE" marks of the editor in front, recomputed only when the
/// document, its text revision, its connection, the connection's dialect or the preference changes
/// (never per frame).
fn unbounded_warning(app: &mut GoGoSqlApp) {
    let enabled = app.state.settings.ext.warn_unbounded_writes;
    let front = app.active_document;
    let fallback_session = app.state.active_session;
    let Some(editor) = app.active_editor() else {
        if app.work.unbounded_for.is_some() {
            app.state.ctx.data_mut(|d| {
                d.remove::<Vec<usize>>(egui::Id::unique(crate::workspace::UNBOUNDED_KEY))
            });
            app.work.unbounded_for = None;
        }
        return;
    };
    let own = editor.session_ref().cloned();
    let revision = editor.editor.revision();
    let small = editor.text().len() < 2_000_000;
    let session = own.as_ref().map(|s| s.id()).or(fallback_session);
    // The session's dialect is part of the key: it is replaced at run time (a refresh at the
    // connection gate, a MySQL `SET sql_mode`), and its lexing decides what a WHERE is.
    let dialect = own
        .map(|s| s.dialect())
        .or_else(|| {
            session
                .and_then(|id| app.state.find_session(id))
                .map(|s| s.dialect())
        })
        .or_else(|| app.state.registry.providers().first().map(|p| p.dialect()));
    let key = UnboundedKey {
        document: front,
        revision,
        session,
        dialect: dialect.clone(),
        enabled,
    };
    if app.work.unbounded_for.as_ref() == Some(&key) {
        return;
    }
    let dialect = dialect.filter(|_| enabled && small);
    let lines = match (dialect, app.active_editor()) {
        (Some(dialect), Some(editor)) => {
            crate::workspace::safety::unbounded_lines(dialect.as_ref(), editor.text())
        }
        _ => Vec::new(),
    };
    app.work.unbounded_for = Some(key);
    app.state
        .ctx
        .data_mut(|d| d.insert_temp(egui::Id::unique(crate::workspace::UNBOUNDED_KEY), lines));
}

/// What the unbounded-write marks were computed for.
struct UnboundedKey {
    document: Option<DocumentId>,
    revision: (u64, u64),
    session: Option<uuid::Uuid>,
    /// The dialect the marks were read with, compared by identity (held, so its address is
    /// never reused by another).
    dialect: Option<Arc<dyn gogosql_sql::Dialect>>,
    enabled: bool,
}

impl PartialEq for UnboundedKey {
    fn eq(&self, other: &Self) -> bool {
        self.document == other.document
            && self.revision == other.revision
            && self.session == other.session
            && self.enabled == other.enabled
            && match (&self.dialect, &other.dialect) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

/// The lock screen covers the window: nothing of the workspace may show over it.
pub fn is_locked(app: &GoGoSqlApp) -> bool {
    app.work.locked
}

/// Lock after idle minutes (with a PIN), disconnect after idle minutes.
fn idle(app: &mut GoGoSqlApp, ctx: &egui::Context) {
    let active =
        ctx.input(|i| !i.events.is_empty() || i.pointer.is_moving() || i.pointer.any_down());
    if active {
        app.work.last_activity = Instant::now();
        app.work.idle_disconnected = false;
    }
    if app.work.locked {
        return;
    }
    let idle = app.work.last_activity.elapsed();
    let ext = &app.state.settings.ext;
    if ext.lock_after_minutes > 0
        && !ext.lock_pin_hash.is_empty()
        && idle >= Duration::from_secs(u64::from(ext.lock_after_minutes) * 60)
    {
        dispatch(app, W::Lock);
        return;
    }
    let ext = &app.state.settings.ext;
    if ext.disconnect_after_minutes > 0
        && !app.work.idle_disconnected
        && idle >= Duration::from_secs(u64::from(ext.disconnect_after_minutes) * 60)
    {
        app.work.idle_disconnected = true;
        // A session still working for the user (a query, a script, an export: every task it
        // owns) is not idle, and neither is one holding a transaction.
        let busy = busy_owners(app);
        let ids: Vec<uuid::Uuid> = app
            .state
            .all_sessions()
            .iter()
            .filter(|s| !s.has_pending_transaction() && !busy.contains(&s.id().to_string()))
            .map(|s| s.id())
            .collect();
        if !ids.is_empty() {
            for id in ids {
                app.disconnect(id);
            }
            app.state.notify_simple(
                NotificationSeverity::Information,
                "Idle_DisconnectedTitle",
                Some("Idle_Disconnected"),
                &[],
            );
        }
    }
    if ext_wants_tick(&app.state.settings.ext) {
        ctx.request_repaint_after(Duration::from_secs(15));
    }
}

fn ext_wants_tick(ext: &gogosql_abstractions::ExtendedSettings) -> bool {
    ext.lock_after_minutes > 0 || ext.disconnect_after_minutes > 0
}

/// Open transactions idle past the connection's limit are warned about, then rolled back. Idle
/// time runs from the session's last statement (`Session::last_activity`): a transaction in use
/// is never touched, nor one whose session is running something.
fn idle_transactions(app: &mut GoGoSqlApp) {
    if app.work.transactions_checked.elapsed() < Duration::from_secs(1) {
        return;
    }
    app.work.transactions_checked = Instant::now();
    let sessions = app.state.all_sessions();
    app.work.transactions.retain(|id, _| {
        sessions
            .iter()
            .any(|s| s.id() == *id && s.has_pending_transaction())
    });
    let busy = busy_owners(app);
    for session in sessions.iter() {
        if !session.has_pending_transaction() {
            continue;
        }
        let limit = crate::workspace::safety::rules(&app.state, session.descriptor())
            .idle_transaction_seconds;
        if limit == 0 || session.is_busy() || busy.contains(&session.id().to_string()) {
            continue;
        }
        let last = session.last_activity();
        let entry = app
            .work
            .transactions
            .entry(session.id())
            .or_insert((last, false));
        if entry.0 != last {
            // A statement ran since: the warning, if any, was about an older idle stretch.
            *entry = (last, false);
        }
        let age = last.elapsed();
        let limit = Duration::from_secs(u64::from(limit));
        let warn_at = limit.saturating_sub(Duration::from_secs(60).min(limit / 2));
        if age >= limit {
            app.work.transactions.remove(&session.id());
            let worker = session.clone();
            let task = BackgroundTaskDescriptor::new("Safety_IdleRollback")
                .category(BackgroundTaskCategory::Connection)
                .owner(session.id().to_string())
                .args(&[&crate::workspace::connection_name(session.descriptor())]);
            app.state
                .spawn(task, move |_, _| worker.rollback())
                .detach();
            app.state.notify_simple(
                NotificationSeverity::Warning,
                "Safety_IdleRollbackTitle",
                Some("Safety_IdleRollback"),
                &[crate::workspace::connection_name(session.descriptor())],
            );
        } else if age >= warn_at && !entry.1 {
            entry.1 = true;
            let left = (limit - age).as_secs();
            app.state.notify_simple(
                NotificationSeverity::Warning,
                "Safety_IdleWarningTitle",
                Some("Safety_IdleWarning"),
                &[
                    crate::workspace::connection_name(session.descriptor()),
                    left.to_string(),
                ],
            );
        }
    }
}

/// The sessions (by owner key) with a task still running for them.
fn busy_owners(app: &GoGoSqlApp) -> HashSet<String> {
    app.state
        .tasks
        .active()
        .into_iter()
        .filter_map(|task| task.descriptor.owner_key)
        .collect()
}

// ---- commands ------------------------------------------------------------------------------------------

fn document_ids(dock: &DockState<Tab>) -> Vec<(DocumentId, String)> {
    docking::documents(dock)
        .filter(|d| !d.is_welcome())
        .map(|d| (d.id(), d.title()))
        .collect()
}

fn reopen(app: &mut GoGoSqlApp, snapshot: DocumentSnapshot) {
    let session = snapshot
        .connection_id()
        .and_then(|c| open_session_for(app, c, snapshot.database()));
    match session {
        Some(session) => {
            if let Some(doc) = document_for(app, &snapshot, session) {
                app.open(doc);
            }
        }
        None if snapshot.works_offline() => {
            if let Some(doc) = sql_editor(app, &snapshot, None) {
                if let Some(c) = snapshot.connection_id() {
                    app.work
                        .awaiting
                        .push((doc.id(), c, snapshot.database().map(str::to_string)));
                }
                app.open(Box::new(doc));
            } else if let Some(doc) = offline_document(app, &snapshot) {
                app.open(doc);
            }
        }
        None => {
            // Reopens its connection first, quietly, then the document follows.
            if let Some(c) = snapshot.connection_id()
                && let Some(d) = app
                    .state
                    .saved_connections
                    .iter()
                    .find(|d| d.id == c)
                    .cloned()
            {
                app.work.quiet.insert(c);
                app.work.deferred.push(snapshot);
                app.dispatch(AppCommand::Connect(d));
            } else {
                // Its connection was deleted: the tab cannot come back, and the user is told.
                app.state.notify_simple(
                    NotificationSeverity::Warning,
                    "Reopen_ConnectionGoneTitle",
                    Some("Reopen_ConnectionGone"),
                    &[],
                );
            }
        }
    }
}

fn switch_to(app: &mut GoGoSqlApp, id: uuid::Uuid) {
    if id == app.work.active || !app.work.sessions.sessions.iter().any(|s| s.id == id) {
        return;
    }
    save(app);
    let leaving = app.work.active;
    let dock = std::mem::replace(&mut app.dock, DockState::new(Vec::new()));
    app.work.parked.insert(
        leaving,
        Parked {
            dock,
            deferred: std::mem::take(&mut app.work.deferred),
            awaiting: std::mem::take(&mut app.work.awaiting),
            active_document: app.active_document,
        },
    );
    // The session goes in front first: its tabs are built, and its reconnect question asked,
    // against its own saved connections.
    app.work.active = id;
    app.work.sessions.active = Some(id);
    scope::enter(app, id);
    match app.work.parked.remove(&id) {
        Some(parked) => {
            app.dock = parked.dock;
            app.work.deferred = parked.deferred;
            app.work.awaiting = parked.awaiting;
            app.work.attach_mark = None;
            app.active_document = parked.active_document;
        }
        None => {
            let record = app
                .work
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == id)
                .cloned()
                .unwrap_or_default();
            let (dock, deferred, awaiting, front) = build_dock(app, &record);
            app.dock = dock;
            app.work.deferred = deferred;
            app.work.awaiting = awaiting;
            app.work.attach_mark = None;
            app.active_document = front;
            app.work.reconnect_for = Some(id);
        }
    }
    publish(app);
    save(app);
    let name = app
        .work
        .sessions
        .sessions
        .iter()
        .find(|s| s.id == id)
        .map(|s| s.name.clone())
        .unwrap_or_default();
    app.state.notify_simple(
        NotificationSeverity::Information,
        "WorkSession_SwitchedTitle",
        Some("WorkSession_Switched"),
        &[name],
    );
}

pub fn dispatch(app: &mut GoGoSqlApp, command: W) {
    let now = app.now();
    match command {
        W::OpenAnything => {
            let documents = document_ids(&app.dock);
            let palette = crate::overlays::palette::Palette::new(&app.state, documents);
            app.overlays.push(Box::new(palette), now);
        }
        W::ReopenClosedTab => match app.work.closed.pop() {
            Some(snapshot) => reopen(app, snapshot),
            None => app.state.notify_simple(
                NotificationSeverity::Information,
                "Workbench_NothingClosed",
                None,
                &[],
            ),
        },
        W::GoToTab(n) => {
            if let Some((id, _)) = document_ids(&app.dock).get(n) {
                let id = *id;
                docking::focus_document(&mut app.dock, id);
                app.active_document = Some(id);
            }
        }
        W::FocusDocument(id) => {
            docking::focus_document(&mut app.dock, id);
            app.active_document = Some(id);
        }
        W::NextPanel => {
            // Every leaf of the dock in order; the one after the focused leaf takes the focus.
            let leaves: Vec<egui_dock::NodePath> =
                app.dock.iter_leaves().map(|(path, _)| path).collect();
            if leaves.is_empty() {
                return;
            }
            let current = app.dock.focused_leaf();
            let index = current
                .and_then(|c| leaves.iter().position(|l| *l == c))
                .map(|i| (i + 1) % leaves.len())
                .unwrap_or(0);
            app.dock.set_focused_node_and_surface(leaves[index]);
            // The keyboard focus follows: the panel's focus anchor takes it next frame.
            let leaf = leaves[index];
            if let Ok(node) = app.dock.leaf(leaf)
                && let Some(tab) = node.tabs.get(node.active.0)
            {
                let id = match tab {
                    Tab::Tool(kind) => egui::Id::unique(("tool", *kind)),
                    Tab::Document(d) => egui::Id::unique(("document", d.id())),
                };
                crate::workspace::keyboard::request_panel_focus(&app.state.ctx, id);
            }
        }
        W::RunExternalTool(index) => {
            let mut context = crate::workspace::extensions::ToolContext::default();
            if let Some(editor) = app.active_editor() {
                context.selection = editor.editor.selected_text();
                context.text = editor.text().to_string();
                context.file = editor.path.clone();
                context.session = editor.session_ref().cloned();
            }
            if context.session.is_none() {
                context.session = app
                    .state
                    .active_session
                    .or(app.state.explorer_session)
                    .and_then(|id| app.state.find_session(id));
            }
            crate::workspace::extensions::run(&app.state, index, context);
        }
        W::RunPlugin { plugin, entry } => run_plugin(app, &plugin, entry),
        W::PluginConsent {
            plugin,
            connection,
            allow,
            then,
        } => {
            crate::workspace::plugins::set_consent(&app.state, &plugin, &connection, allow);
            if let Some(entry) = then {
                run_plugin(app, &plugin, entry);
            }
        }
        W::ToggleBookmark => toggle_line_bookmark(app),
        W::BookmarkObject { session, node } => {
            let bookmark = gogosql_persistence::Bookmark {
                id: uuid::Uuid::new_v4(),
                kind: gogosql_persistence::BookmarkKind::Object,
                label: node.qualified_name.clone().unwrap_or(node.name.clone()),
                connection_id: Some(session.descriptor().id),
                connection_name: crate::workspace::connection_name(session.descriptor()),
                target: serde_json::to_string(&node).unwrap_or_default(),
                line: 0,
                created: Some(chrono::Utc::now()),
            };
            // The same object bookmarked twice stays one bookmark. The file is read and
            // written on the stores' background writer.
            let store = app.state.stores.bookmarks.clone();
            let notifications = app.state.notifications.clone();
            let reporter = app.state.reporter.clone();
            app.state.stores.write_file("bookmarks", move || {
                let exists = store.load().iter().any(|b| {
                    b.kind == bookmark.kind
                        && b.connection_id == bookmark.connection_id
                        && b.target == bookmark.target
                });
                let note = if exists {
                    simple_notification(
                        NotificationSeverity::Information,
                        "Bookmarks_Exists",
                        None,
                        &[],
                    )
                } else if let Err(error) = store.add(bookmark) {
                    reporter.report(
                        &error,
                        "Error_IoFailure",
                        gogosql_abstractions::CorrelationId::new(),
                    );
                    return Ok(());
                } else {
                    simple_notification(NotificationSeverity::Success, "Bookmarks_Added", None, &[])
                };
                notifications.notify(note);
                Ok(())
            });
        }
        W::OpenBookmark(bookmark) => open_bookmark(app, bookmark),
        W::SearchData | W::SearchSource => {
            let source = matches!(command, W::SearchSource);
            let session = app
                .state
                .active_session
                .or(app.state.explorer_session)
                .and_then(|id| app.state.find_session(id))
                .or_else(|| app.state.sessions().first().cloned());
            let overlay = crate::overlays::search::SearchOverlay::new(session, source);
            app.overlays.push(Box::new(overlay), now);
        }
        W::LocalHistory => {
            let Some(id) = app.active_document else {
                return;
            };
            let Some(editor) = app.active_editor() else {
                return;
            };
            let Some(path) = editor.path.clone() else {
                app.state.notify_simple(
                    NotificationSeverity::Information,
                    "LocalHistory_Title",
                    Some("LocalHistory_NeedsFile"),
                    &[],
                );
                return;
            };
            let current = editor.text().to_string();
            let overlay =
                crate::overlays::local_history::LocalHistory::new(&app.state, id, path, current);
            app.overlays.push(Box::new(overlay), now);
        }
        W::ReplaceEditorText(id, text) => {
            if let Some(doc) = docking::document_mut(&mut app.dock, id)
                && let Some(editor) = doc.as_sql_editor()
            {
                editor.editor.replace_text_keep_caret(text);
            }
        }
        W::OpenDataFiltered {
            session,
            node,
            filter,
        } => {
            if crate::workspace::safety::rules(&app.state, session.descriptor()).block_data_edit {
                app.state.notify_simple(
                    NotificationSeverity::Warning,
                    "Safety_BlockedTitle",
                    Some("Safety_BlockedData"),
                    &[crate::workspace::connection_name(session.descriptor())],
                );
                return;
            }
            let id = app.ids.next_id();
            app.open(Box::new(
                DataEditorDocument::new(id, session, node).with_filter(filter, String::new()),
            ));
        }
        W::OpenPath(path, line) => app.open_script(path, line),
        W::ConnectWithPassword(descriptor) => {
            app.state.connects_prompting.remove(&descriptor.id);
            app.connect(descriptor)
        }
        W::ExportConnections | W::ImportConnections => {
            let export = matches!(command, W::ExportConnections);
            let overlay = crate::overlays::connections_io::ConnectionsIo::new(&app.state, export);
            app.overlays.push(Box::new(overlay), now);
        }
        W::CopyConnectionUrl(id) => {
            if let Some(d) = app.state.saved_connections.iter().find(|d| d.id == id)
                && let Some(url) =
                    crate::workspace::url::format(d.provider_id.as_str(), &d.parameters, false)
            {
                app.state.ctx.copy_text(url);
                app.state.notify_simple(
                    NotificationSeverity::Success,
                    "Connection_UrlCopied",
                    None,
                    &[],
                );
            }
        }
        W::MoveConnection { id, folder } => {
            // A new folder (from "New folder…") is validated by its prompt; a path from
            // elsewhere is cleaned the same way.
            let folder = opts::split_folder(&opts::join_folder(&folder));
            update_connection(app, id, |d| opts::set_connection_folder(d, &folder));
        }
        W::MoveConnectionToSession { id, to } => scope::move_connection(app, id, to),
        W::RenameConnection { id, name } => {
            if !name.trim().is_empty() {
                update_connection(app, id, |d| d.display_name = name.trim().to_string());
            }
        }
        W::CreateFolder(path) => {
            if let Some((name, parent)) = path.split_last()
                && crate::tools::folders::name_problem(&app.state, parent, name, None).is_none()
            {
                app.state.connection_folders.add(path);
                save(app);
            }
        }
        W::MoveFolder { from, to } => move_folder(app, &from, &to),
        W::DeleteFolder(path) => {
            let (connections, subfolders) = crate::tools::folders::contents(&app.state, &path);
            if connections.is_empty() && subfolders == 0 {
                delete_folder(app, &path, false);
            } else {
                let dialog = crate::tools::folders::delete_confirmation(
                    &path,
                    connections.len(),
                    subfolders,
                );
                app.overlays.push(Box::new(dialog), now);
            }
        }
        W::DeleteFolderWith { path, forget } => delete_folder(app, &path, forget),
        W::ToggleFolder(path) => {
            let folders = &mut app.state.connection_folders;
            if !folders.collapsed.remove(&path) {
                folders.collapsed.insert(path);
            }
            folders.rev += 1;
            save(app);
        }
        W::TogglePrivacy => {
            app.state.settings.ext.privacy_mode = !app.state.settings.ext.privacy_mode;
            app.state.save_settings();
        }
        W::CartCopyTo(target) => app.tools.cart.copy_to_session(&mut app.state, target),
        W::ConnectAbandoned(connection) => connect_abandoned(app, connection),
        W::ApproveNextRun(key) => crate::workspace::safety::approve_next_run(&app.state.ctx, key),
        W::ShowWorkSessions => {
            save(app);
            app.work.page = Some(crate::shell::sessions_page::SessionsPage::opening());
        }
        W::HideWorkSessions => {
            // Before any session is loaded there is nothing behind the page.
            if app.work.loaded {
                app.work.page = None;
            }
        }
        W::StartRenameWorkSession(id) => {
            save(app);
            let name = app
                .work
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.name.clone())
                .unwrap_or_default();
            app.work.page = Some(crate::shell::sessions_page::SessionsPage::renaming(
                id, name,
            ));
        }
        W::ConfirmDeleteWorkSession(id) => {
            save(app);
            app.work.page = Some(crate::shell::sessions_page::SessionsPage::deleting(id));
        }
        W::StartNewWorkSession => {
            save(app);
            app.work.page = Some(crate::shell::sessions_page::SessionsPage::creating());
        }
        W::SwitchWorkSession(id) => open_session(app, id),
        W::FocusWorkSessionTab(id, tab) => {
            open_session(app, id);
            let target = match tab {
                sessions_view::TabRef::Live(doc) => Some(doc),
                // A saved tab is the document its record became when the session was built
                // (none while it waits for its connection).
                sessions_view::TabRef::Stored(index) => {
                    let (built_for, built) = &app.work.built;
                    (*built_for == id)
                        .then(|| built.iter().find(|(i, _)| *i == index).map(|(_, d)| *d))
                        .flatten()
                }
            };
            if let Some(doc) = target {
                docking::focus_document(&mut app.dock, doc);
                app.active_document = Some(doc);
            }
        }
        W::NewWorkSession {
            name,
            color,
            copy_from,
        } => {
            let id = uuid::Uuid::new_v4();
            let name = if name.trim().is_empty() {
                tf(
                    "WorkSession_NewName",
                    &[&(app.work.sessions.sessions.len() + 1)],
                )
            } else {
                name.trim().to_string()
            };
            let color = color.unwrap_or_else(|| {
                crate::theme::SessionColor::Palette(sessions_view::next_color(
                    app.work
                        .sessions
                        .sessions
                        .iter()
                        .enumerate()
                        .map(|(i, s)| sessions_view::color_of(s.color, i)),
                ))
            });
            let (palette, custom) = match color {
                crate::theme::SessionColor::Palette(i) => (i, None),
                crate::theme::SessionColor::Custom(c) => (
                    sessions_view::color_of(None, app.work.sessions.sessions.len()),
                    Some(c),
                ),
            };
            app.work.sessions.sessions.push(WorkSessionRecord {
                id,
                name,
                color: Some(palette),
                custom_color: custom,
                ..Default::default()
            });
            if let Some(from) =
                copy_from.filter(|f| app.work.sessions.sessions.iter().any(|s| s.id == *f))
            {
                save(app);
                scope::copy(app, from, id);
            }
            open_session(app, id);
        }
        W::SetWorkSessionColor(id, color) => {
            if let Some(r) = app.work.sessions.sessions.iter_mut().find(|s| s.id == id) {
                match color {
                    crate::theme::SessionColor::Palette(i) => {
                        r.color = Some(i % crate::theme::SESSION_COLOR_COUNT);
                        r.custom_color = None;
                    }
                    crate::theme::SessionColor::Custom(c) => r.custom_color = Some(c),
                }
            }
            save(app);
            publish(app);
        }
        W::RenameWorkSession(id, name) => {
            if let Some(r) = app.work.sessions.sessions.iter_mut().find(|s| s.id == id)
                && !name.trim().is_empty()
            {
                r.name = name.trim().to_string();
            }
            save(app);
            publish(app);
        }
        W::DuplicateWorkSession(id) => {
            save(app);
            if let Some(mut copy) = app
                .work
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == id)
                .cloned()
            {
                copy.id = uuid::Uuid::new_v4();
                copy.name = tf("WorkSession_CopyName", &[&copy.name]);
                copy.custom_color = None;
                copy.color = Some(sessions_view::next_color(
                    app.work
                        .sessions
                        .sessions
                        .iter()
                        .enumerate()
                        .map(|(i, s)| sessions_view::color_of(s.color, i)),
                ));
                let copy_id = copy.id;
                app.work.sessions.sessions.push(copy);
                scope::copy(app, id, copy_id);
            }
            save(app);
            publish(app);
        }
        W::DeleteWorkSession(id, discard) => {
            if id == app.work.active || app.work.sessions.sessions.len() <= 1 {
                app.state.notify_simple(
                    NotificationSeverity::Warning,
                    "WorkSession_CannotDelete",
                    None,
                    &[],
                );
                return;
            }
            // A parked session cannot save its documents from here: unsaved work is listed and
            // only lost once the user says so (the same rule as closing a tab).
            let unsaved: Vec<String> = app
                .work
                .parked
                .get(&id)
                .map(|p| {
                    docking::documents(&p.dock)
                        .filter(|d| super::closing::loses_work(*d))
                        .map(|d| d.title())
                        .collect()
                })
                .unwrap_or_default();
            if !discard && !unsaved.is_empty() {
                let confirmation = Confirmation::new(
                    tf("Shell_SaveChangesManyTitle", &[&unsaved.len().to_string()]),
                    format!(
                        "{}\n\n• {}",
                        t("Shell_SaveChangesManyMessage"),
                        unsaved.join("\n• ")
                    ),
                    t("Shell_DiscardAll"),
                    vec![wb(W::DeleteWorkSession(id, true))],
                );
                let now = app.now();
                app.overlays.push(Box::new(confirmation), now);
                return;
            }
            if let Some(mut parked) = app.work.parked.remove(&id) {
                for (_, tab) in parked.dock.iter_all_tabs_mut() {
                    if let Tab::Document(d) = tab {
                        d.on_close(&mut app.state);
                    }
                }
            }
            scope::forget(app, id);
            app.work.sessions.sessions.retain(|s| s.id != id);
            app.work.opened.remove(&id);
            save(app);
            publish(app);
        }
        W::Reconnect {
            connections,
            remember,
        } => {
            if let Some(answer) = remember {
                app.state.settings.ext.reconnect_answer = answer.to_string();
                app.state.save_settings();
            }
            for d in connections {
                app.work.quiet.insert(d.id);
                app.dispatch(AppCommand::Connect(d));
            }
        }
        W::QuitResolving(commit) => app.quit_resolving(commit),
        W::QuitDiscardEdits => quit_discarding_edits(app),
        W::QuitReviewEdits(id) => quit_reviewing_edits(app, id),
        W::Lock => {
            if app.work.locked || app.state.settings.ext.lock_pin_hash.is_empty() {
                return;
            }
            app.work.locked = true;
            save(app);
            // Anything asked while locked (a quit confirmation, a scheduled job's dialog) waits
            // underneath the lock screen until the PIN is typed.
            app.overlays
                .push_barrier(Box::new(crate::overlays::lock::LockScreen::default()), now);
        }
        W::Unlocked => {
            app.work.locked = false;
            app.work.last_activity = Instant::now();
        }
        W::ShowAssistant => {
            if !app.state.settings.ext.ai.enabled {
                app.state.notify_simple(
                    NotificationSeverity::Information,
                    "Assistant_Title",
                    Some("Assistant_Disabled"),
                    &[],
                );
                app.dispatch(AppCommand::ShowPreferences);
                return;
            }
            docking::show_tool(&mut app.dock, ToolKind::Assistant);
            // Whatever the editor in front holds becomes the assistant's context.
            let context = app.active_editor().map(|e| {
                e.editor
                    .selected_text()
                    .unwrap_or_else(|| e.text().to_string())
            });
            app.tools.assistant.set_context(context);
        }
        W::SettingsChanged => {
            crate::workspace::prefs::apply(&app.state.ctx, &app.state.settings);
        }
    }
}

/// Renames or moves folder `from` to `to`: every connection and folder inside it follows,
/// keeping its own nesting. Refused when `to` is inside `from` or names a sibling already there
/// (the menus and the drops never offer that; the rule is checked here once more).
fn move_folder(app: &mut GoGoSqlApp, from: &[String], to: &[String]) {
    let Some((name, parent)) = to.split_last() else {
        return;
    };
    let renamed_only = from.len() == to.len() && from[..from.len() - 1] == *parent;
    let except = renamed_only.then(|| from[from.len() - 1].as_str());
    if from.is_empty()
        || from == to
        || opts::folder_within(to, from)
        || crate::tools::folders::name_problem(&app.state, parent, name, except).is_some()
    {
        return;
    }
    rebase_folder(app, from, to);
}

/// Moves everything in `from` to `to` (the top level when empty): the connections, the user's
/// folders and the closed ones.
fn rebase_folder(app: &mut GoGoSqlApp, from: &[String], to: &[String]) {
    let moves: Vec<(uuid::Uuid, Vec<String>)> = app
        .state
        .saved_connections
        .iter()
        .filter_map(|d| {
            opts::rebased_folder(&opts::connection_folder(d), from, to).map(|p| (d.id, p))
        })
        .collect();
    for (id, path) in moves {
        update_connection(app, id, move |d| opts::set_connection_folder(d, &path));
    }
    app.state
        .connection_folders
        .remap(|f| opts::rebased_folder(f, from, to).or_else(|| Some(f.clone())));
    save(app);
}

/// Deletes folder `path`: its connections are forgotten with it (`forget`), or everything inside
/// moves to the top level keeping its own nesting.
fn delete_folder(app: &mut GoGoSqlApp, path: &[String], forget: bool) {
    if forget {
        let (connections, _) = crate::tools::folders::contents(&app.state, path);
        for id in connections {
            app.dispatch(AppCommand::DeleteConnectionConfirmed(id));
        }
        app.state
            .connection_folders
            .remap(|f| (!opts::folder_within(f, path)).then(|| f.clone()));
        save(app);
    } else {
        rebase_folder(app, path, &[]);
    }
}

fn update_connection(
    app: &mut GoGoSqlApp,
    id: uuid::Uuid,
    change: impl FnOnce(&mut ConnectionDescriptor),
) {
    // Changed in the list at once, so a second change made before the background save lands
    // builds on this one instead of on the stale entry; the reload then confirms it.
    let saved = app.state.saved_connections_mut();
    let Some(d) = saved.iter_mut().find(|d| d.id == id) else {
        return;
    };
    change(d);
    let d = d.clone();
    app.dispatch(AppCommand::SaveConnection(Box::new(d)));
}

/// Changes the databases a connection's explorer lists beside its own: saved with the connection
/// (when it is saved) and applied at once to its open sessions, whose trees read their first
/// level again.
/// Changes the databases a connection's explorer tree lists and its "Show all databases": in
/// the saved connection and in every open session of it, whose tree reads its roots again.
pub fn change_explorer_databases(
    app: &mut GoGoSqlApp,
    connection: uuid::Uuid,
    change: impl FnOnce(&mut Vec<String>, &mut bool),
) {
    let open: Vec<Arc<Session>> = app
        .state
        .all_sessions()
        .iter()
        .filter(|s| s.descriptor().id == connection && s.lists_databases())
        .cloned()
        .collect();
    let saved = app
        .state
        .saved_connections
        .iter()
        .find(|d| d.id == connection)
        .map(|d| (opts::explorer_databases(d), opts::show_all_databases(d)));
    let Some((mut list, mut all)) = saved.clone().or_else(|| {
        open.first()
            .map(|s| (s.explorer_databases(), s.shows_all_databases()))
    }) else {
        return;
    };
    change(&mut list, &mut all);
    if saved.is_some() {
        update_connection(app, connection, |d| {
            opts::set_explorer_databases(d, &list);
            opts::set_show_all_databases(d, all);
        });
    }
    for session in open {
        session.set_explorer_databases(&list);
        session.set_show_all_databases(all);
        app.tools.explorer.reload_roots(session.id());
    }
}

fn toggle_line_bookmark(app: &mut GoGoSqlApp) {
    let Some(editor) = app.active_editor() else {
        return;
    };
    let Some(path) = editor.path.clone() else {
        app.state.notify_simple(
            NotificationSeverity::Information,
            "Bookmarks_Title",
            Some("Bookmarks_NeedsFile"),
            &[],
        );
        return;
    };
    // Read in place: the script is not copied to find the caret's line.
    let text = editor.text();
    let caret = editor.editor.selection().1;
    let line = text.chars().take(caret).filter(|c| *c == '\n').count() + 1;
    let label = text
        .lines()
        .nth(line - 1)
        .unwrap_or("")
        .trim()
        .chars()
        .take(80)
        .collect::<String>();
    let target = path.to_string_lossy().into_owned();
    let bookmark = gogosql_persistence::Bookmark {
        id: uuid::Uuid::new_v4(),
        kind: gogosql_persistence::BookmarkKind::ScriptLine,
        label: format!(
            "{}:{line}  {label}",
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        ),
        connection_id: None,
        connection_name: String::new(),
        target,
        line,
        created: Some(chrono::Utc::now()),
    };
    // Toggled on the stores' background writer: the line's bookmark goes if it exists.
    let store = app.state.stores.bookmarks.clone();
    let reporter = app.state.reporter.clone();
    app.state.stores.write_file("bookmarks", move || {
        let existing = store.load().into_iter().find(|b| {
            b.kind == gogosql_persistence::BookmarkKind::ScriptLine
                && b.target == bookmark.target
                && b.line == bookmark.line
        });
        let outcome = match existing {
            Some(b) => store.remove(b.id),
            None => store.add(bookmark),
        };
        if let Err(error) = outcome {
            reporter.report(
                &error,
                "Error_IoFailure",
                gogosql_abstractions::CorrelationId::new(),
            );
        }
        Ok(())
    });
    docking::show_tool(&mut app.dock, ToolKind::Bookmarks);
}

fn open_bookmark(app: &mut GoGoSqlApp, bookmark: gogosql_persistence::Bookmark) {
    match bookmark.kind {
        gogosql_persistence::BookmarkKind::ScriptLine => {
            let path = std::path::PathBuf::from(&bookmark.target);
            // Already open: jump there.
            if !app.focus_open_file(&path) {
                dispatch(app, W::OpenPath(path, Some(bookmark.line)));
            } else if let Some(editor) = app.active_editor() {
                let text = editor.text();
                let index = text
                    .split_inclusive('\n')
                    .take(bookmark.line.saturating_sub(1))
                    .map(|l| l.chars().count())
                    .sum();
                editor.editor.select(index, index);
            }
        }
        gogosql_persistence::BookmarkKind::Object => {
            let Ok(node) =
                serde_json::from_str::<gogosql_abstractions::MetadataNode>(&bookmark.target)
            else {
                return;
            };
            let Some(connection) = bookmark.connection_id else {
                return;
            };
            match open_session_for(app, connection, None) {
                Some(session) => {
                    app.state.explorer_session = Some(session.id());
                    // An object of a database added to the tree opens on that database.
                    let session = session.for_node(&node);
                    if node.is_relation() {
                        app.dispatch(AppCommand::OpenDataEditor {
                            session: session.clone(),
                            node: node.clone(),
                        });
                    }
                    app.dispatch(AppCommand::ShowProperties { session, node });
                }
                None => {
                    if let Some(d) = app
                        .state
                        .saved_connections
                        .iter()
                        .find(|d| d.id == connection)
                        .cloned()
                    {
                        app.dispatch(AppCommand::Connect(d));
                        app.state.notify_simple(
                            NotificationSeverity::Information,
                            "Bookmarks_Connecting",
                            None,
                            &[],
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fingerprint;
    use gogosql_persistence::{WorkSessionRecord, WorkSessions};

    #[test]
    fn the_fingerprint_ignores_the_save_timestamp() {
        let mut sessions = WorkSessions {
            sessions: vec![WorkSessionRecord {
                name: "a".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let before = fingerprint(&mut sessions);
        let stamp = Some(chrono::Utc::now());
        sessions.sessions[0].updated = stamp;
        assert_eq!(fingerprint(&mut sessions), before);
        // The timestamp is put back after hashing.
        assert_eq!(sessions.sessions[0].updated, stamp);
        sessions.sessions[0].name = "b".into();
        assert_ne!(fingerprint(&mut sessions), before);
    }
}
