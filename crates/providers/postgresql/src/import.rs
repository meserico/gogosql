//! Reading a pasted PostgreSQL connection string into the form: the driver's `keyword=value;`
//! form with its synonyms, and `postgresql://` (`postgres://`, `pg://`) URIs with the standard
//! client library's query parameters. **Strategy** (GoF): the engine's reader behind
//! `DatabaseProvider::import_connection_string`.

use crate::{
    DATABASE_PARAMETER, HOST_PARAMETER, PASSWORD_PARAMETER, PORT_PARAMETER, SSL_MODE_PARAMETER,
    USERNAME_PARAMETER,
};
use gogosql_abstractions::connection_import::{ConnectionUri, IgnoreReason};
use gogosql_abstractions::connection_options as o;
use gogosql_abstractions::{GgsResult, ImportedConnection};
use gogosql_data::connection_import::{finish, keyword_pairs};

const SCHEMES: [&str; 3] = ["postgresql", "postgres", "pg"];

/// Driver keywords no other engine's connection strings use.
const OWN_KEYWORDS: [&str; 18] = [
    "search path",
    "root certificate",
    "server compatibility mode",
    "include error detail",
    "target session attributes",
    "load balance hosts",
    "host recheck seconds",
    "multiplexing",
    "no reset on close",
    "max auto prepare",
    "auto prepare min usages",
    "kerberos service name",
    "passfile",
    "ssl negotiation",
    "gss encryption mode",
    "channel binding",
    "require auth",
    "internal command timeout",
];

/// Driver keywords and URI parameters with no matching setting.
const UNSUPPORTED_KEYWORDS: [&str; 49] = [
    "pooling",
    "minimum pool size",
    "maximum pool size",
    "min pool size",
    "max pool size",
    "connection idle lifetime",
    "connection pruning interval",
    "connection lifetime",
    "timeout",
    "command timeout",
    "internal command timeout",
    "application name",
    "enlist",
    "keepalive",
    "tcp keepalive",
    "tcp keepalive time",
    "tcp keepalive interval",
    "read buffer size",
    "write buffer size",
    "socket receive buffer size",
    "socket send buffer size",
    "max auto prepare",
    "auto prepare min usages",
    "no reset on close",
    "server compatibility mode",
    "include error detail",
    "log parameters",
    "trust server certificate",
    "check certificate revocation",
    "integrated security",
    "kerberos service name",
    "include realm",
    "persist security info",
    "target session attributes",
    "load balance hosts",
    "host recheck seconds",
    "multiplexing",
    "options",
    "client encoding",
    "encoding",
    "timezone",
    "passfile",
    "ssl negotiation",
    "gss encryption mode",
    "channel binding",
    "require auth",
    // URI parameters
    "application_name",
    "connect_timeout",
    "target_session_attrs",
];

