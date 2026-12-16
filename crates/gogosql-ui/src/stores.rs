//! **Adapter** over `gogosql_persistence`: the handful of store operations the UI needs, in one
//! place, so the views never depend on how or where things are kept.

use gogosql_abstractions::{
    ConnectionDescriptor, ConnectionParameterKind, CorrelationId, GgsError, GgsResult, ProviderId,
    UserSettings, WindowPlacement,
};
use gogosql_core::{AppPaths, ErrorReporter};
use gogosql_data::ProviderRegistry;
use gogosql_persistence::{
    Persistence, PersistenceError, QueryHistoryEntry, SecretParameterResolver,
};
use std::sync::Arc;

/// The profile folders of this process: `GOGOSQL_DATA_DIR` when set (a throwaway profile for
/// scripted runs, tests and screenshots), else the platform's. The window and the stdio MCP
/// server both start from here.
pub fn app_paths() -> AppPaths {
    match profile_override() {
        Some(dir) => AppPaths::with_user_data_dir(dir),
        None => AppPaths::new(),
    }
}

/// Where the interface keeps panel sizes and open sections: inside a `GOGOSQL_DATA_DIR` profile,
/// so a throwaway run neither reads nor changes the user's; else the toolkit's own place.
pub fn interface_memory_path() -> Option<std::path::PathBuf> {
    profile_override().map(|dir| std::path::PathBuf::from(dir).join("app.ron"))
}

fn profile_override() -> Option<std::ffi::OsString> {
    std::env::var_os("GOGOSQL_DATA_DIR").filter(|d| !d.is_empty())
}

/// One executed statement as the query history panel shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryItem {
    pub id: uuid::Uuid,
    pub sql: String,
    pub connection_id: Option<uuid::Uuid>,
    pub connection_name: String,
    pub executed_at: chrono::DateTime<chrono::Local>,
    pub duration: std::time::Duration,
    pub rows: Option<i64>,
    pub succeeded: bool,
    pub error: Option<String>,
    /// The database it ran in, when the explorer added it beside the connection's own.
    pub database: Option<String>,
}

impl HistoryItem {
    fn to_entry(&self) -> QueryHistoryEntry {
        QueryHistoryEntry {
            id: self.id,
            executed_at: self.executed_at.with_timezone(&chrono::Utc),
            connection_id: self.connection_id.unwrap_or_else(uuid::Uuid::nil),
            connection_name: self.connection_name.clone(),
            sql: self.sql.clone(),
            duration_ms: self.duration.as_millis().min(u128::from(u64::MAX)) as u64,
            row_count: self.rows.map(|r| r.max(0) as u64),
            succeeded: self.succeeded,
            error: self.error.clone(),
            database: self.database.clone(),
        }
    }

    fn from_entry(e: QueryHistoryEntry) -> Self {
        Self {
            id: e.id,
            sql: e.sql,
            connection_id: (!e.connection_id.is_nil()).then_some(e.connection_id),
            connection_name: e.connection_name,
            executed_at: e.executed_at.with_timezone(&chrono::Local),
            duration: std::time::Duration::from_millis(e.duration_ms),
            rows: e.row_count.map(|r| r.min(i64::MAX as u64) as i64),
            succeeded: e.succeeded,
            error: e.error,
            database: e.database,
        }
    }
}

/// A shareable handle on the query history that searches it off the UI thread.
#[derive(Clone)]
pub struct HistorySearch(Arc<gogosql_persistence::QueryHistoryStore>);

impl HistorySearch {
    /// The newest entries whose text, connection or error contains `filter`, at most `limit`.
    pub fn run(&self, filter: &str, limit: usize) -> GgsResult<Vec<HistoryItem>> {
        Ok(self
            .0
            .search(filter, limit)?
            .into_iter()
            .map(HistoryItem::from_entry)
            .collect())
    }
}

/// The application secrets of the keychain, shareable with a background task.
#[derive(Clone)]
pub struct AppSecrets(Arc<dyn gogosql_persistence::SecretStore>);

