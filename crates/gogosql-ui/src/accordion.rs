//! An accordion: a stack of sections, each a full-width header (title, optional badge, a caret
//! that turns) over a body framed with it. Only one section of an accordion is open at a time;
//! opening one closes the one that was open. Which one is open is kept in egui memory under the
//! accordion's id, so it survives redraws and reopening the page.
//!
//! Opening a section reveals its body by easing its height (and closing folds it away), see
//! [`crate::motion`] (`Standard`); the header's fill fades on hover. The body's last full height
//! is kept in egui memory, so the reveal knows where it ends; once settled the body is laid out
//! plainly with no clip and no extra work.
//!
//! Every colour comes from the palette. The header and body are painted with a handful of
//! shapes and no per-frame allocation besides the title galley egui already caches.

use crate::icons;
use crate::motion::{self, Speed};
use crate::theme::{self, Palette};
use egui::{CornerRadius, FontId, Id, Margin, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2};

const HEADER_HEIGHT: f32 = 34.0;
const RADIUS: u8 = 8;
const GAP: f32 = 6.0;

/// One accordion. Build it each frame with the same `id_salt`, then call [`Accordion::section`]
/// for each section in order.
#[derive(Clone, Copy)]
pub struct Accordion {
    id: Id,
}

impl Accordion {
    pub fn new(id_salt: impl std::hash::Hash + std::fmt::Debug) -> Self {
        Self {
            id: Id::unique(("accordion", id_salt)),
        }
    }

    /// The key of the open section, if any.
    fn open(&self, ui: &Ui) -> Option<Id> {
        ui.data_mut(|d| d.get_persisted::<Id>(self.id))
    }

    fn set_open(&self, ui: &Ui, key: Option<Id>) {
        ui.data_mut(|d| match key {
            Some(key) => d.insert_persisted(self.id, key),
            None => d.remove::<Id>(self.id),
        });
    }

    /// Draws one section: its header always, its body while open (and while it folds away).
    /// `badge` is quiet text at the right of the header (a count, a state). Returns the body's
    /// value when the section is open.
    pub fn section<R>(
        &self,
        ui: &mut Ui,
        key: impl std::hash::Hash + std::fmt::Debug,
        title: &str,
        badge: Option<&str>,
        body: impl FnOnce(&mut Ui) -> R,
    ) -> Option<R> {
        let key = self.id.with(key);
        let is_open = self.open(ui) == Some(key);
        let p = Palette::of(ui.ctx());

        let response = header(ui, key, title, badge, is_open, p);
        if response.clicked() {
            self.set_open(ui, (!is_open).then_some(key));
        }
        let is_open = self.open(ui) == Some(key);
        let openness = motion::toggle(ui.ctx(), key.with("openness"), is_open, Speed::Standard);
        if openness <= 0.0 {
            ui.add_space(GAP);
            return None;
        }
        let frame = egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius {
                nw: 0,
                ne: 0,
                sw: RADIUS,
                se: RADIUS,
            })
            .inner_margin(Margin::symmetric(14, 10));
        let result = if openness >= 1.0 {
            frame
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    body(ui)
                })
                .inner
        } else {
            // Mid-reveal: the body is laid out in full but only `openness` of its last height is
            // shown and allocated.
            let height_id = key.with("body_height");
            let full = ui.data(|d| d.get_temp::<f32>(height_id)).unwrap_or(0.0);
            let top = ui.cursor().min;
            let width = ui.available_width();
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(Rect::from_min_size(top, Vec2::new(width, f32::INFINITY))),
            );
            child.set_clip_rect(
                Rect::from_min_size(top, Vec2::new(width, full * openness))
                    .intersect(ui.clip_rect()),
            );
            let shown = frame.show(&mut child, |ui| {
                ui.set_width(ui.available_width());
                body(ui)
            });
            let height = shown.response.rect.height();
            ui.advance_cursor_after_rect(Rect::from_min_size(
                top,
                Vec2::new(width, height * openness),
            ));
            if full != height {
                ui.data_mut(|d| d.insert_temp(height_id, height));
            }
            shown.inner
        };
        ui.add_space(GAP);
        is_open.then_some(result)
    }
}

/// The header row: card fill (hover tint), rounded on all corners when closed and on the top
/// ones when open, caret turning with an animation, title, badge on the right.
fn header(
    ui: &mut Ui,
    key: Id,
    title: &str,
    badge: Option<&str>,
    is_open: bool,
    p: &Palette,
) -> Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, HEADER_HEIGHT), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::DisclosureTriangle, true, is_open, title)
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let openness = motion::toggle(ui.ctx(), key.with("openness"), is_open, Speed::Standard);
    let fill = motion::fill(
        ui.ctx(),
        key,
        response.hovered() || is_open,
        p.surface_raised,
        p.surface_hover,
    );
    let corners = if is_open {
        CornerRadius {
            nw: RADIUS,
            ne: RADIUS,
            sw: 0,
            se: 0,
        }
    } else {
        CornerRadius::same(RADIUS)
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        corners,
        fill,
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
    if response.has_focus() {
        painter.rect_stroke(
            rect.shrink(1.0),
            corners,
            Stroke::new(1.5, p.accent),
            StrokeKind::Inside,
        );
    }

    // The caret: right when closed, down when open, turning in between.
    let caret_center = rect.left_center() + Vec2::new(18.0, 0.0);
    let caret = painter.layout_no_wrap(
        icons::CARET_RIGHT.to_owned(),
        FontId::proportional(12.0),
        p.ink_muted,
    );
    let angle = openness * std::f32::consts::FRAC_PI_2;
    let half = caret.size() * 0.5;
    let rot = egui::emath::Rot2::from_angle(angle);
    let pos = caret_center - rot * half;
    painter.add(egui::epaint::TextShape::new(pos, caret, p.ink_muted).with_angle(angle));

    let text_left = rect.left() + 34.0;
    let badge_width = badge.map_or(0.0, |b| {
        let galley = painter.layout_no_wrap(b.to_owned(), FontId::proportional(12.0), p.ink_muted);
        let w = galley.size().x;
        painter.galley(
            egui::pos2(
                rect.right() - 14.0 - w,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            p.ink_muted,
        );
        w + 14.0
    });
    let title_rect = Rect::from_min_max(
        egui::pos2(text_left, rect.top()),
        egui::pos2(rect.right() - 14.0 - badge_width, rect.bottom()),
    );
    let title_galley = painter.layout_no_wrap(
        title.to_owned(),
        FontId::new(13.0, theme::semibold_family()),
        p.ink,
    );
    let title_pos = egui::pos2(text_left, rect.center().y - title_galley.size().y * 0.5);
    painter
        .with_clip_rect(title_rect)
        .galley(title_pos, title_galley, p.ink);
    response
}
