//! Reading a connection string the user pastes into the connection editor: the shared pieces
//! every engine's reader uses. The engines' own readers live in the providers
//! (`DatabaseProvider::import_connection_string`), which map keywords to their form fields.
//!
//! Two forms are read here:
//! - the `keyword=value;` form ([`parse_keyword_string`]), with the quoting rules of the
//!   client libraries' connection string builders: a value in `'…'` or `"…"` may hold `;`, and the quote
//!   doubled inside stands for itself;
//! - a connection URI ([`ConnectionUri`]), `scheme://user:password@host:port/path?query`, with
//!   the SSH form `scheme+ssh://sshuser@sshhost:22/user@dbhost:5432/db`.

use crate::connection::{MASKED, is_secret_name};
use crate::connection_options as o;
use std::collections::BTreeMap;

/// Why a keyword of a pasted connection string was left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoreReason {
    /// The engine does not know the keyword.
    Unknown,
    /// A keyword of the engine's own connection strings with no matching setting here.
    Unsupported,
    /// A known keyword whose value could not be read.
    InvalidValue,
}

impl IgnoreReason {
    /// Localization key of the reason.
    pub fn key(self) -> &'static str {
        match self {
            Self::Unknown => "ConnectionImport_ReasonUnknown",
            Self::Unsupported => "ConnectionImport_ReasonUnsupported",
            Self::InvalidValue => "ConnectionImport_ReasonInvalid",
        }
    }
}

/// A keyword that filled a field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognisedKey {
    /// The keyword as written.
    pub key: String,
    /// Localization key of the field it fills.
    pub field_key: &'static str,
    /// The value set, [`MASKED`] for a secret.
    pub shown_value: String,
}

/// A keyword that was read and left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredKey {
    /// The keyword as written.
    pub key: String,
    pub reason: IgnoreReason,
}

/// What one engine read from a pasted connection string: the form values to set and, for the
/// user to check before applying, what was understood and what was left out.
#[derive(Clone, Default, PartialEq)]
pub struct ImportedConnection {
    /// Form values by parameter name: the engine's own fields and the shared options.
    pub values: BTreeMap<String, String>,
    /// The editor's Read-only switch, when the string sets it.
    pub read_only: Option<bool>,
    pub recognised: Vec<RecognisedKey>,
    pub ignored: Vec<IgnoredKey>,
    /// Whether the text names this engine beyond doubt (its URI scheme, a keyword no other
    /// engine uses), so the editor may switch to it.
    pub unambiguous: bool,
}

impl std::fmt::Debug for ImportedConnection {
    /// Secrets never reach a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let values: BTreeMap<&str, &str> = self
            .values
            .iter()
            .map(|(k, v)| {
                let shown = if is_secret_name(k) {
                    MASKED
                } else {
                    v.as_str()
                };
                (k.as_str(), shown)
            })
            .collect();
        f.debug_struct("ImportedConnection")
            .field("values", &values)
            .field("read_only", &self.read_only)
            .field("recognised", &self.recognised)
            .field("ignored", &self.ignored)
            .field("unambiguous", &self.unambiguous)
            .finish()
    }
}

impl ImportedConnection {
    /// Sets `parameter` from the keyword `key` (as written), shown as the field `field_key`. A
    /// later keyword for the same field wins, as in the client libraries.
    pub fn set(
        &mut self,
        key: &str,
        parameter: &str,
        field_key: &'static str,
        value: impl Into<String>,
    ) {
        let value = value.into();
        let shown_value = if is_secret_name(parameter) {
            MASKED.to_string()
        } else {
            value.clone()
        };
        self.recognised.push(RecognisedKey {
            key: key.to_string(),
            field_key,
            shown_value,
        });
        self.values.insert(parameter.to_string(), value);
    }

    /// Sets the Read-only switch from the keyword `key`.
    pub fn set_read_only(&mut self, key: &str, read_only: bool) {
        self.read_only = Some(read_only);
        self.recognised.push(RecognisedKey {
            key: key.to_string(),
            field_key: "Connection_ReadOnly",
            shown_value: read_only.to_string(),
        });
    }

    /// Lists `key` as left out.
    pub fn ignore(&mut self, key: &str, reason: IgnoreReason) {
        self.ignored.push(IgnoredKey {
            key: key.to_string(),
            reason,
        });
    }

