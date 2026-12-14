//! Reading a pasted SQL Server connection string into the form: the client library's
//! `keyword=value;` form with its synonyms, and `sqlserver://` (`mssql://`) URIs.
//! **Strategy** (GoF): the engine's reader behind `DatabaseProvider::import_connection_string`.

use crate::provider::{
    AUTHENTICATION_PARAMETER, CLIENT_ID_PARAMETER, DATABASE_PARAMETER, ENCRYPT_PARAMETER,
    ENTRA_CERTIFICATE_AUTHENTICATION, HOST_PARAMETER, INTEGRATED_AUTHENTICATION,
    PASSWORD_PARAMETER, PORT_PARAMETER, SQL_PASSWORD_AUTHENTICATION, TRUST_CERTIFICATE_PARAMETER,
    USERNAME_PARAMETER,
};
use gogosql_abstractions::connection_import::{
    ConnectionUri, IgnoreReason, KeywordPair, keyword_bool, normalize_keyword,
};
use gogosql_abstractions::connection_options::SSL_CA_FILE;
use gogosql_abstractions::{GgsResult, ImportedConnection};
use gogosql_data::connection_import::{finish, keyword_pairs};

const SCHEMES: [&str; 2] = ["sqlserver", "mssql"];

/// Client library keywords no other engine's connection strings use: they name SQL Server beyond
/// doubt.
const OWN_KEYWORDS: [&str; 13] = [
    "initial catalog",
    "trusted_connection",
    "trustservercertificate",
    "multisubnetfailover",
    "multi subnet failover",
    "applicationintent",
    "application intent",
    "attachdbfilename",
    "multipleactiveresultsets",
    "multiple active result sets",
    "failover partner",
    "workstation id",
    "column encryption setting",
];

/// Client library keywords with no matching setting: the connection works without them.
const UNSUPPORTED_KEYWORDS: [&str; 52] = [
    "application name",
    "app",
    "workstation id",
    "wsid",
    "connect timeout",
    "connection timeout",
    "timeout",
    "command timeout",
    "multisubnetfailover",
    "multi subnet failover",
    "pooling",
    "min pool size",
    "max pool size",
    "connection lifetime",
    "load balance timeout",
    "multipleactiveresultsets",
    "multiple active result sets",
    "persist security info",
    "persistsecurityinfo",
    "packet size",
    "failover partner",
    "failoverpartner",
    "failover partner spn",
    "failoverpartnerspn",
    "attachdbfilename",
    "extended properties",
    "initial file name",
    "column encryption setting",
    "current language",
    "language",
    "replication",
    "transaction binding",
    "type system version",
    "user instance",
    "enlist",
    "connectretrycount",
    "connect retry count",
    "connectretryinterval",
    "connect retry interval",
    "hostnameincertificate",
    "host name in certificate",
    "ip address preference",
    "ipaddresspreference",
    "server spn",
    "serverspn",
    "pool blocking period",
    "poolblockingperiod",
    "context connection",
    "enclave attestation url",
    "attestation protocol",
    "transparent network ip resolution",
    "network library",
];

/// Reads `text`: a `sqlserver://` URI or a `keyword=value;` connection string.
pub fn import(text: &str) -> GgsResult<ImportedConnection> {
    let mut out = ImportedConnection::default();
    let pairs = if let Some(uri) = ConnectionUri::parse(text) {
        if !SCHEMES.contains(&uri.scheme.as_str()) {
            return finish(out);
        }
        out.unambiguous = true;
        let mut pairs = Vec::new();
        let mut push = |key: &str, value: &str| {
            pairs.push(KeywordPair {
                key: key.to_string(),
                value: value.to_string(),
                normalized: normalize_keyword(key),
            })
        };
        let host = match uri.port.as_str() {
            "" => uri.host.clone(),
            port => format!("{},{port}", uri.host),
        };
        push("Server", &host);
        for (key, value) in [("User ID", &uri.user), ("Password", &uri.password)] {
            if !value.is_empty() {
                push(key, value);
            }
        }
        if !uri.path.is_empty() {
            push("Database", &uri.path);
        }
        let rest: Vec<(String, String)> = out.apply_uri_shared(&uri).into_iter().cloned().collect();
        for (key, value) in &rest {
            push(key, value);
        }
        pairs
    } else {
        keyword_pairs(text)?
    };
    read_pairs(&mut out, &pairs);
    finish(out)
}

