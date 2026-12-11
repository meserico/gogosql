//! The shell's own controls: the accent button, icon buttons, cards, toolbars, badges and the
//! gradient painting they share.

use crate::theme::{self, Palette};
use egui::epaint::{Mesh, Shadow, Vertex, WHITE_UV};
use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, Pos2, Rect, Response,
    RichText, Sense, Stroke, StrokeKind, Ui, Vec2, Widget, WidgetText,
};

/// Paints `rect` with a gradient running from its top-left to its bottom-right corner,
/// with rounded corners.
pub fn paint_gradient(
    painter: &egui::Painter,
    rect: Rect,
    radius: f32,
    stops: &[(f32, Color32)],
    opacity: f32,
) {
    let t_at = |p: Pos2| {
        let x = (p.x - rect.left()) / rect.width().max(1.0);
        let y = (p.y - rect.top()) / rect.height().max(1.0);
        (x + y) * 0.5
    };
    let color_at = |p: Pos2| theme::gradient_at(stops, t_at(p)).gamma_multiply(opacity);
    let mut mesh = Mesh::default();
    let radius = radius.min(rect.width() * 0.5).min(rect.height() * 0.5);
    if radius <= 0.5 {
        // A plain rectangle, subdivided horizontally so a three-stop gradient keeps its middle.
        let columns = 48;
        for i in 0..=columns {
            let x = rect.left() + rect.width() * i as f32 / columns as f32;
            for y in [rect.top(), rect.bottom()] {
                let p = Pos2::new(x, y);
                mesh.vertices.push(Vertex {
                    pos: p,
                    uv: WHITE_UV,
                    color: color_at(p),
                });
            }
        }
        for i in 0..columns {
            let base = (i * 2) as u32;
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base + 1, base + 3, base + 2);
        }
    } else {
        // A fan from the centre over the rounded outline.
        let center = rect.center();
        mesh.vertices.push(Vertex {
            pos: center,
            uv: WHITE_UV,
            color: color_at(center),
        });
        let corners = [
            (
                Pos2::new(rect.right() - radius, rect.top() + radius),
                -90.0f32,
            ),
            (
                Pos2::new(rect.right() - radius, rect.bottom() - radius),
                0.0,
            ),
            (
                Pos2::new(rect.left() + radius, rect.bottom() - radius),
                90.0,
            ),
            (Pos2::new(rect.left() + radius, rect.top() + radius), 180.0),
        ];
        let steps = 8;
        for (c, start) in corners {
            for s in 0..=steps {
                let a = (start + 90.0 * s as f32 / steps as f32).to_radians();
                let p = Pos2::new(c.x + radius * a.cos(), c.y + radius * a.sin());
                mesh.vertices.push(Vertex {
                    pos: p,
                    uv: WHITE_UV,
                    color: color_at(p),
                });
            }
        }
        let n = mesh.vertices.len() as u32 - 1;
        for i in 1..=n {
            let next = if i == n { 1 } else { i + 1 };
            mesh.add_triangle(0, i, next);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// The title-bar gradient of the current theme.
pub fn title_bar_stops(p: &Palette) -> [(f32, Color32); 3] {
    [
        (0.0, p.title_bar[0]),
        (0.55, p.title_bar[1]),
        (1.0, p.title_bar[2]),
    ]
}

/// The accent gradient (`GgsAccentGradientBrush`).
pub fn accent_stops(p: &Palette) -> [(f32, Color32); 2] {
    [(0.0, p.accent_gradient[0]), (1.0, p.accent_gradient[1])]
}

/// A soft drop shadow under a rounded rectangle.
pub fn paint_shadow(painter: &egui::Painter, rect: Rect, radius: u8, shadow: Shadow) {
    painter.add(shadow.as_shape(rect, CornerRadius::same(radius)));
}

/// `Button.Accent`: the one button in a view carrying the action the user came for.
pub struct AccentButton<'a> {
    icon: Option<&'a str>,
    text: String,
    enabled: bool,
    min_width: f32,
}

impl<'a> AccentButton<'a> {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            icon: None,
            text: text.into(),
            enabled: true,
            min_width: 0.0,
        }
    }
    pub fn icon(mut self, icon: &'a str) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }
}

