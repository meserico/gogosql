//! GoGoSql provider for any engine reachable through an ODBC driver.
//!
//! It is what makes engines with no native provider usable at all: queries run everywhere a
//! driver exists, and the catalogue degrades to whatever the driver reports.
//!
//! Abstract Factory: [`OdbcProvider`] produces the ODBC family — dialect, driver adapter,
//! catalogue reader and scripter.

pub mod catalog;
pub mod ddl;
pub mod dialect;
pub mod driver;
pub mod errors;
pub mod ffi;
pub mod import;
pub mod scripter;

#[cfg(test)]
mod tests;

pub use catalog::OdbcCatalogReader;
pub use ddl::OdbcDdlGenerator;
pub use dialect::{OdbcDialect, PROVIDER_KEY};
pub use driver::OdbcConnection;
pub use scripter::OdbcObjectScripter;

use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ConnectionParameter, ConnectionParameterKind,
    ErrorDetail, GgsError, GgsResult, ProviderCapabilities, ProviderId,
};
use gogosql_data::{CatalogReader, DatabaseProvider, DriverConnection, ObjectScripter};
use gogosql_sql::Dialect;
use std::sync::Arc;

/// The connection parameter holding a complete ODBC connection string.
pub const CONNECTION_STRING_PARAMETER: &str = "ConnectionString";
/// The connection parameter holding a configured data source name.
pub const DATA_SOURCE_NAME_PARAMETER: &str = "Dsn";
/// The connection parameter holding the user name.
pub const USERNAME_PARAMETER: &str = "Username";
/// The connection parameter holding the password.
pub const PASSWORD_PARAMETER: &str = "Password";

/// The engine's provider, registered at start-up.
pub fn provider() -> Arc<dyn DatabaseProvider> {
    Arc::new(OdbcProvider)
}

/// The generic ODBC engine implementation.
#[derive(Default)]
pub struct OdbcProvider;

/// The `key=value` pairs of an ODBC connection string, in order. Keys compare case-insensitively,
/// as the driver manager compares them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OdbcConnectionString {
    pairs: Vec<(String, String)>,
}

impl OdbcConnectionString {
    /// Parses a connection string: `;`-separated `key=value` segments, where a value in braces
    /// may hold `;` and `}}` stands for a literal `}`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut parsed = Self { pairs: Vec::new() };
        for pair in gogosql_abstractions::parse_connection_string(text).map_err(malformed)? {
            parsed.set(pair.key, &pair.value);
        }
        Ok(parsed)
    }

    /// Sets a key, replacing an existing one whatever its case.
    pub fn set(&mut self, key: &str, value: &str) {
        match self
            .pairs
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
        {
            Some(pair) => pair.1 = value.to_string(),
            None => self.pairs.push((key.to_string(), value.to_string())),
        }
    }

    /// A key's value, whatever its case.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    /// Whether the driver manager would load or write a file of the string's choosing: a
    /// `Driver` or `Setup` named by path or by library file, a file DSN (`FileDSN`, whose own
    /// `Driver` can name any library), or `SaveFile` (which writes the whole string, password
    /// included, to a path). The one rule for imported connection strings.
    pub fn touches_files(&self) -> bool {
        const LIBRARY_KEYS: [&str; 2] = ["Driver", "Setup"];
        const FILE_KEYS: [&str; 2] = ["FileDSN", "SaveFile"];
        const LIBRARY_EXTENSIONS: [&str; 3] = [".dll", ".so", ".dylib"];
        let names_a_library = |v: &str| {
            let v = v.trim().to_ascii_lowercase();
            v.contains('/')
                || v.contains('\\')
                || LIBRARY_EXTENSIONS
                    .iter()
                    .any(|e| v.ends_with(e) || v.contains(&format!("{e}.")))
        };
        LIBRARY_KEYS
            .iter()
            .any(|k| self.get(k).is_some_and(names_a_library))
            || FILE_KEYS
                .iter()
                .any(|k| self.get(k).is_some_and(|v| !v.trim().is_empty()))
    }

    /// The string the driver manager receives.
    pub fn render(&self) -> String {
        self.render_with(|_, v| v.to_string())
    }

    /// The string without its secrets, for diagnostics.
    pub fn render_masked(&self) -> String {
        self.render_with(|k, v| {
            if gogosql_abstractions::is_secret_name(k) {
                "********".into()
            } else {
                v.into()
            }
        })
    }

    fn render_with(&self, value_of: impl Fn(&str, &str) -> String) -> String {
        self.pairs
            .iter()
            .map(|(k, v)| {
                format!(
                    "{k}={}",
                    gogosql_abstractions::connection_string_value(&value_of(k, v))
                )
            })
            .collect::<Vec<_>>()
            .join(";")
    }
}

/// The parse error of a connection string that breaks the `key=value;` form at `start`.
fn malformed(start: usize) -> String {
    format!("The connection string is malformed at position {start}: expected key=value.")
}

