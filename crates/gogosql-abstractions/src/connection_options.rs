//! Connection options that are not an engine's own: SSH tunnel, SOCKS proxy, TLS files, start-up
//! SQL, default schema, keep-alive and reconnection, where the password comes from, the colour
//! and folder of a saved connection, and its safety rules.
//!
//! They travel in [`ConnectionDescriptor::parameters`] under the names below (every name has a
//! dot, which no engine parameter has), so the connection store keeps them with no change to its
//! format, and an older build simply ignores them. The secret ones are listed in
//! [`SECRET_OPTION_NAMES`] so the store strips them from the file like an engine password.

use crate::connection::{ConnectionDescriptor, ConnectionEnvironment};
use serde::{Deserialize, Serialize};

// ---- SSH tunnel ------------------------------------------------------------------------------
pub const SSH_ENABLED: &str = "Ssh.Enabled";
pub const SSH_HOST: &str = "Ssh.Host";
pub const SSH_PORT: &str = "Ssh.Port";
pub const SSH_USER: &str = "Ssh.User";
/// `Password`, `Key` or `Agent`.
pub const SSH_AUTH: &str = "Ssh.Auth";
pub const SSH_PASSWORD: &str = "Ssh.Password";
pub const SSH_KEY_FILE: &str = "Ssh.KeyFile";
pub const SSH_KEY_PASSPHRASE: &str = "Ssh.KeyPassphrase";
/// `[user@]host[:port]` of a jump host (ProxyJump), empty for none.
pub const SSH_JUMP_HOST: &str = "Ssh.JumpHost";
/// How the jump hosts authenticate: `Agent` (the default: the agent, then the host's
/// `IdentityFile`s and the usual key files), `Key` or `Password`. The target's own credentials
/// are never offered to a jump host.
pub const SSH_JUMP_AUTH: &str = "Ssh.JumpAuth";
pub const SSH_JUMP_PASSWORD: &str = "Ssh.JumpPassword";
pub const SSH_JUMP_KEY_FILE: &str = "Ssh.JumpKeyFile";
pub const SSH_JUMP_KEY_PASSPHRASE: &str = "Ssh.JumpKeyPassphrase";
/// Seconds between keep-alive messages on the SSH connection; 0 disables them.
pub const SSH_KEEP_ALIVE: &str = "Ssh.KeepAlive";
/// `Strict` (unknown hosts refused), `AcceptNew` (unknown hosts remembered, changed keys refused).
pub const SSH_HOST_KEY_POLICY: &str = "Ssh.HostKeyPolicy";
/// Read `~/.ssh/config` for the host alias (HostName, Port, User, IdentityFile, ProxyJump).
pub const SSH_USE_CONFIG: &str = "Ssh.UseConfig";

// ---- SOCKS proxy ---------------------------------------------------------------------------
pub const PROXY_ENABLED: &str = "Proxy.Enabled";
pub const PROXY_HOST: &str = "Proxy.Host";
pub const PROXY_PORT: &str = "Proxy.Port";
pub const PROXY_USER: &str = "Proxy.User";
pub const PROXY_PASSWORD: &str = "Proxy.Password";

// ---- TLS files -------------------------------------------------------------------------------
pub const SSL_CA_FILE: &str = "Ssl.CaFile";
pub const SSL_CERT_FILE: &str = "Ssl.CertFile";
pub const SSL_KEY_FILE: &str = "Ssl.KeyFile";
/// Password of a PKCS#12 client certificate (MySQL, SQL Server).
pub const SSL_KEY_PASSWORD: &str = "Ssl.KeyPassword";
/// SHA-256 fingerprint the server certificate must have (SQL Server), replacing the trust settings.
pub const SSL_SERVER_FINGERPRINT: &str = "Ssl.ServerFingerprint";

