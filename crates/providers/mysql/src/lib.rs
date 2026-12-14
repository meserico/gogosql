//! GoGoSql provider for MySQL and MariaDB.
//!
//! Abstract Factory: [`MySqlProvider`] produces the engine's family — dialect (chosen per server:
//! MySQL or MariaDB, with or without backslash escapes), driver connection (an Adapter over the
//! `mysql` crate), catalogue reader, scripter and plan reader.

mod bind_zone;
pub mod catalog;
pub mod ddl;
pub mod dialect;
pub mod driver;
pub mod errors;
pub mod import;
mod keys;
pub mod params;
pub mod plan;
pub mod scripter;
pub mod value;

pub use dialect::{MySqlDialect, PROVIDER_KEY};

use catalog::MySqlCatalog;
use driver::{MySqlConnection, map_error};
use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ConnectionParameter, ConnectionParameterKind,
    ExceptionTranslator, GgsResult, ProviderCapabilities, ProviderId, ServerInfo,
};
use gogosql_data::{CatalogReader, DatabaseProvider, DriverConnection, ObjectScripter, PlanReader};
use gogosql_sql::Dialect;
use mysql::{Conn, DriverError, Opts, OptsBuilder, SslOpts};
use plan::MySqlPlanReader;
use scripter::MySqlScripter;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub const HOST_PARAMETER: &str = "Host";
pub const PORT_PARAMETER: &str = "Port";
pub const DATABASE_PARAMETER: &str = "Database";
pub const USERNAME_PARAMETER: &str = "Username";
pub const PASSWORD_PARAMETER: &str = "Password";
pub const SSL_MODE_PARAMETER: &str = "SslMode";

/// The engine's provider, registered at start-up.
pub fn provider() -> Arc<dyn DatabaseProvider> {
    Arc::new(MySqlProvider::new())
}

/// The TLS modes of the connection form, named as earlier versions stored them so saved
/// connections keep their meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SslMode {
    Preferred,
    Required,
    None,
    /// Encrypt and check the certificate chain, but not the host name.
    VerifyCa,
    /// Encrypt and check both the chain and that it was issued for this host.
    VerifyFull,
}

impl SslMode {
    /// Reads the saved value; anything unknown keeps the default, `Preferred`.
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "required" => Self::Required,
            "none" | "disabled" => Self::None,
            "verifyca" | "verify_ca" => Self::VerifyCa,
            "verifyfull" | "verify_identity" => Self::VerifyFull,
            _ => Self::Preferred,
        }
    }

    /// The TLS options the mode asks for. Preferred and Required are deliberately encryption-only:
    /// they accept any certificate, as libpq's `require` does, which
    /// guards against eavesdropping but not against an active man in the middle. Only VerifyCa
    /// (chain checked, host name not) and VerifyFull (chain and host name) authenticate the
    /// server, and they must never be relaxed.
    pub fn ssl_opts(self) -> Option<SslOpts> {
        match self {
            Self::None => None,
            Self::Preferred | Self::Required => Some(
                SslOpts::default()
                    .with_danger_accept_invalid_certs(true)
                    .with_danger_skip_domain_validation(true),
            ),
            Self::VerifyCa => Some(SslOpts::default().with_danger_skip_domain_validation(true)),
            Self::VerifyFull => Some(SslOpts::default()),
        }
    }
}

/// Adds the connection's TLS files: a CA certificate (PEM or DER) and a client identity, which
/// with native TLS must be a PKCS#12 archive (`.p12`/`.pfx`) protected by its password.
fn with_tls_files(ssl: Option<SslOpts>, descriptor: &ConnectionDescriptor) -> Option<SslOpts> {
    use gogosql_abstractions::connection_options::{SSL_CA_FILE, SSL_CERT_FILE, SSL_KEY_PASSWORD};
    let mut ssl = ssl?;
    let ca = descriptor.parameter(SSL_CA_FILE, "");
    if !ca.trim().is_empty() {
        ssl = ssl.with_root_cert_path(Some(std::path::PathBuf::from(ca.trim())));
    }
    let cert = descriptor.parameter(SSL_CERT_FILE, "");
    if !cert.trim().is_empty() {
        let identity = mysql::ClientIdentity::new(std::path::PathBuf::from(cert.trim()))
            .with_password(descriptor.parameter(SSL_KEY_PASSWORD, ""));
        ssl = ssl.with_client_identity(Some(identity));
    }
    Some(ssl)
}

