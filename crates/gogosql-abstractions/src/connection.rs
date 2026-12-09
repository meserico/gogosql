//! Connections: what an engine needs to be opened, and the form it is opened from.

use bitflags::bitflags;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Stable, case-insensitive key of an engine, persisted in saved connections.
#[derive(Debug, Clone, Serialize, Deserialize, Eq)]
#[serde(transparent)]
pub struct ProviderId(pub String);

impl ProviderId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl PartialEq for ProviderId {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl std::hash::Hash for ProviderId {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.to_ascii_lowercase().hash(state);
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How careful the application should be with a given connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ConnectionEnvironment {
    #[default]
    Development,
    Staging,
    Production,
}

impl ConnectionEnvironment {
    pub const ALL: [Self; 3] = [Self::Development, Self::Staging, Self::Production];

    /// Localization key, `Environment_<Name>`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Development => "Environment_Development",
            Self::Staging => "Environment_Staging",
            Self::Production => "Environment_Production",
        }
    }
}

/// Everything needed to open one connection. Immutable once built and cheap to clone. Its
/// `Debug` masks every secret parameter, so a stray `?descriptor` in a log leaks nothing.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionDescriptor {
    pub id: uuid::Uuid,
    pub display_name: String,
    pub provider_id: ProviderId,
    #[serde(default)]
    pub parameters: BTreeMap<String, String>,
    #[serde(default)]
    pub environment: ConnectionEnvironment,
    #[serde(default)]
    pub is_read_only: bool,
}

/// What a masked value prints as.
pub const MASKED: &str = "***";

/// Whether a parameter name holds a secret (a password, a passphrase, a token…). Errs on the
/// side of masking: it only decides what `Debug` prints.
pub fn is_secret_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "password",
        "passphrase",
        "pwd",
        "secret",
        "token",
        "credential",
        "apikey",
        "api_key",
    ]
    .iter()
    .any(|w| lower.contains(w))
}

/// One `key=value` pair of a connection string, borrowed from the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionStringPair<'a> {
    /// The key, trimmed.
    pub key: &'a str,
    /// The value: unbraced and with `}}` read as `}`.
    pub value: std::borrow::Cow<'a, str>,
    /// Byte range of the value as written (braces included, surrounding spaces excluded).
    pub span: std::ops::Range<usize>,
    /// Byte range of the whole `key=value` segment, from the key to the end of the value (the
    /// separating `;` excluded).
    pub segment: std::ops::Range<usize>,
}

/// Reads a `;`-separated `key=value` connection string with the ODBC rules: a value in braces
/// may hold `;`, `}}` inside it stands for a literal `}` and a single `}` closes it; empty
/// segments are skipped. The one reader of connection strings, used by the ODBC provider and
/// by [`mask_connection_string`]. Fails with the byte offset of the segment that breaks the
/// form.
pub fn parse_connection_string(text: &str) -> Result<Vec<ConnectionStringPair<'_>>, usize> {
    let bytes = text.as_bytes();
    let mut pairs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i] != b'=' && bytes[i] != b';' {
            i += 1;
        }
        let key = text[start..i].trim();
        if i >= bytes.len() || bytes[i] == b';' {
            if !key.is_empty() {
                return Err(start);
            }
            i += 1;
            continue;
        }
        if key.is_empty() {
            return Err(start);
        }
        i += 1; // '='
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        let value_start = i;
        let value = if bytes.get(i) == Some(&b'{') {
            i += 1;
            let inner = i;
            let mut escaped = false;
            loop {
                match bytes.get(i) {
                    None => return Err(start),
                    Some(b'}') if bytes.get(i + 1) == Some(&b'}') => {
                        escaped = true;
                        i += 2;
                    }
                    Some(b'}') => break,
                    Some(_) => i += 1,
                }
            }
            let raw = &text[inner..i];
            i += 1; // closing '}'
            let span = value_start..i;
            while i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
            if i < bytes.len() && bytes[i] != b';' {
                return Err(start);
            }
            let value = if escaped {
                std::borrow::Cow::Owned(raw.replace("}}", "}"))
            } else {
                std::borrow::Cow::Borrowed(raw)
            };
            (value, span)
        } else {
            while i < bytes.len() && bytes[i] != b';' {
                i += 1;
            }
            let raw = text[value_start..i].trim_end();
            (
                std::borrow::Cow::Borrowed(raw),
                value_start..value_start + raw.len(),
            )
        };
        i += 1; // ';'
        let segment = start..value.1.end;
        pairs.push(ConnectionStringPair {
            key,
            value: value.0,
            span: value.1,
            segment,
        });
    }
    Ok(pairs)
}

