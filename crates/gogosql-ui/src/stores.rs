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
        }
    }
}

/// The application's stores.
pub struct Stores {
    persistence: Persistence,
    /// Work sessions (tabs, connections, layout).
    pub work: Arc<gogosql_persistence::WorkSessionStore>,
    pub bookmarks: Arc<gogosql_persistence::BookmarkStore>,
    pub local_history: Arc<gogosql_persistence::LocalHistoryStore>,
    /// History entries go to disk on one background thread, in order, off the UI thread.
    history_writer:
        std::sync::Mutex<Option<std::sync::mpsc::Sender<gogosql_persistence::QueryHistoryEntry>>>,
    /// How many entries the writer has written; views re-read the history when it moves.
    history_written: Arc<std::sync::atomic::AtomicU64>,
    /// The writer thread, joined at shutdown so no entry is lost.
    history_thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Stores {
    /// Opens the stores; the password parameters of each engine come from its connection form,
    /// so the files never hold a secret whatever engine is added later.
    pub fn open(paths: &AppPaths, registry: Arc<ProviderRegistry>) -> Self {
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
        let mut stores = Self::from_persistence(Persistence::open(paths, resolver));
        stores.work = Arc::new(gogosql_persistence::WorkSessionStore::new(paths));
        stores.bookmarks = Arc::new(gogosql_persistence::BookmarkStore::new(paths));
        stores.local_history = Arc::new(gogosql_persistence::LocalHistoryStore::new(paths));
        stores
    }

    fn from_persistence(persistence: Persistence) -> Self {
        let scratch = gogosql_core::AppPaths::with_user_data_dir(
            std::env::temp_dir().join("gogosql-scratch"),
        );
        Self {
            work: Arc::new(gogosql_persistence::WorkSessionStore::new(&scratch)),
            bookmarks: Arc::new(gogosql_persistence::BookmarkStore::new(&scratch)),
            local_history: Arc::new(gogosql_persistence::LocalHistoryStore::new(&scratch)),
            persistence,
            history_writer: std::sync::Mutex::new(None),
            history_written: Arc::default(),
            history_thread: std::sync::Mutex::new(None),
        }
    }

    /// The count of history entries written so far by the background writer.
    pub fn history_written(&self) -> u64 {
        self.history_written
            .load(std::sync::atomic::Ordering::Acquire)
    }

    fn history_sender(
        &self,
    ) -> Option<std::sync::mpsc::Sender<gogosql_persistence::QueryHistoryEntry>> {
        let mut writer = self.history_writer.lock().ok()?;
        if writer.is_none() {
            let (tx, rx) = std::sync::mpsc::channel::<gogosql_persistence::QueryHistoryEntry>();
            let store = self.persistence.queries.clone();
            let written = self.history_written.clone();
            let handle = std::thread::Builder::new()
                .name("gogosql-history".into())
                .spawn(move || {
                    for entry in rx {
                        if let Err(error) = store.add(entry) {
                            tracing::warn!(target: "gogosql_ui", "The query history could not be written: {error}");
                        }
                        written.fetch_add(1, std::sync::atomic::Ordering::Release);
                    }
                })
                .ok()?;
            if let Ok(mut thread) = self.history_thread.lock() {
                *thread = Some(handle);
            }
            *writer = Some(tx);
        }
        writer.clone()
    }

    /// Called once at shutdown: lets the writer finish the queued entries, then writes any
    /// deferred history to disk.
    pub fn shutdown(&self) {
        if let Ok(mut writer) = self.history_writer.lock() {
            writer.take();
        }
        if let Some(handle) = self.history_thread.lock().ok().and_then(|mut t| t.take()) {
            let _ = handle.join();
        }
        if let Err(error) = self.persistence.queries.flush() {
            tracing::warn!(target: "gogosql_ui", "The query history could not be written: {error}");
        }
    }

    /// The settings in force, without a reporter (headless modes).
    pub fn current_settings(&self) -> UserSettings {
        self.persistence.settings.current()
    }

    pub fn load_settings(&self, _reporter: &ErrorReporter) -> UserSettings {
        self.persistence.settings.current()
    }

    pub fn save_settings(&self, settings: &UserSettings, reporter: &ErrorReporter) {
        if let Err(error) = self.persistence.settings.save(settings.clone()) {
            reporter.report(&error, "Settings_SaveFailed", CorrelationId::new());
        }
    }

    pub fn load_connections(&self) -> GgsResult<Vec<ConnectionDescriptor>> {
        self.persistence.connections.load()
    }

    /// Saves (or replaces) a connection; the store keeps the password in the secret store only
    /// when the preference allows it.
    pub fn save_connection(&self, descriptor: &ConnectionDescriptor) -> GgsResult<()> {
        self.persistence
            .connections
            .save(descriptor)
            .map_err(|e| match e {
                PersistenceError::Other(error) => error,
                secret => GgsError::detailed(secret.to_detail(&descriptor.display_name)),
            })
    }

    pub fn delete_connection(&self, id: uuid::Uuid) -> GgsResult<()> {
        self.persistence.connections.delete(id)
    }

    pub fn load_window_placement(&self) -> Option<WindowPlacement> {
        self.persistence.window.load()
    }

    pub fn save_window_placement(&self, placement: WindowPlacement) {
        self.persistence.window.save(&placement);
    }

    pub fn add_history(&self, item: HistoryItem) {
        // A statement carrying a password is left out entirely when the preference says so.
        if self.persistence.settings.current().ext.history_skip_secrets
            && gogosql_persistence::carries_secret(&item.sql)
        {
            return;
        }
        let entry = item.to_entry();
        let entry = match self.history_sender() {
            Some(sender) => match sender.send(entry) {
                Ok(()) => return,
                Err(std::sync::mpsc::SendError(entry)) => entry,
            },
            None => entry,
        };
        // No writer thread: written here rather than lost.
        if let Err(error) = self.persistence.queries.add(entry) {
            // History is a convenience: losing one entry is worth a log line, not an interruption.
            tracing::warn!(target: "gogosql_ui", "The query history could not be written: {error}");
        }
    }

    /// The newest entries whose text, connection or error contains `filter`, at most `limit`.
    pub fn search_history(&self, filter: &str, limit: usize) -> Vec<HistoryItem> {
        match self.persistence.queries.search(filter) {
            Ok(entries) => entries
                .into_iter()
                .take(limit)
                .map(HistoryItem::from_entry)
                .collect(),
            Err(error) => {
                tracing::warn!(target: "gogosql_ui", "The query history could not be read: {error}");
                Vec::new()
            }
        }
    }

    pub fn delete_history(&self, id: uuid::Uuid) -> GgsResult<()> {
        self.persistence.queries.delete(id)
    }

    pub fn clear_history(&self) -> GgsResult<()> {
        self.persistence.queries.clear()
    }

    /// The export history store (re-run from the Export history dialog).
    pub fn exports(&self) -> Arc<gogosql_persistence::ExportHistoryStore> {
        self.persistence.exports.clone()
    }

    /// The import history store.
    pub fn imports(&self) -> Arc<gogosql_persistence::ImportHistoryStore> {
        self.persistence.imports.clone()
    }

    /// A secret of the application itself (the assistant's API key) from the system keychain.
    pub fn app_secret(&self, name: &str) -> Option<String> {
        self.persistence
            .secrets
            .get(&format!("app:{name}"))
            .ok()
            .flatten()
    }

    pub fn set_app_secret(&self, name: &str, value: &str) -> GgsResult<()> {
        let key = format!("app:{name}");
        if value.is_empty() {
            self.persistence.secrets.delete(&key)
        } else {
            self.persistence.secrets.set(&key, value)
        }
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
