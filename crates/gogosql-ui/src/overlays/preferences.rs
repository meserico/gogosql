//! The Preferences dialog: a sidebar of sections with a search field that
//! looks through every section, the selected section's settings in cards on the right, and a
//! fixed footer with Export, Import, Cancel and Save. Language, appearance, keys, font size and
//! line numbers apply at once; Cancel puts back what was there when the dialog opened, the
//! language included. The last section shown and the dialog's size are remembered.

use super::panes::{self, Filter};
use super::{Overlay, OverlayResult};
use crate::i18n::t;
use crate::state::AppState;
use crate::theme::Palette;
use crate::widgets::{self, AccentButton};
use crate::workspace::pref_sections::{self, Section};
use egui::{Id, RichText, Ui, Vec2};
use gogosql_abstractions::UserSettings;

/// Where the last section and size are kept between openings (egui memory, persisted).
const MEMORY: &str = "preferences_dialog";

/// **Memento** (GoF): `original` is the settings as the dialog found them and `previewed` what
/// it last put on show; only the difference between them is ever written over the live
/// settings, so whatever else changes them while the dialog is open (a remembered answer, the
/// privacy toggle) is kept by the preview, by Save and by Cancel alike.
pub struct Preferences {
    original: UserSettings,
    original_culture: String,
    edited: UserSettings,
    /// What the live settings were last given from `edited`, for the preview.
    previewed: UserSettings,
    more: pref_sections::PrefView,
    section: Section,
    size: Vec2,
    search: String,
    filter: Filter,
    /// Per section, whether it matches the search; refreshed only when the query changes.
    matches: [bool; Section::ALL.len()],
}

impl Preferences {
    pub fn new(state: &AppState) -> Self {
        let (section, size) = state
            .ctx
            .data_mut(|d| d.get_persisted::<(Section, Vec2)>(Id::unique(MEMORY)))
            .unwrap_or((Section::General, Vec2::new(940.0, 640.0)));
        Self {
            original: state.settings.clone(),
            original_culture: gogosql_localization::current_culture().to_string(),
            edited: state.settings.clone(),
            previewed: state.settings.clone(),
            more: Default::default(),
            section,
            size,
            search: String::new(),
            filter: Filter::default(),
            matches: [true; Section::ALL.len()],
        }
    }

    /// Puts back what the dialog changed, and only that.
    fn restore(&self, state: &mut AppState) {
        state.settings = merge_changes(&state.settings, &self.previewed, &self.original);
        gogosql_localization::set_culture(&self.original_culture);
        crate::workspace::prefs::apply(&state.ctx, &state.settings);
    }

    fn remember(&self, ctx: &egui::Context) {
        ctx.data_mut(|d| d.insert_persisted(Id::unique(MEMORY), (self.section, self.size)));
    }

    /// The search changed: re-match the sections and jump to the first that matches.
    fn search_changed(&mut self) {
        self.filter.query = self.search.trim().to_lowercase();
        self.filter.jump = !self.filter.query.is_empty();
        for (i, s) in Section::ALL.iter().enumerate() {
            self.matches[i] = self.filter.query.is_empty() || s.matches(&self.filter.query);
        }
        let current = Section::ALL
            .iter()
            .position(|s| *s == self.section)
            .unwrap_or(0);
        if !self.matches[current]
            && let Some(i) = self.matches.iter().position(|m| *m)
        {
            self.section = Section::ALL[i];
        }
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        if widgets::search_field(
            ui,
            &mut self.search,
            t("Settings_SearchPlaceholder"),
            ui.available_width(),
        )
        .changed()
        {
            self.search_changed();
        }
        ui.add_space(10.0);
        let mut any = false;
        egui::ScrollArea::vertical()
            .id_salt("pref_sidebar")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (i, section) in Section::ALL.iter().enumerate() {
                    if !self.matches[i] {
                        continue;
                    }
                    any = true;
                    if panes::sidebar_item(
                        ui,
                        self.section == *section,
                        section.icon(),
                        t(section.title_key()),
                        false,
                        false,
                    )
                    .clicked()
                    {
                        self.section = *section;
                        self.filter.jump = !self.filter.query.is_empty();
                    }
                }
                if !any {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(t("Settings_NoMatches"))
                            .size(12.0)
                            .color(p.ink_muted),
                    );
                }
            });
    }
}

/// `current` with every setting that differs between `original` and `edited` taken from
/// `edited`, compared field by field inside nested groups (`ext`), so a change to one
/// preference never carries its neighbours' old values along.
pub fn merge_changes(
    current: &UserSettings,
    original: &UserSettings,
    edited: &UserSettings,
) -> UserSettings {
    let (
        Ok(serde_json::Value::Object(mut merged)),
        Ok(serde_json::Value::Object(before)),
        Ok(serde_json::Value::Object(after)),
    ) = (
        serde_json::to_value(current),
        serde_json::to_value(original),
        serde_json::to_value(edited),
    )
    else {
        return edited.clone();
    };
    merge_objects(&mut merged, &before, after);
    serde_json::from_value(serde_json::Value::Object(merged)).unwrap_or_else(|_| edited.clone())
}

