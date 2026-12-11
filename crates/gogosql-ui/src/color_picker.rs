//! A reusable colour picker: named preset swatches (the curated palette of `theme.rs`, plus any
//! colours the caller adds, such as the work-session colours), the colours used last, a
//! saturation and brightness square with a hue bar, hex and red, green, blue fields, and the old
//! colour beside the new one (clicking the old one puts it back).
//!
//! Every part is reachable with Tab and named for screen readers: a swatch by its colour's name,
//! the square and the hue bar as sliders the arrow keys move. Colours are user data, `[r, g, b]`,
//! turned into paint only through `theme::rgb`.

use crate::i18n::{t, tf};
use crate::theme::{self, Palette};
use crate::widgets;
use egui::{CornerRadius, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};

/// How many recent colours are kept (one row).
pub const RECENT_LIMIT: usize = 10;

/// Puts `color` first among the `recent` colours, once, keeping at most [`RECENT_LIMIT`].
pub fn remember(recent: &mut Vec<[u8; 3]>, color: [u8; 3]) {
    recent.retain(|c| *c != color);
    recent.insert(0, color);
    recent.truncate(RECENT_LIMIT);
}

/// `#RRGGBB`.
pub fn hex_of(c: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

/// A colour typed as `#RRGGBB`, `RRGGBB` or the short `#RGB`; `None` for anything else.
pub fn parse_hex(text: &str) -> Option<[u8; 3]> {
    let digits = text.trim().trim_start_matches('#');
    let long: String = match digits.len() {
        3 => digits.chars().flat_map(|c| [c, c]).collect(),
        6 => digits.to_string(),
        _ => return None,
    };
    let channel = |i: usize| u8::from_str_radix(long.get(i..i + 2)?, 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

/// Hue (0–1), saturation and value (0–1) to RGB.
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [u8; 3] {
    let h = (h.rem_euclid(1.0)) * 6.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let to = |f: f32| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    [to(r), to(g), to(b)]
}

/// RGB to hue, saturation and value, each 0–1.
pub fn rgb_to_hsv(c: [u8; 3]) -> (f32, f32, f32) {
    let [r, g, b] = c.map(|x| f32::from(x) / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    let s = if max == 0.0 { 0.0 } else { d / max };
    (h, s, max)
}

/// The picker's state: the colour being chosen, the one it started from, and the text of its
/// fields while they are typed in.
#[derive(Debug, Clone)]
pub struct ColorPicker {
    original: [u8; 3],
    color: [u8; 3],
    /// Kept apart from `color` so a grey keeps its hue while saturation is zero.
    hsv: (f32, f32, f32),
    hex: String,
    channels: [String; 3],
}

impl ColorPicker {
    pub fn new(initial: [u8; 3]) -> Self {
        let mut picker = Self {
            original: initial,
            color: initial,
            hsv: rgb_to_hsv(initial),
            hex: String::new(),
            channels: Default::default(),
        };
        picker.set(initial);
        picker
    }

    /// The colour chosen now.
    pub fn color(&self) -> [u8; 3] {
        self.color
    }

    /// The colour the picker opened with.
    pub fn original(&self) -> [u8; 3] {
        self.original
    }

    /// Chooses `color`, writing every field again.
    pub fn set(&mut self, color: [u8; 3]) {
        self.color = color;
        let (h, s, v) = rgb_to_hsv(color);
        // A grey has no hue of its own: the bar stays where it was.
        self.hsv = if s == 0.0 {
            (self.hsv.0, s, v)
        } else {
            (h, s, v)
        };
        self.write_texts();
    }

    fn set_hsv(&mut self, h: f32, s: f32, v: f32) {
        self.hsv = (h.rem_euclid(1.0), s.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
        self.color = hsv_to_rgb(self.hsv.0, self.hsv.1, self.hsv.2);
        self.write_texts();
    }

    fn write_texts(&mut self) {
        self.hex = hex_of(self.color);
        self.channels = self.color.map(|c| c.to_string());
    }

    /// Draws the picker. `extra` are named colours offered after the presets (the session
    /// colours), `recent` the colours used last. Returns whether the colour changed.
    pub fn show(&mut self, ui: &mut Ui, extra: &[(String, [u8; 3])], recent: &[[u8; 3]]) -> bool {
        let p = Palette::of(ui.ctx());
        let before = self.color;
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            caption(ui, p, t("ColorPicker_Presets"));
            for row in theme::PICKER_SWATCHES.chunks(7) {
                ui.horizontal(|ui| {
                    for (c, key) in row {
                        if self.swatch(ui, p, *c, t(key)) {
                            self.set(*c);
                        }
                    }
                });
            }
            if !extra.is_empty() {
                caption(ui, p, t("ColorPicker_SessionColors"));
                ui.horizontal_wrapped(|ui| {
                    for (name, c) in extra {
                        if self.swatch(ui, p, *c, name) {
                            self.set(*c);
                        }
                    }
                });
            }
            if !recent.is_empty() {
                caption(ui, p, t("ColorPicker_Recent"));
                ui.horizontal(|ui| {
                    for c in recent {
                        if self.swatch(ui, p, *c, &hex_of(*c)) {
                            self.set(*c);
                        }
                    }
                });
            }
            ui.add_space(4.0);
            self.spectrum(ui, p);
            self.hue_bar(ui, p);
            self.fields(ui);
            self.preview(ui, p);
        });
        self.color != before
    }

    /// One swatch, named `name` and its hex value; true when picked (click, Enter or Space).
    fn swatch(&self, ui: &mut Ui, p: &Palette, c: [u8; 3], name: &str) -> bool {
        let (rect, r) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
        let label = tf("ColorPicker_Swatch", &[&name, &hex_of(c)]);
        let selected = c == self.color;
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, &label));
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(4), theme::rgb(c));
        painter.rect_stroke(
            rect,
            CornerRadius::same(4),
            Stroke::new(1.0, p.border),
            egui::StrokeKind::Inside,
        );
        if selected || r.has_focus() || r.hovered() {
            painter.rect_stroke(
                rect.expand(2.0),
                CornerRadius::same(5),
                Stroke::new(if r.has_focus() { 2.0 } else { 1.5 }, p.accent),
                egui::StrokeKind::Outside,
            );
        }
        r.on_hover_text(label).clicked()
    }

    /// The saturation (across) and brightness (down) square at the current hue.
    fn spectrum(&mut self, ui: &mut Ui, p: &Palette) {
        let (rect, r) = ui.allocate_exact_size(vec2(220.0, 140.0), Sense::click_and_drag());
        let (h, s, v) = self.hsv;
        let name = t("ColorPicker_Spectrum");
        r.widget_info(|| egui::WidgetInfo::slider(true, f64::from((s * 100.0).round()), name));
        widgets::name_field(r.clone(), name);
        if let Some(pos) = r.interact_pointer_pos() {
            let at = (pos - rect.min) / rect.size();
            self.set_hsv(h, at.x, 1.0 - at.y);
            r.request_focus();
        }
        if r.has_focus() {
            let step = 0.02;
            let (ds, dv) = ui.input(|i| {
                let k = |key| if i.key_pressed(key) { step } else { 0.0 };
                (
                    k(egui::Key::ArrowRight) - k(egui::Key::ArrowLeft),
                    k(egui::Key::ArrowUp) - k(egui::Key::ArrowDown),
                )
            });
            if ds != 0.0 || dv != 0.0 {
                self.set_hsv(h, s + ds, v + dv);
            }
        }
        // A grid of quads whose corners carry the exact colour there.
        const N: usize = 12;
        let mut mesh = egui::Mesh::default();
        for row in 0..=N {
            for col in 0..=N {
                let (x, y) = (col as f32 / N as f32, row as f32 / N as f32);
                mesh.colored_vertex(
                    rect.min + rect.size() * vec2(x, y),
                    theme::rgb(hsv_to_rgb(self.hsv.0, x, 1.0 - y)),
                );
            }
        }
        for row in 0..N {
            for col in 0..N {
                let i = (row * (N + 1) + col) as u32;
                let below = i + N as u32 + 1;
                mesh.add_triangle(i, i + 1, below);
                mesh.add_triangle(i + 1, below + 1, below);
            }
        }
        let painter = ui.painter_at(rect.expand(6.0));
        painter.add(mesh);
        let marker = pos2(
            rect.min.x + self.hsv.1 * rect.width(),
            rect.min.y + (1.0 - self.hsv.2) * rect.height(),
        );
        painter.circle_stroke(marker, 5.0, Stroke::new(2.0, p.ink));
        painter.circle_stroke(marker, 6.5, Stroke::new(1.0, p.surface_raised));
        outline(&painter, rect, p, r.has_focus());
    }

    /// The hue bar under the square.
    fn hue_bar(&mut self, ui: &mut Ui, p: &Palette) {
        let (rect, r) = ui.allocate_exact_size(vec2(220.0, 14.0), Sense::click_and_drag());
        let (h, s, v) = self.hsv;
        let name = t("ColorPicker_Hue");
        r.widget_info(|| egui::WidgetInfo::slider(true, f64::from((h * 360.0).round()), name));
        widgets::name_field(r.clone(), name);
        if let Some(pos) = r.interact_pointer_pos() {
            let x = ((pos.x - rect.min.x) / rect.width()).clamp(0.0, 0.999);
            self.set_hsv(x, s, v);
            r.request_focus();
        }
        if r.has_focus() {
            let step = 5.0 / 360.0;
            let d = ui.input(|i| {
                let k = |key| if i.key_pressed(key) { step } else { 0.0 };
                k(egui::Key::ArrowRight) + k(egui::Key::ArrowUp)
                    - k(egui::Key::ArrowLeft)
                    - k(egui::Key::ArrowDown)
            });
            if d != 0.0 {
                self.set_hsv(h + d, s, v);
            }
        }
        const N: usize = 12;
        let mut mesh = egui::Mesh::default();
        for i in 0..=N {
            let x = i as f32 / N as f32;
            let c = theme::rgb(hsv_to_rgb(x, 1.0, 1.0));
            mesh.colored_vertex(pos2(rect.min.x + x * rect.width(), rect.min.y), c);
            mesh.colored_vertex(pos2(rect.min.x + x * rect.width(), rect.max.y), c);
            if i > 0 {
                let k = (i * 2) as u32;
                mesh.add_triangle(k - 2, k - 1, k);
                mesh.add_triangle(k - 1, k + 1, k);
            }
        }
        let painter = ui.painter_at(rect.expand(6.0));
        painter.add(mesh);
        let x = rect.min.x + self.hsv.0 * rect.width();
        painter.rect_stroke(
            Rect::from_center_size(pos2(x, rect.center().y), vec2(5.0, rect.height() + 4.0)),
            CornerRadius::same(2),
            Stroke::new(2.0, p.ink),
            egui::StrokeKind::Middle,
        );
        outline(&painter, rect, p, r.has_focus());
    }

    /// Hex, then red, green and blue, each applied as soon as it reads as a colour.
    fn fields(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(t("ColorPicker_Hex"));
            let r = widgets::name_field(
                ui.add(egui::TextEdit::singleline(&mut self.hex).desired_width(72.0)),
                t("ColorPicker_Hex"),
            );
            if r.changed()
                && let Some(c) = parse_hex(&self.hex)
            {
                let typed = std::mem::take(&mut self.hex);
                self.set(c);
                self.hex = typed;
            }
            if r.lost_focus() {
                self.hex = hex_of(self.color);
            }
            for (i, key) in ["ColorPicker_Red", "ColorPicker_Green", "ColorPicker_Blue"]
                .into_iter()
                .enumerate()
            {
                ui.label(&t(key)[..1]);
                let r = widgets::name_field(
                    ui.add(egui::TextEdit::singleline(&mut self.channels[i]).desired_width(30.0)),
                    t(key),
                );
                if r.changed()
                    && let Ok(value) = self.channels[i].trim().parse::<u8>()
                {
                    let mut c = self.color;
                    c[i] = value;
                    let typed = std::mem::take(&mut self.channels[i]);
                    self.set(c);
                    self.channels[i] = typed;
                }
                if r.lost_focus() {
                    self.channels[i] = self.color[i].to_string();
                }
            }
        });
    }

    /// The colour the picker opened with beside the one chosen; the old one puts itself back.
    fn preview(&mut self, ui: &mut Ui, p: &Palette) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for (key, c, restores) in [
                ("ColorPicker_Old", self.original, true),
                ("ColorPicker_New", self.color, false),
            ] {
                let (rect, r) = ui.allocate_exact_size(
                    vec2(60.0, 26.0),
                    if restores {
                        Sense::click()
                    } else {
                        Sense::hover()
                    },
                );
                let label = tf("ColorPicker_Swatch", &[&t(key), &hex_of(c)]);
                r.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        if restores {
                            egui::Role::Button
                        } else {
                            egui::Role::Label
                        },
                        true,
                        &label,
                    )
                });
                ui.painter()
                    .rect_filled(rect, CornerRadius::ZERO, theme::rgb(c));
                if r.has_focus() {
                    outline(ui.painter(), rect, p, true);
                }
                if restores && r.on_hover_text(label).clicked() {
                    self.set(self.original);
                }
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new(hex_of(self.color))
                    .monospace()
                    .color(p.ink_muted),
            );
        });
    }
}

