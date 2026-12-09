//! The Oracle engine: Abstract Factory for its dialect, driver
//! connection, catalogue reader, scripter and plan reader.

use crate::catalog::OracleCatalog;
use crate::dialect::{OracleDialect, PROVIDER_KEY};
use crate::driver::{OracleConnection, translate};
use crate::plan::OraclePlanReader;
use crate::scripter::OracleScripter;
use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ConnectionParameter, ConnectionParameterKind,
    ErrorDetail, ExceptionTranslator, GgsError, GgsResult, ProviderCapabilities, ProviderId,
    ServerInfo, Value,
};
use gogosql_data::{
    CatalogReader, DatabaseProvider, DbExceptionTranslator, DriverConnection, ObjectScripter,
    PlanLimits, PlanReader,
};
use gogosql_sql::Dialect;
use oracle::{Connector, Privilege};
use std::sync::Arc;

pub const HOST_PARAMETER: &str = "Host";
pub const PORT_PARAMETER: &str = "Port";
pub const SERVICE_NAME_PARAMETER: &str = "ServiceName";
pub const USERNAME_PARAMETER: &str = "Username";
pub const PASSWORD_PARAMETER: &str = "Password";
/// New in the Rust version: whether `ServiceName` holds a service name or an instance SID.
pub const CONNECTION_TYPE_PARAMETER: &str = "ConnectionType";
/// New in the Rust version: a tnsnames.ora alias; when set it wins over host, port and service.
pub const TNS_ALIAS_PARAMETER: &str = "TnsAlias";
/// New in the Rust version: the administrative privilege to connect with.
pub const ROLE_PARAMETER: &str = "Role";

pub const SERVICE_NAME_TYPE: &str = "ServiceName";
pub const SID_TYPE: &str = "Sid";
pub const DEFAULT_ROLE: &str = "Default";
pub const SYSDBA_ROLE: &str = "SYSDBA";
pub const SYSOPER_ROLE: &str = "SYSOPER";

#[derive(Debug, Default)]
pub struct OracleProvider;

/// Where and as whom to connect, decided from the form; kept apart from the driver so it can be
/// tested and described without a client library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub connect_string: String,
    pub username: String,
    pub password: String,
    pub role: Option<String>,
}

fn configuration_error(message: impl Into<String>) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_InvalidConnectionSettings")
            .code("GGS-ORA-0005")
            .technical(message),
    )
}

/// Refuses a value that would change the shape of the connect descriptor it is written into
/// (a parenthesis, an equals sign or whitespace adds or breaks its elements).
fn descriptor_value(what: &str, value: String) -> GgsResult<String> {
    if value.contains(|c: char| matches!(c, '(' | ')' | '=') || c.is_whitespace()) {
        return Err(configuration_error(format!(
            "The {what} '{value}' cannot contain parentheses, '=' or spaces."
        )));
    }
    Ok(value)
}

/// Seconds a connection attempt waits for the server before giving up.
const CONNECT_TIMEOUT_SECONDS: u32 = 15;

impl Endpoint {
    pub fn from_descriptor(descriptor: &ConnectionDescriptor) -> GgsResult<Self> {
        let tns = descriptor
            .parameter(TNS_ALIAS_PARAMETER, "")
            .trim()
            .to_string();
        let connect_string = if tns.is_empty() {
            let host = descriptor_value(
                "host",
                descriptor
                    .parameter(HOST_PARAMETER, "localhost")
                    .trim()
                    .to_string(),
            )?;
            let port = descriptor
                .parameter(PORT_PARAMETER, "1521")
                .trim()
                .to_string();
            port.parse::<u16>()
                .map_err(|_| configuration_error(format!("'{port}' is not a port number.")))?;
            let service = descriptor_value(
                "service name or SID",
                descriptor
                    .parameter(SERVICE_NAME_PARAMETER, "")
                    .trim()
                    .to_string(),
            )?;
            // The full descriptor (no tnsnames.ora needed on the client) carries a connect
            // timeout, so an unreachable host fails in seconds rather than after the system's
            // TCP timeout; Easy Connect takes one only from 19c clients on.
            let target = if descriptor
                .parameter(CONNECTION_TYPE_PARAMETER, SERVICE_NAME_TYPE)
                .eq_ignore_ascii_case(SID_TYPE)
            {
                "SID"
            } else {
                "SERVICE_NAME"
            };
            format!(
                "(DESCRIPTION=(CONNECT_TIMEOUT={CONNECT_TIMEOUT_SECONDS})(ADDRESS=(PROTOCOL=TCP)(HOST={host})(PORT={port}))(CONNECT_DATA=({target}={service})))"
            )
        } else {
            tns
        };
        let role = descriptor.parameter(ROLE_PARAMETER, DEFAULT_ROLE);
        Ok(Self {
            connect_string,
            username: descriptor.parameter(USERNAME_PARAMETER, ""),
            password: descriptor.parameter(PASSWORD_PARAMETER, ""),
            role: (!role.eq_ignore_ascii_case(DEFAULT_ROLE)).then(|| role.to_ascii_uppercase()),
        })
    }

