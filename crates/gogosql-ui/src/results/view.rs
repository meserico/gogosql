//! How the results area is drawn: in tabs, one result at a time, or stacked, every result one under
//! the other with a single scroll bar. Both show the same results; a button in the area (and a
//! preference) switches.

use super::grid::GridEvent;
use super::{PaneEvent, ResultContent, ResultTab, ResultsPane, cards, grids};
use crate::i18n::t;
use crate::icons;
use crate::state::AppState;
use crate::theme::{CONTROL_HEIGHT, Palette, ROW_HEIGHT};
use crate::widgets::{self, IconButton};
use egui::{Align, Color32, Layout, Response, RichText, Sense, Ui, UiBuilder, Vec2};

/// The line above each stacked result: its title, Pin and Close.
const HEADER: f32 = CONTROL_HEIGHT + 8.0;
/// The space between two stacked results.
const GAP: f32 = 10.0;

/// What the headers asked for, done once they are drawn.
#[derive(Default)]
struct Asked {
    close: Option<u64>,
    compare: Option<(u64, u64)>,
}

impl ResultContent {
    /// The height the result needs when stacked, at most most of the `view`: a long one scrolls
    /// inside, so the next is always within reach.
    fn stacked_height(&mut self, view: f32, spacing: f32) -> f32 {
        let most = (view * 0.75).max(220.0);
        let wanted = match self {
            Self::Grid(grid) => grid.natural_height().unwrap_or(most),
            Self::Affected { .. } | Self::SchemaChange { .. } => 200.0,
            Self::Messages { messages, .. } => 190.0 + messages.len().min(100) as f32 * 20.0,
            Self::Error { .. } => 320.0,
            Self::Script(log) => {
                let lines = log.len().min(1000) as f32;
                CONTROL_HEIGHT + 24.0 + lines * (ROW_HEIGHT + 6.0 + spacing)
            }
            Self::Plan(_) | Self::Text { .. } | Self::Statistics(_) | Self::Compare(_) => most,
        };
        wanted.min(most)
    }
}

/// The caption of a result with its Pin and Close; returns the caption, and whether the result
/// was clicked and closed. `fill` is its background, `wide` gives it the whole line.
fn header(
    ui: &mut Ui,
    tab: &mut ResultTab,
    selected: bool,
    fill: Color32,
    wide: bool,
) -> (Response, bool, bool) {
    let p = Palette::of(ui.ctx());
    let mut closed = false;
    let corner = if wide { 0 } else { 8 };
    let frame = egui::Frame::new()
        .fill(fill)
        .corner_radius(egui::CornerRadius {
            nw: corner,
            ne: corner,
            sw: 0,
            se: 0,
        })
        .inner_margin(egui::Margin {
            left: 10,
            right: 4,
            top: 4,
            bottom: 4,
        });
    // The header's own click sense is registered before its buttons (the scope senses its
    // background), so Pin and Close stay on top: a sense added after them covered them and
    // swallowed their clicks.
    let strip = ui.scope_builder(UiBuilder::new().sense(Sense::click()), |ui| {
        frame
            .show(ui, |ui| {
                if wide {
                    ui.set_width(ui.available_width());
                }
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let color = match &tab.content {
                        ResultContent::Error { .. } => p.danger,
                        ResultContent::Script(log) if log.failed() => p.danger,
                        ResultContent::Affected { .. } | ResultContent::SchemaChange { .. } => {
                            p.success
                        }
                        _ if selected => p.ink,
                        _ => p.ink_muted,
                    };
                    let caption = format!("{}  {}", tab.icon(), tab.title());
                    let label = ui.add(
                        egui::Label::new(RichText::new(caption).color(color).size(12.5))
                            .sense(Sense::click()),
                    );
                    let (icon, tip) = if tab.pinned {
                        (icons::PIN, t("Results_Unpin"))
                    } else {
                        (icons::UNPIN, t("Results_Pin"))
                    };
                    let small = Vec2::new(20.0, 18.0);
                    let pin = IconButton::new(icon, tip).selected(tab.pinned).size(small);
                    if ui.add(pin).clicked() {
                        tab.pinned = !tab.pinned;
                    }
                    closed = ui
                        .add(IconButton::new(icons::CLOSE, t("Common_Close")).size(small))
                        .clicked();
                    label
                })
                .inner
            })
            .inner
    });
    let clicked = strip.inner.clicked() || strip.response.clicked();
    (strip.inner, clicked, closed)
}

/// The two buttons that choose the view; returns the one pressed.
fn view_switch(ui: &mut Ui, stacked: bool) -> Option<bool> {
    let mut chosen = None;
    for (icon, tip, value) in [
        (egui_phosphor::regular::ROWS, "Results_ViewStacked", true),
        (egui_phosphor::regular::TABS, "Results_ViewTabs", false),
    ] {
        let button = IconButton::new(icon, t(tip)).selected(stacked == value);
        if ui.add(button).clicked() && stacked != value {
            chosen = Some(value);
        }
    }
    chosen
}

