//! Headless UI tests of the one safety gate of operations: "Apply directly" (the dialog every
//! drop, designer Apply, fake-data load and job statement goes through) and "Transfer data"
//! refuse what the connection's rules block, with the reason, and ask for the acknowledgement
//! where the rules confirm writes.

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::{
    ConnectionDescriptor, ConnectionEnvironment, MetadataNode, MetadataNodeKind, ProviderId,
};
use gogosql_data::Session;
use gogosql_ui::admin::apply_sql::ApplySql;
use gogosql_ui::admin::transfer::TransferData;
use gogosql_ui::overlays::Overlay;
use gogosql_ui::state::AppState;
use gogosql_ui::workspace::safety::Operation;
use std::sync::Arc;

mod common;

type Make = Box<dyn Fn(Arc<Session>, Arc<Session>) -> Box<dyn Overlay>>;
type Rules = Box<dyn Fn(&mut gogosql_abstractions::SafetyRules)>;

struct Screen {
    app: Option<AppState>,
    overlay: Option<Box<dyn Overlay>>,
    dir: tempfile::TempDir,
    environment: ConnectionEnvironment,
    rules: Rules,
    make: Make,
    target: Option<Arc<Session>>,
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

/// A source connection (Development, free) holding `orders`, and a target `target_db` in
/// `environment` with `rules` applied to that environment.
fn harness(
    environment: ConnectionEnvironment,
    rules: Rules,
    make: Make,
) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        overlay: None,
        dir: tempfile::tempdir().unwrap(),
        environment,
        rules,
        make,
        target: None,
    };
    Harness::builder()
        .with_size([1000.0, 800.0])
        .build_ui_state(
            |ui, s: &mut Screen| {
                if !common::ready(ui) {
                    return;
                }
                if s.app.is_none() {
                    let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                    let stores =
                        gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                    let mut app = AppState::new(ui.ctx().clone(), paths, stores);
                    (s.rules)(app.settings.ext.environments.of_mut(s.environment));
                    let source = app
                        .connections
                        .connect(
                            &descriptor(
                                "source_db",
                                &s.dir.path().join("a.db"),
                                ConnectionEnvironment::Development,
                            ),
                            &Default::default(),
                        )
                        .expect("sqlite opens");
                    source
                        .with_connection(|c| c.execute("create table orders (id integer)", &[]))
                        .unwrap();
                    let target = app
                        .connections
                        .connect(
                            &descriptor("target_db", &s.dir.path().join("b.db"), s.environment),
                            &Default::default(),
                        )
                        .expect("sqlite opens");
                    target
                        .with_connection(|c| c.execute("create table orders (id integer)", &[]))
                        .unwrap();
                    s.overlay = Some((s.make)(source, target.clone()));
                    s.target = Some(target);
                    s.app = Some(app);
                }
                let app = s.app.as_mut().unwrap();
                if let Some(overlay) = s.overlay.as_mut() {
                    overlay.ui(ui, app);
                }
                app.take_commands();
            },
            screen,
        )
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

