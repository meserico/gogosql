//! In-memory fakes shared by this crate's tests: a dialect, a scripted driver connection and a
//! provider producing it.

use crate::driver::{
    CancelHandle, ColumnOrigin, CommandOptions, DriverColumn, DriverConnection, DriverResult,
    Parameter,
};
use crate::provider::{CatalogReader, DatabaseProvider, ObjectScripter};
use crate::scripting::ScripterTemplate;
use gogosql_abstractions::{
    CancellationToken, ColumnDefinition, ConnectionDescriptor, ConnectionParameter, GgsError,
    GgsResult, MetadataNode, MetadataNodeKind, ProviderCapabilities, ProviderId, ServerInfo,
    SplitterOptions, TableDefinition, Value, ValueKind,
};
use gogosql_sql::{AnsiDdlGenerator, DdlGenerator, Dialect};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

pub struct TestDialect;

impl Dialect for TestDialect {
    fn provider_id(&self) -> ProviderId {
        ProviderId::new("fake")
    }
    fn splitter_options(&self) -> &SplitterOptions {
        static OPTIONS: OnceLock<SplitterOptions> = OnceLock::new();
        OPTIONS.get_or_init(SplitterOptions::ansi)
    }
    fn keywords(&self) -> &[&'static str] {
        &["SELECT", "FROM", "WHERE", "UPDATE"]
    }
    fn ddl(&self) -> &dyn DdlGenerator {
        static DDL: OnceLock<AnsiDdlGenerator> = OnceLock::new();
        DDL.get_or_init(AnsiDdlGenerator::default)
    }
}

pub fn descriptor(read_only: bool) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "fake".into(),
        provider_id: ProviderId::new("fake"),
        parameters: BTreeMap::new(),
        environment: Default::default(),
        is_read_only: read_only,
    }
}

pub type Handler =
    dyn Fn(&str, &[Parameter]) -> GgsResult<(Vec<DriverResult>, Vec<String>)> + Send + Sync;

/// What every fake connection of one provider shares, so a test can look inside.
pub struct FakeServer {
    /// Every command, in order: statement text, or `BEGIN` / `COMMIT` / `ROLLBACK` for the
    /// driver's own transaction calls.
    pub log: Mutex<Vec<String>>,
    pub params: Mutex<Vec<Vec<Parameter>>>,
    pub alive: AtomicBool,
    /// What [`DriverConnection::is_abandoned`] answers.
    pub abandoned: AtomicBool,
    pub cancelled: AtomicUsize,
    pub connects: AtomicUsize,
    /// The `Database` parameter of every connect, in order (empty when it has none).
    pub connected_databases: Mutex<Vec<String>>,
    pub last_options: Mutex<Option<CommandOptions>>,
    pub handler: Mutex<Arc<Handler>>,
    /// Streaming yields one result set and a message, then fails.
    pub partial_then_fail: AtomicBool,
    pub savepoints: AtomicBool,
    /// What [`DriverConnection::keeps_cursor_across_commands`] answers.
    pub keeps_cursors: AtomicBool,
    /// What [`DriverConnection::transaction_status`] answers; `None` for an engine that is not asked.
    pub transaction_status: Mutex<Option<crate::driver::ServerTransaction>>,
    /// What [`DriverConnection::take_session_variables_changed`] reports next (then cleared).
    pub session_variables_changed: AtomicBool,
    /// How many times the provider read the connection's dialect.
    pub dialect_reads: AtomicUsize,
    /// Run in the middle of every connect, as another thread acting while a connection is made.
    pub during_connect: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl FakeServer {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            log: Mutex::new(Vec::new()),
            params: Mutex::new(Vec::new()),
            alive: AtomicBool::new(true),
            abandoned: AtomicBool::new(false),
            cancelled: AtomicUsize::new(0),
            connects: AtomicUsize::new(0),
            connected_databases: Mutex::new(Vec::new()),
            last_options: Mutex::new(None),
            handler: Mutex::new(Arc::new(default_handler)),
            partial_then_fail: AtomicBool::new(false),
            savepoints: AtomicBool::new(true),
            keeps_cursors: AtomicBool::new(true),
            transaction_status: Mutex::new(None),
            session_variables_changed: AtomicBool::new(false),
            dialect_reads: AtomicUsize::new(0),
            during_connect: Mutex::new(None),
        })
    }
    pub fn respond(
        &self,
        handler: impl Fn(&str, &[Parameter]) -> GgsResult<(Vec<DriverResult>, Vec<String>)>
        + Send
        + Sync
        + 'static,
    ) {
        *self.handler.lock() = Arc::new(handler);
    }
    pub fn log(&self) -> Vec<String> {
        self.log.lock().clone()
    }
}