/// The picker in a modal titled "Choose a colour", with OK and Cancel; `extra` are named
/// colours offered after the presets. Returns the colour chosen with OK (remembered among the
/// recent colours, which are saved); closes `slot` on OK, Cancel or Escape.
pub fn modal(
    ctx: &egui::Context,
    id: &'static str,
    state: &mut crate::state::AppState,
    slot: &mut Option<ColorPicker>,
    extra: &[(String, [u8; 3])],
) -> Option<[u8; 3]> {
    let picker = slot.as_mut()?;
    let mut chosen = None;
    let mut close = false;
    let shown = egui::Modal::new(egui::Id::unique(id)).show(ctx, |ui| {
        ui.label(RichText::new(t("ColorPicker_Title")).family(theme::semibold_family()));
        picker.show(ui, extra, &state.settings.ext.recent_colors);
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.add(widgets::AccentButton::new(t("Common_Ok"))).clicked() {
                chosen = Some(picker.color());
            }
            if widgets::button(ui, None, t("Common_Cancel")).clicked() {
                close = true;
            }
        });
    });
    if shown.should_close() {
        close = true;
    }
    if let Some(c) = chosen {
        remember(&mut state.settings.ext.recent_colors, c);
        state.save_settings();
        close = true;
    }
    if close {
        *slot = None;
    }
    chosen
}