impl Widget for AccentButton<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let p = Palette::of(ui.ctx());
        let font = FontId::new(13.0, theme::semibold_family());
        let label = match self.icon {
            Some(icon) => format!("{icon}  {}", self.text),
            None => self.text.clone(),
        };
        // PLACEHOLDER: the text takes the colour given when it is painted (`on_accent`).
        let galley = ui
            .painter()
            .layout_no_wrap(label, font, Color32::PLACEHOLDER);
        let size = Vec2::new((galley.size().x + 32.0).max(self.min_width), 30.0);
        let sense = if self.enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, response) = ui.allocate_exact_size(size, sense);
        // Screen readers (and UI tests) find the button by its text.
        let (enabled, name) = (self.enabled, self.text.clone());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, &name));
        if ui.is_rect_visible(rect) {
            let hovered = crate::motion::toggle(
                ui.ctx(),
                response.id.with("lit"),
                self.enabled && response.hovered(),
                crate::motion::Speed::Quick,
            );
            let pressed = self.enabled && response.is_pointer_button_down_on();
            let opacity = if !self.enabled {
                0.45
            } else if pressed {
                0.82
            } else {
                1.0 - 0.06 * hovered
            };
            let painter = ui.painter();
            if self.enabled {
                // The glow lifts with the hover.
                let shadow = Shadow {
                    offset: [0, 2 + (2.0 * hovered).round() as i8],
                    blur: 8 + (6.0 * hovered).round() as u8,
                    spread: 0,
                    color: p.accent_glow.gamma_multiply(0.6 + 0.4 * hovered),
                };
                paint_shadow(painter, rect, theme::CONTROL_RADIUS, shadow);
            }
            paint_gradient(
                painter,
                rect,
                theme::CONTROL_RADIUS as f32,
                &accent_stops(p),
                opacity,
            );
            let text_pos = rect.center() - galley.size() * 0.5;
            painter.galley(
                text_pos,
                galley,
                p.on_accent
                    .gamma_multiply(if self.enabled { 1.0 } else { 0.8 }),
            );
        }
        if self.enabled {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        }
    }
}

/// A plain (secondary) button with an optional icon.
pub fn button(ui: &mut Ui, icon: Option<&str>, text: &str) -> Response {
    let label = match icon {
        Some(i) => format!("{i}  {text}"),
        None => text.to_string(),
    };
    ui.add(egui::Button::new(label).min_size(Vec2::new(0.0, 28.0)))
}

/// A plain button that can be disabled.
pub fn button_enabled(ui: &mut Ui, enabled: bool, icon: Option<&str>, text: &str) -> Response {
    let label = match icon {
        Some(i) => format!("{i}  {text}"),
        None => text.to_string(),
    };
    ui.add_enabled(
        enabled,
        egui::Button::new(label).min_size(Vec2::new(0.0, 28.0)),
    )
}

/// `Button.Icon`: the icon carries the meaning, so the chrome stays out of the way until the
/// pointer is over it. Every icon button takes a tooltip.
pub struct IconButton<'a> {
    icon: &'a str,
    tooltip: String,
    danger: bool,
    enabled: bool,
    selected: bool,
    color: Option<Color32>,
    size: Vec2,
}

impl<'a> IconButton<'a> {
    pub fn new(icon: &'a str, tooltip: impl Into<String>) -> Self {
        Self {
            icon,
            tooltip: tooltip.into(),
            danger: false,
            enabled: true,
            selected: false,
            color: None,
            size: Vec2::new(28.0, 26.0),
        }
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
    pub fn color(mut self, color: Color32) -> Self {
        self.color = Some(color);
        self
    }
    pub fn size(mut self, size: Vec2) -> Self {
        self.size = size;
        self
    }
}

impl Widget for IconButton<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let p = Palette::of(ui.ctx());
        let sense = if self.enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, response) = ui.allocate_exact_size(self.size, sense);
        // Screen readers read the tooltip as the button's name (the icon glyph means nothing).
        let name = self.tooltip.clone();
        let enabled = self.enabled;
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, name.clone()));
        if ui.is_rect_visible(rect) {
            let hovered = self.enabled && response.hovered();
            let lit = crate::motion::toggle(
                ui.ctx(),
                response.id.with("lit"),
                hovered || self.selected,
                crate::motion::Speed::Quick,
            );
            if response.has_focus() {
                // Keyboard focus ring.
                ui.painter().rect_stroke(
                    rect,
                    CornerRadius::same(theme::CONTROL_RADIUS),
                    Stroke::new(2.0, p.accent),
                    egui::StrokeKind::Inside,
                );
            }
            let painter = ui.painter();
            let mut fg = self.color.unwrap_or(p.foreground);
            if lit > 0.0 {
                let fill = if self.danger && hovered {
                    p.danger
                } else if self.selected {
                    p.accent_soft
                } else {
                    p.hover
                };
                // Fades in on hover and out on leave.
                painter.rect_filled(
                    rect,
                    CornerRadius::same(theme::CONTROL_RADIUS),
                    fill.gamma_multiply(lit),
                );
                if self.danger && hovered {
                    fg = theme::ON_DANGER;
                } else if self.selected {
                    fg = p.accent;
                }
            }
            if !self.enabled {
                fg = fg.gamma_multiply(0.35);
            }
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                self.icon,
                FontId::proportional(16.0),
                fg,
            );
        }
        let response = if self.enabled {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        };
        if self.tooltip.is_empty() {
            response
        } else {
            response.on_hover_text(self.tooltip)
        }
    }
}