/// A `key=value;` connection string with the value of every secret key (`PWD`, `Password`,
/// `*Secret*`, `*Token*`…) replaced by [`MASKED`], read with [`parse_connection_string`]. A
/// string that does not parse is masked whole when it names a secret anywhere. Borrows the
/// text when there is nothing to mask.
pub fn mask_connection_string(text: &str) -> std::borrow::Cow<'_, str> {
    let Ok(pairs) = parse_connection_string(text) else {
        return if is_secret_name(text) {
            std::borrow::Cow::Borrowed(MASKED)
        } else {
            std::borrow::Cow::Borrowed(text)
        };
    };
    let mut out = String::new();
    let mut copied = 0;
    for pair in pairs
        .iter()
        .filter(|p| is_secret_name(p.key) && !p.value.trim().is_empty())
    {
        out.push_str(&text[copied..pair.span.start]);
        out.push_str(MASKED);
        copied = pair.span.end;
    }
    if copied == 0 {
        return std::borrow::Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    std::borrow::Cow::Owned(out)
}

/// Whether a parameter holds a whole `key=value;` connection string (the ODBC provider's
/// `ConnectionString`), whose secret pairs are masked in `Debug` and kept out of the
/// connections file like a password parameter.
pub fn is_connection_string_name(name: &str) -> bool {
    name.to_ascii_lowercase().contains("connectionstring")
}

/// The keys of a connection string whose values are passwords, compared case-insensitively:
/// they are kept in the secret store, never in the connections file or a password-free export.
pub const CONNECTION_STRING_SECRET_KEYS: [&str; 2] = ["Pwd", "Password"];

/// A connection string value as written: braced (with `}` doubled) when it would otherwise
/// end early or lose its edge spaces. The one writer of values, read back by
/// [`parse_connection_string`].
pub fn connection_string_value(value: &str) -> std::borrow::Cow<'_, str> {
    if value.contains([';', '{', '}']) || value.starts_with(' ') || value.ends_with(' ') {
        std::borrow::Cow::Owned(format!("{{{}}}", value.replace('}', "}}")))
    } else {
        std::borrow::Cow::Borrowed(value)
    }
}

/// Splits the password pairs ([`CONNECTION_STRING_SECRET_KEYS`]) out of a connection string:
/// the text without them (everything else as the user wrote it) and the pairs taken out, with
/// their keys as written and their values unbraced. `None` when there is nothing to take out,
/// or the text does not parse (it is then left as it is).
pub fn split_connection_string_secrets(text: &str) -> Option<(String, Vec<(String, String)>)> {
    let pairs = parse_connection_string(text).ok()?;
    let is_secret = |key: &str| {
        CONNECTION_STRING_SECRET_KEYS
            .iter()
            .any(|k| k.eq_ignore_ascii_case(key))
    };
    let secrets: Vec<&ConnectionStringPair<'_>> =
        pairs.iter().filter(|p| is_secret(p.key)).collect();
    if secrets.is_empty() {
        return None;
    }
    let mut kept = String::with_capacity(text.len());
    let mut copied = 0;
    for pair in &secrets {
        kept.push_str(&text[copied..pair.segment.start]);
        // The `;` after the pair goes with it.
        copied = match text[pair.segment.end..].find(';') {
            Some(at) => pair.segment.end + at + 1,
            None => text.len(),
        };
    }
    kept.push_str(&text[copied..]);
    let kept = kept.trim().trim_end_matches(';').to_string();
    let taken = secrets
        .into_iter()
        .map(|p| (p.key.to_string(), p.value.clone().into_owned()))
        .collect();
    Some((kept, taken))
}

/// The key under which a whole connection string is kept in the secret store, for a string
/// that cannot be parsed but names a password: the pair cannot be cut out, so the whole text
/// goes, and the connections file keeps nothing of it.
pub const WHOLE_CONNECTION_STRING: &str = "*";

