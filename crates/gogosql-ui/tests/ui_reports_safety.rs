//! Headless UI test: a report whose SQL the connection's safety rules refuse never runs. The
//! earlier report's result is cleared, and the page says why.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ConnectionEnvironment, ProviderId};
use gogosql_ui::documents::Document;
use gogosql_ui::documents::reports::ReportsDocument;
use gogosql_ui::state::AppState;
use gogosql_ui::workbench::prefs;
use std::sync::Arc;

mod common;

struct Screen {
    app: Option<AppState>,
    doc: Option<ReportsDocument>,
    session: Option<Arc<gogosql_data::Session>>,
    dir: tempfile::TempDir,
}

fn harness() -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        doc: None,
        session: None,
        dir: tempfile::tempdir().unwrap(),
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
                    app.settings
                        .ext
                        .environments
                        .of_mut(ConnectionEnvironment::Production)
                        .block_data_edit = true;
                    app
                });
                let doc = s.doc.get_or_insert_with(|| {
                    prefs::ensure(app);
                    let report = |name: &str, sql: &str| prefs::UserReport {
                        name: name.into(),
                        folder: String::new(),
                        sql: sql.into(),
                        view: "grid".into(),
                        chart: String::new(),
                    };
                    prefs::update(|p| {
                        p.reports.push(report("Answer", "select 4242 as v"));
                        p.reports.push(report("Purge", "delete from t"));
                    });
                    let d = ConnectionDescriptor {
                        id: uuid::Uuid::new_v4(),
                        display_name: "prod".into(),
                        provider_id: ProviderId::new("sqlite"),
                        parameters: [(
                            "DataSource".to_string(),
                            s.dir.path().join("r.db").to_string_lossy().into_owned(),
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
                    ReportsDocument::new(1, Some(session))
                });
                doc.ui(ui, app);
                let _ = app.take_commands();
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
fn a_refused_report_clears_the_earlier_result_and_says_why() {
    let mut h = harness();
    h.run_steps(4);
    h.get_by_label_contains("Answer").click();
    wait(&mut h, "4242");
    h.get_by_label_contains("Purge").click();
    wait(&mut h, "do not allow this report's SQL");
    assert!(
        h.query_by_label_contains("4242").is_none(),
        "the earlier result stayed"
    );
    let session = h.state().session.clone().unwrap();
    let (_, rows) = session
        .with_connection(|c| c.query("select count(*) from t", &[]))
        .unwrap();
    assert_eq!(
        rows[0][0].to_invariant_string().unwrap(),
        "2",
        "a refused report ran"
    );
}