// ---- session ---------------------------------------------------------------------------------
pub const STARTUP_SQL: &str = "Session.StartupSql";
pub const DEFAULT_SCHEMA: &str = "Session.DefaultSchema";
/// Seconds between pings of an idle connection; 0 disables them.
pub const KEEP_ALIVE_SECONDS: &str = "Session.KeepAlive";
/// See [`ReconnectPolicy`].
pub const RECONNECT_POLICY: &str = "Session.Reconnect";
/// See [`PasswordSource`].
pub const PASSWORD_SOURCE: &str = "Session.PasswordSource";
/// The shell command whose standard output is the password.
pub const PASSWORD_COMMAND: &str = "Session.PasswordCommand";

// ---- presentation ----------------------------------------------------------------------------
/// `#RRGGBB`, empty for none.
pub const COLOR: &str = "Ui.Color";
/// Folder path with `/` between levels, empty at the top (see [`connection_folder`]).
pub const FOLDER: &str = "Ui.Folder";
/// The further databases of the server the object explorer lists under the connection, beside
/// the one it connects to, as a JSON array of names (see [`explorer_databases`]). Only engines
/// whose provider names a default database use it (SQL Server).
pub const EXPLORER_DATABASES: &str = "Ui.ExplorerDatabases";
/// `true` when the object explorer lists every database of the server the login can open under
/// the connection, not only its own and those added (see [`show_all_databases`]). Off when
/// absent. Only engines whose provider can list the server's databases use it.
pub const SHOW_ALL_DATABASES: &str = "Ui.ShowAllDatabases";

// ---- safety overrides (empty = the environment's default) -----------------------------------
pub const SAFETY_CONFIRM: &str = "Safety.Confirm";
pub const SAFETY_CONFIRM_GRID: &str = "Safety.ConfirmGrid";
pub const SAFETY_AUTO_COMMIT: &str = "Safety.AutoCommit";
pub const SAFETY_IDLE_TX: &str = "Safety.IdleTransactionSeconds";
pub const SAFETY_BLOCK_DATA: &str = "Safety.BlockData";
pub const SAFETY_BLOCK_STRUCTURE: &str = "Safety.BlockStructure";
pub const SAFETY_BLOCK_SCRIPTS: &str = "Safety.BlockScripts";
pub const SAFETY_BLOCK_IMPORT: &str = "Safety.BlockImport";
pub const SAFETY_DETECT_CONCURRENT: &str = "Safety.DetectConcurrentChanges";

/// Options whose value runs a command or SQL every time the connection opens: never taken from
/// an imported connections file, where anyone could have written them.
pub const EXECUTABLE_OPTION_NAMES: [&str; 2] = [PASSWORD_COMMAND, STARTUP_SQL];

/// Option values that are secrets: never written to the connections file.
pub const SECRET_OPTION_NAMES: [&str; 6] = [
    SSH_PASSWORD,
    SSH_KEY_PASSPHRASE,
    SSH_JUMP_PASSWORD,
    SSH_JUMP_KEY_PASSPHRASE,
    PROXY_PASSWORD,
    SSL_KEY_PASSWORD,
];

/// Whether a parameter name is one of these options rather than an engine's own.
pub fn is_option_name(name: &str) -> bool {
    name.contains('.')
}

/// The one reader of a boolean option: `true`/`1`/`yes`/`on` and `false`/`0`/`no`/`off`, in any
/// case and with surrounding spaces; anything else (an empty value included) is `None`, so the
/// caller's default applies.
pub fn parse_bool(value: &str) -> Option<bool> {
    let value = value.trim();
    if ["true", "1", "yes", "on"]
        .iter()
        .any(|t| value.eq_ignore_ascii_case(t))
    {
        Some(true)
    } else if ["false", "0", "no", "off"]
        .iter()
        .any(|f| value.eq_ignore_ascii_case(f))
    {
        Some(false)
    } else {
        None
    }
}

/// A boolean option, `false` when absent or unreadable.
fn flag(descriptor: &ConnectionDescriptor, name: &str) -> bool {
    descriptor
        .parameters
        .get(name)
        .and_then(|v| parse_bool(v))
        .unwrap_or(false)
}

fn number(descriptor: &ConnectionDescriptor, name: &str) -> Option<u64> {
    descriptor
        .parameters
        .get(name)
        .and_then(|v| v.trim().parse().ok())
}

