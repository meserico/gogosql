//! The work sessions page: the start screen, always shown when GoGoSql opens with the last
//! session's card already selected (Enter or a click opens it), and the place every session is
//! managed from, drawn over the main area. One card per session (colour, name, counts,
//! connections, when it was last used) and a "New session" card.
//!
//! **State** (GoF): the page is in one of a few modes per card (showing, renaming, confirming a
//! deletion) and for the "New session" card (closed, creating); each draws differently.

use crate::color_picker::{self, ColorPicker};
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton, IconButton};
use crate::workspace::keyboard::named;
use crate::workspace::sessions_view::{SessionSummary, SessionsView};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{Align, CornerRadius, Layout, RichText, Sense, Stroke, Ui, UiBuilder, Vec2};
use egui_phosphor::regular as ph;

const CARD: Vec2 = Vec2::new(280.0, 150.0);
/// The space between a card's border and what it holds.
const CARD_PADDING: f32 = 14.0;

#[derive(Default)]
pub struct SessionsPage {
    /// The session whose name is being edited, and the text typed.
    renaming: Option<(uuid::Uuid, String)>,
    confirm_delete: Option<uuid::Uuid>,
    /// The "New session" card is open: the name typed, the colour chosen and the session
    /// whose connections it copies (none: it starts empty).
    creating: Option<(String, Option<theme::SessionColor>, Option<uuid::Uuid>)>,
    /// The colour picker opened from the "New session" card's custom swatch.
    picker: Option<ColorPicker>,
    /// Focus to put on the text field opened this frame.
    focus_field: bool,
    /// The active session's card still has to take the keyboard focus (once, when the page
    /// opens), so Enter opens the last session.
    preselect: bool,
    /// The keyboard has moved through the cards: only then is the focus ring drawn, so the
    /// preselected card does not open with a second outline around it.
    keyboard: bool,
}

impl SessionsPage {
    /// The page as it opens: the active session's card selected.
    pub fn opening() -> Self {
        Self {
            preselect: true,
            ..Self::default()
        }
    }

    pub fn renaming(id: uuid::Uuid, name: String) -> Self {
        Self {
            renaming: Some((id, name)),
            focus_field: true,
            ..Default::default()
        }
    }

    pub fn deleting(id: uuid::Uuid) -> Self {
        Self {
            confirm_delete: Some(id),
            ..Default::default()
        }
    }