fn settle(h: &mut Harness<'_, Screen>) {
    for _ in 0..30 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn apply_directly_refuses_a_drop_where_structure_changes_are_blocked() {
    let mut h = harness(
        ConnectionEnvironment::Development,
        Box::new(|r| r.block_structure = true),
        Box::new(|_, target| {
            Box::new(ApplySql::new(target, "Drop", "DROP TABLE orders").destructive())
        }),
    );
    h.run_steps(4);
    assert!(
        h.query_by_label("Changing structure is turned off for target_db.")
            .is_some(),
        "the refusal is not shown"
    );
    h.get_by_label("Run — cannot be undone").click();
    settle(&mut h);
    assert_eq!(target_tables(&h), 1, "the table was dropped anyway");
}

#[test]
fn apply_directly_refuses_a_bulk_load_where_imports_are_blocked() {
    let mut h = harness(
        ConnectionEnvironment::Development,
        Box::new(|r| r.block_import = true),
        Box::new(|_, target| {
            Box::new(
                ApplySql::new(target, "Fake data", "INSERT INTO orders VALUES (1)")
                    .operation(Operation::IMPORT),
            )
        }),
    );
    h.run_steps(4);
    assert!(
        h.query_by_label("Importing is turned off for target_db.")
            .is_some()
    );
}

#[test]
fn apply_directly_asks_where_the_rules_confirm_writes() {
    let mut h = harness(
        ConnectionEnvironment::Production,
        Box::new(|_| {}),
        Box::new(|_, target| {
            Box::new(ApplySql::new(target, "Drop", "DROP TABLE orders").destructive())
        }),
    );
    h.run_steps(4);
    let ack = "I understand this changes target_db (Production)";
    assert!(h.query_by_label(ack).is_some(), "no acknowledgement asked");
    // Without it, the run does nothing.
    h.get_by_label("Run — cannot be undone").click();
    settle(&mut h);
    assert_eq!(target_tables(&h), 1);
    h.get_by_label(ack).click();
    h.run_steps(2);
    h.get_by_label("Run — cannot be undone").click();
    settle(&mut h);
    assert_eq!(target_tables(&h), 0, "the acknowledged drop did not run");
}

#[test]
fn transfer_data_refuses_a_target_that_blocks_imports() {
    let mut h = harness(
        ConnectionEnvironment::Development,
        Box::new(|r| r.block_import = true),
        Box::new(|source, _| {
            let mut node = MetadataNode::new("orders", "orders", MetadataNodeKind::Table);
            node.schema_name = Some("main".into());
            Box::new(TransferData::new(source, vec![node]))
        }),
    );
    h.run_steps(4);
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Target")
        .click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::Button, "target_db")
        .click();
    settle(&mut h);
    assert!(
        h.query_by_label("Importing is turned off for target_db.")
            .is_some(),
        "the refusal is not shown"
    );
}

#[test]
fn multi_server_query_refuses_a_connection_whose_rules_block_it() {
    let mut h = harness(
        ConnectionEnvironment::Development,
        Box::new(|r| r.block_structure = true),
        Box::new(|_, target| {
            Box::new(
                gogosql_ui::admin::multi_query::MultiQuery::new(Some(target))
                    .with_sql("DROP TABLE orders"),
            )
        }),
    );
    h.run_steps(4);
    h.get_by_label("Run on 1 connection").click();
    for _ in 0..100 {
        settle(&mut h);
        if h.query_by_label_contains("turned off for target_db")
            .is_some()
        {
            break;
        }
    }
    assert!(
        h.query_by_label_contains("Changing structure is turned off for target_db.")
            .is_some(),
        "the refusal is not shown as the connection's error"
    );
    assert_eq!(target_tables(&h), 1, "the table was dropped anyway");
}

#[test]
fn multi_server_query_asks_where_the_rules_confirm_writes() {
    let mut h = harness(
        ConnectionEnvironment::Production,
        Box::new(|_| {}),
        Box::new(|_, target| {
            Box::new(
                gogosql_ui::admin::multi_query::MultiQuery::new(Some(target))
                    .with_sql("DROP TABLE orders"),
            )
        }),
    );
    h.run_steps(4);
    h.get_by_label("Run on 1 connection").click();
    settle(&mut h);
    assert_eq!(target_tables(&h), 1, "ran without the confirmation");
    let ack = "Run it on target_db: their safety rules ask for confirmation";
    h.get_by_label(ack).click();
    h.run_steps(2);
    h.get_by_label("Run on 1 connection").click();
    for _ in 0..100 {
        settle(&mut h);
        if target_tables(&h) == 0 {
            break;
        }
    }
    assert_eq!(target_tables(&h), 0, "the confirmed statement did not run");
}

