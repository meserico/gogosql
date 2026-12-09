//! Reading a pasted ODBC connection string into the form: the user and password go to their
//! fields (and so to the secret store), a string naming only a DSN to the DSN field, and any
//! other string, as written, to the connection string field. **Strategy** (GoF): the engine's
//! reader behind `DatabaseProvider::import_connection_string`.

use crate::{
    CONNECTION_STRING_PARAMETER, DATA_SOURCE_NAME_PARAMETER, PASSWORD_PARAMETER, USERNAME_PARAMETER,
};
use gogosql_abstractions::connection_import::{ConnectionUri, RecognisedKey};
use gogosql_abstractions::{GgsResult, ImportedConnection, parse_connection_string};
use gogosql_data::connection_import::finish;
use gogosql_data::errors;

/// Reads `text` with the ODBC rules (a value in braces may hold `;`).
pub fn import(text: &str) -> GgsResult<ImportedConnection> {
    let mut out = ImportedConnection::default();
    if ConnectionUri::parse(text).is_some() {
        return finish(out);
    }
    let text = text.trim();
    let pairs = parse_connection_string(text).map_err(errors::import_malformed)?;
    let is = |key: &str, names: &[&str]| names.iter().any(|n| n.eq_ignore_ascii_case(key.trim()));
    out.unambiguous = pairs
        .iter()
        .any(|p| is(p.key, &["Driver", "DSN", "FileDSN"]));
    if !out.unambiguous {
        // A string with neither a driver nor a DSN is no ODBC target.
        return finish(out);
    }
    // Only a target and a sign-in: the DSN field says it plainly.
    let dsn_only = pairs.iter().all(|p| is(p.key, &["DSN", "UID", "PWD"]));
    let mut kept = String::new();
    let mut copied = 0;
    for pair in &pairs {
        if is(pair.key, &["UID"]) {
            out.set(
                pair.key,
                USERNAME_PARAMETER,
                "Connection_Username",
                pair.value.as_ref(),
            );
        } else if is(pair.key, &["PWD"]) {
            out.set(
                pair.key,
                PASSWORD_PARAMETER,
                "Connection_Password",
                pair.value.as_ref(),
            );
        } else if dsn_only {
            out.set(
                pair.key,
                DATA_SOURCE_NAME_PARAMETER,
                "Connection_Dsn",
                pair.value.as_ref(),
            );
            continue;
        } else {
            out.recognised.push(RecognisedKey {
                key: pair.key.to_string(),
                field_key: "Connection_OdbcString",
                shown_value: pair.value.to_string(),
            });
            continue;
        }
        // The sign-in is taken out of the string, everything else stays as written.
        kept.push_str(&text[copied..pair.segment.start]);
        copied = (pair.segment.end + 1).min(text.len());
    }
    if !dsn_only {
        kept.push_str(&text[copied..]);
        let kept = kept.trim().trim_matches(';').trim().to_string();
        out.values
            .insert(CONNECTION_STRING_PARAMETER.to_string(), kept);
        out.values
            .insert(DATA_SOURCE_NAME_PARAMETER.to_string(), String::new());
    } else {
        out.values
            .insert(CONNECTION_STRING_PARAMETER.to_string(), String::new());
    }
    finish(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_string_passes_through_without_the_sign_in() {
        let imported = import(
            "Driver={ODBC Driver 18 for SQL Server};Server=tcp:db,1433;UID=sa;PWD={p;w}}};Encrypt=yes",
        )
        .unwrap();
        assert!(imported.unambiguous);
        assert_eq!(
            imported.values[CONNECTION_STRING_PARAMETER],
            "Driver={ODBC Driver 18 for SQL Server};Server=tcp:db,1433;Encrypt=yes"
        );
        assert_eq!(imported.values[USERNAME_PARAMETER], "sa");
        assert_eq!(imported.values[PASSWORD_PARAMETER], "p;w}");
        assert!(imported.ignored.is_empty());
    }

    #[test]
    fn a_dsn_alone_fills_the_dsn_field() {
        let imported = import("DSN=Sales;UID=me;PWD=pw").unwrap();
        assert_eq!(imported.values[DATA_SOURCE_NAME_PARAMETER], "Sales");
        assert_eq!(imported.values[CONNECTION_STRING_PARAMETER], "");
        assert_eq!(imported.values[PASSWORD_PARAMETER], "pw");
        assert!(import("Server=db;Database=x").is_err());
        assert!(import("postgres://h/db").is_err());
        assert!(import("Driver={x").is_err());
    }
}
