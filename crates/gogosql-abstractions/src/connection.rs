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

/// A `key=value;` connection string with the value of every secret key (`PWD`, `Password`,
/// `*Secret*`, `*Token*`…) replaced by [`MASKED`]. A value quoted in braces (`{a;b}`) is kept
/// whole. Borrows the text when there is nothing to mask.
pub fn mask_connection_string(text: &str) -> std::borrow::Cow<'_, str> {
    let mut out = String::new();
    let mut copied = 0;
    let mut rest = 0;
    while rest < text.len() {
        let segment = &text[rest..];
        let Some(eq) = segment.find('=') else { break };
        let key = segment[..eq].trim();
        let value_start = rest + eq + 1;
        let value = &text[value_start..];
        let value_len = if value.trim_start().starts_with('{') {
            value.find('}').map_or(value.len(), |close| {
                close
                    + 1
                    + value[close + 1..]
                        .find(';')
                        .unwrap_or(value.len() - close - 1)
            })
        } else {
            value.find(';').unwrap_or(value.len())
        };
        let value_end = value_start + value_len;
        if is_secret_name(key) && !text[value_start..value_end].trim().is_empty() {
            out.push_str(&text[copied..value_start]);
            out.push_str(MASKED);
            copied = value_end;
        }
        rest = (value_end + 1).min(text.len());
    }
    if copied == 0 {
        return std::borrow::Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    std::borrow::Cow::Owned(out)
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
                } else if k.to_ascii_lowercase().contains("connectionstring") {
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
        }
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
            "DSN=dev;UID=sa;PWD={s3;cr}t};Token=abc;Server=db2".to_string(),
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
        assert_eq!(mask_connection_string("PWD=;x"), "PWD=;x");
    }
}
