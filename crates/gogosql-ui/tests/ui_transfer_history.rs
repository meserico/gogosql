//! Headless UI tests of the transfer histories, which live inside the export and import wizards:
//! the Tools menu offers only Import Data… and Export Data…, the wizard's switch shows the
//! history with its count, Remove from the history and Clear the history (asked first) rewrite
//! it, and Repeat or Open definition… loads a transfer back into the same wizard.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ExportHistoryEntry, ImportHistoryEntry, import_definition};
use gogosql_ui::app::GoGoSqlApp;
use gogosql_ui::commands::AppCommand;
use gogosql_ui::overlays::export_wizard::ExportWizard;
use gogosql_ui::overlays::import_wizard::ImportWizard;
use gogosql_ui::overlays::{Overlay, OverlayResult};
use gogosql_ui::state::AppState;

mod common;

type Build = Box<dyn Fn(&AppState, &std::path::Path) -> Box<dyn Overlay>>;

/// The wizard under test, or the confirmation it asked for, drawn in its place.
struct Screen {
    app: Option<AppState>,
    wizard: Option<Box<dyn Overlay>>,
    dialog: Option<Box<dyn Overlay>>,
    build: Build,
    dir: tempfile::TempDir,
}

fn harness(
    seed: impl Fn(&AppState, &std::path::Path) + 'static,
    build: Build,
) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        wizard: None,
        dialog: None,
        build,
        dir: tempfile::tempdir().unwrap(),
    };
    Harness::builder().with_size([900.0, 800.0]).build_ui_state(
        move |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let app = AppState::new(ui.ctx().clone(), paths, stores);
                seed(&app, s.dir.path());
                app
            });
            if let Some(dialog) = &mut s.dialog {
                if dialog.ui(ui, app) == OverlayResult::Close {
                    s.dialog = None;
                }
            } else {
                let wizard = s.wizard.get_or_insert_with(|| (s.build)(app, s.dir.path()));
                wizard.ui(ui, app);
            }
            for command in app.take_commands() {
                if let AppCommand::ShowConfirmation(c) = command {
                    s.dialog = Some(c);
                }
            }
        },
        screen,
    )
}

/// Steps until a node whose name contains `label` shows, or fails after about 5 seconds.
fn wait(h: &mut Harness<'_, Screen>, label: &str) {
    for _ in 0..500 {
        h.step();
        if common::shows(h, label) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("`{label}` never showed");
}

/// The buttons (switch sides included) whose name contains `label`.
fn buttons<'a>(
    h: &'a Harness<'_, Screen>,
    label: &'a str,
) -> impl Iterator<Item = egui_kittest::Node<'a>> + 'a {
    h.query_all_by(move |n| {
        n.role() == Role::Button && n.label().is_some_and(|l| l.contains(label))
    })
}

fn click(h: &mut Harness<'_, Screen>, label: &str) {
    buttons(h, label)
        .next()
        .unwrap_or_else(|| panic!("no button `{label}`"))
        .click();
    h.run_steps(2);
}

fn export(name: &str) -> ExportHistoryEntry {
    ExportHistoryEntry {
        id: uuid::Uuid::new_v4(),
        connection_id: uuid::Uuid::new_v4(),
        connection_name: "gone".into(),
        destination_path: format!("/tmp/{name}.csv"),
        objects: vec![gogosql_abstractions::ExportedObject {
            name: name.into(),
            schema_name: None,
            kind: "Table".into(),
            qualified_name: name.into(),
        }],
        ..Default::default()
    }
}

fn import(dir: &std::path::Path, table: &str) -> ImportHistoryEntry {
    let source = dir.join(format!("{table}.csv"));
    std::fs::write(&source, "id\n1\n").unwrap();
    ImportHistoryEntry {
        id: uuid::Uuid::new_v4(),
        connection_id: uuid::Uuid::new_v4(),
        connection_name: "nowhere".into(),
        source_path: source.to_string_lossy().into_owned(),
        format_id: "csv".into(),
        is_new_table: true,
        target_table: table.into(),
        ..Default::default()
    }
}

