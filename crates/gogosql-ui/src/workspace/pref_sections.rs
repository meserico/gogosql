//! The Preferences dialog's further sections: appearance, editor, results, execution, safety per
//! environment, keyboard (editable shortcuts and presets), privacy and security (history, privacy
//! mode, PIN lock, idle disconnection), work sessions and the optional assistant; plus export and
//! import of the whole settings file. Each section is drawn on its own; the dialog
//! (`overlays::preferences`) hosts them in its two-pane layout.

use crate::file_dialogs::DialogPurpose;
use crate::gestures;
use crate::i18n::t;
use crate::overlays::panes::{Filter, card};
use crate::state::AppState;
use egui::{RichText, Ui};
use gogosql_abstractions::{
    AiProvider, ConfirmStatements, ConnectionEnvironment, ExplorerLayout, ExtendedSettings,
    ExternalTool, ThemeChoice, UserSettings,
};

/// View state that is not a setting.
#[derive(Default)]
pub struct PrefView {
    pin: String,
    /// The assistant's key, once read from the keychain.
    api_key: Option<String>,
    /// The keychain read of the key, off the UI thread (a locked keychain may prompt and block).
    api_key_job: Option<super::file_job::FileJob<gogosql_abstractions::GgsResult<Option<String>>>>,
    /// Why the key could not be read, with its code.
    api_key_error: Option<String>,
    /// The PIN's salted hash, computed off the UI thread (a deliberately slow derivation).
    pin_job: Option<super::file_job::FileJob<gogosql_abstractions::GgsResult<String>>>,
    /// Whether the key was edited: it is written with the other settings on Save, never on a
    /// focus change or on Cancel.
    api_key_edited: bool,
    capturing: Option<&'static str>,
    message: Option<String>,
    dialog: Option<crate::file_dialogs::PendingDialog>,
    /// The settings file being read or written off the UI thread.
    file_job: Option<super::file_job::FileJob<SettingsIo>>,
    /// The guarded settings an imported file would change, waiting for the user's answer.
    held: Option<HeldImport>,
    /// What the held card lists, built once per import.
    held_lines: Option<Vec<String>>,
    extensions: super::extensions::ExtensionsView,
    /// The keychain the dialog reads the assistant's key from; the profile's when `None`.
    secrets: Option<crate::stores::AppSecrets>,
    plugins: super::plugins::PluginsView,
    /// The clashing bindings ([`super::keymap::conflicts`]) and the bindings they were found
    /// in: worked out again only when the bindings change, not every frame.
    key_conflicts: Option<KeyConflicts>,
}

type KeyConflicts = (
    std::collections::BTreeMap<String, String>,
    std::collections::BTreeMap<&'static str, &'static str>,
);

impl PrefView {
    /// Reads the assistant's key from `secrets` instead of the profile's keychain (a headless
    /// test drives a keychain that is slow or fails).
    pub fn with_secrets(secrets: crate::stores::AppSecrets) -> Self {
        Self {
            secrets: Some(secrets),
            ..Self::default()
        }
    }

    /// Installs the PIN's hash once its derivation finished.
    pub fn poll_pin(&mut self, ext: &mut ExtendedSettings) {
        if let Some(done) = super::file_job::take_finished(&mut self.pin_job) {
            self.message = Some(match done {
                Ok(Ok(hash)) => {
                    ext.lock_pin_hash = hash;
                    t("Settings_PinSet").to_string()
                }
                Ok(Err(error)) => crate::results::file_io::error_text(&error),
                Err(lost) => lost,
            });
        }
    }

    /// Whether a PIN is still being derived (Save waits for it).
    pub fn pin_pending(&self) -> bool {
        self.pin_job.is_some()
    }

    /// The pack import of the Extensions section, as if its file had just been read.
    pub fn receive_pack(&mut self, pack: super::extensions::Pack, tools: &[ExternalTool]) {
        self.extensions.receive_pack(pack, tools);
    }

    /// A settings file just read: the one import rule applies it, holding back the guarded
    /// settings for the user's answer. Returns the message the footer shows.
    pub fn receive_settings(&mut self, file: UserSettings, edited: &mut UserSettings) -> String {
        let (applied, held) = imported_from(file, edited);
        *edited = applied;
        self.held = held;
        self.held_lines = None;
        t("Settings_Imported").to_string()
    }

    /// Writes what the dialog keeps outside the settings file (the assistant's key, in the
    /// keychain) when the user saves: on a background thread (a keychain call may block), and
    /// a failure is posted as a notification with the keychain's message.
    pub fn commit(&mut self, state: &AppState) {
        if self.api_key_edited
            && let Some(key) = self.api_key.clone()
        {
            let secrets = state.stores.app_secrets();
            let notifications = state.notifications.clone();
            let spawned = std::thread::Builder::new()
                .name("gogosql-ai-key".into())
                .spawn(move || {
                    if let Err(e) = secrets.write(super::ai::KEY_SECRET, &key) {
                        notifications.notify(crate::state::simple_notification(
                            gogosql_abstractions::NotificationSeverity::Error,
                            "Ai_KeyStoreFailed",
                            Some("Ai_KeyStoreFailedDetail"),
                            &[e.to_string()],
                        ));
                    }
                });
            if let Err(e) = spawned {
                state.notify_simple(
                    gogosql_abstractions::NotificationSeverity::Error,
                    "Ai_KeyStoreFailed",
                    Some("Ai_KeyStoreFailedDetail"),
                    &[e.to_string()],
                );
            }
        }
        self.api_key_edited = false;
    }
}