impl AppSecrets {
    pub fn new(store: Arc<dyn gogosql_persistence::SecretStore>) -> Self {
        Self(store)
    }
    pub fn read(&self, name: &str) -> GgsResult<Option<String>> {
        self.0.get(&format!("app:{name}"))
    }
    /// Stores `value`; an empty value removes the secret.
    pub fn write(&self, name: &str, value: &str) -> GgsResult<()> {
        let key = format!("app:{name}");
        if value.is_empty() {
            self.0.delete(&key)
        } else {
            self.0.set(&key, value)
        }
    }
}

/// The application's stores.
pub struct Stores {
    persistence: Persistence,
    /// The saved connections of the work session in front: each session has its own file
    /// (see `WorkSessions::connections_file`), swapped by [`Self::use_connections_file`].
    connections: std::sync::Mutex<Arc<gogosql_persistence::ConnectionStore>>,
    paths: AppPaths,
    /// Work sessions (tabs, connections, layout).
    pub work: Arc<gogosql_persistence::WorkSessionStore>,
    pub bookmarks: Arc<gogosql_persistence::BookmarkStore>,
    pub local_history: Arc<gogosql_persistence::LocalHistoryStore>,
    /// History entries, history clears, local-history revisions and work sessions go to disk
    /// on one background thread, in the order they were sent, off the UI thread.
    writer: std::sync::Mutex<Option<std::sync::mpsc::Sender<StoreWrite>>>,
    /// How many history changes the writer has made; views re-read the history when it moves.
    history_written: Arc<std::sync::atomic::AtomicU64>,
    /// The writer thread, joined at shutdown so no write is lost.
    writer_thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    /// The window placement as last written (or read at start).
    placement_written: std::sync::Mutex<Option<WindowPlacement>>,
    /// The engines, to know which parameter is a connection's password.
    registry: Arc<ProviderRegistry>,
    /// Where a background write that fails is told to the user (set by the interface).
    reporter: Arc<std::sync::OnceLock<Arc<ErrorReporter>>>,
    /// The files whose last background write failed, so a failure repeated by every autosave
    /// is told once, and again only after a write succeeded.
    failing: Arc<std::sync::Mutex<std::collections::HashSet<&'static str>>>,
}

/// The connection as it is kept: a password typed each time ("Ask every time") or read from a
/// command is used for the session it opens and never stored. Every save goes through here, so
/// the editor, Test and Connect can carry the typed password while the store never sees it.
pub fn kept_descriptor<'a>(
    registry: &ProviderRegistry,
    descriptor: &'a ConnectionDescriptor,
) -> std::borrow::Cow<'a, ConnectionDescriptor> {
    use gogosql_abstractions::connection_options::PasswordSource;
    if PasswordSource::of(descriptor) == PasswordSource::Saved {
        return std::borrow::Cow::Borrowed(descriptor);
    }
    let Some(name) = registry
        .find(&descriptor.provider_id)
        .and_then(|p| gogosql_data::connection_setup::password_parameter(p.as_ref()))
    else {
        return std::borrow::Cow::Borrowed(descriptor);
    };
    if !descriptor.parameters.contains_key(name) {
        return std::borrow::Cow::Borrowed(descriptor);
    }
    let mut kept = descriptor.clone();
    kept.parameters.remove(name);
    std::borrow::Cow::Owned(kept)
}

/// **Proxy** (GoF): the connection store as the interface may write to it, every save passing
/// through [`kept_descriptor`]. Cheap to clone and `Send`, so a background task can save.
#[derive(Clone)]
pub struct ConnectionSaver {
    store: Arc<gogosql_persistence::ConnectionStore>,
    registry: Arc<ProviderRegistry>,
}

impl ConnectionSaver {
    pub fn save(&self, descriptor: &ConnectionDescriptor) -> GgsResult<()> {
        let descriptor = &*kept_descriptor(&self.registry, descriptor);
        self.store.save(descriptor).map_err(|e| match e {
            PersistenceError::Other(error) => error,
            secret => GgsError::detailed(secret.to_detail(&descriptor.display_name)),
        })
    }

    /// Forgets a connection and the password kept for it.
    pub fn delete(&self, id: uuid::Uuid) -> GgsResult<()> {
        self.store.delete(id)
    }

    /// The saved connections as the file holds them now.
    pub fn load(&self) -> GgsResult<Vec<ConnectionDescriptor>> {
        self.store.load()
    }

    /// The connections file this saver writes (the session it was made for).
    pub fn file(&self) -> &std::path::Path {
        self.store.path()
    }
}