/// Draws one result and passes on what it asks.
fn content(
    ui: &mut Ui,
    state: &mut AppState,
    tab: &mut ResultTab,
    stacked: bool,
    events: &mut Vec<PaneEvent>,
) {
    match &mut tab.content {
        ResultContent::Grid(g) => {
            let asked = if stacked {
                g.show_without_toolbar(ui, state)
            } else {
                g.show(ui, state)
            };
            grid_events(tab, asked, events);
        }
        ResultContent::Affected {
            statement,
            elapsed,
            affected,
        } => cards::affected_rows(ui, statement, *elapsed, *affected),
        ResultContent::SchemaChange { statement, elapsed } => {
            cards::schema_change(ui, statement, *elapsed)
        }
        ResultContent::Messages {
            statement,
            elapsed,
            messages,
        } => cards::messages(ui, statement, *elapsed, messages),
        ResultContent::Error { statement, error } => {
            events.extend(cards::error(ui, statement, error).map(PaneEvent::Card));
        }
        ResultContent::Script(log) => events.extend(log.show(ui).map(PaneEvent::Card)),
        ResultContent::Plan(plan) => events.extend(plan.show(ui, state).map(PaneEvent::OpenSql)),
        ResultContent::Text { statement, text } => {
            text.poll(ui.ctx());
            cards::text_result(ui, statement, text);
        }
        ResultContent::Statistics(view) => view.show(ui),
        ResultContent::Compare(view) => view.show(ui, state),
    }
}

fn grid_events(tab: &ResultTab, asked: Vec<GridEvent>, events: &mut Vec<PaneEvent>) {
    let ResultContent::Grid(g) = &tab.content else {
        return;
    };
    events.extend(asked.into_iter().map(|event| match event {
        GridEvent::SaveChart(directive) => PaneEvent::SaveChart {
            statement_offset: g.result.statement.start_offset,
            statement: g.result.statement.text.clone(),
            directive,
        },
        GridEvent::OpenSql(sql) => PaneEvent::OpenSql(sql),
        event => PaneEvent::Grid { tab: tab.id, event },
    }));
}

impl ResultsPane {
    pub fn show(&mut self, ui: &mut Ui, state: &mut AppState) -> Vec<PaneEvent> {
        let mut events = Vec::new();
        if self.tabs.is_empty() {
            widgets::placeholder(ui, t("Results_Empty"));
            return events;
        }
        if self.find_tab(self.selected).is_none() {
            self.selected = self.tabs.first().map(|t| t.id);
        }
        let stacked = state.settings.ext.stack_results;
        let mut asked = Asked::default();
        if let Some(stack) = self.top_line(ui, stacked, &mut asked) {
            // The result in front stays in sight.
            self.scroll_to = self.selected;
            events.push(PaneEvent::Stack(stack));
        }
        if stacked {
            self.stack(ui, state, &mut asked, &mut events);
        } else if let Some(tab) = self.find_tab(self.selected) {
            content(ui, state, tab, false, &mut events);
        }
        if let Some((a, b)) = asked.compare {
            self.compare(a, b);
        }
        if let Some(id) = asked.close {
            self.close(id, state);
        }
        events
    }

    fn find_tab(&mut self, id: Option<u64>) -> Option<&mut ResultTab> {
        self.tabs.iter_mut().find(|t| Some(t.id) == id)
    }

