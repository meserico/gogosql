//! "Import connection string…" in the New connection dialog: the button opens the dialog, a
//! pasted SQL Server string switches the engine and fills the fields once applied, and Escape
//! closes the import dialog before the editor.

use egui::Key;
use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_ui::app::GoGoSqlApp;
use gogosql_ui::commands::AppCommand;

mod common;

const IMPORT: &str = "Import connection string…";
const FIELD: &str = "Connection string";

fn app(dir: &std::path::Path) -> Harness<'static, GoGoSqlApp> {
    gogosql_localization::set_culture("en");
    let dir = dir.to_path_buf();
    let mut h = Harness::builder()
        .with_size([1280.0, 860.0])
        .with_step_dt(0.05)
        .build_eframe(move |cc| {
            let paths = gogosql_core::AppPaths::with_user_data_dir(&dir);
            let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
            GoGoSqlApp::new(cc, paths, stores)
        });
    common::enter_last_session(&mut h);
    h.state_mut().test_state().send(AppCommand::NewConnection);
    h.run_steps(12);
    h
}

fn field_value(h: &Harness<'_, GoGoSqlApp>, label: &str) -> String {
    h.query_all_by_label(label)
        .find(|n| n.accesskit_node().role() == Role::TextInput)
        .and_then(|n| n.accesskit_node().value())
        .unwrap_or_else(|| panic!("no `{label}` field"))
}

/// A button by its text, the icon before it aside, clicked as a mouse does: the pointer rests
/// on it for a frame first.
fn click_button(h: &mut Harness<'static, GoGoSqlApp>, text: &str) {
    let button = |h: &Harness<'static, GoGoSqlApp>| {
        h.query_all_by_label_contains(text)
            .find(|n| n.accesskit_node().role() == Role::Button)
            .unwrap_or_else(|| panic!("no `{text}` button"))
            .accesskit_node()
            .id()
    };
    let id = button(h);
    h.get_by(|n| n.id() == id).hover();
    h.run_steps(1);
    let id = button(h);
    h.get_by(|n| n.id() == id).click();
}

fn open_import(h: &mut Harness<'static, GoGoSqlApp>) {
    click_button(h, IMPORT);
    h.run_steps(6);
    assert!(
        h.query_by_label(FIELD).is_some(),
        "the import dialog opened"
    );
}

#[test]
fn a_sql_server_string_fills_the_new_connection() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    open_import(&mut h);
    h.get_by_label(FIELD).focus();
    h.run_steps(2);
    h.get_by_label(FIELD).type_text(
        r"Data Source=tcp:db1\SQLEXPRESS,1444;Initial Catalog=app;User ID=sa;Password='p;w';Connect Timeout=30",
    );
    h.run_steps(4);
    // The preview names the engine it switches to and lists what is left out.
    assert!(
        h.query_by_label("The engine changes to SQL Server.")
            .is_some()
    );
    assert!(h.query_by_label("No matching setting").is_some());
    click_button(&mut h, "Apply");
    h.run_steps(8);
    assert!(h.query_by_label(FIELD).is_none(), "the dialog closed");
    assert_eq!(field_value(&h, "Host *"), r"db1\SQLEXPRESS");
    assert_eq!(field_value(&h, "Port"), "1444");
    assert_eq!(field_value(&h, "Database"), "app");
    assert_eq!(field_value(&h, "User name"), "sa");
}

#[test]
fn escape_closes_the_import_dialog_then_the_editor() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    open_import(&mut h);
    h.key_press(Key::Escape);
    h.run_steps(6);
    assert!(
        h.query_by_label(FIELD).is_none(),
        "Escape closed the import dialog"
    );
    assert!(
        h.query_by_label_contains(IMPORT).is_some(),
        "the connection editor stays open"
    );
    h.key_press(Key::Escape);
    h.run_steps(12);
    assert!(
        h.query_by_label_contains(IMPORT).is_none(),
        "a second Escape closed the editor"
    );
}
