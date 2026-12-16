//! The shell's own controls: the filled buttons (Run, a dialog's confirm), icon buttons, cards,
//! toolbars, badges, rows and choice controls, all painted from the design system's role tokens
//! in [`crate::theme`].

use crate::theme::{self, Palette, font};
use egui::{
    Align2, Color32, CornerRadius, FontId, Frame, Margin, Pos2, Rect, Response, RichText, Sense,
    Stroke, StrokeKind, Ui, Vec2, Widget, WidgetText,
};

/// The keyboard focus ring: 2 px, 1 px away from the control.
pub fn focus_ring(ui: &Ui, rect: Rect, radius: u8) {
    let p = Palette::of(ui.ctx());
    ui.painter().rect_stroke(
        rect.expand(1.0),
        CornerRadius::same(radius.saturating_add(1)),
        Stroke::new(theme::STROKE_FOCUS, p.focus_ring),
        StrokeKind::Outside,
    );
}

/// The play triangle of the Run button, painted filled (the only filled icon of the interface).
pub fn paint_run_glyph(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let h = size * 0.62;
    let w = h * 0.88;
    let points = vec![
        Pos2::new(center.x - w * 0.42, center.y - h * 0.5),
        Pos2::new(center.x + w * 0.58, center.y),
        Pos2::new(center.x - w * 0.42, center.y + h * 0.5),
    ];
    painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
}

/// What a filled button is for, which decides its fill: the design system allows one filled
/// colour per view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Emphasis {
    /// A dialog's confirm (Connect, Save, Apply): `brand_fill` with `on_brand` text.
    Primary,
    /// Run and its variants: `run` with `on_run` text and the filled play glyph.
    Run,
}

/// The arrow attached to the right of a Run button: a menu named `name` with the other ways to
/// run. Draw it right after an [`AccentButton::joined`], with no more than a hairline between.
pub fn run_menu(ui: &mut Ui, name: &str, enabled: bool, add: impl FnOnce(&mut Ui)) {
    let p = Palette::of(ui.ctx());
    let size = Vec2::new(22.0, theme::CONTROL_HEIGHT);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, name));
    let mut radius = CornerRadius::same(theme::RADIUS_SM);
    (radius.nw, radius.sw) = (0, 0);
    let ink = if enabled {
        let lit = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response))
            || response.hovered();
        let fill = if lit { p.run_hover } else { p.run };
        ui.painter().rect_filled(rect, radius, fill);
        p.on_run
    } else {
        let edge = Stroke::new(theme::STROKE_HAIRLINE, p.border);
        ui.painter()
            .rect_stroke(rect, radius, edge, StrokeKind::Inside);
        p.ink_disabled
    };
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        egui_phosphor::regular::CARET_DOWN,
        FontId::proportional(12.0),
        ink,
    );
    let response = response.on_hover_text(name);
    if enabled {
        egui::Popup::menu(&response).show(add);
    }
}

/// The one filled button of a view: a dialog's confirm or, with [`AccentButton::run`], Run.
pub struct AccentButton<'a> {
    icon: Option<&'a str>,
    text: String,
    enabled: bool,
    min_width: f32,
    emphasis: Emphasis,
    /// Its right side is straight: a [`run_menu`] is attached to it.
    joined: bool,
}

