//! Everything GoGoSql remembers between runs, as readable JSON files in the user data folder,
//! with passwords kept in the platform's secret store.
//!
//! The file names and formats (PascalCase property names) are those earlier versions wrote, so
//! a user's connections, settings, window placement and
//! transfer histories load unchanged. Every write goes beside the file and is moved into place,
//! and a file that cannot be parsed is set aside (`<name>.unreadable-<utc stamp>`) rather than
//! overwritten.

mod connections;
mod errors;
mod history;
mod json;
mod query_history;
pub mod scheduler;
mod secrets;
mod settings;
mod window;
mod workspace;

use std::sync::Arc;

use gogosql_abstractions::{ErrorDetail, ErrorSeverity, GgsError};

pub use connections::{ConnectionStore, SecretParameterResolver, session_dir};
pub use history::{ExportHistoryStore, HistoryRecord, ImportHistoryStore, JsonHistoryStore};
pub use json::{JsonFile, write_atomic};
pub use query_history::{
    QueryHistoryEntry, QueryHistoryStore, carries_secret, keep_statement, mask_secrets,
};
#[cfg(all(unix, not(target_os = "macos")))]
pub use secrets::SecretToolStore;
#[cfg(windows)]
pub use secrets::WindowsDpapiSecretStore;
pub use secrets::{
    FallbackSecretStore, KeyringSecretStore, MemorySecretStore, SERVICE_NAME, SecretStore,
    UnavailableSecretStore, default_secret_store,
};
pub use settings::{SettingsStore, SettingsSubscription};
pub use window::WindowPlacementStore;
pub use workspace::{
    Bookmark, BookmarkKind, BookmarkStore, ConnectionImport, LocalHistoryStore, Revision,
    SessionFolders, WorkSessionRecord, WorkSessionStore, WorkSessions, decrypt_bytes,
    encrypt_bytes, export_connections, import_connections, salted_hash, verify_salted_hash,
};

/// A store failure the caller must tell apart from a plain I/O error.
#[derive(Debug, Clone, thiserror::Error)]
pub enum PersistenceError {
    /// The connection was saved, but the secret store refused its password. The UI tells the
    /// user with `Connection_PasswordNotStored`, naming the store by `store_location_key`.
    #[error("The connection was saved, but the secret store refused its password: {reason}")]
    SecretNotStored {
        store_location_key: String,
        reason: String,
    },
    #[error(transparent)]
    Other(#[from] GgsError),
}

impl From<std::io::Error> for PersistenceError {
    fn from(value: std::io::Error) -> Self {
        Self::Other(value.into())
    }
}

impl PersistenceError {
    /// The user-facing description, `Connection_PasswordNotStored` naming the connection, the
    /// store (a localization key, translated when shown) and the store's own reason.
    pub fn to_detail(&self, connection_name: &str) -> ErrorDetail {
        match self {
            Self::SecretNotStored {
                store_location_key,
                reason,
            } => ErrorDetail::new("Connection_PasswordNotStored")
                .severity(ErrorSeverity::Warning)
                .arg(connection_name)
                .arg_key(store_location_key)
                .arg(reason)
                .technical(reason.clone()),
            Self::Other(GgsError::Detailed(detail)) => (**detail).clone(),
            Self::Other(error) => ErrorDetail::new("Error_IoFailure").technical(error.to_string()),
        }
    }
}

impl From<PersistenceError> for GgsError {
    fn from(value: PersistenceError) -> Self {
        match value {
            PersistenceError::Other(error) => error,
            secret => GgsError::detailed(secret.to_detail("")),
        }
    }
}

/// Every store, opened once over the same folder (**Facade**).
#[derive(Clone)]
pub struct Persistence {
    pub settings: Arc<SettingsStore>,
    pub secrets: Arc<dyn SecretStore>,
    pub connections: Arc<ConnectionStore>,
    pub window: Arc<WindowPlacementStore>,
    pub exports: Arc<ExportHistoryStore>,
    pub imports: Arc<ImportHistoryStore>,
    pub queries: Arc<QueryHistoryStore>,
    /// Exports saved under a name, shared by every reader and writer (one owner per file).
    pub saved_exports: Arc<scheduler::SavedExportStore>,
    pub scheduled_tasks: Arc<scheduler::ScheduledTaskStore>,
}

impl Persistence {
    /// Opens the stores with the platform secret store. Loads the settings, so
    /// `settings.current()` is meaningful straight away.
    pub fn open(
        paths: &gogosql_core::AppPaths,
        secret_parameters: SecretParameterResolver,
    ) -> Self {
        Self::with_secret_store(paths, secret_parameters, default_secret_store(paths))
    }

    pub fn with_secret_store(
        paths: &gogosql_core::AppPaths,
        secret_parameters: SecretParameterResolver,
        secrets: Arc<dyn SecretStore>,
    ) -> Self {
        let settings = Arc::new(SettingsStore::new(paths));
        settings.load();
        Self {
            connections: Arc::new(ConnectionStore::new(
                paths,
                secret_parameters,
                secrets.clone(),
                settings.clone(),
            )),
            settings,
            secrets,
            window: Arc::new(WindowPlacementStore::new(paths)),
            exports: Arc::new(ExportHistoryStore::new(paths)),
            imports: Arc::new(ImportHistoryStore::new(paths)),
            queries: Arc::new(QueryHistoryStore::new(paths)),
            saved_exports: Arc::new(scheduler::SavedExportStore::new(paths)),
            scheduled_tasks: Arc::new(scheduler::ScheduledTaskStore::new(paths)),
        }
    }
}