/// `Border.Card`: the rounded, faintly tinted surface everything grouped sits on.
pub fn card_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(theme::CARD_RADIUS))
        .inner_margin(Margin::same(12))
}

/// `Border.Toolbar`: one row above a grid or a diagram, low contrast.
pub fn toolbar_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.card)
        .inner_margin(Margin::symmetric(6, 4))
}

/// Paints the toolbar's bottom border once the toolbar has been laid out.
pub fn toolbar(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let p = Palette::of(ui.ctx());
    let response = toolbar_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            add(ui);
        });
    });
    let r = response.response.rect;
    ui.painter().line_segment(
        [r.left_bottom(), r.right_bottom()],
        Stroke::new(1.0, p.border),
    );
}

/// `Rectangle.ToolbarSeparator`.
pub fn toolbar_separator(ui: &mut Ui) {
    let p = Palette::of(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(Vec2::new(9.0, 20.0), Sense::hover());
    ui.painter().line_segment(
        [
            Pos2::new(rect.center().x, rect.top() + 2.0),
            Pos2::new(rect.center().x, rect.bottom() - 2.0),
        ],
        Stroke::new(1.0, p.border),
    );
}

/// `TextBlock.SectionHeader`.
pub fn section_header(ui: &mut Ui, text: impl Into<String>) -> Response {
    ui.label(
        RichText::new(text.into())
            .family(theme::semibold_family())
            .size(13.0),
    )
}

/// `TextBlock.FieldHint`: quieter than the label, always there.
pub fn hint(ui: &mut Ui, text: impl Into<String>) -> Response {
    let p = Palette::of(ui.ctx());
    ui.add(egui::Label::new(RichText::new(text.into()).size(11.0).color(p.muted)).wrap())
}

/// Outlines a field whose value is not valid in the danger colour, over its own frame.
pub fn invalid_outline(ui: &Ui, field: &Response) {
    let p = Palette::of(ui.ctx());
    ui.painter().rect_stroke(
        field.rect,
        CornerRadius::same(theme::CONTROL_RADIUS),
        egui::Stroke::new(1.5, p.danger),
        egui::StrokeKind::Inside,
    );
}

/// `TextBlock.FieldError`.
pub fn field_error(ui: &mut Ui, text: impl Into<String>) -> Response {
    let p = Palette::of(ui.ctx());
    ui.add(egui::Label::new(RichText::new(text.into()).size(12.0).color(p.danger)).wrap())
}

/// `TextBlock.PanelPlaceholder`: centred, quiet text in an empty panel.
pub fn placeholder(ui: &mut Ui, text: impl Into<String>) {
    let p = Palette::of(ui.ctx());
    let text = text.into();
    ui.centered_and_justified(|ui| {
        ui.add(egui::Label::new(RichText::new(text).color(p.muted)).wrap());
    });
}

/// A small rounded badge: environment, read-only, unread count.
pub fn badge(ui: &mut Ui, text: &str, fill: Color32, fg: Color32) -> Response {
    let font = FontId::proportional(10.5);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, fg);
    let size = Vec2::new(galley.size().x + 12.0, 17.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(9), fill);
    ui.painter()
        .galley(rect.center() - galley.size() * 0.5, galley, fg);
    response
}

/// A soft badge: tinted background, coloured text.
pub fn soft_badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    badge(ui, text, color.gamma_multiply(0.16), color)
}

