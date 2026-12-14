//! Headless UI tests of the table designer's Apply on a real SQLite database: after the script
//! runs, the designer reads the table back under the name the design gave it, so a renamed
//! table stays readable and a new table switches from CREATE to ALTER for the next Apply.

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::{ConnectionDescriptor, MetadataNode, MetadataNodeKind, ProviderId};
use gogosql_data::Session;
use gogosql_ui::commands::AppCommand;
use gogosql_ui::documents::Document;
use gogosql_ui::documents::table_designer::{DesignerTab, TableDesignerDocument};
use gogosql_ui::overlays::{Overlay, OverlayResult};
use gogosql_ui::state::AppState;
use std::sync::Arc;
use std::time::Duration;

mod common;

fn descriptor(path: &str) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "demo".into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: [("DataSource".to_string(), path.to_string())]
            .into_iter()
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    }
}

/// The node of the table called `name`, found through the catalogue as the explorer finds it.
fn table_node(session: &Session, name: &str) -> MetadataNode {
    fn walk(session: &Session, node: &MetadataNode, name: &str) -> Option<MetadataNode> {
        if node.kind == MetadataNodeKind::Table && node.name == name {
            return Some(node.clone());
        }
        if !node.has_children || node.kind == MetadataNodeKind::Table {
            return None;
        }
        session
            .children(node)
            .ok()?
            .iter()
            .find_map(|c| walk(session, c, name))
    }
    session
        .roots()
        .unwrap()
        .iter()
        .find_map(|r| walk(session, r, name))
        .expect("the table is in the catalogue")
}

/// The columns the catalogue reports for `table`.
fn columns(session: &Session, table: &str) -> usize {
    // The app drops the cached catalogue when the dialog succeeds; this test has no app loop.
    session.invalidate(None);
    session
        .table_definition(&table_node(session, table))
        .unwrap()
        .map(|d| d.columns.len())
        .unwrap_or(0)
}

/// Which designer the test opens.
#[derive(Clone, Copy)]
enum Start {
    NewTable,
    Existing,
}

struct Screen {
    dir: tempfile::TempDir,
    start: Start,
    app: Option<AppState>,
    session: Option<Arc<Session>>,
    document: Option<TableDesignerDocument>,
    /// The Apply dialog the designer asked for, drawn under the designer.
    overlay: Option<Box<dyn Overlay>>,
}

fn harness(start: Start) -> Harness<'static, Screen> {
    let screen = Screen {
        dir: tempfile::tempdir().unwrap(),
        start,
        app: None,
        session: None,
        document: None,
        overlay: None,
    };
    Harness::builder()
        .with_size([1200.0, 900.0])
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
                    let session = app
                        .connections
                        .connect(&descriptor(&db.to_string_lossy()), &Default::default())
                        .expect("sqlite opens");
                    s.document = Some(match s.start {
                        Start::NewTable => {
                            TableDesignerDocument::new_table(1, session.clone(), None)
                        }
                        Start::Existing => {
                            session
                                .with_connection(|c| {
                                    c.execute("create table t (id integer primary key)", &[])
                                })
                                .unwrap();
                            let node = table_node(&session, "t");
                            TableDesignerDocument::open(
                                1,
                                session.clone(),
                                node,
                                DesignerTab::Columns,
                            )
                        }
                    });
                    s.session = Some(session);
                    s.app = Some(app);
                }
                let app = s.app.as_mut().unwrap();
                if let Some(overlay) = &mut s.overlay {
                    let closed = egui::Panel::bottom("apply_dialog")
                        .exact_size(380.0)
                        .show(ui, |ui| overlay.ui(ui, app) == OverlayResult::Close)
                        .inner;
                    if closed {
                        s.overlay = None;
                    }
                }
                s.document.as_mut().unwrap().ui(ui, app);
                for command in app.take_commands() {
                    match command {
                        AppCommand::ShowOverlay(overlay) => s.overlay = Some(overlay),
                        AppCommand::DocumentAction { action, .. } => {
                            s.document.as_mut().unwrap().on_action(action, app)
                        }
                        _ => {}
                    }
                }
            },
            screen,
        )
}