/// **Command** (GoF): one write for the background writer. Sent through a single channel, so a
/// clear can never be overtaken by entries queued before it.
enum StoreWrite {
    History(QueryHistoryEntry),
    ClearHistory,
    DeleteHistory(uuid::Uuid),
    LocalHistory {
        path: std::path::PathBuf,
        text: String,
    },
    WorkSessions(Box<gogosql_persistence::WorkSessions>),
    /// Any other small file the interface keeps (the deployment cart, the explorer's
    /// favourites, bookmarks, the window placement): the write itself, run in order with the rest.
    File {
        what: &'static str,
        write: Box<dyn FnOnce() -> GgsResult<()> + Send>,
    },
}

/// The stores the writer thread writes to.
struct WriterTargets {
    queries: Arc<gogosql_persistence::QueryHistoryStore>,
    local_history: Arc<gogosql_persistence::LocalHistoryStore>,
    work: Arc<gogosql_persistence::WorkSessionStore>,
    history_written: Arc<std::sync::atomic::AtomicU64>,
    reporter: Arc<std::sync::OnceLock<Arc<ErrorReporter>>>,
    failing: Arc<std::sync::Mutex<std::collections::HashSet<&'static str>>>,
}

impl WriterTargets {
    fn apply(&self, write: StoreWrite) {
        let (result, what, history) = match write {
            StoreWrite::History(entry) => (self.queries.add(entry), "query history", true),
            StoreWrite::ClearHistory => (self.queries.clear(), "query history", true),
            StoreWrite::DeleteHistory(id) => (self.queries.delete(id), "query history", true),
            StoreWrite::LocalHistory { path, text } => {
                (self.local_history.add(&path, &text), "local history", false)
            }
            StoreWrite::WorkSessions(sessions) => {
                (self.work.save(&sessions), "work sessions", false)
            }
            StoreWrite::File { what, write } => (write(), what, false),
        };
        self.settle(what, result);
        if history {
            self.history_written
                .fetch_add(1, std::sync::atomic::Ordering::Release);
        }
    }
}

impl WriterTargets {
    /// Logs a failed write and tells the user once per file (a refused save, `GGS-STORE-0002`,
    /// means nothing of that file is being kept); a success re-arms the notice.
    fn settle(&self, what: &'static str, result: GgsResult<()>) {
        let Ok(mut failing) = self.failing.lock() else {
            return;
        };
        match result {
            Ok(()) => {
                failing.remove(what);
            }
            Err(error) => {
                tracing::warn!(target: "gogosql_ui", "The {what} could not be written: {error}");
                if failing.insert(what)
                    && let Some(reporter) = self.reporter.get()
                {
                    reporter.report(&error, "Error_StoreWriteFailed", CorrelationId::new());
                }
            }
        }
    }
}

/// The store over `file`: the opened one for the top-level file, a sibling sharing its secret
/// store and settings for a session's own.
fn connection_store_at(
    persistence: &Persistence,
    file: std::path::PathBuf,
) -> Arc<gogosql_persistence::ConnectionStore> {
    if persistence.connections.path() == file {
        persistence.connections.clone()
    } else {
        Arc::new(persistence.connections.with_file(file))
    }
}

impl Stores {
    /// Opens the stores; the password parameters of each engine come from its connection form,
    /// so the files never hold a secret whatever engine is added later.
    pub fn open(paths: &AppPaths, registry: Arc<ProviderRegistry>) -> Self {
        let registry_for_save = registry.clone();
        let resolver: SecretParameterResolver = Arc::new(move |id: &ProviderId| {
            registry
                .find(id)
                .map(|p| {
                    p.connection_parameters()
                        .into_iter()
                        .filter(|c| c.kind == ConnectionParameterKind::Password)
                        .map(|c| c.name.to_string())
                        // The tunnel's and proxy's secrets are kept out of the file the same way.
                        .chain(
                            gogosql_abstractions::connection_options::SECRET_OPTION_NAMES
                                .iter()
                                .map(|n| n.to_string()),
                        )
                        .collect()
                })
                .unwrap_or_default()
        });
        Self::from_persistence(Persistence::open(paths, resolver), paths, registry_for_save)
    }