/// A key combination set apart from the words describing it (`TextBlock.Shortcut`).
pub fn shortcut_text(text: &str) -> RichText {
    RichText::new(text).family(FontFamily::Monospace).size(12.0)
}

/// An indeterminate progress bar, animated. Callers draw it only while their work runs; it
/// asks for frames only while it is on screen, at about 30 per second (smooth for a sliding
/// bar, half the cost of the display's rate).
pub fn indeterminate_bar(ui: &mut Ui, width: f32, height: f32) -> Response {
    let p = Palette::of(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let painter = ui.painter();
    let r = CornerRadius::same((height / 2.0) as u8);
    painter.rect_filled(rect, r, p.accent_soft);
    let t = ui.input(|i| i.time) as f32;
    let phase = (t * 0.9).fract();
    let seg = rect.width() * 0.35;
    let x0 = rect.left() - seg + (rect.width() + seg) * phase;
    let bar = Rect::from_min_max(
        Pos2::new(x0.max(rect.left()), rect.top()),
        Pos2::new((x0 + seg).min(rect.right()), rect.bottom()),
    );
    if bar.width() > 0.0 {
        painter.rect_filled(bar, r, p.accent);
    }
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(33));
    response
}

/// A determinate progress bar.
pub fn progress_bar(ui: &mut Ui, width: f32, height: f32, fraction: f32) -> Response {
    let p = Palette::of(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let r = CornerRadius::same((height / 2.0) as u8);
    ui.painter().rect_filled(rect, r, p.accent_soft);
    let mut fill = rect;
    fill.set_width(rect.width() * fraction.clamp(0.0, 1.0));
    ui.painter().rect_filled(fill, r, p.accent);
    response
}

/// A single-line text field with a placeholder, filling the width given.
pub fn search_field(ui: &mut Ui, text: &mut String, placeholder: &str, width: f32) -> Response {
    crate::widgets::name_field(
        ui.add(
            egui::TextEdit::singleline(text)
                .hint_text(format!("{}  {placeholder}", crate::icons::SEARCH))
                .desired_width(width)
                .margin(Margin::symmetric(8, 5)),
        ),
        placeholder,
    )
}

/// The background of a selectable row (lists, sidebars, tree rows): the hover tint and the
/// selection fill each fade in and out ([`crate::motion::fill`]) instead of switching hard.
/// Call it only for rows on screen; it is two lookups in egui's animation map.
pub fn row_fill(ui: &Ui, response: &Response, selected: bool) -> Color32 {
    let p = Palette::of(ui.ctx());
    let ctx = ui.ctx();
    let hover = crate::motion::fill(
        ctx,
        response.id,
        response.hovered() && !selected,
        Color32::TRANSPARENT,
        p.hover,
    );
    crate::motion::fill(
        ctx,
        response.id.with("selected"),
        selected,
        hover,
        p.accent_soft,
    )
}

/// A selectable row with a hover highlight, used by lists of saved connections and history.
/// `name` is what a screen reader announces for the row (a button).
pub fn list_row(
    ui: &mut Ui,
    selected: bool,
    height: f32,
    name: &str,
    add: impl FnOnce(&mut Ui),
) -> Response {
    list_row_sensing(ui, selected, height, Sense::click(), name, add)
}

/// [`list_row`] with its own sense, for a row that is also dragged. The row's sense is
/// registered before its contents, so the buttons inside stay on top of it for the pointer (a
/// second widget laid over the row afterwards would take their hover and clicks).
pub fn list_row_sensing(
    ui: &mut Ui,
    selected: bool,
    height: f32,
    sense: Sense,
    name: &str,
    add: impl FnOnce(&mut Ui),
) -> Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    response.widget_info(|| {
        let mut info = egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), name);
        info.selected = Some(selected);
        info
    });
    let fill = row_fill(ui, &response, selected);
    ui.painter()
        .rect_filled(rect, CornerRadius::same(theme::CONTROL_RADIUS), fill);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(Vec2::new(8.0, 3.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    add(&mut child);
    response
}

/// Text that is a localized label; a convenience for `WidgetText` built from owned strings.
pub fn text(s: impl Into<String>) -> WidgetText {
    WidgetText::from(s.into())
}

/// Draws a check box whose caption is already localized.
pub fn checkbox(ui: &mut Ui, value: &mut bool, label: impl Into<String>) -> Response {
    ui.checkbox(value, label.into())
}

/// A check box whose caption is drawn elsewhere (a grid column, a row beside it): no visible
/// text, `name` as its accessible name.
pub fn name_checkbox(ui: &mut Ui, value: &mut bool, name: &str) -> Response {
    name_field(ui.checkbox(value, ""), name)
}

/// A horizontal hairline in the border colour.
pub fn hairline(ui: &mut Ui) {
    let p = Palette::of(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().line_segment(
        [rect.left_center(), rect.right_center()],
        Stroke::new(1.0, p.border),
    );
}

/// Outline of a rounded rectangle in the given colour.
pub fn outline(ui: &Ui, rect: Rect, radius: u8, color: Color32) {
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(radius),
        Stroke::new(1.0, color),
        StrokeKind::Inside,
    );
}

/// `RadioButton`: an outlined circle that fills with the accent and carries a white dot when
/// chosen. egui's own radio paints its dot in the text colour over the button fill, which in
/// this palette all but disappears, so the choice could not be told from the others.
pub fn radio(ui: &mut Ui, selected: bool, label: impl Into<String>) -> Response {
    let p = Palette::of(ui.ctx());
    let label = label.into();
    let font = FontId::proportional(13.0);
    let enabled = ui.is_enabled();
    let galley = ui.painter().layout_no_wrap(label, font, p.foreground);
    let diameter = 16.0;
    let size = Vec2::new(
        diameter + 8.0 + galley.size().x,
        diameter.max(galley.size().y) + 4.0,
    );
    let name = galley.text().to_string();
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::RadioButton, enabled, selected, name.clone())
    });
    if ui.is_rect_visible(rect) {
        let center = Pos2::new(rect.left() + diameter / 2.0, rect.center().y);
        let hovered = response.hovered() && enabled;
        let alpha = if enabled { 1.0 } else { 0.5 };
        if selected {
            ui.painter()
                .circle_filled(center, diameter / 2.0, p.accent.gamma_multiply(alpha));
            ui.painter().circle_filled(
                center,
                diameter / 5.0,
                theme::RADIO_DOT.gamma_multiply(alpha),
            );
        } else {
            ui.painter().circle(
                center,
                diameter / 2.0 - 0.5,
                if hovered { p.hover } else { p.button_bg },
                Stroke::new(1.0, if hovered { p.accent } else { p.border_strong }),
            );
        }
        let text_pos = Pos2::new(
            rect.left() + diameter + 8.0,
            rect.center().y - galley.size().y / 2.0,
        );
        ui.painter()
            .galley(text_pos, galley, p.foreground.gamma_multiply(alpha));
    }
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// A segmented control: a few exclusive choices drawn as one rounded track whose chosen segment
/// is filled with the accent. Announced as a group of radio buttons, each named by its label.
/// Returns whether the value changed.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, choices: &[(T, &str)]) -> bool {
    let p = Palette::of(ui.ctx());
    let font = FontId::new(12.5, theme::semibold_family());
    let (pad, height, inset) = (12.0, 26.0, 2.0);
    let widths: f32 = choices
        .iter()
        .map(|(_, label)| {
            ui.painter()
                .layout_no_wrap(label.to_string(), font.clone(), p.foreground)
                .size()
                .x
                + 2.0 * pad
        })
        .sum();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(widths + 2.0 * inset, height), Sense::hover());
    let enabled = ui.is_enabled();
    let alpha = if enabled { 1.0 } else { 0.5 };
    ui.painter().rect(
        rect,
        CornerRadius::same(theme::CONTROL_RADIUS),
        p.button_bg,
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
    let mut changed = false;
    let mut x = rect.left() + inset;
    for (i, (choice, label)) in choices.iter().enumerate() {
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_string(), font.clone(), p.foreground);
        let segment = Rect::from_min_size(
            Pos2::new(x, rect.top() + inset),
            Vec2::new(galley.size().x + 2.0 * pad, height - 2.0 * inset),
        );
        x = segment.right();
        let response = ui.interact(segment, ui.scope_id().with(("segment", i)), Sense::click());
        let selected = *value == *choice;
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::RadioButton, enabled, selected, *label)
        });
        let (fill, fg) = if selected {
            (p.accent, p.on_accent)
        } else if response.hovered() && enabled {
            (p.hover, p.foreground)
        } else {
            (Color32::TRANSPARENT, p.muted)
        };
        ui.painter().rect_filled(
            segment,
            CornerRadius::same(theme::CONTROL_RADIUS - 2),
            fill.gamma_multiply(alpha),
        );
        ui.painter().galley_with_override_text_color(
            segment.center() - galley.size() * 0.5,
            galley,
            fg.gamma_multiply(alpha),
        );
        if enabled && response.clicked() && !selected {
            *value = *choice;
            changed = true;
        }
        if enabled {
            response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
    }
    changed
}

