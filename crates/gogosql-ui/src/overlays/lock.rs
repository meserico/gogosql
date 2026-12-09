//! The lock screen: covers the window until the PIN is typed. Escape does nothing. The cover
//! is the dialog's own backdrop ([`Overlay::opaque_backdrop`]), so it is painted under the card.

use super::{Overlay, OverlayResult};
use crate::i18n::t;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::AccentButton;
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{RichText, Ui};
use gogosql_abstractions::BackgroundTaskDescriptor;

#[derive(Default)]
pub struct LockScreen {
    pin: String,
    wrong: u32,
    focus_done: bool,
    /// The PIN being checked: the salted hash is slow on purpose, so it runs on the task
    /// service while the window keeps drawing.
    checking: Option<Pending<bool>>,
    /// After a wrong PIN the next try waits until this input time, a little longer each time
    /// (a deadline, never a sleep on the UI thread).
    retry_at: f64,
}

impl LockScreen {
    /// How long after the `wrong`-th wrong PIN the next try may be made, in seconds.
    pub fn back_off(wrong: u32) -> f64 {
        0.15 * f64::from(wrong.min(10))
    }

    fn check(&mut self, state: &AppState) {
        let hash = state.settings.ext.lock_pin_hash.clone();
        // Overwritten once checked: the PIN never lingers in freed memory.
        let pin = zeroize::Zeroizing::new(std::mem::take(&mut self.pin));
        let task = BackgroundTaskDescriptor::new("Lock_Unlock").not_cancellable();
        self.checking = Some(state.spawn(task, move |_, _| {
            Ok(gogosql_persistence::verify_salted_hash(&hash, &pin))
        }));
    }
}

/// A PIN typed but never checked is overwritten with the dialog.
impl Drop for LockScreen {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.pin);
    }
}

impl Overlay for LockScreen {
    fn width(&self) -> f32 {
        340.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(egui_phosphor::regular::LOCK_KEY)
                    .size(40.0)
                    .color(p.accent),
            );
            ui.label(
                RichText::new(t("Lock_Title"))
                    .size(18.0)
                    .family(theme::semibold_family()),
            );
            ui.label(RichText::new(t("Lock_Message")).color(p.muted));
        });
        ui.add_space(12.0);
        let response = crate::workspace::keyboard::named(
            ui.add(
                egui::TextEdit::singleline(&mut self.pin)
                    .password(true)
                    .hint_text(t("Lock_Pin"))
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(8, 6)),
            ),
            crate::i18n::t("Lock_Pin"),
        );
        if !self.focus_done || !response.has_focus() && !ui.ctx().memory(|m| m.focused().is_some())
        {
            response.request_focus();
            self.focus_done = true;
        }
        let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if self.wrong > 0 {
            ui.label(RichText::new(t("Lock_Wrong")).color(p.danger));
        }
        ui.add_space(10.0);
        let mut result = OverlayResult::Keep;
        let now = ui.input(|i| i.time);
        if let Some(outcome) = take_finished(&mut self.checking) {
            if matches!(outcome, Ok(true)) {
                state.send(wb(W::Unlocked));
                result = OverlayResult::Close;
            } else {
                self.wrong += 1;
                // Each wrong PIN makes the next try wait a little longer.
                self.retry_at = now + Self::back_off(self.wrong);
            }
        }
        let waiting = self.checking.is_some() || now < self.retry_at;
        if waiting {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
        }
        ui.vertical_centered(|ui| {
            let unlock = ui
                .add(
                    AccentButton::new(t("Lock_Unlock"))
                        .min_width(140.0)
                        .enabled(!waiting),
                )
                .clicked();
            if (unlock || enter) && !waiting && result == OverlayResult::Keep {
                self.check(state);
            }
        });
        result
    }

    fn cancel(&mut self, _state: &mut AppState) -> bool {
        false
    }

    /// Nothing of the workspace shows while locked: the backdrop is the opaque cover.
    fn opaque_backdrop(&self) -> bool {
        true
    }
}
