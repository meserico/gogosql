//! GoGoSql provider for DuckDB.
//!
//! Abstract Factory: [`DuckDbProvider`] produces the DuckDB family — dialect, driver adapter,
//! catalogue reader, scripter and plan reader.

pub mod catalog;
pub mod ddl;
pub mod dialect;
pub mod driver;
pub mod import;
pub mod scripter;

#[cfg(test)]
mod tests;

pub use catalog::{DuckDbCatalogHooks, DuckDbCatalogReader};
pub use ddl::DuckDbDdlGenerator;
pub use dialect::{DuckDbDialect, PROVIDER_KEY};
pub use driver::{DuckDbConnection, IN_MEMORY_DATA_SOURCE};
pub use scripter::DuckDbObjectScripter;

use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ConnectionParameter, ConnectionParameterKind,
    GgsResult, ProviderCapabilities, ProviderId,
};
use gogosql_data::{
    CatalogReader, DatabaseProvider, DriverConnection, ObjectScripter, PlanReader, PlanStatement,
    StatementPlanReader,
};
use gogosql_sql::Dialect;
use std::sync::Arc;

/// The connection parameter holding the database file path.
pub const DATA_SOURCE_PARAMETER: &str = "DataSource";

/// The engine's provider, registered at start-up.
pub fn provider() -> Arc<dyn DatabaseProvider> {
    Arc::new(DuckDbProvider)
}

/// Reads a DuckDB plan, which comes back as a drawn tree in text; no tree is invented from it.
#[derive(Default)]
pub struct DuckDbPlanReader;

impl StatementPlanReader for DuckDbPlanReader {
    fn prepare_statements(&self, _dialect: &dyn Dialect, sql: &str) -> Vec<PlanStatement> {
        vec![PlanStatement::rows(format!("EXPLAIN {sql}"))]
    }

    /// EXPLAIN ANALYZE runs the statement and draws the same tree with real timings and
    /// cardinalities.
    fn prepare_statements_with(
        &self,
        dialect: &dyn Dialect,
        sql: &str,
        options: gogosql_abstractions::PlanOptions,
    ) -> Vec<PlanStatement> {
        if options.analyze {
            vec![PlanStatement::rows(format!("EXPLAIN ANALYZE {sql}"))]
        } else {
            self.prepare_statements(dialect, sql)
        }
    }

    fn supports_analyze(&self) -> bool {
        true
    }
}

/// The DuckDB engine implementation.
#[derive(Default)]
pub struct DuckDbProvider;

impl DuckDbProvider {
    /// The data source a descriptor opens; in memory unless a file is named.
    pub fn data_source(descriptor: &ConnectionDescriptor) -> String {
        descriptor.parameter(DATA_SOURCE_PARAMETER, IN_MEMORY_DATA_SOURCE)
    }

    /// Whether the file is opened read-only: an in-memory database has nothing to protect and
    /// cannot be opened that way.
    pub fn opens_read_only(descriptor: &ConnectionDescriptor) -> bool {
        descriptor.is_read_only
            && !Self::data_source(descriptor).eq_ignore_ascii_case(IN_MEMORY_DATA_SOURCE)
    }
}

impl DatabaseProvider for DuckDbProvider {
    fn id(&self) -> ProviderId {
        ProviderId::new(PROVIDER_KEY)
    }

    fn display_name_key(&self) -> &'static str {
        "Provider_DuckDb"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::SCHEMAS
            | ProviderCapabilities::VIEWS
            | ProviderCapabilities::SEQUENCES
            | ProviderCapabilities::FOREIGN_KEYS
            | ProviderCapabilities::TRANSACTIONS
            | ProviderCapabilities::TRANSACTIONAL_DDL
        // No FUNCTIONS: the catalogue lists no routines (see `DuckDbCatalogHooks::supports_routines`).
    }

    fn dialect(&self) -> Arc<dyn Dialect> {
        DuckDbDialect::instance()
    }

    fn import_connection_string(
        &self,
        text: &str,
    ) -> GgsResult<gogosql_abstractions::ImportedConnection> {
        import::import(text)
    }

    fn connection_parameters(&self) -> Vec<ConnectionParameter> {
        vec![
            ConnectionParameter::new(DATA_SOURCE_PARAMETER, "Connection_DatabaseFile")
                .kind(ConnectionParameterKind::FilePath)
                .default(IN_MEMORY_DATA_SOURCE)
                .hint("Connection_DuckDbFile_Hint"),
        ]
    }

    fn describe_connection(&self, descriptor: &ConnectionDescriptor) -> String {
        let mut text = format!("Data Source={}", Self::data_source(descriptor));
        if Self::opens_read_only(descriptor) {
            text.push_str(";access_mode=READ_ONLY");
        }
        text
    }

    /// Every connection opens its own database instance: an in-memory one is private to it, and
    /// a file is held by one instance at a time, so a second connection could not share it.
    fn database_is_per_connection(&self, _descriptor: &ConnectionDescriptor) -> bool {
        true
    }

    fn connect(
        &self,
        descriptor: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<Box<dyn DriverConnection>> {
        cancel.check()?;
        Ok(Box::new(DuckDbConnection::open(
            &Self::data_source(descriptor),
            Self::opens_read_only(descriptor),
        )?))
    }

    fn catalog(&self) -> Arc<dyn CatalogReader> {
        Arc::new(catalog::catalog_reader())
    }

    fn scripter(&self) -> Arc<dyn ObjectScripter> {
        Arc::new(DuckDbObjectScripter)
    }

    fn plan_reader(&self) -> Option<Arc<dyn PlanReader>> {
        Some(Arc::new(DuckDbPlanReader))
    }
}
