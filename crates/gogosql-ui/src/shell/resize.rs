//! Resizing a frameless window: the system border is gone, so the outer few pixels of each
//! edge and corner start a platform resize, with the matching cursor.

use egui::viewport::ResizeDirection;
use egui::{CursorIcon, Id, Rect, Sense, Ui, Vec2, ViewportCommand};

const EDGE: f32 = 5.0;
const CORNER: f32 = 12.0;

/// Places the resize handles along the edges of `rect` (the whole window).
pub fn handles(ui: &mut Ui, rect: Rect) {
    let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
    if maximized {
        return;
    }
    let zones: [(ResizeDirection, Rect, CursorIcon); 8] = [
        (
            ResizeDirection::North,
            Rect::from_min_max(
                rect.left_top() + Vec2::new(CORNER, 0.0),
                rect.right_top() + Vec2::new(-CORNER, EDGE),
            ),
            CursorIcon::ResizeNorth,
        ),
        (
            ResizeDirection::South,
            Rect::from_min_max(
                rect.left_bottom() + Vec2::new(CORNER, -EDGE),
                rect.right_bottom() - Vec2::new(CORNER, 0.0),
            ),
            CursorIcon::ResizeSouth,
        ),
        (
            ResizeDirection::West,
            Rect::from_min_max(
                rect.left_top() + Vec2::new(0.0, CORNER),
                rect.left_bottom() + Vec2::new(EDGE, -CORNER),
            ),
            CursorIcon::ResizeWest,
        ),
        (
            ResizeDirection::East,
            Rect::from_min_max(
                rect.right_top() + Vec2::new(-EDGE, CORNER),
                rect.right_bottom() - Vec2::new(0.0, CORNER),
            ),
            CursorIcon::ResizeEast,
        ),
        (
            ResizeDirection::NorthWest,
            Rect::from_min_size(rect.left_top(), Vec2::splat(CORNER.min(EDGE * 2.0))),
            CursorIcon::ResizeNorthWest,
        ),
        (
            ResizeDirection::NorthEast,
            Rect::from_min_size(
                rect.right_top() - Vec2::new(CORNER.min(EDGE * 2.0), 0.0),
                Vec2::splat(CORNER.min(EDGE * 2.0)),
            ),
            CursorIcon::ResizeNorthEast,
        ),
        (
            ResizeDirection::SouthWest,
            Rect::from_min_size(
                rect.left_bottom() - Vec2::new(0.0, CORNER.min(EDGE * 2.0)),
                Vec2::splat(CORNER.min(EDGE * 2.0)),
            ),
            CursorIcon::ResizeSouthWest,
        ),
        (
            ResizeDirection::SouthEast,
            Rect::from_min_size(
                rect.right_bottom() - Vec2::splat(CORNER.min(EDGE * 2.0)),
                Vec2::splat(CORNER.min(EDGE * 2.0)),
            ),
            CursorIcon::ResizeSouthEast,
        ),
    ];
    for (direction, zone, cursor) in zones {
        let response = ui.interact(
            zone,
            Id::unique(("window_resize", direction as u8)),
            Sense::drag(),
        );
        if response.hovered() || response.dragged() {
            ui.ctx().set_cursor_icon(cursor);
        }
        if response.drag_started() {
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::BeginResize(direction));
        }
    }
}
