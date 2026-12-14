//! Headless UI test of "Compare schemas…" opened from the Database menu: source and target
//! connections are chosen in the dialog, excluded names stay out of the comparison, and the
//! column-order option decides whether a table whose columns only moved is Different.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_data::Session;
use gogosql_ui::admin::schema_compare::SchemaCompare;
use gogosql_ui::overlays::Overlay;
use gogosql_ui::state::AppState;
use std::sync::Arc;

mod common;

struct Screen {
    app: Option<AppState>,
    dir: tempfile::TempDir,
    dialog: Option<SchemaCompare>,
    /// Opens the dialog on the first connection (`None`: on no connection).
    open: fn(Option<Arc<Session>>) -> SchemaCompare,
}

fn descriptor(name: &str, path: &std::path::Path) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: name.into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: [("DataSource".to_string(), path.to_string_lossy().to_string())]
            .into_iter()
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    }
}

fn harness() -> Harness<'static, Screen> {
    harness_with(1100.0, SchemaCompare::from_menu)
}

fn harness_with(
    width: f32,
    open: fn(Option<Arc<Session>>) -> SchemaCompare,
) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        dir: tempfile::tempdir().unwrap(),
        dialog: None,
        open,
    };
    Harness::builder().with_size([width, 900.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            if s.app.is_none() {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let app = AppState::new(ui.ctx().clone(), paths, stores);
                let a = app
                    .connections
                    .connect(
                        &descriptor("a_db", &s.dir.path().join("a.db")),
                        &Default::default(),
                    )
                    .expect("sqlite opens");
                a.with_connection(|c| {
                    c.execute("create table orders (id integer, total numeric)", &[])?;
                    c.execute("create table customers (id integer)", &[])?;
                    c.execute("create table tmp_scratch (id integer)", &[])
                })
                .unwrap();
                let b = app
                    .connections
                    .connect(
                        &descriptor("b_db", &s.dir.path().join("b.db")),
                        &Default::default(),
                    )
                    .expect("sqlite opens");
                b.with_connection(|c| {
                    c.execute("create table orders (total numeric, id integer)", &[])
                })
                .unwrap();
                s.dialog = Some((s.open)(Some(a)));
                s.app = Some(app);
            }
            let app = s.app.as_mut().unwrap();
            if let Some(dialog) = &mut s.dialog {
                let _ = dialog.ui(ui, app);
            }
            let _ = app.take_commands();
        },
        screen,
    )
}

/// Opens the Options accordion (collapsed by default).
fn open_options(h: &mut Harness<'_, Screen>) {
    h.get_by_role_and_label(Role::DisclosureTriangle, "Options")
        .click();
    h.run_steps(20);
}

fn compare(h: &mut Harness<'_, Screen>) {
    h.query(
        egui_kittest::kittest::by()
            .role(Role::Button)
            .predicate(|n| n.label().is_some_and(|l| l.ends_with("Compare"))),
    )
    .expect("the Compare button")
    .click_accesskit();
    for _ in 0..300 {
        h.step();
        if h.query_by_label_contains("Loading").is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    h.run_steps(3);
}

#[test]
fn the_menu_compares_any_two_connections_with_exclusions() {
    let mut h = harness();
    h.run_steps(3);
    // Source and target are chosen in the dialog, each with its schema.
    assert_eq!(h.query_all_by_label("Schema / database").count(), 2);
    open_options(&mut h);
    h.get_by_role_and_label(Role::ComboBox, "Target").click();
    h.run_steps(2);
    h.get_by_label("b_db").click();
    h.run_steps(2);
    // Excluded names are left out.
    let exclude = h.get_by_role_and_label(Role::TextInput, "Exclude objects");
    exclude.focus();
    h.run_steps(1);
    h.get_by_role_and_label(Role::TextInput, "Exclude objects")
        .type_text("tmp_*");
    h.run_steps(2);
    h.check_accessibility();
    compare(&mut h);
    assert!(
        h.query_by_label("customers").is_some(),
        "a table only in the source is listed"
    );
    assert!(h.query_by_label("tmp_scratch").is_none(), "excluded");
    // Column order is ignored by default: orders is identical, hidden.
    assert!(h.query_by_label("orders").is_none());
    // Not ignored, the moved columns make it Different.
    h.get_by_label("Column order").click();
    h.run_steps(2);
    compare(&mut h);
    assert!(
        h.query_by_label("orders").is_some(),
        "a table whose columns only moved is Different"
    );
}

#[test]
fn apply_follows_the_compared_target_not_the_box() {
    use egui_kittest::kittest::NodeT;
    let mut h = harness();
    h.run_steps(3);
    h.get_by_role_and_label(Role::ComboBox, "Target").click();
    h.run_steps(2);
    h.get_by_label("b_db").click();
    h.run_steps(2);
    compare(&mut h);
    let apply = |h: &Harness<'_, Screen>| {
        h.query(
            egui_kittest::kittest::by()
                .role(Role::Button)
                .predicate(|n| n.label().is_some_and(|l| l.starts_with("Apply to target"))),
        )
        .expect("the Apply button")
        .accesskit_node()
        .is_disabled()
    };
    assert!(!apply(&h), "the compared script can be applied");
    // Another target chosen after the comparison: nothing may run there.
    h.get_by_role_and_label(Role::ComboBox, "Target").click();
    h.run_steps(2);
    h.get_by_role_and_label(Role::Button, "a_db").click();
    h.run_steps(3);
    assert!(
        h.query_by_label_contains("The target changed since this comparison")
            .is_some()
    );
    assert!(apply(&h), "Apply still enabled for another target");
}

