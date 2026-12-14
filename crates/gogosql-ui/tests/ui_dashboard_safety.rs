//! Headless UI test: a dashboard on a connection that confirms every statement asks once per
//! run, whatever starts it. Opening waits for the variables' choices and asks once; a variable
//! change asks once for every tile that names it; accepting runs them and starts the timer
//! again, whose ticks then run the accepted run without asking.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{
    ConfirmStatements, ConnectionDescriptor, ConnectionEnvironment, ProviderId,
};
use gogosql_ui::commands::AppCommand;
use gogosql_ui::documents::Document;
use gogosql_ui::documents::dashboard::{DashboardDocument, DashboardSpec, TileSpec, VariableSpec};
use gogosql_ui::overlays::confirmation::Confirmation;
use gogosql_ui::state::AppState;
use gogosql_ui::workspace::WorkbenchCommand;

mod common;

struct Screen {
    app: Option<AppState>,
    doc: DashboardDocument,
    dir: tempfile::TempDir,
    /// The last confirmation queued, and how many were.
    asked: Option<Box<Confirmation>>,
    count: usize,
    /// Accepts the last confirmation on the next frame, as the dialog would.
    accept: bool,
}

fn spec() -> DashboardSpec {
    let tile = |title: &str, sql: &str| TileSpec {
        title: title.into(),
        sql: sql.into(),
        view: "value".into(),
        ..Default::default()
    };
    DashboardSpec {
        name: "safe".into(),
        refresh_seconds: 2,
        tiles: vec![
            tile("A", "select ${m} + :n * 10"),
            tile("B", "select ${m} + :n * 100"),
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
                query: "select 7000".into(),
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
        asked: None,
        count: 0,
        accept: false,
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
                    app.settings
                        .ext
                        .environments
                        .of_mut(ConnectionEnvironment::Production)
                        .confirm = ConfirmStatements::All;
                    let d = ConnectionDescriptor {
                        id: uuid::Uuid::new_v4(),
                        display_name: "prod".into(),
                        provider_id: ProviderId::new("sqlite"),
                        parameters: [(
                            "DataSource".to_string(),
                            s.dir.path().join("d.db").to_string_lossy().into_owned(),
                        )]
                        .into_iter()
                        .collect(),
                        environment: ConnectionEnvironment::Production,
                        is_read_only: false,
                    };
                    let session = app
                        .connections
                        .connect(&d, &Default::default())
                        .expect("sqlite opens");
                    app.active_session = Some(session.id());
                    app
                });
                if std::mem::take(&mut s.accept)
                    && let Some(asked) = s.asked.take()
                {
                    for command in asked.on_confirm {
                        match command {
                            AppCommand::Workbench(WorkbenchCommand::ApproveNextRun(key)) => {
                                gogosql_ui::workspace::safety::approve_next_run(ui.ctx(), key)
                            }
                            AppCommand::ExecuteForced { document, .. } => {
                                assert_eq!(document, 1, "the rerun names the dashboard");
                                s.doc.execute(app);
                            }
                            _ => {}
                        }
                    }
                }
                s.doc.ui(ui, app);
                for command in app.take_commands() {
                    if let AppCommand::ShowConfirmation(c) = command {
                        s.asked = Some(c);
                        s.count += 1;
                    }
                }
            },
            screen,
        )
}

fn settle(h: &mut Harness<'_, Screen>, frames: usize) {
    for _ in 0..frames {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Steps until `count` questions were asked, or fails after about 10 seconds.
fn asked(h: &mut Harness<'_, Screen>, count: usize) {
    for _ in 0..1000 {
        if h.state().count >= count {
            return;
        }
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("question {count} was never asked");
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
fn a_confirming_dashboard_asks_once_per_run_and_its_timer_resumes() {
    let mut h = harness();
    settle(&mut h, 60);
    assert_eq!(h.state().count, 1, "opening asks once");
    assert!(
        h.query_by_label_contains("Auto refresh paused").is_some(),
        "the paused timer says why"
    );
    h.state_mut().accept = true;
    wait(&mut h, "7020");
    wait(&mut h, "7200");
    assert!(h.query_by_label_contains("Auto refresh paused").is_none());
    // A timer tick (every 2 s) runs the accepted run without asking.
    settle(&mut h, 300);
    assert_eq!(h.state().count, 1, "a tick asked again");
    // One variable named by both tiles: one question for both.
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "n")
        .click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::Button, "3")
        .click();
    asked(&mut h, 2);
    settle(&mut h, 30);
    assert_eq!(h.state().count, 2, "a variable change asks once");
    h.state_mut().accept = true;
    wait(&mut h, "7030");
    wait(&mut h, "7300");
    // Editing the query-backed variable: its tiles run once its choices are in, one question.
    h.get_by_label("Edit variable m").click();
    // The window fades in over a few frames.
    h.run_steps(6);
    h.get_by_label("OK").click();
    // The choices load in the background: wait for the question, then make sure no second one follows.
    asked(&mut h, 3);
    settle(&mut h, 60);
    assert_eq!(h.state().count, 3, "editing a variable asks once");
}