    /// The line on top: the tabs (stacked, the name of the grid the toolbar acts on), and at
    /// its end the switch between the two views.
    fn top_line(&mut self, ui: &mut Ui, stacked: bool, asked: &mut Asked) -> Option<bool> {
        let p = Palette::of(ui.ctx());
        let mut chosen = None;
        egui::Frame::new()
            .fill(p.bg)
            .inner_margin(egui::Margin {
                left: 6,
                right: 6,
                top: 4,
                bottom: 0,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        chosen = view_switch(ui, stacked);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            if stacked {
                                self.choose_tool_grid();
                                if let Some(tab) = self.find_tab(self.tool_grid) {
                                    let caption = format!("{}  {}", tab.icon(), tab.title());
                                    ui.add_space(6.0);
                                    ui.label(RichText::new(caption).color(p.ink).size(12.5));
                                }
                            } else {
                                self.strip(ui, asked);
                            }
                        });
                    });
                });
            });
        chosen
    }

    fn strip(&mut self, ui: &mut Ui, asked: &mut Asked) {
        let p = Palette::of(ui.ctx());
        egui::ScrollArea::horizontal()
            .id_salt(self.id.with("strip"))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for index in 0..self.tabs.len() {
                        let selected = Some(self.tabs[index].id) == self.selected;
                        let fill = if selected {
                            p.surface
                        } else {
                            Color32::TRANSPARENT
                        };
                        self.header_of(ui, index, fill, false, asked);
                    }
                });
            });
    }

    /// The header of the result at `index`, with the comparison menu of a grid.
    fn header_of(
        &mut self,
        ui: &mut Ui,
        index: usize,
        fill: Color32,
        wide: bool,
        asked: &mut Asked,
    ) {
        let tab = &mut self.tabs[index];
        let this = tab.id;
        let selected = Some(this) == self.selected;
        let (caption, clicked, closed) = header(ui, tab, selected, fill, wide);
        if clicked {
            self.selected = Some(this);
        }
        if closed {
            asked.close = Some(this);
        }
        if !matches!(tab.content, ResultContent::Grid(_)) {
            return;
        }
        // The other grids' titles are only written while the menu is open, never on every frame.
        let tabs = &self.tabs;
        caption.context_menu(|ui| {
            let p = Palette::of(ui.ctx());
            ui.label(
                RichText::new(t("Compare_With"))
                    .color(p.ink_muted)
                    .size(12.0),
            );
            let mut others = grids(tabs).filter(|(id, _)| *id != this).peekable();
            if others.peek().is_none() {
                ui.label(t("Compare_NoOther"));
            }
            for (id, title) in others {
                if ui.button(title).clicked() {
                    asked.compare = Some((this, id));
                    ui.close();
                }
            }
        });
    }

    /// The toolbar follows the grid selected last, so selecting a message does not take it away
    /// (and move everything under the pointer).
    fn choose_tool_grid(&mut self) {
        let is_grid = |id: Option<u64>| {
            self.tabs
                .iter()
                .find(|t| Some(t.id) == id && matches!(t.content, ResultContent::Grid(_)))
                .map(|t| t.id)
        };
        self.tool_grid = is_grid(self.selected)
            .or_else(|| is_grid(self.tool_grid))
            .or_else(|| grids(&self.tabs).next().map(|(id, _)| id));
    }

    /// Every result one under the other, each as tall as it needs. Only the ones in view are
    /// drawn.
    fn stack(
        &mut self,
        ui: &mut Ui,
        state: &mut AppState,
        asked: &mut Asked,
        events: &mut Vec<PaneEvent>,
    ) {
        let p = Palette::of(ui.ctx());
        if let Some(tab) = self.find_tab(self.tool_grid)
            && let ResultContent::Grid(grid) = &mut tab.content
        {
            let mut from_toolbar = Vec::new();
            grid.toolbar(ui, &mut from_toolbar);
            grid_events(tab, from_toolbar, events);
        }
        let view = ui.available_height();
        let spacing = ui.spacing().item_spacing.y;
        // The bar beside the results is always there, with its own room: it says how much more
        // there is. The results keep the usual ones.
        let usual = ui.style().clone();
        ui.spacing_mut().scroll.floating = false;
        ui.spacing_mut().scroll.bar_width = 10.0;
        ui.visuals_mut().widgets.inactive.fg_stroke.color = p.ink_faint;
        let mut area = egui::ScrollArea::vertical()
            .id_salt(self.id.with("stack"))
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.to_top) {
            area = area.vertical_scroll_offset(0.0);
        }
        let scroll_to = self.scroll_to.take();
        area.show(ui, |ui| {
            ui.set_style(usual.clone());
            ui.spacing_mut().item_spacing.y = 0.0;
            let alone = self.tabs.len() == 1;
            for index in 0..self.tabs.len() {
                let tab = &mut self.tabs[index];
                let id = tab.id;
                let height = if alone {
                    view
                } else {
                    HEADER + tab.content.stacked_height(view - HEADER, spacing)
                };
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
                ui.add_space(GAP);
                if scroll_to == Some(id) {
                    ui.scroll_to_rect(rect, Some(Align::TOP));
                }
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                // A press anywhere in a result selects it: the toolbar and the status bar follow.
                if ui.rect_contains_pointer(rect) && ui.input(|i| i.pointer.any_pressed()) {
                    self.selected = Some(id);
                }
                let selected = self.selected == Some(id);
                let block = UiBuilder::new().id_salt(("result", id)).max_rect(rect);
                ui.scope_builder(block, |ui| {
                    ui.set_clip_rect(ui.clip_rect().intersect(rect));
                    self.header_of(ui, index, p.surface_raised, true, asked);
                    let edge = if selected { p.accent } else { p.border };
                    ui.painter().hline(
                        rect.x_range(),
                        rect.top() + 0.5,
                        egui::Stroke::new(1.0, edge),
                    );
                    ui.spacing_mut().item_spacing.y = spacing;
                    content(ui, state, &mut self.tabs[index], true, events);
                });
            }
        });
        ui.set_style(usual);
    }

    /// Closes a result. One with unapplied edits stays: the edits are the user's, so only Apply
    /// and Revert decide on them.
    fn close(&mut self, id: u64, state: &mut AppState) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        if matches!(&tab.content, ResultContent::Grid(g) if g.pending_count() > 0) {
            state.notify_simple(
                gogosql_abstractions::NotificationSeverity::Warning,
                "Grid_DiscardTitle",
                Some("Results_CloseHasEdits"),
                &[],
            );
            return;
        }
        tab.close_cursor(state);
        self.tabs.retain(|t| t.id != id);
        if self.selected == Some(id) {
            self.selected = self.tabs.last().map(|t| t.id);
        }
    }
}
