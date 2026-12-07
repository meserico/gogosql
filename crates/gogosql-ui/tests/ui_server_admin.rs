//! Headless UI tests of the server administration additions: the activity monitor's tabs and
//! session ending (over SQLite wrapped to list sessions), the Overview charts, the Variables and
//! Sizes tabs of Server properties, the job editor's preview, and column privileges in the
//! grant wizard (the existing column grants read back, pre-ticked and revoked).

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ConnectionParameter, GgsResult, MetadataNode,
    MetadataNodeKind, ProviderCapabilities, ProviderId,
};
use gogosql_data::{CatalogReader, DatabaseProvider, DriverConnection, ObjectScripter, Session};
use gogosql_ui::documents::Document;
use gogosql_ui::documents::activity_monitor::{ActivityMonitorDocument, overview_charts};
use gogosql_ui::overlays::Overlay;
use gogosql_ui::state::AppState;
use std::sync::Arc;

mod common;

/// **Decorator** (GoF): SQLite with a sessions view, so the monitor has rows to show and end.
struct WithSessions(Arc<dyn DatabaseProvider>);

impl DatabaseProvider for WithSessions {
    fn id(&self) -> ProviderId {
        self.0.id()
    }
    fn display_name_key(&self) -> &'static str {
        self.0.display_name_key()
    }
    fn capabilities(&self) -> ProviderCapabilities {
        self.0.capabilities()
    }
    fn dialect(&self) -> Arc<dyn gogosql_sql::Dialect> {
        self.0.dialect()
    }
    fn connection_parameters(&self) -> Vec<ConnectionParameter> {
        self.0.connection_parameters()
    }
    fn describe_connection(&self, d: &ConnectionDescriptor) -> String {
        self.0.describe_connection(d)
    }
    fn connect(
        &self,
        d: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<Box<dyn DriverConnection>> {
        self.0.connect(d, cancel)
    }
    fn catalog(&self) -> Arc<dyn CatalogReader> {
        self.0.catalog()
    }
    fn scripter(&self) -> Arc<dyn ObjectScripter> {
        self.0.scripter()
    }
    fn activity_query(&self) -> Option<&'static str> {
        Some("SELECT 7 AS pid, 'active' AS state UNION ALL SELECT 9, 'idle'")
    }
    fn kill_session_sql(&self, id: &str) -> Option<String> {
        (id == "7").then(|| "SELECT 1".to_string())
    }
}

/// **Decorator** (GoF): SQLite speaking another engine's administration strategy (PostgreSQL's,
/// with an attached `information_schema.column_privileges` so the real catalogue query reads
/// column grants; or Oracle's, for its password rules).
struct WithColumnGrants(Arc<dyn DatabaseProvider>, &'static str);

impl DatabaseProvider for WithColumnGrants {
    fn id(&self) -> ProviderId {
        self.0.id()
    }
    fn display_name_key(&self) -> &'static str {
        self.0.display_name_key()
    }
    fn capabilities(&self) -> ProviderCapabilities {
        self.0.capabilities()
    }
    fn dialect(&self) -> Arc<dyn gogosql_sql::Dialect> {
        self.0.dialect()
    }
    fn connection_parameters(&self) -> Vec<ConnectionParameter> {
        self.0.connection_parameters()
    }
    fn describe_connection(&self, d: &ConnectionDescriptor) -> String {
        self.0.describe_connection(d)
    }
    fn connect(
        &self,
        d: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<Box<dyn DriverConnection>> {
        self.0.connect(d, cancel)
    }
    fn catalog(&self) -> Arc<dyn CatalogReader> {
        self.0.catalog()
    }
    fn scripter(&self) -> Arc<dyn ObjectScripter> {
        self.0.scripter()
    }
    fn admin(&self) -> Arc<dyn gogosql_data::admin::ObjectAdmin> {
        Arc::new(gogosql_data::admin::for_provider(&ProviderId::new(self.1)))
    }
}

fn grants_session(dir: &std::path::Path) -> Arc<Session> {
    let sqlite = gogosql_providers::registry()
        .get_required(&ProviderId::new("sqlite"))
        .unwrap();
    let s = Arc::new(Session::new(
        Arc::new(WithColumnGrants(sqlite, "postgresql")),
        descriptor(dir),
    ));
    s.open(&CancellationToken::none()).unwrap();
    for sql in [
        "create table t (id integer, name text, price real)",
        "attach database ':memory:' as information_schema",
        "create table information_schema.column_privileges (grantor text, grantee text, table_schema text, table_name text, column_name text, privilege_type text)",
        "insert into information_schema.column_privileges values \
         ('postgres', 'bob', 'main', 't', 'name', 'SELECT'), \
         ('postgres', 'bob', 'main', 't', 'price', 'UPDATE'), \
         ('postgres', 'amy', 'main', 't', 'id', 'SELECT'), \
         ('postgres', 'amy', 'main', 'other', 'id', 'SELECT')",
    ] {
        s.with_connection(|c| c.execute(sql, &[])).unwrap();
    }
    s
}

fn descriptor(dir: &std::path::Path) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "local".into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: [(
            "DataSource".to_string(),
            dir.join("admin.db").to_string_lossy().into_owned(),
        )]
        .into_iter()
        .collect(),
        environment: Default::default(),
        is_read_only: false,
    }
}