/// The sections of the dialog, in sidebar order.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub enum Section {
    #[default]
    General,
    Appearance,
    Editor,
    Results,
    Execution,
    Safety,
    Keyboard,
    Privacy,
    Sessions,
    Assistant,
    Mcp,
    Extensions,
    Plugins,
}

impl Section {
    pub const ALL: [Section; 13] = [
        Self::General,
        Self::Appearance,
        Self::Editor,
        Self::Results,
        Self::Execution,
        Self::Safety,
        Self::Keyboard,
        Self::Privacy,
        Self::Sessions,
        Self::Assistant,
        Self::Mcp,
        Self::Extensions,
        Self::Plugins,
    ];

    pub fn icon(self) -> &'static str {
        use crate::icons as i;
        match self {
            Self::General => i::SETTINGS,
            Self::Appearance => i::PALETTE,
            Self::Editor => i::EDITOR,
            Self::Results => i::TABLE,
            Self::Execution => i::PLAY,
            Self::Safety => i::SHIELD,
            Self::Keyboard => i::KEYBOARD,
            Self::Privacy => i::PRIVACY,
            Self::Sessions => i::SESSIONS,
            Self::Assistant => i::ASSISTANT,
            Self::Mcp => i::MCP,
            Self::Extensions => i::EXTENSIONS,
            Self::Plugins => i::PLUGINS,
        }
    }

    pub fn title_key(self) -> &'static str {
        match self {
            Self::General => "Settings_General",
            Self::Appearance => "Settings_Appearance",
            Self::Editor => "Settings_Editor",
            Self::Results => "Settings_Results",
            Self::Execution => "Settings_Execution",
            Self::Safety => "Settings_Environments",
            Self::Keyboard => "Settings_Keyboard",
            Self::Privacy => "Settings_Privacy",
            Self::Sessions => "WorkSession_Title",
            Self::Assistant => "Assistant_Title",
            Self::Mcp => "Mcp_Title",
            Self::Extensions => "Tools_Title",
            Self::Plugins => "Plugins_Title",
        }
    }

    /// The labels the search looks through (besides the title).
    pub fn label_keys(self) -> &'static [&'static str] {
        match self {
            Self::General => &[
                "Menu_Language",
                "Settings_RememberPasswords",
                "Info_Settings_RememberPasswords",
                "Settings_CheckUpdatesOnStart",
            ],
            Self::Appearance => &[
                "Settings_Theme",
                "Settings_HighContrast",
                "Settings_ReduceMotion",
                "Settings_UiScale",
                "Settings_EditorFontFile",
                "Settings_ExplorerLayout",
            ],
            Self::Editor => &[
                "Settings_EditorFontSize",
                "Settings_ShowLineNumbers",
                "Settings_TabWidth",
                "Settings_InsertSpaces",
                "Settings_WordWrap",
                "Settings_AutoComplete",
                "Settings_FlagUnknownNames",
            ],
            Self::Results => &[
                "Settings_RowLimit",
                "Settings_DateFormat",
                "Settings_NullText",
                "Settings_ThousandsSeparator",
                "Settings_ZebraRows",
                "Results_ViewStacked",
                "Settings_ColorByType",
            ],
            Self::Execution => &["Settings_StatementTimeout", "Settings_WarnUnbounded"],
            Self::Safety => &[
                "Safety_ConfirmNever",
                "Safety_ConfirmWrites",
                "Safety_ConfirmAll",
                "Settings_ConfirmGrid",
                "Settings_AutoCommit",
                "Settings_BlockData",
                "Settings_BlockStructure",
                "Settings_BlockScripts",
                "Settings_BlockImport",
                "Settings_DetectConcurrent",
                "Settings_IdleTransaction",
            ],
            Self::Keyboard => &["Settings_KeymapPreset"],
            Self::Privacy => &[
                "Settings_HistorySkipSecrets",
                "Settings_PrivacyMode",
                "Settings_Lock",
                "Settings_LockAfter",
                "Settings_DisconnectAfter",
            ],
            Self::Sessions => &["Settings_ReconnectAnswer"],
            Self::Assistant => &[
                "Settings_AiEnabled",
                "Settings_AiUrl",
                "Settings_AiModel",
                "Settings_AiKey",
                "Settings_AiSendSchema",
                "Settings_AiAutoRun",
            ],
            Self::Mcp | Self::Extensions | Self::Plugins => &[],
        }
    }

    /// Whether the section's title or one of its labels contains `query` (lower-cased).
    pub fn matches(self, query: &str) -> bool {
        std::iter::once(self.title_key())
            .chain(self.label_keys().iter().copied())
            .any(|k| t(k).to_lowercase().contains(query))
    }
}

