//! Headless UI tests of the databases a connection lists in the explorer (as SQL Server's do):
//! the connection's own database shows first and open, an added one is read through its own
//! session, "Add database…" is offered only where the engine lists databases, its dialog offers
//! what is not listed yet and sends the ticked ones, and an added database can be removed.
//!
//! The engine is SQLite behind a **Decorator** (GoF) that lists databases: each "database" is a
//! file of its own, as a server's databases are separate catalogues.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ConnectionParameter, GgsResult, MetadataNode,
    ProviderCapabilities, ProviderId,
};
use gogosql_data::{
    CatalogReader, ConnectionManager, DatabaseProvider, DriverConnection, ObjectScripter,
    ProviderRegistry, Session,
};
use gogosql_sql::Dialect;
use gogosql_ui::commands::AppCommand;
use gogosql_ui::overlays::Overlay;
use gogosql_ui::state::AppState;
use gogosql_ui::tools::Tools;
use std::path::PathBuf;
use std::sync::Arc;

mod common;

const ENGINE: &str = "listing";

/// SQLite whose explorer lists databases: database `name` is the file `name.db` of `dir`.
struct Listing {
    sqlite: Arc<dyn DatabaseProvider>,
    dir: PathBuf,
}

/// The SQLite catalogue, with a server's list of databases.
struct ListingCatalog(Arc<dyn CatalogReader>);

impl CatalogReader for ListingCatalog {
    fn roots(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        descriptor: &ConnectionDescriptor,
    ) -> GgsResult<Vec<MetadataNode>> {
        self.0.roots(conn, dialect, descriptor)
    }
    /// SQLite's catalogue knows its folders by their own ids: it is asked without the database
    /// level the session puts in front, which goes back on what it answers.
    fn children(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Vec<MetadataNode>> {
        let (head, own) = node
            .id
            .strip_prefix("databases/")
            .and_then(|rest| rest.split_once('/'))
            .map(|(database, id)| (format!("databases/{database}/"), id.to_string()))
            .unwrap_or_default();
        let mut bare = node.clone();
        if !head.is_empty() {
            bare.id = own;
        }
        let mut children = self.0.children(conn, dialect, &bare)?;
        for child in &mut children {
            child.id = format!("{head}{}", child.id);
            child.parent_id = Some(node.id.clone());
        }
        Ok(children)
    }
    fn accessible_databases(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
    ) -> GgsResult<Option<Vec<String>>> {
        Ok(Some(vec!["hr".into(), "main".into(), "sales".into()]))
    }
}

impl DatabaseProvider for Listing {
    fn id(&self) -> ProviderId {
        ProviderId::new(ENGINE)
    }
    fn display_name_key(&self) -> &'static str {
        self.sqlite.display_name_key()
    }
    fn capabilities(&self) -> ProviderCapabilities {
        self.sqlite.capabilities()
    }
    fn dialect(&self) -> Arc<dyn Dialect> {
        self.sqlite.dialect()
    }
    fn connection_parameters(&self) -> Vec<ConnectionParameter> {
        self.sqlite.connection_parameters()
    }
    fn describe_connection(&self, d: &ConnectionDescriptor) -> String {
        self.sqlite.describe_connection(d)
    }
    fn default_database(&self, d: &ConnectionDescriptor) -> Option<String> {
        Some(d.parameter("Database", "main"))
    }
    fn database_descriptor(
        &self,
        d: &ConnectionDescriptor,
        name: &str,
    ) -> Option<ConnectionDescriptor> {
        let mut scoped = d.clone();
        scoped.parameters.insert("Database".into(), name.into());
        Some(scoped)
    }
    fn connect(
        &self,
        d: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<Box<dyn DriverConnection>> {
        let database = d.parameter("Database", "main");
        // A database dropped from the server since it was added to the tree.
        if database == "gone" {
            return Err(gogosql_abstractions::GgsError::database(
                "Cannot open database \"gone\" requested by the login.",
            ));
        }
        let mut file = d.clone();
        let path = self.dir.join(format!("{database}.db"));
        file.parameters
            .insert("DataSource".into(), path.to_string_lossy().into_owned());
        self.sqlite.connect(&file, cancel)
    }
    fn catalog(&self) -> Arc<dyn CatalogReader> {
        Arc::new(ListingCatalog(self.sqlite.catalog()))
    }
    fn scripter(&self) -> Arc<dyn ObjectScripter> {
        self.sqlite.scripter()
    }
}

fn listing(dir: &std::path::Path) -> Arc<dyn DatabaseProvider> {
    let sqlite = gogosql_providers::registry()
        .get_required(&ProviderId::new("sqlite"))
        .unwrap();
    Arc::new(Listing {
        sqlite,
        dir: dir.to_path_buf(),
    })
}

fn descriptor(engine: &str, added: &[&str]) -> ConnectionDescriptor {
    let mut d = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "server".into(),
        provider_id: ProviderId::new(engine),
        parameters: [("DataSource".to_string(), ":memory:".to_string())]
            .into_iter()
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    };
    let added: Vec<String> = added.iter().map(|a| a.to_string()).collect();
    gogosql_abstractions::connection_options::set_explorer_databases(&mut d, &added);
    d
}

