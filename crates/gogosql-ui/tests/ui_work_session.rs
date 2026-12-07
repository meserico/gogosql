//! Headless UI test of the whole application: a query tab opened with the keyboard and typed
//! into is restored, with its text, by the next start in the same user data folder (the work
//! session saved when the window closes).

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_ui::app::GoGoSqlApp;
use std::path::Path;

mod common;

fn app(dir: &Path) -> Harness<'static, GoGoSqlApp> {
    gogosql_localization::set_culture("en");
    let dir = dir.to_path_buf();
    let mut h = Harness::builder()
        .with_size([1200.0, 800.0])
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
fn an_open_query_tab_comes_back_with_its_text() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut h = app(dir.path());
        h.run_steps(5);
        // No unnamed widget at all, dock splitters included (vendored egui_dock patch).
        h.check_accessibility();
        h.key_press_modifiers(Modifiers::COMMAND, Key::N);
        h.run_steps(5);
        let editor = h.get_by_role_and_label(Role::MultilineTextInput, "SQL editor");
        editor.focus();
        h.run_steps(2);
        h.event(egui::Event::Text("select 42 as answer".into()));
        h.run_steps(5);
        assert!(
            editors(&h).iter().any(|t| t == "select 42 as answer"),
            "{:?}",
            editors(&h)
        );
        // Closing the window saves the work session.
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
    assert!(
        editors(&h).iter().any(|t| t == "select 42 as answer"),
        "the tab is restored with its text: {:?}",
        editors(&h)
    );
}