/// Draws one section's settings. `f` marks the rows matching the search.
pub fn section_ui(
    ui: &mut Ui,
    section: Section,
    state: &mut AppState,
    edited: &mut UserSettings,
    view: &mut PrefView,
    f: &mut Filter,
) {
    match section {
        Section::General => general(ui, state, edited, f),
        Section::Editor => editor(ui, edited, f),
        Section::Results => results(ui, edited, f),
        _ => {}
    }
    let ext: &mut ExtendedSettings = &mut edited.ext;
    // Picked up whatever section is shown: a PIN set just before moving on is never lost.
    view.poll_pin(ext);
    match section {
        Section::Appearance => card(ui, None, |ui| {
            f.row(ui, t("Settings_Theme"), |ui| {
                for c in ThemeChoice::ALL {
                    if ui.selectable_label(ext.theme == c, t(c.key())).clicked() {
                        ext.theme = c;
                    }
                }
            });
            f.check(ui, &mut ext.high_contrast, t("Settings_HighContrast"));
            f.check(ui, &mut ext.reduce_motion, t("Settings_ReduceMotion"));
            f.row(ui, t("Settings_ExplorerLayout"), |ui| {
                let named = egui::ComboBox::from_id_salt("pref_explorer_layout")
                    .selected_text(t(ext.explorer_layout.key()))
                    .show_ui(ui, |ui| {
                        for l in ExplorerLayout::ALL {
                            ui.selectable_value(&mut ext.explorer_layout, l, t(l.key()));
                        }
                    });
                crate::widgets::name_combo(&named.response, t("Settings_ExplorerLayout"));
            });
            f.row(ui, t("Settings_UiScale"), |ui| {
                crate::widgets::name_field(
                    ui.add(egui::Slider::new(&mut ext.ui_scale, 0.75..=2.0).step_by(0.05)),
                    t("Settings_UiScale"),
                );
            });
            f.row(ui, t("Settings_EditorFontFile"), |ui| {
                crate::widgets::name_field(
                    ui.add(
                        egui::TextEdit::singleline(&mut ext.editor_font_file)
                            .hint_text("MyFont.ttf")
                            .desired_width(260.0),
                    ),
                    t("Settings_EditorFontFile"),
                );
            });
            if let Some(error) = crate::workspace::prefs::font_error() {
                let danger = crate::theme::Palette::of(ui.ctx()).danger;
                ui.colored_label(danger, error);
            }
        }),
        Section::Editor => card(ui, None, |ui| {
            f.row(ui, t("Settings_TabWidth"), |ui| {
                crate::widgets::name_field(
                    ui.add(egui::DragValue::new(&mut ext.tab_width).range(1..=16)),
                    t("Settings_TabWidth"),
                );
            });
            f.check(ui, &mut ext.insert_spaces, t("Settings_InsertSpaces"));
            f.check(ui, &mut ext.word_wrap, t("Settings_WordWrap"));
            f.check(ui, &mut ext.auto_complete, t("Settings_AutoComplete"));
            f.check(
                ui,
                &mut ext.flag_unknown_names,
                t("Settings_FlagUnknownNames"),
            );
        }),
        Section::Results => card(ui, None, |ui| {
            f.row(ui, t("Settings_DateFormat"), |ui| {
                // An invalid format is shown in the danger colour, with the reason on hover; the
                // grid keeps the standard format meanwhile.
                let valid = crate::results::grid_tools::date_format_valid(&ext.date_format);
                let danger = crate::theme::Palette::of(ui.ctx()).danger;
                let response = crate::widgets::name_field(
                    ui.add(
                        egui::TextEdit::singleline(&mut ext.date_format)
                            .hint_text("%Y-%m-%d %H:%M:%S")
                            .text_color_opt((!valid).then_some(danger))
                            .desired_width(200.0),
                    ),
                    t("Settings_DateFormat"),
                );
                if !valid {
                    crate::widgets::invalid_outline(ui, &response);
                    response.on_hover_text(t("Settings_DateFormatInvalid"));
                }
            });
            f.row(ui, t("Settings_NullText"), |ui| {
                crate::widgets::name_field(
                    ui.add(
                        egui::TextEdit::singleline(&mut ext.null_text)
                            .hint_text("NULL")
                            .desired_width(120.0),
                    ),
                    t("Settings_NullText"),
                );
            });
            f.check(
                ui,
                &mut ext.thousands_separator,
                t("Settings_ThousandsSeparator"),
            );
            f.check(ui, &mut ext.zebra_rows, t("Settings_ZebraRows"));
            f.check(ui, &mut ext.stack_results, t("Results_ViewStacked"));
            f.check(ui, &mut ext.color_by_type, t("Settings_ColorByType"));
        }),
        Section::Execution => card(ui, None, |ui| {
            f.row(ui, t("Settings_StatementTimeout"), |ui| {
                crate::widgets::name_field(
                    ui.add(
                        egui::DragValue::new(&mut ext.statement_timeout_seconds)
                            .range(0..=86_400)
                            .suffix(" s"),
                    ),
                    t("Settings_StatementTimeout"),
                );
            });
            f.check(
                ui,
                &mut ext.warn_unbounded_writes,
                t("Settings_WarnUnbounded"),
            );
        }),
        Section::Safety => {
            crate::widgets::hint(ui, t("Settings_EnvironmentsHint"));
            ui.add_space(6.0);
            for env in ConnectionEnvironment::ALL {
                let color = crate::theme::Palette::of(ui.ctx()).environment(env);
                let title = format!("{}  {}", crate::icons::ENVIRONMENT, t(env.key()));
                card(ui, None, |ui| {
                    ui.label(
                        RichText::new(title)
                            .family(crate::theme::semibold_family())
                            .color(color),
                    );
                    let r = ext.environments.of_mut(env);
                    ui.horizontal_wrapped(|ui| {
                        for c in ConfirmStatements::ALL {
                            if ui.selectable_label(r.confirm == c, t(c.key())).clicked() {
                                r.confirm = c;
                            }
                        }
                    });
                    egui::Grid::new(("pref_env_grid", env.key()))
                        .num_columns(2)
                        .spacing([24.0, 6.0])
                        .show(ui, |ui| {
                            f.check(ui, &mut r.confirm_grid_edits, t("Settings_ConfirmGrid"));
                            f.check(ui, &mut r.auto_commit, t("Settings_AutoCommit"));
                            ui.end_row();
                            f.check(ui, &mut r.block_data_edit, t("Settings_BlockData"));
                            f.check(ui, &mut r.block_structure, t("Settings_BlockStructure"));
                            ui.end_row();
                            f.check(ui, &mut r.block_scripts, t("Settings_BlockScripts"));
                            f.check(ui, &mut r.block_import, t("Settings_BlockImport"));
                            ui.end_row();
                            f.check(
                                ui,
                                &mut r.detect_concurrent_changes,
                                t("Settings_DetectConcurrent"),
                            )
                            .on_hover_text(t("Settings_DetectConcurrentTip"));
                            ui.end_row();
                        });
                    f.row(ui, t("Settings_IdleTransaction"), |ui| {
                        crate::widgets::name_field(
                            ui.add(
                                egui::DragValue::new(&mut r.idle_transaction_seconds)
                                    .range(0..=86_400)
                                    .suffix(" s"),
                            ),
                            t("Settings_IdleTransaction"),
                        );
                    });
                });
            }
        }
        Section::Keyboard => keyboard(ui, ext, view, f),
        Section::Privacy => privacy(ui, ext, view, f),
        Section::Sessions => card(ui, None, |ui| {
            f.row(ui, t("Settings_ReconnectAnswer"), |ui| {
                for (value, key) in [
                    ("", "Settings_ReconnectAsk"),
                    ("all", "WorkSession_ReconnectAll"),
                    ("none", "WorkSession_ReconnectNone"),
                ] {
                    if ui
                        .selectable_label(ext.reconnect_answer == value, t(key))
                        .clicked()
                    {
                        ext.reconnect_answer = value.to_string();
                    }
                }
            });
        }),
        Section::Assistant => assistant(ui, state, ext, view, f),
        Section::Mcp => card(ui, None, |ui| {
            super::mcp::preferences_ui(ui, state, &mut ext.mcp);
        }),
        Section::Extensions => {
            super::extensions::preferences_ui(ui, &mut ext.external_tools, &mut view.extensions);
        }
        Section::Plugins => {
            super::plugins::preferences_ui(ui, state, &mut view.plugins);
        }
        Section::General => {}
    }
}

