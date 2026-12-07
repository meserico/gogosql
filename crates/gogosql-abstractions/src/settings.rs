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

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowPlacement {
    pub x: i32,
    pub y: i32,
    pub width: f32,
    pub height: f32,
    pub is_maximized: bool,
}
