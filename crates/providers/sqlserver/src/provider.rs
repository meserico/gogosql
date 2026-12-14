//! The SQL Server engine: Abstract Factory for its dialect,
//! driver connection, catalogue reader, scripter and plan reader.

use crate::catalog::SqlServerCatalog;
use crate::credentials::AccessToken;
use crate::dialect::{PROVIDER_KEY, SqlServerDialect};
use crate::driver::{SqlServerConnection, configuration_error};
use crate::plan::SqlServerPlanReader;
use crate::scripter::SqlServerScripter;
use gogosql_abstractions::connection_options::{
    SSL_CERT_FILE, SSL_KEY_FILE, SSL_KEY_PASSWORD, SSL_SERVER_FINGERPRINT,
};
use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ConnectionParameter, ConnectionParameterKind,
    ExceptionTranslator, GgsResult, ImportedConnection, ProviderCapabilities, ProviderId,
};
use gogosql_data::{
    CatalogReader, DatabaseProvider, DbExceptionTranslator, DriverConnection, ObjectScripter,
    PlanReader,
};
use gogosql_sql::Dialect;
use std::sync::Arc;
use tiberius::{AuthMethod, Config, EncryptionLevel};

pub const HOST_PARAMETER: &str = "Host";
pub const PORT_PARAMETER: &str = "Port";
pub const DATABASE_PARAMETER: &str = "Database";
pub const AUTHENTICATION_PARAMETER: &str = "Authentication";
pub const USERNAME_PARAMETER: &str = "Username";
pub const PASSWORD_PARAMETER: &str = "Password";
pub const TRUST_CERTIFICATE_PARAMETER: &str = "TrustServerCertificate";
/// Encryption on or off. Always encrypting is what a server without a certificate cannot do;
/// the switch makes that choice visible instead of implicit.
pub const ENCRYPT_PARAMETER: &str = "Encrypt";
/// The value selecting SQL Server authentication.
pub const SQL_PASSWORD_AUTHENTICATION: &str = "SqlPassword";
/// The value selecting integrated Windows authentication.
pub const INTEGRATED_AUTHENTICATION: &str = "Integrated";
/// The value selecting a Microsoft Entra ID service principal signed in with a certificate
/// (Azure SQL's certificate login).
pub const ENTRA_CERTIFICATE_AUTHENTICATION: &str = "EntraCertificate";
pub const TENANT_PARAMETER: &str = "TenantId";
pub const CLIENT_ID_PARAMETER: &str = "ClientId";
/// The service principal's certificate and key: PEM, or `.pfx`/`.p12` with its password.
pub const ENTRA_CERTIFICATE_PARAMETER: &str = "EntraCertificateFile";
pub const ENTRA_CERTIFICATE_PASSWORD_PARAMETER: &str = "EntraCertificatePassword";
pub const ENTRA_AUTHORITY_PARAMETER: &str = "EntraAuthority";
const ENTRA_ONLY: &[&str] = &[ENTRA_CERTIFICATE_AUTHENTICATION];

/// The application name the server sees in its session list.
pub const APPLICATION_NAME: &str = "GoGoSql";

#[derive(Debug, Default)]
pub struct SqlServerProvider;

/// Where to connect, decided from the form: kept apart from tiberius' `Config` so it can be
/// tested and described without one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub instance: Option<String>,
    pub port: Option<u16>,
    pub database: String,
    pub integrated: bool,
    /// Entra ID service principal with a certificate, when chosen.
    pub entra: Option<EntraCertificate>,
    pub username: String,
    pub password: String,
    pub trust_certificate: bool,
    /// A CA file (PEM or DER) the server's certificate must chain to; when set it replaces
    /// `trust_certificate` (tiberius takes one or the other, and panics if given both).
    pub ca_file: Option<String>,
    pub encrypt: bool,
    pub read_only_intent: bool,
    /// TLS client certificate (PEM or `.pfx`/`.p12`), its key file and password.
    pub client_cert_file: Option<String>,
    pub client_key_file: String,
    pub client_key_password: String,
    /// SHA-256 fingerprint the server's certificate must have; replaces the trust settings.
    pub server_fingerprint: Option<[u8; 32]>,
}