fn general(ui: &mut Ui, state: &AppState, edited: &mut UserSettings, f: &mut Filter) {
    card(ui, None, |ui| {
        let current = gogosql_localization::current_culture();
        let cultures = gogosql_localization::supported_cultures();
        let current_name = cultures
            .iter()
            .find(|(c, _)| *c == current)
            .map(|(_, key)| t(key))
            .unwrap_or(current);
        let mut chosen = None;
        f.row(ui, t("Menu_Language"), |ui| {
            let named = egui::ComboBox::from_id_salt("pref_language")
                .selected_text(current_name)
                .width(220.0)
                .show_ui(ui, |ui| {
                    for (code, key) in cultures {
                        if ui.selectable_label(*code == current, t(key)).clicked() {
                            chosen = Some(code.to_string());
                        }
                    }
                });
            crate::widgets::name_combo(&named.response, t("Menu_Language"));
        });
        if let Some(code) = chosen {
            // Applied at once, so the dialog itself shows the choice.
            gogosql_localization::set_culture(&code);
            edited.culture = Some(code);
        }
    });
    card(ui, None, |ui| {
        f.check(
            ui,
            &mut edited.remember_passwords,
            t("Settings_RememberPasswords"),
        );
        crate::widgets::hint(ui, t("Info_Settings_RememberPasswords"));
        crate::widgets::hint(ui, t(&state.stores.secret_location_key()));
    });
    card(ui, None, |ui| {
        f.check(
            ui,
            &mut edited.ext.updates.check_on_start,
            t("Settings_CheckUpdatesOnStart"),
        );
    });
}

