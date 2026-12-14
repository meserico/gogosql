//! Abstract Factory: an engine is a family of collaborating objects (dialect, driver connection,
//! catalogue reader, scripter, plan reader) produced by one [`DatabaseProvider`].

use crate::driver::DriverConnection;
use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ConnectionParameter, ExceptionTranslator,
    ExecutionPlan, GgsResult, ImportedConnection, MetadataNode, MetadataNodeKind, ObjectDetail,
    ProviderCapabilities, ProviderId, RoutineDefinition, ScriptKind, ServerInfo, TableDefinition,
    Value,
};
use gogosql_sql::Dialect;
use std::sync::Arc;

pub trait DatabaseProvider: Send + Sync {
    fn id(&self) -> ProviderId;
    /// Localization key of the engine's name, e.g. `Provider_Sqlite`.
    fn display_name_key(&self) -> &'static str;
    fn capabilities(&self) -> ProviderCapabilities;
    fn dialect(&self) -> Arc<dyn Dialect>;
    /// The fields of the connection form, in display order.
    fn connection_parameters(&self) -> Vec<ConnectionParameter>;
    /// Reads a connection string the user pasted (the engine's `keyword=value;` form, its
    /// URI…) into this engine's form values, listing what it understood and what it left out.
    /// **Strategy** (GoF): each engine brings its own reader, chosen through the provider; the
    /// default reads nothing ([`crate::errors::import_not_supported`]). A reader that fills no
    /// field fails with [`crate::errors::import_nothing_recognised`].
    fn import_connection_string(&self, _text: &str) -> GgsResult<ImportedConnection> {
        Err(crate::errors::import_not_supported())
    }
    /// A connection string without secrets, for diagnostics.
    fn describe_connection(&self, descriptor: &ConnectionDescriptor) -> String;
    /// The engine's own parameters of `descriptor` whose value makes connecting load or run
    /// code (a driver library named by path): never taken from an imported file. The options
    /// every engine shares are in `connection_options::EXECUTABLE_OPTION_NAMES`.
    fn executable_parameters(&self, _descriptor: &ConnectionDescriptor) -> Vec<String> {
        Vec::new()
    }
    /// Whether the descriptor's database lives inside one connection only (SQLite or DuckDB in
    /// memory), so a second connection would open a different, empty database. Work that would
    /// otherwise run on a private connection ([`crate::Session::open_side_connection`]) then
    /// runs on the session's own. `false` by default.
    fn database_is_per_connection(&self, _descriptor: &ConnectionDescriptor) -> bool {
        false
    }

    /// The database a connection of `descriptor` opens, on engines whose object explorer lists
    /// several databases of one server under the connection (SQL Server): the tree then shows
    /// this one first, then those added with "Add database…" (see
    /// [`crate::Session::explorer_roots`]). `None`, the default, keeps the tree as the catalogue
    /// reader's roots.
    fn default_database(&self, _descriptor: &ConnectionDescriptor) -> Option<String> {
        None
    }

    /// Whether the connection editor offers "Show all databases": the engine can list every
    /// database of the server under one connection (see
    /// [`gogosql_abstractions::connection_options::show_all_databases`]). `false` by default.
    fn can_show_all_databases(&self) -> bool {
        false
    }

    /// **Template Method** (GoF) hook: the catalogue's roots as the object explorer shows them
    /// for `descriptor`, on engines without the database level of [`Self::default_database`].
    /// The other callers of the roots (schema pickers, compare, transfer) keep them all. The
    /// default shows them as they are.
    fn explorer_roots(
        &self,
        roots: Vec<MetadataNode>,
        _descriptor: &ConnectionDescriptor,
    ) -> Vec<MetadataNode> {
        roots
    }

    /// `descriptor` changed to open database `name` of the same server, for the session the
    /// explorer reads and works on that database through, so the user's own session never
    /// switches database. `None` where the engine does not list databases (the default).
    fn database_descriptor(
        &self,
        _descriptor: &ConnectionDescriptor,
        _name: &str,
    ) -> Option<ConnectionDescriptor> {
        None
    }

    /// Whether running `sql` may change what [`DatabaseProvider::dialect_for_connection`]
    /// read from the connection (MySQL: `SET sql_mode`, `SET time_zone`). After such a statement
    /// the session asks for the connection's dialect again before the next one runs; changes the
    /// text does not show (inside a procedure) come from
    /// [`crate::DriverConnection::take_session_variables_changed`]. `false` by default.
    fn statement_changes_dialect(&self, _sql: &str) -> bool {
        false
    }

