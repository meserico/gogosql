//! Headless UI test of a monitor: one query on two connections, side by side, the value that
//! differs counted, then the second connection dropped from the Connections menu.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::documents::Document;
use gogosql_ui::documents::monitor::MonitorDocument;
use gogosql_ui::state::AppState;

mod common;

struct Screen {
    app: Option<AppState>,
    doc: Option<MonitorDocument>,
    dir: tempfile::TempDir,
    /// Sends the shell's Execute to the monitor on the next frame.
    execute: bool,
}

fn connect(
    app: &mut AppState,
    dir: &std::path::Path,
    name: &str,
    b: i64,
) -> std::sync::Arc<gogosql_data::Session> {
    let d = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: name.into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: [(
            "DataSource".to_string(),
            dir.join(format!("{name}.db"))
                .to_string_lossy()
                .into_owned(),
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
    session
        .with_connection(|c| {
            c.execute("create table t (k text, v integer)", &[])?;
            c.execute(&format!("insert into t values ('a', 1), ('b', {b})"), &[])
        })
        .unwrap();
    session
}

fn harness() -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        doc: None,
        dir: tempfile::tempdir().unwrap(),
        execute: false,
    };
    Harness::builder()
        .with_size([1100.0, 700.0])
        .build_ui_state(
            |ui, s: &mut Screen| {
                if !common::ready(ui) {
                    return;
                }
                let app = s.app.get_or_insert_with(|| {
                    let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                    let stores =
                        gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                    AppState::new(ui.ctx().clone(), paths, stores)
                });
                let doc = s.doc.get_or_insert_with(|| {
                    let first = connect(app, s.dir.path(), "primary", 2);
                    connect(app, s.dir.path(), "replica", 5);
                    MonitorDocument::new(1, Some(first))
                });
                if std::mem::take(&mut s.execute) {
                    assert!(doc.execute(app), "a monitor runs on Execute");
                }
                doc.ui(ui, app);
            },
            screen,
        )
}

fn wait(h: &mut Harness<'_, Screen>, label: &str) {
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
fn a_monitor_compares_one_query_across_connections() {
    let mut h = harness();
    h.run_steps(3);
    h.check_accessibility();
    h.get_by_label_contains("Query run on every connection")
        .click();
    h.run_steps(1);
    h.get_by_role(egui::accesskit::Role::MultilineTextInput)
        .type_text("select k, v from t order by k");
    h.run_steps(2);
    h.get_by_label_contains("Connections (1)").click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "replica")
        .click();
    h.run_steps(2);
    wait(&mut h, "1 difference");
    assert!(h.query_by_label_contains("Baseline").is_some());
    // Same rows, different order: matched by key they are equal but for the changed value.
    h.get_by_label("Match rows by first column").click();
    h.run_steps(2);
    assert!(h.query_by_label_contains("1 difference").is_some());
    h.get_by_label_contains("Connections (2)").click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "replica")
        .click();
    h.run_steps(3);
    assert!(h.query_by_label_contains("difference").is_none());
}

#[test]
fn the_shell_execute_command_runs_the_monitor() {
    let mut h = harness();
    h.run_steps(3);
    h.get_by_label_contains("Query run on every connection")
        .click();
    h.run_steps(1);
    h.get_by_role(egui::accesskit::Role::MultilineTextInput)
        .type_text("select 'only-from-execute' as x");
    h.run_steps(2);
    assert!(h.query_by_label("only-from-execute").is_none());
    h.state_mut().execute = true;
    wait(&mut h, "only-from-execute");
}
