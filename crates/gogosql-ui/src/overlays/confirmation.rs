//! The confirmation dialog: Cancel is the safe choice and takes
//! Escape; going ahead is the one emphasized action and says in words what it does. An optional
//! alternative (for example "Save") sits between them. What each answer does is a list of
//! [`AppCommand`]s, carried by the dialog until the user decides.

use super::{Overlay, OverlayResult};
use crate::commands::AppCommand;
use crate::i18n::t;
use crate::state::AppState;
use crate::theme;
use crate::widgets::{self, AccentButton};
use egui::{Layout, RichText, Ui};

pub struct Confirmation {
    pub title: String,
    pub message: String,
    pub confirm_text: String,
    pub on_confirm: Vec<AppCommand>,
    pub alternative_text: Option<String>,
    pub on_alternative: Vec<AppCommand>,
    pub on_cancel: Vec<AppCommand>,
    /// Raised when the user confirms: lets the dialog under this one (a wizard) act on the answer
    /// without a command of its own.
    pub signal: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// A stronger confirmation: this statement must be ticked before going ahead is enabled.
    pub acknowledge: Option<String>,
    acknowledged: bool,
}

impl Confirmation {
    pub fn new(
        title: impl Into<String>,
        message: impl Into<String>,
        confirm_text: impl Into<String>,
        on_confirm: Vec<AppCommand>,
    ) -> Self {
        Self {
            title: title.into(),
            message: message.into(),
            confirm_text: confirm_text.into(),
            on_confirm,
            alternative_text: None,
            on_alternative: Vec::new(),
            on_cancel: Vec::new(),
            signal: None,
            acknowledge: None,
            acknowledged: false,
        }
    }

    /// Asks the user to tick `statement` before the confirm button is enabled.
    pub fn acknowledge(mut self, statement: impl Into<String>) -> Self {
        self.acknowledge = Some(statement.into());
        self
    }

    /// Raises `flag` when the user confirms.
    pub fn signal(mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.signal = Some(flag);
        self
    }

    /// What Cancel (or Escape) does besides closing the dialog.
    pub fn cancelled(mut self, commands: Vec<AppCommand>) -> Self {
        self.on_cancel = commands;
        self
    }

    pub fn alternative(mut self, text: impl Into<String>, commands: Vec<AppCommand>) -> Self {
        self.alternative_text = Some(text.into());
        self.on_alternative = commands;
        self
    }
}

impl Overlay for Confirmation {
    fn width(&self) -> f32 {
        460.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        ui.label(
            RichText::new(&self.title)
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(8.0);
        ui.add(egui::Label::new(&self.message).wrap());
        if let Some(statement) = &self.acknowledge {
            ui.add_space(10.0);
            ui.checkbox(&mut self.acknowledged, statement.as_str());
        }
        ui.add_space(16.0);
        let can_confirm = self.acknowledge.is_none() || self.acknowledged;
        let mut result = OverlayResult::Keep;
        // A footer of its own height: `with_layout` would take all the height the dialog allows
        // and float the buttons in the middle of a tall, empty dialog.
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui
                    .add(AccentButton::new(&self.confirm_text).enabled(can_confirm))
                    .clicked()
                {
                    if let Some(flag) = &self.signal {
                        flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    for c in self.on_confirm.drain(..) {
                        state.send(c);
                    }
                    result = OverlayResult::Close;
                }
                if let Some(alt) = &self.alternative_text
                    && widgets::button(ui, None, alt).clicked()
                {
                    for c in self.on_alternative.drain(..) {
                        state.send(c);
                    }
                    result = OverlayResult::Close;
                }
                if widgets::button(ui, None, t("Common_Cancel")).clicked() {
                    for c in self.on_cancel.drain(..) {
                        state.send(c);
                    }
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }

    fn cancel(&mut self, state: &mut AppState) -> bool {
        for c in self.on_cancel.drain(..) {
            state.send(c);
        }
        true
    }
}