    /// Opens a new driver connection. The descriptor's `Password` parameter, when the engine has
    /// one, has already been filled from the secret store.
    fn connect(
        &self,
        descriptor: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<Box<dyn DriverConnection>>;
    /// The dialect to use once the server is known (MariaDB vs MySQL, version quirks).
    fn dialect_for_server(&self, _server: &ServerInfo) -> Arc<dyn Dialect> {
        self.dialect()
    }
    /// The dialect to use for this connection, where the session's own settings matter as well
    /// as the server (MySQL `sql_mode` with `NO_BACKSLASH_ESCAPES` changes how strings are read).
    /// Sessions should call this after `server_info`; the default asks `dialect_for_server`.
    /// (Additive: added by the MySQL provider.) Every statement it sends goes through `limits`
    /// ([`PlanLimits::query`]), so the read is bounded by the session's cancel and a timeout; a
    /// read that fails is an error, so the session keeps the dialect it has.
    fn dialect_for_connection(
        &self,
        server: &ServerInfo,
        _connection: &mut dyn DriverConnection,
        _limits: PlanLimits<'_>,
    ) -> GgsResult<Arc<dyn Dialect>> {
        Ok(self.dialect_for_server(server))
    }
    fn catalog(&self) -> Arc<dyn CatalogReader>;
    fn scripter(&self) -> Arc<dyn ObjectScripter>;
    fn plan_reader(&self) -> Option<Arc<dyn PlanReader>> {
        None
    }
    /// Turns read-only on at the engine level after connecting, where the engine supports it.
    /// The classifier guard runs regardless.
    fn apply_read_only(&self, _connection: &mut dyn DriverConnection) -> GgsResult<()> {
        Ok(())
    }
    /// Activity monitor / session manager: a query listing the server's
    /// sessions; its first column must be the id `kill_session_sql` takes. `None` where the
    /// engine has no such view (SQLite, DuckDB).
    fn activity_query(&self) -> Option<&'static str> {
        None
    }
    /// The statement ending another server session, where the engine allows it.
    fn kill_session_sql(&self, _session_id: &str) -> Option<String> {
        None
    }
    /// The engine's administration strategy (rename, maintenance, backup, users, admin views).
    /// The built-in strategy follows the provider id; a provider may return its own.
    fn admin(&self) -> Arc<dyn crate::admin::ObjectAdmin> {
        Arc::new(crate::admin::for_provider(&self.id()))
    }

    /// The engine's routine debugger, or the localization key of why it has none. The built-in
    /// choice follows the provider id: PostgreSQL through pldebugger, Oracle through JDWP, SQL
    /// Server and MySQL through the emulated debugger.
    fn debugger(&self) -> Result<Arc<dyn crate::debugger::RoutineDebugger>, &'static str> {
        crate::debugger::for_engine(crate::admin::Engine::of(&self.id()))
    }

    /// The engine's own links of the error-translation chain (Chain of Responsibility), asked
    /// before the generic `DbExceptionTranslator`; typically one
    /// `DbExceptionTranslator::engine("GGS-PG-0001", rules)`.
    fn exception_translators(&self) -> Vec<Arc<dyn ExceptionTranslator>> {
        Vec::new()
    }
}

/// Strategy reading one engine's catalogue. Caching and invalidation live in the session, so an
/// implementation simply queries.
pub trait CatalogReader: Send + Sync {
    fn roots(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        descriptor: &ConnectionDescriptor,
    ) -> GgsResult<Vec<MetadataNode>>;
    fn children(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Vec<MetadataNode>>;
    fn detail(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _node: &MetadataNode,
    ) -> GgsResult<Option<ObjectDetail>> {
        Ok(None)
    }
    fn routine_definition(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _node: &MetadataNode,
    ) -> GgsResult<Option<RoutineDefinition>> {
        Ok(None)
    }
    fn table_definition(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _node: &MetadataNode,
    ) -> GgsResult<Option<TableDefinition>> {
        Ok(None)
    }
    /// The names of the collations a column can be given, sorted, for the table designer's
    /// Collation field; empty where the engine has none to list (the default).
    fn collations(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
    ) -> GgsResult<Vec<String>> {
        Ok(Vec::new())
    }
    /// The foreign keys of other tables that point at table `table` of schema `schema`, read
    /// with one query of the catalogue, ordered by table, key and column position. `None` where
    /// the engine has no such query (the default): the caller then reads every table's
    /// definition instead.
    fn referencing_keys(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _schema: &str,
        _table: &str,
    ) -> GgsResult<Option<Vec<crate::information_schema::ReferencingKey>>> {
        Ok(None)
    }
    /// The databases of the server the login can open, sorted by name, for "Databases in the
    /// tree…"; `None` where the engine does not list databases in the explorer (the default).
    fn accessible_databases(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
    ) -> GgsResult<Option<Vec<String>>> {
        Ok(None)
    }
    /// Finds tables, views and routines whose name contains `text` (case ignored) anywhere on the
    /// server, at most `limit` of them, so the explorer can reveal objects it never loaded.
    /// `None` where the engine cannot be asked (the default). (Additive.)
    fn find_objects(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _text: &str,
        _limit: usize,
    ) -> GgsResult<Option<Vec<FoundObject>>> {
        Ok(None)
    }
}

/// An object [`CatalogReader::find_objects`] found: where it is and what it is, for the session
/// to find again in the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundObject {
    pub schema: Option<String>,
    pub name: String,
    pub kind: MetadataNodeKind,
}

