//! Connection URLs: `postgres://user:pass@host:5432/db`,
//! `mysql://…`, `sqlserver://…`, `oracle://host:1521/service`, `sqlite:///path/file.db`,
//! `duckdb:///path`, and the SSH form
//! `postgres+ssh://sshuser@sshhost:22/user:pass@dbhost:5432/db`. Written here; read back by the
//! engines' connection string readers (`DatabaseProvider::import_connection_string`).

use gogosql_abstractions::connection_options as o;
use std::collections::BTreeMap;

fn scheme_of(provider: &str) -> Option<&'static str> {
    Some(match provider.to_ascii_lowercase().as_str() {
        "postgresql" => "postgres",
        "mysql" => "mysql",
        "sqlserver" => "sqlserver",
        "oracle" => "oracle",
        "sqlite" => "sqlite",
        "duckdb" => "duckdb",
        _ => return None,
    })
}

fn encode(text: &str) -> String {
    encode_keeping(text, b"")
}

/// Percent-encodes everything but the unreserved characters and `keep`.
fn encode_keeping(text: &str, keep: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ if keep.contains(&b) => out.push(b as char),
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// A host as written in a URL: an IPv6 address in brackets, so its colons are not a port.
fn host_part(host: &str) -> String {
    if host.contains(':') {
        format!("[{host}]")
    } else {
        encode_keeping(host, b"")
    }
}

/// The `sslmode` value a URL carries for the form's SSL mode (what [`parse`] reads back).
fn sslmode_value(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "Disable" | "None" => "disable",
        "Require" | "Required" => "require",
        "VerifyCA" => "verify-ca",
        "VerifyFull" => "verify-full",
        _ => return None,
    })
}