    /// A connection string without the password, in Oracle connect-string words, for diagnostics.
    pub fn describe(&self) -> String {
        let mut text = format!(
            "Data Source={};User Id={}",
            self.connect_string, self.username
        );
        if let Some(role) = &self.role {
            text.push_str(&format!(";DBA Privilege={role}"));
        }
        text
    }

    fn privilege(&self) -> GgsResult<Option<Privilege>> {
        match self.role.as_deref() {
            None => Ok(None),
            Some(SYSDBA_ROLE) => Ok(Some(Privilege::Sysdba)),
            Some(SYSOPER_ROLE) => Ok(Some(Privilege::Sysoper)),
            Some(other) => Err(configuration_error(format!(
                "'{other}' is not a role GoGoSql can connect with."
            ))),
        }
    }

    pub fn open(&self) -> GgsResult<OracleConnection> {
        let mut connector = Connector::new(
            self.username.as_str(),
            self.password.as_str(),
            self.connect_string.as_str(),
        );
        if let Some(privilege) = self.privilege()? {
            connector.privilege(privilege);
        }
        let connection = connector.connect().map_err(translate)?;
        Ok(OracleConnection::new(
            connection,
            self.connect_string.clone(),
        ))
    }
}

/// Remediation hints by ORA- number: these give the common failures the same hints the other engines give.
fn remediation(_sql_state: Option<&str>, engine_code: Option<&str>) -> Vec<&'static str> {
    match engine_code {
        Some("ORA-00942") => vec!["Remediation_CheckObjectName"],
        Some("ORA-00904") => vec!["Remediation_CheckColumnName"],
        Some("ORA-01017") => vec!["Remediation_CheckCredentials"],
        Some("ORA-12514") | Some("ORA-12505") => vec!["Remediation_CheckDatabaseName"],
        _ => Vec::new(),
    }
}

/// The sessions of the instance, the activity monitor's list. The first column is the
/// `sid,serial#` pair `kill_session_sql` takes.
pub const ACTIVITY_QUERY: &str = "SELECT s.sid || ',' || s.serial# AS session_id, s.username, s.machine, s.program, \
s.status, s.event, s.wait_class, s.seconds_in_wait, s.blocking_session, s.logon_time, s.sql_id, \
SUBSTR(q.sql_text, 1, 1000) AS current_statement \
FROM v$session s \
LEFT JOIN v$sql q ON q.sql_id = s.sql_id AND q.child_number = s.sql_child_number \
WHERE s.type = 'USER' \
ORDER BY s.sid";

impl DatabaseProvider for OracleProvider {
    fn id(&self) -> ProviderId {
        ProviderId::new(PROVIDER_KEY)
    }