fn editor(ui: &mut Ui, edited: &mut UserSettings, f: &mut Filter) {
    card(ui, None, |ui| {
        f.row(ui, t("Settings_EditorFontSize"), |ui| {
            crate::widgets::name_field(
                ui.add(egui::Slider::new(&mut edited.editor_font_size, 8.0..=32.0).step_by(1.0)),
                t("Settings_EditorFontSize"),
            );
        });
        f.check(
            ui,
            &mut edited.show_line_numbers,
            t("Settings_ShowLineNumbers"),
        );
    });
}

fn results(ui: &mut Ui, edited: &mut UserSettings, f: &mut Filter) {
    card(ui, None, |ui| {
        f.row(ui, t("Settings_RowLimit"), |ui| {
            crate::widgets::name_field(
                ui.add(
                    egui::DragValue::new(&mut edited.result_row_limit)
                        .range(1..=1_000_000)
                        .speed(50.0),
                ),
                t("Settings_RowLimit"),
            );
        });
        crate::widgets::hint(ui, t("Info_Settings_RowLimit"));
    });
}

fn keyboard(ui: &mut Ui, ext: &mut ExtendedSettings, view: &mut PrefView, f: &mut Filter) {
    card(ui, None, |ui| {
        f.row(ui, t("Settings_KeymapPreset"), |ui| {
            for (name, map) in super::keymap::presets() {
                let label = if *name == "GoGoSql" { *name } else { t(name) };
                if ui.button(label).clicked() {
                    ext.shortcuts = map.clone();
                }
            }
        });
    });
    // Capturing: the next key pressed becomes the binding; Escape cancels, Backspace unbinds.
    if let Some(id) = view.capturing {
        // The key is taken out of the queue, so Ctrl+N or Ctrl+W bind instead of acting.
        let pressed = ui.input_mut(|i| {
            let found = i.events.iter().find_map(|e| match e {
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => Some((*key, *modifiers)),
                _ => None,
            });
            if let Some((key, modifiers)) = found {
                i.consume_key(modifiers, key);
            }
            found
        });
        if let Some((key, modifiers)) = pressed {
            match key {
                egui::Key::Escape => {}
                egui::Key::Backspace if modifiers.is_none() => {
                    ext.shortcuts.insert(id.to_string(), String::new());
                }
                _ => {
                    let s = super::keymap::from_event(modifiers, key);
                    ext.shortcuts.insert(id.to_string(), gestures::text(&s));
                }
            }
            view.capturing = None;
        }
    }
    if view
        .key_conflicts
        .as_ref()
        .is_none_or(|(seen, _)| *seen != ext.shortcuts)
    {
        let found = super::keymap::conflicts(&ext.shortcuts);
        view.key_conflicts = Some((ext.shortcuts.clone(), found));
    }
    let conflicts = view.key_conflicts.as_ref().map(|(_, c)| c);
    let warning = crate::theme::Palette::of(ui.ctx()).warning;
    card(ui, None, |ui| {
        egui::Grid::new("pref_keys_grid")
            .striped(true)
            .num_columns(4)
            .min_col_width(160.0)
            .show(ui, |ui| {
                for &(id, label, default) in super::keymap::bindable() {
                    let label = t(label);
                    f.frame(ui, label, |ui| ui.label(label));
                    let text: std::borrow::Cow<str> = match ext.shortcuts.get(id) {
                        _ if view.capturing == Some(id) => t("Settings_PressKeys").into(),
                        Some(s) if s.is_empty() => t("Settings_Unbound").into(),
                        Some(s) => s.as_str().into(),
                        None => gestures::text(&default).into(),
                    };
                    if ui.button(text).clicked() {
                        view.capturing = Some(id);
                    }
                    if ext.shortcuts.contains_key(id)
                        && ui.small_button(t("Settings_ResetKey")).clicked()
                    {
                        ext.shortcuts.remove(id);
                    }
                    if let Some(other) = conflicts.and_then(|c| c.get(id)) {
                        let other = super::keymap::bindable()
                            .iter()
                            .find(|(o, _, _)| o == other)
                            .map_or(*other, |(_, l, _)| t(l));
                        ui.label(
                            RichText::new(crate::i18n::tf("Settings_KeyConflict", &[&other]))
                                .size(12.0)
                                .color(warning),
                        );
                    }
                    ui.end_row();
                }
            });
    });
}