/// Creates database `name` with table `table` through the provider itself.
fn create(provider: &Arc<dyn DatabaseProvider>, name: &str, table: &str) {
    let mut d = descriptor(ENGINE, &[]);
    d.parameters.insert("Database".into(), name.into());
    let mut conn = provider.connect(&d, &CancellationToken::none()).unwrap();
    conn.execute(&format!("create table {table} (id integer)"), &[])
        .unwrap();
}

struct Screen {
    app: Option<AppState>,
    tools: Tools,
    dir: tempfile::TempDir,
}

fn harness(added: &'static [&'static str]) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        tools: Tools::default(),
        dir: tempfile::tempdir().unwrap(),
    };
    Harness::builder().with_size([700.0, 900.0]).build_ui_state(
        move |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let mut app = AppState::new(ui.ctx().clone(), paths, stores);
                let provider = listing(s.dir.path());
                create(&provider, "main", "orders");
                create(&provider, "sales", "invoices");
                app.connections = Arc::new(ConnectionManager::new(Arc::new(
                    ProviderRegistry::new(vec![provider]),
                )));
                let d = descriptor(ENGINE, added);
                app.connections
                    .connect(&d, &Default::default())
                    .expect("opens");
                Arc::make_mut(&mut app.saved_connections).push(d);
                app
            });
            s.tools.explorer.ui(ui, app);
            let _ = app.take_commands();
        },
        screen,
    )
}

fn has(h: &Harness<'_, Screen>, label: &str) -> bool {
    h.query_all_by_role_and_label(Role::TreeItem, label)
        .next()
        .is_some()
}

fn count(h: &Harness<'_, Screen>, label: &str) -> usize {
    h.query_all_by_role_and_label(Role::TreeItem, label).count()
}

fn wait_for(h: &mut Harness<'_, Screen>, label: &str, n: usize) {
    for _ in 0..400 {
        h.step();
        if count(h, label) >= n {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let items: Vec<String> = h
        .query_all_by_role(Role::TreeItem)
        .map(|n| format!("{n:?}").chars().take(100).collect::<String>())
        .collect();
    panic!("`{label}` never showed {n} times; tree items: {items:?}");
}

fn click(h: &mut Harness<'_, Screen>, label: &str, nth: usize) {
    h.query_all_by_role_and_label(Role::TreeItem, label)
        .nth(nth)
        .unwrap_or_else(|| panic!("no `{label}` #{nth}"))
        .click_accesskit();
    h.run_steps(2);
}

#[test]
fn the_own_database_shows_open_and_an_added_one_reads_its_own_catalogue() {
    let mut h = harness(&["sales"]);
    h.run_steps(3);
    // The own database is open from the start: its schema shows without a click.
    wait_for(&mut h, "Tables", 1);
    assert!(has(&h, "sales"));
    click(&mut h, "Tables", 0);
    wait_for(&mut h, "orders", 1);
    assert!(!has(&h, "invoices"));
    // The added database lists its own tables, read through its own session.
    click(&mut h, "sales", 0);
    wait_for(&mut h, "Tables", 2);
    click(&mut h, "Tables", 1);
    wait_for(&mut h, "invoices", 1);
    assert_eq!(count(&h, "orders"), 1);
    let app = h.state().app.as_ref().unwrap();
    let session = app.connections.sessions()[0].clone();
    assert_eq!(session.database_sessions().len(), 1);
    assert_eq!(
        session.database_sessions()[0].scope_database(),
        Some("sales")
    );
    h.check_accessibility();
}

#[test]
fn add_database_is_offered_only_where_the_engine_lists_databases() {
    let dir = tempfile::tempdir().unwrap();
    let listing_session = Arc::new(Session::new(listing(dir.path()), descriptor(ENGINE, &[])));
    listing_session.open(&CancellationToken::none()).unwrap();
    let sqlite = gogosql_providers::registry()
        .get_required(&ProviderId::new("sqlite"))
        .unwrap();
    let plain = Arc::new(Session::new(sqlite, descriptor("sqlite", &[])));
    plain.open(&CancellationToken::none()).unwrap();
    for (session, offered) in [(listing_session, true), (plain, false)] {
        let mut h = Harness::new_ui_state(
            |ui, s: &mut Arc<Session>| {
                if common::ready(ui) {
                    let _ = gogosql_ui::engine_commands::connection_items(ui, s);
                }
            },
            session,
        );
        h.run_steps(3);
        assert_eq!(
            h.query_by_label_contains("Databases in the tree").is_some(),
            offered
        );
    }
}

struct Dialog {
    app: Option<AppState>,
    dialog: gogosql_ui::overlays::tree_databases::TreeDatabases,
    dir: PathBuf,
    sent: Vec<AppCommand>,
}

/// Waits until the dialog has read the server's databases.
fn wait_for_list(h: &mut Harness<'static, Dialog>) {
    for _ in 0..300 {
        h.step();
        if h.query_by_label("hr").is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the databases were not read");
}

fn dialog_harness(dir: &std::path::Path) -> Harness<'static, Dialog> {
    let session = Arc::new(Session::new(listing(dir), descriptor(ENGINE, &["sales"])));
    session.open(&CancellationToken::none()).unwrap();
    let screen = Dialog {
        app: None,
        dialog: gogosql_ui::overlays::tree_databases::TreeDatabases::new(session),
        dir: dir.to_path_buf(),
        sent: Vec::new(),
    };
    let mut h = Harness::builder().with_size([500.0, 600.0]).build_ui_state(
        |ui, s: &mut Dialog| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(&s.dir);
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                AppState::new(ui.ctx().clone(), paths, stores)
            });
            let _ = s.dialog.ui(ui, app);
            s.sent.extend(app.take_commands());
        },
        screen,
    );
    wait_for_list(&mut h);
    h
}

