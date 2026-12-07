//! Resizing a frameless window: the system border is gone, so the outer few pixels of each
//! edge and corner start a platform resize, with the matching cursor.

use egui::viewport::ResizeDirection;
use egui::{CursorIcon, Id, Rect, Sense, Ui, Vec2, ViewportCommand};

/// How far into the window an edge handle reaches.
const EDGE: f32 = 5.0;
/// The side of a corner handle, and where the edge handles start: one size, so the corners and
/// edges meet with no dead strip between them.
const CORNER: f32 = 10.0;

/// Places the resize handles along the edges of `rect` (the whole window).
pub fn handles(ui: &mut Ui, rect: Rect) {
    let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
    if maximized {
        return;
    }
    let corner = Vec2::splat(CORNER);
    let zones: [(ResizeDirection, Rect, CursorIcon, &str); 8] = [
        (
            ResizeDirection::North,
            Rect::from_min_max(
                rect.left_top() + Vec2::new(CORNER, 0.0),
                rect.right_top() + Vec2::new(-CORNER, EDGE),
            ),
            CursorIcon::ResizeNorth,
            "Window_ResizeNorth",
        ),
        (
            ResizeDirection::South,
            Rect::from_min_max(
                rect.left_bottom() + Vec2::new(CORNER, -EDGE),
                rect.right_bottom() - Vec2::new(CORNER, 0.0),
            ),
            CursorIcon::ResizeSouth,
            "Window_ResizeSouth",
        ),
        (
            ResizeDirection::West,
            Rect::from_min_max(
                rect.left_top() + Vec2::new(0.0, CORNER),
                rect.left_bottom() + Vec2::new(EDGE, -CORNER),
            ),
            CursorIcon::ResizeWest,
            "Window_ResizeWest",
        ),
        (
            ResizeDirection::East,
            Rect::from_min_max(
                rect.right_top() + Vec2::new(-EDGE, CORNER),
                rect.right_bottom() - Vec2::new(0.0, CORNER),
            ),
            CursorIcon::ResizeEast,
            "Window_ResizeEast",
        ),
        (
            ResizeDirection::NorthWest,
            Rect::from_min_size(rect.left_top(), corner),
            CursorIcon::ResizeNorthWest,
            "Window_ResizeNorthWest",
        ),
        (
            ResizeDirection::NorthEast,
            Rect::from_min_size(rect.right_top() - Vec2::new(CORNER, 0.0), corner),
            CursorIcon::ResizeNorthEast,
            "Window_ResizeNorthEast",
        ),
        (
            ResizeDirection::SouthWest,
            Rect::from_min_size(rect.left_bottom() - Vec2::new(0.0, CORNER), corner),
            CursorIcon::ResizeSouthWest,
            "Window_ResizeSouthWest",
        ),
        (
            ResizeDirection::SouthEast,
            Rect::from_min_size(rect.right_bottom() - corner, corner),
            CursorIcon::ResizeSouthEast,
            "Window_ResizeSouthEast",
        ),
    ];
    for (direction, zone, cursor, label) in zones {
        let response = ui.interact(
            zone,
            Id::unique(("window_resize", direction as u8)),
            Sense::drag(),
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Splitter, true, crate::i18n::t(label))
        });
        if response.hovered() || response.dragged() {
            ui.ctx().set_cursor_icon(cursor);
        }
        if response.drag_started() {
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::BeginResize(direction));
        }
    }
}
