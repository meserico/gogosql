//! Reading a pasted SQLite connection string into the form: the `keyword=value;` forms
//! of the SQLite client libraries, a `sqlite:///path` URI or a bare path.
//! **Strategy** (GoF): the engine's reader behind `DatabaseProvider::import_connection_string`.

use crate::{DATA_SOURCE_PARAMETER, MODE_PARAMETER};
use gogosql_abstractions::connection_import::{IgnoreReason, keyword_bool};
use gogosql_abstractions::{GgsResult, ImportedConnection};
use gogosql_data::connection_import::import_file_source;

const SCHEMES: [&str; 2] = ["sqlite", "sqlite3"];
const EXTENSIONS: [&str; 6] = [".db", ".sqlite", ".sqlite3", ".db3", ".s3db", ".sl3"];

/// Keywords of the SQLite client libraries with no matching setting.
const UNSUPPORTED_KEYWORDS: [&str; 14] = [
    "cache",
    "password",
    "foreign keys",
    "recursive triggers",
    "default timeout",
    "command timeout",
    "pooling",
    "version",
    "journal mode",
    "synchronous",
    "page size",
    "cache size",
    "datetimeformat",
    "binaryguid",
];

/// Reads `text` into the file and the open mode.
pub fn import(text: &str) -> GgsResult<ImportedConnection> {
    import_file_source(
        text,
        &SCHEMES,
        &EXTENSIONS,
        DATA_SOURCE_PARAMETER,
        |out, pair| {
            let key = pair.key.as_str();
            match pair.normalized.as_str() {
                "mode" => match pair.value.trim().to_ascii_lowercase().as_str() {
                    "readwritecreate" => {
                        out.set(key, MODE_PARAMETER, "Connection_Mode", "ReadWriteCreate")
                    }
                    "readwrite" => out.set(key, MODE_PARAMETER, "Connection_Mode", "ReadWrite"),
                    "readonly" => out.set(key, MODE_PARAMETER, "Connection_Mode", "ReadOnly"),
                    "memory" => out.set(key, MODE_PARAMETER, "Connection_Mode", "Memory"),
                    _ => out.ignore(key, IgnoreReason::InvalidValue),
                },
                // The older client library's switches.
                "read only" => match keyword_bool(&pair.value) {
                    Some(true) => out.set(key, MODE_PARAMETER, "Connection_Mode", "ReadOnly"),
                    Some(false) => {}
                    None => out.ignore(key, IgnoreReason::InvalidValue),
                },
                "failifmissing" => match keyword_bool(&pair.value) {
                    Some(true) => out.set(key, MODE_PARAMETER, "Connection_Mode", "ReadWrite"),
                    Some(false) => {}
                    None => out.ignore(key, IgnoreReason::InvalidValue),
                },
                other if UNSUPPORTED_KEYWORDS.contains(&other) => {
                    out.ignore(key, IgnoreReason::Unsupported)
                }
                _ => out.ignore(key, IgnoreReason::Unknown),
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_modes_and_uris() {
        let imported = import("Data Source=/data/app.db;Mode=ReadOnly;Cache=Shared;Zip=1").unwrap();
        assert!(imported.unambiguous);
        assert_eq!(imported.values[DATA_SOURCE_PARAMETER], "/data/app.db");
        assert_eq!(imported.values[MODE_PARAMETER], "ReadOnly");
        let ignored: Vec<_> = imported
            .ignored
            .iter()
            .map(|i| (i.key.as_str(), i.reason))
            .collect();
        assert_eq!(
            ignored,
            [
                ("Cache", IgnoreReason::Unsupported),
                ("Zip", IgnoreReason::Unknown)
            ]
        );
        let quoted = import(r#"DataSource="C:\My Data\a;b.sqlite""#).unwrap();
        assert_eq!(
            quoted.values[DATA_SOURCE_PARAMETER],
            r"C:\My Data\a;b.sqlite"
        );
        let bare = import("/tmp/x.sqlite3").unwrap();
        assert!(bare.unambiguous);
        let uri = import("sqlite:///data/50%25.db").unwrap();
        assert_eq!(uri.values[DATA_SOURCE_PARAMETER], "/data/50%.db");
        assert!(!import(":memory:").unwrap().unambiguous);
        assert!(import("postgres://h/db").is_err());
        assert!(import("Server=x").is_err());
    }
}