    fn from_persistence(
        persistence: Persistence,
        paths: &AppPaths,
        registry: Arc<ProviderRegistry>,
    ) -> Self {
        let work = Arc::new(gogosql_persistence::WorkSessionStore::new(paths));
        // Headless modes (the MCP server over stdio) read the connections of the session the
        // interface last had in front; the interface sets its own at startup.
        let file = work.load().active_connections_file(paths);
        let connections = std::sync::Mutex::new(connection_store_at(&persistence, file));
        Self {
            work,
            connections,
            paths: paths.clone(),
            bookmarks: Arc::new(gogosql_persistence::BookmarkStore::new(paths)),
            local_history: Arc::new(gogosql_persistence::LocalHistoryStore::new(paths)),
            persistence,
            writer: std::sync::Mutex::new(None),
            history_written: Arc::default(),
            writer_thread: std::sync::Mutex::new(None),
            placement_written: std::sync::Mutex::new(None),
            registry,
            reporter: Arc::default(),
            failing: Arc::default(),
        }
    }

    /// Where background write failures are reported from now on.
    pub fn set_reporter(&self, reporter: Arc<ErrorReporter>) {
        let _ = self.reporter.set(reporter);
    }

    /// The count of history entries written so far by the background writer.
    pub fn history_written(&self) -> u64 {
        self.history_written
            .load(std::sync::atomic::Ordering::Acquire)
    }

    fn targets(&self) -> WriterTargets {
        WriterTargets {
            queries: self.persistence.queries.clone(),
            local_history: self.local_history.clone(),
            work: self.work.clone(),
            history_written: self.history_written.clone(),
            reporter: self.reporter.clone(),
            failing: self.failing.clone(),
        }
    }

    /// Hands a write to the background writer (started on first use); written here when no
    /// writer thread can run, rather than lost.
    fn write(&self, write: StoreWrite) {
        let sender = self.writer.lock().ok().and_then(|mut writer| {
            if writer.is_none() {
                let (tx, rx) = std::sync::mpsc::channel::<StoreWrite>();
                let targets = self.targets();
                let handle = std::thread::Builder::new()
                    .name("gogosql-store-writer".into())
                    .spawn(move || {
                        for write in rx {
                            targets.apply(write);
                        }
                    })
                    .ok()?;
                if let Ok(mut thread) = self.writer_thread.lock() {
                    *thread = Some(handle);
                }
                *writer = Some(tx);
            }
            writer.clone()
        });
        let write = match sender {
            Some(sender) => match sender.send(write) {
                Ok(()) => return,
                Err(std::sync::mpsc::SendError(write)) => write,
            },
            None => write,
        };
        self.targets().apply(write);
    }

    /// Waits until every queued write is on disk (the writer starts again on the next write).
    pub fn flush_writes(&self) {
        if let Ok(mut writer) = self.writer.lock() {
            writer.take();
        }
        if let Some(handle) = self.writer_thread.lock().ok().and_then(|mut t| t.take()) {
            let _ = handle.join();
        }
    }

    /// Called once at shutdown: lets the writer finish the queued writes, then writes any
    /// deferred history to disk.
    pub fn shutdown(&self) {
        self.flush_writes();
        crate::workbench::prefs::flush();
        if let Err(error) = self.persistence.queries.flush() {
            tracing::warn!(target: "gogosql_ui", "The query history could not be written: {error}");
        }
    }

    /// Records a revision of a script in its local history, in the background.
    pub fn add_local_history(&self, path: std::path::PathBuf, text: String) {
        self.write(StoreWrite::LocalHistory { path, text });
    }

    /// Runs a small file write on the background writer, after every write queued before it
    /// (and before the quit completes). `what` names the file in the log when it fails.
    pub fn write_file(
        &self,
        what: &'static str,
        write: impl FnOnce() -> GgsResult<()> + Send + 'static,
    ) {
        self.write(StoreWrite::File {
            what,
            write: Box::new(write),
        });
    }

    /// Writes the work sessions in the background (after any write queued before).
    pub fn save_work_sessions(&self, sessions: gogosql_persistence::WorkSessions) {
        self.write(StoreWrite::WorkSessions(Box::new(sessions)));
    }

    /// The settings in force, without a reporter (headless modes).
    pub fn current_settings(&self) -> UserSettings {
        self.persistence.settings.current()
    }