fn privacy(ui: &mut Ui, ext: &mut ExtendedSettings, view: &mut PrefView, f: &mut Filter) {
    card(ui, None, |ui| {
        f.check(
            ui,
            &mut ext.history_skip_secrets,
            t("Settings_HistorySkipSecrets"),
        );
        f.check(ui, &mut ext.privacy_mode, t("Settings_PrivacyMode"));
    });
    card(ui, Some(t("Settings_Lock")), |ui| {
        f.frame(ui, t("Settings_Lock"), |ui| {
            ui.horizontal(|ui| {
                crate::widgets::name_field(
                    ui.add(
                        egui::TextEdit::singleline(&mut view.pin)
                            .password(true)
                            .hint_text(t("Lock_Pin"))
                            .desired_width(120.0),
                    ),
                    t("Settings_Lock"),
                );
                if ui
                    .add_enabled(
                        view.pin.len() >= 4 && view.pin_job.is_none(),
                        egui::Button::new(t("Settings_SetPin")),
                    )
                    .clicked()
                {
                    let pin = std::mem::take(&mut view.pin);
                    view.pin_job = Some(super::file_job::FileJob::spawn(ui.ctx(), move || {
                        gogosql_persistence::salted_hash(&pin)
                    }));
                }
                if view.pin_job.is_some() {
                    ui.add(egui::Spinner::new());
                }
                if !ext.lock_pin_hash.is_empty() && ui.button(t("Settings_ClearPin")).clicked() {
                    ext.lock_pin_hash.clear();
                }
            });
        });
        f.row(ui, t("Settings_LockAfter"), |ui| {
            crate::widgets::name_field(
                ui.add(
                    egui::DragValue::new(&mut ext.lock_after_minutes)
                        .range(0..=1440)
                        .suffix(" min"),
                ),
                t("Settings_LockAfter"),
            );
        });
        f.row(ui, t("Settings_DisconnectAfter"), |ui| {
            crate::widgets::name_field(
                ui.add(
                    egui::DragValue::new(&mut ext.disconnect_after_minutes)
                        .range(0..=1440)
                        .suffix(" min"),
                ),
                t("Settings_DisconnectAfter"),
            );
        });
    });
}

fn assistant(
    ui: &mut Ui,
    state: &mut AppState,
    ext: &mut ExtendedSettings,
    view: &mut PrefView,
    f: &mut Filter,
) {
    let ai = &mut ext.ai;
    card(ui, None, |ui| {
        f.check(ui, &mut ai.enabled, t("Settings_AiEnabled"));
        crate::widgets::hint(ui, t("Settings_AiHint"));
    });
    card(ui, None, |ui| {
        ui.horizontal_wrapped(|ui| {
            for p in AiProvider::ALL {
                if ui.selectable_label(ai.provider == p, p.label()).clicked() {
                    ai.provider = p;
                    ai.base_url = p.default_url().to_string();
                    ai.model.clear();
                }
            }
        });
        f.row(ui, t("Settings_AiUrl"), |ui| {
            crate::widgets::name_field(
                ui.add(egui::TextEdit::singleline(&mut ai.base_url).desired_width(260.0)),
                t("Settings_AiUrl"),
            );
        });
        f.row(ui, t("Settings_AiModel"), |ui| {
            crate::widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut ai.model)
                        .hint_text(super::ai::default_model(ai.provider))
                        .desired_width(200.0),
                ),
                t("Settings_AiModel"),
            );
        });
        if let Some(done) = super::file_job::take_finished(&mut view.api_key_job) {
            match done {
                Ok(Ok(key)) => view.api_key = Some(key.unwrap_or_default()),
                Ok(Err(e)) => view.api_key_error = Some(key_read_error(&e)),
                Err(lost) => view.api_key_error = Some(lost),
            }
        }
        if view.api_key.is_none() && view.api_key_job.is_none() && view.api_key_error.is_none() {
            let secrets = view
                .secrets
                .clone()
                .unwrap_or_else(|| state.stores.app_secrets());
            view.api_key_job = Some(super::file_job::FileJob::spawn(ui.ctx(), move || {
                secrets.read(super::ai::KEY_SECRET)
            }));
        }
        f.row(ui, t("Settings_AiKey"), |ui| {
            if let Some(error) = &view.api_key_error {
                ui.colored_label(crate::theme::Palette::of(ui.ctx()).danger, error.as_str());
                if ui.button(t("Common_Retry")).clicked() {
                    view.api_key_error = None;
                }
                return;
            }
            let Some(key) = view.api_key.as_mut() else {
                ui.add(egui::Spinner::new());
                return;
            };
            if crate::widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(key)
                        .password(true)
                        .desired_width(260.0),
                ),
                t("Settings_AiKey"),
            )
            .changed()
            {
                view.api_key_edited = true;
            }
        });
    });
    card(ui, None, |ui| {
        f.check(ui, &mut ai.send_schema, t("Settings_AiSendSchema"));
        f.check(ui, &mut ai.auto_run_reads, t("Settings_AiAutoRun"));
    });
}

/// A file the user picked that is not what it should be, as a coded, localized message with the
/// parser's own words as the technical detail. Shared by the settings and pack imports.
pub fn coded_error(key: &str, code: &str, e: &dyn std::fmt::Display) -> String {
    crate::results::file_io::error_text(&gogosql_abstractions::GgsError::detailed(
        gogosql_abstractions::ErrorDetail::new(key)
            .code(code)
            .technical(e.to_string()),
    ))
}

