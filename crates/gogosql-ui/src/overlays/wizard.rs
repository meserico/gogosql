//! The wizard frame shared by the export and import wizards: a title, "step n of m", the
//! current step's header, its content, and Back / Next / Finish / Cancel. Steps can be skipped
//! by what earlier steps chose (a script has no format to pick), and the numbering counts only
//! the steps that are shown. A switch at the top turns the wizard to the history of the
//! transfers that ran ([`super::transfer_history::HistoryPanel`]) and back.
//!
//! **Template Method** (GoF): [`WizardNav`] owns the walk through the steps; each wizard fills in
//! what a step shows and whether it may be left.

use crate::i18n::{t, tf};
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{Layout, RichText, Ui};

/// Where a wizard is, and which of its steps are skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WizardNav {
    pub current: usize,
    pub count: usize,
}

impl WizardNav {
    pub fn new(count: usize) -> Self {
        Self { current: 0, count }
    }

    /// The next step that is not skipped, if any.
    pub fn next_index(&self, skipped: impl Fn(usize) -> bool) -> Option<usize> {
        (self.current + 1..self.count).find(|i| !skipped(*i))
    }

    /// The previous step that is not skipped, if any.
    pub fn previous_index(&self, skipped: impl Fn(usize) -> bool) -> Option<usize> {
        (0..self.current).rev().find(|i| !skipped(*i))
    }

    pub fn is_last(&self, skipped: impl Fn(usize) -> bool) -> bool {
        self.next_index(skipped).is_none()
    }

    /// One-based number of the current step among the shown ones.
    pub fn step_number(&self, skipped: impl Fn(usize) -> bool) -> usize {
        (0..=self.current).filter(|i| !skipped(*i)).count()
    }

    pub fn step_count(&self, skipped: impl Fn(usize) -> bool) -> usize {
        (0..self.count).filter(|i| !skipped(*i)).count()
    }
}

/// What the footer was asked to do this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardAction {
    None,
    Back,
    Next,
    Finish,
    Cancel,
}

/// Which face of a transfer wizard is shown: a new transfer, walked step by step, or the
/// history of the ones that ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WizardView {
    #[default]
    Steps,
    History,
}

/// The switch at the top of a transfer wizard between a new transfer and its history.
pub struct ViewSwitch<'a> {
    pub view: &'a mut WizardView,
    /// "New export" / "New import", with its icon: built once with the wizard.
    pub steps_label: &'a str,
    /// "Recent exports (3)", with its icon: built by the history when its entries change.
    pub history_label: &'a str,
    /// Off while a transfer runs or the history is busy.
    pub enabled: bool,
}

/// The wizard's title with, on the steps, its step counter; under it the switch between a new
/// transfer and its history; then, on the steps, the progress dots and the step's header.
pub fn header(
    ui: &mut Ui,
    title_key: &str,
    switch: ViewSwitch<'_>,
    step_header_key: &str,
    number: usize,
    count: usize,
) {
    let p = Palette::of(ui.ctx());
    let steps = *switch.view == WizardView::Steps;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(t(title_key))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        if steps {
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(tf("Wizard_StepOf", &[&number, &count]))
                        .size(12.0)
                        .color(p.muted),
                );
            });
        }
    });
    ui.add_space(4.0);
    ui.add_enabled_ui(switch.enabled, |ui| {
        ui.horizontal(|ui| {
            for (view, label) in [
                (WizardView::Steps, switch.steps_label),
                (WizardView::History, switch.history_label),
            ] {
                if ui.selectable_label(*switch.view == view, label).clicked() {
                    *switch.view = view;
                }
            }
        });
    });
    widgets::hairline(ui);
    ui.add_space(8.0);
    if !steps {
        return;
    }
    // The dots say how far along the wizard is at a glance.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for i in 0..count {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(28.0, 4.0), egui::Sense::hover());
            let color = if i < number { p.accent } else { p.accent_soft };
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::same(2), color);
        }
    });
    ui.add_space(10.0);
    ui.label(
        RichText::new(t(step_header_key))
            .size(14.0)
            .family(theme::semibold_family()),
    );
    ui.add_space(6.0);
}

/// Back / Next or Finish / Cancel, right-aligned; `extra` adds buttons on the left (for example
/// "Save definition…").
pub fn footer(
    ui: &mut Ui,
    can_back: bool,
    is_last: bool,
    busy: bool,
    finish_key: &str,
    extra: impl FnOnce(&mut Ui),
) -> WizardAction {
    let mut action = WizardAction::None;
    ui.add_space(12.0);
    widgets::hairline(ui);
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        extra(ui);
        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            if is_last {
                if ui
                    .add(
                        AccentButton::new(t(finish_key))
                            .enabled(!busy)
                            .min_width(96.0),
                    )
                    .clicked()
                {
                    action = WizardAction::Finish;
                }
            } else if ui
                .add(
                    AccentButton::new(t("Wizard_Next"))
                        .enabled(!busy)
                        .min_width(96.0),
                )
                .clicked()
            {
                action = WizardAction::Next;
            }
            if widgets::button_enabled(ui, can_back && !busy, None, t("Wizard_Back")).clicked() {
                action = WizardAction::Back;
            }
            if widgets::button_enabled(ui, !busy, None, t("Common_Cancel")).clicked() {
                action = WizardAction::Cancel;
            }
            if busy {
                widgets::indeterminate_bar(ui, 80.0, 4.0);
            }
        });
    });
    action
}

