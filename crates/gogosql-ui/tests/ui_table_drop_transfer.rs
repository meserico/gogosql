//! Headless UI test of dragging a table from the explorer onto another connection of the
//! Connections panel: the drop opens "Transfer data to…" with that connection as the target,
//! and dropping on the table's own connection does nothing.

use egui::{Event, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::commands::AppCommand;
use gogosql_ui::overlays::Overlay;
use gogosql_ui::state::AppState;
use gogosql_ui::tools::Tools;

mod common;

struct Screen {
    app: Option<AppState>,
    tools: Tools,
    dir: tempfile::TempDir,
    overlay: Option<Box<dyn Overlay>>,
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
        tools: Tools::default(),
        dir: tempfile::tempdir().unwrap(),
        overlay: None,
    };
    Harness::builder().with_size([900.0, 600.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            if s.app.is_none() {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let mut app = AppState::new(ui.ctx().clone(), paths, stores);
                let source = descriptor("source_db", &s.dir.path().join("a.db"));
                let target = descriptor("target_db", &s.dir.path().join("b.db"));
                let session = app
                    .connections
                    .connect(&source, &Default::default())
                    .expect("sqlite opens");
                session
                    .with_connection(|c| c.execute("create table orders (id integer)", &[]))
                    .unwrap();
                app.connections
                    .connect(&target, &Default::default())
                    .expect("sqlite opens");
                app.explorer_session = Some(session.id());
                std::sync::Arc::make_mut(&mut app.saved_connections).push(source);
                std::sync::Arc::make_mut(&mut app.saved_connections).push(target);
                s.app = Some(app);
            }
            let app = s.app.as_mut().unwrap();
            if let Some(overlay) = &mut s.overlay {
                let _ = overlay.ui(ui, app);
            } else {
                ui.columns(2, |cols| {
                    s.tools.explorer.ui(&mut cols[0], app);
                    s.tools.connections.ui(&mut cols[1], app);
                });
            }
            for command in app.take_commands() {
                if let AppCommand::ShowOverlay(overlay) = command {
                    s.overlay = Some(overlay);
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

/// Presses on `from`, moves in steps to `to` and releases there.
fn drag(h: &mut Harness<'_, Screen>, from: Pos2, to: Pos2) {
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton {
        pos: from,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    });
    h.step();
    for i in 1..=10 {
        let t = i as f32 / 10.0;
        h.event(Event::PointerMoved(from.lerp(to, t)));
        h.step();
    }
    h.event(Event::PointerButton {
        pos: to,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    h.run_steps(3);
}

/// The centre of the Connections panel's row for `name` (the right-hand column).
fn row_center(h: &Harness<'_, Screen>, name: &str) -> Pos2 {
    h.query_all_by_label_contains(name)
        .map(|n| n.rect().center())
        .filter(|c| c.x > 450.0)
        .min_by(|a, b| a.y.total_cmp(&b.y))
        .unwrap_or_else(|| panic!("no row for {name}"))
}

fn open_orders(h: &mut Harness<'_, Screen>) -> Pos2 {
    h.run_steps(3);
    wait_for(h, "Tables");
    if h.query_by_label("orders").is_none() {
        h.get_by_label("Tables").click_accesskit();
        h.run_steps(2);
    }
    wait_for(h, "orders");
    h.get_by_label("orders").rect().center()
}

#[test]
fn tables_dropped_on_another_connection_start_a_transfer_to_it() {
    let mut h = harness();
    let orders = open_orders(&mut h);
    let target = row_center(&h, "target_db");
    drag(&mut h, orders, target);
    assert!(h.state().overlay.is_some(), "the transfer dialog opens");
    h.run_steps(3);
    assert!(h.query_by_label_contains("Transfer data to").is_some());
    let tree = format!("{:?}", h.root());
    assert!(
        tree.contains("target_db"),
        "the dropped-on connection is the target: {tree}"
    );
    h.check_accessibility();
}

#[test]
fn a_table_dropped_on_its_own_connection_does_nothing() {
    let mut h = harness();
    let orders = open_orders(&mut h);
    let own = row_center(&h, "source_db");
    drag(&mut h, orders, own);
    assert!(h.state().overlay.is_none());
}
