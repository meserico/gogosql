//! Headless UI test of Preferences ▸ Keyboard: a binding that takes another action's key says
//! which action already has it.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_ui::overlays::panes::Filter;
use gogosql_ui::state::AppState;
use gogosql_ui::workspace::pref_sections::{PrefView, Section, section_ui};

mod common;

struct Screen {
    app: Option<AppState>,
    edited: gogosql_abstractions::UserSettings,
    view: PrefView,
    dir: tempfile::TempDir,
}

#[test]
fn a_clashing_binding_is_shown() {
    let mut edited = gogosql_abstractions::UserSettings::default();
    edited
        .ext
        .shortcuts
        .insert("format".to_string(), "Ctrl+N".to_string());
    let screen = Screen {
        app: None,
        edited,
        view: PrefView::default(),
        dir: tempfile::tempdir().unwrap(),
    };
    let mut h = Harness::builder()
        .with_size([1000.0, 4000.0])
        .build_ui_state(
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
                let mut filter = Filter {
                    query: String::new(),
                    jump: false,
                };
                egui::ScrollArea::vertical().show(ui, |ui| {
                    section_ui(
                        ui,
                        Section::Keyboard,
                        app,
                        &mut s.edited,
                        &mut s.view,
                        &mut filter,
                    );
                });
            },
            screen,
        );
    h.run_steps(4);
    h.get_by_label("Same key as New Query");
    h.get_by_label("Same key as Format SQL");
}
