//! The named layouts of the tool panels: save the panels as they are, put a layout back, replace,
//! rename or delete one. The default layout is listed too, but it is the application's: it can
//! only be put back.

use super::name_prompt::{NamePrompt, required};
use super::{Overlay, OverlayResult};
use crate::commands::{AppCommand, PanelLayoutAction as A};
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::confirmation::Confirmation;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton, IconButton};
use egui::{Align, Layout, RichText, Ui};
use gogosql_abstractions::PanelLayout;

/// Where the layout called `name` is (names differ by more than their case).
pub fn position(layouts: &[PanelLayout], name: &str) -> Option<usize> {
    let name = name.trim().to_lowercase();
    layouts.iter().position(|l| l.name.to_lowercase() == name)
}

/// The prompt for a layout's name: a new one, or another for the layout called `from`.
fn name_prompt(state: &AppState, from: Option<&str>) -> AppCommand {
    let own = from.map(str::to_lowercase);
    let default = t("PanelLayouts_Default").to_lowercase();
    let taken: Vec<String> = state
        .settings
        .ext
        .panel_layouts
        .iter()
        .map(|l| l.name.to_lowercase())
        .filter(|n| Some(n) != own.as_ref())
        .chain([default])
        .collect();
    let title = match from {
        Some(_) => t("PanelLayouts_Rename"),
        None => t("PanelLayouts_SaveAs").trim_end_matches('…'),
    };
    let renamed = from.map(str::to_string);
    NamePrompt::sending(
        title,
        t("PanelLayouts_Name"),
        from.unwrap_or_default(),
        move |name| {
            AppCommand::PanelLayout(match renamed {
                Some(from) => A::Rename { from, to: name },
                None => A::Save(name),
            })
        },
    )
    .check(move |text| {
        required(text).or_else(|| {
            taken
                .contains(&text.trim().to_lowercase())
                .then_some("PanelLayouts_Taken")
        })
    })
    .command()
}

/// The View menu's submenu: the layouts to put back, then saving and managing them.
pub fn menu(ui: &mut Ui, state: &mut AppState) {
    let caption = format!("{}  {}", icons::RESET_LAYOUT, t("PanelLayouts_Title"));
    ui.menu_button(caption, |ui| {
        let mut command = None;
        if ui.button(t("PanelLayouts_Default")).clicked() {
            command = Some(AppCommand::ResetLayout);
        }
        for layout in &state.settings.ext.panel_layouts {
            if ui.button(&layout.name).clicked() {
                command = Some(AppCommand::PanelLayout(A::Apply(layout.name.clone())));
            }
        }
        ui.separator();
        if ui.button(t("PanelLayouts_SaveAs")).clicked() {
            command = Some(name_prompt(state, None));
        }
        if ui.button(t("PanelLayouts_Manage")).clicked() {
            command = Some(AppCommand::PanelLayout(A::Manage));
        }
        if let Some(command) = command {
            state.send(command);
            ui.close();
        }
    });
}

pub struct PanelLayouts;

/// One line of the list; returns whether "Apply" was pressed. `actions` come before it.
fn row(ui: &mut Ui, name: &str, hint: Option<&str>, actions: impl FnOnce(&mut Ui)) -> bool {
    let p = Palette::of(ui.ctx());
    let mut apply = false;
    widgets::card_frame(p)
        .inner_margin(egui::Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let button = egui::Button::new(t("PanelLayouts_Apply"));
                    let response = ui.add(button).on_hover_text(name);
                    apply = response.clicked();
                    actions(ui);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let name = RichText::new(name).family(theme::semibold_family());
                        ui.add(egui::Label::new(name).truncate());
                        if let Some(hint) = hint {
                            let hint = RichText::new(hint).size(12.0).color(p.ink_muted);
                            ui.add(egui::Label::new(hint).truncate());
                        }
                    });
                });
            });
        });
    ui.add_space(6.0);
    apply
}

impl Overlay for PanelLayouts {
    fn width(&self) -> f32 {
        540.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let mut result = OverlayResult::Keep;
        let mut commands = Vec::new();
        ui.label(RichText::new(t("PanelLayouts_Title")).font(theme::font::title()));
        ui.add_space(4.0);
        widgets::hint(ui, t("PanelLayouts_Hint"));
        ui.add_space(10.0);
        let locked = |ui: &mut Ui| {
            let p = Palette::of(ui.ctx());
            ui.label(RichText::new(icons::LOCK).color(p.ink_muted))
                .on_hover_text(t("PanelLayouts_DefaultHint"));
        };
        let default = t("PanelLayouts_Default");
        if row(ui, default, Some(t("PanelLayouts_DefaultHint")), locked) {
            commands.push(AppCommand::ResetLayout);
            result = OverlayResult::Close;
        }
        for layout in &state.settings.ext.panel_layouts {
            let name = &layout.name;
            let applied = row(ui, name, None, |ui| {
                let named = |key: &str| format!("{} ({name})", t(key));
                let delete = named("PanelLayouts_Delete");
                if ui
                    .add(IconButton::new(icons::DELETE, &delete).danger())
                    .clicked()
                {
                    commands.push(AppCommand::ShowConfirmation(Box::new(Confirmation::new(
                        t("PanelLayouts_Delete"),
                        tf("PanelLayouts_DeleteMessage", &[name]),
                        t("PanelLayouts_Delete"),
                        vec![AppCommand::PanelLayout(A::Delete(name.clone()))],
                    ))));
                }
                let rename = named("PanelLayouts_Rename");
                if ui.add(IconButton::new(icons::EDIT, &rename)).clicked() {
                    commands.push(name_prompt(state, Some(name)));
                }
                let replace = named("PanelLayouts_Replace");
                if ui.add(IconButton::new(icons::SAVE, &replace)).clicked() {
                    commands.push(AppCommand::ShowConfirmation(Box::new(Confirmation::new(
                        t("PanelLayouts_Replace"),
                        tf("PanelLayouts_ReplaceMessage", &[name]),
                        t("PanelLayouts_Replace"),
                        vec![AppCommand::PanelLayout(A::Save(name.clone()))],
                    ))));
                }
            });
            if applied {
                commands.push(AppCommand::PanelLayout(A::Apply(name.clone())));
                result = OverlayResult::Close;
            }
        }
        ui.add_space(8.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), super::FOOTER_HEIGHT),
            Layout::right_to_left(Align::Center),
            |ui| {
                if ui
                    .add(AccentButton::new(t("PanelLayouts_SaveAs")))
                    .clicked()
                {
                    commands.push(name_prompt(state, None));
                }
                if widgets::button(ui, None, t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        for command in commands {
            state.send(command);
        }
        result
    }
}