pub struct MySqlProvider {
    catalog: Arc<MySqlCatalog>,
    scripter: Arc<MySqlScripter>,
    plan_reader: Arc<MySqlPlanReader>,
}

impl Default for MySqlProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl MySqlProvider {
    pub fn new() -> Self {
        Self {
            catalog: Arc::new(MySqlCatalog::default()),
            scripter: Arc::new(MySqlScripter),
            plan_reader: Arc::new(MySqlPlanReader),
        }
    }

    /// The driver options a descriptor describes, with the given TLS options.
    pub fn build_opts(descriptor: &ConnectionDescriptor, ssl: Option<SslOpts>) -> Opts {
        let database = descriptor.parameter(DATABASE_PARAMETER, "");
        let password = descriptor.parameter(PASSWORD_PARAMETER, "");
        let mut attributes = HashMap::new();
        attributes.insert("program_name", "GoGoSql");
        OptsBuilder::new()
            .ip_or_hostname(Some(descriptor.parameter(HOST_PARAMETER, "localhost")))
            .tcp_port(
                descriptor
                    .parameter(PORT_PARAMETER, "3306")
                    .trim()
                    .parse()
                    .unwrap_or(3306),
            )
            .user(Some(descriptor.parameter(USERNAME_PARAMETER, "")))
            .pass((!password.is_empty()).then_some(password))
            .db_name((!database.is_empty()).then_some(database))
            // Never swap the TCP connection for a local socket behind the user's back: the form
            // names a host and a port, and TLS is negotiated on that.
            .prefer_socket(false)
            .tcp_connect_timeout(Some(HANDSHAKE_TIMEOUT))
            // Bounds the handshake too: a port that accepts TCP and never greets (an HTTPS
            // port, a tunnel whose far end is down) would otherwise hang the attempt forever.
            // `connect_live` lifts both once the connection is up.
            .read_timeout(Some(HANDSHAKE_TIMEOUT))
            .write_timeout(Some(HANDSHAKE_TIMEOUT))
            .connect_attrs(Some(attributes))
            .ssl_opts(ssl)
            // Affected rows count the rows a statement matched, not only those it changed:
            // an UPDATE that rewrites a row with its own values
            // still says 1, so the grid's save does not mistake it for a lost row.
            //
            // Session-state tracking: every OK packet says when a tracked session variable
            // changed (see `connect_live`), so the dialect follows a `SET time_zone` run inside a
            // stored procedure as well as one typed in the editor.
            .additional_capabilities(
                mysql::consts::CapabilityFlags::CLIENT_FOUND_ROWS
                    | mysql::consts::CapabilityFlags::CLIENT_SESSION_TRACK,
            )
            .into()
    }

    fn open(descriptor: &ConnectionDescriptor) -> GgsResult<(Conn, Opts)> {
        let mode = SslMode::parse(&descriptor.parameter(SSL_MODE_PARAMETER, "Preferred"));
        let opts = Self::build_opts(descriptor, with_tls_files(mode.ssl_opts(), descriptor));
        match connect_live(opts.clone()) {
            Ok(conn) => Ok((conn, opts)),
            // Preferred means "encrypt when the server can": a server without TLS is still
            // reached, in the clear.
            Err(mysql::Error::DriverError(DriverError::TlsNotSupported))
                if mode == SslMode::Preferred =>
            {
                let plain = Self::build_opts(descriptor, None);
                let conn = connect_live(plain.clone()).map_err(map_error)?;
                Ok((conn, plain))
            }
            Err(error) => Err(map_error(error)),
        }
    }
}

