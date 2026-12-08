//! Declarative dialogs: a plugin with the `ui` permission describes a dialog in JSON and calls
//! `ui_show`; the host draws it with its own widgets and answers with the button pressed and
//! the values of the inputs. The plugin never draws or sees anything else, so the sandbox holds.
//!
//! ```json
//! {"title": "Find rows",
//!  "items": [
//!    {"type": "label", "text": "Search the customers"},
//!    {"type": "text", "id": "name", "label": "Name", "value": "", "multiline": false},
//!    {"type": "checkbox", "id": "exact", "label": "Exact match", "value": false},
//!    {"type": "choice", "id": "order", "label": "Order", "choices": ["name", "id"], "value": "name"},
//!    {"type": "table", "columns": ["id", "name"], "rows": [["1", "Ann"]]},
//!    {"type": "separator"}],
//!  "buttons": [{"id": "search", "label": "Search"}, {"id": "close", "label": "Close"}]}
//! ```
//!
//! The answer is `{"button": "search", "values": {"name": "…", "exact": false, "order": "name"}}`;
//! closing the dialog answers `-2` (nothing available). A button calls back into the plugin by
//! returning from `ui_show`: the plugin can then query, compute and show the dialog again with
//! new content (a table of results, say).
//!
//! `"placement": "panel"` opens the dialog as a document tab of the workspace instead of a
//! floating window: the tab stays open (dockable anywhere) after the plugin returns, and every
//! later `ui_show` of the same plugin with that placement redraws it in place. `"modal"` (the
//! default) is the floating dialog that closes on answer.

use crate::manifest::{SettingKind, SettingSpec};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// At most this many table rows are drawn.
pub const MAX_TABLE_ROWS: usize = 1000;
/// The largest dialog description accepted, in bytes.
pub const MAX_DIALOG_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Dialog {
    pub title: String,
    pub items: Vec<Item>,
    pub buttons: Vec<Button>,
    pub placement: Placement,
}

/// Where the host shows a dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Placement {
    /// A floating window, closed once answered.
    #[default]
    Modal,
    /// A dockable document tab that stays open and is redrawn by the next `ui_show`.
    Panel,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Item {
    Label {
        text: String,
    },
    Text {
        id: String,
        #[serde(default)]
        label: String,
        #[serde(default)]
        value: String,
        #[serde(default)]
        multiline: bool,
    },
    Checkbox {
        id: String,
        #[serde(default)]
        label: String,
        #[serde(default)]
        value: bool,
    },
    Choice {
        id: String,
        #[serde(default)]
        label: String,
        choices: Vec<String>,
        #[serde(default)]
        value: String,
    },
    Table {
        columns: Vec<String>,
        #[serde(default)]
        rows: Vec<Vec<Value>>,
    },
    Separator,
}

/// The id of the button a dialog without buttons is given. Its label is left empty for the host to
/// show a localized "OK".
pub const DEFAULT_BUTTON_ID: &str = "ok";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Button {
    pub id: String,
    pub label: String,
}

/// What the user answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Answer {
    pub button: String,
    pub values: Map<String, Value>,
}

impl Dialog {
    /// Parses a plugin's description: bounded in size, tables cut to [`MAX_TABLE_ROWS`], and a
    /// dialog without buttons gets an OK one so it can be answered.
    pub fn parse(json: &str) -> Result<Self, crate::PluginError> {
        if json.len() > MAX_DIALOG_BYTES {
            return Err(crate::PluginError::DialogTooLarge);
        }
        let mut dialog: Dialog = serde_json::from_str(json)
            .map_err(|e| crate::PluginError::DialogInvalid(e.to_string()))?;
        for item in &mut dialog.items {
            if let Item::Table { rows, .. } = item {
                rows.truncate(MAX_TABLE_ROWS);
            }
            if let Item::Choice { choices, value, .. } = item
                && !choices.contains(value)
            {
                *value = choices.first().cloned().unwrap_or_default();
            }
        }
        if dialog.buttons.is_empty() {
            // No label: the host shows its own localized "OK" for it.
            dialog.buttons.push(Button {
                id: DEFAULT_BUTTON_ID.into(),
                label: String::new(),
            });
        }
        Ok(dialog)
    }