/// SELECT returns one keyed row from `people`; `FAIL` fails; anything else affects one row.
pub fn default_handler(sql: &str, _: &[Parameter]) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
    let upper = sql.to_ascii_uppercase();
    if upper.contains("FAIL") {
        return Err(GgsError::Database {
            message: "boom".into(),
            sql_state: Some("42000".into()),
            engine_code: None,
            position: Some(2),
        });
    }
    if upper.starts_with("SELECT") {
        return Ok((
            vec![people_rows(
                vec![vec![Value::Int(1), Value::Text("Ada".into())]],
                false,
            )],
            vec![],
        ));
    }
    Ok((vec![DriverResult::Affected(1)], vec![]))
}

pub fn people_rows(rows: Vec<Vec<Value>>, truncated: bool) -> DriverResult {
    let mut id = DriverColumn::new("id", "INTEGER", ValueKind::Int);
    id.origin = Some(ColumnOrigin {
        table: "people".into(),
        column: "id".into(),
        is_key: true,
        ..Default::default()
    });
    let mut name = DriverColumn::new("name", "TEXT", ValueKind::Text);
    name.origin = Some(ColumnOrigin {
        table: "people".into(),
        column: "name".into(),
        ..Default::default()
    });
    DriverResult::Rows {
        columns: vec![id, name],
        rows,
        truncated,
        describes_source: true,
    }
}

pub struct FakeConnection {
    pub server: Arc<FakeServer>,
}

impl DriverConnection for FakeConnection {
    fn run(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
        cancel.check()?;
        if !self.server.alive.load(Ordering::SeqCst) {
            return Err(GgsError::database("connection lost"));
        }
        self.server.log.lock().push(sql.to_string());
        self.server.params.lock().push(params.to_vec());
        *self.server.last_options.lock() = Some(options.clone());
        let handler = self.server.handler.lock().clone();
        handler(sql, params)
    }
    fn server_info(&mut self) -> GgsResult<ServerInfo> {
        Ok(ServerInfo::new("Fake", "1.2.3", "db"))
    }
    fn begin(&mut self) -> GgsResult<()> {
        self.server.log.lock().push("BEGIN".into());
        Ok(())
    }
    fn commit(&mut self) -> GgsResult<()> {
        self.server.log.lock().push("COMMIT".into());
        Ok(())
    }
    fn rollback(&mut self) -> GgsResult<()> {
        self.server.log.lock().push("ROLLBACK".into());
        Ok(())
    }
    fn cancel_handle(&self) -> Option<CancelHandle> {
        let server = self.server.clone();
        Some(Box::new(move || {
            server.cancelled.fetch_add(1, Ordering::SeqCst);
        }))
    }
    fn is_alive(&mut self) -> bool {
        self.server.alive.load(Ordering::SeqCst)
    }
    fn is_abandoned(&self) -> bool {
        self.server.abandoned.load(Ordering::SeqCst)
    }
    fn transaction_status(&mut self) -> Option<GgsResult<crate::driver::ServerTransaction>> {
        (*self.server.transaction_status.lock()).map(Ok)
    }
    fn run_streaming(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(DriverResult),
        on_message: &mut dyn FnMut(String),
    ) -> GgsResult<()> {
        if self.server.partial_then_fail.load(Ordering::SeqCst) {
            self.server.log.lock().push(sql.to_string());
            on_result(people_rows(
                vec![vec![Value::Int(1), Value::Text("Ada".into())]],
                false,
            ));
            on_message("partial".into());
            return Err(GgsError::database("division by zero"));
        }
        let (results, messages) = self.run(sql, params, options, cancel)?;
        results.into_iter().for_each(&mut *on_result);
        messages.into_iter().for_each(&mut *on_message);
        Ok(())
    }
    fn supports_savepoints(&self) -> bool {
        self.server.savepoints.load(Ordering::SeqCst)
    }
    fn keeps_cursor_across_commands(&self) -> bool {
        self.server.keeps_cursors.load(Ordering::SeqCst)
    }
    fn take_session_variables_changed(&mut self) -> bool {
        self.server
            .session_variables_changed
            .swap(false, Ordering::SeqCst)
    }
}

/// Catalogue: one schema `main` with tables `people` and `pets`; counts its loads.
pub struct FakeCatalog {
    pub loads: AtomicUsize,
}

