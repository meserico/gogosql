//! The welcome page: the brand, the one emphasized action (connecting,
//! which everything else depends on), and the shortcuts worth knowing on the first day.

use super::{Document, DocumentId};
use crate::commands::AppCommand;
use crate::gestures;
use crate::i18n::t;
use crate::icons;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton, paint_gradient, paint_shadow, title_bar_stops};
use egui::epaint::Shadow;
use egui::{Align, Align2, CornerRadius, FontId, Layout, RichText, Sense, Stroke, Vec2};

pub struct WelcomeDocument {
    id: DocumentId,
}

impl WelcomeDocument {
    pub fn new(id: DocumentId) -> Self {
        Self { id }
    }
}

impl Document for WelcomeDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn title(&self) -> String {
        t("Document_Welcome").to_string()
    }

    fn hash_title(&self, _h: &mut dyn std::hash::Hasher) {
        // A fixed localized caption: only the language changes it.
    }

    fn icon(&self) -> &'static str {
        icons::APP
    }

    fn is_welcome(&self) -> bool {
        true
    }

    fn ui(&mut self, ui: &mut egui::Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let width = ui.available_width().min(640.0);
                let content_height = 520.0;
                let top = ((ui.available_height() - content_height) * 0.5).max(32.0);
                ui.add_space(top);
                ui.vertical_centered(|ui| {
                    ui.set_max_width(width);

                    // The brand tile: the title bar's gradient, rounded, with a violet glow under it.
                    let (tile, _) = ui.allocate_exact_size(Vec2::splat(96.0), Sense::hover());
                    paint_shadow(
                        ui.painter(),
                        tile,
                        28,
                        Shadow {
                            offset: [0, 12],
                            blur: 32,
                            spread: 0,
                            color: p.dialog_shadow,
                        },
                    );
                    paint_gradient(ui.painter(), tile, 28.0, &title_bar_stops(p), 1.0);
                    ui.painter().text(
                        tile.center(),
                        Align2::CENTER_CENTER,
                        icons::APP,
                        FontId::proportional(50.0),
                        theme::TITLE_BAR_TEXT,
                    );

                    ui.add_space(18.0);
                    ui.label(
                        RichText::new(t("App_Title"))
                            .size(34.0)
                            .family(theme::bold_family())
                            .color(p.foreground),
                    );
                    ui.label(
                        RichText::new(t("App_Tagline")).color(p.foreground.gamma_multiply(0.7)),
                    );
                    ui.add_space(20.0);

                    // One emphasized action: connecting is what everything else depends on.
                    let buttons_width = 420.0;
                    ui.allocate_ui_with_layout(
                        Vec2::new(buttons_width, 32.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            let accent_width = 200.0;
                            ui.add_space(
                                (buttons_width - accent_width - 170.0 - 10.0).max(0.0) / 2.0,
                            );
                            if ui
                                .add(
                                    AccentButton::new(t("Menu_Database_NewConnection"))
                                        .icon(icons::DATABASE_ADD)
                                        .min_width(accent_width),
                                )
                                .clicked()
                            {
                                state.send(AppCommand::NewConnection);
                            }
                            ui.add_space(2.0);
                            let r = ui.add(
                                egui::Button::new(format!(
                                    "{}  {}",
                                    icons::NEW_QUERY,
                                    t("Menu_File_NewQuery")
                                ))
                                .min_size(Vec2::new(150.0, 30.0)),
                            );
                            if r.clicked() {
                                state.send(AppCommand::NewQuery(Default::default()));
                            }
                        },
                    );

                    ui.add_space(32.0);
                    // The shortcuts worth knowing on the first day.
                    egui::Frame::new()
                        .fill(p.card)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(CornerRadius::same(16))
                        .inner_margin(egui::Margin::symmetric(22, 18))
                        .show(ui, |ui| {
                            ui.set_width(width.min(460.0));
                            let rows = [
                                (gestures::EXECUTE, "Menu_Query_Execute"),
                                (gestures::EXECUTE_CURRENT, "Menu_Query_ExecuteCurrent"),
                                (gestures::EXPLAIN, "Menu_Query_Explain"),
                                (gestures::FORMAT, "Menu_Query_Format"),
                                (gestures::OPEN_FILE, "Menu_File_Open"),
                                (gestures::NEW_CONNECTION, "Menu_Database_NewConnection"),
                            ];
                            egui::Grid::new("welcome_shortcuts")
                                .num_columns(2)
                                .spacing([18.0, 7.0])
                                .striped(false)
                                .show(ui, |ui| {
                                    for (shortcut, key) in rows {
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.label(
                                                    widgets::shortcut_text(&gestures::text(
                                                        &gestures::effective(&shortcut),
                                                    ))
                                                    .color(p.foreground.gamma_multiply(0.85)),
                                                );
                                            },
                                        );
                                        ui.label(
                                            RichText::new(t(key))
                                                .color(p.foreground.gamma_multiply(0.8)),
                                        );
                                        ui.end_row();
                                    }
                                });
                        });

                    // Saved connections, one click away.
                    if !state.saved_connections.is_empty() {
                        ui.add_space(24.0);
                        ui.label(
                            RichText::new(t("Connection_Saved"))
                                .family(theme::semibold_family())
                                .color(p.muted),
                        );
                        ui.add_space(6.0);
                        // Borrowed, not cloned each frame: only the one clicked is copied.
                        let mut chosen = None;
                        ui.horizontal_wrapped(|ui| {
                            ui.set_max_width(width);
                            for descriptor in state.saved_connections.iter().take(6) {
                                let env = p.environment(descriptor.environment);
                                // The environment ring is a glyph; the dot inside it is painted at
                                // the glyph's measured centre, so it stays in the ring whatever the
                                // padding or font.
                                let ring = RichText::new(icons::ENVIRONMENT).color(env);
                                let r = ui.add(
                                    egui::Button::new((
                                        ring,
                                        crate::workspace::connection_name(descriptor),
                                    ))
                                    .min_size(Vec2::new(0.0, 28.0)),
                                );
                                let glyph_width = ui.fonts_mut(|f| {
                                    f.layout_no_wrap(
                                        icons::ENVIRONMENT.to_owned(),
                                        egui::TextStyle::Button.resolve(ui.style()),
                                        env,
                                    )
                                    .size()
                                    .x
                                });
                                let centre = egui::pos2(
                                    r.rect.left()
                                        + ui.spacing().button_padding.x
                                        + glyph_width / 2.0,
                                    r.rect.center().y,
                                );
                                ui.painter().circle_filled(centre, glyph_width * 0.22, env);
                                if r.on_hover_text(t("Connection_Open")).clicked() {
                                    chosen = Some(descriptor.clone());
                                }
                            }
                        });
                        if let Some(descriptor) = chosen {
                            state.send(AppCommand::Connect(descriptor));
                        }
                    }
                });
            });
    }
}
