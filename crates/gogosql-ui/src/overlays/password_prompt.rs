//! The password of a connection asked when it opens: one that asks every time, or one that keeps
//! its password but has none saved yet. "Remember password" keeps it in the system's secure
//! store from then on; otherwise it is used for this opening only.

use super::{Overlay, OverlayResult};
use crate::commands::AppCommand;
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::theme;
use crate::widgets::{self, AccentButton};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{RichText, Ui};
use gogosql_abstractions::ConnectionDescriptor;
use gogosql_abstractions::connection_options as opts;

pub struct PasswordPrompt {
    descriptor: ConnectionDescriptor,
    parameter: Option<&'static str>,
    password: String,
    /// Keep the password in the system's secure store (the connection keeps it from now on).
    remember: bool,
    focus: bool,
}

impl PasswordPrompt {
    pub fn new(state: &AppState, descriptor: ConnectionDescriptor) -> Self {
        let parameter = state
            .registry
            .find(&descriptor.provider_id)
            .and_then(|p| gogosql_data::connection_setup::password_parameter(p.as_ref()));
        // A connection that keeps its password is offered to keep this one; one that asks
        // every time keeps asking unless the box is ticked.
        let remember = state.settings.remember_passwords
            && opts::PasswordSource::of(&descriptor) == opts::PasswordSource::Saved;
        Self {
            descriptor,
            parameter,
            password: String::new(),
            remember,
            focus: true,
        }
    }

    /// The connection to open, the password typed set on it; when it is to be remembered, the
    /// connection keeps its password from now on.
    fn typed(&mut self) -> ConnectionDescriptor {
        let mut d = self.descriptor.clone();
        if let Some(name) = self.parameter {
            d.parameters
                .insert(name.to_string(), std::mem::take(&mut self.password));
        }
        if self.remember {
            d.parameters.remove(opts::PASSWORD_SOURCE);
        }
        d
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
        ui.label(RichText::new(t("Password_PromptTitle")).font(theme::font::title()));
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
        ui.add_space(6.0);
        // Passwords are kept only when the preference allows it; the box says why otherwise.
        let allowed = state.settings.remember_passwords;
        ui.add_enabled_ui(allowed, |ui| {
            widgets::checkbox(ui, &mut self.remember, t("Password_Remember"))
                .on_disabled_hover_text(t("Password_RememberOff"));
        });
        self.remember &= allowed;
        widgets::hint(
            ui,
            t(if self.remember {
                "Password_PromptHintSaved"
            } else {
                "Password_PromptHint"
            }),
        );
        ui.add_space(14.0);
        let mut result = OverlayResult::Keep;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), super::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui.add(AccentButton::new(t("Connection_Connect"))).clicked() || enter {
                    let remember = self.remember;
                    let d = self.typed();
                    if remember {
                        state.send(AppCommand::SaveConnection(Box::new(d.clone())));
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
