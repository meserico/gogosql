//! Headless UI test of dashboard variables: drop-downs with fixed choices and choices read from
//! a query, written into the tiles' SQL, the tiles running again when a value changes.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::documents::Document;
use gogosql_ui::documents::dashboard::{DashboardDocument, DashboardSpec, TileSpec, VariableSpec};
use gogosql_ui::state::AppState;

mod common;

struct Screen {
    app: Option<AppState>,
    doc: DashboardDocument,
    dir: tempfile::TempDir,
}

fn spec() -> DashboardSpec {
    let tile = |title: &str, sql: &str| TileSpec {
        title: title.into(),
        sql: sql.into(),
        view: "value".into(),
        ..Default::default()
    };
    DashboardSpec {
        name: "vars".into(),
        refresh_seconds: 0,
        tiles: vec![
            tile("Times ten", "select :n * 10"),
            tile("Picked", "select ${m} + 1000"),
        ],
        variables: vec![
            VariableSpec {
                name: "n".into(),
                kind: "number".into(),
                values: vec!["2".into(), "3".into()],
                query: String::new(),
                selected: "2".into(),
            },
            VariableSpec {
                name: "m".into(),
                kind: "number".into(),
                values: Vec::new(),
                query: "select 7 union select 8 order by 1".into(),
                selected: String::new(),
            },
        ],
        connection: None,
    }
}

fn harness() -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        doc: DashboardDocument::new(1, Some(spec())),
        dir: tempfile::tempdir().unwrap(),
    };
    Harness::builder()
        .with_size([1000.0, 800.0])
        .build_ui_state(
            |ui, s: &mut Screen| {
                if !common::ready(ui) {
                    return;
                }
                let app = s.app.get_or_insert_with(|| {
                    let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                    let stores =
                        gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                    let mut app = AppState::new(ui.ctx().clone(), paths, stores);
                    let d = ConnectionDescriptor {
                        id: uuid::Uuid::new_v4(),
                        display_name: "demo".into(),
                        provider_id: ProviderId::new("sqlite"),
                        parameters: [(
                            "DataSource".to_string(),
                            s.dir.path().join("d.db").to_string_lossy().into_owned(),
                        )]
                        .into_iter()
                        .collect(),
                        environment: Default::default(),
                        is_read_only: false,
                    };
                    let session = app
                        .connections
                        .connect(&d, &Default::default())
                        .expect("sqlite opens");
                    app.active_session = Some(session.id());
                    app
                });
                s.doc.ui(ui, app);
            },
            screen,
        )
}

fn wait(h: &mut Harness<'_, Screen>, label: &str) {
    for _ in 0..300 {
        h.step();
        if h.query_by_label(label).is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("`{label}` never showed");
}

#[test]
fn variables_feed_the_tiles_and_refresh_them() {
    let mut h = harness();
    h.run_steps(3);
    wait(&mut h, "20");
    // The query's first choice is taken when none was saved.
    wait(&mut h, "1007");
    h.check_accessibility();
    h.get_by_role_and_label(Role::ComboBox, "n").click();
    h.run_steps(2);
    h.get_by_role_and_label(Role::Button, "3").click();
    h.run_steps(2);
    wait(&mut h, "30");
    h.get_by_role_and_label(Role::ComboBox, "m").click();
    h.run_steps(2);
    h.get_by_role_and_label(Role::Button, "8").click();
    wait(&mut h, "1008");
    assert!(h.query_by_label_contains("Add variable").is_some());
}

/// A dashboard whose connection closes waits for it: its tiles say it is not connected and
/// never run on the connection that happens to be active.
#[test]
fn a_closed_dashboard_connection_never_moves_to_the_active_one() {
    let mut h = harness();
    h.run_steps(3);
    wait(&mut h, "20");
    // The dashboard's connection closes, and another one becomes the active connection.
    let old = h
        .state()
        .app
        .as_ref()
        .unwrap()
        .active_session
        .expect("active");
    {
        let s = h.state_mut();
        let app = s.app.as_mut().unwrap();
        app.connections.disconnect(old);
        s.doc.on_session_closed(old);
        let other = ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "other".into(),
            provider_id: ProviderId::new("sqlite"),
            parameters: [(
                "DataSource".to_string(),
                s.dir.path().join("other.db").to_string_lossy().into_owned(),
            )]
            .into_iter()
            .collect(),
            environment: Default::default(),
            is_read_only: false,
        };
        let session = app
            .connections
            .connect(&other, &Default::default())
            .expect("sqlite opens");
        app.active_session = Some(session.id());
    }
    h.run_steps(2);
    h.get_all_by_label("Refresh")
        .next()
        .expect("refresh")
        .click();
    let closed = "This dashboard runs on demo, which is not connected.";
    for _ in 0..300 {
        h.step();
        if h.query_all_by_label_contains(closed).next().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        h.query_all_by_label_contains(closed).next().is_some(),
        "no closed notice"
    );
    assert!(
        h.state()
            .doc
            .session()
            .is_none_or(|s| s.descriptor().display_name != "other"),
        "the dashboard took the active connection"
    );
}

/// Switching the variable editor's choices to a fixed list and back keeps the query typed: it is
/// dropped only when the editor is closed with OK on a fixed list.
#[test]
fn toggling_the_choices_keeps_the_query() {
    let mut h = harness();
    h.run_steps(3);
    wait(&mut h, "1007");
    h.get_by_label("Edit variable m").click();
    // The window fades in over a few frames.
    h.run_steps(6);
    let query = "select 7 union select 8 order by 1";
    assert!(h.query_all_by_value(query).next().is_some());
    h.get_by_role_and_label(Role::RadioButton, "Fixed list (one per line)")
        .click();
    h.run_steps(6);
    assert!(h.query_all_by_value(query).next().is_none());
    h.get_by_role_and_label(Role::RadioButton, "From a query (first column)")
        .click();
    h.run_steps(6);
    assert!(
        h.query_all_by_value(query).next().is_some(),
        "the query came back"
    );
}
