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

#[cfg(test)]
mod tests {
    use gogosql_data::admin::Engine;

    /// The administration strategies match identifiers by engine, the editors by dialect: the
    /// two must be one rule.
    #[test]
    fn each_engine_matches_identifiers_as_its_dialect_does() {
        for provider in super::all() {
            assert_eq!(
                Engine::of(&provider.id()).identifier_rules(),
                provider.dialect().identifier_rules(),
                "{}",
                provider.id().as_str()
            );
        }
    }
}