/// The databases and "Show all databases" the dialog sent with OK.
fn sent(h: &Harness<'static, Dialog>) -> Option<(Vec<String>, bool)> {
    h.state().sent.iter().find_map(|c| match c {
        AppCommand::SetExplorerDatabases {
            connection: _,
            databases,
            show_all,
        } => Some((databases.clone(), *show_all)),
        _ => None,
    })
}

#[test]
fn the_dialog_lists_every_database_and_hides_an_unticked_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = dialog_harness(dir.path());
    // Every database is offered: the connection's own (always listed), the listed one and the
    // others.
    assert!(
        h.query_by_label("main (the connection's database)")
            .is_some()
    );
    assert!(h.query_by_label("sales").is_some());
    assert!(h.query_by_label("hr").is_some());
    // The search narrows the list.
    h.get_by_label("Search databases").type_text("zz");
    h.run_steps(2);
    assert!(h.query_by_label("hr").is_none());
    assert!(
        h.query_by_label("No database matches the search.")
            .is_some()
    );
    // A fresh dialog: untick the listed one, tick another.
    let mut h = dialog_harness(dir.path());
    h.get_by_label("sales").click();
    h.get_by_label("hr").click();
    h.run_steps(2);
    h.get_by_label("OK").click();
    h.run_steps(2);
    assert_eq!(sent(&h), Some((vec!["hr".to_string()], false)));
    // "Show all databases" keeps the ticks for later and lists everything.
    let mut h = dialog_harness(dir.path());
    h.get_by_label("Show all databases").click();
    h.run_steps(2);
    h.get_by_label("OK").click();
    h.run_steps(2);
    assert_eq!(sent(&h), Some((vec!["sales".to_string()], true)));
}

#[test]
fn an_added_database_can_be_removed_but_not_the_own_one() {
    let mut h = harness(&["sales"]);
    h.run_steps(3);
    wait_for(&mut h, "sales", 1);
    // The own database's menu has no "Remove from tree"; the added one's has.
    h.query_all_by_role_and_label(Role::TreeItem, "main")
        .next()
        .unwrap()
        .click_secondary();
    h.run_steps(3);
    assert!(h.query_by_label_contains("Remove from tree").is_none());
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    h.query_all_by_role_and_label(Role::TreeItem, "sales")
        .next()
        .unwrap()
        .click_secondary();
    h.run_steps(3);
    assert!(h.query_by_label_contains("Remove from tree").is_some());
}

#[test]
fn an_added_database_that_cannot_be_opened_shows_the_servers_error() {
    let mut h = harness(&["gone"]);
    h.run_steps(3);
    wait_for(&mut h, "gone", 1);
    click(&mut h, "gone", 0);
    for _ in 0..300 {
        h.step();
        if h.query_by_label_contains("requested by the login")
            .is_some()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // The server's own message, with its code, not a generic "could not read".
    let shown = h
        .query_by_label_contains("requested by the login")
        .expect("the server's error on the node");
    let text = format!("{shown:?}");
    assert!(text.contains("GGS-"), "{text}");
    // The rest of the tree works.
    assert!(has(&h, "Tables"));
}

#[test]
fn a_repeated_transfer_goes_back_to_its_database_or_says_it_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let provider = listing(dir.path());
    create(&provider, "main", "orders");
    let session = Arc::new(Session::new(provider, descriptor(ENGINE, &["sales"])));
    session.open(&CancellationToken::none()).unwrap();
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
    let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
    let mut app = AppState::new(egui::Context::default(), paths, stores);
    use gogosql_ui::overlays::transfer_history::on_database;
    // A transfer of the connection's own database stays on the connection.
    let own = on_database(&mut app, session.clone(), None).unwrap();
    assert_eq!(own.id(), session.id());
    // One of an added database goes back to that database's session.
    let sales = on_database(&mut app, session.clone(), Some("SALES")).unwrap();
    assert_eq!(sales.scope_database(), Some("sales"));
    assert!(app.notifications.history().is_empty());
    // One whose database left the tree is refused, and the user is told which one.
    assert!(on_database(&mut app, session.clone(), Some("hr")).is_none());
    let told = app.notifications.history();
    assert_eq!(told.len(), 1);
    assert_eq!(
        told[0].notification.title_key,
        "TransferHistory_DatabaseGoneTitle"
    );
}
