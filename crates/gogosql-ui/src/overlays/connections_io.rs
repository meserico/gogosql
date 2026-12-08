//! Export and import of saved connections: a JSON file, without
//! passwords unless asked, optionally encrypted with a passphrase (AES-256-GCM).

use super::{Overlay, OverlayResult};
use crate::commands::AppCommand;
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ConnectionDescriptor, GgsResult,
    NotificationSeverity,
};

/// The shortest passphrase accepted, in characters (not bytes).
const MIN_PASSPHRASE_CHARS: usize = 6;

/// A passphrase whose bytes are overwritten when it is dropped.
struct Passphrase(String);

impl Drop for Passphrase {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// Overwrites a secret's bytes, then empties it.
fn wipe(text: &mut String) {
    let mut bytes = std::mem::take(text).into_bytes();
    bytes.fill(0);
    // Kept observable, so the fill is not dropped as a dead store.
    std::hint::black_box(&bytes);
}

/// Why an export passphrase cannot be used yet (the reason key), or `None` when it can.
fn passphrase_problem(passphrase: &str, again: &str) -> Option<&'static str> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        Some("Connections_PassphraseTooShort")
    } else if passphrase != again {
        Some("Connections_PassphraseMismatch")
    } else {
        None
    }
}

/// What the background work of the dialog hands back.
enum Outcome {
    /// How many connections were written, and where.
    Exported(usize, std::path::PathBuf),
    /// The file read, how many of its connections were saved, and why the others were not.
    Imported(
        gogosql_persistence::ConnectionImport,
        usize,
        Vec<gogosql_abstractions::GgsError>,
    ),
}

pub struct ConnectionsIo {
    export: bool,
    chosen: Vec<(ConnectionDescriptor, bool)>,
    include_secrets: bool,
    encrypt: bool,
    passphrase: String,
    /// The passphrase typed again (export only): a typo would make the file unreadable.
    passphrase_again: String,
    dialog: Option<PendingDialog>,
    /// The export or import running: the passphrase key derivation and the file are handled
    /// on the task service, never on the UI thread.
    working: Option<Pending<Outcome>>,
    message: Option<(bool, String)>,
}

impl ConnectionsIo {
    pub fn new(state: &AppState, export: bool) -> Self {
        Self {
            export,
            chosen: state
                .saved_connections
                .iter()
                .map(|d| (d.clone(), true))
                .collect(),
            include_secrets: false,
            encrypt: false,
            passphrase: String::new(),
            passphrase_again: String::new(),
            dialog: None,
            working: None,
            message: None,
        }
    }

    /// Starts writing or reading the file the user chose.
    fn start(&mut self, state: &AppState, path: std::path::PathBuf) {
        self.message = None;
        // Moved into the task, not copied: the dialog keeps no passphrase once the work starts.
        let passphrase = Passphrase(std::mem::take(&mut self.passphrase));
        wipe(&mut self.passphrase_again);
        if self.export {
            let registry = state.registry.clone();
            let chosen: Vec<(ConnectionDescriptor, Vec<String>)> = self
                .chosen
                .iter()
                .filter(|(_, c)| *c)
                .map(|(d, _)| (d.clone(), state.stores.secret_names(d, &registry)))
                .collect();
            let include_secrets = self.include_secrets;
            let encrypt = self.encrypt;
            let task = BackgroundTaskDescriptor::new("Connections_Export")
                .category(BackgroundTaskCategory::Export);
            self.working = Some(state.spawn(task, move |_, cancel| {
                let names = |d: &ConnectionDescriptor| {
                    chosen
                        .iter()
                        .find(|(c, _)| c.id == d.id)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_default()
                };
                let descriptors: Vec<ConnectionDescriptor> =
                    chosen.iter().map(|(d, _)| d.clone()).collect();
                let bytes = gogosql_persistence::export_connections(
                    &descriptors,
                    &names,
                    include_secrets,
                    encrypt.then_some(passphrase.0.as_str()),
                )?;
                // Closing the dialog during the key derivation leaves no file behind.
                cancel.check()?;
                std::fs::write(&path, bytes)?;
                Ok(Outcome::Exported(descriptors.len(), path))
            }));
        } else {
            let registry = state.registry.clone();
            let saver = state.stores.connection_saver();
            let task = BackgroundTaskDescriptor::new("Connections_Import")
                .category(BackgroundTaskCategory::Import);
            self.working = Some(state.spawn(task, move |_, cancel| {
                // The engine's own parameters that load code (an ODBC driver by path).
                let executable = |d: &ConnectionDescriptor| {
                    registry
                        .find(&d.provider_id)
                        .map(|p| p.executable_parameters(d))
                        .unwrap_or_default()
                };
                let bytes = std::fs::read(&path)?;
                let import = gogosql_persistence::import_connections(
                    &bytes,
                    Some(passphrase.0.as_str()),
                    &executable,
                )?;
                // Saved here, off the UI thread: a large file never stalls the window.
                let mut saved = 0;
                let mut failed = Vec::new();
                for d in &import.connections {
                    cancel.check()?;
                    match saver.save(d) {
                        Ok(()) => saved += 1,
                        Err(error) => failed.push(error),
                    }
                }
                Ok(Outcome::Imported(import, saved, failed))
            }));
        }
    }

