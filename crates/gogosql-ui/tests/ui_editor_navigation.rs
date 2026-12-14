//! Headless UI tests of the whole application and of the explorer for navigation features:
//! "Add bookmark" in the explorer's context menu, saved queries in Open anything, and the SQL
//! editor's own row limit kept with the work session.

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::app::GoGoSqlApp;
use gogosql_ui::commands::AppCommand;
use gogosql_ui::state::AppState;
use gogosql_ui::tools::Tools;
use gogosql_ui::workspace::WorkbenchCommand;
use std::path::Path;

mod common;

// ---- the explorer's "Add bookmark" ----------------------------------------------------------

struct Screen {
    app: Option<AppState>,
    tools: Tools,
    dir: tempfile::TempDir,
    sent: Vec<AppCommand>,
}

fn explorer() -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        tools: Tools::default(),
        dir: tempfile::tempdir().unwrap(),
        sent: Vec::new(),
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
                let d = ConnectionDescriptor {
                    id: uuid::Uuid::new_v4(),
                    display_name: "demo".into(),
                    provider_id: ProviderId::new("sqlite"),
                    parameters: [("DataSource".to_string(), db.to_string_lossy().into_owned())]
                        .into_iter()
                        .collect(),
                    environment: Default::default(),
                    is_read_only: false,
                };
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
            s.tools.explorer.ui(ui, app);
            s.sent.extend(app.take_commands());
        },
        screen,
    )
}

fn wait_for_item(h: &mut Harness<'_, Screen>, label: &str) {
    for _ in 0..300 {
        h.step();
        if h.query_all_by_role_and_label(Role::TreeItem, label)
            .next()
            .is_some()
        {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("`{label}` never showed");
}

#[test]
fn the_explorer_bookmarks_an_object() {
    let mut h = explorer();
    h.run_steps(3);
    wait_for_item(&mut h, "Tables");
    if h.query_all_by_role_and_label(Role::TreeItem, "orders")
        .next()
        .is_none()
    {
        h.get_by_role_and_label(Role::TreeItem, "Tables")
            .click_accesskit();
        h.run_steps(2);
    }
    wait_for_item(&mut h, "orders");
    h.get_by_role_and_label(Role::TreeItem, "orders")
        .click_secondary();
    h.run_steps(3);
    h.get_by_label_contains("Add bookmark").click_accesskit();
    h.run_steps(3);
    let bookmarked = h.state().sent.iter().any(|c| {
        matches!(
            c,
            AppCommand::Workbench(WorkbenchCommand::BookmarkObject { node, .. })
                if node.name == "orders"
        )
    });
    assert!(
        bookmarked,
        "Add bookmark queues BookmarkObject for the table"
    );
}

// ---- the whole application -------------------------------------------------------------------

fn app(dir: &Path) -> Harness<'static, GoGoSqlApp> {
    gogosql_localization::set_culture("en");
    let dir = dir.to_path_buf();
    let mut h = Harness::builder()
        .with_size([1400.0, 800.0])
        .with_step_dt(0.05)
        .build_eframe(move |cc| {
            let paths = gogosql_core::AppPaths::with_user_data_dir(&dir);
            let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
            GoGoSqlApp::new(cc, paths, stores)
        });
    common::enter_last_session(&mut h);
    h
}

fn editors(h: &Harness<'_, GoGoSqlApp>) -> Vec<String> {
    h.get_all_by_role(Role::MultilineTextInput)
        .filter_map(|n| n.value())
        .collect()
}

#[test]
fn open_anything_opens_a_saved_query() {
    let dir = tempfile::tempdir().unwrap();
    let queries = dir.path().join("queries").join("reports");
    std::fs::create_dir_all(&queries).unwrap();
    std::fs::write(
        queries.join("monthly_totals.sql"),
        "select 'monthly' as report",
    )
    .unwrap();
    let mut h = app(dir.path());
    h.run_steps(5);
    h.key_press_modifiers(Modifiers::COMMAND, Key::P);
    h.run_steps(3);
    h.event(egui::Event::Text("monthly".into()));
    let mut found = false;
    for _ in 0..100 {
        h.run_steps(1);
        if h.query_all_by_label_contains("reports/monthly_totals")
            .next()
            .is_some()
        {
            found = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(found, "the saved query is listed in Open anything");
    h.key_press(Key::Enter);
    h.run_steps(8);
    assert!(
        editors(&h)
            .iter()
            .any(|t| t == "select 'monthly' as report"),
        "the saved query opens in an editor: {:?}",
        editors(&h)
    );
}

#[test]
fn the_editor_row_limit_comes_back_with_the_work_session() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut h = app(dir.path());
        h.run_steps(5);
        h.key_press_modifiers(Modifiers::COMMAND, Key::N);
        h.run_steps(5);
        // A tab with text in it, so the work session keeps it.
        let editor = h.get_by_role_and_label(Role::MultilineTextInput, "SQL editor");
        editor.focus();
        h.run_steps(2);
        h.event(egui::Event::Text("select 1".into()));
        h.run_steps(3);
        h.get_by_role_and_label(Role::ComboBox, "Maximum rows for this editor")
            .click();
        h.run_steps(3);
        h.get_by_label("Rows: 1000").click();
        h.run_steps(3);
        // A typed value next to the list.
        assert!(
            h.query_all_by_role_and_label(Role::SpinButton, "Maximum rows for this editor")
                .next()
                .is_some()
        );
        h.check_accessibility();
        h.input_mut()
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
        h.run_steps(3);
    }
    let mut h = app(dir.path());
    h.run_steps(10);
    // The number box shows only for an editor with its own limit.
    let spin = h
        .query_all_by_role_and_label(Role::SpinButton, "Maximum rows for this editor")
        .next()
        .map(|n| format!("{n:?}"));
    assert!(spin.is_some(), "the editor's own row limit is restored");
    assert!(spin.unwrap().contains("1000"), "with its value");
}
