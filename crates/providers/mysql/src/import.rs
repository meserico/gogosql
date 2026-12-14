//! Reading a pasted MySQL or MariaDB connection string into the form: the `keyword=value;` forms
//! of the two client libraries with their synonyms, and `mysql://` (`mariadb://`)
//! URIs. **Strategy** (GoF): the engine's reader behind
//! `DatabaseProvider::import_connection_string`.

use crate::{
    DATABASE_PARAMETER, HOST_PARAMETER, PASSWORD_PARAMETER, PORT_PARAMETER, SSL_MODE_PARAMETER,
    USERNAME_PARAMETER,
};
use gogosql_abstractions::connection_import::{ConnectionUri, IgnoreReason, keyword_bool};
use gogosql_abstractions::connection_options as o;
use gogosql_abstractions::{GgsResult, ImportedConnection};
use gogosql_data::connection_import::{finish, keyword_pairs};

const SCHEMES: [&str; 2] = ["mysql", "mariadb"];

/// Keywords of the client libraries no other engine's connection strings use. They
/// have no matching setting either.
const OWN_KEYWORDS: [&str; 24] = [
    "allow user variables",
    "allowuservariables",
    "allow zero datetime",
    "allowzerodatetime",
    "convert zero datetime",
    "convertzerodatetime",
    "treat tiny as boolean",
    "treattinyasboolean",
    "allow public key retrieval",
    "allowpublickeyretrieval",
    "guid format",
    "guidformat",
    "old guids",
    "oldguids",
    "use affected rows",
    "useaffectedrows",
    "server rsa public key file",
    "allow load local infile",
    "allowloadlocalinfile",
    "no backslash escapes",
    "ignore prepare",
    "ssl ca",
    "sslca",
    "character set",
];

/// Keywords with no matching setting.
const UNSUPPORTED_KEYWORDS: [&str; 31] = [
    "pooling",
    "min pool size",
    "minimum pool size",
    "max pool size",
    "maximum pool size",
    "connection lifetime",
    "connection reset",
    "connect timeout",
    "connection timeout",
    "default command timeout",
    "command timeout",
    "keep alive",
    "keepalive",
    "charset",
    "compress",
    "use compression",
    "persist security info",
    "application name",
    "interactive session",
    "connection protocol",
    "protocol",
    "pipe name",
    "tls version",
    "tls cipher suites",
    "auto enlist",
    "cancellation timeout",
    "dns check interval",
    "load balance",
    "server redirection mode",
    "use xa transactions",
    "connection idle timeout",
];

/// Reads `text`: a `mysql://` URI or a `keyword=value;` connection string.
pub fn import(text: &str) -> GgsResult<ImportedConnection> {
    let mut out = ImportedConnection::default();
    if let Some(uri) = ConnectionUri::parse(text) {
        if !SCHEMES.contains(&uri.scheme.as_str()) {
            return finish(out);
        }
        out.unambiguous = true;
        for (key, value, parameter, label) in [
            ("host", &uri.host, HOST_PARAMETER, "Connection_Host"),
            ("port", &uri.port, PORT_PARAMETER, "Connection_Port"),
            ("user", &uri.user, USERNAME_PARAMETER, "Connection_Username"),
            (
                "password",
                &uri.password,
                PASSWORD_PARAMETER,
                "Connection_Password",
            ),
            ("path", &uri.path, DATABASE_PARAMETER, "Connection_Database"),
        ] {
            if !value.is_empty() {
                out.set(key, parameter, label, value.clone());
            }
        }
        let rest: Vec<(String, String)> = out.apply_uri_shared(&uri).into_iter().cloned().collect();
        for (key, value) in &rest {
            let normalized = key.to_ascii_lowercase().replace(['-', '_'], " ");
            keyword(&mut out, key, &normalized, value);
        }
    } else {
        for pair in keyword_pairs(text)? {
            if OWN_KEYWORDS.contains(&pair.normalized.as_str()) {
                out.unambiguous = true;
            }
            keyword(&mut out, &pair.key, &pair.normalized, &pair.value);
        }
    }
    finish(out)
}