fn session(dir: &std::path::Path, wrap: bool) -> Arc<Session> {
    let sqlite = gogosql_providers::registry()
        .get_required(&ProviderId::new("sqlite"))
        .unwrap();
    let provider: Arc<dyn DatabaseProvider> = if wrap {
        Arc::new(WithSessions(sqlite))
    } else {
        sqlite
    };
    let s = Arc::new(Session::new(provider, descriptor(dir)));
    s.open(&CancellationToken::none()).unwrap();
    s.with_connection(|c| c.execute("create table t (id integer, name text, price real)", &[]))
        .unwrap();
    s
}

/// A harness drawing `draw` with an application state.
fn harness<T: 'static>(
    make: impl Fn(&std::path::Path) -> T + 'static,
    draw: impl Fn(&mut T, &mut egui::Ui, &mut AppState) + 'static,
) -> Harness<'static, (Option<(AppState, T)>, tempfile::TempDir)> {
    Harness::builder()
        .with_size([1100.0, 760.0])
        .build_ui_state(
            move |ui, s: &mut (Option<(AppState, T)>, tempfile::TempDir)| {
                if !common::ready(ui) {
                    return;
                }
                let dir = s.1.path().to_path_buf();
                let (app, thing) = s.0.get_or_insert_with(|| {
                    let paths = gogosql_core::AppPaths::with_user_data_dir(&dir);
                    let stores =
                        gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                    (AppState::new(ui.ctx().clone(), paths, stores), make(&dir))
                });
                draw(thing, ui, app);
            },
            (None, tempfile::tempdir().unwrap()),
        )
}

fn wait<S>(h: &mut Harness<'_, S>, label: &str) {
    for _ in 0..300 {
        h.step();
        if h.query_by_label_contains(label).is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("`{label}` never showed");
}

#[test]
fn the_monitor_ends_only_sessions_the_engine_can_end() {
    let mut h = harness(
        |dir| ActivityMonitorDocument::new(1, session(dir, true)),
        |doc, ui, app| doc.ui(ui, app),
    );
    h.run_steps(3);
    wait(&mut h, "idle");
    h.check_accessibility();
    // SQLite keeps no statistics nor lock views: those tabs are disabled.
    assert!(h.get_by_label("Overview").accesskit_node().is_disabled());
    assert!(
        h.get_by_label("Locks and blocking")
            .accesskit_node()
            .is_disabled()
    );
    assert!(h.get_by_label("End session").accesskit_node().is_disabled());
    h.get_by_label("idle").click();
    h.run_steps(2);
    // Session 9 is not one the engine's kill statement takes.
    assert!(h.get_by_label("End session").accesskit_node().is_disabled());
    h.get_by_label("active").click();
    h.run_steps(2);
    assert!(!h.get_by_label("End session").accesskit_node().is_disabled());
}

#[test]
fn the_overview_draws_three_charts_with_their_latest_values() {
    use gogosql_data::monitor::{Counters, Sample};
    let mut h = harness(
        |_| {
            let a = Counters {
                connections: 3.0,
                transactions: 100.0,
                ..Default::default()
            };
            let b = Counters {
                connections: 5.0,
                active: 2.0,
                transactions: 160.0,
                reads: 8.0,
                ..Default::default()
            };
            std::collections::VecDeque::from(vec![
                Sample::between(&a, &a, 2.0),
                Sample::between(&a, &b, 2.0),
            ])
        },
        |history, ui, _| overview_charts(ui, history),
    );
    h.run_steps(3);
    assert!(
        h.query_by_label_contains("Connections: all 5, active 2")
            .is_some()
    );
    assert!(
        h.query_by_label_contains("Transactions per second: transactions 30")
            .is_some()
    );
    assert!(
        h.query_by_label_contains("I/O per second: reads 4, writes 0")
            .is_some()
    );
}

#[test]
fn server_properties_list_variables_and_sizes_in_tabs() {
    let mut h = harness(
        |dir| gogosql_ui::overlays::server_properties::ServerProperties::new(session(dir, false)),
        |dialog, ui, app| {
            dialog.ui(ui, app);
        },
    );
    h.run_steps(3);
    h.get_by_label("Variables").click();
    wait(&mut h, "journal_mode");
    h.check_accessibility();
    assert!(h.get_by_label("Set value").accesskit_node().is_disabled());
    h.get_by_label("journal_mode").click();
    h.run_steps(3);
    assert!(!h.get_by_label("Set value").accesskit_node().is_disabled());
    h.get_by_label("Sizes").click();
    wait(&mut h, "page_size");
    assert!(h.query_by_label("Table sizes").is_some());
}

#[test]
fn the_job_editor_previews_the_scheduler_statements() {
    use gogosql_data::jobs::JobFlavour;
    let mut h = harness(
        |dir| {
            gogosql_ui::admin::jobs::JobEditor::create(
                session(dir, false),
                vec![JobFlavour::PgCron],
            )
            .unwrap()
        },
        |editor, ui, app| {
            editor.ui(ui, app);
        },
    );
    h.run_steps(3);
    h.check_accessibility();
    assert!(
        h.query_by_label_contains("Type the SQL the job runs")
            .is_some()
    );
    assert!(
        h.get_by_label("Review and apply…")
            .accesskit_node()
            .is_disabled()
    );
    h.get_by_role_and_label(egui::accesskit::Role::MultilineTextInput, "SQL to run")
        .click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::MultilineTextInput, "SQL to run")
        .type_text("VACUUM");
    h.run_steps(3);
    assert!(
        h.query_by_label_contains("Type the SQL the job runs")
            .is_none()
    );
    assert!(
        !h.get_by_label("Review and apply…")
            .accesskit_node()
            .is_disabled()
    );
}