/// What happens when the connection is found dead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReconnectPolicy {
    /// Report the loss; the user reconnects.
    Never,
    /// Reopen on the next use (the default, as before).
    #[default]
    Reconnect,
    /// Reopen and run the statement that met the dead connection again.
    ReconnectAndRetry,
}

impl ReconnectPolicy {
    pub const ALL: [Self; 3] = [Self::Never, Self::Reconnect, Self::ReconnectAndRetry];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Never => "Never",
            Self::Reconnect => "Reconnect",
            Self::ReconnectAndRetry => "ReconnectAndRetry",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Never => "ConnectionOptions_ReconnectNever",
            Self::Reconnect => "ConnectionOptions_Reconnect",
            Self::ReconnectAndRetry => "ConnectionOptions_ReconnectRetry",
        }
    }
    pub fn of(descriptor: &ConnectionDescriptor) -> Self {
        Self::from_parameters(&descriptor.parameters)
    }
    /// The policy a parameter map holds (the connection form reads it without a descriptor).
    pub fn from_parameters(parameters: &std::collections::BTreeMap<String, String>) -> Self {
        match parameters.get(RECONNECT_POLICY).map(String::as_str) {
            Some("Never") => Self::Never,
            Some("ReconnectAndRetry") => Self::ReconnectAndRetry,
            _ => Self::Reconnect,
        }
    }
}

/// Where the engine password comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PasswordSource {
    /// Typed in the form, kept in the system keychain when allowed.
    #[default]
    Saved,
    /// The standard output of a command (IAM / OAuth tokens).
    Command,
    /// Asked every time the connection opens; never kept.
    Ask,
}

impl PasswordSource {
    pub const ALL: [Self; 3] = [Self::Saved, Self::Command, Self::Ask];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Saved => "Saved",
            Self::Command => "Command",
            Self::Ask => "Ask",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Saved => "ConnectionOptions_PasswordSaved",
            Self::Command => "ConnectionOptions_PasswordCommand",
            Self::Ask => "ConnectionOptions_PasswordAsk",
        }
    }
    pub fn of(descriptor: &ConnectionDescriptor) -> Self {
        Self::from_parameters(&descriptor.parameters)
    }
    /// The source a parameter map holds (the connection form reads it without a descriptor).
    pub fn from_parameters(parameters: &std::collections::BTreeMap<String, String>) -> Self {
        match parameters.get(PASSWORD_SOURCE).map(String::as_str) {
            Some("Command") => Self::Command,
            Some("Ask") => Self::Ask,
            _ => Self::Saved,
        }
    }
}

/// How an SSH tunnel authenticates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SshAuth {
    #[default]
    Password,
    Key,
    Agent,
}

impl SshAuth {
    pub const ALL: [Self; 3] = [Self::Password, Self::Key, Self::Agent];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Password => "Password",
            Self::Key => "Key",
            Self::Agent => "Agent",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Password => "Ssh_AuthPassword",
            Self::Key => "Ssh_AuthKey",
            Self::Agent => "Ssh_AuthAgent",
        }
    }
    pub fn parse(value: &str) -> Self {
        match value {
            "Key" => Self::Key,
            "Agent" => Self::Agent,
            _ => Self::Password,
        }
    }
}

/// How one SSH host is authenticated. `Debug` masks the password and the passphrase.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct SshCredentials {
    pub auth: SshAuth,
    pub password: String,
    pub key_file: String,
    pub key_passphrase: String,
}

impl std::fmt::Debug for SshCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshCredentials")
            .field("auth", &self.auth)
            .field("password", &masked(&self.password))
            .field("key_file", &self.key_file)
            .field("key_passphrase", &masked(&self.key_passphrase))
            .finish()
    }
}

impl SshCredentials {
    /// The credentials stored under the four option names given, `fallback` the method when
    /// none is set.
    fn read(
        descriptor: &ConnectionDescriptor,
        [auth, password, key_file, passphrase]: [&str; 4],
        fallback: SshAuth,
    ) -> Self {
        Self {
            auth: SshAuth::parse(&descriptor.parameter(auth, fallback.as_str())),
            password: descriptor.parameter(password, ""),
            key_file: descriptor.parameter(key_file, "").trim().to_string(),
            key_passphrase: descriptor.parameter(passphrase, ""),
        }
    }
}