fn keyword(out: &mut ImportedConnection, key: &str, normalized: &str, value: &str) {
    match normalized {
        "server" | "host" | "data source" | "datasource" | "address" | "addr"
        | "network address" => {
            // A list of hosts is for load balancing: the first one is taken.
            let host = value.split(',').next().unwrap_or("").trim();
            if host.is_empty() {
                out.ignore(key, IgnoreReason::InvalidValue);
            } else {
                out.set(key, HOST_PARAMETER, "Connection_Host", host);
            }
        }
        "port" => match value.trim().parse::<u16>() {
            Ok(_) => out.set(key, PORT_PARAMETER, "Connection_Port", value.trim()),
            Err(_) => out.ignore(key, IgnoreReason::InvalidValue),
        },
        "database" | "initial catalog" => {
            out.set(key, DATABASE_PARAMETER, "Connection_Database", value)
        }
        "user id" | "userid" | "username" | "uid" | "user name" | "user" => {
            out.set(key, USERNAME_PARAMETER, "Connection_Username", value)
        }
        "password" | "pwd" => out.set(key, PASSWORD_PARAMETER, "Connection_Password", value),
        "ssl mode" | "sslmode" => {
            let mode = match value
                .trim()
                .to_ascii_lowercase()
                .replace(['-', '_'], "")
                .as_str()
            {
                "none" | "disabled" | "disable" => "None",
                "preferred" | "prefer" => "Preferred",
                "required" | "require" => "Required",
                "verifyca" => "VerifyCA",
                "verifyfull" | "verifyidentity" => "VerifyFull",
                _ => return out.ignore(key, IgnoreReason::InvalidValue),
            };
            out.set(key, SSL_MODE_PARAMETER, "Connection_SslMode", mode);
        }
        // The older client library's switch.
        "encrypt" | "usessl" | "use ssl" => match keyword_bool(value) {
            Some(on) => out.set(
                key,
                SSL_MODE_PARAMETER,
                "Connection_SslMode",
                if on { "Required" } else { "None" },
            ),
            None => out.ignore(key, IgnoreReason::InvalidValue),
        },
        "ssl ca" | "sslca" | "ca certificate file" | "cacertificatefile" => {
            out.set(key, o::SSL_CA_FILE, "ConnectionForm_CaFile", value)
        }
        "ssl cert" | "sslcert" => out.set(key, o::SSL_CERT_FILE, "ConnectionForm_CertFile", value),
        "ssl key" | "sslkey" => out.set(key, o::SSL_KEY_FILE, "ConnectionForm_KeyFile", value),
        "certificate password" => out.set(
            key,
            o::SSL_KEY_PASSWORD,
            "ConnectionForm_KeyPassphrase",
            value,
        ),
        other if UNSUPPORTED_KEYWORDS.contains(&other) || OWN_KEYWORDS.contains(&other) => {
            out.ignore(key, IgnoreReason::Unsupported)
        }
        _ => out.ignore(key, IgnoreReason::Unknown),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value<'a>(imported: &'a ImportedConnection, name: &str) -> &'a str {
        imported.values.get(name).map_or("", String::as_str)
    }

    #[test]
    fn keyword_strings_and_synonyms() {
        for text in [
            "Server=db;Port=3307;Database=shop;User ID=root;Password=pw;SslMode=Required",
            "Host=db;Port=3307;Initial Catalog=shop;Uid=root;Pwd=pw;SSL Mode=required",
            "data source = db1,db2 ; port = 3307 ; database = shop ; username = root ; password = pw ; encrypt = true",
        ] {
            let imported = import(text).unwrap();
            assert!(value(&imported, HOST_PARAMETER).starts_with("db"), "{text}");
            assert_eq!(value(&imported, PORT_PARAMETER), "3307", "{text}");
            assert_eq!(value(&imported, DATABASE_PARAMETER), "shop", "{text}");
            assert_eq!(value(&imported, USERNAME_PARAMETER), "root", "{text}");
            assert_eq!(value(&imported, PASSWORD_PARAMETER), "pw", "{text}");
            assert_eq!(value(&imported, SSL_MODE_PARAMETER), "Required", "{text}");
        }
        let own = import("Server=db;AllowUserVariables=true;Pooling=false;Odd=1").unwrap();
        assert!(own.unambiguous);
        let ignored: Vec<_> = own
            .ignored
            .iter()
            .map(|i| (i.key.as_str(), i.reason))
            .collect();
        assert_eq!(
            ignored,
            [
                ("AllowUserVariables", IgnoreReason::Unsupported),
                ("Pooling", IgnoreReason::Unsupported),
                ("Odd", IgnoreReason::Unknown)
            ]
        );
        assert_eq!(
            value(
                &import("Server=db;SslMode=None").unwrap(),
                SSL_MODE_PARAMETER
            ),
            "None"
        );
    }

    #[test]
    fn uris() {
        let uri = import("mariadb://root:p%3Bw@[::1]:3307/shop?ssl-mode=VERIFY_IDENTITY").unwrap();
        assert!(uri.unambiguous);
        assert_eq!(value(&uri, HOST_PARAMETER), "::1");
        assert_eq!(value(&uri, PASSWORD_PARAMETER), "p;w");
        assert_eq!(value(&uri, SSL_MODE_PARAMETER), "VerifyFull");
        assert_eq!(
            value(
                &import("mysql://root@h/db?sslmode=disable").unwrap(),
                SSL_MODE_PARAMETER
            ),
            "None"
        );
        assert!(import("postgres://u@h/db").is_err());
    }
}