    fn display_name_key(&self) -> &'static str {
        "Provider_Oracle"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::SCHEMAS
            | ProviderCapabilities::STORED_PROCEDURES
            | ProviderCapabilities::FUNCTIONS
            | ProviderCapabilities::PACKAGES
            | ProviderCapabilities::VIEWS
            | ProviderCapabilities::SEQUENCES
            | ProviderCapabilities::TRIGGERS
            | ProviderCapabilities::USERS
            | ProviderCapabilities::ROLES
            | ProviderCapabilities::FOREIGN_KEYS
            | ProviderCapabilities::TRANSACTIONS
            | ProviderCapabilities::CANCEL_QUERY
            | ProviderCapabilities::EXECUTION_PLAN
            | ProviderCapabilities::BULK_COPY
    }

    fn dialect(&self) -> Arc<dyn Dialect> {
        OracleDialect::instance()
    }

    /// Before 12c there is no FETCH FIRST; previews fall back to ROWNUM.
    fn dialect_for_server(&self, server: &ServerInfo) -> Arc<dyn Dialect> {
        OracleDialect::for_version(&server.server_version)
    }

    /// Column collations need 12.2 and `MAX_STRING_SIZE = EXTENDED`. The setting is read from
    /// v$parameter; an account that cannot read it finds it out by asking for a VARCHAR2
    /// longer than the standard 4000 bytes, which only an extended server accepts.
    fn dialect_for_connection(
        &self,
        server: &ServerInfo,
        connection: &mut dyn DriverConnection,
        limits: PlanLimits<'_>,
    ) -> GgsResult<Arc<dyn Dialect>> {
        let version = server.parsed_version;
        let possible = if crate::dialect::collation_possible(version, "EXTENDED") {
            let setting = match limits.query(
                connection,
                "SELECT value FROM v$parameter WHERE name = 'max_string_size'",
            ) {
                Ok((_, rows)) => rows
                    .first()
                    .and_then(|r| r.first())
                    .and_then(Value::to_invariant_string)
                    .unwrap_or_default(),
                Err(_) => match limits
                    .query(connection, "SELECT CAST(NULL AS VARCHAR2(4001)) FROM dual")
                {
                    Ok(_) => "EXTENDED".to_string(),
                    Err(_) => "STANDARD".to_string(),
                },
            };
            crate::dialect::collation_possible(version, &setting)
        } else {
            false
        };
        Ok(OracleDialect::for_server(&server.server_version, possible))
    }

    fn connection_parameters(&self) -> Vec<ConnectionParameter> {
        vec![
            ConnectionParameter::new(HOST_PARAMETER, "Connection_Host")
                .required()
                .default("localhost"),
            ConnectionParameter::new(PORT_PARAMETER, "Connection_Port")
                .kind(ConnectionParameterKind::Number)
                .default("1521"),
            ConnectionParameter::new(CONNECTION_TYPE_PARAMETER, "Connection_OracleConnectionType")
                .choices(
                    &[SERVICE_NAME_TYPE, SID_TYPE],
                    &["Connection_OracleServiceName", "Connection_OracleSid"],
                )
                .default(SERVICE_NAME_TYPE),
            ConnectionParameter::new(SERVICE_NAME_PARAMETER, "Connection_ServiceName")
                .required()
                .default("FREEPDB1")
                .hint("Connection_ServiceName_Hint"),
            ConnectionParameter::new(TNS_ALIAS_PARAMETER, "Connection_TnsAlias")
                .hint("Connection_TnsAlias_Hint"),
            ConnectionParameter::new(USERNAME_PARAMETER, "Connection_Username").required(),
            ConnectionParameter::new(PASSWORD_PARAMETER, "Connection_Password")
                .kind(ConnectionParameterKind::Password),
            ConnectionParameter::new(ROLE_PARAMETER, "Connection_OracleRole")
                .choices(
                    &[DEFAULT_ROLE, SYSDBA_ROLE, SYSOPER_ROLE],
                    &[
                        "Connection_OracleRole_Default",
                        "Connection_OracleRole_Sysdba",
                        "Connection_OracleRole_Sysoper",
                    ],
                )
                .default(DEFAULT_ROLE),
        ]
    }

    fn import_connection_string(
        &self,
        text: &str,
    ) -> GgsResult<gogosql_abstractions::ImportedConnection> {
        crate::import::import(text)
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
        cancel.check()?;
        let mut connection = Endpoint::from_descriptor(descriptor)?.open()?;
        // Decimals are bound and read as text with a dot; a session whose territory uses a comma
        // would misread them, so the session is told which characters to use.
        connection.execute("ALTER SESSION SET NLS_NUMERIC_CHARACTERS = '.,'", &[])?;
        Ok(Box::new(connection))
    }

    fn catalog(&self) -> Arc<dyn CatalogReader> {
        Arc::new(OracleCatalog)
    }

    fn scripter(&self) -> Arc<dyn ObjectScripter> {
        Arc::new(OracleScripter)
    }

    fn plan_reader(&self) -> Option<Arc<dyn PlanReader>> {
        Some(Arc::new(OraclePlanReader::default()))
    }

    /// Nothing is set on the connection. `SET TRANSACTION READ ONLY` would last only until the
    /// next commit, which the emulated autocommit issues after every statement, so it would
    /// guard the first statement and no other. Read-only is enforced by the session's classifier
    /// guard (GGS-RO-0001).
    fn apply_read_only(&self, _connection: &mut dyn DriverConnection) -> GgsResult<()> {
        Ok(())
    }

    fn activity_query(&self) -> Option<&'static str> {
        Some(ACTIVITY_QUERY)
    }

    fn kill_session_sql(&self, session_id: &str) -> Option<String> {
        // Only two numbers are ever written into the statement.
        let (sid, serial) = session_id.trim().split_once(',')?;
        let sid: u32 = sid.trim().parse().ok()?;
        let serial: u32 = serial.trim().parse().ok()?;
        Some(format!(
            "ALTER SYSTEM KILL SESSION '{sid},{serial}' IMMEDIATE"
        ))
    }

    fn exception_translators(&self) -> Vec<Arc<dyn ExceptionTranslator>> {
        vec![
            Arc::new(JobRunningTranslator),
            Arc::new(DbExceptionTranslator::engine("GGS-ORA-0001", remediation)),
        ]
    }
}

