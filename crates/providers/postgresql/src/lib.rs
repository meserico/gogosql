//! GoGoSql provider for PostgreSQL.
//!
//! Abstract Factory: [`PostgreSqlProvider`] produces the engine's family — dialect, driver
//! connection (an Adapter over the `postgres` crate), catalogue reader, scripter and plan reader.

pub mod catalog;
pub mod ddl;
pub mod dialect;
pub mod driver;
pub mod errors;
pub mod listener;
pub mod params;
pub mod plan;
pub mod scripter;
pub mod util;
pub mod value;

pub use dialect::{PROVIDER_KEY, PostgreSqlDialect};

use catalog::PostgreSqlCatalog;
use driver::{PgConnection, map_error};
use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ConnectionParameter, ConnectionParameterKind,
    ExceptionTranslator, GgsError, GgsResult, ProviderCapabilities, ProviderId,
};
use gogosql_data::{CatalogReader, DatabaseProvider, DriverConnection, ObjectScripter, PlanReader};
use gogosql_sql::Dialect;
use parking_lot::Mutex;
use plan::PostgreSqlPlanReader;
use postgres_native_tls::MakeTlsConnector;
use scripter::PostgreSqlScripter;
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
    Arc::new(PostgreSqlProvider::new())
}

/// The TLS modes of the connection form, named as Npgsql named them so saved connections keep
/// their meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SslMode {
    Prefer,
    Require,
    Disable,
    /// Encrypt and check the certificate chain, but not the host name.
    VerifyCa,
    /// Encrypt and check both the chain and that it was issued for this host.
    VerifyFull,
}

impl SslMode {
    /// Reads the saved value; anything unknown keeps the default, `Prefer`.
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "require" => Self::Require,
            "disable" => Self::Disable,
            "verifyca" | "verify-ca" => Self::VerifyCa,
            "verifyfull" | "verify-full" => Self::VerifyFull,
            _ => Self::Prefer,
        }
    }

    fn wire_mode(self) -> postgres::config::SslMode {
        match self {
            Self::Disable => postgres::config::SslMode::Disable,
            Self::Prefer => postgres::config::SslMode::Prefer,
            Self::Require | Self::VerifyCa | Self::VerifyFull => postgres::config::SslMode::Require,
        }
    }
}

/// Builds the TLS connector a mode needs. Prefer and Require encrypt without judging the
/// certificate, exactly as libpq's `sslmode=require` does: they protect against eavesdropping,
/// not against a man in the middle. VerifyCa checks the chain against the system roots and
/// VerifyFull also the host name; only those two authenticate the server.
pub fn tls_connector(mode: SslMode) -> GgsResult<MakeTlsConnector> {
    let mut builder = native_tls::TlsConnector::builder();
    match mode {
        SslMode::Prefer | SslMode::Require | SslMode::Disable => {
            builder
                .danger_accept_invalid_certs(true)
                .danger_accept_invalid_hostnames(true);
        }
        SslMode::VerifyCa => {
            builder.danger_accept_invalid_hostnames(true);
        }
        SslMode::VerifyFull => {}
    }
    let connector = builder
        .build()
        .map_err(|e| GgsError::other(format!("TLS could not be initialized: {e}")))?;
    Ok(MakeTlsConnector::new(connector))
}