/// Radio buttons over a value; returns whether it changed.
pub fn radio_value<T: PartialEq + Copy>(
    ui: &mut Ui,
    value: &mut T,
    choice: T,
    label: impl Into<String>,
) -> bool {
    if radio(ui, *value == choice, label).clicked() && *value != choice {
        *value = choice;
        return true;
    }
    false
}

/// Announces a row of a tree (explorer, sessions panel…) as a tree item with its label, so screen
/// readers and the UI tests tell tree rows from buttons. Built lazily, like [`name_combo`].
pub fn tree_item(response: &egui::Response, label: &str) {
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TreeItem, true, label));
}

/// Gives a drop-down its accessible name (what a screen reader announces before the value):
/// a `ComboBox` built with `from_id_salt` has none of its own. The `WidgetInfo` is built lazily,
/// only when accessibility output is being collected, so this costs nothing per frame otherwise.
pub fn name_combo(response: &egui::Response, name: &str) {
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, response.enabled(), name));
}

/// Gives a text or number field the accessible name of the label drawn beside it (a placeholder
/// is not read reliably). The name is copied only while a screen reader is listening.
pub fn name_field(response: egui::Response, name: &str) -> egui::Response {
    response
        .ctx
        .accesskit_node_builder(response.id, |node| node.set_label(name));
    response
}

