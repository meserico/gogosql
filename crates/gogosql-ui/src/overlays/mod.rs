//! In-window overlay dialogs: a dimmed backdrop that fades in, and a rounded card fading in while
//! it rises the last few pixels and grows the last few percent into place (see
//! [`crate::motion`], `Gentle`). On close the backdrop fades out. Dialogs stack; only the top one
//! is interactive, and Escape cancels it.

/// Height of a dialog's button row. A right-to-left layout given the dialog's whole remaining
/// height would centre its buttons in it, far below the content.
pub const FOOTER_HEIGHT: f32 = 34.0;

/// The smallest a resizable panes dialog can be dragged to.
pub const PANES_MIN: egui::Vec2 = egui::vec2(640.0, 420.0);

pub mod about;
pub mod add_databases;
pub mod confirmation;
pub mod connection_editor;
pub mod connections_io;
pub mod export_wizard;
pub mod import_wizard;
pub mod local_history;
pub mod lock;
pub mod name_prompt;
pub mod palette;
pub mod panes;
pub mod password_prompt;
pub mod preferences;
pub mod search;
pub mod server_properties;
pub mod sql_preview;
pub mod transfer_history;
pub mod welcome;
pub mod wizard;
pub mod work_sessions;

use crate::state::AppState;
use crate::theme::Palette;
use egui::epaint::Shadow;
use egui::{CornerRadius, Id, Margin, Order, Rect, Sense, Stroke, Ui, Vec2};

/// An error as a dialog shows it inline: the translated message with its `GGS-` code.
pub fn error_message(
    state: &AppState,
    error: &gogosql_abstractions::GgsError,
    fallback_key: &str,
) -> String {
    crate::results::cards::coded_error_text(&state.reporter.translate(
        error,
        fallback_key,
        gogosql_abstractions::CorrelationId::new(),
    ))
}

/// What a dialog wants after a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayResult {
    Keep,
    Close,
}

/// One overlay dialog.
pub trait Overlay {
    /// Width of the dialog's content.
    fn width(&self) -> f32 {
        520.0
    }

    /// A dialog with panes of its own (sidebar, content, fixed footer) returns its body size
    /// here: the host gives it exactly that box (clamped to the window) instead of the shared
    /// scroll area, adds a resize grip and writes the dragged size back. The dialog scrolls its
    /// own parts, so nothing is clipped at the top and no scroll bar crosses the footer.
    fn panes_size(&mut self) -> Option<&mut Vec2> {
        None
    }

    /// Draws the dialog's content.
    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult;

    /// The backdrop hides what is behind the dialog instead of dimming it (the lock screen):
    /// painted opaque from the first frame, in the backdrop's own layer, which is ordered
    /// under the dialog's card.
    fn opaque_backdrop(&self) -> bool {
        false
    }

    /// Escape was pressed; returns whether the dialog closes. A dialog busy with work it
    /// started cancels that work here first.
    fn cancel(&mut self, _state: &mut AppState) -> bool {
        true
    }
}

/// The stack of open dialogs.
#[derive(Default)]
pub struct OverlayStack {
    stack: Vec<(u64, Box<dyn Overlay>, f64)>,
    next: u64,
    /// When the last dialog closed: its backdrop fades out from then (a dialog's content is not
    /// drawn again once closed, so nothing in it can act twice).
    closed_at: Option<f64>,
    /// The input time of the last frame drawn, for closes that arrive between frames.
    last_now: f64,
    /// A dialog that must stay on top of every other (the lock screen): dialogs pushed while
    /// it is open go underneath it and show once it closes.
    barrier: Option<u64>,
}

impl OverlayStack {
    /// Opens a dialog on top (under the barrier, when one is open); returns its id.
    pub fn push(&mut self, overlay: Box<dyn Overlay>, now: f64) -> u64 {
        self.next += 1;
        let at = self
            .barrier
            .and_then(|b| self.stack.iter().position(|(id, ..)| *id == b))
            .unwrap_or(self.stack.len());
        self.stack.insert(at, (self.next, overlay, now));
        self.next
    }

    /// Opens a dialog that stays on top of every dialog pushed after it until it closes.
    pub fn push_barrier(&mut self, overlay: Box<dyn Overlay>, now: f64) -> u64 {
        let id = self.push(overlay, now);
        self.barrier = Some(id);
        id
    }

    /// Whether the dialog with this id is still open.
    pub fn contains(&self, id: u64) -> bool {
        self.stack.iter().any(|(i, ..)| *i == id)
    }

    pub fn pop(&mut self) {
        if let Some((id, ..)) = self.stack.pop() {
            if self.barrier == Some(id) {
                self.barrier = None;
            }
            self.closed_at = Some(self.last_now);
        }
    }