/// Maps the pairs to the form. How the user signs in is decided first, so a `User ID` read
/// before `Authentication` still goes to the right field.
fn read_pairs(out: &mut ImportedConnection, pairs: &[KeywordPair]) {
    let generic_target = pairs
        .iter()
        .any(|p| matches!(p.normalized.as_str(), "driver" | "dsn" | "provider"));
    let mut service_principal = false;
    for pair in pairs {
        match pair.normalized.as_str() {
            "authentication" => {
                let method: String = pair
                    .value
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>()
                    .to_ascii_lowercase();
                match method.as_str() {
                    "sqlpassword" => out.set(
                        &pair.key,
                        AUTHENTICATION_PARAMETER,
                        "Connection_Authentication",
                        SQL_PASSWORD_AUTHENTICATION,
                    ),
                    // The service principal signs in here with a certificate; its client id is
                    // the User ID, and a client secret (the Password) is not used.
                    "activedirectoryserviceprincipal" => {
                        service_principal = true;
                        out.unambiguous |= !generic_target;
                        out.set(
                            &pair.key,
                            AUTHENTICATION_PARAMETER,
                            "Connection_Authentication",
                            ENTRA_CERTIFICATE_AUTHENTICATION,
                        );
                    }
                    m if m.starts_with("activedirectory") => {
                        out.unambiguous |= !generic_target;
                        out.ignore(&pair.key, IgnoreReason::Unsupported);
                    }
                    _ => out.ignore(&pair.key, IgnoreReason::InvalidValue),
                }
            }
            "integrated security" | "trusted_connection" => match keyword_bool(&pair.value) {
                Some(on) if !service_principal => out.set(
                    &pair.key,
                    AUTHENTICATION_PARAMETER,
                    "Connection_Authentication",
                    if on {
                        INTEGRATED_AUTHENTICATION
                    } else {
                        SQL_PASSWORD_AUTHENTICATION
                    },
                ),
                Some(_) => out.ignore(&pair.key, IgnoreReason::Unsupported),
                None => out.ignore(&pair.key, IgnoreReason::InvalidValue),
            },
            _ => {}
        }
    }
    for pair in pairs {
        let (key, value) = (pair.key.as_str(), pair.value.as_str());
        let normalized = pair.normalized.as_str();
        if OWN_KEYWORDS.contains(&normalized) && !generic_target {
            out.unambiguous = true;
        }
        match normalized {
            "authentication" | "integrated security" | "trusted_connection" => {}
            "server" | "data source" | "addr" | "address" | "network address" => {
                server(out, key, value, generic_target)
            }
            "database" | "initial catalog" => {
                out.set(key, DATABASE_PARAMETER, "Connection_Database", value)
            }
            "user id" | "uid" | "user" | "userid" => {
                if service_principal {
                    out.set(key, CLIENT_ID_PARAMETER, "Connection_EntraClientId", value);
                } else {
                    out.set(key, USERNAME_PARAMETER, "Connection_Username", value);
                }
            }
            "password" | "pwd" if service_principal => out.ignore(key, IgnoreReason::Unsupported),
            "password" | "pwd" => out.set(key, PASSWORD_PARAMETER, "Connection_Password", value),
            "encrypt" => {
                let on = match value.trim().to_ascii_lowercase().as_str() {
                    "mandatory" | "strict" => Some(true),
                    "optional" => Some(false),
                    other => keyword_bool(other),
                };
                match on {
                    Some(on) => out.set(
                        key,
                        ENCRYPT_PARAMETER,
                        "Connection_Encrypt",
                        if on { "True" } else { "False" },
                    ),
                    None => out.ignore(key, IgnoreReason::InvalidValue),
                }
            }
            "trustservercertificate" | "trust server certificate" => match keyword_bool(value) {
                Some(on) => out.set(
                    key,
                    TRUST_CERTIFICATE_PARAMETER,
                    "Connection_TrustCertificate",
                    if on { "True" } else { "False" },
                ),
                None => out.ignore(key, IgnoreReason::InvalidValue),
            },
            "applicationintent" | "application intent" => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "readonly" => out.set_read_only(key, true),
                    "readwrite" => out.set_read_only(key, false),
                    _ => out.ignore(key, IgnoreReason::InvalidValue),
                }
            }
            "servercertificate" | "server certificate" => {
                out.set(key, SSL_CA_FILE, "ConnectionForm_CaFile", value)
            }
            other if UNSUPPORTED_KEYWORDS.contains(&other) => {
                out.ignore(key, IgnoreReason::Unsupported)
            }
            _ => out.ignore(key, IgnoreReason::Unknown),
        }
    }
}