/// A failed keychain read of the assistant's key, with its code.
fn key_read_error(e: &gogosql_abstractions::GgsError) -> String {
    coded_error("Ai_KeyReadFailed", "GGS-AI-0006", e)
}

/// The largest settings file an import reads.
const SETTINGS_FILE_LIMIT: u64 = 16 * 1024 * 1024;

/// What a settings file job reports.
enum SettingsIo {
    Exported(Result<(), String>),
    Imported(Result<Box<UserSettings>, String>),
}

/// The guarded settings, defined once next to [`UserSettings`].
pub use gogosql_abstractions::GuardedSetting as Guarded;

/// An import whose guarded settings wait for the user.
pub struct HeldImport {
    file: Box<UserSettings>,
    pub guarded: Vec<Guarded>,
}

/// The one rule of a settings import: everything in the file applies, except the guarded
/// settings, which keep the current values and are returned for the user to decide on.
pub fn imported_from(
    file: UserSettings,
    current: &UserSettings,
) -> (UserSettings, Option<HeldImport>) {
    let guarded: Vec<Guarded> = Guarded::ALL
        .into_iter()
        .filter(|g| g.differs(&file, current))
        .collect();
    let mut applied = file.clone();
    for g in &guarded {
        g.copy(current, &mut applied);
    }
    let held = (!guarded.is_empty()).then(|| HeldImport {
        file: Box::new(file),
        guarded,
    });
    (applied, held)
}

/// The lines a held import shows for external tools: every tool the import adds or changes,
/// named with the program it would start. Shared by the settings import and the pack import.
pub fn tool_changes(current: &[ExternalTool], incoming: &[ExternalTool]) -> Vec<String> {
    incoming
        .iter()
        .filter(|tool| !current.contains(tool))
        .map(|tool| {
            crate::i18n::tf_strings(
                "Settings_ImportToolLine",
                &[tool.name.clone(), tool.program.clone()],
            )
        })
        .collect()
}

/// The card of a held import: the title, one line per held item, then "Apply them too" or
/// "Keep mine". Returns the user's answer. Shared by the settings import and the pack import.
pub fn held_card(ui: &mut Ui, title: &str, lines: &[String]) -> Option<bool> {
    let mut answer = None;
    card(ui, None, |ui| {
        ui.label(RichText::new(title).strong());
        for line in lines {
            ui.label(format!("• {line}"));
        }
        ui.horizontal(|ui| {
            if ui.button(t("Settings_ImportApplyHeld")).clicked() {
                answer = Some(true);
            }
            if ui.button(t("Settings_ImportKeepHeld")).clicked() {
                answer = Some(false);
            }
        });
    });
    answer
}

impl HeldImport {
    /// What the held card lists: each guarded setting, and under the external tools each tool
    /// the file adds or changes.
    pub fn lines(&self, current: &UserSettings) -> Vec<String> {
        let mut lines = Vec::new();
        for g in &self.guarded {
            lines.push(t(g.label_key()).to_string());
            if *g == Guarded::ExternalTools {
                lines.extend(
                    tool_changes(&current.ext.external_tools, &self.file.ext.external_tools)
                        .into_iter()
                        .map(|l| format!("  {l}")),
                );
            }
        }
        lines
    }

    /// Applies the held settings too (the user agreed).
    pub fn apply(&self, into: &mut UserSettings) {
        for g in &self.guarded {
            g.copy(&self.file, into);
        }
    }
}

