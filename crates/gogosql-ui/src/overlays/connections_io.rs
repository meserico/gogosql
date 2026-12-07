//! Export and import of saved connections: a JSON file, without
//! passwords unless asked, optionally encrypted with a passphrase (AES-256-GCM).

use super::{Overlay, OverlayResult};
use crate::commands::AppCommand;
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{RichText, Ui};
use gogosql_abstractions::{ConnectionDescriptor, NotificationSeverity};

pub struct ConnectionsIo {
    export: bool,
    chosen: Vec<(ConnectionDescriptor, bool)>,
    include_secrets: bool,
    encrypt: bool,
    passphrase: String,
    dialog: Option<PendingDialog>,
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
            dialog: None,
            message: None,
        }
    }

    fn finish(&mut self, state: &mut AppState, path: std::path::PathBuf) {
        if self.export {
            let chosen: Vec<ConnectionDescriptor> = self
                .chosen
                .iter()
                .filter(|(_, c)| *c)
                .map(|(d, _)| d.clone())
                .collect();
            let registry = state.registry.clone();
            let names = |d: &ConnectionDescriptor| state.stores.secret_names(d, &registry);
            let passphrase = self.encrypt.then_some(self.passphrase.as_str());
            match gogosql_persistence::export_connections(
                &chosen,
                &names,
                self.include_secrets,
                passphrase,
            )
            .and_then(|bytes| std::fs::write(&path, bytes).map_err(Into::into))
            {
                Ok(()) => {
                    self.message = Some((
                        true,
                        tf("Connections_Exported", &[&chosen.len(), &path.display()]),
                    ))
                }
                Err(e) => self.message = Some((false, e.to_string())),
            }
        } else {
            let registry = state.registry.clone();
            // The engine's own parameters that load code (an ODBC driver by path).
            let executable = |d: &ConnectionDescriptor| {
                registry
                    .find(&d.provider_id)
                    .map(|p| p.executable_parameters(d))
                    .unwrap_or_default()
            };
            let outcome = std::fs::read(&path).map_err(Into::into).and_then(|bytes| {
                gogosql_persistence::import_connections(
                    &bytes,
                    Some(self.passphrase.as_str()),
                    &executable,
                )
            });
            match outcome {
                Ok(import) => {
                    let mut saved = 0;
                    for d in &import.connections {
                        match state.stores.save_connection(d) {
                            Ok(()) => saved += 1,
                            Err(error) => {
                                state.report(&error, "Connection_SaveFailed");
                            }
                        }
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
                        let names: Vec<&str> =
                            import.removed.iter().map(|(n, _)| n.as_str()).collect();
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
                Err(e) => self.message = Some((false, e.to_string())),
            }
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
                self.finish(state, path);
            }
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
                &crate::i18n::t("Connections_Passphrase"),
            );
        }
        if let Some((ok, message)) = &self.message {
            ui.add_space(6.0);
            ui.label(RichText::new(message).color(if *ok { p.success } else { p.danger }));
        }
        ui.add_space(12.0);
        let can = !self.export
            || (self.chosen.iter().any(|(_, c)| *c)
                && (!self.encrypt || self.passphrase.len() >= 6));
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
                    .add(AccentButton::new(label).enabled(can && self.dialog.is_none()))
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
                            t("Connections_Export"),
                            "connections.ggsconn".into(),
                            filters,
                        )
                    } else {
                        file_dialogs::open_file(
                            ui.ctx(),
                            DialogPurpose::Other("connections".into()),
                            t("Connections_Import"),
                            filters,
                        )
                    });
                }
                if widgets::button(ui, None, &t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        if self.dialog.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(150));
        }
        result
    }
}