/// [`tls_connector`] plus the connection's TLS files: a CA certificate the server's chain must
/// lead to (added to the system roots), and a client certificate and key (PEM) to present.
pub fn tls_connector_for(
    mode: SslMode,
    descriptor: &ConnectionDescriptor,
) -> GgsResult<MakeTlsConnector> {
    use gogosql_abstractions::connection_options::{SSL_CA_FILE, SSL_CERT_FILE, SSL_KEY_FILE};
    let ca = descriptor.parameter(SSL_CA_FILE, "");
    let cert = descriptor.parameter(SSL_CERT_FILE, "");
    let key = descriptor.parameter(SSL_KEY_FILE, "");
    if ca.trim().is_empty() && cert.trim().is_empty() {
        return tls_connector(mode);
    }
    let read = |path: &str| {
        std::fs::read(path.trim())
            .map_err(|e| GgsError::other(format!("The TLS file {path} could not be read: {e}")))
    };
    let mut builder = native_tls::TlsConnector::builder();
    match mode {
        SslMode::Prefer | SslMode::Require | SslMode::Disable => {
            builder
                .danger_accept_invalid_certs(true)
                .danger_accept_invalid_hostnames(true);
        }
        SslMode::VerifyCa => {
            builder.danger_accept_invalid_hostnames(true);
        }
        SslMode::VerifyFull => {}
    }
    if !ca.trim().is_empty() {
        let certificate = native_tls::Certificate::from_pem(&read(&ca)?)
            .map_err(|e| GgsError::other(format!("The CA certificate is not valid PEM: {e}")))?;
        builder.add_root_certificate(certificate);
    }
    if !cert.trim().is_empty() {
        let identity =
            native_tls::Identity::from_pkcs8(&read(&cert)?, &read(&key)?).map_err(|e| {
                GgsError::other(format!(
                    "The client certificate or key is not valid PEM: {e}"
                ))
            })?;
        builder.identity(identity);
    }
    let connector = builder
        .build()
        .map_err(|e| GgsError::other(format!("TLS could not be initialized: {e}")))?;
    Ok(MakeTlsConnector::new(connector))
}

pub struct PostgreSqlProvider {
    dialect: Arc<PostgreSqlDialect>,
    catalog: Arc<PostgreSqlCatalog>,
    scripter: Arc<PostgreSqlScripter>,
    plan_reader: Arc<PostgreSqlPlanReader>,
}

impl Default for PostgreSqlProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl PostgreSqlProvider {
    pub fn new() -> Self {
        Self {
            dialect: PostgreSqlDialect::instance(),
            catalog: Arc::new(PostgreSqlCatalog),
            scripter: Arc::new(PostgreSqlScripter),
            plan_reader: Arc::new(PostgreSqlPlanReader),
        }
    }

    /// The driver configuration a descriptor describes (without TLS, which `connect` adds).
    pub fn build_config(descriptor: &ConnectionDescriptor) -> postgres::Config {
        let mut config = postgres::Config::new();
        config
            .host(&descriptor.parameter(HOST_PARAMETER, "localhost"))
            .port(
                descriptor
                    .parameter(PORT_PARAMETER, "5432")
                    .trim()
                    .parse()
                    .unwrap_or(5432),
            )
            .dbname(&descriptor.parameter(DATABASE_PARAMETER, "postgres"))
            .user(&descriptor.parameter(USERNAME_PARAMETER, ""))
            .application_name("GoGoSql")
            .connect_timeout(Duration::from_secs(15))
            .ssl_mode(
                SslMode::parse(&descriptor.parameter(SSL_MODE_PARAMETER, "Prefer")).wire_mode(),
            );
        let password = descriptor.parameter(PASSWORD_PARAMETER, "");
        if !password.is_empty() {
            config.password(&password);
        }
        if descriptor.is_read_only {
            // Every transaction the session starts is read-only, so the server itself refuses a
            // write — including one hidden inside a function or a data-modifying CTE, which no
            // reading of the statement text could catch. A statement that would lift the setting
            // (BEGIN READ WRITE, SET default_transaction_read_only, …) is refused by the driver.
            config.options("-c default_transaction_read_only=on");
        }
        config
    }
}

impl DatabaseProvider for PostgreSqlProvider {
    fn id(&self) -> ProviderId {
        ProviderId::new(PROVIDER_KEY)
    }