/// An SSH tunnel as the form describes it. `Debug` masks the passwords and the passphrases.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SshOptions {
    pub host: String,
    /// `None` when the connection does not set one: `~/.ssh/config`'s `Port` applies, else 22.
    pub port: Option<u16>,
    pub user: String,
    /// The target host's credentials.
    pub credentials: SshCredentials,
    pub jump_host: String,
    /// The jump hosts' own credentials, never the target's: a password typed for the target is
    /// not sent to a bastion first.
    pub jump_credentials: SshCredentials,
    pub keep_alive_seconds: u64,
    pub accept_new_host_keys: bool,
    pub use_config: bool,
}

/// A secret as `Debug` shows it: masked when set.
fn masked(secret: &str) -> &str {
    if secret.is_empty() {
        ""
    } else {
        crate::connection::MASKED
    }
}

impl std::fmt::Debug for ProxyOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyOptions")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &masked(&self.password))
            .finish()
    }
}

impl SshOptions {
    pub fn of(descriptor: &ConnectionDescriptor) -> Option<Self> {
        if !flag(descriptor, SSH_ENABLED) {
            return None;
        }
        let host = descriptor.parameter(SSH_HOST, "");
        if host.trim().is_empty() {
            return None;
        }
        Some(Self {
            host: host.trim().to_string(),
            port: number(descriptor, SSH_PORT)
                .and_then(|p| u16::try_from(p).ok())
                .filter(|p| *p > 0),
            user: descriptor.parameter(SSH_USER, "").trim().to_string(),
            credentials: SshCredentials::read(
                descriptor,
                [SSH_AUTH, SSH_PASSWORD, SSH_KEY_FILE, SSH_KEY_PASSPHRASE],
                SshAuth::Password,
            ),
            jump_host: descriptor.parameter(SSH_JUMP_HOST, "").trim().to_string(),
            jump_credentials: SshCredentials::read(
                descriptor,
                [
                    SSH_JUMP_AUTH,
                    SSH_JUMP_PASSWORD,
                    SSH_JUMP_KEY_FILE,
                    SSH_JUMP_KEY_PASSPHRASE,
                ],
                SshAuth::Agent,
            ),
            keep_alive_seconds: number(descriptor, SSH_KEEP_ALIVE).unwrap_or(30),
            // Any spelling of `Strict` is strict: a hand-edited file never fails open.
            accept_new_host_keys: !descriptor
                .parameter(SSH_HOST_KEY_POLICY, "AcceptNew")
                .trim()
                .eq_ignore_ascii_case("Strict"),
            use_config: descriptor
                .parameters
                .get(SSH_USE_CONFIG)
                .and_then(|v| parse_bool(v))
                .unwrap_or(true),
        })
    }
}

/// A SOCKS5 proxy as the form describes it. `Debug` masks the password.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyOptions {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
}

impl ProxyOptions {
    pub fn of(descriptor: &ConnectionDescriptor) -> Option<Self> {
        if !flag(descriptor, PROXY_ENABLED) {
            return None;
        }
        let host = descriptor.parameter(PROXY_HOST, "");
        if host.trim().is_empty() {
            return None;
        }
        Some(Self {
            host: host.trim().to_string(),
            port: number(descriptor, PROXY_PORT)
                .and_then(|p| u16::try_from(p).ok())
                .unwrap_or(1080),
            user: descriptor.parameter(PROXY_USER, "").trim().to_string(),
            password: descriptor.parameter(PROXY_PASSWORD, ""),
        })
    }
}

