//! Reading a pasted DuckDB connection string into the form: the driver's `keyword=value;`
//! form, a `duckdb:///path` URI or a bare path. **Strategy** (GoF): the engine's reader behind
//! `DatabaseProvider::import_connection_string`.

use crate::DATA_SOURCE_PARAMETER;
use gogosql_abstractions::connection_import::IgnoreReason;
use gogosql_abstractions::{GgsResult, ImportedConnection};
use gogosql_data::connection_import::import_file_source;

const SCHEMES: [&str; 1] = ["duckdb"];
const EXTENSIONS: [&str; 2] = [".duckdb", ".ddb"];

/// Reads `text` into the file; `ACCESS_MODE=READ_ONLY` opens it read-only.
pub fn import(text: &str) -> GgsResult<ImportedConnection> {
    import_file_source(
        text,
        &SCHEMES,
        &EXTENSIONS,
        DATA_SOURCE_PARAMETER,
        |out, pair| match pair.normalized.as_str() {
            "access_mode" | "access mode" => {
                match pair.value.trim().to_ascii_lowercase().as_str() {
                    "read_only" => out.set_read_only(&pair.key, true),
                    "read_write" | "automatic" => out.set_read_only(&pair.key, false),
                    _ => out.ignore(&pair.key, IgnoreReason::InvalidValue),
                }
            }
            // DuckDB settings (threads, memory_limit…) apply to the session, not to the form.
            _ => out.ignore(&pair.key, IgnoreReason::Unsupported),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_access_mode_and_uris() {
        let imported =
            import("Data Source=/data/lake.duckdb;ACCESS_MODE=READ_ONLY;threads=4").unwrap();
        assert!(imported.unambiguous);
        assert_eq!(imported.values[DATA_SOURCE_PARAMETER], "/data/lake.duckdb");
        assert_eq!(imported.read_only, Some(true));
        assert_eq!(imported.ignored[0].reason, IgnoreReason::Unsupported);
        assert_eq!(
            import("duckdb:///tmp/a.db").unwrap().values[DATA_SOURCE_PARAMETER],
            "/tmp/a.db"
        );
        assert!(import("/tmp/a.ddb").unwrap().unambiguous);
        assert!(!import("DataSource=:memory:").unwrap().unambiguous);
        assert!(import("sqlite:///x.db").is_err());
    }
}