/// Whether `text` does not parse as a connection string yet names a password (`pwd=` or
/// `password=`, any case, blanks allowed before the `=`): such a string can only be kept whole
/// in the secret store.
pub fn is_unparsed_secret_connection_string(text: &str) -> bool {
    if parse_connection_string(text).is_ok() {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    ["pwd", "password"].iter().any(|key| {
        lower
            .match_indices(key)
            .any(|(at, _)| lower[at + key.len()..].trim_start().starts_with('='))
    })
}

/// Puts a pair taken out by [`split_connection_string_secrets`] back at the end of `text`.
pub fn append_connection_string_pair(text: &mut String, key: &str, value: &str) {
    let trimmed = text.trim_end().len();
    text.truncate(trimmed);
    if !text.is_empty() && !text.ends_with(';') {
        text.push(';');
    }
    text.push_str(key);
    text.push('=');
    text.push_str(&connection_string_value(value));
}

impl std::fmt::Debug for ConnectionDescriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A connection string (the ODBC provider's) carries its password inside the text.
        let parameters: BTreeMap<&str, std::borrow::Cow<'_, str>> = self
            .parameters
            .iter()
            .map(|(k, v)| {
                let shown = if is_secret_name(k) && !v.is_empty() {
                    std::borrow::Cow::Borrowed(MASKED)
                } else if is_connection_string_name(k) {
                    mask_connection_string(v)
                } else {
                    std::borrow::Cow::Borrowed(v.as_str())
                };
                (k.as_str(), shown)
            })
            .collect();
        f.debug_struct("ConnectionDescriptor")
            .field("id", &self.id)
            .field("display_name", &self.display_name)
            .field("provider_id", &self.provider_id)
            .field("parameters", &parameters)
            .field("environment", &self.environment)
            .field("is_read_only", &self.is_read_only)
            .finish()
    }
}

impl ConnectionDescriptor {
    /// Reads a parameter, returning `fallback` when it is absent or empty.
    pub fn parameter(&self, name: &str, fallback: &str) -> String {
        match self.parameters.get(name) {
            Some(v) if !v.is_empty() => v.clone(),
            _ => fallback.to_string(),
        }
    }

    /// Whether two connections may reach the same database: the same profile, or the same
    /// engine with endpoints that cannot be told apart. Conservative: only a parameter set on
    /// both sides with different values proves two databases different; one set on a single
    /// side, or two profiles spelling the endpoint differently (a TNS alias against host and
    /// service, a data source name against a connection string), may still meet. On MySQL and
    /// MariaDB the database is only the default schema of one server, so it is not compared
    /// (see [`ConnectionDescriptor::default_schema`]). A database private to its connection
    /// (`per_connection`, as the provider says) is never shared between two profiles.
    pub fn may_share_database(&self, other: &Self, per_connection: bool) -> bool {
        if self.id == other.id {
            return true;
        }
        if per_connection
            || !self
                .provider_id
                .as_str()
                .eq_ignore_ascii_case(other.provider_id.as_str())
        {
            return false;
        }
        let database_is_schema = self.database_is_schema();
        ENDPOINT_PARAMETERS
            .iter()
            .filter(|key| !(database_is_schema && **key == "Database"))
            .all(|key| {
                let (a, b) = (self.parameter(key, ""), other.parameter(key, ""));
                let (a, b) = (a.trim(), b.trim());
                a.is_empty()
                    || b.is_empty()
                    || match *key {
                        "Host" => normal_host(a) == normal_host(b),
                        "DataSource" => normal_path(a) == normal_path(b),
                        _ => a.eq_ignore_ascii_case(b),
                    }
            })
    }

    /// Whether the engine's `Database` parameter names only a default schema of one server
    /// (MySQL and MariaDB), not a database of its own.
    fn database_is_schema(&self) -> bool {
        self.provider_id.as_str().eq_ignore_ascii_case("mysql")
    }

    /// The schema an unqualified name falls into on this connection, as the engine stores it,
    /// when the profile says: the session's default schema option (the session applies it
    /// quoted, so it is exact); else, on MySQL and MariaDB, the default database (exact); on
    /// Oracle, the user's own schema (the user name is read unquoted, so it goes through
    /// `fold_unquoted`, the engine's folding). SQL Server's option names the default database,
    /// so it gives none there.
    pub fn default_schema(&self, fold_unquoted: impl Fn(&str) -> String) -> Option<String> {
        let provider = self.provider_id.as_str();
        if provider.eq_ignore_ascii_case("sqlserver") {
            return None;
        }
        let set = |key: &str| {
            let value = self.parameter(key, "");
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_string())
        };
        set(crate::connection_options::DEFAULT_SCHEMA).or_else(|| {
            if self.database_is_schema() {
                set("Database")
            } else if provider.eq_ignore_ascii_case("oracle") {
                set("Username").map(|user| fold_unquoted(&user))
            } else {
                None
            }
        })
    }
}