/// Entra ID service-principal sign-in with a certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntraCertificate {
    pub tenant: String,
    pub client_id: String,
    pub certificate_file: String,
    pub password: String,
    pub authority: String,
}

impl EntraCertificate {
    /// Signs the service principal in and returns the Azure SQL access token.
    pub fn acquire_token(&self, cancel: &CancellationToken) -> GgsResult<AccessToken> {
        let identity =
            crate::credentials::load_identity(&self.certificate_file, "", &self.password)?;
        crate::credentials::acquire_token(
            &identity,
            &self.authority,
            &self.tenant,
            &self.client_id,
            cancel,
        )
    }
}

/// A token younger than its expiry by less than this is renewed before a login.
const TOKEN_RENEWAL_MARGIN: std::time::Duration = std::time::Duration::from_secs(300);

/// **Proxy** (GoF): stands in front of Entra's token endpoint for one connection. Every login
/// (the first and each transparent reconnect after Stop or a timeout) asks it for a token; it
/// hands back the cached one while it is fresh and signs in again when it is about to expire.
#[derive(Debug)]
pub struct EntraSignIn {
    certificate: EntraCertificate,
    token: Option<AccessToken>,
}

impl EntraSignIn {
    pub fn new(certificate: EntraCertificate) -> Self {
        Self {
            certificate,
            token: None,
        }
    }

    /// A token valid for a login now, renewed first when needed.
    pub fn token(&mut self, cancel: &CancellationToken) -> GgsResult<&str> {
        self.token_with(cancel, std::time::Instant::now(), |c, cancel| {
            c.acquire_token(cancel)
        })
    }

    fn token_with(
        &mut self,
        cancel: &CancellationToken,
        now: std::time::Instant,
        acquire: impl FnOnce(&EntraCertificate, &CancellationToken) -> GgsResult<AccessToken>,
    ) -> GgsResult<&str> {
        let fresh = self
            .token
            .as_ref()
            .is_some_and(|t| t.fresh_at(now, TOKEN_RENEWAL_MARGIN));
        if !fresh {
            self.token = Some(acquire(&self.certificate, cancel)?);
        }
        Ok(self.token.as_ref().map_or("", |t| t.token.as_str()))
    }
}

fn is_false(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("False")
}