/// Writes a descriptor as a URL; the password only when `with_password`.
pub fn format(
    provider: &str,
    parameters: &BTreeMap<String, String>,
    with_password: bool,
) -> Option<String> {
    let scheme = scheme_of(provider)?;
    let get = |k: &str| {
        parameters
            .get(k)
            .map(String::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    if scheme == "sqlite" || scheme == "duckdb" {
        // Separators stay readable; `%`, `?` and the rest are encoded so the path reads back.
        return Some(format!(
            "{scheme}://{}",
            encode_keeping(&get("DataSource"), b"/\\:")
        ));
    }
    let mut out = String::new();
    let ssh = get(o::SSH_ENABLED).eq_ignore_ascii_case("true") && !get(o::SSH_HOST).is_empty();
    out.push_str(scheme);
    if ssh {
        out.push_str("+ssh://");
        if !get(o::SSH_USER).is_empty() {
            out.push_str(&encode(&get(o::SSH_USER)));
            out.push('@');
        }
        out.push_str(&host_part(&get(o::SSH_HOST)));
        if !get(o::SSH_PORT).is_empty() {
            out.push(':');
            out.push_str(&get(o::SSH_PORT));
        }
        out.push('/');
    } else {
        out.push_str("://");
    }
    let user = get("Username");
    if !user.is_empty() {
        out.push_str(&encode(&user));
        let pass = parameters.get("Password").cloned().unwrap_or_default();
        if with_password && !pass.is_empty() {
            out.push(':');
            out.push_str(&encode(&pass));
        }
        out.push('@');
    }
    out.push_str(&host_part(&get("Host")));
    if !get("Port").is_empty() {
        out.push(':');
        out.push_str(&get("Port"));
    }
    let db = if scheme == "oracle" {
        get("ServiceName")
    } else {
        get("Database")
    };
    if !db.is_empty() {
        out.push('/');
        out.push_str(&encode(&db));
    }
    let mut query = Vec::new();
    if let Some(mode) = sslmode_value(&get("SslMode")) {
        query.push(("sslmode", mode.to_string()));
    }
    for (key, name) in [
        (o::SSL_CA_FILE, "sslrootcert"),
        (o::SSL_CERT_FILE, "sslcert"),
        (o::SSL_KEY_FILE, "sslkey"),
    ] {
        let value = get(key);
        if !value.is_empty() {
            query.push((name, encode_keeping(&value, b"/")));
        }
    }
    if ssh {
        let auth = get(o::SSH_AUTH);
        if !auth.is_empty() {
            query.push(("sshauth", auth.to_ascii_lowercase()));
        }
        let key = get(o::SSH_KEY_FILE);
        if auth.eq_ignore_ascii_case("key") && !key.is_empty() {
            query.push(("sshkey", encode_keeping(&key, b"/")));
        }
    }
    for (i, (k, v)) in query.iter().enumerate() {
        out.push(if i == 0 { '?' } else { '&' });
        out.push_str(k);
        out.push('=');
        out.push_str(v);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the engines' readers make of a URL: the engine and its non-empty values.
    struct ParsedUrl {
        provider: String,
        parameters: BTreeMap<String, String>,
    }

    fn parse(url: &str) -> Option<ParsedUrl> {
        let (id, imported) = gogosql_providers::registry()
            .import_connection_string(None, url)
            .ok()?;
        Some(ParsedUrl {
            provider: id.as_str().to_string(),
            parameters: imported
                .values
                .into_iter()
                .filter(|(_, v)| !v.is_empty())
                .collect(),
        })
    }

    #[test]
    fn urls_round_trip() {
        let p = parse("postgres://me:p%40ss@db.local:5433/app?sslmode=require").unwrap();
        assert_eq!(p.provider, "postgresql");
        assert_eq!(p.parameters["Password"], "p@ss");
        assert_eq!(p.parameters["Port"], "5433");
        assert_eq!(p.parameters["SslMode"], "Require");
        let back = format("postgresql", &p.parameters, true).unwrap();
        assert_eq!(
            back,
            "postgres://me:p%40ss@db.local:5433/app?sslmode=require"
        );
    }

    #[test]
    fn tls_ipv6_and_file_paths_survive_a_round_trip() {
        for url in [
            "postgres://me@db:5432/app?sslmode=verify-full&sslrootcert=/ca%20dir/ca.pem&sslcert=/c.pem&sslkey=/k.pem",
            "mysql://root@[::1]/shop?sslmode=disable",
            "postgres://me@[fe80::1]:5432/app",
        ] {
            let p = parse(url).unwrap();
            let back = format(&p.provider, &p.parameters, false).unwrap();
            assert_eq!(
                parse(&back).unwrap().parameters,
                p.parameters,
                "{url} -> {back}"
            );
        }
        let p = parse("mysql://root@[::1]/shop").unwrap();
        assert_eq!(p.parameters["Host"], "::1");
        assert!(!p.parameters.contains_key("Port"));
        let mut params = BTreeMap::new();
        params.insert("DataSource".to_string(), "/data/50%?x.db".to_string());
        let back = format("sqlite", &params, false).unwrap();
        assert_eq!(
            parse(&back).unwrap().parameters["DataSource"],
            "/data/50%?x.db"
        );
    }

    #[test]
    fn ssh_urls_fill_the_tunnel() {
        let p = parse("mysql+ssh://ops@bastion:2222/root@10.0.0.5:3306/shop").unwrap();
        assert_eq!(p.parameters[o::SSH_HOST], "bastion");
        assert_eq!(p.parameters[o::SSH_USER], "ops");
        assert_eq!(p.parameters["Host"], "10.0.0.5");
        assert_eq!(p.parameters["Database"], "shop");
    }

    #[test]
    fn an_ssh_key_survives_the_round_trip() {
        let mut p = parse("postgres+ssh://ops@bastion/app@db/shop").unwrap();
        p.parameters
            .insert(o::SSH_AUTH.to_string(), "Key".to_string());
        p.parameters.insert(
            o::SSH_KEY_FILE.to_string(),
            "/home/ops/.ssh/id_ed25519".to_string(),
        );
        let url = format(&p.provider, &p.parameters, false).unwrap();
        let back = parse(&url).unwrap();
        assert_eq!(back.parameters[o::SSH_AUTH], "Key", "{url}");
        assert_eq!(
            back.parameters[o::SSH_KEY_FILE],
            "/home/ops/.ssh/id_ed25519"
        );
    }
}
