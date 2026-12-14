//! The lock screen's opaque cover is painted under its card, never over it: the shapes of a
//! rendered frame, in their final paint order, are walked to find what ends up on the pixels of
//! the PIN field and of the workspace behind the dialog.

use egui::epaint::{RectShape, Shape};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_ui::i18n::t;
use gogosql_ui::overlays::OverlayStack;
use gogosql_ui::state::AppState;

mod common;

struct Screen {
    app: Option<AppState>,
    stack: OverlayStack,
    dir: tempfile::TempDir,
}

/// The last opaque rectangle painted over `point`: what that pixel shows.
fn top_rect_at(shapes: &[egui::epaint::ClippedShape], point: egui::Pos2) -> Option<RectShape> {
    let mut top = None;
    for clipped in shapes {
        if !clipped.clip_rect.contains(point) {
            continue;
        }
        if let Shape::Rect(r) = &clipped.shape
            && r.rect.contains(point)
            && r.fill.a() == 255
        {
            top = Some(r.clone());
        }
    }
    top
}

#[test]
fn the_lock_cover_hides_the_workspace_but_not_the_lock_card() {
    let screen = Screen {
        app: None,
        stack: OverlayStack::default(),
        dir: tempfile::tempdir().unwrap(),
    };
    let mut h = Harness::builder().with_size([900.0, 700.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            // The workspace behind the lock: a label that must not show.
            ui.label("workspace secret");
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let app = AppState::new(ui.ctx().clone(), paths, stores);
                s.stack.push_barrier(
                    Box::new(gogosql_ui::overlays::lock::LockScreen::default()),
                    0.0,
                );
                app
            });
            let area = ui.ctx().content_rect();
            s.stack.show(ui.ctx(), area, app);
        },
        screen,
    );
    h.run_steps(8);
    let p = gogosql_ui::theme::Palette::of(&h.ctx);
    let area = h.ctx.content_rect();
    let pin = h.get_by_label(t("Lock_Pin")).rect().center();
    let shapes = &h.output().shapes;

    // The PIN field's pixels show the card (or the field on it), not the cover.
    let on_pin = top_rect_at(shapes, pin).expect("something is painted under the PIN field");
    assert!(
        on_pin.rect.width() < area.width(),
        "the full-window cover is painted over the lock card"
    );

    // A corner of the window shows the opaque cover, painted over the workspace.
    let corner = area.min + egui::vec2(4.0, 4.0);
    let on_corner = top_rect_at(shapes, corner).expect("the cover is painted");
    assert_eq!(
        on_corner.fill, p.surface_sunken,
        "the corner shows the cover"
    );
    assert!(on_corner.rect.width() >= area.width() - 1.0);

    // Nothing of the workspace's text is painted after the cover.
    let cover_at = shapes
        .iter()
        .position(|c| matches!(&c.shape, Shape::Rect(r) if r.fill == p.surface_sunken && r.rect.width() >= area.width() - 1.0))
        .expect("the cover is painted");
    let workspace_text_after = shapes[cover_at..].iter().any(|c| match &c.shape {
        Shape::Text(text) => text.galley.text().contains("workspace secret"),
        _ => false,
    });
    assert!(!workspace_text_after, "the workspace shows over the cover");
}
