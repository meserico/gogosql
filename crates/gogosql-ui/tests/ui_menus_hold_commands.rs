//! Headless UI tests of the rule "menus hold only commands": "Move to folder" lists the
//! existing folders and moves the connection, "New folder…" and the folder's "Rename…" open the
//! name prompt, and no menu holds a text field.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId, connection_options as opts};
use gogosql_ui::commands::AppCommand;
use gogosql_ui::overlays::{Overlay, OverlayResult};
use gogosql_ui::state::AppState;
use gogosql_ui::workspace::WorkbenchCommand as W;
use std::sync::Arc;

mod common;

fn descriptor(name: &str, folder: Option<&str>) -> ConnectionDescriptor {
    let mut parameters: std::collections::BTreeMap<String, String> = Default::default();
    if let Some(f) = folder {
        parameters.insert(opts::FOLDER.into(), f.into());
    }
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: name.into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: parameters.into_iter().collect(),
        environment: Default::default(),
        is_read_only: false,
    }
}

/// What a frame draws: the menu under test, or the dialog one of its items opened.
struct Screen {
    app: Option<AppState>,
    dir: tempfile::TempDir,
    saved: Vec<ConnectionDescriptor>,
    draw: fn(&mut egui::Ui, &mut AppState, &[ConnectionDescriptor]),
    dialog: Option<Box<dyn Overlay>>,
    sent: Vec<AppCommand>,
}

fn harness(
    draw: fn(&mut egui::Ui, &mut AppState, &[ConnectionDescriptor]),
) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        dir: tempfile::tempdir().unwrap(),
        saved: vec![
            descriptor("loose", None),
            descriptor("inside", Some("Test")),
        ],
        draw,
        dialog: None,
        sent: Vec::new(),
    };
    Harness::builder().with_size([600.0, 700.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let mut app = AppState::new(ui.ctx().clone(), paths, stores);
                app.saved_connections = Arc::new(s.saved.clone());
                app
            });
            if let Some(dialog) = &mut s.dialog {
                if let OverlayResult::Close = dialog.ui(ui, app) {
                    s.dialog = None;
                }
            } else {
                (s.draw)(ui, app, &s.saved);
            }
            for command in app.take_commands() {
                match command {
                    AppCommand::ShowOverlay(dialog) => s.dialog = Some(dialog),
                    other => s.sent.push(other),
                }
            }
        },
        screen,
    )
}

fn move_menu(ui: &mut egui::Ui, app: &mut AppState, saved: &[ConnectionDescriptor]) {
    gogosql_ui::tools::folders::move_to_folder_menu(ui, app, &saved[0]);
}

fn moved_to(h: &Harness<'_, Screen>) -> Option<(uuid::Uuid, Vec<String>)> {
    h.state().sent.iter().find_map(|c| match c {
        AppCommand::Workbench(W::MoveConnection { id, folder }) => Some((*id, folder.clone())),
        _ => None,
    })
}

#[test]
fn move_to_folder_lists_the_folders_and_moves_the_connection() {
    let mut h = harness(move_menu);
    h.run_steps(3);
    assert!(
        h.query_by_role(Role::TextInput).is_none(),
        "no field in the menu"
    );
    assert!(
        h.query_by_label("(no folder)").is_none(),
        "a loose connection is already in no folder"
    );
    h.get_by_label_contains("Test").click();
    h.run_steps(2);
    let loose = h.state().saved[0].id;
    assert_eq!(moved_to(&h), Some((loose, vec!["Test".to_string()])));
}

#[test]
fn new_folder_asks_the_name_then_moves_the_connection() {
    let mut h = harness(move_menu);
    h.run_steps(3);
    h.get_by_label("New folder…").click();
    h.run_steps(3);
    let field = h.get_by_role(Role::TextInput);
    // A slash and the name of a folder already there (case folded) are refused.
    field.type_text("a/b");
    h.run_steps(2);
    assert!(
        h.query_by_label("A folder name cannot hold \"/\".")
            .is_some()
    );
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.key_press(egui::Key::Backspace);
    h.get_by_role(Role::TextInput).type_text("TEST");
    h.run_steps(2);
    assert!(
        h.query_by_label("A folder with this name is already here.")
            .is_some()
    );
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.key_press(egui::Key::Backspace);
    h.get_by_role(Role::TextInput).type_text("Reports");
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    let loose = h.state().saved[0].id;
    assert_eq!(moved_to(&h), Some((loose, vec!["Reports".to_string()])));
    assert!(h.state().dialog.is_none(), "Enter closes the prompt");
}

#[test]
fn rename_opens_the_prompt_prefilled_and_renames() {
    let mut h = harness(|ui, app, _| {
        gogosql_ui::tools::folders::folder_menu(ui, app, &["Test".to_string()]);
    });
    h.run_steps(3);
    h.get_by_label_contains("Rename…").click();
    h.run_steps(3);
    // Prefilled with the folder; an empty name is refused.
    assert!(h.query_all_by_value("Test").next().is_some());
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.key_press(egui::Key::Backspace);
    h.run_steps(2);
    assert!(h.query_by_label("Type a name.").is_some());
    h.get_by_role(Role::TextInput).type_text("Prod");
    h.run_steps(2);
    h.get_by_label("OK").click();
    h.run_steps(3);
    let renamed = h.state().sent.iter().any(|c| {
        matches!(c, AppCommand::Workbench(W::MoveFolder { from, to }) if from == &["Test"] && to == &["Prod"])
    });
    assert!(renamed);
    h.check_accessibility();
}

#[test]
fn no_menu_holds_a_text_field() {
    // The menus' contents drawn open: the connection's (with Move to folder), the folder's
    // Rename, and the parts of the main menus.
    let mut h = harness(|ui, app, saved| {
        gogosql_ui::tools::connections::connection_menu(ui, app, &saved[1], None, true);
        gogosql_ui::tools::folders::move_to_folder_menu(ui, app, &saved[1]);
        gogosql_ui::tools::folders::folder_menu(ui, app, &["Test".to_string()]);
        gogosql_ui::workspace::menus::view_menu(ui, app);
        gogosql_ui::workspace::menus::database_menu(ui, app, true);
        gogosql_ui::workspace::menus::tools_menu(ui, app);
        gogosql_ui::workbench::menus::query_menu(ui, app, true);
        gogosql_ui::workbench::menus::database_menu(ui, app);
    });
    h.run_steps(3);
    assert!(h.query_by_label("(no folder)").is_some());
    for role in [Role::TextInput, Role::SpinButton, Role::Slider] {
        assert!(h.query_by_role(role).is_none(), "{role:?} in a menu");
    }
}