/// The parameters naming where a connection's database is, as the providers spell them.
const ENDPOINT_PARAMETERS: &[&str] = &[
    "Host",
    "Port",
    "Database",
    "ServiceName",
    "TnsAlias",
    "DataSource",
    "Dsn",
    "ConnectionString",
];

/// A host name compared by what it reaches: case-insensitive, the loopback names as one.
fn normal_host(host: &str) -> String {
    let host = host.to_ascii_lowercase();
    match host.as_str() {
        "localhost" | "127.0.0.1" | "::1" | "[::1]" | "." | "(local)" => "localhost".into(),
        _ => host,
    }
}

/// A file path compared lexically (no file system access: this runs on the interface thread):
/// made absolute against the working directory, `.` and `..` parts resolved, repeated
/// separators dropped, and compared without case (a case-insensitive file system may hold the
/// same file under both spellings: refusing beats guessing).
fn normal_path(path: &str) -> String {
    use std::path::{Component, Path, PathBuf};
    let uri = SqliteUri::parse(path);
    // An in-memory database is not the file its name spells: it only meets another in-memory
    // database of the same name.
    if let Some(uri) = uri.as_ref().filter(|uri| uri.memory) {
        return format!("memory:{}", uri.path);
    }
    let path = Path::new(uri.as_ref().map_or(path, |uri| uri.path.as_str()));
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out.to_string_lossy().to_lowercase()
}

/// A SQLite `file:` URI data source (connections open with URI names), parsed once for every
/// rule that reads it: the scheme is `file:` exactly (SQLite compares it case-sensitively, so
/// `FILE:x` is a plain file name), an empty or `localhost` authority and the fragment dropped,
/// `%XX` escapes in the path decoded, the query read for the parameters that change which
/// database the name opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqliteUri {
    /// The decoded path (`C:/x.db` for `file:///C:/x.db`; `:memory:` for `file::memory:`).
    pub path: String,
    /// The name opens an in-memory database: `:memory:`, `mode=memory` or `vfs=memdb`.
    pub memory: bool,
    /// Another connection opening the same name reaches the same in-memory database:
    /// `cache=shared`, or a `memdb` name starting with `/`.
    pub shared: bool,
}

impl SqliteUri {
    /// The URI's parts, or `None` when `source` is not a `file:` URI.
    pub fn parse(source: &str) -> Option<Self> {
        let rest = source.strip_prefix("file:")?;
        let rest = rest.split('#').next().unwrap_or("");
        let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
        let rest = match rest.strip_prefix("//") {
            Some(after) => &after[after.find('/').unwrap_or(after.len())..],
            None => rest,
        };
        // `file:///C:/x.db`: the drive letter follows the authority's slash.
        let bytes = rest.as_bytes();
        let rest = if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[2] == b':'
            && bytes[1].is_ascii_alphabetic()
        {
            &rest[1..]
        } else {
            rest
        };
        let path = percent_decode(rest);
        // SQLite decodes the whole query, matches keys and values exactly (an unknown key such
        // as `MODE` is ignored) and lets a repeated key's last value win.
        let parameter = |name: &str| {
            query
                .rsplit('&')
                .filter_map(|pair| pair.split_once('='))
                .find(|(key, _)| percent_decode(key) == name)
                .map(|(_, value)| percent_decode(value))
        };
        let is = |name: &str, value: &str| parameter(name).is_some_and(|v| v == value);
        let memdb = is("vfs", "memdb");
        let memory = path == ":memory:" || is("mode", "memory") || memdb;
        let shared = is("cache", "shared") || (memdb && path.starts_with('/'));
        Some(Self {
            path,
            memory,
            shared,
        })
    }
}

