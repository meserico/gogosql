//! Every engine GoGoSql ships with, registered explicitly (no reflection, no plug-in scan).

use gogosql_data::{DatabaseProvider, ProviderRegistry};
use std::sync::Arc;

/// The providers in the order the connection dialog lists them.
pub fn all() -> Vec<Arc<dyn DatabaseProvider>> {
    vec![
        gogosql_provider_sqlite::provider(),
        gogosql_provider_postgresql::provider(),
        gogosql_provider_sqlserver::provider(),
        gogosql_provider_mysql::provider(),
        gogosql_provider_oracle::provider(),
        gogosql_provider_duckdb::provider(),
        gogosql_provider_odbc::provider(),
    ]
}

pub fn registry() -> Arc<ProviderRegistry> {
    Arc::new(ProviderRegistry::new(all()))
}
