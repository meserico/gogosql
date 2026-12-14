//! Headless UI test of "Add CHECK constraint…" on a SQLite table: SQLite takes a CHECK
//! constraint only by rebuilding the table, so the entry opens the table designer, and the
//! designer opens on its Constraints tab rather than on Structure.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, MetadataNode, MetadataNodeKind, ProviderId};
use gogosql_data::Session;
use gogosql_ui::commands::AppCommand;
use gogosql_ui::documents::Document;
use gogosql_ui::documents::table_designer::{DesignerTab, TableDesignerDocument};
use gogosql_ui::state::AppState;
use std::sync::Arc;

mod common;

/// A phrase of the Constraints tab's hint, shown only on that tab.
const CONSTRAINTS_HINT: &str = "CHECK and UNIQUE constraints of the table";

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

struct Screen {
    dir: tempfile::TempDir,
    app: Option<AppState>,
    session: Option<Arc<Session>>,
    node: Option<MetadataNode>,
    /// Once set, the designer is drawn instead of the menu.
    document: Option<TableDesignerDocument>,
    sent: Vec<AppCommand>,
}

fn harness() -> Harness<'static, Screen> {
    let screen = Screen {
        dir: tempfile::tempdir().unwrap(),
        app: None,
        session: None,
        node: None,
        document: None,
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
                    let session = app
                        .connections
                        .connect(&descriptor(&db.to_string_lossy()), &Default::default())
                        .expect("sqlite opens");
                    session
                        .with_connection(|c| {
                            c.execute("create table t (id integer, qty integer)", &[])
                        })
                        .unwrap();
                    s.node = Some(table_node(&session, "t"));
                    s.session = Some(session);
                    s.app = Some(app);
                }
                let app = s.app.as_mut().unwrap();
                if let Some(doc) = &mut s.document {
                    doc.ui(ui, app);
                } else {
                    let session = s.session.as_ref().unwrap();
                    gogosql_ui::admin::explorer_menu::object_menu(
                        ui,
                        session,
                        s.node.as_ref().unwrap(),
                        &mut s.sent,
                    );
                }
                s.sent.extend(app.take_commands());
            },
            screen,
        )
}

#[test]
fn add_check_opens_the_designer_on_constraints() {
    let mut h = harness();
    h.run_steps(3);
    h.get_by_label_contains("Constraints").click();
    h.run_steps(2);
    h.get_by_label_contains("Add CHECK constraint").click();
    h.run_steps(2);
    let (session, node, tab) = h
        .state()
        .sent
        .iter()
        .find_map(|c| match c {
            AppCommand::OpenTableDesigner { session, node, tab } => {
                Some((session.clone(), node.clone(), *tab))
            }
            _ => None,
        })
        .expect("the designer is asked for");
    assert_eq!(tab, DesignerTab::Constraints);

    h.state_mut().document = Some(TableDesignerDocument::open(1, session, node, tab));
    for _ in 0..400 {
        h.step();
        if h.query_by_label_contains(CONSTRAINTS_HINT).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        h.query_by_label_contains(CONSTRAINTS_HINT).is_some(),
        "the Constraints tab is shown"
    );
}
