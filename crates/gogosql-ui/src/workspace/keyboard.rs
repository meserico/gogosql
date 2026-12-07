//! Keyboard reachability: Shift+F10 and the Menu key open the context menu of the focused widget
//! (explorer node, grid cell, connection row…), and each dock panel has a focus anchor that
//! Ctrl+F7 moves the keyboard focus to, so Tab continues inside that panel.
//!
//! The context menu is opened generically: before the frame starts, the key press is turned into
//! a secondary click at the focused widget (or at the rectangle the widget published with
//! [`publish_context_anchor`], e.g. a grid's current cell). Every `response.context_menu(…)` in
//! the application therefore works from the keyboard without changes.

use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect};

const ANCHOR_KEY: &str = "gogosql_context_anchor";
const PANEL_FOCUS_KEY: &str = "gogosql_panel_focus";

/// Whether `key` with `modifiers` is a context-menu gesture.
fn is_context_key(key: Key, modifiers: Modifiers) -> bool {
    (key == Key::F10 && modifiers.shift_only()) || (key == Key::Menu && modifiers.is_none())
}

/// A widget with keyboard focus whose context menu belongs to a part of it (a grid's current
/// cell) publishes that part each frame; Shift+F10 then opens the menu there.
pub fn publish_context_anchor(ctx: &egui::Context, widget: egui::Id, rect: Rect) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(ANCHOR_KEY), (widget, rect)));
}

/// eframe's raw input hook: turns Shift+F10 / Menu into a secondary click on the focused widget.
/// Widgets of zero size (the dock panels' focus anchors) handle the key themselves.
pub fn raw_input_hook(ctx: &egui::Context, raw: &mut egui::RawInput) {
    let pressed = raw.events.iter().position(|e| {
        matches!(e, Event::Key { key, pressed: true, modifiers, .. } if is_context_key(*key, *modifiers))
    });
    let Some(index) = pressed else { return };
    let Some(focused) = ctx.memory(|m| m.focused()) else {
        return;
    };
    let published = ctx
        .data(|d| d.get_temp::<(egui::Id, Rect)>(egui::Id::unique(ANCHOR_KEY)))
        .filter(|(id, _)| *id == focused)
        .map(|(_, r)| r);
    let Some(rect) = published.or_else(|| ctx.read_response(focused).map(|r| r.rect)) else {
        return;
    };
    if rect.area() <= 0.0 {
        return;
    }
    // Remove the key (and its release) so nothing else acts on it, then click.
    raw.events.remove(index);
    raw.events
        .retain(|e| !matches!(e, Event::Key { key, pressed: false, modifiers, .. } if is_context_key(*key, *modifiers)));
    let pos: Pos2 = rect.center();
    raw.events.push(Event::PointerMoved(pos));
    for pressed in [true, false] {
        raw.events.push(Event::PointerButton {
            pos,
            button: PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
}

/// The panel Ctrl+F7 just moved to; its focus anchor takes the keyboard focus next frame.
pub fn request_panel_focus(ctx: &egui::Context, tab: egui::Id) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(PANEL_FOCUS_KEY), tab));
}

/// Places a panel's focus anchor (a zero-size focusable widget at the top of the panel, named for
/// screen readers) and gives it the focus when Ctrl+F7 moved to this panel. Returns it, so the
/// caller can open the panel's own menu on Shift+F10.
pub fn panel_anchor(ui: &mut egui::Ui, tab: egui::Id, label: &str) -> egui::Response {
    let rect = Rect::from_min_size(ui.max_rect().min, egui::Vec2::ZERO);
    let response = ui.interact(
        rect,
        tab.with("focus_anchor"),
        egui::Sense::focusable_noninteractive(),
    );
    let label = label.to_string();
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Pane, true, label.clone()));
    let wanted = ui
        .ctx()
        .data(|d| d.get_temp::<egui::Id>(egui::Id::unique(PANEL_FOCUS_KEY)));
    if wanted == Some(tab) {
        ui.ctx()
            .data_mut(|d| d.remove::<egui::Id>(egui::Id::unique(PANEL_FOCUS_KEY)));
        response.request_focus();
    }
    if response.has_focus() {
        // A visible cue that the panel holds the focus.
        let p = crate::theme::Palette::of(ui.ctx());
        ui.painter().rect_stroke(
            ui.max_rect().shrink(1.0),
            2.0,
            egui::Stroke::new(2.0, p.accent),
            egui::StrokeKind::Inside,
        );
    }
    response
}

/// Whether the context-menu key was pressed (and consumes it).
pub fn consume_context_key(ui: &egui::Ui) -> bool {
    ui.input_mut(|i| {
        i.consume_key(Modifiers::SHIFT, Key::F10) || i.consume_key(Modifiers::NONE, Key::Menu)
    })
}

/// Gives a text box without a visible label a name for screen readers (its placeholder is not
/// read reliably). Returns the response for chaining.
pub fn named(response: egui::Response, label: &str) -> egui::Response {
    let label = label.to_string();
    response
        .ctx
        .accesskit_node_builder(response.id, move |node| node.set_label(label));
    response
}
