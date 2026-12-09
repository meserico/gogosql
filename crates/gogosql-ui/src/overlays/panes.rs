//! The two-pane dialog skeleton shared by Preferences and the connection editor: a sidebar of
//! sections on the left, the selected section's title and content on the right (the only part
//! that scrolls) and a fixed footer of buttons along the bottom.
//!
//! Template Method: [`show`] fixes the order and geometry of the parts, the dialogs fill in the
//! three steps (sidebar, content, footer) with closures. The small building blocks (sidebar
//! entries, cards, setting rows) keep both dialogs looking like one family.

use crate::theme::{self, Palette};
use egui::{Color32, CornerRadius, Margin, Rect, RichText, Sense, Stroke, Ui, UiBuilder, Vec2};

/// Height of the fixed footer.
pub const FOOTER: f32 = 58.0;
/// Width of the label column of a setting row.
pub const LABEL_WIDTH: f32 = 210.0;

/// Lays out the dialog box `ui` was given: sidebar, title + scrolling content, footer.
/// `scroll_id` keys the content's scroll offset (one per section, so each keeps its own).
/// `(sidebar_width, title)` size the sidebar and name the content. `data` is handed to each step in turn, so they can all work on the same dialog.
pub fn show<T, R>(
    ui: &mut Ui,
    (sidebar_width, title): (f32, &str),
    scroll_id: impl std::hash::Hash + std::fmt::Debug,
    data: &mut T,
    sidebar: impl FnOnce(&mut Ui, &mut T),
    content: impl FnOnce(&mut Ui, &mut T),
    footer: impl FnOnce(&mut Ui, &mut T) -> R,
) -> R {
    let p = Palette::of(ui.ctx());
    let rect = ui.max_rect();
    let radius = theme::OVERLAY_RADIUS;
    let footer_rect = Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - FOOTER), rect.max);
    let side_rect = Rect::from_min_max(
        rect.min,
        egui::pos2(rect.left() + sidebar_width, footer_rect.top()),
    );
    let main_rect = Rect::from_min_max(
        egui::pos2(side_rect.right(), rect.top()),
        egui::pos2(rect.right(), footer_rect.top()),
    );

    let painter = ui.painter();
    painter.rect_filled(
        side_rect,
        CornerRadius {
            nw: radius,
            ..Default::default()
        },
        p.chrome,
    );
    painter.rect_filled(
        footer_rect,
        CornerRadius {
            sw: radius,
            se: radius,
            ..Default::default()
        },
        p.surface_alt,
    );
    painter.vline(
        side_rect.right(),
        side_rect.y_range(),
        Stroke::new(1.0, p.border),
    );
    painter.hline(
        footer_rect.x_range(),
        footer_rect.top(),
        Stroke::new(1.0, p.border),
    );

    let mut side =
        ui.new_child(UiBuilder::new().max_rect(side_rect.shrink2(Vec2::new(10.0, 14.0))));
    side.spacing_mut().item_spacing.y = 2.0;
    sidebar(&mut side, data);

    let mut main = ui.new_child(UiBuilder::new().max_rect(main_rect));
    main.set_clip_rect(main_rect);
    egui::Frame::new()
        .inner_margin(Margin {
            left: 24,
            right: 24,
            top: 20,
            bottom: 8,
        })
        .show(&mut main, |ui| {
            ui.label(
                RichText::new(title)
                    .size(19.0)
                    .family(theme::semibold_family()),
            );
        });
    egui::ScrollArea::vertical()
        .id_salt(("panes_content", scroll_id))
        .auto_shrink([false, false])
        .show(&mut main, |ui| {
            egui::Frame::new()
                .inner_margin(Margin {
                    left: 24,
                    right: 24,
                    top: 4,
                    bottom: 18,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    content(ui, data);
                });
        });

    let mut foot = ui.new_child(
        UiBuilder::new()
            .max_rect(footer_rect.shrink2(Vec2::new(20.0, 12.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    footer(&mut foot, data)
}

/// One entry of the sidebar: icon and label, the selected one tinted with an accent bar; `dot`
/// marks an entry whose settings differ from the defaults.
pub fn sidebar_item(
    ui: &mut Ui,
    selected: bool,
    icon: &str,
    label: &str,
    dot: bool,
    dimmed: bool,
) -> egui::Response {
    let p = Palette::of(ui.ctx());
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 32.0), Sense::click());
    // Named for assistive technology as a tab, with its selection.
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, label));
    let fill = crate::widgets::row_fill(ui, &response, selected);
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(theme::CONTROL_RADIUS), fill);
    if selected {
        let bar = Rect::from_min_size(
            egui::pos2(rect.left(), rect.top() + 7.0),
            Vec2::new(3.0, rect.height() - 14.0),
        );
        painter.rect_filled(bar, CornerRadius::same(2), p.accent);
    }
    let color = if selected {
        p.tab_selected_fg
    } else if dimmed {
        p.null_text
    } else {
        p.foreground
    };
    painter.text(
        egui::pos2(rect.left() + 14.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        icon,
        egui::FontId::proportional(15.0),
        if selected { p.accent } else { p.muted },
    );
    let font = if selected {
        egui::FontId::new(13.0, theme::semibold_family())
    } else {
        egui::FontId::proportional(13.0)
    };
    painter.text(
        egui::pos2(rect.left() + 38.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font,
        color,
    );
    if dot {
        painter.circle_filled(
            egui::pos2(rect.right() - 12.0, rect.center().y),
            3.5,
            p.accent,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A group of related settings: a rounded card with an optional caption above it.
pub fn card(ui: &mut Ui, caption: Option<&str>, body: impl FnOnce(&mut Ui)) {
    let p = Palette::of(ui.ctx());
    if let Some(caption) = caption {
        ui.add_space(4.0);
        ui.label(
            RichText::new(caption)
                .size(12.0)
                .family(theme::semibold_family())
                .color(p.muted),
        );
    }
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(theme::CARD_RADIUS))
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            body(ui);
        });
    ui.add_space(12.0);
}

/// What the search field asks for, shared by every setting row of the open section.
#[derive(Default)]
pub struct Filter {
    /// The query, lower-cased; empty shows everything plainly.
    pub query: String,
    /// The first match still has to be scrolled into view.
    pub jump: bool,
}

impl Filter {
    /// Whether a label matches a non-empty query.
    pub fn hit(&self, label: &str) -> bool {
        !self.query.is_empty() && contains_folded(label, &self.query)
    }

    /// Marks a row matching the query: an accent tint, and the first one scrolled into view.
    pub fn frame<R>(&mut self, ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
        let hit = self.hit(label);
        let p = Palette::of(ui.ctx());
        let shown = egui::Frame::new()
            .fill(if hit {
                p.accent_soft
            } else {
                Color32::TRANSPARENT
            })
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(
                if hit { 6 } else { 0 },
                if hit { 3 } else { 0 },
            ))
            .show(ui, add);
        if hit && self.jump {
            self.jump = false;
            shown.response.scroll_to_me(Some(egui::Align::Center));
        }
        shown.inner
    }

    /// A labelled row: the label on the left column, the control on the right.
    pub fn row<R>(&mut self, ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
        self.frame(ui, label, |ui| {
            ui.horizontal(|ui| {
                ui.add_sized(
                    [LABEL_WIDTH, ui.spacing().interact_size.y],
                    egui::Label::new(label).wrap(),
                );
                add(ui)
            })
            .inner
        })
    }

    /// A check box row.
    pub fn check(&mut self, ui: &mut Ui, value: &mut bool, label: &str) -> egui::Response {
        self.frame(ui, label, |ui| ui.checkbox(value, label))
    }
}

