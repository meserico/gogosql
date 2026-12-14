//! Headless UI test of a report with parameters: the values window before it runs, the values
//! remembered for the next run, and "Export the report's result…" opening the export wizard on
//! the SQL that ran.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ExportSource, ProviderId};
use gogosql_ui::commands::AppCommand;
use gogosql_ui::documents::Document;
use gogosql_ui::documents::reports::ReportsDocument;
use gogosql_ui::state::AppState;
use gogosql_ui::workbench::prefs;

mod common;

struct Screen {
    app: Option<AppState>,
    doc: Option<ReportsDocument>,
    dir: tempfile::TempDir,
    sent: Vec<AppCommand>,
}

fn harness() -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        doc: None,
        dir: tempfile::tempdir().unwrap(),
        sent: Vec::new(),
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
                    AppState::new(ui.ctx().clone(), paths, stores)
                });
                let doc = s.doc.get_or_insert_with(|| {
                    prefs::ensure(app);
                    prefs::update(|p| {
                        p.reports.push(prefs::UserReport {
                            name: "Doubling".into(),
                            folder: String::new(),
                            sql: "select :n * 2 as v".into(),
                            view: "grid".into(),
                            chart: String::new(),
                        })
                    });
                    let d = ConnectionDescriptor {
                        id: uuid::Uuid::new_v4(),
                        display_name: "demo".into(),
                        provider_id: ProviderId::new("sqlite"),
                        parameters: [(
                            "DataSource".to_string(),
                            s.dir.path().join("r.db").to_string_lossy().into_owned(),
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
                    ReportsDocument::new(1, Some(session))
                });
                doc.ui(ui, app);
                s.sent.extend(app.take_commands());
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
fn a_report_asks_for_its_parameters_remembers_them_and_exports() {
    let mut h = harness();
    h.run_steps(3);
    wait(&mut h, "Doubling");
    h.get_by_label_contains("Doubling").click();
    h.run_steps(3);
    assert!(
        h.query_by_label_contains("Parameters of Doubling")
            .is_some()
    );
    h.check_accessibility();
    h.get_by_label("n").type_text("21");
    h.run_steps(2);
    // A number, so the value is written without quotes.
    h.get_by_label("Parameter type").click();
    h.run_steps(2);
    h.get_by_label("Number").click();
    h.run_steps(2);
    h.get_by_label("Run").click();
    wait(&mut h, "42");
    let remembered = prefs::snapshot().report_params["Doubling"]["n"].clone();
    assert_eq!(
        (remembered.text.as_str(), remembered.kind.as_str()),
        ("21", "number")
    );

    h.get_by_label("Export the report's result…").click();
    h.run_steps(2);
    let exported = h.state().sent.iter().find_map(|c| match c {
        AppCommand::ExportWizard { sources, .. } => sources.first().cloned(),
        _ => None,
    });
    match exported {
        Some(ExportSource::Query { sql, display_name }) => {
            assert_eq!(sql, "select 21 * 2 as v");
            assert_eq!(display_name, "Doubling");
        }
        other => panic!("no export of the report: {other:?}"),
    }

    // Running it again asks again, with the value given last time.
    h.get_by_label_contains("Doubling").click();
    h.run_steps(3);
    assert_eq!(h.get_by_label("n").value().as_deref(), Some("21"));
}