/// Names a control that has no label of its own (a bare check box in a list row), for screen
/// readers. `name` is built only while accessibility output is being collected.
pub fn accessible_name(response: &egui::Response, name: impl FnOnce() -> String) {
    response
        .ctx
        .accesskit_node_builder(response.id, |node| node.set_label(name()));
}

/// A drop-down over a list of choices, each shown through `text`; returns whether it changed.
/// `name` is its accessible name.
pub fn combo<T: PartialEq + Clone>(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    name: &str,
    value: &mut T,
    choices: &[T],
    width: f32,
    text: impl Fn(&T) -> String,
) -> bool {
    let mut changed = false;
    let r = egui::ComboBox::from_id_salt(id)
        .width(width)
        .selected_text(text(value))
        .show_ui(ui, |ui| {
            for choice in choices {
                if ui.selectable_label(choice == value, text(choice)).clicked() && choice != value {
                    *value = choice.clone();
                    changed = true;
                }
            }
        });
    name_combo(&r.response, name);
    changed
}

/// A combo box over text the user can also type (`ComboBox IsEditable`): a text field with a
/// drop-down of suggestions beside it. Returns whether the text changed. `name` is the
/// accessible name of the drop-down.
pub fn editable_combo(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug + Copy,
    name: &str,
    text: &mut String,
    choices: &[String],
    width: f32,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let r = crate::widgets::name_field(
            ui.add(
                egui::TextEdit::singleline(text)
                    .desired_width((width - 22.0).max(40.0))
                    .margin(Margin::symmetric(6, 3)),
            ),
            name,
        );
        changed |= r.changed();
        let c = egui::ComboBox::from_id_salt(id)
            .width(0.0)
            .selected_text("")
            .show_ui(ui, |ui| {
                ui.set_min_width(width);
                for choice in choices {
                    if ui.selectable_label(choice == text, choice).clicked() && choice != text {
                        *text = choice.clone();
                        changed = true;
                    }
                }
            });
        name_combo(&c.response, name);
    });
    changed
}

/// A field label above its control, with the error under it when there is one
/// (label, control, hint or error).
pub fn field<R>(
    ui: &mut Ui,
    label: impl Into<String>,
    error: Option<&str>,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let p = Palette::of(ui.ctx());
    ui.label(RichText::new(label.into()).size(12.0).color(p.muted));
    let r = add(ui);
    if let Some(e) = error {
        field_error(ui, e);
    }
    ui.add_space(4.0);
    r
}