/// Steps until `done` holds, the background work polled once per frame.
fn wait(h: &mut Harness<'static, Screen>, mut done: impl FnMut(&Harness<'static, Screen>) -> bool) {
    for _ in 0..500 {
        h.step();
        if done(h) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out");
}

/// Replaces the text of the field named `name` with `text`. The table's name is edited in
/// place: its title is clicked first when it shows.
fn set_text(h: &mut Harness<'static, Screen>, name: &str, text: &str) {
    if name == "Table" && h.query_by_label("Rename t").is_some() {
        h.get_by_label("Rename t").click();
        h.run_steps(2);
    }
    let field = h
        .get_all_by_label(name)
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::TextInput)
        .expect("the field is there");
    field.focus();
    h.run_steps(1);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.run_steps(1);
    h.key_press(egui::Key::Backspace);
    h.run_steps(1);
    h.get_all_by_label(name)
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::TextInput)
        .unwrap()
        .type_text(text);
    h.run_steps(2);
}

/// Clicks Apply, then Run in the dialog, and waits for the designer to read the table back.
fn apply(h: &mut Harness<'static, Screen>) {
    h.get_by_label_contains("Apply").click();
    h.run_steps(2);
    assert!(h.state().overlay.is_some(), "Apply opens the dialog");
    h.get_by_label("Run").click();
    wait(h, |h| {
        h.query_by_label_contains("Close").is_some() && h.query_by_label("Run").is_none()
    });
    h.state_mut().overlay = None;
    // The success signal is read on the next frame, the definition then arrives in the
    // background.
    wait(h, |h| {
        h.query_by_label_contains("Loading").is_none()
            && h.query_by_label_contains("Add column").is_some()
    });
}

fn session(h: &Harness<'static, Screen>) -> Arc<Session> {
    h.state().session.clone().unwrap()
}

#[test]
fn a_created_table_is_altered_by_the_next_apply() {
    let mut h = harness(Start::NewTable);
    h.run_steps(3);
    set_text(&mut h, "Table", "fresh");
    apply(&mut h);
    let s = session(&h);
    assert_eq!(columns(&s, "fresh"), 1, "the table was created");
    assert!(
        h.query_by_label_contains("cannot describe").is_none(),
        "the new table is read back"
    );
    assert_eq!(
        h.state().document.as_ref().unwrap().title(),
        "Design: fresh"
    );
    assert!(!h.state().document.as_ref().unwrap().has_unsaved_work());

    h.get_by_label_contains("Add column").click();
    h.run_steps(2);
    apply(&mut h);
    assert_eq!(
        columns(&s, "fresh"),
        2,
        "the second Apply altered the table instead of creating it again"
    );
}

#[test]
fn a_renamed_table_is_read_under_its_new_name() {
    let mut h = harness(Start::Existing);
    wait(&mut h, |h| {
        h.query_by_label_contains("Add column").is_some()
    });
    set_text(&mut h, "Table", "renamed");
    apply(&mut h);
    assert!(
        h.query_by_label_contains("cannot describe").is_none(),
        "the renamed table is read back"
    );
    assert_eq!(
        h.state().document.as_ref().unwrap().title(),
        "Design: renamed"
    );

    h.get_by_label_contains("Add column").click();
    h.run_steps(2);
    apply(&mut h);
    let s = session(&h);
    assert_eq!(
        columns(&s, "renamed"),
        2,
        "the second Apply altered the renamed table"
    );
}

#[test]
fn column_fields_are_named_after_their_header_and_column() {
    let mut h = harness(Start::NewTable);
    h.run_steps(3);
    for name in [
        "Column, column id",
        "Type, column id",
        "Allow NULL, column id",
        "Primary key, column id",
        "Auto-increment, column id",
        "Default, column id",
        "Computed, column id",
        "Comment, column id",
    ] {
        assert!(
            h.query_all_by_label(name).next().is_some(),
            "{name} is named"
        );
    }
}

