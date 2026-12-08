//! GoGoSql provider for SQLite.
//!
//! Abstract Factory: [`SqliteProvider`] produces the SQLite family — dialect, driver adapter,
//! catalogue reader, scripter and plan reader — and nothing above it sees a rusqlite type.

pub mod catalog;
pub mod ddl;
pub mod dialect;
pub mod driver;
pub mod errors;
pub mod plan;
pub mod scripter;

#[cfg(test)]
mod tests;

pub use catalog::SqliteCatalogReader;
pub use ddl::SqliteDdlGenerator;
pub use dialect::{PROVIDER_KEY, SqliteDialect};
pub use driver::{OpenMode, SqliteConnection};
pub use plan::SqlitePlanReader;
pub use scripter::SqliteObjectScripter;

use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ConnectionParameter, ConnectionParameterKind,
    GgsResult, ProviderCapabilities, ProviderId,
};
use gogosql_data::{CatalogReader, DatabaseProvider, DriverConnection, ObjectScripter, PlanReader};
use gogosql_sql::Dialect;
use std::sync::Arc;

/// The connection parameter holding the database file path.
pub const DATA_SOURCE_PARAMETER: &str = "DataSource";
/// The connection parameter holding the open mode.
pub const MODE_PARAMETER: &str = "Mode";
const DEFAULT_MODE: &str = "ReadWriteCreate";

/// The engine's provider, registered at start-up.
pub fn provider() -> Arc<dyn DatabaseProvider> {
    Arc::new(SqliteProvider)
}

/// The SQLite engine implementation.
#[derive(Default)]
pub struct SqliteProvider;

impl SqliteProvider {
    /// The data source and the mode a descriptor opens, the read-only tag winning over the mode.
    pub fn open_target(descriptor: &ConnectionDescriptor) -> (String, OpenMode) {
        let data_source = descriptor.parameter(DATA_SOURCE_PARAMETER, "");
        let mut mode = OpenMode::parse(&descriptor.parameter(MODE_PARAMETER, DEFAULT_MODE))
            .unwrap_or(OpenMode::ReadWriteCreate);
        if descriptor.is_read_only {
            // The read-only tag is a safety guard, so it wins over whatever mode was picked.
            mode = OpenMode::ReadOnly;
        }
        (data_source, mode)
    }
}

impl DatabaseProvider for SqliteProvider {
    fn exception_translators(&self) -> Vec<Arc<dyn gogosql_abstractions::ExceptionTranslator>> {
        vec![errors::translator()]
    }

    fn id(&self) -> ProviderId {
        ProviderId::new(PROVIDER_KEY)
    }

    fn display_name_key(&self) -> &'static str {
        "Provider_Sqlite"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::VIEWS
            | ProviderCapabilities::TRIGGERS
            | ProviderCapabilities::FOREIGN_KEYS
            | ProviderCapabilities::TRANSACTIONS
            | ProviderCapabilities::TRANSACTIONAL_DDL
            | ProviderCapabilities::MULTIPLE_RESULT_SETS
    }

    fn dialect(&self) -> Arc<dyn Dialect> {
        SqliteDialect::instance()
    }

    fn connection_parameters(&self) -> Vec<ConnectionParameter> {
        vec![
            ConnectionParameter::new(DATA_SOURCE_PARAMETER, "Connection_DatabaseFile")
                .kind(ConnectionParameterKind::FilePath)
                .required()
                .hint("Connection_DatabaseFile_Hint"),
            ConnectionParameter::new(MODE_PARAMETER, "Connection_Mode")
                .choices(
                    &["ReadWriteCreate", "ReadWrite", "ReadOnly", "Memory"],
                    &[
                        "Connection_SqliteMode_ReadWriteCreate",
                        "Connection_SqliteMode_ReadWrite",
                        "Connection_SqliteMode_ReadOnly",
                        "Connection_SqliteMode_Memory",
                    ],
                )
                .default(DEFAULT_MODE),
        ]
    }

    fn describe_connection(&self, descriptor: &ConnectionDescriptor) -> String {
        let (data_source, mode) = Self::open_target(descriptor);
        format!("Data Source={data_source};Mode={}", mode.as_str())
    }

    /// An in-memory database (the Memory mode, `:memory:`, no file at all, or a private
    /// in-memory URI) lives inside its connection: a second one would open another, empty
    /// database.
    fn database_is_per_connection(&self, descriptor: &ConnectionDescriptor) -> bool {
        let (data_source, mode) = Self::open_target(descriptor);
        matches!(mode, OpenMode::Memory) || is_private_memory_source(&data_source)
    }

    fn connect(
        &self,
        descriptor: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<Box<dyn DriverConnection>> {
        cancel.check()?;
        let (data_source, mode) = Self::open_target(descriptor);
        Ok(Box::new(SqliteConnection::open(&data_source, mode)?))
    }

    fn catalog(&self) -> Arc<dyn CatalogReader> {
        Arc::new(SqliteCatalogReader)
    }

    fn scripter(&self) -> Arc<dyn ObjectScripter> {
        Arc::new(SqliteObjectScripter)
    }

    fn plan_reader(&self) -> Option<Arc<dyn PlanReader>> {
        Some(Arc::new(SqlitePlanReader))
    }

    /// The file is already opened read-only; `query_only` also covers a database the open flags
    /// cannot protect, such as one attached later by a statement.
    fn apply_read_only(&self, connection: &mut dyn DriverConnection) -> GgsResult<()> {
        connection
            .execute("PRAGMA query_only = ON", &[])
            .map(|_| ())
    }
}

/// Whether a data source names an in-memory database private to its connection: empty,
/// `:memory:`, or a `file:` URI (connections open with URI names) whose path is `:memory:` or
/// whose `mode=memory` is not shared with `cache=shared`.
pub fn is_private_memory_source(source: &str) -> bool {
    let source = source.trim();
    if source.is_empty() || source == ":memory:" {
        return true;
    }
    let Some(uri) = source
        .get(..5)
        .filter(|head| head.eq_ignore_ascii_case("file:"))
        .map(|_| &source[5..])
    else {
        return false;
    };
    let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
    let query = query.split('#').next().unwrap_or_default();
    let parameter = |name: &str| {
        query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    };
    let memory =
        path == ":memory:" || parameter("mode").is_some_and(|m| m.eq_ignore_ascii_case("memory"));
    memory && !parameter("cache").is_some_and(|c| c.eq_ignore_ascii_case("shared"))
}