    /// Whether nothing was understood.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty() && self.read_only.is_none()
    }

    /// The tunnel of an SSH URI and the TLS files of its query, the options every network
    /// engine shares. Returns the query pairs left for the engine to read.
    pub fn apply_uri_shared<'u>(&mut self, uri: &'u ConnectionUri) -> Vec<&'u (String, String)> {
        if let Some(ssh) = &uri.ssh {
            self.set("ssh", o::SSH_ENABLED, "ConnectionForm_SshEnabled", "true");
            self.set("ssh", o::SSH_HOST, "ConnectionForm_Host", ssh.host.clone());
            if !ssh.port.is_empty() {
                self.set("ssh", o::SSH_PORT, "ConnectionForm_Port", ssh.port.clone());
            }
            if !ssh.user.is_empty() {
                self.set("ssh", o::SSH_USER, "ConnectionForm_User", ssh.user.clone());
            }
            let auth = if ssh.password.is_empty() {
                "Agent"
            } else {
                self.set(
                    "ssh",
                    o::SSH_PASSWORD,
                    "ConnectionForm_Password",
                    ssh.password.clone(),
                );
                "Password"
            };
            self.values
                .insert(o::SSH_AUTH.to_string(), auth.to_string());
        }
        let mut rest = Vec::new();
        for pair in &uri.query {
            let (key, value) = (pair.0.as_str(), pair.1.as_str());
            match key.to_ascii_lowercase().as_str() {
                "sslrootcert" => self.set(key, o::SSL_CA_FILE, "ConnectionForm_CaFile", value),
                "sslcert" => self.set(key, o::SSL_CERT_FILE, "ConnectionForm_CertFile", value),
                "sslkey" => self.set(key, o::SSL_KEY_FILE, "ConnectionForm_KeyFile", value),
                // How the tunnel signs in, so a key or a password is not read back as the agent.
                "sshauth" if uri.ssh.is_some() => match value.to_ascii_lowercase().as_str() {
                    "key" => self.set(key, o::SSH_AUTH, "ConnectionForm_Auth", "Key"),
                    "password" => self.set(key, o::SSH_AUTH, "ConnectionForm_Auth", "Password"),
                    "agent" => self.set(key, o::SSH_AUTH, "ConnectionForm_Auth", "Agent"),
                    _ => self.ignore(key, IgnoreReason::InvalidValue),
                },
                "sshkey" if uri.ssh.is_some() => {
                    self.set(key, o::SSH_KEY_FILE, "ConnectionForm_KeyFile", value)
                }
                _ => rest.push(pair),
            }
        }
        rest
    }
}

/// One `keyword=value` pair of a `keyword=value;` connection string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeywordPair {
    /// The keyword as written, trimmed (`==` read as `=`).
    pub key: String,
    /// The value, unquoted.
    pub value: String,
    /// The keyword in lower case with its inner spaces reduced to one, for matching.
    pub normalized: String,
}

/// A keyword for matching: lower case, inner runs of spaces as one space.
pub fn normalize_keyword(key: &str) -> String {
    key.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Reads a `keyword=value;` connection string. Keywords are trimmed and `==` in a keyword
/// stands for `=`; a value in single or double quotes may hold `;` and the other quote, and its
/// own quote doubled stands for itself; an unquoted value runs to the next `;` and is trimmed.
/// Empty segments and line breaks between pairs are skipped. Fails with the byte offset of the
/// segment that breaks the form.
pub fn parse_keyword_string(text: &str) -> Result<Vec<KeywordPair>, usize> {
    let bytes = text.as_bytes();
    let mut pairs = Vec::new();
    let mut i = 0;
    loop {
        while i < bytes.len() && (bytes[i] == b';' || bytes[i].is_ascii_whitespace()) {
            i += 1;
        }
        if i >= bytes.len() {
            return Ok(pairs);
        }
        let start = i;
        let mut key = String::new();
        let mut run = i;
        loop {
            match bytes.get(i) {
                None | Some(b';') => return Err(start),
                Some(b'=') if bytes.get(i + 1) == Some(&b'=') => {
                    key.push_str(&text[run..=i]);
                    i += 2;
                    run = i;
                }
                Some(b'=') => break,
                Some(_) => i += 1,
            }
        }
        key.push_str(&text[run..i]);
        let key = key.trim().to_string();
        if key.is_empty() {
            return Err(start);
        }
        i += 1; // '='
        while i < bytes.len() && bytes[i] != b'\n' && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = match bytes.get(i) {
            Some(&quote @ (b'\'' | b'"')) => {
                i += 1;
                let mut value = String::new();
                let mut run = i;
                loop {
                    match bytes.get(i) {
                        None => return Err(start),
                        Some(&b) if b == quote && bytes.get(i + 1) == Some(&quote) => {
                            value.push_str(&text[run..=i]);
                            i += 2;
                            run = i;
                        }
                        Some(&b) if b == quote => break,
                        Some(_) => i += 1,
                    }
                }
                value.push_str(&text[run..i]);
                i += 1; // closing quote
                while i < bytes.len() && bytes[i] != b';' && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] != b';' {
                    return Err(start);
                }
                value
            }
            _ => {
                let from = i;
                while i < bytes.len() && bytes[i] != b';' {
                    i += 1;
                }
                text[from..i].trim().to_string()
            }
        };
        pairs.push(KeywordPair {
            normalized: normalize_keyword(&key),
            key,
            value,
        });
    }
}

