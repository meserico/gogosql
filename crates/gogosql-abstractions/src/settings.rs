//! Preferences and window placement remembered between runs.

use serde::{Deserialize, Serialize};

/// Everything here is a preference: a settings file that fails to load leaves the defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UserSettings {
    pub culture: Option<String>,
    pub result_row_limit: usize,
    pub show_line_numbers: bool,
    pub remember_passwords: bool,
    pub editor_font_size: f32,
    /// Appearance, editor, results, execution, keyboard, safety, privacy, lock and assistant
    /// preferences (see [`crate::ExtendedSettings`]).
    pub ext: crate::ExtendedSettings,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            culture: None,
            result_row_limit: 10_000,
            show_line_numbers: true,
            remember_passwords: true,
            editor_font_size: 13.0,
            ext: crate::ExtendedSettings::default(),
        }
    }
}

/// A security-relevant part of [`UserSettings`] that a settings file never changes on its own:
/// an import holds it back and lists it, and the user decides. The one list of what is guarded,
/// kept next to the settings it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardedSetting {
    /// MCP mode, powers, remote access, port and allow-list.
    McpServer,
    /// The assistant: whether it is on, its provider and address (where the API key is sent),
    /// whether the schema goes with a question and whether generated reads run unasked.
    Assistant,
    /// Whether connection passwords are stored in the system keychain.
    RememberPasswords,
    /// External tools: programs the app starts.
    ExternalTools,
    /// The lock PIN.
    Pin,
    /// The safety rules per environment and the warning about writes without WHERE.
    SafetyRules,
    /// Leaving secrets out of the history, and privacy mode.
    Privacy,
    /// The idle lock and idle disconnection timers.
    Locking,
}

impl GuardedSetting {
    pub const ALL: [GuardedSetting; 8] = [
        GuardedSetting::McpServer,
        GuardedSetting::Assistant,
        GuardedSetting::RememberPasswords,
        GuardedSetting::ExternalTools,
        GuardedSetting::Pin,
        GuardedSetting::SafetyRules,
        GuardedSetting::Privacy,
        GuardedSetting::Locking,
    ];