#[test]
fn the_tools_menu_offers_only_import_and_export() {
    gogosql_localization::set_culture("en");
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_path_buf();
    let mut h = Harness::builder()
        .with_size([1200.0, 800.0])
        .with_step_dt(0.05)
        .build_eframe(move |cc| {
            let paths = gogosql_core::AppPaths::with_user_data_dir(&data);
            let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
            GoGoSqlApp::new(cc, paths, stores)
        });
    common::enter_last_session(&mut h);
    h.get_by_role_and_label(Role::Button, "Tools").click();
    h.run_steps(4);
    assert!(common::shows(&h, "Import Data…"));
    assert!(common::shows(&h, "Export Data…"));
    for gone in ["Recent exports", "Recent imports"] {
        assert!(
            !common::shows(&h, gone),
            "the Tools menu still offers `{gone}`"
        );
    }
}

#[test]
fn the_export_history_lists_removes_and_clears_after_asking() {
    let mut h = harness(
        |app, _| {
            for name in ["orders", "customers"] {
                app.stores.exports().add(export(name)).unwrap();
            }
        },
        Box::new(|app, _| Box::new(ExportWizard::new(app, None))),
    );
    // The wizard opens on a new export; the switch counts the history read in the background.
    wait(&mut h, "Recent exports (2)");
    assert!(common::shows(&h, "New export"));
    assert!(common::shows(&h, "What to export"));
    click(&mut h, "Recent exports (2)");
    wait(&mut h, "orders");
    assert!(common::shows(&h, "customers"));
    assert_eq!(buttons(&h, "Repeat").count(), 2);

    // Repeating an export whose connection is gone keeps the history up.
    click(&mut h, "Repeat");
    assert!(common::shows(&h, "Clear the history"));

    h.get_all_by_role_and_label(Role::Button, "Remove from the history")
        .next()
        .unwrap()
        .click();
    wait(&mut h, "Recent exports (1)");
    assert_eq!(
        h.state()
            .app
            .as_ref()
            .unwrap()
            .stores
            .exports()
            .load()
            .unwrap()
            .len(),
        1
    );

    // Clear the history asks first; only the answer empties it.
    click(&mut h, "Clear the history");
    assert!(h.state().dialog.is_some(), "Clear the history asks first");
    wait(&mut h, "Clear the history?");
    click(&mut h, "Clear the history");
    wait(&mut h, "Recent exports (0)");
    assert!(common::shows(&h, "No export yet"));
    assert!(
        h.state()
            .app
            .as_ref()
            .unwrap()
            .stores
            .exports()
            .load()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn repeating_an_import_loads_it_into_the_same_wizard() {
    let mut h = harness(
        |app, dir| {
            app.stores.imports().add(import(dir, "people")).unwrap();
        },
        Box::new(|app, _| Box::new(ImportWizard::new(app, None, None).showing_history())),
    );
    wait(&mut h, "Recent imports (1)");
    wait(&mut h, "people.csv");
    click(&mut h, "Repeat");
    // No connection by that name: the import comes back on its target, for one to be chosen.
    wait(&mut h, "Destination table");
    assert!(!common::shows(&h, "Clear the history"));
    // The history came along: still counted, not read again.
    assert!(common::shows(&h, "Recent imports (1)"));
}

#[test]
fn an_import_definition_opens_from_the_history() {
    let mut h = harness(
        |_, dir| {
            let definition = dir.join(format!("saved.{}", import_definition::EXTENSION));
            import_definition::write(&definition, &import(dir, "from_file")).unwrap();
            gogosql_ui::file_dialogs::script_answers([Some(definition)]);
        },
        Box::new(|app, _| Box::new(ImportWizard::new(app, None, None).showing_history())),
    );
    wait(&mut h, "Recent imports (0)");
    assert!(common::shows(&h, "No import yet"));
    click(&mut h, "Open definition…");
    wait(&mut h, "Destination table");
}
