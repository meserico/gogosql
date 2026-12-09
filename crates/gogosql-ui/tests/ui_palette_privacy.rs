//! Headless UI test (its own binary: the published privacy flag is process-wide): in privacy
//! mode Open Anything shows a bookmark's label and connection masked, as the bookmarks panel does.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_ui::overlays::Overlay;
use gogosql_ui::overlays::palette::Palette;
use gogosql_ui::state::AppState;

mod common;

struct Screen {
    app: Option<AppState>,
    palette: Option<Palette>,
    dir: tempfile::TempDir,
}

#[test]
fn palette_masks_bookmarks_in_privacy_mode() {
    let screen = Screen {
        app: None,
        palette: None,
        dir: tempfile::tempdir().unwrap(),
    };
    let mut h = Harness::builder().with_size([700.0, 800.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let mut app = AppState::new(ui.ctx().clone(), paths, stores);
                app.settings.ext.privacy_mode = true;
                app.stores
                    .bookmarks
                    .add(gogosql_persistence::Bookmark {
                        id: uuid::Uuid::new_v4(),
                        label: "payroll-table".into(),
                        connection_id: Some(uuid::Uuid::new_v4()),
                        connection_name: "secret-host".into(),
                        ..Default::default()
                    })
                    .expect("bookmark saved");
                app
            });
            gogosql_ui::workspace::prefs::apply(ui.ctx(), &app.settings);
            let palette = s
                .palette
                .get_or_insert_with(|| Palette::new(app, Vec::new()));
            let _ = palette.ui(ui, app);
            let _ = app.take_commands();
        },
        screen,
    );
    // The bookmarks are read on a background thread.
    for _ in 0..50 {
        h.run_steps(2);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    for hidden in ["secret-host", "payroll-table"] {
        assert!(
            h.query_all_by_label_contains(hidden).next().is_none(),
            "{hidden} is not shown"
        );
    }
    assert!(
        h.query_all_by_label_contains(gogosql_ui::workspace::PRIVACY_MASK)
            .next()
            .is_some(),
        "the bookmark row shows the mask"
    );
}
