//! Headless UI tests of the SQL editor's run modes and toolbar, on SQLite: "Run in new tab"
//! that never started leaves nothing behind for the next run, the SQLCMD checkbox is offered only
//! on SQL Server (or while on) and goes through the editor's command (with its notice), and the
//! outline shows its CTE captions.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::commands::{AppCommand, ExecuteScope};
use gogosql_ui::documents::Document;
use gogosql_ui::documents::sql_editor::{SqlEditorDocument, TitleSource};
use gogosql_ui::state::AppState;
use gogosql_ui::workbench::EditorOp;

mod common;

struct Screen {
    app: Option<AppState>,
    doc: Option<SqlEditorDocument>,
    text: &'static str,
    dir: tempfile::TempDir,
}

fn harness(text: &'static str) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        doc: None,
        text,
        dir: tempfile::tempdir().unwrap(),
    };
    Harness::builder()
        .with_size([1200.0, 700.0])
        .build_ui_state(
            |ui, s: &mut Screen| {
                if !common::ready(ui) {
                    return;
                }
                if s.app.is_none() {
                    let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                    let stores =
                        gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                    let app = AppState::new(ui.ctx().clone(), paths, stores);
                    let descriptor = ConnectionDescriptor {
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
                        .connect(&descriptor, &Default::default())
                        .expect("sqlite opens");
                    s.doc = Some(SqlEditorDocument::new(
                        1,
                        TitleSource::Untitled(1),
                        s.text.into(),
                        Some(session),
                    ));
                    s.app = Some(app);
                }
                let (Some(app), Some(doc)) = (s.app.as_mut(), s.doc.as_mut()) else {
                    return;
                };
                doc.ui(ui, app);
                for command in app.take_commands() {
                    if let AppCommand::ExecuteForced { scope, new_tab, .. } = command {
                        doc.run(scope, new_tab, true, app);
                    }
                }
            },
            screen,
        )
}

fn run_and_wait(h: &mut Harness<'_, Screen>, op: Option<EditorOp>) {
    {
        let s = h.state_mut();
        let (app, doc) = (s.app.as_mut().unwrap(), s.doc.as_mut().unwrap());
        match op {
            Some(op) => doc.workbench_op(op, app),
            None => doc.execute(ExecuteScope::Script, false, app),
        }
    }
    for _ in 0..400 {
        h.step();
        if !h.state().doc.as_ref().unwrap().is_executing() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the run never ended");
}

fn tabs(h: &Harness<'_, Screen>) -> usize {
    h.state().doc.as_ref().unwrap().results().tabs.len()
}

#[test]
fn a_new_tab_run_that_never_started_does_not_pin_the_next_runs_tabs() {
    let mut h = harness("SELECT 1");
    h.run_steps(3);
    run_and_wait(&mut h, None);
    assert_eq!(tabs(&h), 1);
    // "Run in new tab" with nothing to run: no run starts.
    h.state_mut()
        .doc
        .as_mut()
        .unwrap()
        .editor
        .set_text("  ".into());
    h.run_steps(2);
    run_and_wait(&mut h, Some(EditorOp::RunInNewTab));
    // A plain run afterwards replaces the tab instead of keeping it.
    h.state_mut()
        .doc
        .as_mut()
        .unwrap()
        .editor
        .set_text("SELECT 2".into());
    h.run_steps(2);
    run_and_wait(&mut h, None);
    assert_eq!(tabs(&h), 1, "the plain run keeps no earlier tab");
    // A real "Run in new tab" still keeps it.
    run_and_wait(&mut h, Some(EditorOp::RunInNewTab));
    assert_eq!(tabs(&h), 2);
}

#[test]
fn the_sqlcmd_checkbox_is_sql_server_only_and_goes_through_the_editor_command() {
    let mut h = harness("SELECT 1");
    h.run_steps(3);
    h.get_by_role_and_label(Role::Button, "More").click();
    h.run_steps(3);
    assert!(
        h.query_by_label("SQLCMD mode").is_none(),
        "SQLite offers no SQLCMD mode"
    );
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    // Turned on (as a SQL Server editor would), the checkbox stays so it can be turned off.
    {
        let s = h.state_mut();
        let app = s.app.as_mut().unwrap();
        s.doc
            .as_mut()
            .unwrap()
            .workbench_op(EditorOp::ToggleSqlcmd, app);
    }
    h.run_steps(2);
    let before = h
        .state()
        .app
        .as_ref()
        .unwrap()
        .notifications
        .history()
        .len();
    h.get_by_role_and_label(Role::Button, "More").click();
    h.run_steps(3);
    h.get_by_label("SQLCMD mode").click();
    h.run_steps(3);
    let after = h
        .state()
        .app
        .as_ref()
        .unwrap()
        .notifications
        .history()
        .len();
    assert_eq!(after, before + 1, "the SQLCMD notice is shown");
}

#[test]
fn the_outline_shows_its_cte_captions() {
    let mut h = harness("WITH recent AS (SELECT 1 AS x) SELECT x FROM recent;\nSELECT 2;");
    h.run_steps(3);
    h.get_by_role_and_label(Role::Button, "Outline and saved queries")
        .click();
    h.run_steps(4);
    assert!(h.query_by_label("WITH recent").is_some());
    h.check_accessibility();
}
