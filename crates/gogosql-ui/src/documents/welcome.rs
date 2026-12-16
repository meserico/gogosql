//! The welcome page: the brand, the one emphasized action (connecting,
//! which everything else depends on), the saved connections, what else can be done from here and
//! the shortcuts worth knowing on the first day. A work session with no other tab
//! always shows it.

use super::{Document, DocumentId};
use crate::commands::AppCommand;
use crate::gestures;
use crate::i18n::{t, tf};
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

/// The space between two cards, and the width of the block they fill.
const GAP: f32 = 10.0;
const CARDS_WIDTH: f32 = 600.0;

/// How many saved connections have a card; the rest are in the Connections panel.
const CONNECTIONS: usize = 6;

/// One card of a two-column grid: an icon, then what `text` draws; `name` is what it is called
/// for screen readers.
fn card(
    ui: &mut egui::Ui,
    width: f32,
    icon: RichText,
    name: &str,
    text: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let p = Palette::of(ui.ctx());
    let (margin, icon_width) = (egui::Margin::symmetric(14, 10), 24.0);
    let mut frame = egui::Frame::new()
        .fill(p.surface_raised)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(theme::RADIUS_MD))
        .inner_margin(margin)
        .begin(ui);
    {
        let ui = &mut frame.content_ui;
        ui.set_width(width - margin.sum().x);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let icon = egui::Label::new(icon.size(18.0)).selectable(false);
            ui.add_sized(Vec2::new(icon_width, 20.0), icon);
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.vertical(text);
        });
    }
    let response = frame
        .allocate_space(ui)
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.hovered() || response.has_focus() {
        frame.frame.stroke.color = p.accent;
    }
    frame.paint(ui);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    response
}

/// Draws the actions as cards, two to a row; the one clicked sends its command.
fn actions(ui: &mut egui::Ui, state: &mut AppState, p: &Palette, width: f32) {
    egui::Grid::new("welcome_actions")
        .num_columns(2)
        .striped(false)
        .spacing([GAP, GAP])
        .show(ui, |ui| {
            for (i, action) in ACTIONS.iter().enumerate() {
                let (title, hint) = (t(action.title), t(action.hint));
                // Named with its explanation: what the card says, and never the same name as
                // the panel or command it opens.
                let name = format!("{title}. {hint}");
                let icon = RichText::new(action.icon).color(p.accent);
                let r = card(ui, (width - GAP) / 2.0, icon, &name, |ui| {
                    ui.label(
                        RichText::new(title)
                            .family(theme::semibold_family())
                            .color(p.ink),
                    );
                    let hint = RichText::new(hint).size(12.0).color(p.ink_muted);
                    ui.add(egui::Label::new(hint).wrap());
                });
                if r.clicked() {
                    state.send((action.command)());
                }
                if i % 2 == 1 {
                    ui.end_row();
                }
            }
        });
}

/// The saved connections as cards, one click from being open: the name, the engine and the
/// environment, whose colour the icon has too.
fn connections(ui: &mut egui::Ui, state: &mut AppState, p: &Palette, width: f32) {
    // Borrowed, not cloned each frame: only the one clicked is copied.
    let mut command = None;
    egui::Grid::new("welcome_connections")
        .num_columns(2)
        .striped(false)
        .spacing([GAP, GAP])
        .show(ui, |ui| {
            for (i, descriptor) in state.saved_connections.iter().take(CONNECTIONS).enumerate() {
                let title = crate::workspace::connection_name(descriptor);
                let engine = state
                    .registry
                    .find(&descriptor.provider_id)
                    .map(|provider| t(provider.display_name_key()))
                    .unwrap_or_default();
                let environment = t(descriptor.environment.key());
                let colour = p.environment(descriptor.environment);
                let name = format!("{title}. {engine}, {environment}");
                let icon = RichText::new(icons::DATABASE).color(colour);
                let r = card(ui, (width - GAP) / 2.0, icon, &name, |ui| {
                    let title = RichText::new(title)
                        .family(theme::semibold_family())
                        .color(p.ink);
                    ui.add(egui::Label::new(title).truncate());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(engine).size(12.0).color(p.ink_muted));
                        widgets::soft_badge(ui, environment, colour);
                        if descriptor.is_read_only {
                            widgets::soft_badge(ui, t("Connection_ReadOnlyBadge"), p.warning);
                        }
                    });
                });
                if r.on_hover_text(t("Connection_Open")).clicked() {
                    command = Some(AppCommand::Connect(descriptor.clone()));
                }
                if i % 2 == 1 {
                    ui.end_row();
                }
            }
        });
    let count = state.saved_connections.len();
    if count > CONNECTIONS {
        ui.add_space(8.0);
        if ui.link(tf("Welcome_AllConnections", &[&count])).clicked() {
            command = Some(AppCommand::ShowTool(crate::docking::ToolKind::Connections));
        }
    }
    if let Some(command) = command {
        state.send(command);
    }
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
                let width = ui.available_width().min(CARDS_WIDTH);
                let saved = state.saved_connections.len().min(CONNECTIONS);
                // What the page takes, so that it stands in the middle of a tall window.
                let content_height = 820.0 + saved.div_ceil(2) as f32 * 74.0;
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

                    if saved > 0 {
                        ui.add_space(28.0);
                        ui.label(
                            RichText::new(t("Connection_Saved"))
                                .family(theme::semibold_family())
                                .color(p.ink_muted),
                        );
                        ui.add_space(8.0);
                        connections(ui, state, p, width);
                    }

                    ui.add_space(28.0);
                    ui.label(
                        RichText::new(t("Welcome_WhatYouCanDo"))
                            .family(theme::semibold_family())
                            .color(p.ink_muted),
                    );
                    ui.add_space(8.0);
                    actions(ui, state, p, width);

                    ui.add_space(28.0);
                    // The shortcuts worth knowing on the first day.
                    egui::Frame::new()
                        .fill(p.surface_raised)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(CornerRadius::same(16))
                        .inner_margin(egui::Margin::symmetric(22, 18))
                        .show(ui, |ui| {
                            ui.set_width(width - 44.0);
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
                });
            });
    }
}
