//! Headless UI tests of the ER diagram on a SQLite database: every table and relationship is a
//! node screen readers announce, the arrow keys move the keyboard focus from table to table,
//! and in edit mode a column added on the diagram becomes a pending change that Save (Ctrl+S)
//! applies.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_data::Session;
use gogosql_ui::commands::{AppCommand, ErScope};
use gogosql_ui::documents::Document;
use gogosql_ui::documents::er_diagram::ErDiagramDocument;
use gogosql_ui::overlays::{Overlay, OverlayResult};
use gogosql_ui::state::AppState;
use std::sync::Arc;

mod common;

struct Screen {
    app: Option<AppState>,
    dir: tempfile::TempDir,
    session: Option<Arc<Session>>,
    document: Option<ErDiagramDocument>,
    overlay: Option<Box<dyn Overlay>>,
    sent: Vec<AppCommand>,
}

fn harness() -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        dir: tempfile::tempdir().unwrap(),
        session: None,
        document: None,
        overlay: None,
        sent: Vec::new(),
    };
    Harness::builder()
        .with_size([1000.0, 700.0])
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
                    let db = s.dir.path().join("demo.db");
                    let descriptor = ConnectionDescriptor {
                        id: uuid::Uuid::new_v4(),
                        display_name: "demo".into(),
                        provider_id: ProviderId::new("sqlite"),
                        parameters: [("DataSource".to_string(), db.to_string_lossy().to_string())]
                            .into_iter()
                            .collect(),
                        environment: Default::default(),
                        is_read_only: false,
                    };
                    let session = app
                        .connections
                        .connect(&descriptor, &Default::default())
                        .expect("sqlite opens");
                    session
                        .with_connection(|c| {
                            c.execute(
                                "create table customers (id integer primary key, name text)",
                                &[],
                            )?;
                            c.execute(
                                "create table orders (id integer primary key, customer_id integer \
                             references customers (id), total numeric)",
                                &[],
                            )
                        })
                        .unwrap();
                    s.document = Some(ErDiagramDocument::new(
                        &app,
                        7,
                        session.clone(),
                        ErScope::Schema(None),
                    ));
                    s.session = Some(session);
                    s.app = Some(app);
                }
                let app = s.app.as_mut().unwrap();
                if let Some(overlay) = &mut s.overlay
                    && overlay.ui(ui, app) == OverlayResult::Close
                {
                    s.overlay = None;
                }
                if s.overlay.is_none()
                    && let Some(doc) = &mut s.document
                {
                    doc.ui(ui, app);
                }
                for command in app.take_commands() {
                    match command {
                        AppCommand::ShowOverlay(overlay) => s.overlay = Some(overlay),
                        // The shell hands a document its own actions back.
                        AppCommand::DocumentAction { id: 7, action } => {
                            if let Some(doc) = &mut s.document {
                                doc.on_action(action, app);
                            }
                        }
                        other => s.sent.push(other),
                    }
                }
            },
            screen,
        )
}

fn step_until(
    h: &mut Harness<'_, Screen>,
    what: &str,
    done: impl Fn(&Harness<'_, Screen>) -> bool,
) {
    for _ in 0..400 {
        h.step();
        if done(h) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{what} never happened");
}

/// The button whose label is `text`, after its icon.
fn button<'a>(h: &'a Harness<'_, Screen>, text: &'a str) -> egui_kittest::Node<'a> {
    let suffix = format!("  {text}");
    h.query(
        egui_kittest::kittest::by()
            .role(Role::Button)
            .predicate(move |n| {
                n.label()
                    .is_some_and(|l| l == text || l.ends_with(suffix.as_str()))
            }),
    )
    .unwrap_or_else(|| panic!("no button {text}"))
}

fn loaded(h: &mut Harness<'_, Screen>) {
    h.run_steps(2);
    step_until(h, "the diagram loads", |h| {
        h.query_by_label_contains("Table orders").is_some()
    });
    h.run_steps(2);
}

#[test]
fn tables_and_relationships_are_announced_and_reached_by_keyboard() {
    let mut h = harness();
    loaded(&mut h);
    let orders = h.get_by_label_contains("Table orders");
    let label = format!("{orders:?}");
    assert!(label.contains("customer_id integer"), "{label}");
    assert!(label.contains("references customers"), "{label}");
    assert!(
        format!("{:?}", h.get_by_label_contains("Table customers")).contains("primary key"),
        "keys are announced"
    );
    let relation = h.get_by_label_contains("Relationship");
    let label = format!("{relation:?}");
    assert!(
        label.contains("orders (customer_id) references customers (id)"),
        "{label}"
    );
    h.check_accessibility();

    // The keyboard reaches a table, and the arrows move on to the next one.
    h.get_by_label_contains("Table customers").focus();
    h.run_steps(2);
    assert!(h.get_by_label_contains("Table customers").is_focused());
    h.key_press(egui::Key::ArrowDown);
    h.run_steps(2);
    assert!(h.get_by_label_contains("Table orders").is_focused());
    h.key_press(egui::Key::ArrowDown);
    h.run_steps(2);
    assert!(
        h.get_by_label_contains("Table customers").is_focused(),
        "the focus wraps around"
    );
}

