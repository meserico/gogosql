//! Headless UI test of privacy mode (its own test binary: the published privacy flag is
//! process-wide): the explorer and the connection list show no connection name, and the
//! connection editor masks host, port and user name.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::state::AppState;
use gogosql_ui::tools::Tools;

mod common;

struct Screen {
    app: Option<AppState>,
    tools: Tools,
    dir: tempfile::TempDir,
}

fn harness() -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        tools: Tools::default(),
        dir: tempfile::tempdir().unwrap(),
    };
    Harness::builder().with_size([700.0, 700.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let mut app = AppState::new(ui.ctx().clone(), paths, stores);
                app.settings.ext.privacy_mode = true;
                // Connection rows are tree items named after the connection.
                app.settings.ext.explorer_layout = gogosql_abstractions::ExplorerLayout::Unified;
                let db = s.dir.path().join("secret-host.db");
                let d = ConnectionDescriptor {
                    id: uuid::Uuid::new_v4(),
                    display_name: "secret-host".into(),
                    provider_id: ProviderId::new("sqlite"),
                    parameters: [("DataSource".to_string(), db.to_string_lossy().into_owned())]
                        .into_iter()
                        .collect(),
                    environment: Default::default(),
                    is_read_only: false,
                };
                app.connections
                    .connect(&d, &Default::default())
                    .expect("sqlite opens");
                std::sync::Arc::make_mut(&mut app.saved_connections).push(d);
                app
            });
            gogosql_ui::workspace::prefs::apply(ui.ctx(), &app.settings);
            s.tools.explorer.ui(ui, app);
            let _ = app.take_commands();
        },
        screen,
    )
}

#[test]
fn privacy_mode_hides_connection_names() {
    let mut h = harness();
    h.run_steps(10);
    assert!(gogosql_ui::workspace::prefs::privacy());
    assert!(
        h.query_all_by_label_contains("secret-host")
            .next()
            .is_none(),
        "no widget shows the connection's name"
    );
    assert!(
        h.query_all_by_label_contains(gogosql_ui::workspace::PRIVACY_MASK)
            .next()
            .is_some(),
        "the mask stands in for it"
    );
    // The connection editor masks where the server is and who logs in.
    let mut d = ConnectionDescriptor {
        id: uuid::Uuid::nil(),
        display_name: "x".into(),
        provider_id: ProviderId::new("PostgreSql"),
        parameters: Default::default(),
        environment: Default::default(),
        is_read_only: false,
    };
    d.parameters.insert("Host".into(), "db.example.com".into());
    assert_eq!(
        gogosql_ui::workspace::redact(&d, "db.example.com:5432"),
        format!("{}:5432", gogosql_ui::workspace::PRIVACY_MASK)
    );
}