impl<'a> AccentButton<'a> {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            icon: None,
            text: text.into(),
            enabled: true,
            min_width: 0.0,
            emphasis: Emphasis::Primary,
            joined: false,
        }
    }
    /// For a button followed by its [`run_menu`].
    pub fn joined(mut self) -> Self {
        self.joined = true;
        self
    }
    pub fn icon(mut self, icon: &'a str) -> Self {
        self.icon = Some(icon);
        self
    }
    /// Run (and Run selection, Run script…): the orange fill and the filled play glyph, which
    /// replaces any icon given.
    pub fn run(mut self) -> Self {
        self.emphasis = Emphasis::Run;
        self.icon = None;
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
        let run = self.emphasis == Emphasis::Run;
        let font = if run {
            FontId::new(12.0, theme::semibold_family())
        } else {
            font::label()
        };
        let label = match (run, self.icon) {
            (false, Some(icon)) => format!("{icon}  {}", self.text),
            _ => self.text.clone(),
        };
        // PLACEHOLDER: the text takes the colour given when it is painted.
        let galley = ui
            .painter()
            .layout_no_wrap(label, font, Color32::PLACEHOLDER);
        let glyph = if run {
            theme::ICON_SIZE + theme::SPACE_1
        } else {
            0.0
        };
        let size = Vec2::new(
            (galley.size().x + glyph + 2.0 * theme::SPACE_3).max(self.min_width),
            theme::CONTROL_HEIGHT,
        );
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
            let mut radius = CornerRadius::same(theme::RADIUS_SM);
            if self.joined {
                (radius.ne, radius.se) = (0, 0);
            }
            let painter = ui.painter();
            let fg = if !self.enabled {
                // Disabled: no fill, the outline and the disabled ink.
                painter.rect_stroke(
                    rect,
                    radius,
                    Stroke::new(theme::STROKE_HAIRLINE, p.border),
                    StrokeKind::Inside,
                );
                p.ink_disabled
            } else if run {
                painter.rect_filled(rect, radius, theme::lerp_color(p.run, p.run_hover, hovered));
                p.on_run
            } else {
                let lit = theme::lerp_color(p.brand_fill, p.brand_ink, 0.25);
                painter.rect_filled(rect, radius, theme::lerp_color(p.brand_fill, lit, hovered));
                p.on_brand
            };
            let left = rect.center().x - (galley.size().x + glyph) * 0.5;
            if run {
                paint_run_glyph(
                    painter,
                    Pos2::new(left + theme::ICON_SIZE * 0.5, rect.center().y),
                    theme::ICON_SIZE,
                    fg,
                );
            }
            let text_pos = Pos2::new(left + glyph, rect.center().y - galley.size().y * 0.5);
            painter.galley(text_pos, galley, fg);
            if response.has_focus() {
                focus_ring(ui, rect, theme::RADIUS_SM);
            }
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
    ui.add(egui::Button::new(label).min_size(Vec2::new(0.0, theme::CONTROL_HEIGHT)))
}

/// A plain button that can be disabled.
pub fn button_enabled(ui: &mut Ui, enabled: bool, icon: Option<&str>, text: &str) -> Response {
    let label = match icon {
        Some(i) => format!("{i}  {text}"),
        None => text.to_string(),
    };
    ui.add_enabled(
        enabled,
        egui::Button::new(label).min_size(Vec2::new(0.0, theme::CONTROL_HEIGHT)),
    )
}

/// How an icon button is drawn at rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IconStyle {
    /// Ghost: no chrome until the pointer is over it.
    Ghost,
    /// Loses data (Stop, Delete, Rollback): `danger` on its soft fill when hovered, never a
    /// solid red.
    Danger,
    /// The characteristic, non-primary action (Explain plan): outlined in `brand_ink`.
    Brand,
}

/// `Button.Icon`: the icon carries the meaning, so the chrome stays out of the way until the
/// pointer is over it. Icons are `ink_muted` at rest and `ink` on hover, unless the button is
/// given a role colour. Every icon button takes a tooltip.
pub struct IconButton<'a> {
    icon: &'a str,
    tooltip: String,
    style: IconStyle,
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
            style: IconStyle::Ghost,
            enabled: true,
            selected: false,
            color: None,
            size: Vec2::splat(theme::CONTROL_HEIGHT),
        }
    }
    pub fn danger(mut self) -> Self {
        self.style = IconStyle::Danger;
        self
    }
    /// Outlined in the brand violet: the view's characteristic action (Explain plan).
    pub fn brand(mut self) -> Self {
        self.style = IconStyle::Brand;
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
            let radius = CornerRadius::same(theme::RADIUS_SM);
            let painter = ui.painter();
            let rest = match self.style {
                IconStyle::Brand => p.brand_ink,
                _ => self.color.unwrap_or(p.ink_muted),
            };
            if self.style == IconStyle::Brand {
                let stroke = if self.enabled { p.brand_ink } else { p.border };
                painter.rect_stroke(
                    rect,
                    radius,
                    Stroke::new(theme::STROKE_HAIRLINE, stroke),
                    StrokeKind::Inside,
                );
            }
            let mut fg = rest;
            if lit > 0.0 {
                let danger = self.style == IconStyle::Danger && hovered;
                let fill = if danger {
                    p.danger_soft
                } else if self.selected {
                    p.accent_soft
                } else {
                    p.surface_hover
                };
                // Fades in on hover and out on leave.
                painter.rect_filled(rect, radius, fill.gamma_multiply(lit));
                fg = if danger {
                    p.danger
                } else if self.selected {
                    p.accent
                } else if self.color.is_none() && self.style == IconStyle::Ghost {
                    theme::lerp_color(rest, p.ink, lit)
                } else {
                    rest
                };
            }
            if !self.enabled {
                fg = p.ink_disabled;
            }
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                self.icon,
                FontId::proportional(theme::ICON_SIZE),
                fg,
            );
            if response.has_focus() {
                focus_ring(ui, rect, theme::RADIUS_SM);
            }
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

