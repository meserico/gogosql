//! GoGoSql provider for Microsoft SQL Server and Azure SQL.
//!
//! Abstract Factory: [`SqlServerProvider`] produces the engine's family of collaborators: the
//! [`SqlServerDialect`] (Template Method over the standard dialect), the tiberius driver
//! [`driver::SqlServerConnection`] (Adapter), the catalogue reader (Strategy), the scripter and
//! the SHOWPLAN_XML plan reader.

pub mod catalog;
pub mod credentials;
pub mod ddl;
pub mod dialect;
pub mod driver;
pub mod import;
pub mod plan;
pub mod provider;
pub mod scripter;
pub mod tap;
mod util;
pub mod values;

pub use dialect::SqlServerDialect;
pub use provider::SqlServerProvider;

use gogosql_data::DatabaseProvider;
use std::sync::Arc;

/// The engine's provider, registered at start-up.
pub fn provider() -> Arc<dyn DatabaseProvider> {
    Arc::new(SqlServerProvider)
}
