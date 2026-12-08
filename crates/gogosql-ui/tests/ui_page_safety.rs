//! Headless UI test: SQL typed into a page (here a monitor) goes through the same safety rules as
//! the editor. On a production connection a write asks first and runs only once accepted; where
//! data changes are blocked it never runs.

use egui_kittest::Harness;
use gogosql_abstractions::{ConnectionDescriptor, ConnectionEnvironment, ProviderId};
use gogosql_ui::commands::AppCommand;
use gogosql_ui::documents::Document;
use gogosql_ui::documents::monitor::MonitorDocument;
use gogosql_ui::overlays::confirmation::Confirmation;
use gogosql_ui::state::AppState;
use gogosql_ui::workspace::WorkbenchCommand;
use std::sync::Arc;

mod common;

type Rules = fn(&mut gogosql_abstractions::SafetyRules);

struct Screen {
    app: Option<AppState>,
    doc: Option<MonitorDocument>,
    session: Option<Arc<gogosql_data::Session>>,
    dir: tempfile::TempDir,
    rules: Rules,
    /// Sends the shell's Execute to the monitor on the next frame.
    execute: bool,
    /// The confirmation the run queued.
    asked: Option<Box<Confirmation>>,
    /// Accepts `asked` on the next frame, as the confirmation dialog would.
    accept: bool,
}

fn harness(rules: Rules) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        doc: None,
        session: None,
        dir: tempfile::tempdir().unwrap(),
        rules,
        execute: false,
        asked: None,
        accept: false,
    };
    Harness::builder()
        .with_size([1000.0, 700.0])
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
                    (s.rules)(
                        app.settings
                            .ext
                            .environments
                            .of_mut(ConnectionEnvironment::Production),
                    );
                    app
                });
                let doc = s.doc.get_or_insert_with(|| {
                    let d = ConnectionDescriptor {
                        id: uuid::Uuid::new_v4(),
                        display_name: "prod".into(),
                        provider_id: ProviderId::new("sqlite"),
                        parameters: [(
                            "DataSource".to_string(),
                            s.dir.path().join("p.db").to_string_lossy().into_owned(),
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
                    session
                        .with_connection(|c| {
                            c.execute("create table t (v integer)", &[])?;
                            c.execute("insert into t values (1), (2)", &[])
                        })
                        .unwrap();
                    s.session = Some(session.clone());
                    MonitorDocument::new(1, Some(session))
                });
                if std::mem::take(&mut s.execute) {
                    doc.execute(app);
                }
                if std::mem::take(&mut s.accept)
                    && let Some(asked) = s.asked.take()
                {
                    for command in asked.on_confirm {
                        match command {
                            AppCommand::Workbench(WorkbenchCommand::ApproveNextRun(key)) => {
                                gogosql_ui::workspace::safety::approve_next_run(ui.ctx(), key)
                            }
                            AppCommand::ExecuteForced { document, .. } => {
                                assert_eq!(document, 1, "the rerun names the monitor");
                                doc.execute(app);
                            }
                            _ => {}
                        }
                    }
                }
                doc.ui(ui, app);
                for command in app.take_commands() {
                    if let AppCommand::ShowConfirmation(c) = command {
                        s.asked = Some(c);
                    }
                }
            },
            screen,
        )
}

fn rows(h: &Harness<'_, Screen>) -> i64 {
    let session = h.state().session.clone().unwrap();
    let (_, rows) = session
        .with_connection(|c| c.query("select count(*) from t", &[]))
        .unwrap();
    rows[0][0].to_invariant_string().unwrap().parse().unwrap()
}

fn settle(h: &mut Harness<'_, Screen>) {
    for _ in 0..60 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn type_sql(h: &mut Harness<'_, Screen>, sql: &str) {
    use egui_kittest::kittest::Queryable;
    h.run_steps(3);
    h.get_by_label_contains("Query run on every connection")
        .click();
    h.run_steps(1);
    h.get_by_role(egui::accesskit::Role::MultilineTextInput)
        .type_text(sql);
    h.run_steps(2);
}

#[test]
fn a_write_from_a_monitor_on_production_asks_and_runs_once_accepted() {
    let mut h = harness(|r| r.confirm = gogosql_abstractions::ConfirmStatements::Writes);
    type_sql(&mut h, "delete from t");
    h.state_mut().execute = true;
    settle(&mut h);
    assert_eq!(rows(&h), 2, "ran without the confirmation");
    assert!(h.state().asked.is_some(), "no confirmation was asked");
    h.state_mut().accept = true;
    settle(&mut h);
    assert_eq!(rows(&h), 0, "the confirmed statement did not run");
}

#[test]
fn a_write_from_a_monitor_is_refused_where_data_changes_are_blocked() {
    let mut h = harness(|r| r.block_data_edit = true);
    type_sql(&mut h, "delete from t");
    h.state_mut().execute = true;
    settle(&mut h);
    assert_eq!(rows(&h), 2, "a blocked write ran");
    assert!(h.state().asked.is_none(), "a block is never a question");
}