/// `[tcp:]host[\instance][,port]`: the host (with its instance) and the port.
fn server(out: &mut ImportedConnection, key: &str, value: &str, generic_target: bool) {
    let mut value = value.trim();
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("np:") {
        // Named pipes are not reachable from here.
        out.ignore(key, IgnoreReason::Unsupported);
        return;
    }
    for prefix in ["tcp:", "lpc:", "admin:"] {
        if lower.starts_with(prefix) {
            value = &value[prefix.len()..];
            out.unambiguous |= !generic_target;
        }
    }
    let (host, port) = match value.rsplit_once(',') {
        Some((host, port)) => (host.trim(), Some(port.trim())),
        None => (value, None),
    };
    if host.contains('\\') && !generic_target {
        out.unambiguous = true;
    }
    if host.is_empty() {
        out.ignore(key, IgnoreReason::InvalidValue);
        return;
    }
    out.set(key, HOST_PARAMETER, "Connection_Host", host);
    match port {
        Some(port) if port.parse::<u16>().is_ok() => {
            out.set(key, PORT_PARAMETER, "Connection_Port", port)
        }
        Some(_) => out.ignore(key, IgnoreReason::InvalidValue),
        // No port: the default one, or the instance found through the browser service.
        None => {
            out.values.insert(PORT_PARAMETER.to_string(), String::new());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::connection_import::IgnoredKey;

    fn value<'a>(imported: &'a ImportedConnection, name: &str) -> &'a str {
        imported.values.get(name).map_or("", String::as_str)
    }

    #[test]
    fn synonyms_fill_the_same_fields() {
        for text in [
            "Server=db1,1444;Database=app;User Id=sa;Password=pw",
            "Data Source=db1,1444;Initial Catalog=app;UID=sa;PWD=pw",
            "address = db1,1444 ; initial   catalog = app ; user = sa ; pwd = pw ;",
            "Network Address=tcp:db1,1444;database=app;userid=sa;password=pw",
            "ADDR=db1,1444;DATABASE=app;USER ID=sa;PASSWORD=pw",
        ] {
            let imported = import(text).unwrap();
            assert_eq!(value(&imported, HOST_PARAMETER), "db1", "{text}");
            assert_eq!(value(&imported, PORT_PARAMETER), "1444", "{text}");
            assert_eq!(value(&imported, DATABASE_PARAMETER), "app", "{text}");
            assert_eq!(value(&imported, USERNAME_PARAMETER), "sa", "{text}");
            assert_eq!(value(&imported, PASSWORD_PARAMETER), "pw", "{text}");
            assert!(
                imported.ignored.is_empty(),
                "{text}: {:?}",
                imported.ignored
            );
        }
    }

    #[test]
    fn quoted_values_keep_semicolons_and_quotes() {
        let imported =
            import(r#"Server=db;Password='p;w''d';User ID="a ""b""";Database={x}"#).unwrap();
        assert_eq!(value(&imported, PASSWORD_PARAMETER), "p;w'd");
        assert_eq!(value(&imported, USERNAME_PARAMETER), r#"a "b""#);
        assert_eq!(value(&imported, DATABASE_PARAMETER), "{x}");
        assert!(import("Server=db;Password='open").is_err());
    }

    #[test]
    fn instances_and_ports() {
        let named = import(r"Server=tcp:.\SQLEXPRESS;Database=x").unwrap();
        assert_eq!(value(&named, HOST_PARAMETER), r".\SQLEXPRESS");
        assert_eq!(value(&named, PORT_PARAMETER), "");
        assert!(named.unambiguous);
        let both = import(r"Data Source=srv\INST,50000").unwrap();
        assert_eq!(value(&both, HOST_PARAMETER), r"srv\INST");
        assert_eq!(value(&both, PORT_PARAMETER), "50000");
        let bad = import("Server=srv,abc").unwrap();
        assert_eq!(
            bad.ignored,
            [IgnoredKey {
                key: "Server".into(),
                reason: IgnoreReason::InvalidValue
            }]
        );
        assert!(import(r"Server=np:\\srv\pipe\sql\query").is_err());
    }

    #[test]
    fn integrated_security_and_entra() {
        for flag in [
            "Integrated Security=SSPI",
            "Integrated Security=true",
            "Trusted_Connection=yes",
        ] {
            let imported = import(&format!("Server=db;{flag}")).unwrap();
            assert_eq!(
                value(&imported, AUTHENTICATION_PARAMETER),
                INTEGRATED_AUTHENTICATION,
                "{flag}"
            );
        }
        let off = import("Server=db;Integrated Security=False;User ID=u").unwrap();
        assert_eq!(
            value(&off, AUTHENTICATION_PARAMETER),
            SQL_PASSWORD_AUTHENTICATION
        );
        let principal = import(
            "Server=x.database.windows.net;User ID=app-id;Password=secret;Authentication=Active Directory Service Principal",
        )
        .unwrap();
        assert_eq!(
            value(&principal, AUTHENTICATION_PARAMETER),
            ENTRA_CERTIFICATE_AUTHENTICATION
        );
        assert_eq!(value(&principal, CLIENT_ID_PARAMETER), "app-id");
        assert!(!principal.values.contains_key(PASSWORD_PARAMETER));
        let interactive = import("Server=x;Authentication=Active Directory Interactive").unwrap();
        assert_eq!(interactive.ignored[0].reason, IgnoreReason::Unsupported);
        assert!(interactive.unambiguous);
    }

    #[test]
    fn encryption_intent_and_the_rest() {
        let imported = import(
            "Server=db;Encrypt=Strict;TrustServerCertificate=no;ApplicationIntent=ReadOnly;MultiSubnetFailover=True;Connect Timeout=30;Frobnicate=1",
        )
        .unwrap();
        assert_eq!(value(&imported, ENCRYPT_PARAMETER), "True");
        assert_eq!(value(&imported, TRUST_CERTIFICATE_PARAMETER), "False");
        assert_eq!(imported.read_only, Some(true));
        assert!(imported.unambiguous);
        let ignored: Vec<_> = imported
            .ignored
            .iter()
            .map(|i| (i.key.as_str(), i.reason))
            .collect();
        assert_eq!(
            ignored,
            [
                ("MultiSubnetFailover", IgnoreReason::Unsupported),
                ("Connect Timeout", IgnoreReason::Unsupported),
                ("Frobnicate", IgnoreReason::Unknown),
            ]
        );
        assert_eq!(
            value(
                &import("Server=db;Encrypt=Optional").unwrap(),
                ENCRYPT_PARAMETER
            ),
            "False"
        );
        // A plain Server/Database string could be another engine's.
        assert!(!import("Server=db;Database=x").unwrap().unambiguous);
    }

    #[test]
    fn uris_and_other_texts() {
        let uri = import("sqlserver://sa:p%40ss@db:1433/app?trustServerCertificate=true").unwrap();
        assert!(uri.unambiguous);
        assert_eq!(value(&uri, HOST_PARAMETER), "db");
        assert_eq!(value(&uri, PORT_PARAMETER), "1433");
        assert_eq!(value(&uri, PASSWORD_PARAMETER), "p@ss");
        assert_eq!(value(&uri, DATABASE_PARAMETER), "app");
        assert_eq!(value(&uri, TRUST_CERTIFICATE_PARAMETER), "True");
        assert!(import("postgres://u@h/db").is_err());
        assert!(import("Foo=1").is_err());
        // An ODBC string is the ODBC engine's to claim.
        assert!(
            !import(
                "Driver={ODBC Driver 18 for SQL Server};Server=tcp:db;TrustServerCertificate=yes"
            )
            .unwrap()
            .unambiguous
        );
    }
}
