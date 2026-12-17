//! **Facade** (GoF): [`AppState`] is the one object every view talks to. It holds the services
//! (sessions, background tasks, notifications, error reporting, stores, settings) and the queue
//! of [`AppCommand`]s, so a view needs nothing but `&mut AppState` to read what it shows and to
//! ask for what it wants done.

use crate::commands::AppCommand;
use crate::stores::Stores;
use crate::tasks::Pending;
use gogosql_abstractions::{
    BackgroundTaskDescriptor, CancellationToken, ConnectionDescriptor, CorrelationId, ErrorDetail,
    GgsError, GgsResult, Notification, NotificationSeverity, TaskContext, UserSettings,
};
use gogosql_core::{AppPaths, BackgroundTaskService, ErrorReporter, NotificationService};
use gogosql_data::{ConnectionManager, ProviderRegistry, Session};
use std::sync::Arc;
use std::time::Duration;

/// One line of the Messages tool: what the engine said, or what the shell did.
#[derive(Debug, Clone, PartialEq)]
pub struct MessageEntry {
    pub timestamp: chrono::DateTime<chrono::Local>,
    pub source: String,
    pub text: String,
    pub is_error: bool,
    /// The entry's number since the start (never reused): a view that drew the log up to some
    /// entry appends only the ones after it.
    pub seq: u64,
}

/// The most lines the Messages tool keeps: a long session must not grow the log without bound.
pub const MESSAGES_CAP: usize = 2000;

/// The services and shared state of the running application.
pub struct AppState {
    pub ctx: egui::Context,
    pub paths: AppPaths,
    pub registry: Arc<ProviderRegistry>,
    pub connections: Arc<ConnectionManager>,
    pub notifications: Arc<NotificationService>,
    pub reporter: Arc<ErrorReporter>,
    pub tasks: Arc<BackgroundTaskService>,
    pub stores: Stores,
    pub settings: UserSettings,
    /// Application updates: the check, the download and the restart into a new version.
    pub updates: crate::updates::UpdateController,
    /// Shared, so a view can hold the list while it acts on the state; changed only through
    /// `Arc::make_mut` or a new list, so a view holding the old one sees a different pointer.
    /// Changed through [`Self::set_saved_connections`] or [`Self::saved_connections_mut`],
    /// which bump [`Self::saved_connections_rev`].
    pub saved_connections: Arc<Vec<ConnectionDescriptor>>,
    /// Bumped by every change to `saved_connections`: a view that keeps no clone of the list
    /// keys its cache on this (an `Arc` address can repeat, and an in-place change keeps it).
    pub saved_connections_rev: u64,
    /// The revision the open sessions were last brought in line with.
    relabelled_rev: u64,
    /// The user's connection folders (empty ones kept) and the folders closed in the trees:
    /// shared by the Connections tool and every explorer layout, changed only by the folder
    /// commands and kept in the explorer's preferences file.
    pub connection_folders: crate::tools::folders::ConnectionFolders,
    /// The Messages tool's log, capped at [`MESSAGES_CAP`]: the oldest line leaves from the
    /// front in constant time.
    pub messages: std::collections::VecDeque<MessageEntry>,
    /// Bumped by every change to `messages` (an append, a clear): the log is capped, so its
    /// length stops telling when a line arrived.
    pub messages_rev: u64,
    /// Bumped by a clear only: a view that appends lines as they arrive starts over on it.
    pub messages_cleared: u64,
    /// The `seq` of the next entry.
    messages_next: u64,
    /// The deployment cart (see `tools::cart`), shared by the explorer and the cart panel.
    pub cart: Arc<parking_lot::Mutex<crate::tools::cart::Slot>>,
    /// The session the explorer shows; the database menu falls back to it.
    pub explorer_session: Option<uuid::Uuid>,
    /// The session of the document in front (the status bar and the database menu follow it).
    pub active_session: Option<uuid::Uuid>,
    /// Bumped whenever the set of open sessions changes, so views re-read it.
    pub sessions_version: u64,
    /// Bumped whenever query history gains an entry.
    pub history_version: u64,
    /// Connects the user walked away from; a session that opens anyway is closed by the shell.
    pub abandoned_connects: Vec<Pending<Arc<Session>>>,
    /// Studio commands prepared in the background (a dashboard file being read), sent when done.
    pub pending_studio: Vec<Pending<crate::workbench::StudioCommand>>,
    /// Saved connections (descriptor ids) the shell is opening right now.
    pub connects_in_flight: std::collections::HashSet<uuid::Uuid>,
    /// Saved connections whose password the shell is asking for ("Ask every time").
    pub connects_prompting: std::collections::HashSet<uuid::Uuid>,
    /// Documents whose tab waits for a save before it closes (shown as saving on the tab).
    pub closing_documents: std::collections::HashSet<crate::documents::DocumentId>,
    /// Sessions being closed in the background: no view may pick them again.
    closing_sessions: std::collections::HashSet<uuid::Uuid>,
    /// Changes whenever `closing_sessions` does.
    listed_revision: u64,
    /// The open sessions as last listed, with the key they were listed for: rebuilt only when
    /// the manager's list or the closing set changes (**Observer**, GoF, by version counters),
    /// so the views that ask every frame neither allocate nor take the manager's lock.
    sessions_cache: parking_lot::Mutex<Option<(SessionsKey, SessionList, SessionList)>>,
    /// Every work session and its connections file, as the work sessions last listed them (the
    /// scheduler finds a task's connection in the session that owns it).
    pub session_files: Arc<Vec<(uuid::Uuid, std::path::PathBuf)>>,
    /// Bumped whenever `session_files` or a session's list on disk changes.
    pub session_files_rev: u64,
    /// The work session in front: only its open connections are shown (see [`Self::sessions`]).
    pub work_session: uuid::Uuid,
    /// Bumped by every change of `work_session`.
    work_session_rev: u64,
    /// The work session each open connection (by saved-connection id) was opened in: the
    /// connections of another session stay open, parked, while it is not in front.
    connection_owners: std::collections::HashMap<uuid::Uuid, uuid::Uuid>,
    /// Imports, exports and scripts (one service, shared by the wizards and the history).
    pub transfer: Arc<gogosql_transfer::TransferService>,
    commands: Vec<AppCommand>,
}