    pub fn load_settings(&self, _reporter: &ErrorReporter) -> UserSettings {
        self.persistence.settings.current()
    }

    /// Writes the settings on the background writer (the write is flushed to disk, which must
    /// never hold up a frame), in order with every other store write; a failure is reported
    /// there.
    pub fn save_settings(&self, settings: &UserSettings) {
        let store = self.persistence.settings.clone();
        let settings = settings.clone();
        self.write_file("settings", move || store.save(settings));
    }

    pub fn load_connections(&self) -> GgsResult<Vec<ConnectionDescriptor>> {
        self.current_connections().load()
    }

    /// The paths the stores were opened over.
    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    /// The connections file of the session in front.
    pub fn connections_file(&self) -> std::path::PathBuf {
        self.current_connections().path().to_path_buf()
    }

    /// The store of the session in front.
    fn current_connections(&self) -> Arc<gogosql_persistence::ConnectionStore> {
        match self.connections.lock() {
            Ok(store) => store.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Makes `file` the saved connections of the session in front (a session switch). A save
    /// already handed to a background task keeps the file it was started for.
    pub fn use_connections_file(&self, file: std::path::PathBuf) {
        let store = connection_store_at(&self.persistence, file);
        match self.connections.lock() {
            Ok(mut current) => *current = store,
            Err(poisoned) => *poisoned.into_inner() = store,
        }
    }

    /// The connections store over `file` (another session's), for copying or deleting them.
    pub fn connection_store_at(
        &self,
        file: std::path::PathBuf,
    ) -> Arc<gogosql_persistence::ConnectionStore> {
        connection_store_at(&self.persistence, file)
    }

    /// A handle that saves and forgets connections from a background task: the store keeps the
    /// password in the secret store only when the preference allows it, and never one typed
    /// each time or read from a command ([`kept_descriptor`]). The interface never calls it on
    /// its own thread (see `app::saved_connections`).
    pub fn connection_saver(&self) -> ConnectionSaver {
        self.connection_saver_at(self.connections_file())
    }

    /// The same handle over the connections file `file` (the session a change was made in,
    /// which may no longer be in front when the change runs).
    pub fn connection_saver_at(&self, file: std::path::PathBuf) -> ConnectionSaver {
        ConnectionSaver {
            store: self.connection_store_at(file),
            registry: self.registry.clone(),
        }
    }

    pub fn load_window_placement(&self) -> Option<WindowPlacement> {
        let placement = self.persistence.window.load();
        if let Ok(mut last) = self.placement_written.lock() {
            *last = placement;
        }
        placement
    }

    /// Writes the window placement in the background, only when it differs from the one last
    /// written (the periodic autosave calls this while nothing moved).
    pub fn save_window_placement(&self, placement: WindowPlacement) {
        {
            let Ok(mut last) = self.placement_written.lock() else {
                return;
            };
            if *last == Some(placement) {
                return;
            }
            *last = Some(placement);
        }
        let store = self.persistence.window.clone();
        self.write_file("window placement", move || {
            store.save(&placement);
            Ok(())
        });
    }

    pub fn add_history(&self, item: HistoryItem) {
        // A statement carrying a password is left out entirely when the preference says so.
        let skip = self
            .persistence
            .settings
            .with_current(|s| s.ext.history_skip_secrets);
        if gogosql_persistence::keep_statement(&item.sql, skip).is_none() {
            return;
        }
        self.write(StoreWrite::History(item.to_entry()));
    }

    /// The work-session, bookmark and query-history stores for the MCP tools: these very
    /// instances, shared, so there is one owner per file in the process.
    pub fn library(&self) -> crate::workspace::mcp_tools::Library {
        crate::workspace::mcp_tools::Library {
            work: self.work.clone(),
            bookmarks: self.bookmarks.clone(),
            history: self.persistence.queries.clone(),
        }
    }

    /// The scheduled tasks' store: the one instance for the process, so a file that could not
    /// be read is never saved over by another.
    pub fn scheduled_tasks(&self) -> Arc<gogosql_persistence::scheduler::ScheduledTaskStore> {
        self.persistence.scheduled_tasks.clone()
    }

    /// The saved exports' store, shared like [`Self::scheduled_tasks`].
    pub fn saved_exports(&self) -> Arc<gogosql_persistence::scheduler::SavedExportStore> {
        self.persistence.saved_exports.clone()
    }

    /// A handle that searches the query history, for a background task.
    pub fn history_search(&self) -> HistorySearch {
        HistorySearch(self.persistence.queries.clone())
    }

    /// Deletes one history entry through the background writer, in order with the runs queued
    /// before it; views re-read the history when [`Self::history_written`] moves.
    pub fn delete_history(&self, id: uuid::Uuid) {
        self.write(StoreWrite::DeleteHistory(id));
    }

    /// Empties the query history through the background writer, after every entry queued
    /// before it, so a statement just run cannot reappear after the clear.
    pub fn clear_history(&self) {
        self.write(StoreWrite::ClearHistory);
    }

    /// The export history store (re-run from the Export history dialog).
    pub fn exports(&self) -> Arc<gogosql_persistence::ExportHistoryStore> {
        self.persistence.exports.clone()
    }

    /// The import history store.
    pub fn imports(&self) -> Arc<gogosql_persistence::ImportHistoryStore> {
        self.persistence.imports.clone()
    }

    /// A handle on the keychain's application secrets for a background task: a failed read is
    /// an error (`Err`), told apart from a secret that is not there (`Ok(None)`).
    pub fn app_secrets(&self) -> AppSecrets {
        AppSecrets(self.persistence.secrets.clone())
    }

    /// The names of a connection's secret parameters (engine password and tunnel secrets).
    pub fn secret_names(
        &self,
        descriptor: &ConnectionDescriptor,
        registry: &ProviderRegistry,
    ) -> Vec<String> {
        registry
            .find(&descriptor.provider_id)
            .map(|p| {
                p.connection_parameters()
                    .into_iter()
                    .filter(|c| c.kind == ConnectionParameterKind::Password)
                    .map(|c| c.name.to_string())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
            .into_iter()
            .chain(
                gogosql_abstractions::connection_options::SECRET_OPTION_NAMES
                    .iter()
                    .map(|n| n.to_string()),
            )
            .collect()
    }

    /// Where saved passwords are kept, as a localization key (shown under the preference).
    pub fn secret_location_key(&self) -> String {
        self.persistence.connections.secret_location_key()
    }
}

#[cfg(test)]
mod kept_descriptor_tests {
    use super::kept_descriptor;
    use gogosql_abstractions::connection_options::PASSWORD_SOURCE;
    use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
    use std::borrow::Cow;

    fn postgres(parameters: &[(&str, &str)]) -> ConnectionDescriptor {
        ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "pg".into(),
            provider_id: ProviderId::new("postgresql"),
            parameters: parameters
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            environment: Default::default(),
            is_read_only: false,
        }
    }

    fn password_name() -> &'static str {
        let registry = gogosql_providers::registry();
        let provider = registry.find(&ProviderId::new("postgresql")).unwrap();
        gogosql_data::connection_setup::password_parameter(provider.as_ref()).unwrap()
    }

    #[test]
    fn a_password_typed_each_time_is_never_kept() {
        let registry = gogosql_providers::registry();
        let password = password_name();
        for source in ["Ask", "Command"] {
            let d = postgres(&[(PASSWORD_SOURCE, source), (password, "typed")]);
            let kept = kept_descriptor(&registry, &d);
            assert!(matches!(kept, Cow::Owned(_)));
            assert!(!kept.parameters.contains_key(password), "{source}");
            assert_eq!(
                kept.parameters.get(PASSWORD_SOURCE).map(String::as_str),
                Some(source)
            );
        }
    }

    #[test]
    fn a_saved_password_is_kept_and_nothing_is_copied_without_one() {
        let registry = gogosql_providers::registry();
        let password = password_name();
        let saved = postgres(&[(password, "secret")]);
        let kept = kept_descriptor(&registry, &saved);
        assert!(matches!(kept, Cow::Borrowed(_)));
        assert_eq!(
            kept.parameters.get(password).map(String::as_str),
            Some("secret")
        );
        let ask = postgres(&[(PASSWORD_SOURCE, "Ask")]);
        assert!(matches!(kept_descriptor(&registry, &ask), Cow::Borrowed(_)));
    }
}