    fn finish(&mut self, state: &mut AppState, outcome: GgsResult<Outcome>) {
        match outcome {
            Ok(Outcome::Exported(count, path)) => {
                self.message = Some((true, tf("Connections_Exported", &[&count, &path.display()])))
            }
            Ok(Outcome::Imported(import, saved, failed)) => {
                for error in &failed {
                    state.report(error, "Connection_SaveFailed");
                }
                state.send(AppCommand::ReloadSavedConnections);
                state.notify_simple(
                    NotificationSeverity::Success,
                    "Connections_ImportedTitle",
                    Some("Connections_Imported"),
                    &[saved.to_string()],
                );
                let mut text = tf("Connections_Imported", &[&saved]);
                if !import.removed.is_empty() {
                    // Settings that would run a command or SQL on connect are never
                    // imported; the user is told which connections had them.
                    let names: Vec<&str> = import.removed.iter().map(|(n, _)| n.as_str()).collect();
                    text.push('\n');
                    text.push_str(&tf(
                        "Connections_ImportRemovedExecutable",
                        &[&names.join(", ")],
                    ));
                    state.notify_simple(
                        NotificationSeverity::Warning,
                        "Connections_ImportedTitle",
                        Some("Connections_ImportRemovedExecutable"),
                        &[names.join(", ")],
                    );
                }
                self.message = Some((true, text));
            }
            Err(error) if error.is_cancelled() => {}
            Err(error) => {
                let key = if self.export {
                    "Connections_ExportFailed"
                } else {
                    "Connections_ImportFailed"
                };
                self.message = Some((false, super::error_message(state, &error, key)));
            }
        }
    }
}

/// An export or import still running ends with the dialog.
impl Drop for ConnectionsIo {
    fn drop(&mut self) {
        if let Some(working) = &self.working {
            working.cancel();
        }
    }
}

impl Overlay for ConnectionsIo {
    fn width(&self) -> f32 {
        500.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        if let Some(dialog) = &self.dialog
            && let Some(answer) = dialog.poll()
        {
            self.dialog = None;
            if let Some(path) = answer {
                self.start(state, path);
            }
        }
        if let Some(outcome) = crate::tasks::take_finished(&mut self.working) {
            self.finish(state, outcome);
        }
        let title = if self.export {
            "Connections_Export"
        } else {
            "Connections_Import"
        };
        ui.label(
            RichText::new(t(title))
                .size(20.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(8.0);
        if self.export {
            egui::ScrollArea::vertical()
                .max_height(220.0)
                .show(ui, |ui| {
                    for (d, chosen) in &mut self.chosen {
                        ui.checkbox(chosen, crate::workspace::connection_name(d));
                    }
                });
            ui.add_space(6.0);
            ui.checkbox(&mut self.include_secrets, t("Connections_IncludePasswords"));
            if self.include_secrets && !self.encrypt {
                widgets::hint(ui, t("Connections_PasswordsPlainWarning"));
            }
            ui.checkbox(&mut self.encrypt, t("Connections_Encrypt"));
        } else {
            widgets::hint(ui, t("Connections_ImportHint"));
        }
        if self.encrypt || !self.export {
            crate::workspace::keyboard::named(
                ui.add(
                    egui::TextEdit::singleline(&mut self.passphrase)
                        .password(true)
                        .hint_text(t("Connections_Passphrase"))
                        .desired_width(f32::INFINITY),
                ),
                crate::i18n::t("Connections_Passphrase"),
            );
            if self.export {
                crate::workspace::keyboard::named(
                    ui.add(
                        egui::TextEdit::singleline(&mut self.passphrase_again)
                            .password(true)
                            .hint_text(t("Connections_PassphraseAgain"))
                            .desired_width(f32::INFINITY),
                    ),
                    crate::i18n::t("Connections_PassphraseAgain"),
                );
                if !self.passphrase.is_empty()
                    && let Some(key) = passphrase_problem(&self.passphrase, &self.passphrase_again)
                {
                    ui.label(RichText::new(t(key)).size(12.0).color(p.warning));
                }
            }
        }
        if let Some((ok, message)) = &self.message {
            ui.add_space(6.0);
            ui.label(RichText::new(message).color(if *ok { p.success } else { p.danger }));
        }
        ui.add_space(12.0);
        let can = !self.export
            || (self.chosen.iter().any(|(_, c)| *c)
                && (!self.encrypt
                    || passphrase_problem(&self.passphrase, &self.passphrase_again).is_none()));
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), super::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let label = if self.export {
                    t("Connections_ExportChoose")
                } else {
                    t("Connections_ImportChoose")
                };
                if ui
                    .add(
                        AccentButton::new(label)
                            .enabled(can && self.dialog.is_none() && self.working.is_none()),
                    )
                    .clicked()
                {
                    let filters = vec![(
                        "GoGoSql".to_string(),
                        vec!["ggsconn".to_string(), "json".to_string()],
                    )];
                    self.dialog = Some(if self.export {
                        file_dialogs::save_file(
                            ui.ctx(),
                            DialogPurpose::Other("connections".into()),
                            t("Connections_Export").to_string(),
                            "connections.ggsconn".into(),
                            filters,
                        )
                    } else {
                        file_dialogs::open_file(
                            ui.ctx(),
                            DialogPurpose::Other("connections".into()),
                            t("Connections_Import").to_string(),
                            filters,
                        )
                    });
                }
                if widgets::button(ui, None, t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
                if self.working.is_some() {
                    widgets::indeterminate_bar(ui, 80.0, 4.0);
                }
            },
        );
        if self.dialog.is_some() || self.working.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(150));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{passphrase_problem, wipe};

    #[test]
    fn the_passphrase_counts_characters_and_must_be_typed_twice() {
        // Three accented letters are six bytes but three characters.
        assert!(passphrase_problem("èàù", "èàù").is_some());
        assert_eq!(
            passphrase_problem("secret", "secreT"),
            Some("Connections_PassphraseMismatch")
        );
        assert_eq!(passphrase_problem("sécrèt", "sécrèt"), None);
        let mut s = String::from("secret");
        wipe(&mut s);
        assert!(s.is_empty());
    }
}
