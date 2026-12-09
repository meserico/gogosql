//! The Welcome dialog: the user picks how the explorer panel is arranged, seeing a miniature of
//! each layout painted with the theme's colours (no images). Shown once on the first run (see
//! `app::work::first_run_welcome`) and again from Help ▸ Welcome… or View ▸ Explorer layout ▸
//! Choose with preview…. Confirming sends [`AppCommand::SetExplorerLayout`]; Escape or Not now
//! keeps the current layout.

use super::{Overlay, OverlayResult};
use crate::commands::AppCommand;
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{Color32, CornerRadius, Key, Modifiers, Painter, Rect, RichText, Sense, Stroke, Ui};
use gogosql_abstractions::ExplorerLayout;

/// Below this content width the list and the preview stack instead of standing side by side.
const SIDE_BY_SIDE: f32 = 560.0;
const LIST_WIDTH: f32 = 230.0;

pub struct Welcome {
    selected: ExplorerLayout,
}

impl Welcome {
    /// The dialog with `current` preselected.
    pub fn new(current: ExplorerLayout) -> Self {
        Self { selected: current }
    }

    fn step(&mut self, by: isize) {
        let all = ExplorerLayout::ALL;
        let at = all.iter().position(|l| *l == self.selected).unwrap_or(0) as isize;
        self.selected = all[(at + by).clamp(0, all.len() as isize - 1) as usize];
    }

    fn list(&mut self, ui: &mut Ui) -> bool {
        let mut apply = false;
        widgets::section_header(ui, t("Welcome_Layouts"));
        for layout in ExplorerLayout::ALL {
            let name = t(layout.key());
            let row = widgets::list_row(ui, layout == self.selected, 30.0, name, |ui| {
                ui.label(name);
            });
            if row.clicked() {
                self.selected = layout;
            }
            apply |= row.double_clicked();
        }
        apply
    }

    fn preview(&self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        let width = ui.available_width().max(120.0);
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, width * 0.62), Sense::hover());
        let name = t(self.selected.key());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Image, true, tf("Welcome_Preview", &[&name]))
        });
        if ui.is_rect_visible(rect) {
            paint_preview(ui.painter(), rect, self.selected, p);
        }
        ui.add_space(8.0);
        ui.label(RichText::new(name).family(theme::bold_family()));
        ui.label(RichText::new(t(help_key(self.selected))).color(p.muted));
    }
}

impl Overlay for Welcome {
    fn width(&self) -> f32 {
        760.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut apply = false;
        if ui.is_enabled() {
            let (up, down, first, last, enter) = ui.input_mut(|i| {
                let mut key = |k| i.consume_key(Modifiers::NONE, k);
                (
                    key(Key::ArrowUp) | key(Key::ArrowLeft),
                    key(Key::ArrowDown) | key(Key::ArrowRight),
                    key(Key::Home),
                    key(Key::End),
                    key(Key::Enter),
                )
            });
            match () {
                _ if first => self.step(-(ExplorerLayout::ALL.len() as isize)),
                _ if last => self.step(ExplorerLayout::ALL.len() as isize),
                _ if up => self.step(-1),
                _ if down => self.step(1),
                _ => {}
            }
            apply = enter;
        }

        ui.label(
            RichText::new(t("Welcome_Title"))
                .size(22.0)
                .family(theme::bold_family()),
        );
        ui.label(RichText::new(t("Welcome_Intro")).color(p.muted));
        ui.add_space(12.0);
        if ui.available_width() >= SIDE_BY_SIDE {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(LIST_WIDTH);
                    apply |= self.list(ui);
                });
                ui.add_space(12.0);
                ui.vertical(|ui| self.preview(ui));
            });
        } else {
            apply |= self.list(ui);
            ui.add_space(10.0);
            self.preview(ui);
        }
        ui.add_space(14.0);
        let mut result = OverlayResult::Keep;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), super::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                apply |= ui
                    .add(AccentButton::new(t("Welcome_Apply")).min_width(120.0))
                    .clicked();
                if widgets::button(ui, None, t("Welcome_Skip")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        if apply {
            state.send(AppCommand::SetExplorerLayout(self.selected));
            result = OverlayResult::Close;
        }
        result
    }
}

/// The localization key of a layout's one-line explanation.
fn help_key(layout: ExplorerLayout) -> &'static str {
    match layout {
        ExplorerLayout::Default => "ExplorerLayout_Default_Help",
        ExplorerLayout::Unified => "ExplorerLayout_Unified_Help",
        ExplorerLayout::Grouped => "ExplorerLayout_Grouped_Help",
        ExplorerLayout::Selector => "ExplorerLayout_Selector_Help",
        ExplorerLayout::Columns => "ExplorerLayout_Columns_Help",
        ExplorerLayout::Tabs => "ExplorerLayout_Tabs_Help",
    }
}

