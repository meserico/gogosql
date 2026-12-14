//! Headless UI test of the deployment cart's "Copy to connection": the target connection's
//! safety rules apply as to every other write. A target whose rules block structure changes
//! refuses the copy (nothing is created there), and a Production target asks first.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{
    ConnectionDescriptor, ConnectionEnvironment, MetadataNode, MetadataNodeKind, ProviderId,
};
use gogosql_data::Session;
use gogosql_ui::commands::AppCommand;
use gogosql_ui::state::AppState;
use gogosql_ui::tools::Tools;
use gogosql_ui::workspace::WorkbenchCommand;
use std::sync::Arc;

mod common;

struct Screen {
    app: Option<AppState>,
    tools: Tools,
    dir: tempfile::TempDir,
    environment: ConnectionEnvironment,
    block_structure: bool,
    target: Option<Arc<Session>>,
    confirmations: usize,
}

fn descriptor(
    name: &str,
    path: &std::path::Path,
    env: ConnectionEnvironment,
) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: name.into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: [("DataSource".to_string(), path.to_string_lossy().to_string())]
            .into_iter()
            .collect(),
        environment: env,
        is_read_only: false,
    }
}

fn harness(environment: ConnectionEnvironment, block_structure: bool) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        tools: Tools::default(),
        dir: tempfile::tempdir().unwrap(),
        environment,
        block_structure,
        target: None,
        confirmations: 0,
    };
    Harness::builder().with_size([900.0, 700.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            if s.app.is_none() {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let mut app = AppState::new(ui.ctx().clone(), paths, stores);
                app.settings
                    .ext
                    .environments
                    .of_mut(s.environment)
                    .block_structure = s.block_structure;
                let source = descriptor(
                    "source_db",
                    &s.dir.path().join("a.db"),
                    ConnectionEnvironment::Development,
                );
                let target = descriptor("target_db", &s.dir.path().join("b.db"), s.environment);
                let session = app
                    .connections
                    .connect(&source, &Default::default())
                    .expect("sqlite opens");
                session
                    .with_connection(|c| c.execute("create table orders (id integer)", &[]))
                    .unwrap();
                let target = app
                    .connections
                    .connect(&target, &Default::default())
                    .expect("sqlite opens");
                let mut node = MetadataNode::new("orders", "orders", MetadataNodeKind::Table);
                node.schema_name = Some("main".into());
                gogosql_ui::tools::cart::add(&app, &session, &node);
                s.target = Some(target);
                s.app = Some(app);
            }
            let app = s.app.as_mut().unwrap();
            s.tools.cart.ui(ui, app);
            for command in app.take_commands() {
                match command {
                    AppCommand::Workbench(WorkbenchCommand::CartCopyTo(id)) => {
                        s.tools.cart.copy_to_session(app, id)
                    }
                    AppCommand::ShowConfirmation(_) => s.confirmations += 1,
                    _ => {}
                }
            }
        },
        screen,
    )
}

fn wait_for(h: &mut Harness<'_, Screen>, label: &str) {
    for _ in 0..300 {
        h.step();
        if h.query_by_label(label).is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("`{label}` never showed");
}

fn choose_target_and_copy(h: &mut Harness<'_, Screen>) {
    wait_for(h, "orders");
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Target")
        .click();
    h.run_steps(2);
    h.get_by_label("target_db").click();
    h.run_steps(2);
    h.get_by_label("Copy to connection").click();
    h.run_steps(4);
}

fn target_tables(h: &Harness<'_, Screen>) -> i64 {
    let target = h.state().target.clone().unwrap();
    let (_, rows) = target
        .with_connection(|c| {
            c.query(
                "select count(*) from sqlite_master where type = 'table' and name = 'orders'",
                &[],
            )
        })
        .unwrap();
    rows[0][0].to_invariant_string().unwrap().parse().unwrap()
}

#[test]
fn a_target_that_blocks_structure_changes_refuses_the_copy() {
    let mut h = harness(ConnectionEnvironment::Development, true);
    choose_target_and_copy(&mut h);
    let notes = h.state().app.as_ref().unwrap().notifications.snapshot();
    assert!(
        notes
            .iter()
            .any(|n| n.notification.message_key.as_deref() == Some("Safety_BlockedStructure")),
        "the copy was not refused"
    );
    for _ in 0..20 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(target_tables(&h), 0, "the table was created anyway");
}

#[test]
fn a_production_target_asks_before_copying() {
    let mut h = harness(ConnectionEnvironment::Production, false);
    choose_target_and_copy(&mut h);
    assert_eq!(h.state().confirmations, 1, "no confirmation was asked");
    for _ in 0..20 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        target_tables(&h),
        0,
        "the copy ran without the confirmation"
    );
}
