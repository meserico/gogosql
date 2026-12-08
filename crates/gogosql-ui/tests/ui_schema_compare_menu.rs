//! Headless UI test of "Compare schemas…" opened from the Database menu: source and target
//! connections are chosen in the dialog, excluded names stay out of the comparison, and the
//! column-order option decides whether a table whose columns only moved is Different.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::admin::schema_compare::SchemaCompare;
use gogosql_ui::overlays::Overlay;
use gogosql_ui::state::AppState;

mod common;

struct Screen {
    app: Option<AppState>,
    dir: tempfile::TempDir,
    dialog: Option<SchemaCompare>,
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
    let screen = Screen {
        app: None,
        dir: tempfile::tempdir().unwrap(),
        dialog: None,
    };
    Harness::builder()
        .with_size([1100.0, 900.0])
        .build_ui_state(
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
                    s.dialog = Some(SchemaCompare::from_menu(Some(a)));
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
    // Source and target are chosen in the dialog.
    assert!(h.query_by_label("Schema").is_some());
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
