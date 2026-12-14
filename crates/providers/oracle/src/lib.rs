//! GoGoSql provider for Oracle Database.
//!
//! Abstract Factory: [`OracleProvider`] produces the engine's family of collaborators: the
//! [`OracleDialect`] (Template Method over the standard dialect), the `oracle`-crate driver
//! [`driver::OracleConnection`] (Adapter), the catalogue reader (Strategy), the
//! `DBMS_METADATA` scripter and the EXPLAIN PLAN reader.
//!
//! The Oracle Client libraries (Instant Client) are loaded when the first connection is made;
//! without them the application still builds and runs, and connecting reports GGS-ORA-0002 with
//! the remedy.

pub mod catalog;
pub mod ddl;
pub mod dialect;
pub mod driver;
pub mod import;
pub mod plan;
pub mod provider;
pub mod scripter;
pub mod source;
mod util;

pub use dialect::OracleDialect;
pub use provider::OracleProvider;

use gogosql_data::DatabaseProvider;
use std::sync::Arc;

/// The engine's provider, registered at start-up.
pub fn provider() -> Arc<dyn DatabaseProvider> {
    Arc::new(OracleProvider)
}
