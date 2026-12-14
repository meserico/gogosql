//! The welcome page: the brand, the one emphasized action (connecting,
//! which everything else depends on), what else can be done from here, the shortcuts worth
//! knowing on the first day and the saved connections. A work session with no other tab
//! always shows it.

use super::{Document, DocumentId};
use crate::commands::AppCommand;
use crate::gestures;
use crate::i18n::t;
use crate::icons;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{Align, CornerRadius, Layout, RichText, Stroke, Vec2};
use egui_phosphor::regular as ph;

/// One thing the welcome page offers: its icon, title and explanation keys, and its command.
struct Action {
    icon: &'static str,
    title: &'static str,
    hint: &'static str,
    command: fn() -> AppCommand,
}

/// What can be done from the welcome page besides connecting and writing a query.
const ACTIONS: [Action; 6] = [
    Action {
        icon: icons::OPEN,
        title: "Welcome_OpenScript",
        hint: "Welcome_OpenScriptHint",
        command: || AppCommand::OpenFile,
    },
    Action {
        icon: icons::SEARCH,
        title: "Welcome_FindAnything",
        hint: "Welcome_FindAnythingHint",
        command: || wb(W::OpenAnything),
    },
    Action {
        icon: ph::CLOCK_COUNTER_CLOCKWISE,
        title: "Menu_View_QueryHistory",
        hint: "Welcome_HistoryHint",
        command: || AppCommand::ShowTool(crate::docking::ToolKind::QueryHistory),
    },
    Action {
        icon: ph::SQUARES_FOUR,
        title: "Sessions_PageTitle",
        hint: "Welcome_SessionsHint",
        command: || wb(W::ShowWorkSessions),
    },
    Action {
        icon: ph::DOWNLOAD_SIMPLE,
        title: "Welcome_ImportConnections",
        hint: "Welcome_ImportConnectionsHint",
        command: || wb(W::ImportConnections),
    },
    Action {
        icon: icons::SETTINGS,
        title: "Welcome_Preferences",
        hint: "Welcome_PreferencesHint",
        command: || AppCommand::ShowPreferences,
    },
];

/// Draws the actions as cards, two to a row; the one clicked sends its command.
fn actions(ui: &mut egui::Ui, state: &mut AppState, p: &Palette, width: f32) {
    let gap = 10.0;
    let card_width = (width - gap) / 2.0;
    egui::Grid::new("welcome_actions")
        .num_columns(2)
        .spacing([gap, gap])
        .show(ui, |ui| {
            for (i, action) in ACTIONS.iter().enumerate() {
                let title = t(action.title);
                let r = egui::Frame::new()
                    .fill(p.surface_raised)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(theme::RADIUS_MD))
                    .inner_margin(egui::Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.set_width(card_width - 28.0);
                        ui.horizontal_top(|ui| {
                            ui.label(RichText::new(action.icon).size(18.0).color(p.accent));
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(title)
                                        .family(theme::semibold_family())
                                        .color(p.ink),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(t(action.hint)).size(12.0).color(p.ink_muted),
                                    )
                                    .wrap(),
                                );
                            });
                        });
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                // Named with its explanation: what the card says, and never the same name as
                // the panel or command it opens.
                let name = format!("{title}. {}", t(action.hint));
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
                if r.clicked() {
                    state.send((action.command)());
                }
                if i % 2 == 1 {
                    ui.end_row();
                }
            }
        });
}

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
                let content_height = 820.0;
                let top = ((ui.available_height() - content_height) * 0.5).max(32.0);
                ui.add_space(top);
                ui.vertical_centered(|ui| {
                    ui.set_max_width(width);

                    crate::show_logo(ui, 112.0);

                    ui.add_space(18.0);
                    ui.label(
                        RichText::new(t("App_Title"))
                            .size(34.0)
                            .family(theme::semibold_family())
                            .color(p.ink),
                    );
                    ui.label(RichText::new(t("App_Tagline")).color(p.ink.gamma_multiply(0.7)));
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

                    ui.add_space(28.0);
                    ui.label(
                        RichText::new(t("Welcome_WhatYouCanDo"))
                            .family(theme::semibold_family())
                            .color(p.ink_muted),
                    );
                    ui.add_space(8.0);
                    actions(ui, state, p, width.min(560.0));

                    ui.add_space(28.0);
                    // The shortcuts worth knowing on the first day.
                    egui::Frame::new()
                        .fill(p.surface_raised)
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
                                                    .color(p.ink.gamma_multiply(0.85)),
                                                );
                                            },
                                        );
                                        ui.label(
                                            RichText::new(t(key)).color(p.ink.gamma_multiply(0.8)),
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
                                .color(p.ink_muted),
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