/// The value of a yes/no keyword in `keyword=value;` connection strings: `true`/`yes`/`1`/`on` and their
/// opposites, plus `sspi` (integrated security) as yes.
pub fn keyword_bool(value: &str) -> Option<bool> {
    if value.trim().eq_ignore_ascii_case("sspi") {
        return Some(true);
    }
    o::parse_bool(value)
}

/// The SSH hop of a `scheme+ssh://` URI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UriSsh {
    pub user: String,
    pub password: String,
    pub host: String,
    pub port: String,
}

/// A connection URI, decoded: `scheme://user:password@host:port/path?key=value&…`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ConnectionUri {
    /// The scheme in lower case, without `+ssh` (`postgres`, `mysql`, `sqlite`…).
    pub scheme: String,
    pub user: String,
    pub password: String,
    /// The host, without the brackets of an IPv6 address.
    pub host: String,
    pub port: String,
    /// The path after the host, without its leading `/` (the database).
    pub path: String,
    /// Everything between `://` and `?`, decoded: the path of a file engine's URI.
    pub location: String,
    pub query: Vec<(String, String)>,
    pub ssh: Option<UriSsh>,
}

impl std::fmt::Debug for ConnectionUri {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionUri")
            .field("scheme", &self.scheme)
            .field("user", &self.user)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl ConnectionUri {
    /// Reads `text` as a URI; `None` when it has no `scheme://`. A `jdbc:` prefix is skipped.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text
            .get(..5)
            .filter(|p| p.eq_ignore_ascii_case("jdbc:"))
            .map_or(text, |_| &text[5..]);
        let (scheme, rest) = text.split_once("://")?;
        if scheme.is_empty()
            || !scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return None;
        }
        let (engine, ssh) = match scheme.split_once('+') {
            Some((e, s)) if s.eq_ignore_ascii_case("ssh") => (e, true),
            _ => (scheme, false),
        };
        let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
        let mut uri = Self {
            scheme: engine.to_ascii_lowercase(),
            location: decode(rest),
            query: query
                .split('&')
                .filter(|s| !s.is_empty())
                .map(|pair| {
                    let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                    (decode(k), decode(v))
                })
                .collect(),
            ..Self::default()
        };
        let mut rest = rest;
        if ssh {
            let (hop, db) = rest.split_once('/')?;
            let (user, password, host, port) = authority(hop);
            uri.ssh = Some(UriSsh {
                user,
                password,
                host,
                port,
            });
            rest = db;
        }
        let (auth, path) = rest.split_once('/').unwrap_or((rest, ""));
        (uri.user, uri.password, uri.host, uri.port) = authority(auth);
        uri.path = decode(path);
        Some(uri)
    }
}

/// Percent-decoding: `%` followed by exactly two hex digits; anything else is kept as is.
pub fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        // Two hex digits exactly: `from_str_radix` alone would take a sign (`%+1`).
        if bytes[i] == b'%'
            && i + 3 <= bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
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