impl Endpoint {
    pub fn from_descriptor(descriptor: &ConnectionDescriptor) -> GgsResult<Self> {
        let host = descriptor.parameter(HOST_PARAMETER, "localhost");
        let port = descriptor.parameter(PORT_PARAMETER, "").trim().to_string();

        // A named instance (SERVER\SQLEXPRESS) is found through the browser service, which a port
        // bypasses: "host,1433" reached the default instance instead. The port is used only when
        // one is given, and for a named instance only when it is not the default.
        let (server, instance) = match host.split_once('\\') {
            Some((server, instance)) => (server.to_string(), Some(instance.to_string())),
            None => (host.clone(), None),
        };
        let use_port = !port.is_empty() && !(instance.is_some() && port == "1433");
        let port = if use_port {
            Some(
                port.parse::<u16>()
                    .map_err(|_| configuration_error(format!("'{port}' is not a port number.")))?,
            )
        } else {
            None
        };
        let server = if server == "." || server.eq_ignore_ascii_case("(local)") {
            "localhost".to_string()
        } else {
            server
        };

        let endpoint = Self {
            host: server,
            // With a port the instance is reached directly, so the browser is not asked.
            instance: if use_port { None } else { instance },
            port,
            database: descriptor.parameter(DATABASE_PARAMETER, "master"),
            integrated: descriptor
                .parameter(AUTHENTICATION_PARAMETER, SQL_PASSWORD_AUTHENTICATION)
                .eq_ignore_ascii_case(INTEGRATED_AUTHENTICATION),
            entra: descriptor
                .parameter(AUTHENTICATION_PARAMETER, SQL_PASSWORD_AUTHENTICATION)
                .eq_ignore_ascii_case(ENTRA_CERTIFICATE_AUTHENTICATION)
                .then(|| EntraCertificate {
                    tenant: descriptor
                        .parameter(TENANT_PARAMETER, "")
                        .trim()
                        .to_string(),
                    client_id: descriptor
                        .parameter(CLIENT_ID_PARAMETER, "")
                        .trim()
                        .to_string(),
                    certificate_file: descriptor
                        .parameter(ENTRA_CERTIFICATE_PARAMETER, "")
                        .trim()
                        .to_string(),
                    password: descriptor.parameter(ENTRA_CERTIFICATE_PASSWORD_PARAMETER, ""),
                    authority: Some(descriptor.parameter(ENTRA_AUTHORITY_PARAMETER, ""))
                        .map(|a| a.trim().to_string())
                        .filter(|a| !a.is_empty())
                        .unwrap_or_else(|| crate::credentials::DEFAULT_AUTHORITY.to_string()),
                }),
            username: descriptor.parameter(USERNAME_PARAMETER, ""),
            password: descriptor.parameter(PASSWORD_PARAMETER, ""),
            trust_certificate: !is_false(
                &descriptor.parameter(TRUST_CERTIFICATE_PARAMETER, "True"),
            ),
            ca_file: Some(
                descriptor
                    .parameter(gogosql_abstractions::connection_options::SSL_CA_FILE, "")
                    .trim()
                    .to_string(),
            )
            .filter(|ca| !ca.is_empty()),
            encrypt: !is_false(&descriptor.parameter(ENCRYPT_PARAMETER, "True")),
            // The read-only tag is a safety guard, so it is pushed down to the connection itself
            // where the engine can enforce it rather than relying on the UI to remember.
            read_only_intent: descriptor.is_read_only,
            client_cert_file: Some(descriptor.parameter(SSL_CERT_FILE, "").trim().to_string())
                .filter(|f| !f.is_empty()),
            client_key_file: descriptor.parameter(SSL_KEY_FILE, "").trim().to_string(),
            client_key_password: descriptor.parameter(SSL_KEY_PASSWORD, ""),
            server_fingerprint: match descriptor.parameter(SSL_SERVER_FINGERPRINT, "").trim() {
                "" => None,
                text => Some(crate::credentials::parse_fingerprint(text)?),
            },
        };
        if let Some(entra) = &endpoint.entra {
            crate::credentials::checked_authority(&entra.authority)?;
        }
        Ok(endpoint)
    }

    /// `host[\instance][,port]`, the usual SQL Server data-source form.
    pub fn data_source(&self) -> String {
        let mut source = self.host.clone();
        if let Some(instance) = &self.instance {
            source.push('\\');
            source.push_str(instance);
        }
        if let Some(port) = self.port {
            source.push_str(&format!(",{port}"));
        }
        source
    }

    /// A connection string without the password, with the usual SQL Server keywords, for diagnostics.
    pub fn describe(&self) -> String {
        let mut parts = vec![
            format!("Data Source={}", self.data_source()),
            format!("Initial Catalog={}", self.database),
            format!("Application Name={APPLICATION_NAME}"),
        ];
        if let Some(entra) = &self.entra {
            parts.push("Authentication=ActiveDirectoryServicePrincipal".into());
            parts.push(format!("User ID={}", entra.client_id));
            parts.push(format!("Tenant={}", entra.tenant));
            parts.push(format!("Certificate={}", entra.certificate_file));
        } else if self.integrated {
            parts.push("Integrated Security=True".into());
        } else {
            parts.push(format!("User ID={}", self.username));
        }
        parts.push(format!(
            "Encrypt={}",
            if self.encrypt { "True" } else { "False" }
        ));
        if let Some(fp) = &self.server_fingerprint {
            parts.push(format!(
                "Server Certificate SHA256={}",
                crate::credentials::format_fingerprint(fp)
            ));
        }
        if let Some(cert) = &self.client_cert_file {
            parts.push(format!("Client Certificate={cert}"));
        }
        match &self.ca_file {
            Some(ca) => parts.push(format!("Certificate Authority={ca}")),
            None => parts.push(format!(
                "Trust Server Certificate={}",
                if self.trust_certificate {
                    "True"
                } else {
                    "False"
                }
            )),
        }
        if self.read_only_intent {
            parts.push("Application Intent=ReadOnly".into());
        }
        parts.join(";")
    }

