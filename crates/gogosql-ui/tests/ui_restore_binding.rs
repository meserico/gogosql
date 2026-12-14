//! Headless UI test of the restore binding rule: two SQL editors restored with their saved
//! connections ("Dev" and "Prod"), the Prod one in front. The quiet reconnects finish in the
//! wrong order (Dev first): each editor must still end on its own connection, never on the one
//! that happened to open first.

use egui_kittest::Harness;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::app::GoGoSqlApp;

mod common;

fn descriptor(name: &str, path: &std::path::Path) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: name.into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: [(
            "DataSource".to_string(),
            path.to_string_lossy().into_owned(),
        )]
        .into_iter()
        .collect(),
        environment: Default::default(),
        is_read_only: false,
    }
}

fn app(dir: &std::path::Path) -> Harness<'static, GoGoSqlApp> {
    gogosql_localization::set_culture("en");
    let dir = dir.to_path_buf();
    let mut h = Harness::builder()
        .with_size([1200.0, 800.0])
        .with_step_dt(0.05)
        .build_eframe(move |cc| {
            let paths = gogosql_core::AppPaths::with_user_data_dir(&dir);
            let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
            GoGoSqlApp::new(cc, paths, stores)
        });
    common::enter_last_session(&mut h);
    h
}

fn run(quiet: bool) {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    h.run_steps(3);
    let dev = descriptor("Dev", &dir.path().join("dev.db"));
    let prod = descriptor("Prod", &dir.path().join("prod.db"));
    let (dev_doc, prod_doc) = {
        let app = h.state_mut();
        let dev_doc = app.test_restored_editor(dev.id);
        let prod_doc = app.test_restored_editor(prod.id);
        app.test_focus(prod_doc);
        (dev_doc, prod_doc)
    };
    h.run_steps(2);
    let open = |h: &mut Harness<'_, GoGoSqlApp>, d: &ConnectionDescriptor| {
        let app = h.state_mut();
        let session = app
            .test_state()
            .connections
            .connect(d, &Default::default())
            .expect("sqlite opens");
        app.test_connected(session, quiet);
    };
    // Dev answers first while the Prod editor is in front.
    open(&mut h, &dev);
    h.run_steps(3);
    assert_eq!(
        h.state_mut().test_editor_connection(prod_doc),
        None,
        "the Prod editor must not take Dev"
    );
    assert_eq!(h.state_mut().test_editor_connection(dev_doc), Some(dev.id));
    open(&mut h, &prod);
    h.run_steps(3);
    assert_eq!(
        h.state_mut().test_editor_connection(prod_doc),
        Some(prod.id)
    );
    assert_eq!(h.state_mut().test_editor_connection(dev_doc), Some(dev.id));
}

#[test]
fn restored_editors_bind_only_their_saved_connection_on_quiet_reconnect() {
    run(true);
}

#[test]
fn restored_editors_bind_only_their_saved_connection_on_manual_connect() {
    run(false);
}
