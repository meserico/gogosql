//! "Ask every time": the password of a connection, typed for this opening only and never kept.

use super::{Overlay, OverlayResult};
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::theme;
use crate::widgets::{self, AccentButton};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{RichText, Ui};
use gogosql_abstractions::ConnectionDescriptor;

pub struct PasswordPrompt {
    descriptor: ConnectionDescriptor,
    parameter: Option<&'static str>,
    password: String,
    focus: bool,
}

impl PasswordPrompt {
    pub fn new(state: &AppState, descriptor: ConnectionDescriptor) -> Self {
        let parameter = state
            .registry
            .find(&descriptor.provider_id)
            .and_then(|p| gogosql_data::connection_setup::password_parameter(p.as_ref()));
        Self {
            descriptor,
            parameter,
            password: String::new(),
            focus: true,
        }
    }
}

/// A password typed and then abandoned is overwritten with the dialog (one sent to the connect
/// was moved out of the buffer).
impl Drop for PasswordPrompt {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.password);
    }
}

impl Overlay for PasswordPrompt {
    fn width(&self) -> f32 {
        400.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        ui.label(
            RichText::new(t("Password_PromptTitle"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(6.0);
        ui.label(tf(
            "Password_PromptMessage",
            &[&crate::workspace::connection_name(&self.descriptor)],
        ));
        ui.add_space(10.0);
        let response = crate::workspace::keyboard::named(
            ui.add(
                egui::TextEdit::singleline(&mut self.password)
                    .password(true)
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(8, 5)),
            ),
            crate::i18n::t("Connection_Password"),
        );
        if std::mem::take(&mut self.focus) {
            response.request_focus();
        }
        let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        widgets::hint(ui, t("Password_PromptHint"));
        ui.add_space(14.0);
        let mut result = OverlayResult::Keep;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), super::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui.add(AccentButton::new(t("Connection_Connect"))).clicked() || enter {
                    let mut d = self.descriptor.clone();
                    if let Some(name) = self.parameter {
                        d.parameters
                            .insert(name.to_string(), std::mem::take(&mut self.password));
                    }
                    state.send(wb(W::ConnectWithPassword(d)));
                    result = OverlayResult::Close;
                }
                if widgets::button(ui, None, t("Common_Cancel")).clicked() {
                    state.send(wb(W::ConnectAbandoned(self.descriptor.id)));
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }

    fn cancel(&mut self, state: &mut AppState) -> bool {
        state.send(wb(W::ConnectAbandoned(self.descriptor.id)));
        true
    }
}