    pub fn creating() -> Self {
        Self {
            creating: Some((String::new(), None, None)),
            focus_field: true,
            ..Default::default()
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState, view: &SessionsView, loaded: bool) {
        let p = Palette::of(ui.ctx());
        ui.painter()
            .rect_filled(ui.max_rect(), CornerRadius::ZERO, p.surface_sunken);
        if ui.input(|i| {
            [
                egui::Key::Tab,
                egui::Key::ArrowLeft,
                egui::Key::ArrowRight,
                egui::Key::ArrowUp,
                egui::Key::ArrowDown,
            ]
            .iter()
            .any(|k| i.key_pressed(*k))
        }) {
            self.keyboard = true;
        }
        // Escape closes the innermost open mode: a pending deletion is cancelled before the
        // page itself is left (renaming and creating handle Escape in their own fields).
        if self.renaming.is_none()
            && self.creating.is_none()
            && (self.confirm_delete.is_some() || loaded)
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            && self.confirm_delete.take().is_none()
        {
            state.send(wb(W::HideWorkSessions));
        }
        egui::ScrollArea::vertical()
            .id_salt("sessions_page")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(40, 32))
                    .show(ui, |ui| self.content(ui, state, view, loaded, p));
            });
    }

    fn content(
        &mut self,
        ui: &mut Ui,
        state: &mut AppState,
        view: &SessionsView,
        loaded: bool,
        p: &Palette,
    ) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(t("Sessions_PageTitle")).font(crate::theme::font::display()),
                );
                widgets::hint(ui, t("Sessions_PageHint"));
            });
            if loaded && let Some(active) = view.active() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = format!("{}  {}", ph::ARROW_LEFT, active.name);
                    let r = ui.add(egui::Button::new(label).min_size(Vec2::new(0.0, 30.0)));
                    let r = named(r, t("Sessions_Back"));
                    if r.on_hover_text(t("Sessions_Back")).clicked() {
                        state.send(wb(W::HideWorkSessions));
                    }
                });
            }
        });
        ui.add_space(20.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(16.0);
            for session in &view.sessions {
                self.card(ui, state, session, p);
            }
            self.new_card(ui, state, view, p);
        });
    }

    fn card(&mut self, ui: &mut Ui, state: &mut AppState, s: &SessionSummary, p: &Palette) {
        let color = p.session_color(s.color);
        let (rect, _) = ui.allocate_exact_size(CARD, Sense::hover());
        let editing = self.renaming.as_ref().is_some_and(|(id, _)| *id == s.id);
        let confirming = self.confirm_delete == Some(s.id);
        // The whole card opens the session; the widgets drawn on it take their own clicks.
        let card = ui.interact(
            rect,
            ui.scope_id().with(("session_card", s.id)),
            Sense::click(),
        );
        let label = s.name.clone();
        card.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        let painter = ui.painter_at(rect.expand(6.0));
        let radius = CornerRadius::same(theme::RADIUS_MD);
        // Hover: the fill fades and the card lifts on a soft shadow ([`crate::motion`]).
        let lift = crate::motion::toggle(
            ui.ctx(),
            card.id.with("lift"),
            card.hovered(),
            crate::motion::Speed::Quick,
        );
        // Cards have no shadow (only what floats does): hover tints the card and strengthens
        // its border.
        painter.rect_filled(
            rect,
            radius,
            crate::theme::lerp_color(p.surface_raised, p.surface_hover, lift),
        );
        // One outline: the session's colour for the current session, the plain border otherwise.
        let border = if s.active {
            Stroke::new(theme::STROKE_FOCUS, color)
        } else {
            Stroke::new(
                theme::STROKE_HAIRLINE,
                theme::lerp_color(p.border, p.border_strong, lift),
            )
        };
        painter.rect_stroke(rect, radius, border, egui::StrokeKind::Inside);
        if self.preselect && s.last {
            self.preselect = false;
            card.request_focus();
            card.scroll_to_me(None);
        }
        if self.keyboard && card.has_focus() {
            focus_ring(&painter, rect, p);
        }
        if card.clicked() && !editing && !confirming {
            state.send(wb(W::SwitchWorkSession(s.id)));
        }
        let mut inner = ui.new_child(
            UiBuilder::new()
                .max_rect(
                    rect.shrink2(Vec2::new(14.0, 12.0))
                        .translate(Vec2::new(0.0, 4.0)),
                )
                .layout(Layout::top_down(Align::Min)),
        );
        let ui = &mut inner;
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.horizontal(|ui| {
            ui.label(RichText::new("●").color(color).size(14.0));
            let mut focus = self.focus_field;
            let mut finished = false;
            if let Some((_, text)) = self.renaming.as_mut().filter(|(id, _)| *id == s.id) {
                let r = named(
                    ui.add(egui::TextEdit::singleline(text).desired_width(170.0)),
                    t("WorkSession_Rename"),
                );
                if focus {
                    r.request_focus();
                    focus = false;
                }
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    finished = true;
                } else if r.lost_focus() {
                    state.send(wb(W::RenameWorkSession(s.id, text.clone())));
                    finished = true;
                }
            }
            self.focus_field = focus;
            if finished {
                self.renaming = None;
            }
            if !editing {
                ui.add(
                    egui::Label::new(
                        RichText::new(&s.name)
                            .size(15.0)
                            .family(theme::semibold_family()),
                    )
                    .truncate(),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let more = ui.add(IconButton::new(
                    ph::DOTS_THREE_VERTICAL,
                    t("Sessions_Actions"),
                ));
                egui::Popup::menu(&more).show(|ui| {
                    self.actions(ui, state, s, p);
                });
                card.context_menu(|ui| self.actions(ui, state, s, p));
                if s.active {
                    widgets::soft_badge(ui, t("Sessions_Current"), color);
                }
            });
        });
        if confirming {
            ui.add_space(6.0);
            ui.label(
                RichText::new(tf(
                    "WorkSession_DeleteConfirm",
                    &[&s.tabs.len(), &s.saved.len()],
                ))
                .color(p.danger),
            );
            ui.horizontal(|ui| {
                if widgets::button(ui, Some(ph::TRASH), t("WorkSession_Delete")).clicked() {
                    state.send(wb(W::DeleteWorkSession(s.id, false)));
                    self.confirm_delete = None;
                }
                if widgets::button(ui, None, t("Common_Cancel")).clicked() {
                    self.confirm_delete = None;
                }
            });
            return;
        }
        ui.label(RichText::new(&s.counts).size(12.5));
        ui.add(
            egui::Label::new(
                RichText::new(format!("{}  {}", ph::DATABASE, s.connections_line))
                    .size(12.0)
                    .color(p.ink_muted),
            )
            .truncate(),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new(format!("{}  {}", ph::CLOCK, s.last_used))
                .size(12.0)
                .color(p.ink_muted),
        );
    }

    /// The actions of a session's card (its menu and its context menu).
    fn actions(&mut self, ui: &mut Ui, state: &mut AppState, s: &SessionSummary, p: &Palette) {
        if !s.active
            && ui
                .button(format!("{}  {}", ph::SWAP, t("Sessions_Open")))
                .clicked()
        {
            state.send(wb(W::SwitchWorkSession(s.id)));
            ui.close();
        }
        if ui
            .button(format!(
                "{}  {}",
                ph::PENCIL_SIMPLE,
                t("WorkSession_Rename")
            ))
            .clicked()
        {
            self.renaming = Some((s.id, s.name.clone()));
            self.focus_field = true;
            ui.close();
        }
        if ui
            .button(format!("{}  {}", ph::COPY, t("WorkSession_Duplicate")))
            .clicked()
        {
            state.send(wb(W::DuplicateWorkSession(s.id)));
            ui.close();
        }
        ui.menu_button(
            format!("{}  {}", ph::PALETTE, t("Sessions_ChangeColor")),
            |ui| {
                color_items(ui, p, s.color.palette_index(), |c| {
                    state.send(wb(W::SetWorkSessionColor(
                        s.id,
                        theme::SessionColor::Palette(c),
                    )));
                });
            },
        );
        if !s.active {
            ui.separator();
            if ui
                .button(format!("{}  {}", ph::TRASH, t("WorkSession_Delete")))
                .clicked()
            {
                self.confirm_delete = Some(s.id);
                ui.close();
            }
        }
    }

    /// The "New session" card: a button, or once opened the name and colour of the new one.
    fn new_card(&mut self, ui: &mut Ui, state: &mut AppState, view: &SessionsView, p: &Palette) {
        let radius = CornerRadius::same(theme::RADIUS_MD);
        let focus = std::mem::take(&mut self.focus_field);
        let Some((name, color, copy_from)) = self.creating.as_mut() else {
            let (rect, _) = ui.allocate_exact_size(CARD, Sense::hover());
            let r = ui.interact(rect, ui.scope_id().with("new_session_card"), Sense::click());
            let label = t("Sessions_New");
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
            let painter = ui.painter_at(rect.expand(6.0));
            painter.rect_filled(
                rect,
                radius,
                crate::motion::fill(
                    ui.ctx(),
                    r.id,
                    r.hovered(),
                    p.surface_sunken,
                    p.surface_hover,
                ),
            );
            painter.rect_stroke(
                rect,
                radius,
                Stroke::new(1.0, p.border),
                egui::StrokeKind::Inside,
            );
            if self.keyboard && r.has_focus() {
                focus_ring(&painter, rect, p);
            }
            painter.text(
                rect.center() - Vec2::new(0.0, 12.0),
                egui::Align2::CENTER_CENTER,
                ph::PLUS_CIRCLE,
                egui::FontId::proportional(28.0),
                p.accent,
            );
            painter.text(
                rect.center() + Vec2::new(0.0, 18.0),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::new(14.0, theme::semibold_family()),
                p.ink,
            );
            if r.clicked() {
                self.creating = Some((String::new(), None, None));
                self.focus_field = true;
            } else {
                self.focus_field = focus;
            }
            return;
        };
        // The open card is as tall as what it holds (never shorter than a closed card): its
        // content is laid out first, then the card is drawn behind it.
        let outer = ui;
        let top = outer.cursor().min;
        let background = outer.painter().add(egui::Shape::Noop);
        let mut inner = outer.new_child(
            UiBuilder::new()
                .max_rect(egui::Rect::from_min_size(
                    top + Vec2::splat(CARD_PADDING),
                    Vec2::new(CARD.x - 2.0 * CARD_PADDING, f32::INFINITY),
                ))
                .layout(Layout::top_down(Align::Min)),
        );
        let ui = &mut inner;
        ui.label(RichText::new(t("Sessions_New")).family(theme::semibold_family()));
        let r = named(
            ui.add(
                egui::TextEdit::singleline(name)
                    .hint_text(t("WorkSession_NewPlaceholder"))
                    .desired_width(f32::INFINITY),
            ),
            t("WorkSession_NewPlaceholder"),
        );
        if focus {
            r.request_focus();
        }
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let used = view.sessions.iter().filter_map(|s| s.color.palette_index());
        let shown = color.unwrap_or_else(|| {
            theme::SessionColor::Palette(crate::workspace::sessions_view::next_color(used))
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for c in 0..theme::SESSION_COLOR_COUNT {
                let name = t(&format!("Sessions_Color_{c}"));
                let on = shown == theme::SessionColor::Palette(c);
                let r = ui.add(
                    IconButton::new(if on { ph::RADIO_BUTTON } else { "●" }, name)
                        .color(p.session(c))
                        .selected(on)
                        .size(Vec2::new(24.0, 24.0)),
                );
                if r.clicked() {
                    *color = Some(theme::SessionColor::Palette(c));
                }
            }
            // The custom swatch: the picked colour, or a palette icon until there is one.
            let custom = match shown {
                theme::SessionColor::Custom(c) => Some(c),
                theme::SessionColor::Palette(_) => None,
            };
            let r = ui.add(
                IconButton::new(
                    if custom.is_some() {
                        ph::RADIO_BUTTON
                    } else {
                        ph::PALETTE
                    },
                    t("ColorPicker_Custom"),
                )
                .color(custom.map_or(p.ink_muted, theme::rgb))
                .selected(custom.is_some())
                .size(Vec2::new(24.0, 24.0)),
            );
            if r.clicked() {
                let start = custom.unwrap_or_else(|| {
                    let c = p.session_color(shown);
                    [c.r(), c.g(), c.b()]
                });
                self.picker = Some(ColorPicker::new(start));
            }
        });
        // Escape closing the picker must not also cancel the card.
        let picker_open = self.picker.is_some();
        let sessions: Vec<(String, [u8; 3])> = (0..theme::SESSION_COLOR_COUNT)
            .map(|c| {
                let color = p.session(c);
                (
                    t(&format!("Sessions_Color_{c}")).to_string(),
                    [color.r(), color.g(), color.b()],
                )
            })
            .collect();
        if let Some(picked) = color_picker::modal(
            ui.ctx(),
            "session_color_picker",
            state,
            &mut self.picker,
            &sessions,
        ) {
            *color = Some(theme::SessionColor::Custom(picked));
        }
        // "Copy connections from": none, or one of the sessions.
        let mut choices: Vec<Option<uuid::Uuid>> = vec![None];
        choices.extend(view.sessions.iter().map(|s| Some(s.id)));
        let session_name = |id: &Option<uuid::Uuid>| match id {
            None => t("WorkSession_CopyNone").to_string(),
            Some(id) => view
                .sessions
                .iter()
                .find(|s| s.id == *id)
                .map(|s| s.name.clone())
                .unwrap_or_default(),
        };
        // The label above its box: side by side they are wider than the card.
        ui.label(RichText::new(t("WorkSession_CopyFrom")).size(12.5));
        let width = ui.available_width();
        widgets::combo(
            ui,
            "new_session_copy_from",
            t("WorkSession_CopyFrom"),
            copy_from,
            &choices,
            width,
            session_name,
        );
        ui.add_space(4.0);
        let mut create = enter;
        let mut cancel = false;
        ui.horizontal(|ui| {
            if ui.add(AccentButton::new(t("Sessions_Create"))).clicked() {
                create = true;
            }
            if widgets::button(ui, None, t("Common_Cancel")).clicked() {
                cancel = true;
            }
        });
        let height = (ui.min_rect().height() + 2.0 * CARD_PADDING).max(CARD.y);
        let rect = egui::Rect::from_min_size(top, Vec2::new(CARD.x, height));
        outer.allocate_rect(rect, Sense::hover());
        outer.painter().set(
            background,
            egui::Shape::Vec(vec![
                egui::Shape::rect_filled(rect, radius, p.surface_raised),
                egui::Shape::rect_stroke(
                    rect,
                    radius,
                    Stroke::new(1.0, p.accent),
                    egui::StrokeKind::Inside,
                ),
            ]),
        );
        if create {
            state.send(wb(W::NewWorkSession {
                name: std::mem::take(name),
                color: Some(shown),
                copy_from: *copy_from,
            }));
            self.creating = None;
        } else if cancel || (!picker_open && ui.input(|i| i.key_pressed(egui::Key::Escape))) {
            self.creating = None;
        }
    }
}

/// The colour choices of a session (the card menu, the Sessions panel): a dot and a name each.
pub fn color_items(ui: &mut Ui, p: &Palette, current: Option<u8>, mut pick: impl FnMut(u8)) {
    for c in 0..theme::SESSION_COLOR_COUNT {
        let mut job = egui::text::LayoutJob::default();
        job.append(
            "●  ",
            0.0,
            egui::TextFormat::simple(egui::FontId::proportional(13.0), p.session(c)),
        );
        job.append(
            t(&format!("Sessions_Color_{c}")),
            0.0,
            egui::TextFormat::simple(egui::FontId::proportional(13.0), p.ink),
        );
        if ui
            .add(egui::Button::selectable(current == Some(c), job))
            .clicked()
        {
            pick(c);
            ui.close();
        }
    }
}

/// The keyboard focus ring of a card (a session's or the New session one): concentric with the
/// card's rounded corners, one rule for every card.
fn focus_ring(painter: &egui::Painter, rect: egui::Rect, p: &Palette) {
    painter.rect_stroke(
        rect.expand(3.0),
        CornerRadius::same(theme::RADIUS_MD + 3),
        Stroke::new(2.0, p.accent),
        egui::StrokeKind::Outside,
    );
}