impl OdbcProvider {
    /// The connection string the driver manager receives.
    pub fn connection_string(descriptor: &ConnectionDescriptor) -> GgsResult<OdbcConnectionString> {
        let explicit = descriptor.parameter(CONNECTION_STRING_PARAMETER, "");
        let dsn = descriptor.parameter(DATA_SOURCE_NAME_PARAMETER, "");
        if explicit.trim().is_empty() && dsn.trim().is_empty() {
            return Err(GgsError::detailed(
                ErrorDetail::new("Error_OdbcTargetRequired")
                    .code("GGS-ODBC-0003")
                    .remediation("Remediation_SupplyDsnOrConnectionString")
                    .technical("Neither a DSN nor a connection string was supplied for the ODBC connection."),
            ));
        }

        // A complete connection string wins: the user typed exactly what the driver expects, and
        // second-guessing it would only break drivers with unusual keywords.
        let mut builder = if !explicit.trim().is_empty() {
            // A typo in a free-form connection string is ordinary user error, so it becomes a
            // readable message instead of a driver-manager failure.
            OdbcConnectionString::parse(&explicit).map_err(|message| {
                GgsError::detailed(
                    ErrorDetail::new("Error_InvalidConnectionString")
                        .arg(&message)
                        .code("GGS-ODBC-0002")
                        .remediation("Remediation_CheckConnectionStringSyntax")
                        .technical("The supplied ODBC connection string could not be parsed."),
                )
            })?
        } else {
            let mut b = OdbcConnectionString::default();
            b.set("Dsn", &dsn);
            b
        };

        let user = descriptor.parameter(USERNAME_PARAMETER, "");
        if !user.is_empty() {
            builder.set("Uid", &user);
        }
        let password = descriptor.parameter(PASSWORD_PARAMETER, "");
        if !password.is_empty() {
            builder.set("Pwd", &password);
        }
        Ok(builder)
    }
}

impl DatabaseProvider for OdbcProvider {
    fn id(&self) -> ProviderId {
        ProviderId::new(PROVIDER_KEY)
    }

    fn display_name_key(&self) -> &'static str {
        "Provider_Odbc"
    }

    /// Only what can be assumed of an unknown engine: claiming more would make the UI offer
    /// features the driver behind it may not have.
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::VIEWS | ProviderCapabilities::TRANSACTIONS
    }

    fn dialect(&self) -> Arc<dyn Dialect> {
        OdbcDialect::instance()
    }

    /// The engine behind the driver decides the identifier quote and the row-limit syntax:
    /// `SQL_DBMS_NAME`, `SQL_DBMS_VER` and `SQL_IDENTIFIER_QUOTE_CHAR` are asked once the
    /// connection is open.
    fn dialect_for_connection(
        &self,
        server: &gogosql_abstractions::ServerInfo,
        connection: &mut dyn DriverConnection,
        _limits: gogosql_data::provider::PlanLimits<'_>,
    ) -> gogosql_abstractions::GgsResult<Arc<dyn Dialect>> {
        let Some(odbc) = connection
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<OdbcConnection>())
        else {
            return Ok(self.dialect_for_server(server));
        };
        let name = odbc
            .native()
            .database_management_system_name()
            .unwrap_or_default();
        let quote = odbc.native().identifier_quote_char().ok().flatten();
        let version = odbc.dbms_version();
        Ok(Arc::new(OdbcDialect::for_dbms_version(
            &name, &version, quote,
        )))
    }

    fn import_connection_string(
        &self,
        text: &str,
    ) -> GgsResult<gogosql_abstractions::ImportedConnection> {
        import::import(text)
    }

    fn connection_parameters(&self) -> Vec<ConnectionParameter> {
        vec![
            ConnectionParameter::new(DATA_SOURCE_NAME_PARAMETER, "Connection_Dsn")
                .hint("Connection_Dsn_Hint"),
            ConnectionParameter::new(CONNECTION_STRING_PARAMETER, "Connection_OdbcString")
                .hint("Connection_OdbcString_Hint"),
            ConnectionParameter::new(USERNAME_PARAMETER, "Connection_Username"),
            ConnectionParameter::new(PASSWORD_PARAMETER, "Connection_Password")
                .kind(ConnectionParameterKind::Password),
        ]
    }

    /// A connection string that makes the driver manager load or write a file is never taken
    /// from an imported file ([`touches_files`]).
    fn executable_parameters(&self, descriptor: &ConnectionDescriptor) -> Vec<String> {
        let text = descriptor.parameter(CONNECTION_STRING_PARAMETER, "");
        let flagged = match OdbcConnectionString::parse(&text) {
            Ok(parsed) => parsed.touches_files(),
            // Unparsable: nothing proves it safe.
            Err(_) => !text.trim().is_empty(),
        };
        if flagged {
            vec![CONNECTION_STRING_PARAMETER.to_string()]
        } else {
            Vec::new()
        }
    }

    /// The connection string with the password masked; empty when no target was given.
    fn describe_connection(&self, descriptor: &ConnectionDescriptor) -> String {
        Self::connection_string(descriptor)
            .map(|c| c.render_masked())
            .unwrap_or_default()
    }

    fn connect(
        &self,
        descriptor: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<Box<dyn DriverConnection>> {
        let connection_string = Self::connection_string(descriptor)?;
        cancel.check()?;
        Ok(Box::new(OdbcConnection::open(&connection_string.render())?))
    }

    fn catalog(&self) -> Arc<dyn CatalogReader> {
        Arc::new(OdbcCatalogReader)
    }

    fn scripter(&self) -> Arc<dyn ObjectScripter> {
        Arc::new(OdbcObjectScripter)
    }

    fn exception_translators(&self) -> Vec<Arc<dyn gogosql_abstractions::ExceptionTranslator>> {
        vec![errors::translator()]
    }
}
