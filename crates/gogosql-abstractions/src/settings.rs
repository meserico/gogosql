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
    /// The assistant's provider and address (where the API key is sent).
    AssistantAddress,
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
    pub const ALL: [GuardedSetting; 7] = [
        GuardedSetting::McpServer,
        GuardedSetting::AssistantAddress,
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
            GuardedSetting::AssistantAddress => "Settings_ImportGuardAi",
            GuardedSetting::ExternalTools => "Settings_ImportGuardTools",
            GuardedSetting::Pin => "Settings_ImportGuardPin",
            GuardedSetting::SafetyRules => "Settings_ImportGuardSafety",
            GuardedSetting::Privacy => "Settings_ImportGuardPrivacy",
            GuardedSetting::Locking => "Settings_ImportGuardLocking",
        }
    }

    /// Whether `a` and `b` disagree on this setting.
    pub fn differs(self, a: &UserSettings, b: &UserSettings) -> bool {
        let (a, b) = (&a.ext, &b.ext);
        match self {
            GuardedSetting::McpServer => a.mcp != b.mcp,
            GuardedSetting::AssistantAddress => {
                a.ai.base_url != b.ai.base_url || a.ai.provider != b.ai.provider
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
        let (from, into) = (&from.ext, &mut into.ext);
        match self {
            GuardedSetting::McpServer => into.mcp = from.mcp.clone(),
            GuardedSetting::AssistantAddress => {
                into.ai.base_url = from.ai.base_url.clone();
                into.ai.provider = from.ai.provider;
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