/// Reads `text`: a `postgresql://` URI or a `keyword=value;` connection string.
pub fn import(text: &str) -> GgsResult<ImportedConnection> {
    let mut out = ImportedConnection::default();
    if let Some(uri) = ConnectionUri::parse(text) {
        if !SCHEMES.contains(&uri.scheme.as_str()) {
            return finish(out);
        }
        out.unambiguous = true;
        if !uri.host.is_empty() {
            host(&mut out, "host", &uri.host);
        }
        if !uri.port.is_empty() {
            out.set("port", PORT_PARAMETER, "Connection_Port", uri.port.clone());
        }
        for (key, value, parameter, label) in [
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
            let normalized = key.to_ascii_lowercase();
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

/// One keyword of either form: the driver's names, and the URI query's.
fn keyword(out: &mut ImportedConnection, key: &str, normalized: &str, value: &str) {
    match normalized {
        "host" | "server" | "hostaddr" => host(out, key, value),
        "port" => match value.trim().parse::<u16>() {
            Ok(_) => out.set(key, PORT_PARAMETER, "Connection_Port", value.trim()),
            Err(_) => out.ignore(key, IgnoreReason::InvalidValue),
        },
        "database" | "db" | "dbname" => {
            out.set(key, DATABASE_PARAMETER, "Connection_Database", value)
        }
        "username" | "user name" | "user id" | "userid" | "uid" | "user" => {
            out.set(key, USERNAME_PARAMETER, "Connection_Username", value)
        }
        "password" | "psw" | "pwd" => {
            out.set(key, PASSWORD_PARAMETER, "Connection_Password", value)
        }
        "ssl mode" | "sslmode" => {
            let mode = match value
                .trim()
                .to_ascii_lowercase()
                .replace(['-', '_'], "")
                .as_str()
            {
                "disable" => "Disable",
                "allow" | "prefer" => "Prefer",
                "require" => "Require",
                "verifyca" => "VerifyCA",
                "verifyfull" => "VerifyFull",
                _ => return out.ignore(key, IgnoreReason::InvalidValue),
            };
            out.set(key, SSL_MODE_PARAMETER, "Connection_SslMode", mode);
        }
        "root certificate" | "sslrootcert" => {
            out.set(key, o::SSL_CA_FILE, "ConnectionForm_CaFile", value)
        }
        "ssl certificate" | "sslcert" => {
            out.set(key, o::SSL_CERT_FILE, "ConnectionForm_CertFile", value)
        }
        "ssl key" | "sslkey" => out.set(key, o::SSL_KEY_FILE, "ConnectionForm_KeyFile", value),
        "ssl password" | "sslpassword" => out.set(
            key,
            o::SSL_KEY_PASSWORD,
            "ConnectionForm_KeyPassphrase",
            value,
        ),
        // One schema is the session's default; a list has no matching setting.
        "search path" if !value.contains(',') && !value.trim().is_empty() => out.set(
            key,
            o::DEFAULT_SCHEMA,
            "ConnectionForm_DefaultSchema",
            value.trim(),
        ),
        "search path" => out.ignore(key, IgnoreReason::Unsupported),
        other if UNSUPPORTED_KEYWORDS.contains(&other) => {
            out.ignore(key, IgnoreReason::Unsupported)
        }
        _ => out.ignore(key, IgnoreReason::Unknown),
    }
}

/// `host[:port]`, or a list of them of which the first is taken (the others are failover
/// hosts, which have no setting here).
fn host(out: &mut ImportedConnection, key: &str, value: &str) {
    let first = value.split(',').next().unwrap_or("").trim();
    let (host, port) = match first.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((h, p)) => (h, p.strip_prefix(':')),
            None => (first, None),
        },
        None => match first.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') => (h, Some(p)),
            _ => (first, None),
        },
    };
    if host.is_empty() {
        return out.ignore(key, IgnoreReason::InvalidValue);
    }
    out.set(key, HOST_PARAMETER, "Connection_Host", host);
    if let Some(port) = port.filter(|p| p.parse::<u16>().is_ok()) {
        out.set(key, PORT_PARAMETER, "Connection_Port", port);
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
            "Host=db;Port=5433;Database=app;Username=me;Password=pw;SSL Mode=Require",
            "Server=db;Port=5433;DB=app;User ID=me;PWD=pw;SslMode=require",
            "host = db:5433 ; database = app ; user name = me ; psw = pw ; sslmode = REQUIRE",
        ] {
            let imported = import(text).unwrap();
            assert_eq!(value(&imported, HOST_PARAMETER), "db", "{text}");
            assert_eq!(value(&imported, PORT_PARAMETER), "5433", "{text}");
            assert_eq!(value(&imported, DATABASE_PARAMETER), "app", "{text}");
            assert_eq!(value(&imported, USERNAME_PARAMETER), "me", "{text}");
            assert_eq!(value(&imported, PASSWORD_PARAMETER), "pw", "{text}");
            assert_eq!(value(&imported, SSL_MODE_PARAMETER), "Require", "{text}");
            assert!(!imported.unambiguous, "{text}");
        }
        let own = import("Host=a,b;Search Path=sales;Pooling=false;Root Certificate=/ca.pem;X=1")
            .unwrap();
        assert!(own.unambiguous);
        assert_eq!(value(&own, HOST_PARAMETER), "a");
        assert_eq!(value(&own, o::DEFAULT_SCHEMA), "sales");
        assert_eq!(value(&own, o::SSL_CA_FILE), "/ca.pem");
        let ignored: Vec<_> = own
            .ignored
            .iter()
            .map(|i| (i.key.as_str(), i.reason))
            .collect();
        assert_eq!(
            ignored,
            [
                ("Pooling", IgnoreReason::Unsupported),
                ("X", IgnoreReason::Unknown)
            ]
        );
        assert_eq!(
            value(&import("Password='a;b'").unwrap(), PASSWORD_PARAMETER),
            "a;b"
        );
    }

    #[test]
    fn uris() {
        let uri = import(
            "postgresql://me:p%40ss@[::1]:5433/app?sslmode=verify-full&application_name=x&sslrootcert=/ca.pem",
        )
        .unwrap();
        assert!(uri.unambiguous);
        assert_eq!(value(&uri, HOST_PARAMETER), "::1");
        assert_eq!(value(&uri, PORT_PARAMETER), "5433");
        assert_eq!(value(&uri, PASSWORD_PARAMETER), "p@ss");
        assert_eq!(value(&uri, DATABASE_PARAMETER), "app");
        assert_eq!(value(&uri, SSL_MODE_PARAMETER), "VerifyFull");
        assert_eq!(value(&uri, o::SSL_CA_FILE), "/ca.pem");
        assert_eq!(uri.ignored[0].reason, IgnoreReason::Unsupported);
        let ssh = import("postgres+ssh://ops@bastion/app@db/shop").unwrap();
        assert_eq!(value(&ssh, o::SSH_HOST), "bastion");
        assert_eq!(value(&ssh, USERNAME_PARAMETER), "app");
        assert!(import("mysql://root@h/db").is_err());
    }
}