/// What a row of a miniature tree stands for: it picks the glyph's colour.
#[derive(Clone, Copy)]
enum Glyph {
    Folder,
    Connection,
    Group,
    Object,
}

/// A row of a miniature tree: indent depth, caption length (fraction of the width), glyph.
type Row = (u8, f32, Glyph);

/// One open connection's catalogue, as every tree-based layout draws it.
const CATALOGUE: [Row; 5] = [
    (0, 0.55, Glyph::Group),
    (1, 0.50, Glyph::Group),
    (2, 0.45, Glyph::Object),
    (2, 0.60, Glyph::Object),
    (1, 0.40, Glyph::Group),
];

/// Paints a miniature of the window with the explorer arranged as `layout`: the title bar,
/// the explorer panel on the left (drawn after the layout's strategy in
/// `tools::explorer_layouts`) and an editor with a few lines of code. Shapes only; nothing is
/// allocated but the painter's own shape list.
pub fn paint_preview(painter: &Painter, rect: Rect, layout: ExplorerLayout, p: &Palette) {
    let painter = painter.with_clip_rect(rect);
    let r = CornerRadius::same(6);
    painter.rect_filled(rect, r, p.workbench);
    let u = (rect.height() / 180.0).clamp(0.4, 2.5);
    let title_h = 10.0 * u;
    let title = Rect::from_min_size(rect.min, egui::vec2(rect.width(), title_h));
    painter.rect_filled(
        title,
        CornerRadius {
            nw: 6,
            ne: 6,
            sw: 0,
            se: 0,
        },
        p.title_bar[0],
    );
    let body =
        Rect::from_min_max(egui::pos2(rect.left(), title.bottom()), rect.max).shrink(4.0 * u);
    let share = if layout == ExplorerLayout::Columns {
        0.62
    } else {
        0.38
    };
    let split = body.left() + body.width() * share;
    let explorer = Rect::from_min_max(body.min, egui::pos2(split - 2.0 * u, body.bottom()));
    let editor = Rect::from_min_max(egui::pos2(split + 2.0 * u, body.top()), body.max);
    panel(&painter, explorer, p);
    panel(&painter, editor, p);
    code(&painter, editor.shrink(6.0 * u), u, p);

    // The explorer's toolbar: a few small buttons.
    let row_h = 9.0 * u;
    let inner = explorer.shrink(3.0 * u);
    for i in 0..3 {
        let x = inner.left() + i as f32 * 7.0 * u;
        let b = Rect::from_min_size(egui::pos2(x, inner.top()), egui::vec2(5.0 * u, 5.0 * u));
        painter.rect_filled(b, CornerRadius::same(1), p.muted);
    }
    let c = Rect::from_min_max(egui::pos2(inner.left(), inner.top() + 8.0 * u), inner.max);
    match layout {
        ExplorerLayout::Default => {
            // Two docked panels: Connections above, Object explorer below.
            let mid = c.top() + c.height() * 0.42;
            let top = Rect::from_min_max(c.min, egui::pos2(c.right(), mid - 2.0 * u));
            let bottom = Rect::from_min_max(egui::pos2(c.left(), mid + 2.0 * u), c.max);
            painter.line_segment(
                [egui::pos2(c.left(), mid), egui::pos2(c.right(), mid)],
                Stroke::new(1.0, p.border_strong),
            );
            let y = header(&painter, top, u, p, false);
            let conns = [
                (0, 0.6, Glyph::Connection),
                (0, 0.5, Glyph::Connection),
                (0, 0.7, Glyph::Connection),
            ];
            tree(&painter, top, y, row_h, u, &conns, Some(0), p);
            let y = header(&painter, bottom, u, p, false);
            tree(&painter, bottom, y, row_h, u, &CATALOGUE, None, p);
        }
        ExplorerLayout::Unified => {
            let rows = [
                (0, 0.45, Glyph::Folder),
                (1, 0.55, Glyph::Connection),
                (2, 0.50, Glyph::Group),
                (3, 0.45, Glyph::Object),
                (3, 0.55, Glyph::Object),
                (1, 0.50, Glyph::Connection),
                (0, 0.40, Glyph::Folder),
                (0, 0.60, Glyph::Connection),
            ];
            tree(&painter, c, c.top(), row_h, u, &rows, Some(1), p);
        }
        ExplorerLayout::Grouped => {
            // One accordion header per connection, the first one open onto its tree.
            let mut y = c.top();
            for i in 0..3 {
                let area = Rect::from_min_max(egui::pos2(c.left(), y), c.max);
                y = header(&painter, area, u, p, i == 0);
                if i == 0 {
                    y = tree(&painter, c, y, row_h, u, &CATALOGUE, None, p);
                }
                y += 2.0 * u;
            }
        }
        ExplorerLayout::Selector => {
            let combo = Rect::from_min_size(c.min, egui::vec2(c.width(), 10.0 * u));
            painter.rect(
                combo,
                CornerRadius::same(2),
                p.button_bg,
                Stroke::new(1.0, p.border_strong),
                egui::StrokeKind::Inside,
            );
            dot(
                &painter,
                combo.left_center() + egui::vec2(5.0 * u, 0.0),
                u,
                p,
            );
            caption(
                &painter,
                combo.left() + 9.0 * u,
                combo.center().y,
                combo.width() * 0.45,
                u,
                p.foreground,
            );
            chevron(
                &painter,
                combo.right_center() - egui::vec2(6.0 * u, 0.0),
                u,
                true,
                p,
            );
            tree(
                &painter,
                c,
                combo.bottom() + 4.0 * u,
                row_h,
                u,
                &CATALOGUE,
                None,
                p,
            );
        }
        ExplorerLayout::Columns => {
            // Miller columns over the details of the chosen object.
            let mid = c.top() + c.height() * 0.62;
            let cols = Rect::from_min_max(c.min, egui::pos2(c.right(), mid));
            let w = cols.width() / 3.0;
            for i in 0..3 {
                let x = cols.left() + i as f32 * w;
                let col = Rect::from_min_max(egui::pos2(x, cols.top()), egui::pos2(x + w, mid));
                if i > 0 {
                    painter.line_segment(
                        [col.left_top(), col.left_bottom()],
                        Stroke::new(1.0, p.border),
                    );
                }
                let glyph = [Glyph::Connection, Glyph::Group, Glyph::Object][i];
                let rows = [
                    (0, 0.6, glyph),
                    (0, 0.5, glyph),
                    (0, 0.7, glyph),
                    (0, 0.4, glyph),
                ];
                tree(
                    &painter,
                    col.shrink2(egui::vec2(2.0 * u, 0.0)),
                    col.top(),
                    row_h,
                    u,
                    &rows,
                    Some(i % 3),
                    p,
                );
            }
            let details = Rect::from_min_max(egui::pos2(c.left(), mid + 3.0 * u), c.max);
            painter.rect(
                details,
                CornerRadius::same(2),
                p.card,
                Stroke::new(1.0, p.border),
                egui::StrokeKind::Inside,
            );
            let mut y = details.top() + 6.0 * u;
            while y < details.bottom() - 3.0 * u {
                caption(
                    &painter,
                    details.left() + 4.0 * u,
                    y,
                    details.width() * 0.25,
                    u,
                    p.muted,
                );
                caption(
                    &painter,
                    details.center().x,
                    y,
                    details.width() * 0.3,
                    u,
                    p.foreground,
                );
                y += 7.0 * u;
            }
        }
        ExplorerLayout::Tabs => {
            let tab_h = 9.0 * u;
            let tab_w = c.width() / 3.2;
            for i in 0..3 {
                let x = c.left() + i as f32 * (tab_w + 1.0);
                let tab = Rect::from_min_size(egui::pos2(x, c.top()), egui::vec2(tab_w, tab_h));
                let active = i == 0;
                painter.rect_filled(
                    tab,
                    CornerRadius {
                        nw: 2,
                        ne: 2,
                        sw: 0,
                        se: 0,
                    },
                    if active { p.card } else { p.chrome },
                );
                if active {
                    painter.line_segment(
                        [tab.left_bottom(), tab.right_bottom()],
                        Stroke::new(1.5 * u, p.accent),
                    );
                }
                caption(
                    &painter,
                    tab.left() + 3.0 * u,
                    tab.center().y,
                    tab_w * 0.6,
                    u,
                    if active { p.foreground } else { p.muted },
                );
            }
            tree(
                &painter,
                c,
                c.top() + tab_h + 3.0 * u,
                row_h,
                u,
                &CATALOGUE,
                None,
                p,
            );
        }
    }
}

