//! The Welcome dialog: shown once per profile after the first session opens, reopened from the
//! Help menu, lists every explorer layout, applies the chosen one, and Escape keeps the old one.

use egui::Key;
use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::ExplorerLayout;
use gogosql_ui::app::GoGoSqlApp;
use std::path::Path;

mod common;

const TITLE: &str = "Welcome to GoGoSql";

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
    common::open_last_session(&mut h);
    h.run_steps(6);
    h
}

fn shown(h: &Harness<'_, GoGoSqlApp>) -> bool {
    h.query_by_label(TITLE).is_some()
}

fn layout(h: &mut Harness<'_, GoGoSqlApp>) -> ExplorerLayout {
    h.state_mut().test_state().settings.ext.explorer_layout
}

#[test]
fn opens_on_first_run_only_and_lists_every_layout() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut h = app(dir.path());
        assert!(shown(&h), "the Welcome dialog opens on the first run");
        for l in ExplorerLayout::ALL {
            let name = gogosql_ui::i18n::t(l.key());
            assert!(
                h.query_all_by_role_and_label(Role::Button, name)
                    .next()
                    .is_some(),
                "{name} is listed"
            );
        }
        assert!(
            h.query_by_label("Preview of the Default layout").is_some(),
            "the preview is named"
        );
        // The settings are written by a background writer.
        h.run_steps(10);
    }
    let h = app(dir.path());
    assert!(!shown(&h), "a second run does not show it again");
}

#[test]
fn the_help_menu_reopens_it_and_enter_applies_the_choice() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut h = app(dir.path());
        h.key_press(Key::Escape);
        h.run_steps(10);
    }
    let mut h = app(dir.path());
    assert!(!shown(&h));
    h.get_by_label("Help").click();
    h.run_steps(3);
    h.get_by_label("Welcome…").click();
    h.run_steps(6);
    assert!(shown(&h), "Help > Welcome… reopens it");
    h.key_press(Key::ArrowDown);
    h.run_steps(2);
    h.key_press(Key::Enter);
    h.run_steps(6);
    assert_eq!(layout(&mut h), ExplorerLayout::Unified);
    h.run_steps(10);
    assert!(!shown(&h));
}

#[test]
fn escape_keeps_the_current_layout() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    assert!(shown(&h));
    h.key_press(Key::ArrowDown);
    h.key_press(Key::ArrowDown);
    h.run_steps(2);
    h.key_press(Key::Escape);
    h.run_steps(10);
    assert!(!shown(&h), "Escape closes it");
    assert_eq!(layout(&mut h), ExplorerLayout::Default);
}

#[test]
fn the_preview_paints_every_layout_at_any_size() {
    for dark in [false, true] {
        let mut h = Harness::new_ui(move |ui| {
            if !common::ready(ui) {
                return;
            }
            ui.ctx().set_theme(if dark {
                egui::Theme::Dark
            } else {
                egui::Theme::Light
            });
            let p = gogosql_ui::theme::Palette::of(ui.ctx());
            for size in [
                egui::vec2(1.0, 1.0),
                egui::vec2(24.0, 14.0),
                egui::vec2(80.0, 50.0),
                egui::vec2(600.0, 380.0),
            ] {
                for l in ExplorerLayout::ALL {
                    let rect = egui::Rect::from_min_size(egui::pos2(5.0, 5.0), size);
                    gogosql_ui::overlays::welcome::paint_preview(ui.painter(), rect, l, p);
                }
            }
        });
        h.run_steps(3);
    }
}

/// The welcome tab shows six saved connections as cards, named with engine and environment, and
/// a link to the rest.
#[test]
fn saved_connections_are_cards_on_the_welcome_tab() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    h.key_press(Key::Escape);
    let connection = |i: usize| gogosql_abstractions::ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: format!("Shop {i}"),
        provider_id: gogosql_abstractions::ProviderId::new("sqlite"),
        parameters: Default::default(),
        environment: gogosql_abstractions::ConnectionEnvironment::Production,
        is_read_only: false,
    };
    let saved = (1..=8).map(connection).collect();
    h.state_mut().test_state().set_saved_connections(saved);
    h.run_steps(6);
    let card = |i: usize| format!("Shop {i}. SQLite, Production");
    for i in 1..=6 {
        h.get_by_role_and_label(Role::Button, &card(i));
    }
    assert!(h.query_by_label(&card(7)).is_none(), "six at most");
    h.get_by_label("All connections (8)");
}