/// How long reaching the server and its handshake may take.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Opens a session whose handshake is bounded by the options' timeouts, then lifts them: queries
/// are bounded only by the command timeout (a server-side kill), never by the socket.
pub(crate) fn connect_live(opts: Opts) -> mysql::Result<Conn> {
    let mut conn = Conn::new(opts)?;
    conn.set_timeouts(None, None)?;
    // The variables the dialect is read from are tracked, so the server reports their changes
    // in the OK packet of whatever statement made them. A server without session-state tracking
    // (before MySQL 5.7 / MariaDB 10.2) refuses the SET: the statement-text rule still applies.
    if let Err(e) = mysql::prelude::Queryable::query_drop(&mut conn, TRACK_DIALECT_VARIABLES) {
        tracing::debug!(target: "gogosql_mysql", "session-state tracking unavailable: {e}");
    }
    // The SET reports itself; the dialect is read after connecting anyway.
    conn.take_session_variables_changed();
    Ok(conn)
}

/// Asks the server to report changes of the session variables the dialect depends on.
pub(crate) const TRACK_DIALECT_VARIABLES: &str =
    "SET SESSION session_track_system_variables = 'time_zone,sql_mode'";

/// Whether a server banner or product name is MariaDB's.
pub fn is_mariadb(server: &ServerInfo) -> bool {
    server.product_name.eq_ignore_ascii_case("MariaDB")
        || server
            .server_version
            .to_ascii_lowercase()
            .contains("mariadb")
}

impl DatabaseProvider for MySqlProvider {
    fn id(&self) -> ProviderId {
        ProviderId::new(PROVIDER_KEY)
    }

    /// The databases are the tree's root schemas: without "Show all databases" a connection
    /// that names a database lists that one only (see [`Self::explorer_roots`]).
    fn can_show_all_databases(&self) -> bool {
        true
    }

    fn explorer_roots(
        &self,
        roots: Vec<gogosql_abstractions::MetadataNode>,
        descriptor: &ConnectionDescriptor,
    ) -> Vec<gogosql_abstractions::MetadataNode> {
        catalog::own_database_roots(roots, descriptor)
    }