/// `%XX` escapes decoded; a malformed one is kept as written, invalid UTF-8 replaced.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let hex = |c: Option<&u8>| c.and_then(|c| (*c as char).to_digit(16));
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match (bytes[i], hex(bytes.get(i + 1)), hex(bytes.get(i + 2))) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (b, _, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The editor a connection parameter is rendered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionParameterKind {
    Text,
    /// Masked; the value is a secret and never written to the application's own files.
    Password,
    Number,
    Boolean,
    FilePath,
    Choice,
}

/// One field of a provider's connection form. The form is generated from these, so a new
/// engine brings its own form without any UI code.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionParameter {
    pub name: &'static str,
    pub display_name_key: &'static str,
    pub kind: ConnectionParameterKind,
    pub default_value: Option<&'static str>,
    pub is_required: bool,
    pub allowed_values: Vec<&'static str>,
    /// Localization keys naming each allowed value, in the same order; empty shows values as-is.
    pub allowed_value_keys: Vec<&'static str>,
    pub description_key: Option<&'static str>,
    /// Shown only while another parameter holds one of these values (e.g. the Entra ID fields
    /// only for Entra sign-in); `None` always shows it.
    pub shown_when: Option<(&'static str, &'static [&'static str])>,
}

impl ConnectionParameter {
    /// Builder entry point: a free-text field.
    pub fn new(name: &'static str, display_name_key: &'static str) -> Self {
        Self {
            name,
            display_name_key,
            kind: ConnectionParameterKind::Text,
            default_value: None,
            is_required: false,
            allowed_values: Vec::new(),
            allowed_value_keys: Vec::new(),
            description_key: None,
            shown_when: None,
        }
    }
    pub fn kind(mut self, kind: ConnectionParameterKind) -> Self {
        self.kind = kind;
        self
    }
    pub fn default(mut self, value: &'static str) -> Self {
        self.default_value = Some(value);
        self
    }
    pub fn required(mut self) -> Self {
        self.is_required = true;
        self
    }
    pub fn choices(mut self, values: &[&'static str], keys: &[&'static str]) -> Self {
        self.kind = ConnectionParameterKind::Choice;
        self.allowed_values = values.to_vec();
        self.allowed_value_keys = keys.to_vec();
        self
    }
    pub fn hint(mut self, key: &'static str) -> Self {
        self.description_key = Some(key);
        self
    }
    pub fn shown_when(mut self, parameter: &'static str, values: &'static [&'static str]) -> Self {
        self.shown_when = Some((parameter, values));
        self
    }
    /// Whether the field applies given the form's values (a missing value counts as `default`
    /// of the controlling field, which the caller passes in `value_of`).
    pub fn is_shown(&self, value_of: impl Fn(&str) -> Option<String>) -> bool {
        match self.shown_when {
            None => true,
            Some((name, values)) => value_of(name)
                .is_some_and(|v| values.iter().any(|a| a.eq_ignore_ascii_case(v.trim()))),
        }
    }
}

bitflags! {
    /// What an engine supports. The UI branches on these, never on a concrete provider.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct ProviderCapabilities: u64 {
        const SCHEMAS = 1 << 0;
        const MULTIPLE_DATABASES = 1 << 1;
        const STORED_PROCEDURES = 1 << 2;
        const FUNCTIONS = 1 << 3;
        const PACKAGES = 1 << 4;
        const TRIGGERS = 1 << 5;
        const VIEWS = 1 << 6;
        const MATERIALIZED_VIEWS = 1 << 7;
        const SEQUENCES = 1 << 8;
        const USERS = 1 << 9;
        const ROLES = 1 << 10;
        const FOREIGN_KEYS = 1 << 11;
        const TRANSACTIONS = 1 << 12;
        const TRANSACTIONAL_DDL = 1 << 13;
        const MULTIPLE_RESULT_SETS = 1 << 14;
        const CANCEL_QUERY = 1 << 15;
        const EXECUTION_PLAN = 1 << 16;
        const BULK_COPY = 1 << 17;
        const SERVER_MESSAGES = 1 << 18;
    }
}

/// Lifecycle states of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionState {
    Disconnected,
    Connecting,
    Open,
    /// The connection failed; the session must be reopened.
    Broken,
}

/// Identity and version of the connected server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    pub product_name: String,
    pub server_version: String,
    pub parsed_version: Option<(u32, u32, u32)>,
    pub database_name: String,
    /// Localization keys of warnings about how the connection was made (a login sent without
    /// TLS), shown to the user when the session opens.
    pub notices: Vec<&'static str>,
}

impl ServerInfo {
    pub fn new(
        product: impl Into<String>,
        version: impl Into<String>,
        database: impl Into<String>,
    ) -> Self {
        let version = version.into();
        let parsed_version = parse_version(&version);
        Self {
            product_name: product.into(),
            server_version: version,
            parsed_version,
            database_name: database.into(),
            notices: Vec::new(),
        }
    }

    /// Adds a warning, by localization key, for the user to see when the session opens.
    pub fn with_notice(mut self, key: &'static str) -> Self {
        self.notices.push(key);
        self
    }
}

/// Takes the first `n[.n[.n]]` found in a banner.
pub fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let run = text[start..]
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()?;
    // Components in order, stopping at the first that is not a number: "12..3" is 12, not 12.3.
    let mut parts = run.split('.').map_while(|p| p.parse::<u32>().ok()).fuse();
    let major = parts.next()?;
    Some((major, parts.next().unwrap_or(0), parts.next().unwrap_or(0)))
}