fn rect(h: &Harness<'_, Screen>, role: Role, label: &str) -> egui::Rect {
    h.get_by_role_and_label(role, label).rect()
}

fn compare_enabled(h: &Harness<'_, Screen>) -> bool {
    use egui_kittest::kittest::NodeT;
    !h.query(
        egui_kittest::kittest::by()
            .role(Role::Button)
            .predicate(|n| n.label().is_some_and(|l| l.ends_with("Compare"))),
    )
    .expect("the Compare button")
    .accesskit_node()
    .is_disabled()
}

#[test]
fn source_and_target_cards_stand_side_by_side_with_aligned_columns() {
    let mut h = harness();
    h.run_steps(4);
    let source = rect(&h, Role::ComboBox, "Source");
    let target = rect(&h, Role::ComboBox, "Target");
    let source_schema = rect(&h, Role::TextInput, "Source schema or database");
    let target_schema = rect(&h, Role::TextInput, "Target schema or database");
    assert!(
        (source.top() - target.top()).abs() < 1.0 && target.left() > source.right(),
        "the cards stand side by side: {source:?} {target:?}"
    );
    // One label column per card: every control of a card starts at the same x, and both
    // cards place it at the same offset.
    assert!((source.left() - source_schema.left()).abs() < 1.0);
    assert!((target.left() - target_schema.left()).abs() < 1.0);
    assert!(
        (source.width() - target.width()).abs() < 1.0,
        "the two cards are balanced"
    );
    // Swapping trades connection and schema between the cards.
    h.get_by_role_and_label(Role::ComboBox, "Target").click();
    h.run_steps(2);
    h.get_by_label("b_db").click();
    h.run_steps(2);
    h.get_by_role_and_label(Role::Button, "Swap source and target")
        .click();
    h.run_steps(2);
    let source_combo = h.get_by_role_and_label(Role::ComboBox, "Source");
    assert_eq!(source_combo.value().as_deref(), Some("b_db"));
    h.check_accessibility();
}

#[test]
fn a_narrow_dialog_stacks_the_cards() {
    let mut h = harness_with(560.0, SchemaCompare::from_menu);
    h.run_steps(4);
    let source = rect(&h, Role::ComboBox, "Source");
    let source_schema = rect(&h, Role::TextInput, "Source schema or database");
    let target = rect(&h, Role::ComboBox, "Target");
    assert!(
        target.top() > source_schema.bottom(),
        "the Target card is under the Source card"
    );
    assert!((source.left() - target.left()).abs() < 1.0);
}

#[test]
fn compare_says_what_is_missing_until_the_inputs_are_complete() {
    let mut h = harness_with(1100.0, |_| SchemaCompare::from_menu(None));
    h.run_steps(4);
    assert!(!compare_enabled(&h));
    assert!(h.query_by_label("Choose the source connection").is_some());
    h.get_by_role_and_label(Role::ComboBox, "Source").click();
    h.run_steps(2);
    h.get_by_label("a_db").click();
    h.run_steps(2);
    assert!(!compare_enabled(&h));
    assert!(h.query_by_label("Choose the target connection").is_some());
    h.get_by_role_and_label(Role::ComboBox, "Target").click();
    h.run_steps(2);
    h.get_by_label("b_db").click();
    h.run_steps(2);
    assert!(compare_enabled(&h));
    assert!(h.query_by_label("Choose the target connection").is_none());

    // A DDL script as the source: cancelling the file dialog goes back to the connection.
    gogosql_ui::file_dialogs::script_answers([None]);
    h.get_by_role_and_label(Role::RadioButton, "DDL script")
        .click();
    h.run_steps(3);
    assert!(compare_enabled(&h), "back on the connection");
    let ddl = h.state().dir.path().join("schema.sql");
    std::fs::write(&ddl, "create table invoices (id integer);").unwrap();
    gogosql_ui::file_dialogs::script_answers([Some(ddl.clone())]);
    h.get_by_role_and_label(Role::RadioButton, "DDL script")
        .click();
    h.run_steps(3);
    assert_eq!(
        h.get_by_role_and_label(Role::TextInput, "Script file")
            .value()
            .as_deref(),
        Some(ddl.display().to_string().as_str())
    );
    compare(&mut h);
    assert!(
        h.query_by_label("invoices").is_some(),
        "read from the script"
    );
}

#[test]
fn the_options_accordion_opens_and_closes() {
    let mut h = harness();
    h.run_steps(4);
    assert!(
        h.query_by_label("Exclude objects").is_none(),
        "collapsed at first"
    );
    open_options(&mut h);
    assert!(h.query_by_label("Column order").is_some());
    let tables = |h: &Harness<'_, Screen>| {
        use egui_kittest::kittest::NodeT;
        h.get_by_role_and_label(Role::CheckBox, "Tables")
            .accesskit_node()
            .toggled()
    };
    assert_eq!(tables(&h), Some(egui::accesskit::Toggled::True));
    h.get_by_role_and_label(Role::Button, "Select none").click();
    h.run_steps(2);
    assert_eq!(tables(&h), Some(egui::accesskit::Toggled::False));
    h.get_by_role_and_label(Role::Button, "Select all").click();
    h.run_steps(2);
    assert_eq!(tables(&h), Some(egui::accesskit::Toggled::True));
    h.get_by_role_and_label(Role::DisclosureTriangle, "Options")
        .click();
    h.run_steps(20);
    assert!(h.query_by_label("Column order").is_none(), "closed again");
}
