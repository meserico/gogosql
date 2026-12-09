//! The toast's severity edge and border share the card's corner radius.

use egui::{Color32, CornerRadius, Rect, Shape, Stroke, pos2};
use gogosql_ui::theme::{TOAST_EDGE_WIDTH, TOAST_RADIUS};
use gogosql_ui::widgets::paint_accent_edge;

#[test]
fn accent_edge_and_border_use_the_card_radius() {
    let card = Rect::from_min_max(pos2(10.0, 10.0), pos2(310.0, 90.0));
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        paint_accent_edge(
            ui.painter(),
            card,
            TOAST_RADIUS,
            TOAST_EDGE_WIDTH,
            Color32::RED,
            Stroke::new(1.0, Color32::GRAY),
        );
    });
    let rects: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|c| match &c.shape {
            Shape::Rect(r) => Some((c.clip_rect, r.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(rects.len(), 2);
    let radius = CornerRadius::same(TOAST_RADIUS);
    for (_, r) in &rects {
        assert_eq!(r.rect, card, "both shapes cover the whole card");
        assert_eq!(r.corner_radius, radius);
    }
    // The edge is the rounded card clipped to its leftmost strip.
    let (clip, _) = &rects[0];
    assert_eq!(clip.left(), card.left());
    assert_eq!(clip.width(), TOAST_EDGE_WIDTH);
    output.textures_delta.clear();
}
