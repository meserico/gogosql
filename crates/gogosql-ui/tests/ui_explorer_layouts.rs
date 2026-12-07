//! Headless UI test of the explorer layouts: with one SQLite connection open, every layout
//! draws its tree, the connection expands into its catalogue, and a folder of it opens onto
//! the table inside. Switching layout keeps what was read and expanded.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ExplorerLayout, ProviderId};
use gogosql_ui::state::AppState;
use gogosql_ui::tools::Tools;

mod common;

struct Screen {
    app: Option<AppState>,
    tools: Tools,
    dir: tempfile::TempDir,
    layout: ExplorerLayout,
}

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

fn harness() -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        tools: Tools::default(),
        dir: tempfile::tempdir().unwrap(),
        layout: ExplorerLayout::Default,
    };
    Harness::builder().with_size([700.0, 700.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let mut app = AppState::new(ui.ctx().clone(), paths, stores);
                let db = s.dir.path().join("demo.db");
                let d = descriptor(&db.to_string_lossy());
                let session = app
                    .connections
                    .connect(&d, &Default::default())
                    .expect("sqlite opens");
                session
                    .with_connection(|c| c.execute("create table orders (id integer)", &[]))
                    .unwrap();
                std::sync::Arc::make_mut(&mut app.saved_connections).push(d);
                app
            });
            app.settings.ext.explorer_layout = s.layout;
            s.tools.explorer.ui(ui, app);
            // Commands (properties, connect) are not dispatched here: there is no shell.
            let _ = app.take_commands();
        },
        screen,
    )
}

fn has(h: &Harness<'_, Screen>, label: &str) -> bool {
    h.query_all_by_role_and_label(Role::TreeItem, label)
        .next()
        .is_some()
}

/// Steps until `label` shows as a tree item (background catalogue reads run on threads).
fn wait_for(h: &mut Harness<'_, Screen>, label: &str) {
    for _ in 0..300 {
        h.step();
        if has(h, label) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let items: Vec<String> = h
        .query_all_by_role(Role::TreeItem)
        .map(|n| format!("{n:?}").chars().take(120).collect::<String>())
        .collect();
    panic!("`{label}` never showed; tree items: {items:?}");
}

fn click(h: &mut Harness<'_, Screen>, label: &str) {
    h.query_all_by_role_and_label(Role::TreeItem, label)
        .next()
        .unwrap_or_else(|| panic!("no `{label}`"))
        .click_accesskit();
    h.run_steps(2);
}

#[test]
fn every_layout_shows_the_tree_and_expands_the_connection() {
    let mut h = harness();
    h.run_steps(3);
    for layout in ExplorerLayout::ALL {
        h.state_mut().layout = layout;
        h.run_steps(2);
        match layout {
            // The connection's own row expands into its objects.
            ExplorerLayout::Unified | ExplorerLayout::Grouped => {
                wait_for(&mut h, "demo");
                if !has(&h, "Tables") {
                    click(&mut h, "demo");
                }
            }
            // A column of connections, then the connection's levels.
            ExplorerLayout::Columns => {
                wait_for(&mut h, "demo");
                click(&mut h, "demo");
            }
            // The tree of the selected connection shows straight away.
            ExplorerLayout::Default | ExplorerLayout::Selector | ExplorerLayout::Tabs => {}
        }
        wait_for(&mut h, "Tables");
        if !has(&h, "orders") {
            click(&mut h, "Tables");
        }
        wait_for(&mut h, "orders");
        // Every widget of the layout has a name for screen readers.
        h.check_accessibility();
    }
}
