//! The values asked for the parameters of a saved query (a report's `:name` / `${name}` / `?`)
//! before it runs, remembered for the next time.
//!
//! **Strategy** (GoF): each value carries how it is written ([`ParameterKind`]: text literal,
//! number, raw SQL, NULL); [`ParamPrompt::render`] lets that choice produce the SQL.

use crate::i18n::t;
use crate::theme::Palette;
use crate::widgets;
use crate::workbench::prefs::RememberedValue;
use egui::{RichText, Ui};
use gogosql_sql::Dialect;
use gogosql_sql::params::{ParameterKind, ParameterValue};
use std::collections::{BTreeMap, HashMap};

/// What the user did in the prompt this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptAction {
    None,
    Run,
    Cancel,
}

/// The values window's state: one row per distinct parameter name.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamPrompt {
    pub values: Vec<(String, String, ParameterKind)>,
    focus: bool,
}

impl ParamPrompt {
    /// A prompt for `names`, filled with the values remembered for them.
    pub fn new(names: Vec<String>, remembered: &BTreeMap<String, RememberedValue>) -> Self {
        let values = names
            .into_iter()
            .map(|n| {
                let r = remembered.get(&n).cloned().unwrap_or_default();
                let kind = kind_of(&r.kind);
                (n, r.text, kind)
            })
            .collect();
        Self {
            values,
            focus: true,
        }
    }

    /// The rows (name, value, kind) and the Run / Cancel buttons.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        salt: impl std::hash::Hash + std::fmt::Debug + Copy,
    ) -> PromptAction {
        let p = Palette::of(ui.ctx());
        let mut action = PromptAction::None;
        ui.label(
            RichText::new(t("Params_Hint"))
                .size(12.0)
                .color(p.ink_muted),
        );
        egui::Grid::new(("param_prompt", salt))
            .num_columns(3)
            .show(ui, |ui| {
                for (i, (name, text, kind)) in self.values.iter_mut().enumerate() {
                    let label = ui.label(RichText::new(name.as_str()).monospace());
                    let r = ui
                        .add_enabled(
                            *kind != ParameterKind::Null,
                            egui::TextEdit::singleline(text)
                                .desired_width(200.0)
                                .id_salt(("param_value", salt, i)),
                        )
                        .labelled_by(label.id);
                    if i == 0 && std::mem::take(&mut self.focus) {
                        r.request_focus();
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        action = PromptAction::Run;
                    }
                    let named = egui::ComboBox::from_id_salt(("param_kind", salt, i))
                        .width(80.0)
                        .selected_text(kind_label(kind))
                        .show_ui(ui, |ui| {
                            for k in [
                                ParameterKind::Text,
                                ParameterKind::Number,
                                ParameterKind::Raw,
                                ParameterKind::Null,
                            ] {
                                let label = kind_label(&k);
                                ui.selectable_value(kind, k, label);
                            }
                        });
                    widgets::name_combo(&named.response, t("A11y_ParamKind"));
                    ui.end_row();
                }
            });
        ui.horizontal(|ui| {
            if ui
                .add(widgets::AccentButton::new(t("Params_Run")).run())
                .clicked()
            {
                action = PromptAction::Run;
            }
            if ui.button(t("Common_Cancel")).clicked() {
                action = PromptAction::Cancel;
            }
        });
        action
    }

    /// The SQL of every value; `Err(name)` names a value that is not the number it claims.
    pub fn render(&self, dialect: Option<&dyn Dialect>) -> Result<HashMap<String, String>, String> {
        let escape = |s: &str| match dialect {
            Some(d) => d.escape_literal(s),
            None => format!("'{}'", s.replace('\'', "''")),
        };
        self.values
            .iter()
            .map(|(name, text, kind)| {
                ParameterValue {
                    text: text.clone(),
                    kind: kind.clone(),
                }
                .render(&escape)
                .map(|sql| (name.clone(), sql))
                .map_err(|_| name.clone())
            })
            .collect()
    }

    /// The values to remember.
    pub fn remembered(&self) -> BTreeMap<String, RememberedValue> {
        self.values
            .iter()
            .map(|(name, text, kind)| {
                (
                    name.clone(),
                    RememberedValue {
                        text: text.clone(),
                        kind: kind_name(kind).into(),
                    },
                )
            })
            .collect()
    }
}

pub fn kind_of(name: &str) -> ParameterKind {
    match name {
        "number" => ParameterKind::Number,
        "raw" => ParameterKind::Raw,
        "null" => ParameterKind::Null,
        _ => ParameterKind::Text,
    }
}

pub fn kind_name(kind: &ParameterKind) -> &'static str {
    match kind {
        ParameterKind::Number => "number",
        ParameterKind::Raw => "raw",
        ParameterKind::Null => "null",
        ParameterKind::Text => "text",
    }
}

/// The label of a kind, borrowed: nothing is allocated per row and frame.
fn kind_label(kind: &ParameterKind) -> &'static str {
    match kind {
        ParameterKind::Text => t("Params_Text"),
        ParameterKind::Number => t("Params_Number"),
        ParameterKind::Raw => t("Params_Raw"),
        ParameterKind::Null => "NULL",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_remembered_and_rendered_by_kind() {
        let mut remembered = BTreeMap::new();
        remembered.insert(
            "year".to_string(),
            RememberedValue {
                text: "2024".into(),
                kind: "number".into(),
            },
        );
        let mut prompt = ParamPrompt::new(vec!["year".into(), "name".into()], &remembered);
        assert_eq!(prompt.values[0].1, "2024");
        assert_eq!(prompt.values[0].2, ParameterKind::Number);
        prompt.values[1].1 = "O'Brien".into();
        let sql = prompt.render(None).unwrap();
        assert_eq!(sql["year"], "2024");
        assert_eq!(sql["name"], "'O''Brien'");
        assert_eq!(prompt.remembered()["name"].kind, "text");
        prompt.values[0].1 = "abc".into();
        assert_eq!(prompt.render(None).unwrap_err(), "year");
    }
}