/// See [`AppState::sessions_key`].
pub type SessionsKey = (u64, u64, u64);

/// The open sessions, shared (see [`AppState::sessions`]).
pub type SessionList = Arc<[Arc<Session>]>;

impl AppState {
    pub fn new(ctx: egui::Context, paths: AppPaths, stores: Stores) -> Self {
        let notifications = Arc::new(NotificationService::new());
        let reporter = Arc::new(ErrorReporter::new(notifications.clone()));
        stores.set_reporter(reporter.clone());
        let tasks = Arc::new(BackgroundTaskService::new(
            notifications.clone(),
            reporter.clone(),
        ));

        // Every service change wakes the UI: work finishes on other threads, and an
        // immediate-mode UI only notices on its next frame.
        let waker = |ctx: &egui::Context| {
            let ctx = ctx.clone();
            Box::new(move || ctx.request_repaint()) as gogosql_core::Waker
        };
        notifications.set_waker(waker(&ctx));
        tasks.set_waker(waker(&ctx));

        let registry = gogosql_providers::registry();
        let connections = Arc::new(ConnectionManager::new(registry.clone()));
        let settings = stores.load_settings(&reporter);
        if let Some(culture) = settings.culture.as_deref().filter(|c| !c.is_empty()) {
            gogosql_localization::set_culture(culture);
        }

        Self {
            ctx,
            updates: crate::updates::UpdateController::new(paths.user_data_dir()),
            paths,
            registry,
            connections,
            notifications,
            reporter,
            tasks,
            stores,
            settings,
            saved_connections: Arc::default(),
            saved_connections_rev: 0,
            relabelled_rev: 0,
            connection_folders: Default::default(),
            messages: std::collections::VecDeque::new(),
            messages_rev: 0,
            messages_cleared: 0,
            messages_next: 0,
            cart: Default::default(),
            explorer_session: None,
            active_session: None,
            sessions_version: 0,
            history_version: 0,
            abandoned_connects: Vec::new(),
            pending_studio: Vec::new(),
            connects_in_flight: Default::default(),
            connects_prompting: Default::default(),
            closing_documents: Default::default(),
            closing_sessions: Default::default(),
            listed_revision: 0,
            sessions_cache: Default::default(),
            work_session: uuid::Uuid::nil(),
            session_files: Default::default(),
            session_files_rev: 0,
            work_session_rev: 0,
            connection_owners: Default::default(),
            transfer: Arc::new(gogosql_transfer::TransferService::new(Arc::new(
                gogosql_transfer::FormatRegistry::with_colors(crate::theme::export_colors()),
            ))),
            commands: Vec::new(),
        }
    }

