//! Headless UI test of the code view's accessibility tree on a long buffer: text runs are built
//! for the visible rows (and the selection's row) only, and the buffer's whole text is not put
//! on the node every frame once it is large.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_ui::editor::code_view::widget::{CodeView, ViewParams};

mod common;

struct Screen {
    view: CodeView,
    text: String,
}

fn harness(text: String) -> Harness<'static, Screen> {
    let screen = Screen {
        view: CodeView::new(egui::Id::unique("a11y_view"), &text),
        text,
    };
    Harness::builder().with_size([600.0, 400.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            let color = ui.visuals().text_color();
            let params = ViewParams {
                font: egui::FontId::monospace(13.0),
                word_wrap: false,
                show_line_numbers: true,
                marked_line: None,
                tab_width: 4,
                insert_spaces: true,
                splitter: None,
                scroll_to_caret: false,
                min_size: ui.available_size(),
                style_key: 0,
                outside_edits: 0,
            };
            let mut plain = move |_: &egui::Ui, t: &str| {
                egui::text::LayoutJob::simple(
                    t.to_owned(),
                    egui::FontId::monospace(13.0),
                    color,
                    f32::INFINITY,
                )
            };
            s.view.show(ui, &mut s.text, &mut plain, &params);
        },
        screen,
    )
}

#[test]
fn only_visible_rows_get_text_runs() {
    let text: String = (0..20_000).map(|i| format!("SELECT {i};\n")).collect();
    let mut h = harness(text);
    h.run_steps(3);
    let runs = h.get_all_by_role(Role::TextRun).count();
    assert!(runs > 5, "the visible rows are readable: {runs}");
    assert!(runs < 200, "only the visible rows are built: {runs}");
    let editor = h.get_by_role(Role::MultilineTextInput);
    assert_eq!(
        editor.get_all_by_role(Role::TextRun).count(),
        runs,
        "the runs belong to the editor"
    );
    assert!(
        editor.value().is_none_or(|v| v.len() < 64 * 1024),
        "a large buffer is not copied onto the node every frame"
    );
}
