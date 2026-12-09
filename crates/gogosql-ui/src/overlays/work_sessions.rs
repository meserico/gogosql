//! Work sessions: the question asked when a restored session's connections are not open (the
//! sessions themselves are managed on the work sessions page, `shell::sessions_page`).

use super::{Overlay, OverlayResult};
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{RichText, Ui};
use gogosql_abstractions::ConnectionDescriptor;

/// "Reconnect the connections of this work session?" — all, a choice, or none.
pub struct ReconnectPrompt {
    session_name: String,
    /// Each connection, whether it is chosen, and its name as shown (written once).
    connections: Vec<(ConnectionDescriptor, bool, String)>,
    remember: bool,
}

impl ReconnectPrompt {
    pub fn new(session_name: String, connections: Vec<ConnectionDescriptor>) -> Self {
        Self {
            session_name,
            connections: connections
                .into_iter()
                .map(|c| {
                    let name = crate::workspace::connection_name(&c);
                    (c, true, name)
                })
                .collect(),
            remember: false,
        }
    }
}

impl Overlay for ReconnectPrompt {
    fn width(&self) -> f32 {
        480.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        ui.label(
            RichText::new(t("WorkSession_ReconnectTitle"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(6.0);
        ui.label(tf("WorkSession_ReconnectMessage", &[&self.session_name]));
        ui.add_space(8.0);
        for (descriptor, chosen, name) in &mut self.connections {
            ui.horizontal(|ui| {
                widgets::name_checkbox(ui, chosen, name.as_str());
                ui.label(RichText::new(name.as_str()).family(theme::semibold_family()));
                widgets::soft_badge(
                    ui,
                    t(descriptor.environment.key()),
                    p.environment(descriptor.environment),
                );
            });
        }
        ui.add_space(8.0);
        ui.checkbox(&mut self.remember, t("WorkSession_RememberAnswer"));
        widgets::hint(ui, t("WorkSession_RememberHint"));
        ui.add_space(12.0);
        // The lists are copied only when a button sends them, never on an ordinary frame.
        let connections = &self.connections;
        let pick = |only_chosen: bool| -> Vec<ConnectionDescriptor> {
            connections
                .iter()
                .filter(|(_, c, _)| !only_chosen || *c)
                .map(|(d, ..)| d.clone())
                .collect()
        };
        let remember = self.remember;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), super::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui
                    .add(AccentButton::new(t("WorkSession_ReconnectAll")))
                    .clicked()
                {
                    state.send(wb(W::Reconnect {
                        connections: pick(false),
                        remember: remember.then_some("all"),
                    }));
                    result = OverlayResult::Close;
                }
                // A remembered answer is "all" or "none": a choice of connections cannot be
                // replayed for other work sessions, so the button waits for the box to be cleared.
                let chosen_button =
                    widgets::button_enabled(ui, !remember, None, t("WorkSession_ReconnectChosen"))
                        .on_disabled_hover_text(t("WorkSession_RememberNotChosen"));
                if chosen_button.clicked() {
                    state.send(wb(W::Reconnect {
                        connections: pick(true),
                        remember: None,
                    }));
                    result = OverlayResult::Close;
                }
                if widgets::button(ui, None, t("WorkSession_ReconnectNone")).clicked() {
                    if remember {
                        state.send(wb(W::Reconnect {
                            connections: Vec::new(),
                            remember: Some("none"),
                        }));
                    }
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}