/// `Border.Card`: the raised surface everything grouped sits on (no shadow: only what floats
/// has one).
pub fn card_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.surface_raised)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(theme::RADIUS_MD))
        .inner_margin(Margin::same(12))
}

/// `Border.Toolbar`: one row above an editor, a grid or a diagram, on the panel surface; with
/// its 28 px controls it is the design system's 40 px toolbar.
pub fn toolbar_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.surface)
        .inner_margin(Margin::symmetric(theme::SPACE_2 as i8, 6))
}

/// A toolbar: one row, or more when the panel is too narrow for its controls (none is ever cut
/// off). Its bottom border is painted once it has been laid out. A control made of several
/// parts (a combo box) asks for its width first with [`toolbar_room`]; what belongs at the far
/// end goes through [`toolbar_end`].
pub fn toolbar(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let p = Palette::of(ui.ctx());
    let response = toolbar_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(theme::SPACE_1, theme::SPACE_1);
            add(ui);
        });
    });
    let r = response.response.rect;
    ui.painter().line_segment(
        [r.left_bottom(), r.right_bottom()],
        Stroke::new(1.0, p.border),
    );
}

/// Starts a new row of the toolbar when less than `width` is left in this one.
pub fn toolbar_room(ui: &mut Ui, width: f32) {
    if ui.available_size_before_wrap().x < width {
        ui.end_row();
    }
}

/// The controls at the far end of a toolbar: against the right edge when they fit in the row,
/// else in order on the next one. Their width is measured as they are drawn, since it changes
/// with the language.
pub fn toolbar_end(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let id = ui.scope_id().with("toolbar_end");
    let room = ui.available_size_before_wrap().x;
    if ui.data(|d| d.get_temp::<f32>(id)).is_some_and(|w| w > room) {
        ui.end_row();
        add(ui);
        return;
    }
    let layout = egui::Layout::right_to_left(egui::Align::Center);
    let width = ui.with_layout(layout, add).response.rect.width();
    ui.data_mut(|d| d.insert_temp(id, width));
    if width > room {
        // Laid out again before anything is shown.
        ui.ctx().request_discard("toolbar controls do not fit");
    }
}

/// The band behind a table's header cell, with the line that parts it from the rows; first thing
/// in the cell. It covers the gap between the columns too.
pub fn header_band(ui: &Ui) {
    let p = Palette::of(ui.ctx());
    let gap = ui.spacing().item_spacing.x * 0.5;
    let rect = ui.max_rect().expand2(Vec2::new(gap, 0.0));
    let clip = ui.clip_rect().expand2(Vec2::new(gap, 0.0));
    let painter = ui.painter().with_clip_rect(clip);
    painter.rect_filled(rect, CornerRadius::ZERO, p.grid_header);
    painter.line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(1.0, p.grid_header_line),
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
    ui.label(RichText::new(text.into()).font(font::heading()))
}

/// `TextBlock.Overline`: a panel's header (EXPLORER, PROPERTIES), 11/600 upper case in
/// `ink_muted`, the only upper-case text of the interface. The caller passes the sentence-case
/// label; it is upper-cased only where it is painted, so translations keep one spelling and
/// screen readers hear the words, not letters.
pub fn overline(ui: &mut Ui, text: &str) -> Response {
    let p = Palette::of(ui.ctx());
    let mut job = egui::text::LayoutJob::single_section(
        text.to_uppercase(),
        egui::TextFormat {
            font_id: font::overline(),
            extra_letter_spacing: 0.66,
            color: p.ink_muted,
            ..Default::default()
        },
    );
    job.wrap.max_width = f32::INFINITY;
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, p.ink_muted);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text));
    response
}

/// `TextBlock.FieldHint`: quieter than the label, always there.
pub fn hint(ui: &mut Ui, text: impl Into<String>) -> Response {
    let p = Palette::of(ui.ctx());
    ui.add(
        egui::Label::new(
            RichText::new(text.into())
                .font(font::caption())
                .color(p.ink_muted),
        )
        .wrap(),
    )
}

/// Outlines a field whose value is not valid in the danger colour, over its own frame.
pub fn invalid_outline(ui: &Ui, field: &Response) {
    let p = Palette::of(ui.ctx());
    ui.painter().rect_stroke(
        field.rect,
        CornerRadius::same(theme::RADIUS_SM),
        egui::Stroke::new(theme::STROKE_HAIRLINE, p.danger),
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
        ui.add(egui::Label::new(RichText::new(text).color(p.ink_muted)).wrap());
    });
}

/// A small pill: environment, read-only, unread count. `fill` is the soft fill of `fg`'s role.
pub fn badge(ui: &mut Ui, text: &str, fill: Color32, fg: Color32) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), badge_font(), fg);
    let size = Vec2::new(galley.size().x + 2.0 * theme::SPACE_2, 18.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(theme::RADIUS_PILL), fill);
    ui.painter()
        .galley(rect.center() - galley.size() * 0.5, galley, fg);
    response
}

