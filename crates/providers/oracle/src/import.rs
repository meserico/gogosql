//! Reading a pasted Oracle connection string into the form: the driver's `keyword=value;` form,
//! whose `Data Source` is an Easy Connect `host:port/service`, a TNS descriptor or a
//! tnsnames.ora alias, and `oracle://host:port/service` URIs. **Strategy** (GoF): the engine's
//! reader behind `DatabaseProvider::import_connection_string`.

use crate::provider::{
    CONNECTION_TYPE_PARAMETER, HOST_PARAMETER, PASSWORD_PARAMETER, PORT_PARAMETER, ROLE_PARAMETER,
    SERVICE_NAME_PARAMETER, SERVICE_NAME_TYPE, SYSDBA_ROLE, SYSOPER_ROLE, TNS_ALIAS_PARAMETER,
    USERNAME_PARAMETER,
};
use gogosql_abstractions::connection_import::{ConnectionUri, IgnoreReason};
use gogosql_abstractions::{GgsResult, ImportedConnection};
use gogosql_data::connection_import::{finish, keyword_pairs};

/// Driver keywords no other engine's connection strings use. They have no matching setting,
/// except the privilege.
const OWN_KEYWORDS: [&str; 15] = [
    "dba privilege",
    "decr pool size",
    "incr pool size",
    "statement cache size",
    "statement cache purge",
    "self tuning",
    "promotable transaction",
    "proxy user id",
    "proxy password",
    "validate connection",
    "ha events",
    "load balancing",
    "metadata pooling",
    "tns_admin",
    "wallet_location",
];

/// Keywords with no matching setting.
const UNSUPPORTED_KEYWORDS: [&str; 8] = [
    "connection lifetime",
    "connection timeout",
    "max pool size",
    "min pool size",
    "pooling",
    "enlist",
    "persist security info",
    "context connection",
];

/// Reads `text`: an `oracle://` URI or a `keyword=value;` connection string.
pub fn import(text: &str) -> GgsResult<ImportedConnection> {
    let mut out = ImportedConnection::default();
    if let Some(uri) = ConnectionUri::parse(text) {
        if uri.scheme != "oracle" {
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
            (
                "path",
                &uri.path,
                SERVICE_NAME_PARAMETER,
                "Connection_ServiceName",
            ),
        ] {
            if !value.is_empty() {
                out.set(key, parameter, label, value.clone());
            }
        }
        out.values
            .insert(TNS_ALIAS_PARAMETER.to_string(), String::new());
        for (key, _) in out
            .apply_uri_shared(&uri)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>()
        {
            out.ignore(&key, IgnoreReason::Unknown);
        }
        return finish(out);
    }
    for pair in keyword_pairs(text)? {
        let (key, value) = (pair.key.as_str(), pair.value.as_str());
        let normalized = pair.normalized.as_str();
        if OWN_KEYWORDS.contains(&normalized) {
            out.unambiguous = true;
        }
        match normalized {
            "data source" | "datasource" => data_source(&mut out, key, value),
            "user id" | "userid" | "uid" | "user" => {
                out.set(key, USERNAME_PARAMETER, "Connection_Username", value)
            }
            "password" | "pwd" => out.set(key, PASSWORD_PARAMETER, "Connection_Password", value),
            "dba privilege" => match value.trim().to_ascii_uppercase().as_str() {
                role @ (SYSDBA_ROLE | SYSOPER_ROLE) => {
                    out.set(key, ROLE_PARAMETER, "Connection_OracleRole", role)
                }
                _ => out.ignore(key, IgnoreReason::Unsupported),
            },
            other if OWN_KEYWORDS.contains(&other) || UNSUPPORTED_KEYWORDS.contains(&other) => {
                out.ignore(key, IgnoreReason::Unsupported)
            }
            _ => out.ignore(key, IgnoreReason::Unknown),
        }
    }
    finish(out)
}