    pub fn config(&self) -> GgsResult<Config> {
        let mut config = Config::new();
        config.host(&self.host);
        if let Some(port) = self.port {
            config.port(port);
        }
        if let Some(instance) = &self.instance {
            config.instance_name(instance);
        }
        config.database(&self.database);
        config.application_name(APPLICATION_NAME);
        config.encryption(if self.encrypt {
            EncryptionLevel::Required
        } else {
            EncryptionLevel::Off
        });
        match &self.ca_file {
            Some(ca) => {
                if !std::path::Path::new(ca).is_file() {
                    return Err(configuration_error(format!(
                        "The CA file '{ca}' does not exist."
                    )));
                }
                config.trust_cert_ca(ca);
            }
            None if self.trust_certificate => config.trust_cert(),
            None => {}
        }
        if let Some(fp) = self.server_fingerprint {
            config.server_certificate_check(crate::credentials::pin_check(fp));
        }
        if let Some(cert) = &self.client_cert_file {
            let identity = crate::credentials::load_identity(
                cert,
                &self.client_key_file,
                &self.client_key_password,
            )?;
            config.client_certificate(identity.chain, identity.key.der().to_vec());
        }
        config.readonly(self.read_only_intent);
        if self.entra.is_some() {
            // The token is fetched at connect time (see `connect`); `config` stays offline.
            config.authentication(AuthMethod::None);
        } else if self.integrated {
            config.authentication(integrated_auth()?);
        } else {
            config.authentication(AuthMethod::sql_server(&self.username, &self.password));
        }
        Ok(config)
    }
}

#[cfg(windows)]
fn integrated_auth() -> GgsResult<AuthMethod> {
    Ok(AuthMethod::Integrated)
}

#[cfg(not(windows))]
fn integrated_auth() -> GgsResult<AuthMethod> {
    // Kerberos on Linux and macOS would need the system's GSSAPI library at build time; the
    // Windows login (SSPI) needs Windows.
    Err(configuration_error(
        "Integrated authentication is available on Windows only; use a SQL Server login.",
    ))
}

/// Remediation hints by SQL Server error number.
fn remediation(_sql_state: Option<&str>, engine_code: Option<&str>) -> Vec<&'static str> {
    match engine_code {
        Some("208") => vec!["Remediation_CheckObjectName"],
        Some("207") => vec!["Remediation_CheckColumnName"],
        Some("18456") => vec!["Remediation_CheckCredentials"],
        Some("4060") => vec!["Remediation_CheckDatabaseName"],
        _ => Vec::new(),
    }
}

/// The sessions of the server, the activity monitor's list. The first column is the session id
/// `kill_session_sql` takes.
pub const ACTIVITY_QUERY: &str = "SELECT s.session_id, s.login_name, s.host_name, s.program_name, DB_NAME(s.database_id) AS database_name, \
s.status, r.status AS request_status, r.command, r.wait_type, r.blocking_session_id, \
r.cpu_time, r.total_elapsed_time, s.login_time, s.last_request_start_time, \
SUBSTRING(t.text, 1, 4000) AS current_statement \
FROM sys.dm_exec_sessions s \
LEFT JOIN sys.dm_exec_requests r ON r.session_id = s.session_id \
OUTER APPLY sys.dm_exec_sql_text(r.sql_handle) t \
WHERE s.is_user_process = 1 \
ORDER BY s.session_id";

impl DatabaseProvider for SqlServerProvider {
    fn id(&self) -> ProviderId {
        ProviderId::new(PROVIDER_KEY)
    }