/// ORA-27478: the scheduler job is already running (asked to run again, or changed while a run
/// is in flight).
pub const JOB_RUNNING_ENGINE_CODE: &str = "ORA-27478";

/// **Chain of Responsibility** (GoF): this link answers only for ORA-27478, a scheduler job that
/// is already running, with a localized message (`GGS-ORA-0006`); everything else passes on to
/// the engine's generic link.
struct JobRunningTranslator;

impl ExceptionTranslator for JobRunningTranslator {
    fn order(&self) -> i32 {
        5
    }

    fn try_translate(
        &self,
        error: &GgsError,
        correlation: gogosql_abstractions::CorrelationId,
    ) -> Option<ErrorDetail> {
        let GgsError::Database {
            message,
            engine_code: Some(code),
            ..
        } = error
        else {
            return None;
        };
        if code != JOB_RUNNING_ENGINE_CODE {
            return None;
        }
        let mut detail = ErrorDetail::new("Error_OracleJobRunning")
            .code("GGS-ORA-0006")
            .remediation("Remediation_OracleJobRunning")
            .technical(message.clone());
        detail.correlation_id = correlation;
        Some(detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn declares_a_usable_connection_form() {
        let provider = OracleProvider;
        for p in provider.connection_parameters() {
            assert!(p.display_name_key.starts_with("Connection_"));
            if p.kind == ConnectionParameterKind::Choice {
                assert_eq!(p.allowed_values.len(), p.allowed_value_keys.len());
            }
        }
        assert_eq!(provider.dialect().provider_id(), provider.id());
        assert!(
            !provider
                .capabilities()
                .contains(ProviderCapabilities::MULTIPLE_RESULT_SETS)
        );
        // Triggers have their folder; no materialized views folder exists, so they are not
        // claimed.
        assert!(
            provider
                .capabilities()
                .contains(ProviderCapabilities::TRIGGERS)
        );
        assert!(
            !provider
                .capabilities()
                .contains(ProviderCapabilities::MATERIALIZED_VIEWS)
        );
    }

    #[test]
    fn builds_an_easy_connect_data_source() {
        let d = descriptor(&[
            (HOST_PARAMETER, "ora.example.com"),
            (PORT_PARAMETER, "1522"),
            (SERVICE_NAME_PARAMETER, "ORCLPDB1"),
            (USERNAME_PARAMETER, "scott"),
            (PASSWORD_PARAMETER, "tiger"),
        ]);
        let text = OracleProvider.describe_connection(&d);
        assert!(
            text.contains("(HOST=ora.example.com)(PORT=1522)")
                && text.contains("(SERVICE_NAME=ORCLPDB1)")
                && text.contains("(CONNECT_TIMEOUT=15)"),
            "{text}"
        );
        assert!(!text.contains("tiger"));
    }

    #[test]
    fn a_sid_and_a_tns_alias_are_honoured() {
        let sid = Endpoint::from_descriptor(&descriptor(&[
            (CONNECTION_TYPE_PARAMETER, SID_TYPE),
            (SERVICE_NAME_PARAMETER, "ORCL"),
        ]))
        .unwrap();
        assert!(
            sid.connect_string.contains("(SID=ORCL)"),
            "{}",
            sid.connect_string
        );
        let tns = Endpoint::from_descriptor(&descriptor(&[
            (TNS_ALIAS_PARAMETER, "PROD"),
            (HOST_PARAMETER, "x"),
        ]))
        .unwrap();
        assert_eq!(tns.connect_string, "PROD");
        assert!(Endpoint::from_descriptor(&descriptor(&[(PORT_PARAMETER, "abc")])).is_err());
        // A host or service that would add elements to the descriptor is refused.
        for (key, value) in [
            (HOST_PARAMETER, "db)(PORT=1"),
            (HOST_PARAMETER, "db host"),
            (SERVICE_NAME_PARAMETER, "ORCL)(SERVER=DEDICATED"),
            (SERVICE_NAME_PARAMETER, "a=b"),
        ] {
            let error = Endpoint::from_descriptor(&descriptor(&[(key, value)]))
                .err()
                .unwrap_or_else(|| panic!("{key}={value} was accepted"));
            match error {
                GgsError::Detailed(detail) => {
                    assert_eq!(detail.code.as_deref(), Some("GGS-ORA-0005"))
                }
                other => panic!("{other}"),
            }
        }
        assert!(Endpoint::from_descriptor(&descriptor(&[(HOST_PARAMETER, "[::1]")])).is_ok());
    }

    #[test]
    fn a_running_job_gets_its_own_message() {
        let running = GgsError::Database {
            message: "ORA-27478: job \"HR\".\"NIGHTLY\" is running".into(),
            sql_state: None,
            engine_code: Some(JOB_RUNNING_ENGINE_CODE.into()),
            position: None,
        };
        let detail = JobRunningTranslator
            .try_translate(&running, gogosql_abstractions::CorrelationId::new())
            .unwrap();
        assert_eq!(detail.code.as_deref(), Some("GGS-ORA-0006"));
        assert_eq!(detail.message_key, "Error_OracleJobRunning");
        let other = GgsError::Database {
            message: "ORA-00942".into(),
            sql_state: None,
            engine_code: Some("ORA-00942".into()),
            position: None,
        };
        assert!(
            JobRunningTranslator
                .try_translate(&other, gogosql_abstractions::CorrelationId::new())
                .is_none()
        );
    }

    #[test]
    fn a_role_maps_to_a_privilege() {
        let e = Endpoint::from_descriptor(&descriptor(&[(ROLE_PARAMETER, "sysdba")])).unwrap();
        assert!(matches!(e.privilege(), Ok(Some(Privilege::Sysdba))));
        assert!(e.describe().contains("SYSDBA"));
        let plain = Endpoint::from_descriptor(&descriptor(&[])).unwrap();
        assert!(matches!(plain.privilege(), Ok(None)));
    }

    #[test]
    fn kill_takes_only_a_session_pair() {
        assert_eq!(
            OracleProvider.kill_session_sql("12,345").as_deref(),
            Some("ALTER SYSTEM KILL SESSION '12,345' IMMEDIATE")
        );
        assert_eq!(OracleProvider.kill_session_sql("12"), None);
        assert_eq!(OracleProvider.kill_session_sql("12,3' --"), None);
    }

    #[test]
    fn remediation_follows_the_error_number() {
        assert_eq!(
            remediation(None, Some("ORA-01017")),
            vec!["Remediation_CheckCredentials"]
        );
        assert!(remediation(None, Some("ORA-00001")).is_empty());
    }
}