/// The coloured edge along the left side of a rounded card, and its border on top.
///
/// The edge is the card's own rounded shape filled with `accent` and clipped to the leftmost
/// `edge_width` points, so it follows the left corners exactly; the border is stroked with the
/// same radius afterwards, covering the seam. Returns `(edge, edge_clip, border)`.
pub fn accent_edge_shapes(
    card: egui::Rect,
    radius: u8,
    edge_width: f32,
    accent: egui::Color32,
    border: egui::Stroke,
) -> (egui::epaint::RectShape, egui::Rect, egui::epaint::RectShape) {
    let corners = egui::CornerRadius::same(radius);
    let edge = egui::epaint::RectShape::filled(card, corners, accent);
    let clip = egui::Rect::from_min_max(
        card.min,
        egui::pos2(card.left() + edge_width, card.bottom()),
    );
    let outline = egui::epaint::RectShape::stroke(card, corners, border, egui::StrokeKind::Inside);
    (edge, clip, outline)
}

/// Paints [`accent_edge_shapes`] with `painter`.
pub fn paint_accent_edge(
    painter: &egui::Painter,
    card: egui::Rect,
    radius: u8,
    edge_width: f32,
    accent: egui::Color32,
    border: egui::Stroke,
) {
    let (edge, clip, outline) = accent_edge_shapes(card, radius, edge_width, accent, border);
    painter
        .with_clip_rect(clip.intersect(painter.clip_rect()))
        .add(edge);
    painter.add(outline);
}

// ---- a name and its annotation on one line -------------------------------------------------------

/// The space kept between a name and the annotation right-aligned after it.
pub const ANNOTATION_GAP: f32 = 8.0;
/// The narrowest a name is squeezed to before its annotation is dropped instead.
pub const MIN_NAME_WIDTH: f32 = 48.0;

/// How a name and a quieter annotation (a column's type, a count) share one line of `available`
/// width: the width the name may take, and whether the annotation is drawn. They never overlap:
/// the name keeps its full width when both fit, is cut short to make room for the annotation
/// while it keeps at least [`MIN_NAME_WIDTH`], and otherwise takes the whole line alone.
pub fn share_line(available: f32, name: f32, annotation: f32) -> (f32, bool) {
    if name + ANNOTATION_GAP + annotation <= available {
        (name, true)
    } else if available - annotation - ANNOTATION_GAP >= MIN_NAME_WIDTH {
        (available - annotation - ANNOTATION_GAP, true)
    } else {
        (available.max(0.0), false)
    }
}

/// Lays `text` out on one line no wider than `max_width`, ending in "…" when it is longer.
pub fn elided(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping {
        max_width: max_width.max(1.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    painter.layout_job(job)
}

/// One line of a painted row: `name` from `left`, `annotation` right-aligned at `right`, both
/// centred on `y`, shared by [`share_line`] so the annotation never covers the name.
#[allow(clippy::too_many_arguments)]
pub fn paint_name_and_annotation(
    painter: &egui::Painter,
    left: f32,
    right: f32,
    y: f32,
    name: &str,
    name_font: FontId,
    name_color: Color32,
    annotation: &str,
    annotation_font: FontId,
    annotation_color: Color32,
) {
    let note = painter.layout_no_wrap(annotation.to_owned(), annotation_font, annotation_color);
    let full = painter.layout_no_wrap(name.to_owned(), name_font.clone(), name_color);
    let (width, show_note) = share_line(right - left, full.size().x, note.size().x);
    let galley = if full.size().x <= width {
        full
    } else {
        elided(painter, name, name_font, name_color, width)
    };
    painter.galley(
        Pos2::new(left, y - galley.size().y / 2.0),
        galley,
        name_color,
    );
    if show_note && !annotation.is_empty() {
        painter.galley(
            Pos2::new(right - note.size().x, y - note.size().y / 2.0),
            note,
            annotation_color,
        );
    }
}

#[cfg(test)]
mod share_line_tests {
    use super::*;

    #[test]
    fn both_fit_untouched() {
        assert_eq!(share_line(200.0, 80.0, 50.0), (80.0, true));
    }

    #[test]
    fn the_name_is_cut_to_make_room() {
        assert_eq!(share_line(150.0, 140.0, 50.0), (92.0, true));
    }

    #[test]
    fn the_annotation_goes_before_the_name_gets_too_narrow() {
        assert_eq!(share_line(90.0, 140.0, 50.0), (90.0, false));
    }
}
