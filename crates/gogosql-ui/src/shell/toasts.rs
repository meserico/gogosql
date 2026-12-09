//! Toasts: notifications float over the
//! workspace, because the docked panel says nothing while it is closed or behind another tab,
//! which is exactly when something happens. At most four are visible; errors stay 12 s,
//! warnings 10 s, everything else 6 s, unless the notification says otherwise. Toasts slide in
//! from the right and fade, and leave the same way ([`crate::motion`], `Gentle`); between those
//! the window is only woken when the next toast expires.

use crate::commands::AppCommand;
use crate::docking::ToolKind;
use crate::i18n::tf_strings;
use crate::icons;
use crate::motion::Speed;
use crate::state::AppState;
use crate::theme::{self, Palette};
use egui::{
    Align2, CornerRadius, FontId, Id, Order, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};
use gogosql_abstractions::{Notification, NotificationEntry, NotificationSeverity};

pub const MAX_VISIBLE: usize = 4;
const WIDTH: f32 = 360.0;
/// How far a toast slides while entering or leaving.
const SLIDE: f32 = 32.0;
/// How many toasts are drawn at once (the staying ones and those still leaving). Each slot owns
/// one egui area, reused by whichever toast sits in it: egui never forgets an area, so one per
/// toast would grow its layer list (sorted every frame) for the life of the process.
pub const AREA_POOL: usize = MAX_VISIBLE * 2;

/// The area of a drawing slot (0 is the newest toast, at the top).
fn slot_area(slot: usize) -> Id {
    Id::unique(("toast_slot", slot))
}

/// How long a toast stays when the notification does not say.
pub fn lifetime_of(severity: NotificationSeverity) -> f64 {
    match severity {
        NotificationSeverity::Error => 12.0,
        NotificationSeverity::Warning => 10.0,
        _ => 6.0,
    }
}

/// One floating notification.
#[derive(Debug, Clone)]
pub struct Toast {
    pub entry: NotificationEntry,
    pub shown_at: f64,
    pub leaving_since: Option<f64>,
    /// The title and message in the language they were localized in (its version), so a
    /// toast is not re-localized every frame it is shown.
    texts: std::cell::RefCell<(u64, String, String)>,
}

impl Toast {
    /// Its title and message, localized again only when the language changed.
    fn texts(&self) -> std::cell::Ref<'_, (u64, String, String)> {
        let version = gogosql_localization::version();
        if self.texts.borrow().0 != version {
            let n = &self.entry.notification;
            *self.texts.borrow_mut() = (version, title_of(n), message_of(n));
        }
        self.texts.borrow()
    }

    fn lifetime(&self) -> f64 {
        self.entry
            .notification
            .auto_dismiss_after
            .map(|d| d.as_secs_f64())
            .unwrap_or_else(|| lifetime_of(self.entry.notification.severity))
    }
}

/// The toasts on screen; pure state so it can be tested without a window.
#[derive(Debug, Default)]
pub struct ToastQueue {
    pub toasts: Vec<Toast>,
    seen_version: u64,
}

impl ToastQueue {
    /// Shows an entry; older ones give way so no more than four stay visible. One already
    /// leaving is not counted, or a burst would send away more than it should.
    pub fn push(&mut self, entry: NotificationEntry, now: f64) {
        self.toasts.push(Toast {
            entry,
            shown_at: now,
            leaving_since: None,
            texts: std::cell::RefCell::new((u64::MAX, String::new(), String::new())),
        });
        while self
            .toasts
            .iter()
            .filter(|t| t.leaving_since.is_none())
            .count()
            > MAX_VISIBLE
        {
            if let Some(oldest) = self.toasts.iter_mut().find(|t| t.leaving_since.is_none()) {
                oldest.leaving_since = Some(now);
            }
        }
    }

    /// Starts the leave animation of expired toasts and drops those that finished leaving
    /// (`leave_seconds` is the leave animation's length, zero with "Reduce motion").
    pub fn tick(&mut self, now: f64, leave_seconds: f64) {
        for toast in &mut self.toasts {
            if toast.leaving_since.is_none() && now - toast.shown_at >= toast.lifetime() {
                toast.leaving_since = Some(now);
            }
        }
        self.toasts.retain(|t| {
            t.leaving_since
                .is_none_or(|since| now - since < leave_seconds)
        });
    }

    pub fn dismiss(&mut self, id: uuid::Uuid, now: f64) {
        if let Some(t) = self
            .toasts
            .iter_mut()
            .find(|t| t.entry.id == id && t.leaving_since.is_none())
        {
            t.leaving_since = Some(now);
        }
    }

    pub fn dismiss_all(&mut self, now: f64) {
        for t in &mut self.toasts {
            if t.leaving_since.is_none() {
                t.leaving_since = Some(now);
            }
        }
    }