#[test]
fn a_column_added_on_the_diagram_is_applied_with_save() {
    let mut h = harness();
    loaded(&mut h);
    h.get_by_label(&format!("{}  Edit", gogosql_ui::icons::EDIT))
        .click_accesskit();
    h.run_steps(2);
    h.get_by_label_contains("Table customers").click_accesskit();
    h.run_steps(2);
    button(&h, "Add column").click_accesskit();
    h.run_steps(2);
    h.check_accessibility();
    // A name that is taken is refused.
    h.get_by_role_and_label(Role::TextInput, "Name").focus();
    h.run_steps(1);
    h.get_by_role_and_label(Role::TextInput, "Name")
        .type_text("name");
    h.run_steps(1);
    button(&h, "Add").click_accesskit();
    h.run_steps(2);
    assert!(
        h.query_by_label("The table already has a column with this name.")
            .is_some()
    );
    h.get_by_role_and_label(Role::TextInput, "Name").focus();
    h.run_steps(1);
    h.get_by_role_and_label(Role::TextInput, "Name")
        .type_text("_2");
    h.run_steps(1);
    button(&h, "Add").click_accesskit();
    h.run_steps(2);
    assert!(
        h.query_by_label_contains("Apply pending (1)").is_some(),
        "the column waits as a pending change"
    );
    assert!(
        format!("{:?}", h.get_by_label_contains("Table customers")).contains("name_2"),
        "the box shows the new column"
    );
    assert!(h.state().document.as_ref().unwrap().has_unsaved_work());

    // Ctrl+S: the shell routes Save to the document in front.
    assert_eq!(
        gogosql_ui::gestures::ER_APPLY_PENDING,
        gogosql_ui::gestures::SAVE_FILE
    );
    {
        let s = h.state_mut();
        let app = s.app.as_mut().unwrap();
        s.document.as_mut().unwrap().on_action("save", app);
    }
    h.run_steps(3);
    assert!(h.state().document.as_ref().unwrap().is_saving());
    // A dismissed Apply dialog ends the save (through its signal, as for every document):
    // nothing waits on it any more, and the changes stay pending.
    h.state_mut().overlay = None;
    h.run_steps(3);
    let doc = h.state().document.as_ref().unwrap();
    assert!(!doc.is_saving(), "a dismissed apply ends the wait");
    assert!(doc.has_unsaved_work(), "the changes are still pending");
    {
        let s = h.state_mut();
        let app = s.app.as_mut().unwrap();
        s.document.as_mut().unwrap().on_action("save", app);
    }
    h.run_steps(3);
    assert!(h.state().overlay.is_some(), "Save opens the apply dialog");
    h.get_by_role_and_label(Role::Button, "Run")
        .click_accesskit();
    step_until(&mut h, "the script runs", |h| {
        h.query_by_label_contains("succeeded").is_some()
    });
    let session = h.state().session.clone().unwrap();
    let columns = session
        .with_connection(|c| {
            c.query_strings("select name from pragma_table_info('customers')", &[])
        })
        .unwrap();
    assert!(columns.iter().any(|c| c == "name_2"), "{columns:?}");
    h.get_by_role_and_label(Role::Button, "Close")
        .click_accesskit();
    step_until(&mut h, "the pending changes are cleared", |h| {
        h.state()
            .document
            .as_ref()
            .is_some_and(|d| !d.has_unsaved_work())
    });
}

#[test]
fn the_keyboard_reaches_header_colours_links_and_notes() {
    let mut h = harness();
    loaded(&mut h);
    // A table reached by the keyboard is selected; the toolbar offers its colour.
    h.get_by_label_contains("Table orders").focus();
    h.run_steps(2);
    button(&h, "Header colour").click_accesskit();
    h.run_steps(2);
    h.get_by_role_and_label(Role::Button, "Blue")
        .click_accesskit();
    h.run_steps(2);
    assert!(
        h.state().document.as_ref().unwrap().has_unsaved_work(),
        "the colour is a change of the layout"
    );

    // In edit mode, "Link to" proposes the foreign key without a drag.
    h.get_by_label(&format!("{}  Edit", gogosql_ui::icons::EDIT))
        .click_accesskit();
    h.run_steps(2);
    h.get_by_label_contains("Table orders").focus();
    h.run_steps(2);
    button(&h, "Link to").click_accesskit();
    h.run_steps(2);
    h.get_by_role_and_label(Role::Button, "customers")
        .click_accesskit();
    h.run_steps(2);
    assert!(
        h.query_by_label_contains("Apply pending (1)").is_some(),
        "the link waits as a pending change"
    );

    // A note opens for editing with Enter, and Escape closes the editor.
    button(&h, "Layout").click_accesskit();
    h.run_steps(2);
    h.get_by_role_and_label(Role::Button, "Add note")
        .click_accesskit();
    h.run_steps(2);
    assert!(h.query_by_role_and_label(Role::TextInput, "Note").is_some());
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    assert!(h.query_by_role_and_label(Role::TextInput, "Note").is_none());
    h.get_by_role_and_label(Role::Button, "Note").focus();
    h.run_steps(1);
    h.key_press(egui::Key::Enter);
    h.run_steps(2);
    assert!(
        h.query_by_role_and_label(Role::TextInput, "Note").is_some(),
        "Enter opens the note"
    );
    h.check_accessibility();
}
