//! The Sessions panel: every work session as a tree (colour, name, the one in front marked) that
//! unfolds to its saved connections and its tabs. A double click opens a session, or a tab in its
//! session; the context menu holds the session actions. A connection is moved to another session
//! by dragging it onto that session, or from its own context menu.
//!
//! **Composite** (GoF): sessions hold connections and tabs, drawn by the same row code. The rows
//! come from the published [`SessionsView`](crate::workspace::sessions_view::SessionsView), so
//! nothing is formatted or read from disk while the panel draws.

use crate::commands::AppCommand;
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

/// What a connection row carries while it is dragged onto another session.
#[derive(Clone, Copy)]
struct DraggedConnection {
    id: uuid::Uuid,
    from: uuid::Uuid,
}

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
                .add(IconButton::new(
                    ph::DATABASE,
                    t("Menu_Database_NewConnection"),
                ))
                .clicked()
            {
                state.send(AppCommand::NewConnection);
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
    // A connection dropped on another session moves there.
    if let Some(dragged) = header.response.dnd_release_payload::<DraggedConnection>()
        && dragged.from != s.id
    {
        state.send(wb(W::MoveConnectionToSession {
            id: dragged.id,
            to: s.id,
        }));
    }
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
        // A new connection is saved in the session in front: another one is opened first.
        if ui.button(t("Menu_Database_NewConnection")).clicked() {
            if !s.active {
                state.send(wb(W::SwitchWorkSession(s.id)));
            }
            state.send(AppCommand::NewConnection);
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
        for (id, name) in &s.saved {
            let payload = DraggedConnection {
                id: *id,
                from: s.id,
            };
            let row = ui.dnd_drag_source(
                ui.make_persistent_id(("sessions_panel_conn", s.id, *id)),
                payload,
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(ph::DATABASE).size(12.5).color(p.ink_muted));
                        ui.add(egui::Label::new(RichText::new(name).size(12.5)).selectable(false));
                    })
                    .response
                },
            );
            // A drag source senses drags only: the row also takes clicks, for its context menu.
            let r = row.response.interact(egui::Sense::click());
            crate::widgets::tree_item(&r, name);
            r.context_menu(|ui| move_to_session_menu(ui, state, *id, s.id));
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

/// The "Move to session" submenu of a saved connection: every work session but `from`, the
/// one that holds it, each with its colour. Nothing to show while there is one session only.
pub fn move_to_session_menu(ui: &mut Ui, state: &mut AppState, id: uuid::Uuid, from: uuid::Uuid) {
    let view = crate::workspace::sessions_view::get(ui.ctx());
    if view.sessions.iter().all(|s| s.id == from) {
        return;
    }
    let p = Palette::of(ui.ctx());
    ui.menu_button(t("Connection_MoveToSession"), |ui| {
        for s in view.sessions.iter().filter(|s| s.id != from) {
            let mut job = egui::text::LayoutJob::default();
            job.append(
                "●  ",
                0.0,
                egui::TextFormat::simple(
                    egui::FontId::proportional(13.0),
                    p.session_color(s.color),
                ),
            );
            job.append(
                &s.name,
                0.0,
                egui::TextFormat::simple(egui::FontId::proportional(13.0), p.ink),
            );
            let r = ui.add(egui::Button::new(job));
            if crate::workspace::keyboard::named(r, &s.name).clicked() {
                state.send(wb(W::MoveConnectionToSession { id, to: s.id }));
                ui.close();
            }
        }
    });
}