/// A script that stops partway on an engine where what ran stays (here: the table was renamed,
/// then adding the column failed): the designer reads the table again and keeps the design,
/// diffed against what the server has now, so the next Apply does not rename it again.
#[test]
fn a_partly_applied_script_is_not_run_again() {
    let mut h = harness(Start::Existing);
    wait(&mut h, |h| {
        h.query_by_label_contains("Add column").is_some()
    });
    set_text(&mut h, "Table", "renamed");
    h.get_by_label_contains("Add column").click();
    h.run_steps(2);
    h.get_by_label_contains("Apply").click();
    h.run_steps(2);
    assert!(h.state().overlay.is_some(), "Apply opens the dialog");
    // Someone adds the same column meanwhile: the rename runs, the ADD COLUMN fails.
    let s = session(&h);
    s.with_connection(|c| c.execute("alter table t add column column2 text", &[]))
        .unwrap();
    h.get_by_label("Run").click();
    wait(&mut h, |h| {
        h.query_by_label_contains(", 1 failed").is_some()
    });
    h.state_mut().overlay = None;
    wait(&mut h, |h| {
        h.query_by_label_contains("Loading").is_none()
            && h.query_by_label_contains("stopped partway").is_some()
    });
    assert_eq!(
        h.state().document.as_ref().unwrap().title(),
        "Design: renamed"
    );
    assert_eq!(columns(&s, "renamed"), 2);
    // Everything the design asks for is on the server now: nothing is left to run.
    let script = h.state().document.as_ref().unwrap().script().to_string();
    assert!(script.trim().is_empty(), "{script}");
}

/// Edits made while the Apply dialog is open are not lost when its script runs: the table is
/// read back and the edits stay, diffed against it. Apply stays disabled meanwhile, so the same
/// script is never queued twice.
#[test]
fn edits_made_during_an_apply_are_kept() {
    let mut h = harness(Start::NewTable);
    h.run_steps(3);
    set_text(&mut h, "Table", "kept");
    h.get_by_label_contains("Apply").click();
    h.run_steps(2);
    assert!(h.state().overlay.is_some(), "Apply opens the dialog");
    h.get_by_label_contains("Add column").click();
    h.run_steps(2);
    assert!(
        h.get_by_label_contains("Apply (")
            .accesskit_node()
            .is_disabled(),
        "a second Apply waits for the dialog"
    );
    h.get_by_label("Run").click();
    wait(&mut h, |h| {
        h.query_by_label_contains("Close").is_some() && h.query_by_label("Run").is_none()
    });
    h.state_mut().overlay = None;
    wait(&mut h, |h| {
        h.query_by_label_contains("Loading").is_none()
            && h.query_by_label_contains("Add column").is_some()
    });
    let s = session(&h);
    assert_eq!(
        columns(&s, "kept"),
        1,
        "the dialog ran the script it was given"
    );
    let document = h.state().document.as_ref().unwrap();
    assert!(
        document.has_unsaved_work(),
        "the added column is still in the design"
    );
    let script = document.script().to_string();
    assert!(
        script.to_uppercase().contains("ADD COLUMN") && !script.contains("CREATE TABLE"),
        "{script}"
    );
    apply(&mut h);
    assert_eq!(columns(&s, "kept"), 2);
}

/// Each part of an index and each pair of a foreign key has its own accessible name.
#[test]
fn index_parts_and_key_pairs_are_named_apart() {
    let mut h = harness(Start::NewTable);
    h.run_steps(3);
    h.get_by_label("Keys & indexes").click();
    h.run_steps(2);
    h.get_by_label_contains("Add index").click();
    h.run_steps(3);
    assert!(h.query_by_label_contains("Column, part 1 of ix_").is_some());
    assert!(h.query_by_label_contains("Order, part 1 of ix_").is_some());
    h.get_by_label("Foreign keys").click();
    h.run_steps(2);
    h.get_by_label_contains("Add foreign key").click();
    h.run_steps(3);
    assert!(h.query_by_label_contains("Column, part 1 of fk_").is_some());
    assert!(
        h.query_all_by_label_contains("referenced column, part 1 of fk_")
            .next()
            .is_some()
    );
}
