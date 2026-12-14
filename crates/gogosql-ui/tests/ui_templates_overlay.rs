//! Headless UI test of Query > Templates and macros: a shortcut that cannot be read keeps Save
//! disabled, so a macro is never saved with a shortcut that would not fire.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_ui::i18n::t;
use gogosql_ui::overlays::Overlay;
use gogosql_ui::state::AppState;
use gogosql_ui::workbench::templates::TemplatesOverlay;

mod common;

struct Screen {
    app: Option<AppState>,
    overlay: Option<TemplatesOverlay>,
    dir: tempfile::TempDir,
}

#[test]
fn an_unreadable_shortcut_keeps_save_disabled() {
    let screen = Screen {
        app: None,
        overlay: None,
        dir: tempfile::tempdir().unwrap(),
    };
    let mut h = Harness::builder().with_size([900.0, 700.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                AppState::new(ui.ctx().clone(), paths, stores)
            });
            let overlay = s.overlay.get_or_insert_with(|| TemplatesOverlay::new(app));
            overlay.ui(ui, app);
        },
        screen,
    );
    h.run_steps(3);
    let save = t("Common_Save");
    assert!(!h.get_by_label(save).accesskit_node().is_disabled());
    h.get_by_role_and_label(Role::TextInput, t("Templates_Shortcut"))
        .focus();
    h.run_steps(1);
    h.get_by_role_and_label(Role::TextInput, t("Templates_Shortcut"))
        .type_text("zz");
    h.run_steps(2);
    assert!(h.query_by_label(t("Templates_BadShortcut")).is_some());
    assert!(h.get_by_label(save).accesskit_node().is_disabled());
}