    /// The localization key of its name, as the import lists it.
    pub fn label_key(self) -> &'static str {
        match self {
            GuardedSetting::McpServer => "Settings_ImportGuardMcp",
            GuardedSetting::Assistant => "Settings_ImportGuardAi",
            GuardedSetting::RememberPasswords => "Settings_ImportGuardPasswords",
            GuardedSetting::ExternalTools => "Settings_ImportGuardTools",
            GuardedSetting::Pin => "Settings_ImportGuardPin",
            GuardedSetting::SafetyRules => "Settings_ImportGuardSafety",
            GuardedSetting::Privacy => "Settings_ImportGuardPrivacy",
            GuardedSetting::Locking => "Settings_ImportGuardLocking",
        }
    }

    /// Whether `a` and `b` disagree on this setting.
    pub fn differs(self, a: &UserSettings, b: &UserSettings) -> bool {
        let remember = a.remember_passwords != b.remember_passwords;
        let (a, b) = (&a.ext, &b.ext);
        match self {
            GuardedSetting::RememberPasswords => remember,
            GuardedSetting::McpServer => a.mcp != b.mcp,
            GuardedSetting::Assistant => {
                let (a, b) = (&a.ai, &b.ai);
                a.enabled != b.enabled
                    || a.base_url != b.base_url
                    || a.provider != b.provider
                    || a.send_schema != b.send_schema
                    || a.auto_run_reads != b.auto_run_reads
            }
            GuardedSetting::ExternalTools => a.external_tools != b.external_tools,
            GuardedSetting::Pin => a.lock_pin_hash != b.lock_pin_hash,
            GuardedSetting::SafetyRules => {
                a.environments != b.environments
                    || a.warn_unbounded_writes != b.warn_unbounded_writes
            }
            GuardedSetting::Privacy => {
                a.history_skip_secrets != b.history_skip_secrets || a.privacy_mode != b.privacy_mode
            }
            GuardedSetting::Locking => {
                a.lock_after_minutes != b.lock_after_minutes
                    || a.disconnect_after_minutes != b.disconnect_after_minutes
            }
        }
    }

    /// Copies this setting from `from` into `into`.
    pub fn copy(self, from: &UserSettings, into: &mut UserSettings) {
        if self == GuardedSetting::RememberPasswords {
            into.remember_passwords = from.remember_passwords;
        }
        let (from, into) = (&from.ext, &mut into.ext);
        match self {
            GuardedSetting::RememberPasswords => {}
            GuardedSetting::McpServer => into.mcp = from.mcp.clone(),
            GuardedSetting::Assistant => {
                into.ai.enabled = from.ai.enabled;
                into.ai.base_url = from.ai.base_url.clone();
                into.ai.provider = from.ai.provider;
                into.ai.send_schema = from.ai.send_schema;
                into.ai.auto_run_reads = from.ai.auto_run_reads;
            }
            GuardedSetting::ExternalTools => into.external_tools = from.external_tools.clone(),
            GuardedSetting::Pin => into.lock_pin_hash = from.lock_pin_hash.clone(),
            GuardedSetting::SafetyRules => {
                into.environments = from.environments;
                into.warn_unbounded_writes = from.warn_unbounded_writes;
            }
            GuardedSetting::Privacy => {
                into.history_skip_secrets = from.history_skip_secrets;
                into.privacy_mode = from.privacy_mode;
            }
            GuardedSetting::Locking => {
                into.lock_after_minutes = from.lock_after_minutes;
                into.disconnect_after_minutes = from.disconnect_after_minutes;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowPlacement {
    pub x: i32,
    pub y: i32,
    pub width: f32,
    pub height: f32,
    pub is_maximized: bool,
}

#[cfg(test)]
mod tests {
    use super::{GuardedSetting, UserSettings};
    use serde_json::Value;

    /// Settings (JSON paths, a prefix covers everything below it) that send data out, run
    /// statements, store secrets or weaken a protection: an import holds them back.
    const GUARDED: &[&str] = &[
        "rememberPasswords",
        "ext.mcp",
        "ext.ai.enabled",
        "ext.ai.provider",
        "ext.ai.baseUrl",
        "ext.ai.sendSchema",
        "ext.ai.autoRunReads",
        "ext.externalTools",
        "ext.lockPinHash",
        "ext.environments",
        "ext.warnUnboundedWrites",
        "ext.historySkipSecrets",
        "ext.privacyMode",
        "ext.lockAfterMinutes",
        "ext.disconnectAfterMinutes",
    ];

    /// Plain preferences an import applies at once.
    const FREE: &[&str] = &[
        "culture",
        "resultRowLimit",
        "showLineNumbers",
        "editorFontSize",
        "ext.theme",
        "ext.highContrast",
        "ext.reduceMotion",
        "ext.uiScale",
        "ext.editorFontFile",
        "ext.explorerLayout",
        "ext.welcomeShown",
        "ext.recentColors",
        "ext.tabWidth",
        "ext.insertSpaces",
        "ext.wordWrap",
        "ext.autoComplete",
        "ext.flagUnknownNames",
        "ext.dateFormat",
        "ext.thousandsSeparator",
        "ext.nullText",
        "ext.zebraRows",
        "ext.stackResults",
        "ext.panelLayouts",
        "ext.colorByType",
        "ext.statementTimeoutSeconds",
        "ext.shortcuts",
        "ext.reconnectAnswer",
        "ext.ai.model",
        "ext.updates",
    ];

    fn leaves(value: &Value, path: String, out: &mut Vec<(String, Value)>) {
        match value {
            Value::Object(map) if !map.is_empty() => {
                for (k, v) in map {
                    let p = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    leaves(v, p, out);
                }
            }
            _ => out.push((path, value.clone())),
        }
    }

    fn covered(list: &[&str], path: &str) -> bool {
        list.iter()
            .any(|p| path == *p || path.starts_with(&format!("{p}.")))
    }

    fn set(root: &mut Value, path: &str, value: Value) {
        let mut node = root;
        for part in path.split('.') {
            node = node.get_mut(part).expect("path exists");
        }
        *node = value;
    }

    /// Every settings field must be classified: a new one fails here until it is listed as
    /// guarded or free, and the guards must agree with the classification.
    #[test]
    fn every_setting_is_classified_and_the_guards_agree() {
        let base = UserSettings::default();
        let json = serde_json::to_value(&base).unwrap();
        let mut all = Vec::new();
        leaves(&json, String::new(), &mut all);
        for (path, value) in all {
            let (g, f) = (covered(GUARDED, &path), covered(FREE, &path));
            assert!(
                g != f,
                "settings field `{path}` must be listed once in GUARDED or FREE"
            );
            let changed = match value {
                Value::Bool(b) => Value::Bool(!b),
                Value::Number(n) => serde_json::json!(n.as_f64().unwrap_or(0.0) as u32 + 1),
                Value::String(s) => Value::String(format!("{s}x")),
                _ => continue,
            };
            let mut edited = json.clone();
            set(&mut edited, &path, changed);
            let Ok(other) = serde_json::from_value::<UserSettings>(edited) else {
                continue; // an enum: no free-form value to change it to
            };
            if other == base {
                continue;
            }
            let held = GuardedSetting::ALL.iter().any(|s| s.differs(&other, &base));
            assert_eq!(
                held, g,
                "`{path}`: guarded = {g}, held back by an import = {held}"
            );
            if held {
                let mut back = base.clone();
                for s in GuardedSetting::ALL {
                    s.copy(&other, &mut back);
                }
                assert_eq!(back, other, "`{path}` is copied by its guard");
            }
        }
    }
}