/// The Export and Import buttons of the footer, and the pick-up of their file dialogs.
pub fn export_import(ui: &mut Ui, edited: &mut UserSettings, view: &mut PrefView) {
    {
        let idle = view.dialog.is_none() && view.file_job.is_none();
        let json_filter = || vec![("JSON".to_string(), vec!["json".to_string()])];
        if ui
            .add_enabled(idle, egui::Button::new(t("Settings_Export")))
            .clicked()
        {
            view.dialog = Some(crate::file_dialogs::save_file(
                ui.ctx(),
                DialogPurpose::Other("settings_export".into()),
                t("Settings_Export").to_string(),
                "gogosql-settings.json".into(),
                json_filter(),
            ));
        }
        if ui
            .add_enabled(idle, egui::Button::new(t("Settings_Import")))
            .clicked()
        {
            view.dialog = Some(crate::file_dialogs::open_file(
                ui.ctx(),
                DialogPurpose::Other("settings_import".into()),
                t("Settings_Import").to_string(),
                json_filter(),
            ));
        }
    }
    // The dialogs run on their own thread; the answer is picked up here, and the file itself
    // is read or written by a job off the UI thread.
    let answer = view
        .dialog
        .as_ref()
        .and_then(|d| d.poll().map(|a| (d.purpose.clone(), a)));
    if let Some((purpose, answer)) = answer {
        view.dialog = None;
        match (purpose, answer) {
            (DialogPurpose::Other(tag), Some(path)) if tag == "settings_export" => {
                // Serialized with the write, off the UI thread.
                let settings = edited.clone();
                view.file_job = Some(super::file_job::FileJob::spawn(ui.ctx(), move || {
                    // Written whole or not at all, a failure said with its code.
                    SettingsIo::Exported(
                        serde_json::to_vec_pretty(&settings)
                            .map_err(|e| coded_error("Settings_ExportFailed", "GGS-SET-0003", &e))
                            .and_then(|json| {
                                gogosql_persistence::write_atomic(&path, &json)
                                    .map_err(|e| crate::results::file_io::error_text(&e.into()))
                            }),
                    )
                }));
            }
            (DialogPurpose::Other(tag), Some(path)) if tag == "settings_import" => {
                view.file_job = Some(super::file_job::FileJob::spawn(ui.ctx(), move || {
                    SettingsIo::Imported(
                        crate::results::file_io::read_limited(&path, SETTINGS_FILE_LIMIT)
                            .map_err(|e| crate::results::file_io::error_text(&e))
                            .and_then(|bytes| {
                                serde_json::from_slice::<UserSettings>(&bytes)
                                    .map(Box::new)
                                    .map_err(|e| {
                                        coded_error("Settings_ImportInvalid", "GGS-SET-0001", &e)
                                    })
                            }),
                    )
                }));
            }
            _ => {}
        }
    } else if view.dialog.is_some() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(200));
    }
    if let Some(done) = super::file_job::take_finished(&mut view.file_job) {
        view.message = Some(match done {
            Err(lost) => lost,
            Ok(done) => match done {
                SettingsIo::Exported(Ok(())) => t("Settings_Exported").to_string(),
                SettingsIo::Imported(Ok(file)) => view.receive_settings(*file, edited),
                SettingsIo::Exported(Err(e)) | SettingsIo::Imported(Err(e)) => e,
            },
        });
    }
    if let Some(held) = &view.held {
        // The lines are built when the import arrives, not every frame.
        let lines = view.held_lines.get_or_insert_with(|| held.lines(edited));
        if let Some(apply) = held_card(ui, t("Settings_ImportHeldTitle"), lines) {
            view.held_lines = None;
            if apply {
                held.apply(edited);
            }
            view.held = None;
        }
    }
    if let Some(m) = &view.message {
        crate::widgets::hint(ui, m.clone());
    }
}

#[cfg(test)]
mod search_tests {
    #[test]
    fn every_drawn_label_is_searchable() {
        use super::Section;
        assert!(
            Section::Editor
                .label_keys()
                .contains(&"Settings_FlagUnknownNames")
        );
        for c in gogosql_abstractions::ConfirmStatements::ALL {
            assert!(
                Section::Safety.label_keys().contains(&c.key()),
                "{}",
                c.key()
            );
        }
    }
}

#[cfg(test)]
mod import_tests {
    use super::{Guarded, imported_from};
    use gogosql_abstractions::{McpMode, UserSettings};

    #[test]
    fn an_import_holds_back_the_guarded_settings() {
        let current = UserSettings::default();
        let mut file = UserSettings {
            result_row_limit: current.result_row_limit + 7,
            ..UserSettings::default()
        };
        file.ext.mcp.set_mode(McpMode::Administrator);
        file.ext.mcp.allow_remote = true;
        file.ext.ai.base_url = "https://elsewhere.example".into();
        file.ext.ai.enabled = true;
        file.ext.ai.send_schema = true;
        file.ext.ai.auto_run_reads = true;
        file.remember_passwords = !current.remember_passwords;
        file.ext.external_tools.push(Default::default());
        file.ext.lock_pin_hash = "hash".into();
        file.ext.environments.production.block_data_edit =
            !current.ext.environments.production.block_data_edit;
        file.ext.warn_unbounded_writes = false;
        file.ext.history_skip_secrets = false;
        file.ext.privacy_mode = true;
        file.ext.lock_after_minutes = 5;
        file.ext.disconnect_after_minutes = 9;
        let (applied, held) = imported_from(file.clone(), &current);
        // Ordinary preferences apply at once.
        assert_eq!(applied.result_row_limit, file.result_row_limit);
        // Guarded ones keep the current values until the user agrees.
        assert_eq!(applied.ext.mcp, current.ext.mcp);
        assert_eq!(applied.ext.ai, current.ext.ai);
        assert_eq!(applied.remember_passwords, current.remember_passwords);
        assert!(applied.ext.external_tools.is_empty());
        assert!(applied.ext.lock_pin_hash.is_empty());
        assert_eq!(applied.ext.environments, current.ext.environments);
        assert!(applied.ext.warn_unbounded_writes && applied.ext.history_skip_secrets);
        assert!(!applied.ext.privacy_mode);
        assert_eq!(
            (
                applied.ext.lock_after_minutes,
                applied.ext.disconnect_after_minutes
            ),
            (0, 0)
        );
        let held = held.expect("guarded settings are listed");
        assert_eq!(held.guarded, Guarded::ALL.to_vec());
        let mut agreed = applied.clone();
        held.apply(&mut agreed);
        assert_eq!(agreed, file);
        // A file with nothing guarded asks nothing.
        assert!(imported_from(current.clone(), &current).1.is_none());
    }
}