#[cfg(test)]
mod version_tests {
    use super::parse_version;

    #[test]
    fn versions_stop_at_a_missing_component() {
        assert_eq!(parse_version("PostgreSQL 16.2 on x86"), Some((16, 2, 0)));
        assert_eq!(parse_version("12..3"), Some((12, 0, 0)));
        assert_eq!(parse_version("8.0.36-log"), Some((8, 0, 36)));
    }
}

#[cfg(test)]
mod debug_tests {
    use super::*;

    #[test]
    fn debug_masks_secrets() {
        let mut parameters = BTreeMap::new();
        parameters.insert("Password".to_string(), "hunter2".to_string());
        parameters.insert("SshKeyPassphrase".to_string(), "pp".to_string());
        parameters.insert("Host".to_string(), "db".to_string());
        parameters.insert(
            "ConnectionString".to_string(),
            "DSN=dev;UID=sa;PWD={s3;cr}}t};Token=abc;Server=db2".to_string(),
        );
        let d = ConnectionDescriptor {
            id: uuid::Uuid::nil(),
            display_name: "x".into(),
            provider_id: ProviderId("sqlite".into()),
            parameters,
            environment: ConnectionEnvironment::Development,
            is_read_only: false,
        };
        let text = format!("{d:?}");
        assert!(
            !text.contains("hunter2") && !text.contains("\"pp\""),
            "{text}"
        );
        assert!(text.contains("db"));
        assert!(
            !text.contains("s3") && !text.contains("abc") && text.contains("Server=db2"),
            "{text}"
        );
    }

    #[test]
    fn connection_strings_mask_only_secrets() {
        assert_eq!(
            mask_connection_string("DSN=x;Pwd=p;UID=u"),
            "DSN=x;Pwd=***;UID=u"
        );
        assert_eq!(
            mask_connection_string("Password={a;b};Host=h"),
            "Password=***;Host=h"
        );
        assert!(matches!(
            mask_connection_string("DSN=x;UID=u"),
            std::borrow::Cow::Borrowed(_)
        ));
        assert_eq!(mask_connection_string("PWD=;x=1"), "PWD=;x=1");
    }

    #[test]
    fn a_braced_password_with_doubled_braces_is_masked_whole() {
        // The password is `ab};cd`: `}}` is a literal `}`, so `;cd` is still inside it.
        assert_eq!(
            mask_connection_string("PWD={ab}};cd};UID=u"),
            "PWD=***;UID=u"
        );
        assert_eq!(
            mask_connection_string("UID=u; Pwd = {x}}} ;DSN=d"),
            "UID=u; Pwd = *** ;DSN=d"
        );
        // A string that breaks the form is masked whole when it names a secret.
        assert_eq!(mask_connection_string("PWD={open;UID=u"), MASKED);
    }

    #[test]
    fn connection_strings_parse_with_odbc_brace_rules() {
        let pairs = parse_connection_string("Driver={a}}b};;Uid= u ;Pwd={;}").unwrap();
        let read: Vec<(&str, &str)> = pairs.iter().map(|p| (p.key, &*p.value)).collect();
        assert_eq!(read, [("Driver", "a}b"), ("Uid", "u"), ("Pwd", ";")]);
        for malformed in ["Driver={unterminated", "JustAWord", "=value", "Driver={x}y"] {
            assert!(parse_connection_string(malformed).is_err(), "{malformed}");
        }
    }
}

#[cfg(test)]
mod connection_string_secret_tests {
    use super::*;

    #[test]
    fn password_pairs_are_split_out_and_put_back() {
        let text = "Driver={X; Y};Pwd={a;b}}c} ;Uid=u; password=p2";
        let (kept, taken) = split_connection_string_secrets(text).unwrap();
        assert_eq!(kept, "Driver={X; Y};Uid=u");
        assert_eq!(
            taken,
            [
                ("Pwd".to_string(), "a;b}c".to_string()),
                ("password".to_string(), "p2".to_string())
            ]
        );
        let mut back = kept.clone();
        for (k, v) in &taken {
            append_connection_string_pair(&mut back, k, v);
        }
        let reread: Vec<(String, String)> = parse_connection_string(&back)
            .unwrap()
            .into_iter()
            .map(|p| (p.key.to_string(), p.value.into_owned()))
            .collect();
        assert!(reread.contains(&("Pwd".into(), "a;b}c".into())));
        assert!(reread.contains(&("Driver".into(), "X; Y".into())));
        assert!(split_connection_string_secrets("Dsn=x;Uid=u").is_none());
        assert!(split_connection_string_secrets("Pwd={unclosed").is_none());
        let (kept, _) = split_connection_string_secrets("PWD=x").unwrap();
        assert_eq!(kept, "");
    }