#[test]
fn data_compare_apply_uses_the_compared_target_and_not_the_box() {
    let mut h = harness(
        ConnectionEnvironment::Development,
        Box::new(|_| {}),
        Box::new(|source, target| {
            for db in [&source, &target] {
                db.with_connection(|c| {
                    c.execute("create table items (id integer primary key, v text)", &[])
                })
                .unwrap();
            }
            source
                .with_connection(|c| c.execute("insert into items values (1, 'a')", &[]))
                .unwrap();
            let node = MetadataNode::new("items", "items", MetadataNodeKind::Table);
            Box::new(gogosql_ui::admin::data_compare::DataCompare::new(
                source, node,
            ))
        }),
    );
    h.run_steps(4);
    // Compare against target_db, which has no rows.
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Target")
        .click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::Button, "target_db")
        .click();
    h.run_steps(2);
    h.get_by_label("Compare").click();
    for _ in 0..100 {
        settle(&mut h);
        if h.query_by_label("Apply to target (1)").is_some() {
            break;
        }
    }
    let apply = h.get_by_label("Apply to target (1)");
    assert!(!apply.accesskit_node().is_disabled());
    // Another target picked after the comparison: its script must not go there.
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Target")
        .click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::Button, "source_db")
        .click();
    h.run_steps(3);
    assert!(
        h.query_by_label_contains("The target changed since this comparison")
            .is_some()
    );
    assert!(
        h.get_by_label("Apply to target (1)")
            .accesskit_node()
            .is_disabled()
    );
    assert!(
        h.get_by_label("Open in editor")
            .accesskit_node()
            .is_disabled()
    );
}

#[test]
fn apply_directly_tells_its_caller_how_it_ended() {
    use gogosql_ui::admin::apply_sql::{RunSignal, RunState};
    let failing = RunSignal::default();
    let given = failing.clone();
    let mut h = harness(
        ConnectionEnvironment::Development,
        Box::new(|_| {}),
        Box::new(move |_, target| {
            Box::new(
                ApplySql::new(target, "Compile", "CREATE TABLE orders (id integer)")
                    .report_to(given.clone()),
            )
        }),
    );
    h.run_steps(4);
    assert_eq!(failing.get(), RunState::Pending);
    h.get_by_label("Run").click();
    for _ in 0..100 {
        settle(&mut h);
        if failing.get() != RunState::Pending {
            break;
        }
    }
    assert_eq!(failing.get(), RunState::Failed, "the table already exists");

    // Closed without running: the caller is told nothing ran, and never waits forever.
    let closed = RunSignal::default();
    let dialog = ApplySql::new(
        Arc::new(Session::new(
            gogosql_providers::registry()
                .get_required(&ProviderId::new("sqlite"))
                .unwrap(),
            descriptor(
                "x",
                std::path::Path::new(":memory:"),
                ConnectionEnvironment::Development,
            ),
        )),
        "Compile",
        "SELECT 1",
    )
    .report_to(closed.clone());
    drop(dialog);
    assert_eq!(closed.get(), RunState::NotRun);
}

/// A typed run goes through the same rule as every operation: a statement the classifier cannot
/// place (`EXEC`, `CALL`) counts as a structure change, so it is refused where structure changes
/// are blocked, with the notification, and nothing is queued.
#[test]
fn a_typed_exec_or_call_is_refused_where_structure_changes_are_blocked() {
    let mut h = harness(
        ConnectionEnvironment::Development,
        Box::new(|r| r.block_structure = true),
        Box::new(|_, target| Box::new(ApplySql::new(target, "Noop", "SELECT 1"))),
    );
    h.run_steps(4);
    let target = h.state().target.clone().unwrap();
    for sql in ["EXEC dbo.purge", "CALL purge_rows()"] {
        let statements = target.dialect().split(sql);
        let screen = h.state_mut();
        let app = screen.app.as_mut().unwrap();
        let before = app.notifications.snapshot().len();
        let approved = gogosql_ui::workspace::safety::approve(
            app,
            &target,
            &statements,
            gogosql_ui::commands::ExecuteScope::Default,
            gogosql_ui::commands::AppCommand::SaveActive,
        );
        assert!(
            !approved,
            "{sql} ran on a connection that blocks structure changes"
        );
        let notes = app.notifications.snapshot();
        assert_eq!(notes.len(), before + 1, "{sql}: no refusal shown");
        assert!(
            notes
                .iter()
                .any(|n| n.notification.message_key.as_deref() == Some("Safety_BlockedStructure"))
        );
        assert!(
            app.take_commands().is_empty(),
            "{sql}: a confirmation was queued"
        );
    }
}