    /// Seconds until the next staying toast expires, if any stays.
    pub fn next_expiry(&self, now: f64) -> Option<f64> {
        self.toasts
            .iter()
            .filter(|t| t.leaving_since.is_none())
            .map(|t| (t.shown_at + t.lifetime() - now).max(0.0))
            .min_by(f64::total_cmp)
    }

    pub fn visible_count(&self) -> usize {
        self.toasts
            .iter()
            .filter(|t| t.leaving_since.is_none())
            .count()
    }
}

/// The title of a notification in the current language.
pub fn title_of(n: &Notification) -> String {
    tf_strings(&n.title_key, &n.title_arguments)
}

/// The message of a notification in the current language (empty when it has none).
pub fn message_of(n: &Notification) -> String {
    match &n.message_key {
        Some(key) if !key.is_empty() => tf_strings(key, &n.message_arguments),
        _ => String::new(),
    }
}

/// Polls the notification service and draws the toasts in the top-right corner of `area`.
pub fn show(ctx: &egui::Context, area: Rect, queue: &mut ToastQueue, state: &mut AppState) {
    let now = ctx.input(|i| i.time);
    let version = state.notifications.version();
    if version != queue.seen_version {
        queue.seen_version = version;
        for entry in state.notifications.drain_new() {
            queue.push(entry, now);
        }
        // The history was cleared: what floats over the workspace refers to nothing any more.
        if state.notifications.is_empty() {
            queue.dismiss_all(now);
        }
    }
    let leave_seconds = crate::motion::duration(ctx, Speed::Gentle) as f64;
    queue.tick(now, leave_seconds);
    if queue.toasts.is_empty() {
        return;
    }
    // Wake the window when the next toast expires; the enter and leave curves ask for their own
    // frames while they run, so a toast sitting still costs nothing.
    if let Some(wait) = queue.next_expiry(now) {
        ctx.request_repaint_after_secs(wait as f32);
    }
    if draw(ctx, area, queue, now) {
        state.send(AppCommand::ShowTool(ToolKind::Notifications));
    }
}