    /// Queues a command for the shell to dispatch at the end of the frame.
    pub fn send(&mut self, command: AppCommand) {
        self.commands.push(command);
    }

    /// Whether commands wait to be dispatched.
    pub fn has_commands(&self) -> bool {
        !self.commands.is_empty()
    }

    /// Takes every queued command.
    pub fn take_commands(&mut self) -> Vec<AppCommand> {
        std::mem::take(&mut self.commands)
    }

    /// Runs work on the background task service and returns a handle the view polls.
    pub fn spawn<T: Send + 'static>(
        &self,
        descriptor: BackgroundTaskDescriptor,
        work: impl FnOnce(&dyn TaskContext, &CancellationToken) -> GgsResult<T> + Send + 'static,
    ) -> Pending<T> {
        Pending::new(self.tasks.run(descriptor, work))
    }

    /// The open sessions of the work session in front, in the order they were opened (a
    /// shared, cached list). Another session's connections stay open but are not listed.
    pub fn sessions(&self) -> SessionList {
        self.cached_sessions().1
    }

    /// Every open session, of every work session (closing, quitting, idle checks).
    pub fn all_sessions(&self) -> SessionList {
        self.cached_sessions().0
    }

    /// `(all, of the session in front)`, rebuilt only when the key moved.
    fn cached_sessions(&self) -> (SessionList, SessionList) {
        let key = self.sessions_key();
        let mut cache = self.sessions_cache.lock();
        if let Some((cached, all, current)) = cache.as_ref()
            && *cached == key
        {
            return (all.clone(), current.clone());
        }
        let all: SessionList = self
            .connections
            .sessions()
            .iter()
            .filter(|&s| !self.closing_sessions.contains(&s.id()))
            .cloned()
            .collect();
        let current: SessionList = all
            .iter()
            .filter(|s| self.owner_of(s.descriptor().id) == self.work_session)
            .cloned()
            .collect();
        *cache = Some((key, all.clone(), current.clone()));
        (all, current)
    }

    /// The work session a saved connection was opened in (the one in front when unknown).
    pub fn owner_of(&self, descriptor_id: uuid::Uuid) -> uuid::Uuid {
        self.connection_owners
            .get(&descriptor_id)
            .copied()
            .unwrap_or(self.work_session)
    }

    /// Opens a connection in the background for the work session in front, which owns it from
    /// now on, wherever the user goes before it lands. Every connection the user opens (the
    /// shell's Connect, the connection editor's) goes through here, so none is left without an
    /// owner and shown in whichever session is in front.
    pub fn open_connection(
        &mut self,
        descriptor: gogosql_abstractions::ConnectionDescriptor,
    ) -> Pending<Arc<Session>> {
        self.claim_connection(descriptor.id);
        let manager = self.connections.clone();
        let task = BackgroundTaskDescriptor::new("Connection_Opening")
            .category(gogosql_abstractions::BackgroundTaskCategory::Connection)
            .args(&[&crate::workspace::connection_name(&descriptor)]);
        self.spawn(task, move |_, cancel| manager.connect(&descriptor, cancel))
    }

    /// Work session `owner` owns connection `descriptor_id` from now on, open or not: a
    /// connection moved to another session goes on running there.
    pub fn give_connection(&mut self, descriptor_id: uuid::Uuid, owner: uuid::Uuid) {
        if self.connection_owners.insert(descriptor_id, owner) != Some(owner) {
            self.work_session_rev += 1;
            self.sessions_version += 1;
        }
    }

    /// The work session in front owns connection `descriptor_id` from now on.
    fn claim_connection(&mut self, descriptor_id: uuid::Uuid) {
        let owner = self.work_session;
        if self.connection_owners.insert(descriptor_id, owner) != Some(owner) {
            self.work_session_rev += 1;
        }
    }

    /// Puts another work session in front: the views list its open connections from now on.
    pub fn set_work_session(&mut self, id: uuid::Uuid) {
        if self.work_session != id {
            self.work_session = id;
            self.work_session_rev += 1;
            self.sessions_version += 1;
        }
    }

    /// The open connections of the work sessions not in front, grouped by session, in the
    /// order they were opened.
    pub fn parked_connections(&self) -> Vec<(uuid::Uuid, Vec<Arc<Session>>)> {
        let mut parked: Vec<(uuid::Uuid, Vec<Arc<Session>>)> = Vec::new();
        for s in self.all_sessions().iter() {
            let owner = self.owner_of(s.descriptor().id);
            if owner == self.work_session {
                continue;
            }
            match parked.iter_mut().find(|(o, _)| *o == owner) {
                Some((_, list)) => list.push(s.clone()),
                None => parked.push((owner, vec![s.clone()])),
            }
        }
        parked
    }

    /// Changes whenever [`Self::sessions`] may list something else: a view that derives its own
    /// list from the sessions rebuilds it only when this changes.
    pub fn sessions_key(&self) -> SessionsKey {
        (
            self.connections.revision(),
            self.listed_revision,
            self.work_session_rev,
        )
    }

    /// Hides a session from every view while it closes in the background.
    pub fn mark_closing(&mut self, id: uuid::Uuid) {
        if self.closing_sessions.insert(id) {
            self.listed_revision += 1;
        }
    }

    /// A background close finished (the manager has dropped the session).
    pub fn closed(&mut self, id: uuid::Uuid) {
        if self.closing_sessions.remove(&id) {
            self.listed_revision += 1;
        }
    }

    pub fn find_session(&self, id: uuid::Uuid) -> Option<Arc<Session>> {
        if self.closing_sessions.contains(&id) {
            return None;
        }
        self.connections.find(id)
    }

    /// Whether a saved connection is open or being opened by the shell (its password asked
    /// for included).
    pub fn is_open_or_opening(&self, descriptor_id: uuid::Uuid) -> bool {
        self.connects_in_flight.contains(&descriptor_id)
            || self.connects_prompting.contains(&descriptor_id)
            || self
                .sessions()
                .iter()
                .any(|s| s.descriptor().id == descriptor_id)
    }

    /// [`Self::is_open_or_opening`], or a `Connect` for it is still queued: a view waiting for
    /// a connection it asked for stops waiting only when this turns false (the connect failed
    /// or the password prompt was cancelled).
    pub fn is_connecting(&self, descriptor_id: uuid::Uuid) -> bool {
        self.is_open_or_opening(descriptor_id)
            || self
                .commands
                .iter()
                .any(|c| matches!(c, AppCommand::Connect(d) if d.id == descriptor_id))
    }

    /// Reports a failure: logged and surfaced.
    pub fn report(&self, error: &GgsError, fallback_key: &str) -> ErrorDetail {
        self.reporter
            .report(error, fallback_key, CorrelationId::new())
    }

    /// Posts a notification (toast plus notification centre).
    pub fn notify(&self, notification: Notification) {
        self.notifications.notify(notification);
    }

    /// A short-lived notification with a title key and an optional message.
    pub fn notify_simple(
        &self,
        severity: NotificationSeverity,
        title_key: &str,
        message_key: Option<&str>,
        args: &[String],
    ) {
        self.notify(simple_notification(severity, title_key, message_key, args));
    }

    /// Surfaces the server's connection warnings ([`gogosql_abstractions::ServerInfo::notices`],
    /// a login sent without TLS for one): a lasting warning toast and a line in the Messages tool
    /// each, so a weaker connection never goes unseen.
    pub fn report_connection_notices(
        &mut self,
        connection: &str,
        info: &gogosql_abstractions::ServerInfo,
    ) {
        for key in &info.notices {
            self.notify(
                Notification::new(
                    "Connection_SecurityNoticeTitle",
                    NotificationSeverity::Warning,
                )
                .message(*key, &[&connection]),
            );
            self.add_message(connection, crate::i18n::tf(key, &[&connection]), true);
        }
    }

    /// Appends a line to the Messages tool.
    pub fn add_message(
        &mut self,
        source: impl Into<String>,
        text: impl Into<String>,
        is_error: bool,
    ) {
        self.messages.push_back(MessageEntry {
            timestamp: chrono::Local::now(),
            source: source.into(),
            text: text.into(),
            is_error,
            seq: self.messages_next,
        });
        self.messages_next += 1;
        while self.messages.len() > MESSAGES_CAP {
            self.messages.pop_front();
        }
        self.messages_rev += 1;
    }

    /// Empties the Messages tool.
    pub fn clear_messages(&mut self) {
        self.messages.clear();
        self.messages_rev += 1;
        self.messages_cleared += 1;
    }

    /// Once per frame: open sessions follow a change to their saved connection (its name, its
    /// environment, its safety rules), and the lists made from the sessions are made again.
    pub fn relabel_sessions(&mut self) {
        if self.relabelled_rev == self.saved_connections_rev {
            return;
        }
        self.relabelled_rev = self.saved_connections_rev;
        let mut changed = false;
        for session in self.all_sessions().iter() {
            let id = session.descriptor().id;
            if let Some(saved) = self.saved_connections.iter().find(|d| d.id == id) {
                changed |= session.relabel(saved);
            }
        }
        if changed {
            self.listed_revision += 1;
        }
    }

    /// Replaces the saved connections (a reload from disk).
    pub fn set_saved_connections(&mut self, list: Vec<ConnectionDescriptor>) {
        self.saved_connections = Arc::new(list);
        self.saved_connections_rev += 1;
    }

    /// The saved connections, to change in place (copied first when a view still holds them).
    pub fn saved_connections_mut(&mut self) -> &mut Vec<ConnectionDescriptor> {
        self.saved_connections_rev += 1;
        Arc::make_mut(&mut self.saved_connections)
    }

    /// Saves the settings, reporting a failure.
    pub fn save_settings(&self) {
        self.stores.save_settings(&self.settings);
    }

    /// The one place the explorer layout changes: stored and saved only when it differs.
    pub fn set_explorer_layout(&mut self, layout: gogosql_abstractions::ExplorerLayout) {
        if self.settings.ext.explorer_layout != layout {
            self.settings.ext.explorer_layout = layout;
            self.save_settings();
        }
    }
}

/// A short-lived notification with a title key and an optional message: what
/// [`AppState::notify_simple`] posts, for work that posts from another thread.
pub fn simple_notification(
    severity: NotificationSeverity,
    title_key: &str,
    message_key: Option<&str>,
    args: &[String],
) -> Notification {
    let mut n = Notification::new(title_key, severity).dismiss_after(Duration::from_secs(6));
    if let Some(key) = message_key {
        n.message_key = Some(key.to_string());
        n.message_arguments = args.to_vec();
    }
    n
}