/// One line of a summary: label, value.
/// The labels are usually static (`t`), the values built text.
pub fn summary<L: AsRef<str>, V: AsRef<str>>(ui: &mut Ui, lines: &[(L, V)]) {
    let p = Palette::of(ui.ctx());
    widgets::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::Grid::new(ui.scope_id().with("summary"))
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                for (label, value) in lines {
                    ui.label(RichText::new(label.as_ref()).color(p.muted));
                    ui.add(egui::Label::new(value.as_ref()).wrap());
                    ui.end_row();
                }
            });
    });
}

/// The settings of a transfer format: text boxes, check boxes and
/// drop-downs, generated from what the format declares.
pub fn format_settings(
    ui: &mut Ui,
    id: egui::Id,
    options: &mut gogosql_abstractions::FormatOptions,
) {
    use gogosql_abstractions::FormatSettingKind;
    if options.settings.is_empty() {
        return;
    }
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            for (index, setting) in options.settings.iter_mut().enumerate() {
                ui.label(t(setting.display_name_key));
                ui.vertical(|ui| {
                    match setting.kind {
                        FormatSettingKind::Text => {
                            crate::widgets::name_field(
                                ui.add(
                                    egui::TextEdit::singleline(&mut setting.value)
                                        .desired_width(260.0),
                                ),
                                t(setting.display_name_key),
                            );
                        }
                        FormatSettingKind::Boolean => {
                            let mut on = setting.value.eq_ignore_ascii_case("true");
                            if widgets::name_checkbox(ui, &mut on, t(setting.display_name_key))
                                .changed()
                            {
                                setting.value = if on { "True".into() } else { "False".into() };
                            }
                        }
                        FormatSettingKind::Choice => {
                            // The choices are static text: the combo borrows them, and the value
                            // is copied only when another one is picked.
                            let mut picked: &str = setting.value.as_str();
                            if widgets::combo(
                                ui,
                                id.with(index),
                                t(setting.display_name_key),
                                &mut picked,
                                &setting.allowed_values,
                                240.0,
                                |v| (*v).to_string(),
                            ) {
                                setting.value = picked.to_string();
                            }
                        }
                    }
                    if let Some(hint) = setting.description_key {
                        widgets::hint(ui, t(hint));
                    }
                });
                ui.end_row();
            }
        });
}

/// The label of the switch's "new transfer" side: its icon and its name, built once.
pub fn steps_label(icon: &str, key: &str) -> String {
    format!("{icon}  {}", t(key))
}

/// The open connections a wizard offers, read again only when the list of sessions changed
/// rather than copied and filtered on every frame.
#[derive(Default)]
pub struct OpenSessions {
    key: Option<crate::state::SessionsKey>,
    list: Vec<std::sync::Arc<gogosql_data::Session>>,
}

impl OpenSessions {
    pub fn new(state: &crate::state::AppState) -> Self {
        let mut sessions = Self::default();
        sessions.refresh(state);
        sessions
    }

    /// Brings the list up to date with the connections opened or closed since the last call.
    pub fn refresh(&mut self, state: &crate::state::AppState) {
        let key = state.sessions_key();
        if self.key != Some(key) {
            self.key = Some(key);
            self.list = state
                .sessions()
                .iter()
                .filter(|&s| s.is_open())
                .cloned()
                .collect();
        }
    }

    pub fn list(&self) -> &[std::sync::Arc<gogosql_data::Session>] {
        &self.list
    }
}

/// The formats a wizard offers, with their ids and translated names, built once with the
/// wizard instead of on every frame of the format step.
pub struct FormatChoices {
    pub formats: Vec<std::sync::Arc<dyn gogosql_transfer::DataFormat>>,
    pub ids: Vec<String>,
    names: Vec<String>,
}

impl FormatChoices {
    pub fn new(formats: Vec<std::sync::Arc<dyn gogosql_transfer::DataFormat>>) -> Self {
        let ids = formats.iter().map(|f| f.id().0).collect();
        let names = formats
            .iter()
            .map(|f| t(f.display_name_key()).to_string())
            .collect();
        Self {
            formats,
            ids,
            names,
        }
    }

    /// The translated name of the format `id` (the id itself when it is not offered).
    pub fn name<'a>(&'a self, id: &'a str) -> &'a str {
        self.ids
            .iter()
            .position(|i| i == id)
            .map_or(id, |i| self.names[i].as_str())
    }

    pub fn find(&self, id: &str) -> Option<&std::sync::Arc<dyn gogosql_transfer::DataFormat>> {
        self.formats.iter().find(|f| f.id().0 == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skipped_steps_are_jumped_and_not_counted() {
        let skipped = |i: usize| i == 1;
        let mut nav = WizardNav::new(4);
        assert_eq!(nav.next_index(skipped), Some(2));
        nav.current = 2;
        assert_eq!(nav.previous_index(skipped), Some(0));
        assert_eq!(nav.step_number(skipped), 2);
        assert_eq!(nav.step_count(skipped), 3);
        nav.current = 3;
        assert!(nav.is_last(skipped));
    }

    #[test]
    fn the_first_step_has_no_previous() {
        let nav = WizardNav::new(3);
        assert_eq!(nav.previous_index(|_| false), None);
        assert!(!nav.is_last(|_| false));
    }
}