/// Writes into `merged` every value of `after` that differs from `before`, descending into
/// objects present on both sides, and removes every key that `before` had and `after` dropped
/// (a shortcut reset, for example).
fn merge_objects(
    merged: &mut serde_json::Map<String, serde_json::Value>,
    before: &serde_json::Map<String, serde_json::Value>,
    after: serde_json::Map<String, serde_json::Value>,
) {
    use serde_json::Value;
    for key in before.keys() {
        if !after.contains_key(key) {
            merged.remove(key);
        }
    }
    for (key, value) in after {
        match (before.get(&key), value, merged.get_mut(&key)) {
            (Some(b), a, _) if *b == a => {}
            (Some(Value::Object(b)), Value::Object(a), Some(Value::Object(m))) => {
                merge_objects(m, b, a);
            }
            (_, a, _) => {
                merged.insert(key, a);
            }
        }
    }
}

/// Keeps values a user typed inside what the application can work with.
pub fn clamp(settings: &mut UserSettings) {
    settings.result_row_limit = settings.result_row_limit.clamp(1, 1_000_000);
    settings.editor_font_size = settings.editor_font_size.clamp(8.0, 32.0);
}

impl Overlay for Preferences {
    fn width(&self) -> f32 {
        self.size.x
    }

    fn panes_size(&mut self) -> Option<&mut Vec2> {
        Some(&mut self.size)
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let mut result = OverlayResult::Keep;
        let section = self.section;
        let title = t(section.title_key());
        let mut data = (&mut *self, &mut *state);
        let decision = panes::show(
            ui,
            (224.0, title),
            section,
            &mut data,
            |ui, (me, _)| me.sidebar(ui),
            |ui, (me, state)| {
                let Preferences {
                    edited,
                    more,
                    filter,
                    ..
                } = &mut **me;
                pref_sections::section_ui(ui, section, state, edited, more, filter);
            },
            |ui, (me, _)| {
                pref_sections::export_import(ui, &mut me.edited, &mut me.more);
                // Save waits for a PIN still being derived, so it is never dropped.
                let pin_pending = me.more.pin_pending();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            AccentButton::new(t("Common_Save"))
                                .min_width(90.0)
                                .enabled(!pin_pending),
                        )
                        .clicked()
                    {
                        return Some(true);
                    }
                    if widgets::button(ui, None, t("Common_Cancel")).clicked() {
                        return Some(false);
                    }
                    None
                })
                .inner
            },
        );

        // Appearance, keys, font size and line numbers show at once, so they can be judged
        // before saving: applied when they change, never copied per frame.
        clamp(&mut self.edited);
        if self.edited != self.previewed {
            state.settings = merge_changes(&state.settings, &self.previewed, &self.edited);
            self.previewed.clone_from(&self.edited);
        }

        match decision {
            Some(true) => {
                // Only what this dialog changed is written over the current settings: anything
                // else that moved while it was open (layout, recent files) is kept.
                state.settings = merge_changes(&state.settings, &self.original, &self.edited);
                state.save_settings();
                self.more.commit(state);
                self.remember(ui.ctx());
                result = OverlayResult::Close;
            }
            Some(false) => {
                self.restore(state);
                self.remember(ui.ctx());
                result = OverlayResult::Close;
            }
            None => {}
        }
        result
    }

    fn cancel(&mut self, state: &mut AppState) -> bool {
        self.restore(state);
        self.remember(&state.ctx);
        true
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn values_are_clamped() {
        let mut s = gogosql_abstractions::UserSettings {
            result_row_limit: 0,
            editor_font_size: 99.0,
            ..Default::default()
        };
        super::clamp(&mut s);
        assert_eq!(s.result_row_limit, 1);
        assert_eq!(s.editor_font_size, 32.0);
    }

    #[test]
    fn saving_keeps_settings_changed_elsewhere() {
        let original = gogosql_abstractions::UserSettings::default();
        let mut edited = original.clone();
        edited.show_line_numbers = !original.show_line_numbers;
        let mut current = original.clone();
        current.editor_font_size = original.editor_font_size + 3.0;
        let merged = crate::overlays::preferences::merge_changes(&current, &original, &edited);
        assert_eq!(merged.show_line_numbers, edited.show_line_numbers);
        assert_eq!(merged.editor_font_size, current.editor_font_size);
    }

    #[test]
    fn saving_keeps_extended_settings_changed_elsewhere() {
        let original = gogosql_abstractions::UserSettings::default();
        let mut edited = original.clone();
        edited.ext.privacy_mode = !original.ext.privacy_mode;
        let mut current = original.clone();
        current.ext.reconnect_answer = "all".into();
        let merged = crate::overlays::preferences::merge_changes(&current, &original, &edited);
        assert_eq!(merged.ext.privacy_mode, edited.ext.privacy_mode);
        assert_eq!(merged.ext.reconnect_answer, "all");
        // Cancel puts back only what the dialog changed.
        let restored = crate::overlays::preferences::merge_changes(&merged, &edited, &original);
        assert_eq!(restored.ext.privacy_mode, original.ext.privacy_mode);
        assert_eq!(restored.ext.reconnect_answer, "all");
    }

    #[test]
    fn a_removed_shortcut_is_removed_by_the_merge() {
        let mut original = gogosql_abstractions::UserSettings::default();
        original
            .ext
            .shortcuts
            .insert("cmd.a".into(), "Ctrl+K".into());
        original
            .ext
            .shortcuts
            .insert("cmd.b".into(), "Ctrl+J".into());
        let current = original.clone();
        let mut edited = original.clone();
        edited.ext.shortcuts.remove("cmd.a");
        let merged = crate::overlays::preferences::merge_changes(&current, &original, &edited);
        assert!(!merged.ext.shortcuts.contains_key("cmd.a"));
        assert_eq!(
            merged.ext.shortcuts.get("cmd.b").map(String::as_str),
            Some("Ctrl+J")
        );
    }
}
