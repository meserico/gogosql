//! Headless UI tests of the trigger and sequence editors.
//!
//! The trigger editor opens a SQLite trigger from the catalogue, Save hands the engine's
//! replace statements (DROP and CREATE in one transaction) to the apply dialog, and running
//! them changes the trigger in the database. The sequence editor shows an existing sequence's
//! settings and writes the ALTER SEQUENCE for what changed.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, MetadataNode, MetadataNodeKind, ProviderId};
use gogosql_data::Session;
use gogosql_data::admin::SequenceSpec;
use gogosql_ui::commands::AppCommand;
use gogosql_ui::documents::Document;
use gogosql_ui::documents::trigger_editor::TriggerEditorDocument;
use gogosql_ui::overlays::{Overlay, OverlayResult};
use gogosql_ui::state::AppState;
use std::sync::Arc;

mod common;

fn descriptor(provider: &str, path: &str) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "demo".into(),
        provider_id: ProviderId::new(provider),
        parameters: [("DataSource".to_string(), path.to_string())]
            .into_iter()
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    }
}

fn new_app(ctx: &egui::Context, dir: &std::path::Path) -> AppState {
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir);
    let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
    AppState::new(ctx.clone(), paths, stores)
}

/// The node of the trigger called `name`, found through the catalogue as the explorer finds it.
fn trigger_node(session: &Session, name: &str) -> MetadataNode {
    fn walk(session: &Session, node: &MetadataNode, name: &str) -> Option<MetadataNode> {
        if node.kind == MetadataNodeKind::Trigger && node.name == name {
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
        .expect("the trigger is in the catalogue")
}

struct TriggerScreen {
    app: Option<AppState>,
    dir: tempfile::TempDir,
    session: Option<Arc<Session>>,
    document: Option<TriggerEditorDocument>,
    overlay: Option<Box<dyn Overlay>>,
    sent: Vec<AppCommand>,
}

fn trigger_harness() -> Harness<'static, TriggerScreen> {
    let screen = TriggerScreen {
        app: None,
        dir: tempfile::tempdir().unwrap(),
        session: None,
        document: None,
        overlay: None,
        sent: Vec::new(),
    };
    Harness::builder().with_size([900.0, 700.0]).build_ui_state(
        |ui, s: &mut TriggerScreen| {
            if !common::ready(ui) {
                return;
            }
            if s.app.is_none() {
                let app = new_app(ui.ctx(), s.dir.path());
                let db = s.dir.path().join("demo.db");
                let session = app
                    .connections
                    .connect(&descriptor("sqlite", &db.to_string_lossy()), &Default::default())
                    .expect("sqlite opens");
                session
                    .with_connection(|c| {
                        c.execute("create table t (id integer)", &[])?;
                        c.execute("create table audit (x integer)", &[])?;
                        c.execute(
                            "create trigger trg_t after insert on t begin insert into audit values (new.id); end",
                            &[],
                        )
                    })
                    .unwrap();
                let node = trigger_node(&session, "trg_t");
                s.document = Some(TriggerEditorDocument::new(1, session.clone(), node));
                s.session = Some(session);
                s.app = Some(app);
            }
            let app = s.app.as_mut().unwrap();
            if let Some(overlay) = &mut s.overlay {
                if overlay.ui(ui, app) == OverlayResult::Close {
                    s.overlay = None;
                }
            } else if let Some(doc) = &mut s.document {
                doc.ui(ui, app);
            }
            for command in app.take_commands() {
                match command {
                    AppCommand::ShowOverlay(overlay) => s.overlay = Some(overlay),
                    other => s.sent.push(other),
                }
            }
        },
        screen,
    )
}

fn step_until<S>(h: &mut Harness<'_, S>, what: &str, done: impl Fn(&Harness<'_, S>) -> bool) {
    for _ in 0..400 {
        h.step();
        if done(h) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{what} never happened");
}

#[test]
fn a_trigger_is_edited_and_replaced_in_one_transaction() {
    let mut h = trigger_harness();
    h.run_steps(2);
    step_until(&mut h, "the definition loads", |h| {
        h.state()
            .document
            .as_ref()
            .is_some_and(|d| d.text().to_uppercase().contains("CREATE TRIGGER"))
    });
    // The hint says how this engine saves a trigger.
    assert!(
        h.query_by_label_contains("in one transaction").is_some(),
        "the strategy is told"
    );
    h.check_accessibility();
    let edited =
        "CREATE TRIGGER trg_t AFTER INSERT ON t BEGIN INSERT INTO audit VALUES (new.id * 10); END";
    h.state_mut().document.as_mut().unwrap().set_text(edited);
    h.run_steps(2);
    assert!(h.state().document.as_ref().unwrap().has_unsaved_work());
    h.get_by_role_and_label(Role::Button, "Save")
        .click_accesskit();
    h.run_steps(3);
    assert!(h.state().overlay.is_some(), "Save opens the apply dialog");
    h.get_by_role_and_label(Role::Button, "Run")
        .click_accesskit();
    step_until(&mut h, "the statements run", |h| {
        h.query_by_label_contains("1 succeeded").is_some()
            || h.query_by_label_contains("2 succeeded").is_some()
            || h.query_by_label_contains("failed").is_some()
    });
    assert!(
        h.query_by_label_contains("0 failed").is_some(),
        "the replace ran clean"
    );
    // The trigger in the database is the edited one.
    let session = h.state().session.clone().unwrap();
    let sql = session
        .with_connection(|c| {
            c.query_strings("select sql from sqlite_master where name = 'trg_t'", &[])
        })
        .unwrap();
    assert!(sql[0].contains("new.id * 10"), "{sql:?}");
    // Closing the dialog brings the editor back, saved.
    h.get_by_role_and_label(Role::Button, "Close")
        .click_accesskit();
    step_until(&mut h, "the editor learns it was saved", |h| {
        h.state()
            .document
            .as_ref()
            .is_some_and(|d| !d.has_unsaved_work())
    });
}

#[test]
fn a_failing_trigger_leaves_the_old_one_in_place() {
    let mut h = trigger_harness();
    h.run_steps(2);
    step_until(&mut h, "the definition loads", |h| {
        h.state()
            .document
            .as_ref()
            .is_some_and(|d| !d.text().is_empty())
    });
    h.state_mut()
        .document
        .as_mut()
        .unwrap()
        .set_text("CREATE TRIGGER trg_t AFTER INSERT ON no_such_table BEGIN SELECT 1; END");
    h.run_steps(2);
    h.get_by_role_and_label(Role::Button, "Save")
        .click_accesskit();
    h.run_steps(3);
    h.get_by_role_and_label(Role::Button, "Run")
        .click_accesskit();
    step_until(&mut h, "the statements run", |h| {
        h.query_by_label_contains("rolled back").is_some()
    });
    let session = h.state().session.clone().unwrap();
    let sql = session
        .with_connection(|c| {
            c.query_strings("select sql from sqlite_master where name = 'trg_t'", &[])
        })
        .unwrap();
    assert_eq!(sql.len(), 1, "the old trigger is still there");
    assert!(sql[0].contains("audit"), "{sql:?}");
}

struct SequenceScreen {
    app: Option<AppState>,
    dir: tempfile::TempDir,
    editor: Option<gogosql_ui::admin::sequence::SequenceEditor>,
}

#[test]
fn a_sequence_editor_writes_the_alter_for_what_changed() {
    let screen = SequenceScreen {
        app: None,
        dir: tempfile::tempdir().unwrap(),
        editor: None,
    };
    let mut h = Harness::builder().with_size([700.0, 700.0]).build_ui_state(
        |ui, s: &mut SequenceScreen| {
            if !common::ready(ui) {
                return;
            }
            if s.app.is_none() {
                let app = new_app(ui.ctx(), s.dir.path());
                // A PostgreSQL session, never connected: the editor gets the settings as read.
                let provider = app
                    .registry
                    .find(&ProviderId::new("postgresql"))
                    .expect("the PostgreSQL provider");
                let session = Arc::new(Session::new(provider, descriptor("postgresql", "")));
                let mut node = MetadataNode::new("seq", "order_no", MetadataNodeKind::Sequence);
                node.schema_name = Some("app".into());
                node.qualified_name = Some("app.order_no".into());
                let spec = SequenceSpec {
                    name: "order_no".into(),
                    start: 1,
                    increment: 1,
                    min_value: Some(1),
                    max_value: None,
                    cache: Some(1),
                    cycle: false,
                };
                s.editor = Some(gogosql_ui::admin::sequence::SequenceEditor::edit_loaded(
                    session,
                    node,
                    spec,
                    Some(41),
                ));
                s.app = Some(app);
            }
            let app = s.app.as_mut().unwrap();
            if let Some(editor) = &mut s.editor {
                let _ = editor.ui(ui, app);
            }
        },
        screen,
    );
    h.run_steps(3);
    assert!(h.query_by_label("41").is_some(), "the last value is shown");
    assert!(h.query_by_label("Nothing changed yet.").is_some());
    h.check_accessibility();
    h.get_by_role_and_label(Role::TextInput, "Restart with")
        .focus();
    h.run_steps(1);
    h.get_by_role_and_label(Role::TextInput, "Restart with")
        .type_text("100");
    h.run_steps(2);
    h.get_by_role_and_label(Role::TextInput, "Maximum (empty: none)")
        .focus();
    h.run_steps(1);
    h.get_by_role_and_label(Role::TextInput, "Maximum (empty: none)")
        .type_text("5000");
    h.run_steps(2);
    let statement = h
        .query_all_by_role(Role::MultilineTextInput)
        .filter_map(|n| n.value())
        .find(|v| v.starts_with("ALTER SEQUENCE"))
        .expect("the statement is shown");
    assert_eq!(
        statement,
        "ALTER SEQUENCE app.order_no RESTART WITH 100 MAXVALUE 5000"
    );
}