    #[test]
    fn an_unparsable_string_naming_a_password_is_recognised() {
        assert!(is_unparsed_secret_connection_string("Dsn=x;Pwd ={broken"));
        assert!(is_unparsed_secret_connection_string("garbage;PASSWORD=s"));
        assert!(!is_unparsed_secret_connection_string("Dsn=x;Pwd=y"));
        assert!(!is_unparsed_secret_connection_string("Dsn={broken"));
    }
}

#[cfg(test)]
mod endpoint_tests {
    /// Oracle's folding of an unquoted name.
    fn upper(name: &str) -> String {
        name.to_uppercase()
    }

    use super::*;

    fn descriptor(provider: &str, params: &[(&str, &str)]) -> ConnectionDescriptor {
        ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "x".into(),
            provider_id: ProviderId::new(provider),
            parameters: params
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            environment: ConnectionEnvironment::default(),
            is_read_only: false,
        }
    }

    #[test]
    fn two_profiles_of_one_database_are_recognised() {
        let a = descriptor("postgresql", &[("Host", "localhost"), ("Database", "shop")]);
        assert!(
            a.may_share_database(&a.clone(), true),
            "one profile is one database"
        );
        let b = descriptor(
            "postgresql",
            &[
                ("Host", "127.0.0.1"),
                ("Port", "5432"),
                ("Database", "shop"),
            ],
        );
        assert!(a.may_share_database(&b, false));
        let other_db = descriptor("postgresql", &[("Host", "localhost"), ("Database", "crm")]);
        assert!(!a.may_share_database(&other_db, false));
        let other_engine = descriptor("mysql", &[("Host", "localhost"), ("Database", "shop")]);
        assert!(!a.may_share_database(&other_engine, false));
        // A database private to its connection is never shared between two profiles.
        assert!(!a.may_share_database(&b, true));
    }

    #[test]
    fn a_mysql_database_is_a_schema_of_one_server() {
        let shop = descriptor("mysql", &[("Host", "db"), ("Database", "shop")]);
        let crm = descriptor("mysql", &[("Host", "db"), ("Database", "crm")]);
        assert!(shop.may_share_database(&crm, false));
        assert_eq!(crm.default_schema(upper).as_deref(), Some("crm"));
        let other_server = descriptor("mysql", &[("Host", "db2"), ("Database", "shop")]);
        assert!(!shop.may_share_database(&other_server, false));
        // SQL Server databases are separate, and its option names no schema.
        let s1 = descriptor("sqlserver", &[("Host", "db"), ("Database", "shop")]);
        let s2 = descriptor("sqlserver", &[("Host", "db"), ("Database", "crm")]);
        assert!(!s1.may_share_database(&s2, false));
        assert_eq!(s1.default_schema(upper), None);
    }

    #[test]
    fn oracle_unqualified_names_land_in_the_users_schema() {
        let scott = descriptor("oracle", &[("Username", "scott")]);
        assert_eq!(scott.default_schema(upper).as_deref(), Some("SCOTT"));
        let set = descriptor(
            "oracle",
            &[
                ("Username", "scott"),
                (crate::connection_options::DEFAULT_SCHEMA, "hr"),
            ],
        );
        // The option is applied quoted: exact, never folded.
        assert_eq!(set.default_schema(upper).as_deref(), Some("hr"));
        let pg = descriptor(
            "postgresql",
            &[(crate::connection_options::DEFAULT_SCHEMA, "Archive")],
        );
        assert_eq!(pg.default_schema(upper).as_deref(), Some("Archive"));
        assert_eq!(descriptor("postgresql", &[]).default_schema(upper), None);
    }

    #[test]
    fn endpoints_spelled_differently_may_meet() {
        let tns = descriptor("oracle", &[("TnsAlias", "PROD")]);
        let direct = descriptor("oracle", &[("Host", "db"), ("ServiceName", "PROD")]);
        assert!(tns.may_share_database(&direct, false));
        let other_service = descriptor("oracle", &[("Host", "db"), ("ServiceName", "TEST")]);
        assert!(!direct.may_share_database(&other_service, false));
        let dsn = descriptor("odbc", &[("Dsn", "Shop")]);
        let string = descriptor("odbc", &[("ConnectionString", "DSN=Shop;UID=x")]);
        assert!(dsn.may_share_database(&string, false));
        assert!(descriptor("odbc", &[]).may_share_database(&descriptor("odbc", &[]), false));
        // Paths are compared made absolute, `.` and `..` resolved, without case.
        let cwd = std::env::current_dir().unwrap();
        let absolute = cwd.join("data").join("A.db");
        let f1 = descriptor("sqlite", &[("DataSource", "./data/sub/../a.db")]);
        let f2 = descriptor("sqlite", &[("DataSource", &absolute.to_string_lossy())]);
        assert!(f1.may_share_database(&f2, false));
        let f3 = descriptor("sqlite", &[("DataSource", "./data/b.db")]);
        assert!(!f1.may_share_database(&f3, false));
        // A `file:` URI names the same file as its plain path.
        let plain = cwd.join("x").join("a b.db");
        let plain = plain.to_string_lossy().replace('\\', "/");
        let uri = descriptor(
            "sqlite",
            &[(
                "DataSource",
                &format!(
                    "file://{}?mode=rw",
                    if plain.starts_with('/') {
                        plain.clone()
                    } else {
                        format!("/{plain}")
                    }
                )
                .replace(' ', "%20"),
            )],
        );
        let path = descriptor("sqlite", &[("DataSource", &plain)]);
        assert!(uri.may_share_database(&path, false));
        let relative = descriptor("sqlite", &[("DataSource", "file:data/a.db?cache=private")]);
        assert!(relative.may_share_database(&f1, false));
        assert!(!relative.may_share_database(&f3, false));
        assert_eq!(
            super::SqliteUri::parse("file:///C:/x.db")
                .map(|u| u.path)
                .as_deref(),
            Some("C:/x.db")
        );
        assert_eq!(
            super::SqliteUri::parse("file://localhost/x%2Fy.db#f")
                .map(|u| u.path)
                .as_deref(),
            Some("/x/y.db")
        );
        assert_eq!(super::SqliteUri::parse("/plain.db"), None);
        assert_eq!(
            super::SqliteUri::parse("file:%E2%82").map(|u| u.path),
            Some("\u{FFFD}".into())
        );
        // SQLite reads only a lowercase scheme: `FILE:` is a plain file name.
        assert_eq!(super::SqliteUri::parse("FILE:data/a.db"), None);
        let upper = descriptor("sqlite", &[("DataSource", "FILE:data/a.db")]);
        assert!(!upper.may_share_database(&f1, false));
        // An in-memory name never meets the file it spells, only the same in-memory name.
        for memory in [
            "file:data/a.db?mode=memory&cache=shared",
            "file:/data/a.db?vfs=memdb",
        ] {
            let m = descriptor("sqlite", &[("DataSource", memory)]);
            assert!(!m.may_share_database(&f1, false), "{memory}");
            let again = descriptor("sqlite", &[("DataSource", memory)]);
            assert!(m.may_share_database(&again, false), "{memory}");
        }
        let memdb = super::SqliteUri::parse("file:/x?vfs=memdb").unwrap();
        assert!(memdb.memory && memdb.shared);
        let private = super::SqliteUri::parse("file:x?vfs=memdb").unwrap();
        assert!(private.memory && !private.shared);
        // Keys and values are exact: SQLite ignores `MODE` and opens the file.
        for file in [
            "file:x?MODE=memory",
            "file:x?vfs=MEMDB",
            "file:x?mode=Memory",
        ] {
            assert!(!super::SqliteUri::parse(file).unwrap().memory, "{file}");
        }
        // Keys are percent-decoded; the last repeated key wins.
        assert!(
            super::SqliteUri::parse("file:x?mo%64e=memory")
                .unwrap()
                .memory
        );
        assert!(
            !super::SqliteUri::parse("file:x?mode=memory&mode=rw")
                .unwrap()
                .memory
        );
        let upper = descriptor("sqlite", &[("DataSource", "file:data/a.db?MODE=memory")]);
        assert!(upper.may_share_database(&f1, false));
        // A shared-cache in-memory database is one per process.
        let m1 = descriptor("sqlite", &[("DataSource", "file::memory:?cache=shared")]);
        let m2 = descriptor("sqlite", &[("DataSource", "file::memory:?cache=shared")]);
        assert!(m1.may_share_database(&m2, false));
    }
}