    fn display_name_key(&self) -> &'static str {
        "Provider_MySql"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::SCHEMAS
            | ProviderCapabilities::MULTIPLE_DATABASES
            | ProviderCapabilities::STORED_PROCEDURES
            | ProviderCapabilities::FUNCTIONS
            | ProviderCapabilities::TRIGGERS
            | ProviderCapabilities::VIEWS
            | ProviderCapabilities::USERS
            | ProviderCapabilities::ROLES
            | ProviderCapabilities::FOREIGN_KEYS
            | ProviderCapabilities::TRANSACTIONS
            | ProviderCapabilities::MULTIPLE_RESULT_SETS
            | ProviderCapabilities::CANCEL_QUERY
            | ProviderCapabilities::EXECUTION_PLAN
            | ProviderCapabilities::BULK_COPY
    }

    fn dialect(&self) -> Arc<dyn Dialect> {
        MySqlDialect::instance()
    }

    fn connection_parameters(&self) -> Vec<ConnectionParameter> {
        vec![
            ConnectionParameter::new(HOST_PARAMETER, "Connection_Host")
                .required()
                .default("localhost"),
            ConnectionParameter::new(PORT_PARAMETER, "Connection_Port")
                .kind(ConnectionParameterKind::Number)
                .default("3306"),
            ConnectionParameter::new(DATABASE_PARAMETER, "Connection_Database"),
            ConnectionParameter::new(USERNAME_PARAMETER, "Connection_Username")
                .required()
                .default("root"),
            ConnectionParameter::new(PASSWORD_PARAMETER, "Connection_Password")
                .kind(ConnectionParameterKind::Password),
            ConnectionParameter::new(SSL_MODE_PARAMETER, "Connection_SslMode")
                .choices(
                    &["Preferred", "Required", "None", "VerifyCA", "VerifyFull"],
                    &[
                        "Connection_Tls_Prefer",
                        "Connection_Tls_Require",
                        "Connection_Tls_Disable",
                        "Connection_Tls_VerifyCA",
                        "Connection_Tls_VerifyFull",
                    ],
                )
                .default("Preferred"),
        ]
    }

    fn import_connection_string(
        &self,
        text: &str,
    ) -> gogosql_abstractions::GgsResult<gogosql_abstractions::ImportedConnection> {
        import::import(text)
    }

    fn describe_connection(&self, descriptor: &ConnectionDescriptor) -> String {
        format!(
            "Server={};Port={};Database={};User ID={};SSL Mode={:?};Application Name=GoGoSql;Pooling=false",
            descriptor.parameter(HOST_PARAMETER, "localhost"),
            descriptor.parameter(PORT_PARAMETER, "3306"),
            descriptor.parameter(DATABASE_PARAMETER, ""),
            descriptor.parameter(USERNAME_PARAMETER, ""),
            SslMode::parse(&descriptor.parameter(SSL_MODE_PARAMETER, "Preferred")),
        )
    }

    fn connect(
        &self,
        descriptor: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<Box<dyn DriverConnection>> {
        cancel.check()?;
        let (conn, opts) = Self::open(descriptor)?;
        cancel.check()?;
        Ok(Box::new(MySqlConnection::new(conn, opts)))
    }

    fn dialect_for_server(&self, server: &ServerInfo) -> Arc<dyn Dialect> {
        MySqlDialect::for_server(is_mariadb(server), true)
    }

    /// A server configured with NO_BACKSLASH_ESCAPES reads a backslash literally; escaping and
    /// splitting the MySQL way there corrupted every value holding one.
    fn dialect_for_connection(
        &self,
        server: &ServerInfo,
        connection: &mut dyn DriverConnection,
        limits: gogosql_data::provider::PlanLimits<'_>,
    ) -> gogosql_abstractions::GgsResult<Arc<dyn Dialect>> {
        // One round trip: the mode (backslash escapes) and the time zone (zoned values outside
        // the TIMESTAMP range), within the session's cancel and timeout.
        let row = limits
            .query(
                connection,
                "SELECT @@SESSION.sql_mode, @@session.time_zone, @@system_time_zone",
            )?
            .1
            .into_iter()
            .next()
            .unwrap_or_default();
        let text = |i: usize| row.get(i).and_then(|v| v.to_invariant_string());
        let no_backslash =
            text(0).is_some_and(|m| m.to_ascii_uppercase().contains("NO_BACKSLASH_ESCAPES"));
        let zone = text(1)
            .map(|session| dialect::SessionZone::parse(&session, &text(2).unwrap_or_default()))
            .unwrap_or_default();
        Ok(MySqlDialect::for_session(
            is_mariadb(server),
            !no_backslash,
            zone,
            &server.server_version,
        ))
    }

    /// `SET sql_mode` and `SET time_zone` (in any of their spellings: `SESSION`, `@@`, several
    /// assignments in one SET) change what the dialect was read from.
    fn statement_changes_dialect(&self, sql: &str) -> bool {
        changes_dialect(sql)
    }

    fn catalog(&self) -> Arc<dyn CatalogReader> {
        self.catalog.clone()
    }

    fn scripter(&self) -> Arc<dyn ObjectScripter> {
        self.scripter.clone()
    }

    fn plan_reader(&self) -> Option<Arc<dyn PlanReader>> {
        Some(self.plan_reader.clone())
    }

    /// The session's transactions become read-only, so the server refuses a write the statement
    /// text did not reveal, such as one inside a stored procedure.
    fn apply_read_only(&self, connection: &mut dyn DriverConnection) -> GgsResult<()> {
        connection
            .execute("SET SESSION TRANSACTION READ ONLY", &[])
            .map(|_| ())
    }

    fn activity_query(&self) -> Option<&'static str> {
        Some(
            "SELECT id, user, host, db, command, time, state, info \
             FROM information_schema.processlist ORDER BY id",
        )
    }

    fn kill_session_sql(&self, session_id: &str) -> Option<String> {
        let id = session_id.trim();
        // The id goes into the statement text, so only a connection number is accepted.
        (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            .then(|| format!("KILL CONNECTION {id}"))
    }

    fn exception_translators(&self) -> Vec<Arc<dyn ExceptionTranslator>> {
        vec![errors::translator()]
    }
}

#[cfg(test)]
mod tests;

/// Whether a statement is a `SET` that assigns `sql_mode` or `time_zone`.
pub fn changes_dialect(sql: &str) -> bool {
    let text = sql.trim_start();
    let Some(head) = text.get(..3) else {
        return false;
    };
    if !head.eq_ignore_ascii_case("SET")
        || text[3..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    lower.contains("time_zone") || lower.contains("sql_mode")
}