/// Runs a find query whose rows are `(schema, name, kind code)`, the code one of `T` (table),
/// `V` (view), `M` (materialized view), `P` (procedure) or `F` (function). `{p0}`, `{p1}`, …
/// in `template` become the engine's parameter references, each bound to the pattern, and
/// `{limit}` the row cap. The pattern is the lower-cased text escaped by the dialect's rule
/// ([`crate::text_search::like_contains`]: `[` is a wildcard on SQL Server only), for a
/// template stating `ESCAPE '!'`.
pub fn run_find_query(
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    template: &str,
    text: &str,
    limit: usize,
) -> GgsResult<Vec<FoundObject>> {
    let pattern = crate::text_search::like_contains(dialect, &text.trim().to_lowercase());
    let mut sql = template.replace("{limit}", &limit.to_string());
    let mut params = Vec::new();
    let mut index = 0;
    while sql.contains(&format!("{{p{index}}}")) {
        let name = format!("p{index}");
        sql = sql.replace(&format!("{{{name}}}"), &dialect.parameter_reference(&name));
        params.push((
            dialect.parameter_binding_name(&name),
            Value::Text(pattern.clone()),
        ));
        index += 1;
    }
    let (_, rows) = conn.query(&sql, &params)?;
    let text_at = crate::information_schema::text;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let name = text_at(row, 1)?;
            let kind = match text_at(row, 2)?.trim() {
                "V" => MetadataNodeKind::View,
                "M" => MetadataNodeKind::MaterializedView,
                "P" => MetadataNodeKind::Procedure,
                "F" => MetadataNodeKind::Function,
                _ => MetadataNodeKind::Table,
            };
            Some(FoundObject {
                schema: text_at(row, 0).filter(|s| !s.is_empty()),
                name,
                kind,
            })
        })
        .take(limit)
        .collect())
}

/// Writes CREATE / SELECT / DROP scripts for catalogue objects.
pub trait ObjectScripter: Send + Sync {
    fn can_script(&self, node: &MetadataNode, kind: ScriptKind) -> bool;
    fn script(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        kind: ScriptKind,
    ) -> GgsResult<Option<String>>;
}

/// The limits a plan request (or a read of the session's dialect) runs under: the user's Stop
/// and the command timeout. A reader
/// sends every statement through [`PlanLimits::run`] (or [`PlanLimits::query`]), so the driver's
/// own guard around [`DriverConnection::run`] (a **Decorator** over each server call) bounds
/// EXPLAIN exactly as it bounds a query.
#[derive(Clone, Copy)]
pub struct PlanLimits<'a> {
    pub cancel: &'a CancellationToken,
    /// Zero disables the timeout.
    pub timeout_seconds: u32,
}

impl<'a> PlanLimits<'a> {
    pub fn new(cancel: &'a CancellationToken, timeout_seconds: u32) -> Self {
        Self {
            cancel,
            timeout_seconds,
        }
    }

    /// The options every plan statement runs with.
    pub fn options(&self) -> crate::driver::CommandOptions {
        crate::driver::CommandOptions {
            timeout_seconds: self.timeout_seconds,
            ..Default::default()
        }
    }

    /// Runs one plan statement within the limits.
    pub fn run(
        &self,
        conn: &mut dyn DriverConnection,
        sql: &str,
    ) -> GgsResult<(Vec<crate::driver::DriverResult>, Vec<String>)> {
        self.run_capped(conn, sql, 0)
    }

    /// [`Self::run`] keeping at most `max_rows` rows of each result (zero for all); the rest is
    /// read off the wire and dropped.
    pub fn run_capped(
        &self,
        conn: &mut dyn DriverConnection,
        sql: &str,
        max_rows: usize,
    ) -> GgsResult<(Vec<crate::driver::DriverResult>, Vec<String>)> {
        self.cancel.check()?;
        let options = crate::driver::CommandOptions {
            max_rows,
            ..self.options()
        };
        conn.run(sql, &[], &options, self.cancel)
    }

    /// The first result set of one plan statement, within the limits.
    pub fn query(
        &self,
        conn: &mut dyn DriverConnection,
        sql: &str,
    ) -> GgsResult<(Vec<crate::driver::DriverColumn>, Vec<Vec<Value>>)> {
        let (results, _) = self.run(conn, sql)?;
        Ok(results
            .into_iter()
            .find_map(|r| match r {
                crate::driver::DriverResult::Rows { columns, rows, .. } => Some((columns, rows)),
                crate::driver::DriverResult::Affected(_) => None,
            })
            .unwrap_or_default())
    }
}

/// Asks the engine for its plan; never reads the SQL itself. Every statement it sends runs
/// within the given [`PlanLimits`].
pub trait PlanReader: Send + Sync {
    fn explain(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        sql: &str,
        limits: PlanLimits<'_>,
    ) -> GgsResult<ExecutionPlan>;

    /// The plan with options (EXPLAIN ANALYZE, BUFFERS…); an engine that does not understand
    /// them answers with the plain plan.
    fn explain_with(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        sql: &str,
        _options: gogosql_abstractions::PlanOptions,
        limits: PlanLimits<'_>,
    ) -> GgsResult<ExecutionPlan> {
        self.explain(conn, dialect, sql, limits)
    }

    /// Whether `explain_with` can run the statement and report the real plan.
    fn supports_analyze(&self) -> bool {
        false
    }
}
