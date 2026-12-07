//! Connection URLs: `postgres://user:pass@host:5432/db`,
//! `mysql://…`, `sqlserver://…`, `oracle://host:1521/service`, `sqlite:///path/file.db`,
//! `duckdb:///path`, and the SSH form
//! `postgres+ssh://sshuser@sshhost:22/user:pass@dbhost:5432/db`.

use gogosql_abstractions::connection_options as o;
use std::collections::BTreeMap;

/// What a URL describes: the engine id and the parameters to put in the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub provider: String,
    pub parameters: BTreeMap<String, String>,
}

fn provider_of(scheme: &str) -> Option<&'static str> {
    Some(match scheme.to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" | "pg" => "postgresql",
        "mysql" | "mariadb" => "mysql",
        "sqlserver" | "mssql" => "sqlserver",
        "oracle" => "oracle",
        "sqlite" | "sqlite3" => "sqlite",
        "duckdb" => "duckdb",
        _ => return None,
    })
}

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

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(text.get(i + 1..i + 3).unwrap_or(""), 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `user:pass@host:port` → parts.
fn authority(text: &str) -> (String, String, String, String) {
    let (credentials, hostport) = match text.rsplit_once('@') {
        Some((c, h)) => (c, h),
        None => ("", text),
    };
    let (user, pass) = match credentials.split_once(':') {
        Some((u, p)) => (decode(u), decode(p)),
        None => (decode(credentials), String::new()),
    };
    let (host, port) = if let Some(rest) = hostport.strip_prefix('[') {
        // [ipv6]:port
        match rest.split_once(']') {
            Some((h, p)) => (h.to_string(), p.trim_start_matches(':').to_string()),
            None => (hostport.to_string(), String::new()),
        }
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.to_string()),
            None => (hostport.to_string(), String::new()),
        }
    };
    (user, pass, decode(&host), port)
}

/// Reads a connection URL.
pub fn parse(url: &str) -> Option<ParsedUrl> {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://")?;
    let (engine, ssh) = match scheme.split_once('+') {
        Some((e, s)) if s.eq_ignore_ascii_case("ssh") => (e, true),
        _ => (scheme, false),
    };
    let provider = provider_of(engine)?;
    let mut p = BTreeMap::new();
    let (rest, query) = match rest.split_once('?') {
        Some((r, q)) => (r, q),
        None => (rest, ""),
    };
    if provider == "sqlite" || provider == "duckdb" {
        p.insert("DataSource".to_string(), decode(rest));
        return Some(ParsedUrl {
            provider: provider.into(),
            parameters: p,
        });
    }
    let mut rest = rest.to_string();
    if ssh {
        let (ssh_part, db_part) = rest.split_once('/')?;
        let (u, pw, h, port) = authority(ssh_part);
        p.insert(o::SSH_ENABLED.into(), "true".into());
        p.insert(o::SSH_HOST.into(), h);
        if !port.is_empty() {
            p.insert(o::SSH_PORT.into(), port);
        }
        if !u.is_empty() {
            p.insert(o::SSH_USER.into(), u);
        }
        if !pw.is_empty() {
            p.insert(o::SSH_AUTH.into(), "Password".into());
            p.insert(o::SSH_PASSWORD.into(), pw);
        } else {
            p.insert(o::SSH_AUTH.into(), "Agent".into());
        }
        rest = db_part.to_string();
    }
    let (auth, path) = match rest.split_once('/') {
        Some((a, d)) => (a.to_string(), decode(d)),
        None => (rest.clone(), String::new()),
    };
    let (user, pass, host, port) = authority(&auth);
    if !host.is_empty() {
        p.insert("Host".into(), host);
    }
    if !port.is_empty() {
        p.insert("Port".into(), port);
    }
    if !user.is_empty() {
        p.insert("Username".into(), user);
    }
    if !pass.is_empty() {
        p.insert("Password".into(), pass);
    }
    if !path.is_empty() {
        let key = if provider == "oracle" {
            "ServiceName"
        } else {
            "Database"
        };
        p.insert(key.into(), path);
    }
    for pair in query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = decode(v);
        match k.to_ascii_lowercase().as_str() {
            "sslmode" | "ssl-mode" => {
                let mode = match v.to_ascii_lowercase().as_str() {
                    "disable" | "disabled" => {
                        if provider == "mysql" {
                            "None"
                        } else {
                            "Disable"
                        }
                    }
                    "require" | "required" => {
                        if provider == "mysql" {
                            "Required"
                        } else {
                            "Require"
                        }
                    }
                    "verify-ca" | "verify_ca" => "VerifyCA",
                    "verify-full" | "verify_identity" => "VerifyFull",
                    _ => continue,
                };
                p.insert("SslMode".into(), mode.into());
            }
            "sslrootcert" => {
                p.insert(o::SSL_CA_FILE.into(), v);
            }
            "sslcert" => {
                p.insert(o::SSL_CERT_FILE.into(), v);
            }
            "sslkey" => {
                p.insert(o::SSL_KEY_FILE.into(), v);
            }
            _ => {}
        }
    }
    Some(ParsedUrl {
        provider: provider.into(),
        parameters: p,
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
        return Some(format!("{scheme}://{}", get("DataSource")));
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
        out.push_str(&get(o::SSH_HOST));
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
    out.push_str(&get("Host"));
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
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_round_trip() {
        let p = parse("postgres://me:p%40ss@db.local:5433/app?sslmode=require").unwrap();
        assert_eq!(p.provider, "postgresql");
        assert_eq!(p.parameters["Password"], "p@ss");
        assert_eq!(p.parameters["Port"], "5433");
        assert_eq!(p.parameters["SslMode"], "Require");
        let back = format("postgresql", &p.parameters, true).unwrap();
        assert_eq!(back, "postgres://me:p%40ss@db.local:5433/app");
    }

    #[test]
    fn ssh_urls_fill_the_tunnel() {
        let p = parse("mysql+ssh://ops@bastion:2222/root@10.0.0.5:3306/shop").unwrap();
        assert_eq!(p.parameters[o::SSH_HOST], "bastion");
        assert_eq!(p.parameters[o::SSH_USER], "ops");
        assert_eq!(p.parameters["Host"], "10.0.0.5");
        assert_eq!(p.parameters["Database"], "shop");
    }
}