fn panel(painter: &Painter, rect: Rect, p: &Palette) {
    painter.rect(
        rect,
        CornerRadius::same(3),
        p.surface,
        Stroke::new(1.0, p.border),
        egui::StrokeKind::Inside,
    );
}

/// A short bar standing for a line of text.
fn caption(painter: &Painter, x: f32, y: f32, width: f32, u: f32, color: Color32) {
    let bar = Rect::from_min_size(
        egui::pos2(x, y - 1.25 * u),
        egui::vec2(width.max(2.0), 2.5 * u),
    );
    painter.rect_filled(bar, CornerRadius::same(1), color);
}

fn dot(painter: &Painter, at: egui::Pos2, u: f32, p: &Palette) {
    painter.circle_filled(at, 2.0 * u, p.success);
}

/// A caret: pointing down when `open`, right otherwise.
fn chevron(painter: &Painter, at: egui::Pos2, u: f32, open: bool, p: &Palette) {
    let s = 2.0 * u;
    let stroke = Stroke::new(1.0, p.muted);
    let (a, b, c) = if open {
        (
            at + egui::vec2(-s, -s / 2.0),
            at + egui::vec2(0.0, s / 2.0),
            at + egui::vec2(s, -s / 2.0),
        )
    } else {
        (
            at + egui::vec2(-s / 2.0, -s),
            at + egui::vec2(s / 2.0, 0.0),
            at + egui::vec2(-s / 2.0, s),
        )
    };
    painter.line_segment([a, b], stroke);
    painter.line_segment([b, c], stroke);
}

