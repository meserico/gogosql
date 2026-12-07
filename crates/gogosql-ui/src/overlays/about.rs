//! The About dialog: the brand, the version, what it runs on, and the log folder.

use super::{Overlay, OverlayResult};
use crate::commands::AppCommand;
use crate::i18n::t;
use crate::icons;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton, paint_gradient, title_bar_stops};
use egui::{Align2, Color32, FontId, RichText, Sense, Ui, Vec2};

#[derive(Default)]
pub struct About;

impl Overlay for About {
    fn width(&self) -> f32 {
        420.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        ui.vertical_centered(|ui| {
            let (tile, _) = ui.allocate_exact_size(Vec2::splat(72.0), Sense::hover());
            paint_gradient(ui.painter(), tile, 20.0, &title_bar_stops(p), 1.0);
            ui.painter().text(
                tile.center(),
                Align2::CENTER_CENTER,
                icons::APP,
                FontId::proportional(38.0),
                Color32::WHITE,
            );
            ui.add_space(10.0);
            ui.label(
                RichText::new(t("App_Title"))
                    .size(26.0)
                    .family(theme::bold_family()),
            );
            ui.label(RichText::new(t("About_Tagline")).color(p.muted));
        });
        ui.add_space(14.0);
        widgets::card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Grid::new("about_grid")
                .num_columns(2)
                .spacing([16.0, 6.0])
                .show(ui, |ui| {
                    ui.label(RichText::new(t("About_Version")).color(p.muted));
                    ui.label(env!("CARGO_PKG_VERSION"));
                    ui.end_row();
                    ui.label(RichText::new(t("About_Runtime")).color(p.muted));
                    ui.label(concat!("Rust · egui ", env!("GOGOSQL_EGUI_VERSION")));
                    ui.end_row();
                    ui.label(RichText::new(t("About_System")).color(p.muted));
                    ui.label(format!(
                        "{} {}",
                        std::env::consts::OS,
                        std::env::consts::ARCH
                    ));
                    ui.end_row();
                });
        });
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            if widgets::button(ui, Some(icons::OPEN), &t("Menu_Help_OpenLogFolder")).clicked() {
                state.send(AppCommand::OpenLogFolder);
            }
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    if ui
                        .add(AccentButton::new(t("Common_Close")).min_width(90.0))
                        .clicked()
                    {
                        result = OverlayResult::Close;
                    }
                },
            );
        });
        result
    }
}
