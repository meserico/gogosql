//! Headless UI test of the ER diagram's Print / Export PDF dialog: its choices change the page
//! plan it announces, and Export writes the PDF to the file the (scripted) save dialog answers.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::{ColumnDefinition, TableDefinition};
use gogosql_ui::documents::er_diagram::ErTable;
use gogosql_ui::documents::er_print::PrintPanel;
use gogosql_ui::state::AppState;

mod common;

struct Screen {
    panel: PrintPanel,
    tables: Vec<ErTable>,
    open: bool,
    app: Option<AppState>,
    dir: tempfile::TempDir,
}

fn tables() -> Vec<ErTable> {
    (0..12)
        .map(|i| ErTable {
            definition: TableDefinition {
                name: format!("заказы_{i}"),
                columns: vec![ColumnDefinition::new("номер", "integer")],
                ..Default::default()
            },
            position: egui::pos2((i % 4) as f32 * 600.0, (i / 4) as f32 * 500.0),
            rules: gogosql_sql::identifiers::IdentifierRules::CASE_INSENSITIVE,
        })
        .collect()
}

fn harness(print: bool) -> Harness<'static, Screen> {
    harness_with(print, tables())
}

fn harness_with(print: bool, tables: Vec<ErTable>) -> Harness<'static, Screen> {
    let screen = Screen {
        panel: PrintPanel::new(print, egui::Id::unique("print_test")),
        tables,
        open: true,
        app: None,
        dir: tempfile::tempdir().unwrap(),
    };
    Harness::builder().with_size([900.0, 700.0]).build_ui_state(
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
            if s.open {
                let view = gogosql_ui::documents::er_diagram::ErView::default();
                let picture = gogosql_ui::documents::er_diagram::ErPicture {
                    tables: &s.tables,
                    relations: &[],
                    view: &view,
                    show_schema: false,
                };
                s.open = s.panel.show(ui.ctx(), app, &picture, 0, "diagram");
            }
        },
        screen,
    )
}

fn settle(h: &mut Harness<'_, Screen>) {
    h.run_steps(4);
    // The fonts are chosen in the background; Export waits for them.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while h.query_by_label_contains("Checking the fonts").is_some()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
        h.run_steps(1);
    }
    h.check_accessibility();
}

fn pages_hint(h: &Harness<'_, Screen>) -> String {
    let node = h.get_by_label_contains(" × ");
    node.value().unwrap_or_else(|| format!("{node:?}"))
}

#[test]
fn the_choices_change_the_plan_and_export_writes_the_pdf() {
    let mut h = harness(false);
    settle(&mut h);
    assert!(pages_hint(&h).starts_with("1 page,"), "{}", pages_hint(&h));
    // Tiling at 200 % takes several pages.
    h.get_by_role_and_label(Role::RadioButton, "Tile at")
        .click();
    settle(&mut h);
    h.get_by_role(Role::Slider).set_value_accesskit(200.0);
    settle(&mut h);
    let tiled = pages_hint(&h);
    assert!(!tiled.starts_with("1 page,"), "{tiled}");
    // Automatic picks landscape for this wide diagram; portrait needs another plan.
    h.get_by_role_and_label(Role::RadioButton, "Portrait")
        .click();
    settle(&mut h);
    assert_ne!(pages_hint(&h), tiled, "the orientation changes the plan");

    let path = h.state().dir.path().join("out.pdf");
    gogosql_ui::file_dialogs::script_answers([Some(path.clone())]);
    // The button's label starts with its icon.
    h.get_by(|n| n.role() == Role::Button && n.label().is_some_and(|l| l.ends_with("Export PDF…")))
        .click();
    settle(&mut h);
    // The PDF is built and written by a background task: the dialog closes when it lands.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while h.state().open && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
        h.run_steps(1);
    }
    assert!(
        !h.state().open,
        "the dialog closes once the file is written"
    );
    let pdf = std::fs::read(&path).expect("the PDF was written");
    assert!(pdf.starts_with(b"%PDF-1.4"));
    let text = String::from_utf8_lossy(&pdf);
    assert!(text.matches("/Type /Page ").count() > 1, "tiled pages");
    assert!(text.contains("/ToUnicode"));
}

#[test]
fn the_print_dialog_names_its_printer_and_copies_fields() {
    // The accessibility check of the harness fails on inputs without a name.
    let mut h = harness(true);
    settle(&mut h);
    assert!(
        h.query_by_role_and_label(Role::ComboBox, "Printer")
            .is_some()
    );
    assert!(
        h.query_by_role_and_label(Role::SpinButton, "Copies")
            .is_some()
    );
}

#[test]
fn the_dialog_chooses_its_fonts_in_the_background() {
    // Text beyond Latin-1 makes the dialog choose embedded fonts (reading the installed ones
    // when the known fonts fall short): that happens off the interface thread, and the dialog
    // is up, with Export held back, meanwhile.
    let mut tables = tables();
    tables[0].definition.columns[0].name = "注文番号".into();
    let mut h = harness_with(false, tables);
    h.run_steps(2);
    let started = std::time::Instant::now();
    h.run_steps(1);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "a frame of the dialog never waits for the fonts"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while h.query_by_label_contains("Checking the fonts").is_some()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
        h.run_steps(1);
    }
    assert!(h.query_by_label_contains("Checking the fonts").is_none());
    let export = h.get_by(|n| {
        n.role() == egui::accesskit::Role::Button
            && n.label().is_some_and(|l| l.ends_with("Export PDF…"))
    });
    assert!(
        !export.accesskit_node().is_disabled(),
        "Export is offered once the fonts are chosen"
    );
    h.check_accessibility();
}