/// `current`, the settings of an open connection, with what `saved` says about the name, the
/// environment, the interface and the safety rules; read-only is only ever turned on. `None`
/// when nothing differs. How the server is reached is left alone.
pub fn with_labels_of(
    current: &ConnectionDescriptor,
    saved: &ConnectionDescriptor,
) -> Option<ConnectionDescriptor> {
    let is_label = |name: &str| name.starts_with("Ui.") || name.starts_with("Safety.");
    let mut updated = current.clone();
    updated.display_name.clone_from(&saved.display_name);
    updated.environment = saved.environment;
    updated.is_read_only |= saved.is_read_only;
    updated.parameters.retain(|name, _| !is_label(name));
    let labels = saved.parameters.iter().filter(|(name, _)| is_label(name));
    updated
        .parameters
        .extend(labels.map(|(name, value)| (name.clone(), value.clone())));
    (updated != *current).then_some(updated)
}

/// The colour of a saved connection, when it has one.
pub fn connection_color(descriptor: &ConnectionDescriptor) -> Option<[u8; 3]> {
    parse_hex_color(&descriptor.parameter(COLOR, ""))
}

/// `#RRGGBB` (or `RRGGBB`) to its bytes.
pub fn parse_hex_color(text: &str) -> Option<[u8; 3]> {
    let hex = text.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

// ---- folders ---------------------------------------------------------------------------------
//
// A folder is a path of names, outermost first; the empty path is the top level. In memory a
// connection keeps its path in the [`FOLDER`] parameter with `/` between the names (a name never
// holds `/`: see [`folder_name_problem`]); the connections file stores the names as a list.

/// The folder of a saved connection, as its levels.
pub fn connection_folder(descriptor: &ConnectionDescriptor) -> Vec<String> {
    split_folder(&descriptor.parameter(FOLDER, ""))
}

/// Puts a connection in folder `path` (the top level when empty).
pub fn set_connection_folder(descriptor: &mut ConnectionDescriptor, path: &[String]) {
    if path.is_empty() {
        descriptor.parameters.remove(FOLDER);
    } else {
        descriptor
            .parameters
            .insert(FOLDER.to_string(), join_folder(path));
    }
}

/// The databases added to the connection's explorer tree, in the order they were added; empty
/// when none (or when the stored value cannot be read: the tree then shows the connection's
/// own database only, it never fails to open).
pub fn explorer_databases(descriptor: &ConnectionDescriptor) -> Vec<String> {
    descriptor
        .parameters
        .get(EXPLORER_DATABASES)
        .and_then(|text| serde_json::from_str::<Vec<String>>(text).ok())
        .unwrap_or_default()
}

/// Sets the databases added to the connection's explorer tree: names are trimmed, empty ones
/// and repeats (case ignored, as the engines that use it compare database names) dropped; an
/// empty list removes the parameter.
pub fn set_explorer_databases(descriptor: &mut ConnectionDescriptor, names: &[String]) {
    let mut kept: Vec<String> = Vec::with_capacity(names.len());
    for name in names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        if !kept.iter().any(|k| k.eq_ignore_ascii_case(name)) {
            kept.push(name.to_string());
        }
    }
    if kept.is_empty() {
        descriptor.parameters.remove(EXPLORER_DATABASES);
    } else if let Ok(text) = serde_json::to_string(&kept) {
        descriptor
            .parameters
            .insert(EXPLORER_DATABASES.to_string(), text);
    }
}

/// Whether the explorer lists every database of the server under the connection (off unless set).
pub fn show_all_databases(descriptor: &ConnectionDescriptor) -> bool {
    descriptor
        .parameters
        .get(SHOW_ALL_DATABASES)
        .and_then(|v| parse_bool(v))
        .unwrap_or(false)
}

/// Turns [`show_all_databases`] on or off; off removes the parameter.
pub fn set_show_all_databases(descriptor: &mut ConnectionDescriptor, on: bool) {
    if on {
        descriptor
            .parameters
            .insert(SHOW_ALL_DATABASES.to_string(), "true".to_string());
    } else {
        descriptor.parameters.remove(SHOW_ALL_DATABASES);
    }
}