    /// The values of the inputs, keyed by id.
    pub fn values(&self) -> Map<String, Value> {
        let mut out = Map::new();
        for item in &self.items {
            match item {
                Item::Text { id, value, .. } | Item::Choice { id, value, .. } => {
                    out.insert(id.clone(), Value::String(value.clone()));
                }
                Item::Checkbox { id, value, .. } => {
                    out.insert(id.clone(), Value::Bool(*value));
                }
                _ => {}
            }
        }
        out
    }

    /// The answer to `button`, with the current values.
    pub fn answer(&self, button: &str) -> Answer {
        Answer {
            button: button.to_string(),
            values: self.values(),
        }
    }

    /// The dialog editing the settings of an export format, with OK (`ok`) and Cancel.
    pub fn for_settings(title: &str, specs: &[SettingSpec], ok: &str, cancel: &str) -> Self {
        let items = specs
            .iter()
            .map(|s| {
                let label = if s.title.is_empty() { &s.id } else { &s.title }.clone();
                match s.kind {
                    SettingKind::Text => Item::Text {
                        id: s.id.clone(),
                        label,
                        value: s.default.clone(),
                        multiline: false,
                    },
                    SettingKind::Bool => Item::Checkbox {
                        id: s.id.clone(),
                        label,
                        value: s.json_value(&s.default) == Value::Bool(true),
                    },
                    SettingKind::Choice => Item::Choice {
                        id: s.id.clone(),
                        label,
                        choices: s.choices.clone(),
                        value: s
                            .json_value(&s.default)
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                    },
                }
            })
            .collect();
        Self {
            title: title.to_string(),
            items,
            buttons: vec![
                Button {
                    id: "ok".into(),
                    label: ok.into(),
                },
                Button {
                    id: "cancel".into(),
                    label: cancel.into(),
                },
            ],
            placement: Placement::Modal,
        }
    }
}

/// The settings JSON a plugin receives, from a settings dialog's answer.
pub fn settings_from_answer(specs: &[SettingSpec], answer: &Answer) -> Value {
    specs
        .iter()
        .map(|s| {
            let text = match answer.values.get(&s.id) {
                Some(Value::String(t)) => t.clone(),
                Some(Value::Bool(b)) => b.to_string(),
                _ => s.default.clone(),
            };
            (s.id.clone(), s.json_value(&text))
        })
        .collect::<Map<_, _>>()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dialog_parses_and_answers_with_its_values() {
        let d = Dialog::parse(
            r#"{"title":"T","items":[{"type":"label","text":"x"},
                {"type":"text","id":"n","value":"a"},
                {"type":"checkbox","id":"c","value":true},
                {"type":"choice","id":"o","choices":["x","y"],"value":"z"},
                {"type":"table","columns":["a"],"rows":[["1"]]},{"type":"separator"}]}"#,
        )
        .unwrap();
        assert_eq!(d.buttons[0].id, "ok");
        assert_eq!(d.placement, Placement::Modal, "modal by default");
        let p = Dialog::parse(r#"{"placement":"panel"}"#).unwrap();
        assert_eq!(p.placement, Placement::Panel);
        assert!(Dialog::parse(r#"{"placement":"sideways"}"#).is_err());
        let a = d.answer("ok");
        assert_eq!(
            serde_json::to_value(&a).unwrap(),
            serde_json::json!({"button":"ok","values":{"n":"a","c":true,"o":"x"}})
        );
        assert!(Dialog::parse("{\"items\":[{\"type\":\"bogus\"}]}").is_err());
    }

    #[test]
    fn export_settings_round_trip_through_a_dialog() {
        let specs: Vec<SettingSpec> = serde_json::from_str(
            r#"[{"id":"t","type":"text","default":"x"},{"id":"b","type":"bool","default":"true"},
                {"id":"c","type":"choice","choices":["l","r"]}]"#,
        )
        .unwrap();
        let mut d = Dialog::for_settings("F", &specs, "OK", "Cancel");
        if let Item::Checkbox { value, .. } = &mut d.items[1] {
            *value = false;
        }
        let json = settings_from_answer(&specs, &d.answer("ok"));
        assert_eq!(json, serde_json::json!({"t":"x","b":false,"c":"l"}));
    }
}