/// Draws the toasts and applies their clicks; `true` when one was clicked to open the
/// notification centre.
fn draw(ctx: &egui::Context, area: Rect, queue: &mut ToastQueue, now: f64) -> bool {
    let p = Palette::of(ctx);
    // Inside the window whatever its size: narrower than a toast, the toast narrows; the
    // entering/leaving slide is clipped at the window's edge rather than drawn past it.
    let width = WIDTH.min(area.width() - 24.0).max(160.0);
    let mut y = area.top() + 12.0;
    let x_right = area.right() - 12.0;
    let mut to_dismiss = Vec::new();
    let mut open_center = false;
    // Newest first: the top-right corner is where the eye lands.
    for (slot, toast) in queue.toasts.iter().rev().take(AREA_POOL).enumerate() {
        let n = &toast.entry.notification;
        let enter = crate::motion::since(ctx, now, toast.shown_at, Speed::Gentle);
        let leave = toast
            .leaving_since
            .map_or(0.0, |s| crate::motion::since(ctx, now, s, Speed::Gentle));
        let opacity = enter * (1.0 - leave);
        let slide = SLIDE * (1.0 - enter) + SLIDE * leave;

        let texts = toast.texts();
        let (title, message) = (&texts.1, &texts.2);
        // Widgets are keyed by the notification, the area by the slot it is drawn in.
        let id = Id::unique(("toast", toast.entry.id));
        if y > area.bottom() - 40.0 {
            break;
        }
        // Tooltip order: above the dialogs' backdrop and cards, which are re-raised to the top
        // of the foreground every frame and would otherwise cover the toast.
        let area_response = egui::Area::new(slot_area(slot))
            .order(Order::Tooltip)
            .fixed_pos(Pos2::new(
                (x_right - width + slide).max(area.left() + 12.0),
                y,
            ))
            .constrain_to(area)
            .interactable(toast.leaving_since.is_none())
            .show(ctx, |ui| {
                ui.set_clip_rect(area);
                ui.set_width(width);
                ui.multiply_opacity(opacity);
                let accent = match n.severity {
                    NotificationSeverity::Success => p.success,
                    NotificationSeverity::Warning => p.warning,
                    NotificationSeverity::Error => p.danger,
                    NotificationSeverity::Information => p.accent,
                };
                let frame = egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(14))
                    .shadow(p.float_shadow())
                    .inner_margin(egui::Margin {
                        left: 16,
                        right: 30,
                        top: 10,
                        bottom: 10,
                    });
                let inner = frame.show(ui, |ui| {
                    ui.set_width(width - 46.0);
                    ui.spacing_mut().item_spacing.y = 3.0;
                    let icon = match n.severity {
                        NotificationSeverity::Success => icons::SUCCESS,
                        NotificationSeverity::Warning => icons::WARNING,
                        NotificationSeverity::Error => icons::ERROR,
                        NotificationSeverity::Information => icons::INFO,
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(icon).color(accent).size(15.0));
                        ui.label(
                            RichText::new(title)
                                .family(theme::semibold_family())
                                .color(p.foreground),
                        );
                    });
                    if !message.is_empty() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(message).color(p.foreground.gamma_multiply(0.8)),
                            )
                            .wrap(),
                        );
                    }
                });
                let rect = inner.response.rect;
                // The severity stripe along the left edge, inside the rounded card.
                let stripe = Rect::from_min_size(rect.min, Vec2::new(4.0, rect.height()));
                ui.painter().rect_filled(
                    stripe,
                    CornerRadius {
                        nw: 14,
                        sw: 14,
                        ne: 0,
                        se: 0,
                    },
                    accent,
                );
                ui.painter().rect_stroke(
                    rect,
                    CornerRadius::same(14),
                    Stroke::new(1.0, p.border),
                    StrokeKind::Inside,
                );
                // The close glyph in the top-right corner.
                let close_rect = Rect::from_center_size(
                    Pos2::new(rect.right() - 16.0, rect.top() + 16.0),
                    Vec2::splat(20.0),
                );
                let close = ui.interact(close_rect, id.with("close"), Sense::click());
                close.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::Role::Button,
                        true,
                        crate::i18n::t("Common_Close"),
                    )
                });
                let color = if close.hovered() {
                    p.foreground
                } else {
                    p.muted
                };
                ui.painter().text(
                    close_rect.center(),
                    Align2::CENTER_CENTER,
                    icons::CLOSE,
                    FontId::proportional(13.0),
                    color,
                );
                let card = ui.interact(rect, id.with("card"), Sense::click());
                card.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
                (
                    card.clicked() && !close.clicked(),
                    close
                        .on_hover_text(crate::i18n::t("Common_Close"))
                        .clicked(),
                    rect.height(),
                )
            });
        let (open, close, height) = area_response.inner;
        if close {
            to_dismiss.push(toast.entry.id);
        } else if open {
            to_dismiss.push(toast.entry.id);
            open_center = true;
        }
        y += height + 8.0;
    }
    for id in to_dismiss {
        queue.dismiss(id, now);
    }
    open_center
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(severity: NotificationSeverity) -> NotificationEntry {
        NotificationEntry {
            id: uuid::Uuid::new_v4(),
            notification: Notification::new("T", severity),
            timestamp: chrono::Local::now(),
            is_read: false,
        }
    }

    #[test]
    fn at_most_four_stay_visible() {
        let mut q = ToastQueue::default();
        for _ in 0..6 {
            q.push(entry(NotificationSeverity::Information), 0.0);
        }
        assert_eq!(q.visible_count(), MAX_VISIBLE);
    }

    #[test]
    fn lifetimes_follow_severity() {
        let mut q = ToastQueue::default();
        q.push(entry(NotificationSeverity::Error), 0.0);
        q.push(entry(NotificationSeverity::Warning), 0.0);
        q.push(entry(NotificationSeverity::Success), 0.0);
        q.tick(6.5, 0.2);
        assert_eq!(q.visible_count(), 2);
        q.tick(10.5, 0.2);
        assert_eq!(q.visible_count(), 1);
        q.tick(12.5, 0.2);
        assert_eq!(q.visible_count(), 0);
        q.tick(13.0, 0.2);
        assert!(q.toasts.is_empty());
    }

    #[test]
    fn the_number_of_areas_stays_bounded_after_many_toasts() {
        let ctx = egui::Context::default();
        let mut q = ToastQueue::default();
        let area = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 900.0));
        let mut time = 0.0;
        let mut layers = 0;
        for _ in 0..200 {
            q.push(entry(NotificationSeverity::Information), time);
            q.tick(time, 1.0);
            let input = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                draw(ui.ctx(), area, &mut q, time);
            });
            out.textures_delta.clear();
            layers = ctx.memory(|m| m.layer_ids().len());
            time += 0.05;
        }
        assert!(
            q.toasts.len() > AREA_POOL,
            "more toasts than slots were queued"
        );
        assert!(
            layers <= AREA_POOL + 2,
            "{layers} layers for {} slots",
            AREA_POOL
        );
    }

    #[test]
    fn explicit_lifetime_wins() {
        let mut q = ToastQueue::default();
        let mut e = entry(NotificationSeverity::Error);
        e.notification.auto_dismiss_after = Some(std::time::Duration::from_secs(2));
        q.push(e, 0.0);
        q.tick(2.1, 0.2);
        assert_eq!(q.visible_count(), 0);
    }
}
