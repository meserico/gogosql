//! The window chrome: title bar, status bar, toasts and the edge resize handles a frameless
//! window needs.

pub mod minimized;
pub mod resize;
pub mod sessions_page;
pub mod statusbar;
pub mod titlebar;
pub mod toasts;
pub mod window_frame;

fn suppress_id() -> egui::Id {
    egui::Id::unique("gogosql_suppress_overlays")
}

/// Asks that this frame draw no dialog and no toast: a document taking a screenshot of itself
/// (the ER diagram's PNG) wants only its own pixels. Documents draw before the overlays, so the
/// request reaches them in the same frame.
pub fn suppress_overlays_this_frame(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(suppress_id(), true));
}

/// Whether overlays are to stay out of this frame; the request is used up by asking.
pub fn take_overlay_suppression(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(suppress_id()))
        .unwrap_or(false)
}