/// A panel or accordion header across `area`'s top; answers the y below it.
fn header(painter: &Painter, area: Rect, u: f32, p: &Palette, open: bool) -> f32 {
    let h = 9.0 * u;
    let bar = Rect::from_min_size(area.min, egui::vec2(area.width(), h));
    painter.rect_filled(bar, CornerRadius::same(2), p.chrome);
    chevron(
        painter,
        bar.left_center() + egui::vec2(4.0 * u, 0.0),
        u,
        open,
        p,
    );
    caption(
        painter,
        bar.left() + 8.0 * u,
        bar.center().y,
        bar.width() * 0.45,
        u,
        p.foreground,
    );
    bar.bottom() + 2.0 * u
}

/// Rows of a miniature tree from `y` down; `selected` is highlighted. Answers the y below.
#[allow(clippy::too_many_arguments)]
fn tree(
    painter: &Painter,
    area: Rect,
    mut y: f32,
    row_h: f32,
    u: f32,
    rows: &[Row],
    selected: Option<usize>,
    p: &Palette,
) -> f32 {
    for (i, &(depth, len, glyph)) in rows.iter().enumerate() {
        if y + row_h > area.bottom() + 0.5 {
            break;
        }
        let row = Rect::from_min_size(egui::pos2(area.left(), y), egui::vec2(area.width(), row_h));
        if selected == Some(i) {
            painter.rect_filled(row, CornerRadius::same(2), p.accent_soft);
        }
        let x = row.left() + 2.0 * u + depth as f32 * 5.0 * u;
        let center = egui::pos2(x + 2.0 * u, row.center().y);
        match glyph {
            Glyph::Connection => dot(painter, center, u, p),
            _ => {
                let color = match glyph {
                    Glyph::Folder => p.warning,
                    Glyph::Group => p.accent,
                    _ => p.muted,
                };
                painter.rect_filled(
                    Rect::from_center_size(center, egui::vec2(4.0 * u, 4.0 * u)),
                    CornerRadius::same(1),
                    color,
                );
            }
        }
        let start = x + 6.0 * u;
        caption(
            painter,
            start,
            row.center().y,
            (row.right() - start) * len,
            u,
            p.foreground,
        );
        y += row_h;
    }
    y
}

/// A few lines of code in the editor's syntax colours.
fn code(painter: &Painter, area: Rect, u: f32, p: &Palette) {
    const LINES: [(f32, f32, u8); 6] = [
        (0.0, 0.25, 0),
        (0.1, 0.45, 1),
        (0.0, 0.2, 0),
        (0.1, 0.35, 1),
        (0.0, 0.15, 0),
        (0.1, 0.5, 2),
    ];
    let mut y = area.top() + 2.0 * u;
    for (indent, len, kind) in LINES {
        if y > area.bottom() {
            break;
        }
        let color = match kind {
            0 => p.syntax_keyword,
            1 => p.syntax_identifier,
            _ => p.syntax_string,
        };
        caption(
            painter,
            area.left() + area.width() * indent,
            y,
            area.width() * len,
            u,
            color,
        );
        y += 7.0 * u;
    }
}
