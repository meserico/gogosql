//! The one dialog that asks for a short text (a name, a folder, a number, a list of patterns):
//! menus hold only commands, so an item that needs a value opens this instead of a field in the
//! menu. Prefilled, checked as typed, Enter accepts and Escape cancels.

use super::{Overlay, OverlayResult};
use crate::i18n::t;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{RichText, Ui};
use std::sync::Arc;

/// Where a view that owns the result (a tool's preferences, a document's setting) finds the
/// accepted text on its next frame.
pub type Answer = Arc<parking_lot::Mutex<Option<String>>>;

/// What to do with the accepted text (trimmed).
type Done = Box<dyn FnOnce(String, &mut AppState)>;

/// Checks the text; `Some(key)` is the localized reason it cannot be accepted. A closure, so a
/// check can hold what it compares with (the names already taken beside a new folder).
pub type Check = Box<dyn Fn(&str) -> Option<&'static str>>;

/// Refuses an empty text.
pub fn required(text: &str) -> Option<&'static str> {
    text.trim().is_empty().then_some("Prompt_NameRequired")
}

pub struct NamePrompt {
    title: String,
    label: String,
    text: String,
    hint: &'static str,
    check: Check,
    done: Option<Done>,
    focus: bool,
}

impl NamePrompt {
    /// A prompt titled `title`, its field named `label`, starting from `initial`; `done` runs
    /// with the trimmed text once it passes the check ([`required`] unless changed).
    pub fn new(
        title: impl Into<String>,
        label: impl Into<String>,
        initial: impl Into<String>,
        done: impl FnOnce(String, &mut AppState) + 'static,
    ) -> Self {
        Self {
            title: title.into(),
            label: label.into(),
            text: initial.into(),
            hint: "",
            check: Box::new(required),
            done: Some(Box::new(done)),
            focus: true,
        }
    }

    /// A prompt that sends `make(text)` when accepted.
    pub fn sending(
        title: impl Into<String>,
        label: impl Into<String>,
        initial: impl Into<String>,
        make: impl FnOnce(String) -> crate::commands::AppCommand + 'static,
    ) -> Self {
        Self::new(title, label, initial, move |text, state| {
            state.send(make(text))
        })
    }

    /// A prompt whose accepted text is left in `answer` for the view that asked.
    pub fn answering(
        title: impl Into<String>,
        label: impl Into<String>,
        initial: impl Into<String>,
        answer: &Answer,
    ) -> Self {
        let answer = answer.clone();
        Self::new(title, label, initial, move |text, _| {
            *answer.lock() = Some(text)
        })
    }

    pub fn check(mut self, check: impl Fn(&str) -> Option<&'static str> + 'static) -> Self {
        self.check = Box::new(check);
        self
    }

    pub fn hint(mut self, hint: &'static str) -> Self {
        self.hint = hint;
        self
    }

    /// The command opening the prompt.
    pub fn command(self) -> crate::commands::AppCommand {
        crate::commands::AppCommand::ShowOverlay(Box::new(self))
    }
}

impl Overlay for NamePrompt {
    fn width(&self) -> f32 {
        420.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        ui.label(
            RichText::new(&self.title)
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(10.0);
        let response = crate::workspace::keyboard::named(
            ui.add(
                egui::TextEdit::singleline(&mut self.text)
                    .hint_text(self.hint)
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(8, 5)),
            ),
            &self.label,
        );
        if std::mem::take(&mut self.focus) {
            response.request_focus();
        }
        let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let problem = (self.check)(&self.text);
        if let Some(key) = problem {
            ui.add_space(4.0);
            ui.label(RichText::new(t(key)).color(Palette::of(ui.ctx()).danger));
        }
        ui.add_space(14.0);
        let mut result = OverlayResult::Keep;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), super::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let ok = ui.add_enabled(problem.is_none(), AccentButton::new(t("Common_Ok")));
                if (ok.clicked() || enter)
                    && problem.is_none()
                    && let Some(done) = self.done.take()
                {
                    done(self.text.trim().to_string(), state);
                    result = OverlayResult::Close;
                }
                if widgets::button(ui, None, t("Common_Cancel")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}