    fn display_name_key(&self) -> &'static str {
        "Provider_PostgreSql"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::SCHEMAS
            | ProviderCapabilities::MULTIPLE_DATABASES
            | ProviderCapabilities::STORED_PROCEDURES
            | ProviderCapabilities::FUNCTIONS
            | ProviderCapabilities::TRIGGERS
            | ProviderCapabilities::VIEWS
            | ProviderCapabilities::MATERIALIZED_VIEWS
            | ProviderCapabilities::SEQUENCES
            | ProviderCapabilities::USERS
            | ProviderCapabilities::ROLES
            | ProviderCapabilities::FOREIGN_KEYS
            | ProviderCapabilities::TRANSACTIONS
            | ProviderCapabilities::TRANSACTIONAL_DDL
            | ProviderCapabilities::CANCEL_QUERY
            | ProviderCapabilities::EXECUTION_PLAN
            | ProviderCapabilities::BULK_COPY
            | ProviderCapabilities::SERVER_MESSAGES
    }

    fn dialect(&self) -> Arc<dyn Dialect> {
        self.dialect.clone()
    }

    fn connection_parameters(&self) -> Vec<ConnectionParameter> {
        vec![
            ConnectionParameter::new(HOST_PARAMETER, "Connection_Host")
                .required()
                .default("localhost"),
            ConnectionParameter::new(PORT_PARAMETER, "Connection_Port")
                .kind(ConnectionParameterKind::Number)
                .default("5432"),
            ConnectionParameter::new(DATABASE_PARAMETER, "Connection_Database")
                .required()
                .default("postgres"),
            ConnectionParameter::new(USERNAME_PARAMETER, "Connection_Username")
                .required()
                .default("postgres"),
            ConnectionParameter::new(PASSWORD_PARAMETER, "Connection_Password")
                .kind(ConnectionParameterKind::Password),
            ConnectionParameter::new(SSL_MODE_PARAMETER, "Connection_SslMode")
                .choices(
                    &["Prefer", "Require", "Disable", "VerifyCA", "VerifyFull"],
                    &[
                        "Connection_Tls_Prefer",
                        "Connection_Tls_Require",
                        "Connection_Tls_Disable",
                        "Connection_Tls_VerifyCA",
                        "Connection_Tls_VerifyFull",
                    ],
                )
                .default("Prefer"),
        ]
    }

    fn describe_connection(&self, descriptor: &ConnectionDescriptor) -> String {
        let mut text = format!(
            "Host={};Port={};Database={};Username={};SSL Mode={:?};Application Name=GoGoSql;Pooling=false",
            descriptor.parameter(HOST_PARAMETER, "localhost"),
            descriptor.parameter(PORT_PARAMETER, "5432"),
            descriptor.parameter(DATABASE_PARAMETER, "postgres"),
            descriptor.parameter(USERNAME_PARAMETER, ""),
            SslMode::parse(&descriptor.parameter(SSL_MODE_PARAMETER, "Prefer")),
        );
        if descriptor.is_read_only {
            text.push_str(";Options=-c default_transaction_read_only=on");
        }
        text
    }

    fn connect(
        &self,
        descriptor: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<Box<dyn DriverConnection>> {
        cancel.check()?;
        let mode = SslMode::parse(&descriptor.parameter(SSL_MODE_PARAMETER, "Prefer"));
        let tls = tls_connector_for(mode, descriptor)?;
        let notices = Arc::new(Mutex::new(Vec::new()));
        let mut config = Self::build_config(descriptor);
        let sink = notices.clone();
        config.notice_callback(move |notice| {
            sink.lock()
                .push(format!("{}: {}", notice.severity(), notice.message()));
        });
        let client = config
            .connect(tls.clone())
            .map_err(|e| map_error(&e, None))?;
        cancel.check()?;
        Ok(Box::new(PgConnection::new(
            client,
            notices,
            tls,
            descriptor.is_read_only,
        )))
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

    fn apply_read_only(&self, connection: &mut dyn DriverConnection) -> GgsResult<()> {
        // Already set at connect through the startup options; repeated here so a connection
        // opened some other way is read-only as well.
        connection
            .execute("SET default_transaction_read_only = on", &[])
            .map(|_| ())
    }

    fn activity_query(&self) -> Option<&'static str> {
        Some(
            "SELECT pid, usename AS user_name, datname AS database_name, application_name, \
                    client_addr::text AS client_address, state, backend_start, xact_start, query_start, \
                    wait_event_type, wait_event, query \
             FROM pg_catalog.pg_stat_activity \
             WHERE backend_type = 'client backend' \
             ORDER BY backend_start",
        )
    }

    fn kill_session_sql(&self, session_id: &str) -> Option<String> {
        let id = session_id.trim();
        // The id goes into the statement text, so only a process number is accepted.
        (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            .then(|| format!("SELECT pg_terminate_backend({id})"))
    }

    fn exception_translators(&self) -> Vec<Arc<dyn ExceptionTranslator>> {
        vec![errors::translator()]
    }
}

#[cfg(test)]
mod tests;
