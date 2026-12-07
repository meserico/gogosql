//! Headless UI test: a script file is never open in two editors. Opening a saved query again
//! (a double-click sends the open twice) focuses the editor already bound to the file.

use egui_kittest::Harness;
use gogosql_ui::app::GoGoSqlApp;
use gogosql_ui::commands::{AppCommand, EditorRequest};
use gogosql_ui::workbench::{StudioCommand, cmd};

mod common;

#[test]
fn a_file_opened_twice_focuses_its_editor() {
    gogosql_localization::set_culture("en");
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_path_buf();
    let mut h = Harness::builder()
        .with_size([1200.0, 800.0])
        .with_step_dt(0.05)
        .build_eframe(move |cc| {
            let paths = gogosql_core::AppPaths::with_user_data_dir(&data);
            let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
            GoGoSqlApp::new(cc, paths, stores)
        });
    common::enter_last_session(&mut h);
    h.run_steps(3);
    let path = dir.path().join("report.sql");
    let loaded = || {
        cmd(StudioCommand::SavedQueryLoaded {
            path: path.clone(),
            text: "SELECT 1".into(),
        })
    };
    h.state_mut().test_dispatch(loaded());
    h.run_steps(2);
    let first = h.state_mut().test_documents_for(&path);
    assert_eq!(first.len(), 1, "the saved query opens");
    // Another tab in front, then the same file again, by both open paths.
    h.state_mut()
        .test_dispatch(AppCommand::NewQuery(EditorRequest::default()));
    h.run_steps(2);
    assert_ne!(h.state_mut().test_active_document(), Some(first[0]));
    h.state_mut().test_dispatch(loaded());
    h.state_mut()
        .test_dispatch(AppCommand::NewQuery(EditorRequest {
            sql: Some("SELECT 1".into()),
            path: Some(path.clone()),
            ..Default::default()
        }));
    h.run_steps(2);
    assert_eq!(
        h.state_mut().test_documents_for(&path),
        first,
        "never a second editor"
    );
    assert_eq!(h.state_mut().test_active_document(), Some(first[0]));
}