impl CatalogReader for FakeCatalog {
    /// Finds `pets` (and one object in a schema the tree does not have) for any text in it.
    fn find_objects(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        text: &str,
        _limit: usize,
    ) -> GgsResult<Option<Vec<crate::provider::FoundObject>>> {
        Ok(Some(
            ["pets", "hidden"]
                .iter()
                .filter(|n| n.contains(&text.to_lowercase()))
                .map(|n| crate::provider::FoundObject {
                    schema: Some(if *n == "pets" { "main" } else { "sys" }.into()),
                    name: n.to_string(),
                    kind: MetadataNodeKind::Table,
                })
                .collect(),
        ))
    }
    fn accessible_databases(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
    ) -> GgsResult<Option<Vec<String>>> {
        Ok(Some(vec!["hr".into(), "main".into(), "sales".into()]))
    }
    fn roots(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _descriptor: &ConnectionDescriptor,
    ) -> GgsResult<Vec<MetadataNode>> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        let mut n = MetadataNode::new("schema:main", "main", MetadataNodeKind::Schema);
        n.schema_name = Some("main".into());
        n.has_children = true;
        Ok(vec![n])
    }
    fn children(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Vec<MetadataNode>> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        let relations: &[(&str, MetadataNodeKind)] = match node.kind {
            MetadataNodeKind::Schema => {
                return Ok([("tables", "Metadata_Tables"), ("views", "Metadata_Views")]
                    .iter()
                    .map(|(suffix, key)| {
                        let mut f = MetadataNode::folder(
                            format!("{}/{suffix}", node.id),
                            key,
                            Some(node.id.clone()),
                        );
                        f.schema_name = node.schema_name.clone();
                        f
                    })
                    .collect());
            }
            MetadataNodeKind::Folder if node.id.ends_with("/views") => {
                &[("pet_names", MetadataNodeKind::View)]
            }
            MetadataNodeKind::Folder => &[
                ("people", MetadataNodeKind::Table),
                ("pets", MetadataNodeKind::Table),
            ],
            _ => &[],
        };
        Ok(relations
            .iter()
            .map(|(t, kind)| {
                let mut n = MetadataNode::new(format!("{}/{t}", node.id), *t, *kind);
                n.schema_name = Some("main".into());
                n.parent_id = Some(node.id.clone());
                n.has_children = true;
                n
            })
            .collect())
    }
    /// The columns of each relation, the view `pet_names` included (name and type).
    fn detail(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<gogosql_abstractions::ObjectDetail>> {
        let cols: &[&str] = match node.name.as_str() {
            "people" => &["id", "name", "city"],
            "pets" => &["id", "owner_id", "nickname"],
            "pet_names" => &["nickname"],
            _ => return Ok(None),
        };
        Ok(Some(gogosql_abstractions::ObjectDetail {
            node: node.clone(),
            properties: Vec::new(),
            tables: vec![gogosql_abstractions::DetailTable {
                title_key: "Detail_Columns".into(),
                column_name_keys: vec!["Detail_Column".into(), "Detail_Type".into()],
                rows: cols
                    .iter()
                    .map(|c| vec![c.to_string(), "TEXT".into()])
                    .collect(),
            }],
            source: None,
        }))
    }
    fn table_definition(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<TableDefinition>> {
        let cols: &[&str] = match node.name.as_str() {
            "people" => &["id", "name", "city"],
            "pets" => &["id", "owner_id", "nickname"],
            _ => return Ok(None),
        };
        Ok(Some(TableDefinition {
            name: node.name.clone(),
            schema_name: node.schema_name.clone(),
            columns: cols
                .iter()
                .map(|c| ColumnDefinition::new(*c, "TEXT"))
                .collect(),
            ..Default::default()
        }))
    }
}

pub struct FakeScripter;

impl ScripterTemplate for FakeScripter {
    fn creatable_kinds(&self) -> &[MetadataNodeKind] {
        &[MetadataNodeKind::Table]
    }
    fn selectable_kinds(&self) -> &[MetadataNodeKind] {
        &[MetadataNodeKind::Table, MetadataNodeKind::View]
    }
    fn droppable_kinds(&self) -> &[MetadataNodeKind] {
        &[MetadataNodeKind::Table, MetadataNodeKind::View]
    }
    fn script_create(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _node: &MetadataNode,
        qualified_name: &str,
    ) -> GgsResult<Option<String>> {
        Ok(Some(format!("CREATE TABLE {qualified_name} (id INTEGER)")))
    }
}

pub struct FakeProvider {
    pub server: Arc<FakeServer>,
    pub catalog: Arc<FakeCatalog>,
    pub capabilities: ProviderCapabilities,
    pub fail_connect: AtomicBool,
    /// Offers a plan reader whose EXPLAIN ANALYZE runs the statement (logged), as real engines do.
    pub explains: AtomicBool,
    /// Its database lives in one connection only (an in-memory database).
    pub per_connection: AtomicBool,
    /// Lists the server's databases in the explorer, as SQL Server does: the connection opens its
    /// `Database` parameter (`main` by default).
    pub lists_databases: AtomicBool,
    /// The provider id it answers: `fake`, or a real engine's id so engine-specific paths (the
    /// MCP wrappers) run over the fake driver.
    pub id: &'static str,
}

/// A plan reader that runs the statement it explains, like an analyzed plan does.
struct FakePlanReader;

impl crate::provider::PlanReader for FakePlanReader {
    fn explain(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        sql: &str,
        _limits: crate::provider::PlanLimits<'_>,
    ) -> GgsResult<gogosql_abstractions::ExecutionPlan> {
        conn.execute(sql, &[])?;
        Ok(gogosql_abstractions::ExecutionPlan::default())
    }
    fn supports_analyze(&self) -> bool {
        true
    }
}

impl FakeProvider {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            server: FakeServer::new(),
            catalog: Arc::new(FakeCatalog {
                loads: AtomicUsize::new(0),
            }),
            capabilities: ProviderCapabilities::TRANSACTIONS | ProviderCapabilities::CANCEL_QUERY,
            fail_connect: AtomicBool::new(false),
            explains: AtomicBool::new(false),
            per_connection: AtomicBool::new(false),
            lists_databases: AtomicBool::new(false),
            id: "fake",
        })
    }

    /// A fake answering a real engine's provider id.
    pub fn as_engine(id: &'static str) -> Arc<Self> {
        let fake = Self::new();
        Arc::new(Self {
            server: fake.server.clone(),
            catalog: fake.catalog.clone(),
            capabilities: fake.capabilities,
            fail_connect: AtomicBool::new(false),
            explains: AtomicBool::new(false),
            per_connection: AtomicBool::new(false),
            lists_databases: AtomicBool::new(false),
            id,
        })
    }
}