/// A TNS descriptor or an alias goes to the TNS field; Easy Connect
/// (`[//]host[:port][/service[:server][/instance]]`) to host, port and service.
fn data_source(out: &mut ImportedConnection, key: &str, value: &str) {
    let value = value.trim();
    if value.starts_with('(') {
        out.unambiguous |= value.to_ascii_lowercase().contains("(description");
        return out.set(key, TNS_ALIAS_PARAMETER, "Connection_TnsAlias", value);
    }
    if value.contains(['\\', ' ']) || value.is_empty() {
        return out.ignore(key, IgnoreReason::InvalidValue);
    }
    let easy = value.strip_prefix("//").unwrap_or(value);
    if !easy.contains(['/', ':']) {
        return out.set(key, TNS_ALIAS_PARAMETER, "Connection_TnsAlias", value);
    }
    let (address, service) = easy.split_once('/').unwrap_or((easy, ""));
    let service = service.split(['/', ':']).next().unwrap_or("");
    let (host, port) = match address.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => (h, Some(p)),
        Some(_) => return out.ignore(key, IgnoreReason::InvalidValue),
        None => (address, None),
    };
    if host.is_empty() {
        return out.ignore(key, IgnoreReason::InvalidValue);
    }
    // A port and a service together are Easy Connect beyond doubt.
    out.unambiguous |= port.is_some() && !service.is_empty();
    out.values
        .insert(TNS_ALIAS_PARAMETER.to_string(), String::new());
    out.set(key, HOST_PARAMETER, "Connection_Host", host);
    if let Some(port) = port {
        out.set(key, PORT_PARAMETER, "Connection_Port", port);
    }
    if !service.is_empty() {
        out.values.insert(
            CONNECTION_TYPE_PARAMETER.to_string(),
            SERVICE_NAME_TYPE.to_string(),
        );
        out.set(
            key,
            SERVICE_NAME_PARAMETER,
            "Connection_ServiceName",
            service,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value<'a>(imported: &'a ImportedConnection, name: &str) -> &'a str {
        imported.values.get(name).map_or("", String::as_str)
    }

    #[test]
    fn easy_connect_descriptors_and_aliases() {
        let easy =
            import("Data Source=//db.local:1522/ORCLPDB1;User Id=scott;Password=tiger").unwrap();
        assert!(easy.unambiguous);
        assert_eq!(value(&easy, HOST_PARAMETER), "db.local");
        assert_eq!(value(&easy, PORT_PARAMETER), "1522");
        assert_eq!(value(&easy, SERVICE_NAME_PARAMETER), "ORCLPDB1");
        assert_eq!(value(&easy, USERNAME_PARAMETER), "scott");
        assert_eq!(value(&easy, PASSWORD_PARAMETER), "tiger");
        let short = import("Data Source=db/XE:dedicated;User Id=a").unwrap();
        assert_eq!(value(&short, SERVICE_NAME_PARAMETER), "XE");
        assert!(!short.unambiguous);
        let tns = "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=h)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=S)))";
        let descriptor =
            import(&format!("Data Source={tns};User Id=u;DBA Privilege=SYSDBA")).unwrap();
        assert!(descriptor.unambiguous);
        assert_eq!(value(&descriptor, TNS_ALIAS_PARAMETER), tns);
        assert_eq!(value(&descriptor, ROLE_PARAMETER), SYSDBA_ROLE);
        let alias = import("Data Source=PROD;User Id=u;Pooling=false;Zap=1").unwrap();
        assert_eq!(value(&alias, TNS_ALIAS_PARAMETER), "PROD");
        let ignored: Vec<_> = alias
            .ignored
            .iter()
            .map(|i| (i.key.as_str(), i.reason))
            .collect();
        assert_eq!(
            ignored,
            [
                ("Pooling", IgnoreReason::Unsupported),
                ("Zap", IgnoreReason::Unknown)
            ]
        );
        assert!(import(r"Data Source=C:\x.db").is_err());
    }

    #[test]
    fn uris() {
        let uri = import("oracle://scott:tiger@db:1521/FREEPDB1").unwrap();
        assert!(uri.unambiguous);
        assert_eq!(value(&uri, HOST_PARAMETER), "db");
        assert_eq!(value(&uri, SERVICE_NAME_PARAMETER), "FREEPDB1");
        assert_eq!(value(&uri, PASSWORD_PARAMETER), "tiger");
        assert!(import("mysql://h/db").is_err());
    }
}
