//! The frame of the frameless main window. On Linux the compositor draws neither a border nor
//! a shadow for a window without decorations, so the window keeps a see-through band around its
//! content and the app paints a soft shadow there; no border line, the shadow alone marks the edge.
//! Maximised or full screen, the band goes away and the content fills the window.

use crate::theme::{self, Palette};
use egui::epaint::Shadow;
use egui::{CornerRadius, Rect, Ui};

/// Whether this platform gets the painted frame (the window is created transparent for it).
pub const SUPPORTED: bool = cfg!(target_os = "linux");

/// The corner radius of the window this frame: rounded when framed, square otherwise. The title
/// bar and the status bar, which own the corners, round theirs with it.
pub fn radius(ui: &Ui) -> u8 {
    if framed(ui) { theme::WINDOW_RADIUS } else { 0 }
}

/// Whether the band is shown this frame: not when maximised or full screen.
fn framed(ui: &Ui) -> bool {
    SUPPORTED
        && ui.input(|i| {
            let v = i.viewport();
            !v.maximized.unwrap_or(false) && !v.fullscreen.unwrap_or(false)
        })
}

/// The rectangle the app lays itself out in, with the shadow painted around it when framed.
pub fn content_rect(ui: &Ui, window: Rect, p: &Palette) -> Rect {
    if !framed(ui) {
        return window;
    }
    let content = window.shrink(theme::WINDOW_SHADOW_MARGIN);
    let shadow = Shadow {
        offset: [0, 6],
        blur: theme::WINDOW_SHADOW_BLUR,
        spread: 0,
        color: p.window_shadow,
    };
    ui.painter()
        .add(shadow.as_shape(content, CornerRadius::ZERO));
    content
}

/// Where the resize handles go: straddling the content's edge when framed (so the grip sits
/// on the border, not out in the shadow), the window's own edge otherwise.
pub fn resize_rect(window: Rect, content: Rect) -> Rect {
    if content == window {
        window
    } else {
        content.expand(4.0)
    }
}