    pub fn is_open(&self) -> bool {
        !self.stack.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    pub fn len(&self) -> usize {
        self.stack.len()
    }

    /// Draws every dialog over `area`; only the top one takes input.
    pub fn show(&mut self, ctx: &egui::Context, area: Rect, state: &mut AppState) {
        let now = ctx.input(|i| i.time);
        self.last_now = now;
        let p = Palette::of(ctx);
        if let Some(closed_at) = self.closed_at {
            let gone = crate::motion::since(ctx, now, closed_at, crate::motion::Speed::Gentle);
            if gone >= 1.0 {
                self.closed_at = None;
            } else {
                egui::Area::new(Id::unique("overlay_closing_backdrop"))
                    .order(Order::Middle)
                    .fixed_pos(area.min)
                    .interactable(false)
                    .show(ctx, |ui| {
                        ui.painter().rect_filled(
                            area,
                            CornerRadius::ZERO,
                            p.overlay.gamma_multiply(1.0 - gone),
                        );
                    });
            }
        }
        if self.stack.is_empty() {
            return;
        }
        let top_index = self.stack.len() - 1;

        // Keyboard-modal: the top dialog is egui's modal layer, so Tab never walks into the
        // workspace behind it, and a widget behind it that still holds the focus (the SQL editor
        // the user was typing in) gives it up rather than receiving the keys typed in the dialog.
        let (top_id, _, _) = &self.stack[top_index];
        let top_layer = egui::LayerId::new(
            Order::Middle,
            Id::unique(("overlay", *top_id)).with("dialog"),
        );
        // A modal the top dialog opens over itself (an `egui::Modal`, drawn above the dialogs)
        // keeps the focus it holds, so its fields can be typed in.
        let own_modal = ctx
            .memory(|m| m.top_modal_layer())
            .filter(|layer| layer.order > Order::Middle);
        ctx.memory_mut(|m| m.set_modal_layer(top_layer));
        if let Some(focused) = ctx.memory(|m| m.focused())
            && let Some(response) = ctx.read_response(focused)
            && response.layer_id != top_layer
            && Some(response.layer_id) != own_modal
        {
            ctx.memory_mut(|m| m.surrender_focus(focused));
        }

        // An open combo or menu popup takes Escape first (egui closes it); only a further
        // Escape reaches the dialog.
        let popup_open = egui::Popup::is_any_open(ctx);
        let escape = !popup_open
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let mut close_top = false;
        if escape && let Some((_, top, _)) = self.stack.last_mut() {
            close_top = top.cancel(state);
        }

        for (index, (id, overlay, opened_at)) in self.stack.iter_mut().enumerate() {
            let ease = crate::motion::since(ctx, now, *opened_at, crate::motion::Speed::Gentle);
            let layer = Id::unique(("overlay", *id));
            // An opaque backdrop never fades in: nothing behind it may show, not even for a frame.
            let fill = if overlay.opaque_backdrop() {
                p.workbench
            } else {
                p.overlay.gamma_multiply(ease)
            };
            // The backdrop swallows every click, so nothing behind the dialog can be reached.
            egui::Area::new(layer.with("backdrop"))
                .order(Order::Middle)
                .fixed_pos(area.min)
                .show(ctx, |ui| {
                    let (rect, _) = ui.allocate_exact_size(area.size(), Sense::click_and_drag());
                    ui.painter().rect_filled(rect, CornerRadius::ZERO, fill);
                });

            // Never wider than the window: a dialog laid out for a wide window adapts to a
            // narrow one (its margins and the scroll bar lane are taken off).
            let width = overlay.width().min((area.width() - 96.0).max(280.0));
            let max_height = (area.height() - 80.0).min(720.0);
            let offset = 12.0 * (1.0 - ease);
            // Panes dialogs get a fixed box no larger than the window allows.
            let limit = (area.size() - Vec2::splat(48.0)).max(Vec2::new(320.0, 240.0));
            let panes = overlay
                .panes_size()
                .map(|s| s.clamp(PANES_MIN.min(limit), limit));
            let frame = |p: &Palette, margin: Margin| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(crate::theme::OVERLAY_RADIUS))
                    .shadow(Shadow {
                        offset: [0, 24],
                        blur: 64,
                        spread: 0,
                        color: p.dialog_shadow,
                    })
                    .inner_margin(margin)
            };
            let result = egui::Area::new(layer.with("dialog"))
                .order(Order::Middle)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, offset))
                .interactable(index == top_index)
                .show(ctx, |ui| {
                    ui.multiply_opacity(ease);
                    if ease < 1.0 {
                        // Grows from 97 % around its centre while it fades in.
                        let scale = 0.97 + 0.03 * ease;
                        let rect = ctx.content_rect();
                        ctx.set_transform_layer(
                            ui.layer_id(),
                            egui::emath::TSTransform::from_translation(
                                rect.center().to_vec2() * (1.0 - scale),
                            ) * egui::emath::TSTransform::from_scaling(scale),
                        );
                    } else {
                        ctx.set_transform_layer(ui.layer_id(), egui::emath::TSTransform::IDENTITY);
                    }
                    if let Some(size) = panes {
                        let shown = frame(p, Margin::ZERO).show(ui, |ui| {
                            let (body, _) = ui.allocate_exact_size(size, Sense::hover());
                            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body));
                            child.set_clip_rect(body);
                            overlay.ui(&mut child, state)
                        });
                        // The grip in the bottom-right corner; the dialog is centred, so it
                        // grows by twice the drag.
                        let rect = shown.response.rect;
                        let grip = Rect::from_min_size(
                            rect.right_bottom() - Vec2::splat(18.0),
                            Vec2::splat(14.0),
                        );
                        let drag = ui.interact(grip, layer.with("grip"), Sense::drag());
                        let drag = drag.on_hover_cursor(egui::CursorIcon::ResizeNwSe);
                        let stroke = Stroke::new(
                            1.2,
                            if drag.hovered() {
                                p.foreground
                            } else {
                                p.muted
                            },
                        );
                        for k in [4.0, 8.0, 12.0] {
                            ui.painter().line_segment(
                                [
                                    egui::pos2(grip.right() - k, grip.bottom()),
                                    egui::pos2(grip.right(), grip.bottom() - k),
                                ],
                                stroke,
                            );
                        }
                        if drag.dragged()
                            && let Some(stored) = overlay.panes_size()
                        {
                            *stored =
                                (size + drag.drag_delta() * 2.0).clamp(PANES_MIN.min(limit), limit);
                        }
                        return shown.inner;
                    }
                    frame(
                        p,
                        Margin {
                            left: 26,
                            right: 12,
                            top: 24,
                            bottom: 24,
                        },
                    )
                    .show(ui, |ui| {
                        ui.set_width(width);
                        egui::ScrollArea::vertical()
                            .max_height(max_height)
                            // Without this an Area (whose available height is unbounded)
                            // lets the scroll area settle on a small default and clip the
                            // dialog's buttons; content shorter than this still shrinks.
                            .min_scrolled_height(max_height)
                            .auto_shrink([true, true])
                            .show(ui, |ui| {
                                // The right margin is the scroll bar's lane.
                                egui::Frame::new()
                                    .inner_margin(Margin {
                                        left: 0,
                                        right: 14,
                                        top: 0,
                                        bottom: 0,
                                    })
                                    .show(ui, |ui| {
                                        ui.set_width(width - 14.0);
                                        overlay.ui(ui, state)
                                    })
                                    .inner
                            })
                            .inner
                    })
                    .inner
                })
                .inner;
            if index == top_index && result == OverlayResult::Close {
                close_top = true;
            }
            // A dialog shown over another keeps the one below on its own layer underneath. Dialogs live
            // on the window layer, so their drop-down menus and tooltips (one layer up) stay on top.
            ctx.move_to_top(egui::LayerId::new(Order::Middle, layer.with("backdrop")));
            ctx.move_to_top(egui::LayerId::new(Order::Middle, layer.with("dialog")));
        }
        if close_top {
            self.pop();
        }
    }
}

#[cfg(test)]
mod barrier_tests {
    use super::*;

    struct Dummy;
    impl Overlay for Dummy {
        fn ui(&mut self, _ui: &mut Ui, _state: &mut AppState) -> OverlayResult {
            OverlayResult::Keep
        }
    }

    #[test]
    fn dialogs_pushed_under_a_barrier_wait_beneath_it() {
        let mut stack = OverlayStack::default();
        let before = stack.push(Box::new(Dummy), 0.0);
        let lock = stack.push_barrier(Box::new(Dummy), 0.0);
        let quit = stack.push(Box::new(Dummy), 0.0);
        let order: Vec<u64> = stack.stack.iter().map(|(id, ..)| *id).collect();
        assert_eq!(
            order,
            vec![before, quit, lock],
            "the barrier must stay on top"
        );
        assert!(stack.contains(lock) && stack.contains(quit));
        // Closing the barrier itself lifts it: later dialogs go on top again.
        stack.pop();
        let next = stack.push(Box::new(Dummy), 0.0);
        assert_eq!(stack.stack.last().map(|(id, ..)| *id), Some(next));
    }
}