impl DatabaseProvider for FakeProvider {
    fn id(&self) -> ProviderId {
        ProviderId::new(self.id)
    }
    fn display_name_key(&self) -> &'static str {
        "Provider_Fake"
    }
    fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities
    }
    fn dialect(&self) -> Arc<dyn Dialect> {
        Arc::new(TestDialect)
    }
    fn dialect_for_connection(
        &self,
        _server: &ServerInfo,
        _connection: &mut dyn DriverConnection,
        _limits: crate::provider::PlanLimits<'_>,
    ) -> GgsResult<Arc<dyn Dialect>> {
        self.server.dialect_reads.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(TestDialect))
    }
    fn connection_parameters(&self) -> Vec<ConnectionParameter> {
        Vec::new()
    }
    fn describe_connection(&self, _descriptor: &ConnectionDescriptor) -> String {
        "fake".into()
    }
    fn database_is_per_connection(&self, _descriptor: &ConnectionDescriptor) -> bool {
        self.per_connection.load(Ordering::SeqCst)
    }
    fn default_database(&self, descriptor: &ConnectionDescriptor) -> Option<String> {
        self.lists_databases
            .load(Ordering::SeqCst)
            .then(|| descriptor.parameter("Database", "main"))
    }
    fn database_descriptor(
        &self,
        descriptor: &ConnectionDescriptor,
        name: &str,
    ) -> Option<ConnectionDescriptor> {
        if !self.lists_databases.load(Ordering::SeqCst) {
            return None;
        }
        let mut scoped = descriptor.clone();
        scoped
            .parameters
            .insert("Database".to_string(), name.to_string());
        Some(scoped)
    }
    fn connect(
        &self,
        descriptor: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<Box<dyn DriverConnection>> {
        cancel.check()?;
        let database = descriptor.parameter("Database", "");
        if self.fail_connect.load(Ordering::SeqCst) || database == "gone" {
            return Err(GgsError::database("cannot connect"));
        }
        self.server.connects.fetch_add(1, Ordering::SeqCst);
        self.server.connected_databases.lock().push(database);
        if let Some(during) = self.server.during_connect.lock().as_ref() {
            during();
        }
        Ok(Box::new(FakeConnection {
            server: self.server.clone(),
        }))
    }
    fn plan_reader(&self) -> Option<Arc<dyn crate::provider::PlanReader>> {
        self.explains
            .load(Ordering::SeqCst)
            .then(|| Arc::new(FakePlanReader) as Arc<dyn crate::provider::PlanReader>)
    }
    fn catalog(&self) -> Arc<dyn CatalogReader> {
        self.catalog.clone()
    }
    fn scripter(&self) -> Arc<dyn ObjectScripter> {
        Arc::new(FakeScripter)
    }
    fn activity_query(&self) -> Option<&'static str> {
        Some("SELECT pid, state FROM activity")
    }
    fn kill_session_sql(&self, session_id: &str) -> Option<String> {
        Some(format!("KILL {session_id}"))
    }
}
