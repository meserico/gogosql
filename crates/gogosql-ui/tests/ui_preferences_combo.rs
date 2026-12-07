//! Headless UI test of the Settings dialog: its drop-down menus open on click and show over
//! the dialog (which is redrawn on top of its layer every frame).

use egui::Vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_ui::overlays::OverlayStack;
use gogosql_ui::state::AppState;
use gogosql_ui::workspace::pref_sections::Section;

mod common;

struct Screen {
    app: Option<AppState>,
    stack: OverlayStack,
    dir: tempfile::TempDir,
    section: Section,
}

fn harness(section: Section) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        stack: OverlayStack::default(),
        dir: tempfile::tempdir().unwrap(),
        section,
    };
    Harness::builder()
        .with_size([1000.0, 760.0])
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
                if s.stack.is_empty() {
                    ui.ctx().data_mut(|d| {
                        d.insert_persisted(
                            egui::Id::unique("preferences_dialog"),
                            (s.section, Vec2::new(940.0, 640.0)),
                        )
                    });
                    let p = gogosql_ui::overlays::preferences::Preferences::new(app);
                    s.stack.push(Box::new(p), 0.0);
                }
                let area = ui.ctx().content_rect();
                s.stack.show(ui.ctx(), area, app);
                let _ = app.take_commands();
            },
            screen,
        )
}

fn opens(section: Section, combo: &str, option: &str) {
    let mut h = harness(section);
    h.run_steps(4);
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, combo)
        .click();
    h.run_steps(3);
    let found = h.query_all_by_label_contains(option).next().is_some();
    assert!(found, "the `{combo}` menu did not open");
}

#[test]
fn language_menu_opens() {
    opens(Section::General, "Language", "Italiano");
}

#[test]
fn mcp_mode_menu_opens() {
    opens(Section::Mcp, "MCP mode", "Read-only");
}

/// The option is clicked with the pointer, so it only takes when the menu is drawn over the
/// dialog: with the menu underneath, the click lands on the dialog and the mode stays off.
#[test]
fn mcp_mode_option_takes() {
    let mut h = harness(Section::Mcp);
    h.run_steps(4);
    assert!(h.query_by_label_contains("The MCP server is off").is_some());
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "MCP mode")
        .click();
    h.run_steps(3);
    h.query_all_by_label("Read-only")
        .last()
        .expect("the option")
        .click();
    h.run_steps(3);
    assert!(
        h.query_by_label_contains("The MCP server is off").is_none(),
        "the menu option was not reachable"
    );
}
