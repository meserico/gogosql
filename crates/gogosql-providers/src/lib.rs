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

    /// A pasted connection string goes to the engine chosen, or to the one engine it names.
    #[test]
    fn imported_strings_find_their_engine() {
        use gogosql_abstractions::{GgsError, ProviderId};
        let registry = super::registry();
        let engine = |preferred: &str, text: &str| {
            registry
                .import_connection_string(Some(&ProviderId::new(preferred)), text)
                .map(|(id, _)| id.as_str().to_string())
        };
        let code = |result: Result<String, GgsError>| match result {
            Err(GgsError::Detailed(d)) => d.code.unwrap_or_default(),
            other => format!("{other:?}"),
        };
        for (preferred, text, expected) in [
            (
                "sqlite",
                r"Data Source=srv\SQLEXPRESS;Initial Catalog=app;Integrated Security=SSPI",
                "sqlserver",
            ),
            ("sqlite", "postgres://me@db/app", "postgresql"),
            (
                "sqlserver",
                "Driver={PostgreSQL Unicode};Server=db;UID=me",
                "odbc",
            ),
            ("sqlite", "/data/lake.duckdb", "duckdb"),
            ("postgresql", "Data Source=app.db", "sqlite"),
            ("oracle", "Data Source=//db:1521/XE;User Id=a", "oracle"),
            ("sqlite", "Data Source=//db:1521/XE;User Id=a", "oracle"),
            // A string several engines read stays with the chosen one.
            (
                "mysql",
                "Server=db;Database=x;User Id=u;Password=p",
                "mysql",
            ),
            (
                "postgresql",
                "Server=db;Database=x;User Id=u;Password=p",
                "postgresql",
            ),
        ] {
            assert_eq!(
                engine(preferred, text).ok().as_deref(),
                Some(expected),
                "{preferred}: {text}"
            );
        }
        // The chosen engine reads nothing and several others read it: the user must choose.
        assert_eq!(
            code(engine("sqlite", "Server=db;Database=x;User Id=u")),
            "GGS-CONN-0012"
        );
        assert_eq!(code(engine("sqlserver", "Server=db;Oops")), "GGS-CONN-0010");
        assert_eq!(code(engine("sqlserver", "  ")), "GGS-CONN-0011");
    }
}
