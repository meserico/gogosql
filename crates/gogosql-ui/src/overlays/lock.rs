//! The lock screen: covers the window until the PIN is typed. Escape does nothing.

use super::{Overlay, OverlayResult};
use crate::i18n::t;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::AccentButton;
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{RichText, Ui};

#[derive(Default)]
pub struct LockScreen {
    pin: String,
    wrong: u32,
    focus_done: bool,
}

impl Overlay for LockScreen {
    fn width(&self) -> f32 {
        340.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        // Nothing of the workspace shows while locked: an opaque cover under the dialog.
        let screen = ui.ctx().content_rect();
        ui.ctx()
            .layer_painter(egui::LayerId::new(
                egui::Order::Middle,
                egui::Id::unique("gogosql_lock_cover"),
            ))
            .rect_filled(screen, egui::CornerRadius::ZERO, p.workbench);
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
            &crate::i18n::t("Lock_Pin"),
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
        ui.vertical_centered(|ui| {
            if ui
                .add(AccentButton::new(t("Lock_Unlock")).min_width(140.0))
                .clicked()
                || enter
            {
                if gogosql_persistence::verify_salted_hash(
                    &state.settings.ext.lock_pin_hash,
                    &self.pin,
                ) {
                    state.send(wb(W::Unlocked));
                    result = OverlayResult::Close;
                } else {
                    self.wrong += 1;
                    self.pin.clear();
                    // Each wrong PIN makes the next try wait a little longer.
                    std::thread::sleep(std::time::Duration::from_millis(
                        150 * u64::from(self.wrong.min(10)),
                    ));
                }
            }
        });
        result
    }

    fn cancel(&mut self, _state: &mut AppState) -> bool {
        false
    }
}