#[test]
fn the_grant_wizard_says_when_columns_cannot_be_chosen() {
    let mut h = harness(
        |dir| {
            let mut table = MetadataNode::new("t", "t", MetadataNodeKind::Table);
            table.qualified_name = Some("\"t\"".into());
            gogosql_ui::admin::users::UsersAndRoles::grant_on(session(dir, false), vec![table])
        },
        |dialog, ui, app| {
            dialog.ui(ui, app);
        },
    );
    h.run_steps(4);
    assert!(
        h.query_by_label_contains("This engine has no column privileges")
            .is_some()
    );
}

#[test]
fn the_grant_wizard_lists_pre_ticks_and_revokes_existing_column_grants() {
    use egui::accesskit::Role;
    let mut h = harness(
        |dir| {
            let mut table = MetadataNode::new("t", "t", MetadataNodeKind::Table);
            table.schema_name = Some("main".into());
            table.qualified_name = Some("\"main\".\"t\"".into());
            gogosql_ui::admin::users::UsersAndRoles::grant_on(grants_session(dir), vec![table])
        },
        |dialog, ui, app| {
            dialog.ui(ui, app);
        },
    );
    h.run_steps(3);
    wait(&mut h, "Revoke UPDATE from bob");
    h.check_accessibility();
    assert!(h.query_by_label("Existing column grants").is_some());
    // Only this table's grants are listed.
    assert_eq!(
        h.query_all_by_label_contains("Revoke SELECT from").count(),
        2
    );
    let ticked = |h: &Harness<'_, _>, role, label| {
        h.get_by_role_and_label(role, label)
            .accesskit_node()
            .toggled()
            .is_some_and(|t| t == egui::accesskit::Toggled::True)
    };
    assert!(!ticked(&h, Role::CheckBox, "UPDATE"));
    h.get_by_role_and_label(Role::TextInput, "User or role")
        .click();
    h.run_steps(1);
    h.get_by_role_and_label(Role::TextInput, "User or role")
        .type_text("bob");
    h.run_steps(3);
    // bob's privileges and columns are ticked.
    assert!(ticked(&h, Role::CheckBox, "UPDATE"));
    assert!(ticked(&h, Role::CheckBox, "SELECT"));
    assert!(ticked(&h, Role::CheckBox, "name"));
    assert!(ticked(&h, Role::CheckBox, "price"));
    assert!(!ticked(&h, Role::CheckBox, "id"));
    assert!(!h.state().0.as_ref().unwrap().0.has_commands());
    h.get_by_label("Revoke UPDATE from bob").click();
    h.run_steps(2);
    assert!(h.state().0.as_ref().unwrap().0.has_commands());
}

#[test]
fn the_user_wizard_says_why_an_oracle_password_is_refused() {
    use egui::accesskit::Role;
    let mut h = harness(
        |dir| {
            let sqlite = gogosql_providers::registry()
                .get_required(&ProviderId::new("sqlite"))
                .unwrap();
            let s = Arc::new(Session::new(
                Arc::new(WithColumnGrants(sqlite, "oracle")),
                descriptor(dir),
            ));
            s.open(&CancellationToken::none()).unwrap();
            gogosql_ui::admin::users::UsersAndRoles::new(s)
        },
        |dialog, ui, app| {
            dialog.ui(ui, app);
        },
    );
    h.run_steps(3);
    let enabled =
        |h: &Harness<'_, _>| !h.get_by_label("Preview SQL").accesskit_node().is_disabled();
    for (label, text) in [("User or role", "bob"), ("Password", "ok")] {
        h.get_by_role_and_label(Role::TextInput, label).click();
        h.run_steps(1);
        h.get_by_role_and_label(Role::TextInput, label)
            .type_text(text);
        h.run_steps(2);
    }
    assert!(enabled(&h));
    assert!(h.query_by_label_contains("double quote").is_none());
    h.get_by_role_and_label(Role::TextInput, "Password")
        .type_text("\"x");
    h.run_steps(2);
    assert!(
        h.query_by_label_contains("Oracle passwords cannot contain")
            .is_some()
    );
    assert!(!enabled(&h));
}