fn caption(ui: &mut Ui, p: &Palette, text: &str) {
    ui.label(RichText::new(text).size(11.5).color(p.ink_muted));
}

fn outline(painter: &egui::Painter, rect: Rect, p: &Palette, focused: bool) {
    painter.rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new(
            if focused { 2.0 } else { 1.0 },
            if focused { p.accent } else { p.border },
        ),
        egui::StrokeKind::Outside,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_and_hsv_round_trip() {
        assert_eq!(parse_hex("#1a2B3c"), Some([0x1A, 0x2B, 0x3C]));
        assert_eq!(parse_hex("f80"), Some([0xFF, 0x88, 0x00]));
        assert_eq!(parse_hex("#12345"), None);
        assert_eq!(hex_of([1, 2, 255]), "#0102FF");
        for c in [[0, 0, 0], [255, 255, 255], [47, 111, 208], [200, 30, 90]] {
            let (h, s, v) = rgb_to_hsv(c);
            assert_eq!(hsv_to_rgb(h, s, v), c);
        }
    }

    #[test]
    fn recent_colours_are_unique_newest_first_and_bounded() {
        let mut recent = Vec::new();
        for i in 0..15u8 {
            remember(&mut recent, [i, 0, 0]);
        }
        remember(&mut recent, [10, 0, 0]);
        assert_eq!(recent.len(), RECENT_LIMIT);
        assert_eq!(recent[0], [10, 0, 0]);
        assert_eq!(recent.iter().filter(|c| **c == [10, 0, 0]).count(), 1);
    }
}