/// A `/`-separated path to its levels (empty levels dropped).
pub fn split_folder(path: &str) -> Vec<String> {
    path.split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The levels of a path, `/`-separated.
pub fn join_folder(path: &[String]) -> String {
    path.join("/")
}

/// Two folder names are the same name when they match with case folded.
pub fn same_folder_name(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

/// Whether `path` is `ancestor` or a folder below it.
pub fn folder_within(path: &[String], ancestor: &[String]) -> bool {
    path.len() >= ancestor.len() && path[..ancestor.len()] == *ancestor
}

/// Where `path` goes when folder `from` becomes `to`: the folder itself and everything below it
/// move (`from/x` → `to/x`); `None` for a path outside `from`. The one rule for renames, moves
/// and "move the contents to the top level" (`to` empty), for connections and folders alike.
pub fn rebased_folder(path: &[String], from: &[String], to: &[String]) -> Option<Vec<String>> {
    folder_within(path, from).then(|| to.iter().chain(&path[from.len()..]).cloned().collect())
}

/// Why `name` cannot name a folder, as a localization key: empty, or holding `/`.
pub fn folder_name_problem(name: &str) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() {
        Some("Prompt_NameRequired")
    } else if name.contains('/') {
        Some("Folders_NoSlash")
    } else {
        None
    }
}

// ---- safety ----------------------------------------------------------------------------------

/// Which statements are asked about before they run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ConfirmStatements {
    #[default]
    Never,
    /// Statements that change data or structure.
    Writes,
    /// Every statement.
    All,
}

impl ConfirmStatements {
    pub const ALL: [Self; 3] = [Self::Never, Self::Writes, Self::All];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Never => "Never",
            Self::Writes => "Writes",
            Self::All => "All",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Never => "Safety_ConfirmNever",
            Self::Writes => "Safety_ConfirmWrites",
            Self::All => "Safety_ConfirmAll",
        }
    }
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "Never" => Some(Self::Never),
            "Writes" => Some(Self::Writes),
            "All" => Some(Self::All),
            _ => None,
        }
    }
}

/// The safety rules of one environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SafetyRules {
    pub confirm: ConfirmStatements,
    pub confirm_grid_edits: bool,
    pub auto_commit: bool,
    /// An open transaction idle this long is rolled back (a warning comes first); 0 = never.
    pub idle_transaction_seconds: u32,
    pub block_data_edit: bool,
    pub block_structure: bool,
    pub block_scripts: bool,
    pub block_import: bool,
    /// Grid and data editor UPDATE/DELETE also compare the row's other original values, so a
    /// row someone else changed since it was read is reported as a conflict, not overwritten.
    pub detect_concurrent_changes: bool,
}

impl Default for SafetyRules {
    fn default() -> Self {
        Self::for_environment(ConnectionEnvironment::Development)
    }
}

impl SafetyRules {
    /// The defaults of each environment: development is free, production asks before writing.
    pub fn for_environment(environment: ConnectionEnvironment) -> Self {
        let production = environment == ConnectionEnvironment::Production;
        Self {
            confirm: if production {
                ConfirmStatements::Writes
            } else {
                ConfirmStatements::Never
            },
            confirm_grid_edits: production,
            auto_commit: true,
            idle_transaction_seconds: if production { 600 } else { 0 },
            block_data_edit: false,
            block_structure: false,
            block_scripts: false,
            block_import: false,
            detect_concurrent_changes: false,
        }
    }

    /// These rules with the connection's own overrides applied.
    pub fn with_overrides(mut self, descriptor: &ConnectionDescriptor) -> Self {
        let p = &descriptor.parameters;
        let bool_of = |name: &str| p.get(name).and_then(|v| parse_bool(v));
        if let Some(c) = p
            .get(SAFETY_CONFIRM)
            .and_then(|v| ConfirmStatements::parse(v))
        {
            self.confirm = c;
        }
        if let Some(v) = bool_of(SAFETY_CONFIRM_GRID) {
            self.confirm_grid_edits = v;
        }
        if let Some(v) = bool_of(SAFETY_AUTO_COMMIT) {
            self.auto_commit = v;
        }
        if let Some(v) = p.get(SAFETY_IDLE_TX).and_then(|v| v.trim().parse().ok()) {
            self.idle_transaction_seconds = v;
        }
        if let Some(v) = bool_of(SAFETY_BLOCK_DATA) {
            self.block_data_edit = v;
        }
        if let Some(v) = bool_of(SAFETY_BLOCK_STRUCTURE) {
            self.block_structure = v;
        }
        if let Some(v) = bool_of(SAFETY_BLOCK_SCRIPTS) {
            self.block_scripts = v;
        }
        if let Some(v) = bool_of(SAFETY_BLOCK_IMPORT) {
            self.block_import = v;
        }
        if let Some(v) = bool_of(SAFETY_DETECT_CONCURRENT) {
            self.detect_concurrent_changes = v;
        }
        self
    }
}

