//! Headless UI test of the object explorer at a narrow width with no connection open: every
//! toolbar button stays inside the panel, and the empty state's "New connection…" button is
//! centred under the toolbar.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_ui::state::AppState;
use gogosql_ui::tools::Tools;

mod common;

const WIDTH: f32 = 330.0;

struct Screen {
    app: Option<AppState>,
    tools: Tools,
    dir: tempfile::TempDir,
}

fn harness() -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        tools: Tools::default(),
        dir: tempfile::tempdir().unwrap(),
    };
    Harness::builder().with_size([WIDTH, 500.0]).build_ui_state(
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
            s.tools.explorer.ui(ui, app);
            let _ = app.take_commands();
        },
        screen,
    )
}

#[test]
fn a_narrow_explorer_keeps_its_buttons_inside_and_centres_the_empty_state() {
    let mut h = harness();
    h.run_steps(8);
    let right = WIDTH + 0.5;
    for label in [
        "Refresh Metadata",
        "New Connection…",
        "View options",
        "Query on several servers…",
        "Connection",
    ] {
        for node in h.get_all_by_label(label) {
            let rect = node.rect();
            assert!(
                rect.right() <= right,
                "`{label}` runs past the panel: {rect:?}"
            );
        }
    }
    let accent = h
        .get_all_by_label("New Connection…")
        .map(|n| n.rect())
        .max_by(|a, b| a.width().total_cmp(&b.width()))
        .expect("the empty state's button");
    let centre = accent.center().x;
    assert!(
        (centre - WIDTH / 2.0).abs() < 4.0,
        "the empty state's button is not centred: {centre} in {WIDTH}"
    );
}

#[test]
fn tab_reaches_the_connection_picker_before_the_toolbar_buttons() {
    let mut h = harness();
    h.run_steps(8);
    h.key_press(egui::Key::Tab);
    h.run_steps(2);
    assert!(
        h.get_by_label("Connection").is_focused(),
        "the picker is first in Tab order"
    );
    h.key_press(egui::Key::Tab);
    h.run_steps(2);
    // Refresh is disabled with no connection: the next stop is New Connection.
    assert!(
        h.get_all_by_label("New Connection…")
            .any(|n| n.is_focused()),
        "the toolbar's New Connection comes next"
    );
}