/// `user:pass@host:port` → (user, password, host, port), decoded.
fn authority(text: &str) -> (String, String, String, String) {
    let (credentials, hostport) = text.rsplit_once('@').unwrap_or(("", text));
    let (user, pass) = match credentials.split_once(':') {
        Some((u, p)) => (decode(u), decode(p)),
        None => (decode(credentials), String::new()),
    };
    let (host, port) = if let Some(rest) = hostport.strip_prefix('[') {
        // [ipv6]:port
        match rest.split_once(']') {
            Some((h, p)) => (h, p.trim_start_matches(':')),
            None => (hostport, ""),
        }
    } else {
        hostport.rsplit_once(':').unwrap_or((hostport, ""))
    };
    (user, pass, decode(host), port.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(text: &str) -> Vec<(String, String)> {
        parse_keyword_string(text)
            .unwrap()
            .into_iter()
            .map(|p| (p.normalized, p.value))
            .collect()
    }

    #[test]
    fn keyword_strings_read_quotes_and_escapes() {
        assert_eq!(
            pairs("Server = db ; Password='a;b''c';User ID=\"x\"\"y\";;"),
            [
                ("server".to_string(), "db".to_string()),
                ("password".into(), "a;b'c".into()),
                ("user id".into(), "x\"y".into()),
            ]
        );
        assert_eq!(pairs("Pwd=\"it's\""), [("pwd".into(), "it's".into())]);
        assert_eq!(pairs("Key==Name=v"), [("key=name".into(), "v".into())]);
        assert_eq!(
            pairs("Initial   Catalog=app\n;\r\nData Source=x"),
            [
                ("initial catalog".into(), "app".into()),
                ("data source".into(), "x".into())
            ]
        );
        assert_eq!(pairs("  "), []);
        assert_eq!(parse_keyword_string("Server=a;Oops;"), Err(9));
        assert_eq!(parse_keyword_string("=x"), Err(0));
        assert!(parse_keyword_string("Password='open").is_err());
        assert!(parse_keyword_string("Password='a'b;").is_err());
    }

    #[test]
    fn keyword_booleans_take_sspi() {
        assert_eq!(keyword_bool("SSPI"), Some(true));
        assert_eq!(keyword_bool("no"), Some(false));
        assert_eq!(keyword_bool("maybe"), None);
    }

    #[test]
    fn trailing_escapes_are_decoded() {
        assert_eq!(decode("secret%40"), "secret@");
        assert_eq!(decode("/tmp/a%20"), "/tmp/a ");
        assert_eq!(decode("a%4"), "a%4");
        assert_eq!(decode("a%+1"), "a%+1");
        assert_eq!(decode("a%-1z"), "a%-1z");
    }

    #[test]
    fn uris_split_into_parts() {
        let uri = ConnectionUri::parse("postgres://me:p%40ss@db:5433/app?sslmode=require").unwrap();
        assert_eq!(uri.scheme, "postgres");
        assert_eq!((uri.user.as_str(), uri.password.as_str()), ("me", "p@ss"));
        assert_eq!((uri.host.as_str(), uri.port.as_str()), ("db", "5433"));
        assert_eq!(uri.path, "app");
        assert_eq!(uri.query, [("sslmode".to_string(), "require".to_string())]);
        let v6 = ConnectionUri::parse("mysql://root@[::1]/shop").unwrap();
        assert_eq!((v6.host.as_str(), v6.port.as_str()), ("::1", ""));
        let file = ConnectionUri::parse("sqlite:///data/50%25.db").unwrap();
        assert_eq!(file.location, "/data/50%.db");
        assert!(ConnectionUri::parse("Server=a;Database=b").is_none());
        assert_eq!(
            ConnectionUri::parse("jdbc:postgresql://h/db")
                .unwrap()
                .scheme,
            "postgresql"
        );
    }

    #[test]
    fn ssh_uris_fill_the_tunnel() {
        let uri =
            ConnectionUri::parse("mysql+ssh://ops@bastion:2222/root@10.0.0.5:3306/shop").unwrap();
        let ssh = uri.ssh.clone().unwrap();
        assert_eq!((ssh.user.as_str(), ssh.host.as_str()), ("ops", "bastion"));
        assert_eq!(uri.host, "10.0.0.5");
        assert_eq!(uri.path, "shop");
        let mut imported = ImportedConnection::default();
        let rest = imported.apply_uri_shared(&uri);
        assert!(rest.is_empty());
        assert_eq!(imported.values[o::SSH_HOST], "bastion");
        assert_eq!(imported.values[o::SSH_PORT], "2222");
        assert_eq!(imported.values[o::SSH_AUTH], "Agent");
    }

    #[test]
    fn secrets_are_masked_in_what_is_shown() {
        let mut imported = ImportedConnection::default();
        imported.set("Pwd", "Password", "Connection_Password", "hunter2");
        assert_eq!(imported.recognised[0].shown_value, MASKED);
        assert_eq!(imported.values["Password"], "hunter2");
        assert!(!format!("{imported:?}").contains("hunter2"));
    }
}