/// The rules of every environment, as the preferences keep them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EnvironmentRules {
    pub development: SafetyRules,
    pub staging: SafetyRules,
    pub production: SafetyRules,
}

impl Default for EnvironmentRules {
    fn default() -> Self {
        Self {
            development: SafetyRules::for_environment(ConnectionEnvironment::Development),
            staging: SafetyRules::for_environment(ConnectionEnvironment::Staging),
            production: SafetyRules::for_environment(ConnectionEnvironment::Production),
        }
    }
}

impl EnvironmentRules {
    pub fn of(&self, environment: ConnectionEnvironment) -> SafetyRules {
        match environment {
            ConnectionEnvironment::Development => self.development,
            ConnectionEnvironment::Staging => self.staging,
            ConnectionEnvironment::Production => self.production,
        }
    }
    pub fn of_mut(&mut self, environment: ConnectionEnvironment) -> &mut SafetyRules {
        match environment {
            ConnectionEnvironment::Development => &mut self.development,
            ConnectionEnvironment::Staging => &mut self.staging,
            ConnectionEnvironment::Production => &mut self.production,
        }
    }
    /// The rules that apply to a connection: its environment's, then its own overrides.
    pub fn effective(&self, descriptor: &ConnectionDescriptor) -> SafetyRules {
        self.of(descriptor.environment).with_overrides(descriptor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn explorer_databases_round_trip_without_repeats() {
        let mut d = descriptor(&[]);
        assert!(explorer_databases(&d).is_empty());
        set_explorer_databases(
            &mut d,
            &[
                " sales ".into(),
                "Sales".into(),
                "".into(),
                "a;b,\"c\"".into(),
            ],
        );
        assert_eq!(explorer_databases(&d), ["sales", "a;b,\"c\""]);
        set_explorer_databases(&mut d, &[]);
        assert!(!d.parameters.contains_key(EXPLORER_DATABASES));
        // A value that cannot be read lists nothing rather than failing.
        d.parameters
            .insert(EXPLORER_DATABASES.into(), "not json".into());
        assert!(explorer_databases(&d).is_empty());
    }

    fn path(text: &str) -> Vec<String> {
        split_folder(text)
    }

    #[test]
    fn a_rebase_moves_the_folder_and_what_is_below_it_only() {
        let (a, b) = (path("a"), path("b/c"));
        assert_eq!(rebased_folder(&path("a"), &a, &b), Some(path("b/c")));
        assert_eq!(
            rebased_folder(&path("a/x/y"), &a, &b),
            Some(path("b/c/x/y"))
        );
        assert_eq!(rebased_folder(&path("a/x"), &a, &[]), Some(path("x")));
        assert_eq!(rebased_folder(&path("ab"), &a, &b), None);
        assert_eq!(rebased_folder(&path("other"), &a, &b), None);
    }

    #[test]
    fn folder_names_compare_with_case_folded_and_refuse_slashes() {
        assert!(same_folder_name("Prod", "PROD"));
        assert!(!same_folder_name("Prod", "Test"));
        assert_eq!(folder_name_problem("  "), Some("Prompt_NameRequired"));
        assert_eq!(folder_name_problem("a/b"), Some("Folders_NoSlash"));
        assert_eq!(folder_name_problem("Clients"), None);
    }

    fn descriptor(params: &[(&str, &str)]) -> ConnectionDescriptor {
        ConnectionDescriptor {
            id: uuid::Uuid::nil(),
            display_name: "x".into(),
            provider_id: crate::ProviderId::new("PostgreSql"),
            parameters: params
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
            environment: ConnectionEnvironment::Production,
            is_read_only: false,
        }
    }

    #[test]
    fn any_spelling_of_strict_keeps_host_keys_strict() {
        for policy in ["Strict", "strict", " STRICT "] {
            let ssh = SshOptions::of(&descriptor(&[
                (SSH_ENABLED, "true"),
                (SSH_HOST, "h"),
                (SSH_HOST_KEY_POLICY, policy),
            ]))
            .unwrap();
            assert!(!ssh.accept_new_host_keys, "{policy}");
        }
    }

    #[test]
    fn ssh_needs_the_flag_and_a_host() {
        assert!(SshOptions::of(&descriptor(&[(SSH_HOST, "h")])).is_none());
        let ssh = SshOptions::of(&descriptor(&[(SSH_ENABLED, "true"), (SSH_HOST, "h")])).unwrap();
        assert_eq!(ssh.port, None);
        assert!(ssh.accept_new_host_keys);
        // The jump hosts default to the agent and their own keys, never the target's password.
        assert_eq!(ssh.credentials.auth, SshAuth::Password);
        assert_eq!(ssh.jump_credentials.auth, SshAuth::Agent);
        let ssh = SshOptions::of(&descriptor(&[
            (SSH_ENABLED, "true"),
            (SSH_HOST, "h"),
            (SSH_PASSWORD, "target-secret"),
            (SSH_JUMP_AUTH, "Password"),
            (SSH_JUMP_PASSWORD, "jump-secret"),
        ]))
        .unwrap();
        assert_eq!(ssh.credentials.password, "target-secret");
        assert_eq!(ssh.jump_credentials.auth, SshAuth::Password);
        assert_eq!(ssh.jump_credentials.password, "jump-secret");
        let shown = format!("{ssh:?}");
        assert!(!shown.contains("secret"), "{shown}");
    }

    #[test]
    fn overrides_win_over_the_environment() {
        let d = descriptor(&[(SAFETY_CONFIRM, "All"), (SAFETY_BLOCK_IMPORT, "true")]);
        let rules = EnvironmentRules::default().effective(&d);
        assert_eq!(rules.confirm, ConfirmStatements::All);
        assert!(rules.block_import);
        assert!(!rules.detect_concurrent_changes);
        let d = descriptor(&[(SAFETY_DETECT_CONCURRENT, "true")]);
        assert!(
            EnvironmentRules::default()
                .effective(&d)
                .detect_concurrent_changes
        );
        assert!(rules.confirm_grid_edits);
    }

    /// Every boolean option reads the same spellings: a safety rule written as `1` or `yes` is
    /// honoured, and an unreadable value leaves the environment's default.
    #[test]
    fn booleans_read_the_same_everywhere() {
        assert_eq!(parse_bool(" Yes "), Some(true));
        assert_eq!(parse_bool("ON"), Some(true));
        assert_eq!(parse_bool("0"), Some(false));
        assert_eq!(parse_bool("off"), Some(false));
        assert_eq!(parse_bool(""), None);
        assert_eq!(parse_bool("maybe"), None);
        let rules = SafetyRules::default().with_overrides(&descriptor(&[
            (SAFETY_BLOCK_DATA, "1"),
            (SAFETY_CONFIRM_GRID, "yes"),
        ]));
        assert!(rules.block_data_edit && rules.confirm_grid_edits);
        let rules = SafetyRules::for_environment(ConnectionEnvironment::Production)
            .with_overrides(&descriptor(&[(SAFETY_CONFIRM_GRID, "garbage")]));
        assert!(rules.confirm_grid_edits);
        let ssh = |v: &str| {
            SshOptions::of(&descriptor(&[
                (SSH_ENABLED, "1"),
                (SSH_HOST, "h"),
                (SSH_USE_CONFIG, v),
            ]))
            .unwrap()
            .use_config
        };
        assert!(!ssh("0") && ssh("on") && ssh(""));
    }

    #[test]
    fn colors_parse() {
        assert_eq!(parse_hex_color("#FF0080"), Some([255, 0, 128]));
        assert_eq!(parse_hex_color("nope"), None);
    }
}