    fn display_name_key(&self) -> &'static str {
        "Provider_SqlServer"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::SCHEMAS
            | ProviderCapabilities::MULTIPLE_DATABASES
            | ProviderCapabilities::STORED_PROCEDURES
            | ProviderCapabilities::FUNCTIONS
            | ProviderCapabilities::TRIGGERS
            | ProviderCapabilities::VIEWS
            | ProviderCapabilities::SEQUENCES
            | ProviderCapabilities::USERS
            | ProviderCapabilities::ROLES
            | ProviderCapabilities::FOREIGN_KEYS
            | ProviderCapabilities::TRANSACTIONS
            | ProviderCapabilities::TRANSACTIONAL_DDL
            | ProviderCapabilities::MULTIPLE_RESULT_SETS
            | ProviderCapabilities::CANCEL_QUERY
            | ProviderCapabilities::EXECUTION_PLAN
            | ProviderCapabilities::BULK_COPY
            | ProviderCapabilities::SERVER_MESSAGES
    }

    fn dialect(&self) -> Arc<dyn Dialect> {
        SqlServerDialect::instance()
    }

    fn connection_parameters(&self) -> Vec<ConnectionParameter> {
        vec![
            ConnectionParameter::new(HOST_PARAMETER, "Connection_Host")
                .required()
                .default("localhost"),
            ConnectionParameter::new(PORT_PARAMETER, "Connection_Port")
                .kind(ConnectionParameterKind::Number)
                .default("1433"),
            ConnectionParameter::new(DATABASE_PARAMETER, "Connection_Database").default("master"),
            ConnectionParameter::new(AUTHENTICATION_PARAMETER, "Connection_Authentication")
                .choices(
                    &[
                        SQL_PASSWORD_AUTHENTICATION,
                        INTEGRATED_AUTHENTICATION,
                        ENTRA_CERTIFICATE_AUTHENTICATION,
                    ],
                    &[
                        "Connection_Auth_SqlPassword",
                        "Connection_Auth_Integrated",
                        "Connection_Auth_EntraCertificate",
                    ],
                )
                .default(SQL_PASSWORD_AUTHENTICATION),
            ConnectionParameter::new(USERNAME_PARAMETER, "Connection_Username")
                .default("sa")
                .shown_when(AUTHENTICATION_PARAMETER, &[SQL_PASSWORD_AUTHENTICATION]),
            ConnectionParameter::new(PASSWORD_PARAMETER, "Connection_Password")
                .kind(ConnectionParameterKind::Password)
                .shown_when(AUTHENTICATION_PARAMETER, &[SQL_PASSWORD_AUTHENTICATION]),
            // A yes-or-no setting is a check box; as a drop-down it offered the words True and False.
            ConnectionParameter::new(ENCRYPT_PARAMETER, "Connection_Encrypt")
                .kind(ConnectionParameterKind::Boolean)
                .default("True")
                .hint("Connection_Encrypt_Hint"),
            ConnectionParameter::new(TRUST_CERTIFICATE_PARAMETER, "Connection_TrustCertificate")
                .kind(ConnectionParameterKind::Boolean)
                .default("True")
                .hint("Connection_TrustCertificate_Hint"),
            ConnectionParameter::new(TENANT_PARAMETER, "Connection_EntraTenant")
                .shown_when(AUTHENTICATION_PARAMETER, ENTRA_ONLY)
                .hint("Connection_EntraTenant_Hint"),
            ConnectionParameter::new(CLIENT_ID_PARAMETER, "Connection_EntraClientId")
                .shown_when(AUTHENTICATION_PARAMETER, ENTRA_ONLY),
            ConnectionParameter::new(ENTRA_CERTIFICATE_PARAMETER, "Connection_EntraCertificate")
                .shown_when(AUTHENTICATION_PARAMETER, ENTRA_ONLY)
                .kind(ConnectionParameterKind::FilePath)
                .hint("Connection_EntraCertificate_Hint"),
            ConnectionParameter::new(
                ENTRA_CERTIFICATE_PASSWORD_PARAMETER,
                "Connection_EntraCertificatePassword",
            )
            .kind(ConnectionParameterKind::Password)
            .shown_when(AUTHENTICATION_PARAMETER, ENTRA_ONLY),
            ConnectionParameter::new(ENTRA_AUTHORITY_PARAMETER, "Connection_EntraAuthority")
                .shown_when(AUTHENTICATION_PARAMETER, ENTRA_ONLY)
                .default(crate::credentials::DEFAULT_AUTHORITY),
        ]
    }

    fn import_connection_string(&self, text: &str) -> GgsResult<ImportedConnection> {
        crate::import::import(text)
    }

    /// The database the connection opens: the explorer lists it first, then the databases
    /// chosen with "Databases in the tree…" (or every one, with "Show all databases").
    fn default_database(&self, descriptor: &ConnectionDescriptor) -> Option<String> {
        Some(descriptor.parameter(DATABASE_PARAMETER, "master"))
    }

    fn can_show_all_databases(&self) -> bool {
        true
    }

    /// The same login opening database `name`: the explorer's database sessions connect with
    /// it, so their reads and the work started from their nodes never switch the database of
    /// the user's session.
    fn database_descriptor(
        &self,
        descriptor: &ConnectionDescriptor,
        name: &str,
    ) -> Option<ConnectionDescriptor> {
        let mut scoped = descriptor.clone();
        scoped
            .parameters
            .insert(DATABASE_PARAMETER.to_string(), name.to_string());
        scoped
            .parameters
            .remove(gogosql_abstractions::connection_options::EXPLORER_DATABASES);
        Some(scoped)
    }

    fn describe_connection(&self, descriptor: &ConnectionDescriptor) -> String {
        match Endpoint::from_descriptor(descriptor) {
            Ok(endpoint) => endpoint.describe(),
            Err(e) => e.to_string(),
        }
    }

    fn connect(
        &self,
        descriptor: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<Box<dyn DriverConnection>> {
        // The TLS section (CA, client certificate, pinned fingerprint) is part of the endpoint;
        // the vendored tiberius (crates/vendor/tiberius) sends the client certificate and runs
        // the pin check.
        let endpoint = Endpoint::from_descriptor(descriptor)?;
        let config = endpoint.config()?;
        let entra = endpoint.entra.map(EntraSignIn::new);
        Ok(Box::new(SqlServerConnection::open(config, entra, cancel)?))
    }

    fn catalog(&self) -> Arc<dyn CatalogReader> {
        Arc::new(SqlServerCatalog)
    }

    fn scripter(&self) -> Arc<dyn ObjectScripter> {
        Arc::new(SqlServerScripter)
    }

    fn plan_reader(&self) -> Option<Arc<dyn PlanReader>> {
        Some(Arc::new(SqlServerPlanReader))
    }

    /// SQL Server has no read-only session. ApplicationIntent=ReadOnly alone, which a stand-alone server ignores, so nothing on the engine
    /// side stopped a write. The intent is still sent (it routes to a readable secondary of an
    /// availability group, which does refuse writes); what actually enforces read-only on every
    /// server is the session's classifier guard, which refuses unsafe statements (GGS-RO-0001)
    /// before they are sent. `IMPLICIT_TRANSACTIONS` is not used as a guard: it would hold locks
    /// and leave a transaction open behind every read.
    fn apply_read_only(&self, _connection: &mut dyn DriverConnection) -> GgsResult<()> {
        Ok(())
    }

    fn activity_query(&self) -> Option<&'static str> {
        Some(ACTIVITY_QUERY)
    }

    fn kill_session_sql(&self, session_id: &str) -> Option<String> {
        // Only a number is ever written into the statement.
        let id: u32 = session_id.trim().parse().ok()?;
        Some(format!("KILL {id}"))
    }

    fn exception_translators(&self) -> Vec<Arc<dyn ExceptionTranslator>> {
        vec![Arc::new(DbExceptionTranslator::engine(
            "GGS-MSSQL-0001",
            remediation,
        ))]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entra_tokens_are_reused_while_fresh_and_renewed_before_expiry() {
        use std::time::{Duration, Instant};
        let mut sign_in = EntraSignIn::new(EntraCertificate {
            tenant: "t".into(),
            client_id: "c".into(),
            certificate_file: String::new(),
            password: String::new(),
            authority: String::new(),
        });
        let cancel = CancellationToken::none();
        let start = Instant::now();
        let issue = |name: &str, at: Instant| AccessToken {
            token: name.into(),
            expires_at: at + Duration::from_secs(3600),
        };
        let first = sign_in
            .token_with(&cancel, start, |_, _| Ok(issue("one", start)))
            .unwrap()
            .to_string();
        assert_eq!(first, "one");
        // A reconnect half an hour later keeps the same token without signing in.
        let later = start + Duration::from_secs(1800);
        let kept = sign_in
            .token_with(&cancel, later, |_, _| panic!("must not sign in again"))
            .unwrap()
            .to_string();
        assert_eq!(kept, "one");
        // One within the renewal margin of expiry (after a long session) gets a new token.
        let late = start + Duration::from_secs(3500);
        let renewed = sign_in
            .token_with(&cancel, late, |_, _| Ok(issue("two", late)))
            .unwrap()
            .to_string();
        assert_eq!(renewed, "two");
    }
    use gogosql_abstractions::ConnectionEnvironment;
    use std::collections::BTreeMap;

    fn descriptor(parameters: &[(&str, &str)]) -> ConnectionDescriptor {
        ConnectionDescriptor {
            id: uuid::Uuid::nil(),
            display_name: "test".into(),
            provider_id: ProviderId::new(PROVIDER_KEY),
            parameters: parameters
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
            environment: ConnectionEnvironment::Development,
            is_read_only: false,
        }
    }

    #[test]
    fn a_ca_file_replaces_trust_server_certificate() {
        // tiberius panics when given both; TrustServerCertificate defaults to True, so a CA file
        // used to crash every connect.
        let dir = std::env::temp_dir().join(format!("ggs-ca-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let ca = dir.join("ca.pem");
        std::fs::write(&ca, "-----BEGIN CERTIFICATE-----\n").unwrap();
        let d = descriptor(&[
            (
                gogosql_abstractions::connection_options::SSL_CA_FILE,
                ca.to_str().unwrap(),
            ),
            (TRUST_CERTIFICATE_PARAMETER, "True"),
        ]);
        let endpoint = Endpoint::from_descriptor(&d).unwrap();
        assert!(endpoint.config().is_ok());
        assert!(endpoint.describe().contains("Certificate Authority="));
        assert!(!endpoint.describe().contains("Trust Server Certificate"));
        let missing = descriptor(&[(
            gogosql_abstractions::connection_options::SSL_CA_FILE,
            "/nonexistent/ca.pem",
        )]);
        assert!(
            Endpoint::from_descriptor(&missing)
                .unwrap()
                .config()
                .is_err()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn client_certificate_pin_and_entra_reach_the_endpoint() {
        let data = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/");
        let pem = format!("{data}client.pem");
        let p12 = format!("{data}client.p12");
        let fp = "aa".repeat(32);
        let d = descriptor(&[
            (SSL_CERT_FILE, pem.as_str()),
            (SSL_SERVER_FINGERPRINT, fp.as_str()),
        ]);
        let endpoint = Endpoint::from_descriptor(&d).unwrap();
        assert_eq!(endpoint.server_fingerprint, Some([0xaa; 32]));
        assert!(endpoint.config().is_ok());
        assert!(
            endpoint
                .describe()
                .contains("Server Certificate SHA256=AA:AA")
        );
        assert!(endpoint.describe().contains("Client Certificate="));

        let d = descriptor(&[(SSL_CERT_FILE, p12.as_str()), (SSL_KEY_PASSWORD, "secret")]);
        assert!(Endpoint::from_descriptor(&d).unwrap().config().is_ok());
        let d = descriptor(&[(SSL_CERT_FILE, p12.as_str()), (SSL_KEY_PASSWORD, "bad")]);
        assert!(Endpoint::from_descriptor(&d).unwrap().config().is_err());
        assert!(
            Endpoint::from_descriptor(&descriptor(&[(SSL_SERVER_FINGERPRINT, "xyz")])).is_err()
        );

        let d = descriptor(&[
            (AUTHENTICATION_PARAMETER, ENTRA_CERTIFICATE_AUTHENTICATION),
            (TENANT_PARAMETER, "contoso"),
            (CLIENT_ID_PARAMETER, "app"),
            (ENTRA_CERTIFICATE_PARAMETER, pem.as_str()),
            (PASSWORD_PARAMETER, "should-not-appear"),
        ]);
        let endpoint = Endpoint::from_descriptor(&d).unwrap();
        let entra = endpoint.entra.as_ref().unwrap();
        assert_eq!(entra.authority, crate::credentials::DEFAULT_AUTHORITY);
        assert!(endpoint.config().is_ok());
        let text = endpoint.describe();
        assert!(text.contains("ActiveDirectoryServicePrincipal"), "{text}");
        assert!(!text.contains("should-not-appear"));
        // The Entra fields are shown only for Entra sign-in, the login only for SQL logins.
        let form = SqlServerProvider.connection_parameters();
        let field = |n: &str| form.iter().find(|p| p.name == n).unwrap().clone();
        let entra_choice = |_: &str| Some(ENTRA_CERTIFICATE_AUTHENTICATION.to_string());
        assert!(field(TENANT_PARAMETER).is_shown(entra_choice));
        assert!(!field(PASSWORD_PARAMETER).is_shown(entra_choice));
    }

    #[test]
    fn declares_a_usable_connection_form() {
        let provider = SqlServerProvider;
        let parameters = provider.connection_parameters();
        assert!(!parameters.is_empty());
        for p in &parameters {
            assert!(!p.name.is_empty());
            assert!(p.display_name_key.starts_with("Connection_"));
            if p.kind == ConnectionParameterKind::Choice {
                assert!(!p.allowed_values.is_empty());
                assert_eq!(p.allowed_values.len(), p.allowed_value_keys.len());
            }
        }
        assert!(provider.display_name_key().starts_with("Provider_"));
        assert_eq!(provider.dialect().provider_id(), provider.id());
        assert!(!provider.describe_connection(&descriptor(&[])).is_empty());
    }

    #[test]
    fn puts_the_host_and_port_in_one_data_source() {
        let d = descriptor(&[
            (HOST_PARAMETER, "db.example.com"),
            (PORT_PARAMETER, "14330"),
            (DATABASE_PARAMETER, "sales"),
        ]);
        let text = SqlServerProvider.describe_connection(&d);
        assert!(text.contains("db.example.com,14330"), "{text}");
        assert!(text.contains("sales"));
        let endpoint = Endpoint::from_descriptor(&d).unwrap();
        assert_eq!(
            endpoint.config().unwrap().get_addr(),
            "db.example.com:14330"
        );
    }

    #[test]
    fn a_named_instance_goes_through_the_browser_unless_a_port_is_given() {
        let named = Endpoint::from_descriptor(&descriptor(&[
            (HOST_PARAMETER, "srv\\SQLEXPRESS"),
            (PORT_PARAMETER, "1433"),
        ]))
        .unwrap();
        assert_eq!(
            (named.instance.as_deref(), named.port),
            (Some("SQLEXPRESS"), None)
        );
        let direct = Endpoint::from_descriptor(&descriptor(&[
            (HOST_PARAMETER, "srv\\SQLEXPRESS"),
            (PORT_PARAMETER, "50000"),
        ]))
        .unwrap();
        assert_eq!(
            (direct.instance.as_deref(), direct.port),
            (None, Some(50000))
        );
        assert!(Endpoint::from_descriptor(&descriptor(&[(PORT_PARAMETER, "abc")])).is_err());
    }

    #[test]
    fn integrated_authentication_omits_the_user_and_password() {
        let d = descriptor(&[
            (AUTHENTICATION_PARAMETER, INTEGRATED_AUTHENTICATION),
            (PASSWORD_PARAMETER, "should-not-appear"),
        ]);
        let text = SqlServerProvider.describe_connection(&d);
        assert!(!text.contains("should-not-appear"));
        assert!(text.contains("Integrated Security=True"));
    }

    #[test]
    fn the_password_never_reaches_the_description() {
        let d = descriptor(&[(USERNAME_PARAMETER, "sa"), (PASSWORD_PARAMETER, "s3cret")]);
        assert!(!SqlServerProvider.describe_connection(&d).contains("s3cret"));
    }

    #[test]
    fn a_read_only_connection_is_pushed_down_to_the_engine() {
        let mut d = descriptor(&[]);
        d.is_read_only = true;
        assert!(
            SqlServerProvider
                .describe_connection(&d)
                .contains("ReadOnly")
        );
        assert!(Endpoint::from_descriptor(&d).unwrap().read_only_intent);
    }

    #[test]
    fn kill_takes_only_a_session_number() {
        assert_eq!(
            SqlServerProvider.kill_session_sql("53").as_deref(),
            Some("KILL 53")
        );
        assert_eq!(SqlServerProvider.kill_session_sql("53; DROP TABLE t"), None);
        assert!(
            SqlServerProvider
                .activity_query()
                .unwrap()
                .contains("sys.dm_exec_sessions")
        );
    }

    #[test]
    fn remediation_follows_the_error_number() {
        assert_eq!(
            remediation(None, Some("18456")),
            vec!["Remediation_CheckCredentials"]
        );
        assert!(remediation(None, Some("1")).is_empty());
    }
}
