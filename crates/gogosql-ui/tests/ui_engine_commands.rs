//! Headless UI tests of the engine-only commands: they are gone from the main menus, the
//! connection menu offers LISTEN/NOTIFY on a PostgreSQL connection and not on SQLite, and the
//! command palette lists them only for the active connection's engine.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ConnectionParameter, GgsResult, ProviderCapabilities,
    ProviderId,
};
use gogosql_data::{CatalogReader, DatabaseProvider, DriverConnection, ObjectScripter, Session};
use gogosql_ui::overlays::Overlay;
use gogosql_ui::overlays::palette::Palette;
use gogosql_ui::state::AppState;
use std::sync::Arc;

mod common;

/// **Decorator** (GoF): SQLite reporting another engine's id, so the engine checks see it.
struct As(Arc<dyn DatabaseProvider>, &'static str);

impl DatabaseProvider for As {
    fn id(&self) -> ProviderId {
        ProviderId::new(self.1)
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
}

fn session(engine: &'static str) -> Arc<Session> {
    let sqlite = gogosql_providers::registry()
        .get_required(&ProviderId::new("sqlite"))
        .unwrap();
    let d = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: engine.into(),
        provider_id: ProviderId::new(engine),
        parameters: [("DataSource".to_string(), ":memory:".to_string())]
            .into_iter()
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    };
    let s = Arc::new(Session::new(Arc::new(As(sqlite, engine)), d));
    s.open(&CancellationToken::none()).unwrap();
    s
}

fn app(ui: &egui::Ui, dir: &std::path::Path) -> AppState {
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir);
    let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
    AppState::new(ui.ctx().clone(), paths, stores)
}

#[test]
fn main_menus_hold_no_engine_only_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::builder()
        .with_size([400.0, 1600.0])
        .build_ui_state(
            |ui, s: &mut Option<AppState>| {
                if !common::ready(ui) {
                    return;
                }
                let app = s.get_or_insert_with(|| app(ui, dir.path()));
                gogosql_ui::workspace::menus::view_menu(ui, app);
                gogosql_ui::workspace::menus::database_menu(ui, app, true);
                gogosql_ui::workbench::menus::query_menu(ui, app, true);
                gogosql_ui::workbench::menus::database_menu(ui, app);
                let _ = app.take_commands();
            },
            None,
        );
    h.run_steps(3);
    assert!(h.query_by_label_contains("Open anything").is_some());
    for label in ["LISTEN", "SQLCMD", "Query Store", "Explain analyze"] {
        assert!(
            h.query_by_label_contains(label).is_none(),
            "{label} is in a main menu"
        );
    }
}

#[test]
fn connection_menu_follows_the_engine() {
    for (engine, listen) in [("postgresql", true), ("sqlite", false)] {
        let s = session(engine);
        let mut h = Harness::new_ui_state(
            |ui, s: &mut Arc<Session>| {
                if common::ready(ui) {
                    let _ = gogosql_ui::engine_commands::connection_items(ui, s);
                }
            },
            s,
        );
        h.run_steps(3);
        assert_eq!(
            h.query_by_label_contains("LISTEN").is_some(),
            listen,
            "{engine}"
        );
        assert!(h.query_by_label_contains("Query Store").is_none());
    }
}

#[test]
fn palette_follows_the_active_engine() {
    for (engine, listen, sqlcmd) in [
        ("postgresql", true, false),
        ("sqlserver", false, true),
        ("sqlite", false, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let s = session(engine);
        let mut h = Harness::builder().with_size([700.0, 900.0]).build_ui_state(
            |ui, st: &mut (Option<AppState>, Option<Palette>)| {
                if !common::ready(ui) {
                    return;
                }
                let app = st.0.get_or_insert_with(|| {
                    let mut a = app(ui, dir.path());
                    let registry = gogosql_data::ProviderRegistry::new(vec![s.provider().clone()]);
                    a.connections =
                        Arc::new(gogosql_data::ConnectionManager::new(Arc::new(registry)));
                    let opened = a
                        .connections
                        .connect(s.descriptor(), &Default::default())
                        .expect("opens");
                    a.active_session = Some(opened.id());
                    a
                });
                let p = st.1.get_or_insert_with(|| Palette::new(app, Vec::new()));
                let _ = p.ui(ui, app);
                let _ = app.take_commands();
            },
            (None, None),
        );
        h.run_steps(4);
        h.get_by_role(egui::accesskit::Role::TextInput)
            .type_text(if listen { "LISTEN" } else { "SQLCMD" });
        h.run_steps(4);
        let shown = |h: &Harness<'_, _>, l: &str| h.query_all_by_label_contains(l).next().is_some();
        assert_eq!(shown(&h, "LISTEN /"), listen, "{engine}");
        assert_eq!(shown(&h, "SQLCMD mode"), sqlcmd, "{engine}");
    }
}
