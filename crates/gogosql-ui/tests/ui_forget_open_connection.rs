//! Headless UI test of forgetting a connection that is open: the question says it will be
//! disconnected, and once confirmed the connection is closed and gone from the saved list, so it
//! never stays in the tree as an open unsaved connection.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::app::GoGoSqlApp;
use gogosql_ui::commands::AppCommand;
use std::time::{Duration, Instant};

mod common;

fn until(h: &mut Harness<'static, GoGoSqlApp>, mut done: impl FnMut(&mut GoGoSqlApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(h.state_mut()) {
        assert!(Instant::now() < deadline, "timed out");
        h.run_steps(1);
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn forgetting_an_open_connection_disconnects_it() {
    gogosql_localization::set_culture("en");
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_path_buf();
    let descriptor = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "Scratch".into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: [("DataSource".to_string(), ":memory:".to_string())]
            .into_iter()
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    };
    let id = descriptor.id;
    let mut h = Harness::builder()
        .with_size([1280.0, 860.0])
        .with_step_dt(0.05)
        .build_eframe(move |cc| {
            let paths = gogosql_core::AppPaths::with_user_data_dir(&data);
            let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
            GoGoSqlApp::new(cc, paths, stores)
        });
    common::enter_last_session(&mut h);
    h.state_mut()
        .test_dispatch(AppCommand::SaveConnection(Box::new(descriptor.clone())));
    until(&mut h, |app| {
        app.test_state()
            .saved_connections
            .iter()
            .any(|d| d.id == id)
    });
    h.state_mut().test_dispatch(AppCommand::Connect(descriptor));
    let open = |app: &mut GoGoSqlApp| {
        app.test_state()
            .sessions()
            .iter()
            .any(|s| s.descriptor().id == id)
    };
    until(&mut h, open);

    h.state_mut()
        .test_dispatch(AppCommand::DeleteConnection(id));
    h.run_steps(4);
    h.get_by_label_contains("will be disconnected");
    h.get_by_label("Forget").click();
    until(&mut h, |app| {
        !open(app)
            && app
                .test_state()
                .saved_connections
                .iter()
                .all(|d| d.id != id)
    });
}