/// Captions of badges: 11 px, medium.
fn badge_font() -> FontId {
    FontId::new(11.0, theme::medium_family())
}

/// `StatusBadge`: a state said in words, with a dot in the state's colour on its soft fill
/// (connected, warning, error, information). The colour never speaks alone.
pub fn soft_badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let p = Palette::of(ui.ctx());
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), badge_font(), color);
    let dot = 6.0;
    let size = Vec2::new(
        galley.size().x + dot + theme::SPACE_1 + 2.0 * theme::SPACE_2,
        20.0,
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(theme::RADIUS_PILL), p.soft(color));
    let center = Pos2::new(rect.left() + theme::SPACE_2 + dot * 0.5, rect.center().y);
    painter.circle_filled(center, dot * 0.5, color);
    let text_pos = Pos2::new(
        center.x + dot * 0.5 + theme::SPACE_1,
        rect.center().y - galley.size().y * 0.5,
    );
    painter.galley(text_pos, galley, color);
    response
}

/// A key combination set apart from the words describing it (`TextBlock.Shortcut`).
pub fn shortcut_text(text: &str) -> RichText {
    RichText::new(text).font(font::code_small())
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
        p.surface_hover,
    );
    crate::motion::fill(
        ctx,
        response.id.with("selected"),
        selected,
        hover,
        p.surface_active,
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
        .rect_filled(rect, CornerRadius::same(theme::RADIUS_SM), fill);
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

/// `RadioButton`: an outlined circle that fills with the accent and carries an `on_accent` dot
/// when chosen. egui's own radio paints its dot in the text colour over the button fill, which in
/// this palette all but disappears, so the choice could not be told from the others.
pub fn radio(ui: &mut Ui, selected: bool, label: impl Into<String>) -> Response {
    let p = Palette::of(ui.ctx());
    let label = label.into();
    let font = font::body();
    let enabled = ui.is_enabled();
    let galley = ui.painter().layout_no_wrap(label, font, p.ink);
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
            ui.painter()
                .circle_filled(center, diameter / 5.0, p.on_accent.gamma_multiply(alpha));
        } else {
            ui.painter().circle(
                center,
                diameter / 2.0 - 0.5,
                if hovered {
                    p.surface_hover
                } else {
                    p.surface_sunken
                },
                Stroke::new(1.0, if hovered { p.accent } else { p.border_strong }),
            );
        }
        let text_pos = Pos2::new(
            rect.left() + diameter + 8.0,
            rect.center().y - galley.size().y / 2.0,
        );
        ui.painter()
            .galley(text_pos, galley, p.ink.gamma_multiply(alpha));
    }
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// A segmented control: a few exclusive choices drawn as one rounded track whose chosen segment
/// is raised (`surface_active`, `ink`) over the sunken track. Announced as a group of radio buttons, each named by its label.
/// Returns whether the value changed.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, choices: &[(T, &str)]) -> bool {
    let p = Palette::of(ui.ctx());
    let font = font::label();
    let (pad, height, inset) = (theme::SPACE_3, theme::CONTROL_HEIGHT, theme::SPACE_HALF);
    let widths: f32 = choices
        .iter()
        .map(|(_, label)| {
            ui.painter()
                .layout_no_wrap(label.to_string(), font.clone(), p.ink)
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
        CornerRadius::same(theme::RADIUS_SM),
        p.surface_sunken,
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
    let mut changed = false;
    let mut x = rect.left() + inset;
    for (i, (choice, label)) in choices.iter().enumerate() {
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_string(), font.clone(), p.ink);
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
            (p.surface_active, p.ink)
        } else if response.hovered() && enabled {
            (p.surface_hover, p.ink)
        } else {
            (Color32::TRANSPARENT, p.ink_muted)
        };
        ui.painter().rect_filled(
            segment,
            CornerRadius::same(theme::RADIUS_XS),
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

/// The status dot of a connection: filled green while it is open, an empty grey ring while it
/// is not. The environment never colours it (it has its band and its badge), so a development
/// connection, green itself, never looks open when it is not.
pub fn connection_dot(painter: &egui::Painter, center: egui::Pos2, radius: f32, open: bool) {
    let p = crate::theme::Palette::of(painter.ctx());
    if open {
        painter.circle_filled(center, radius, p.success);
    } else {
        painter.circle_stroke(center, radius - 0.75, egui::Stroke::new(1.5, p.ink_faint));
    }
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
    ui.label(
        RichText::new(label.into())
            .font(font::label())
            .color(p.ink_muted),
    );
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
