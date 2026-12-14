//! Headless UI tests of the shell's background I/O: saving, forgetting and reloading
//! connections land off the interface thread and swap the list when done; the open sessions
//! are listed once per change, not per frame; a kept deployment cart that cannot be read is
//! never saved over.

use egui_kittest::Harness;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::app::GoGoSqlApp;
use gogosql_ui::commands::AppCommand;
use std::time::{Duration, Instant};

mod common;

fn app(data: std::path::PathBuf) -> Harness<'static, GoGoSqlApp> {
    gogosql_localization::set_culture("en");
    let mut h = Harness::builder()
        .with_size([1200.0, 800.0])
        .with_step_dt(0.05)
        .build_eframe(move |cc| {
            let paths = gogosql_core::AppPaths::with_user_data_dir(&data);
            let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
            GoGoSqlApp::new(cc, paths, stores)
        });
    common::enter_last_session(&mut h);
    h.run_steps(2);
    h
}

fn sqlite(name: &str) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: name.into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: [("DataSource".to_string(), ":memory:".to_string())]
            .into_iter()
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    }
}

/// Steps the app until `done` holds (the background tasks land between steps).
fn until(h: &mut Harness<'static, GoGoSqlApp>, mut done: impl FnMut(&mut GoGoSqlApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(h.state_mut()) {
        assert!(Instant::now() < deadline, "timed out");
        h.run_steps(1);
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn saving_and_forgetting_a_connection_land_in_the_background() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path().to_path_buf());
    let d = sqlite("kept");
    h.state_mut()
        .test_dispatch(AppCommand::SaveConnection(Box::new(d.clone())));
    until(&mut h, |app| {
        app.test_state()
            .saved_connections
            .iter()
            .any(|s| s.id == d.id)
    });
    let raw = std::fs::read_to_string(dir.path().join("connections.json")).unwrap();
    assert!(raw.contains("kept"));
    h.state_mut()
        .test_dispatch(AppCommand::DeleteConnectionConfirmed(d.id));
    until(&mut h, |app| {
        !app.test_state()
            .saved_connections
            .iter()
            .any(|s| s.id == d.id)
    });
    let raw = std::fs::read_to_string(dir.path().join("connections.json")).unwrap();
    assert!(!raw.contains("kept"));
}

#[test]
fn the_open_sessions_are_listed_once_per_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path().to_path_buf());
    let state = h.state_mut().test_state();
    let first = state.sessions();
    let again = state.sessions();
    assert!(
        std::sync::Arc::ptr_eq(&first, &again),
        "cached, not rebuilt"
    );
    let session = state
        .connections
        .connect(&sqlite("open"), &Default::default())
        .unwrap();
    let after = state.sessions();
    assert!(!std::sync::Arc::ptr_eq(&first, &after));
    assert!(after.iter().any(|s| s.id() == session.id()));
    // Hidden from every view while it closes.
    state.mark_closing(session.id());
    assert!(!state.sessions().iter().any(|s| s.id() == session.id()));
    state.closed(session.id());
    assert!(state.sessions().iter().any(|s| s.id() == session.id()));
}

#[test]
fn a_damaged_kept_cart_is_set_aside_not_lost() {
    let dir = tempfile::tempdir().unwrap();
    let cart = dir.path().join("deployment-cart.json");
    std::fs::write(&cart, b"{ not json").unwrap();
    let mut h = app(dir.path().to_path_buf());
    h.state_mut()
        .test_dispatch(AppCommand::ShowTool(gogosql_ui::docking::ToolKind::Cart));
    // The damaged file is moved aside before anything is written over it.
    until(&mut h, |_| {
        std::fs::read_dir(dir.path()).unwrap().flatten().any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("deployment-cart.json.unreadable-")
        })
    });
    let aside = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("deployment-cart.json.unreadable-")
        })
        .unwrap();
    assert_eq!(std::fs::read(aside.path()).unwrap(), b"{ not json");
}
