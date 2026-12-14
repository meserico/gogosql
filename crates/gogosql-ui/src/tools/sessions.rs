//! The Sessions panel: every work session as a tree (colour, name, the one in front marked) that
//! unfolds to its connections and tabs. A double click opens a session, or a tab in its session;
//! the context menu holds the session actions.
//!
//! **Composite** (GoF): sessions hold connections and tabs, drawn by the same row code. The rows
//! come from the published [`SessionsView`](crate::workspace::sessions_view::SessionsView), so
//! nothing is formatted or read from disk while the panel draws.

use crate::i18n::t;
use crate::state::AppState;
use crate::theme::Palette;
use crate::widgets::IconButton;
use crate::workspace::sessions_view::SessionSummary;
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{RichText, Ui};
use egui_phosphor::regular as ph;

#[derive(Default)]
pub struct SessionsTool;

impl SessionsTool {
    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        let view = crate::workspace::sessions_view::get(ui.ctx());
        ui.horizontal(|ui| {
            if ui
                .add(IconButton::new(ph::PLUS, t("Sessions_NewEllipsis")))
                .clicked()
            {
                state.send(wb(W::StartNewWorkSession));
            }
            if ui
                .add(IconButton::new(ph::SQUARES_FOUR, t("Sessions_All")))
                .clicked()
            {
                state.send(wb(W::ShowWorkSessions));
            }
        });
        ui.separator();
        egui::ScrollArea::vertical()
            .id_salt("sessions_panel")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for s in &view.sessions {
                    session_node(ui, state, s, p);
                }
            });
    }
}

fn session_node(ui: &mut Ui, state: &mut AppState, s: &SessionSummary, p: &Palette) {
    let id = ui.make_persistent_id(("sessions_panel_node", s.id));
    let mut collapsing =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, s.active);
    let header = ui.horizontal(|ui| {
        collapsing.show_toggle_button(ui, egui::collapsing_header::paint_default_icon);
        ui.label(RichText::new("●").color(p.session_color(s.color)));
        let mut text = RichText::new(&s.name);
        if s.active {
            text = text.strong();
        }
        let r = ui.add(egui::Button::selectable(s.active, text));
        crate::widgets::tree_item(&r, &s.name);
        if s.active {
            ui.label(RichText::new(ph::CHECK).color(p.accent))
                .on_hover_text(t("Sessions_Current"));
        }
        r
    });
    let r = header.inner;
    if r.clicked() {
        collapsing.toggle(ui);
    }
    if r.double_clicked() {
        state.send(wb(W::SwitchWorkSession(s.id)));
    }
    r.context_menu(|ui| {
        if !s.active && ui.button(t("Sessions_Open")).clicked() {
            state.send(wb(W::SwitchWorkSession(s.id)));
            ui.close();
        }
        if ui.button(t("Sessions_RenameEllipsis")).clicked() {
            state.send(wb(W::StartRenameWorkSession(s.id)));
            ui.close();
        }
        if ui.button(t("WorkSession_Duplicate")).clicked() {
            state.send(wb(W::DuplicateWorkSession(s.id)));
            ui.close();
        }
        ui.menu_button(t("Sessions_ChangeColor"), |ui| {
            crate::shell::sessions_page::color_items(ui, p, s.color.palette_index(), |c| {
                state.send(wb(W::SetWorkSessionColor(
                    s.id,
                    crate::theme::SessionColor::Palette(c),
                )));
            });
        });
        if !s.active {
            ui.separator();
            // Deleting asks first, on the session's card.
            if ui.button(t("Sessions_DeleteEllipsis")).clicked() {
                state.send(wb(W::ConfirmDeleteWorkSession(s.id)));
                ui.close();
            }
        }
    });
    collapsing.store(ui.ctx());
    collapsing.show_body_indented(&header.response, ui, |ui| {
        ui.label(RichText::new(&s.counts).size(11.5).color(p.ink_muted));
        for name in &s.connections {
            ui.horizontal(|ui| {
                ui.label(RichText::new(ph::DATABASE).size(12.5).color(p.ink_muted));
                ui.label(RichText::new(name).size(12.5));
            });
        }
        for tab in &s.tabs {
            let r = ui.add(egui::Button::selectable(
                false,
                RichText::new(&tab.label).size(12.5),
            ));
            crate::widgets::tree_item(&r, &tab.caption);
            if r.double_clicked() {
                state.send(wb(W::FocusWorkSessionTab(s.id, tab.tab)));
            }
        }
    });
}