/// Whether `text`, lower-cased, contains `needle` (already lower-case): the same answer as
/// `text.to_lowercase().contains(needle)`. ASCII text (every settings label in English) is
/// compared character by character without a lower-cased copy, since it runs for every setting
/// row while a search is typed; other text, whose lowercase may be several characters long
/// (`İ` → `i̇`), takes the allocating path so a match may start inside such an expansion.
pub fn contains_folded(text: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if !text.is_ascii() {
        return text.to_lowercase().contains(needle);
    }
    text.char_indices().any(|(start, _)| {
        let mut folded = text[start..].chars().flat_map(char::to_lowercase);
        needle.chars().all(|n| folded.next() == Some(n))
    })
}

#[cfg(test)]
mod tests {
    use super::contains_folded;

    #[test]
    fn folded_search_matches_like_lowercase_contains() {
        for (text, needle) in [
            ("Font Size", "size"),
            ("Ärger", "ärg"),
            ("Line numbers", "nUm"),
            ("", "a"),
            ("abc", ""),
            ("İstanbul", "i̇st"),
            ("İstanbul", "\u{307}st"),
            ("Weiß", "ß"),
        ] {
            let needle = needle.to_lowercase();
            assert_eq!(
                contains_folded(text, &needle),
                text.to_lowercase().contains(&needle),
                "{text} / {needle}"
            );
        }
        // A match starting inside a multi-character lowercase expansion is found.
        assert!(contains_folded("İstanbul", "\u{307}st"));
    }
}
