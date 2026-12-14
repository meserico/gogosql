//! Headless UI test of the report editor: "New report" saved while a user report is selected
//! adds a report and never replaces the selected one, a new report has no Delete, and a name
//! already taken is refused instead of overwriting that report. Kept in its own file because
//! the preferences store is shared by the whole test process.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::documents::Document;
use gogosql_ui::documents::reports::ReportsDocument;
use gogosql_ui::state::AppState;
use gogosql_ui::workbench::prefs;

mod common;

struct Screen {
    app: Option<AppState>,
    doc: Option<ReportsDocument>,
    dir: tempfile::TempDir,
}

fn harness() -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        doc: None,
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
                    AppState::new(ui.ctx().clone(), paths, stores)
                });
                let doc = s.doc.get_or_insert_with(|| {
                    prefs::ensure(app);
                    prefs::update(|p| {
                        p.reports.push(prefs::UserReport {
                            name: "Sales".into(),
                            folder: String::new(),
                            sql: "select 1 as v".into(),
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
                let _ = app.take_commands();
            },
            screen,
        )
}

fn names() -> Vec<String> {
    prefs::snapshot()
        .reports
        .into_iter()
        .map(|r| r.name)
        .collect()
}

#[test]
fn a_new_report_never_replaces_the_selected_one_and_a_taken_name_is_refused() {
    let mut h = harness();
    h.run_steps(4);
    // Select the user's report, then start a new one.
    h.get_by_label_contains("Sales").click();
    h.run_steps(3);
    h.get_by_label("New report").click();
    h.run_steps(3);
    h.check_accessibility();
    assert!(
        h.query_by_label("Delete").is_none(),
        "a report not saved yet has nothing to delete"
    );

    // A name already taken is refused, and the report keeps its content.
    h.get_by_label("Name").click();
    h.run_steps(2);
    h.get_by_label("Name").type_text("Sales");
    h.get_by_label("SQL").click();
    h.run_steps(2);
    h.get_by_label("SQL").type_text("select 2 as w");
    h.run_steps(2);
    h.get_by_label("Save").click();
    h.run_steps(3);
    assert!(h.query_by_label_contains("already exists").is_some());
    assert_eq!(names(), ["Sales"]);
    assert_eq!(prefs::snapshot().reports[0].sql, "select 1 as v");

    // Under a new name it is added next to the selected report.
    h.get_by_label("Name").click();
    h.run_steps(2);
    for _ in 0..5 {
        h.key_press(egui::Key::Backspace);
        h.run_steps(1);
    }
    h.get_by_label("Name").click();
    h.run_steps(2);
    h.get_by_label("Name").type_text("Stock");
    h.run_steps(2);
    h.get_by_label("Save").click();
    h.run_steps(3);
    assert_eq!(names(), ["Sales", "Stock"]);

    // Editing the saved report offers Delete, which removes that report only.
    h.get_by_label("Edit report").click();
    h.run_steps(3);
    h.get_by_label("Delete").click();
    h.run_steps(3);
    assert_eq!(names(), ["Sales"]);
}
