//! Recent exports and recent imports:
//! the transfers that ran, newest first. Repeating one opens its wizard on the summary with the
//! same choices (nothing runs until the user presses Export or Import). The connection is the
//! open one with the same identity, else (imports: or the same name) the saved one, opened now.
//! The import history also opens and saves `.ggsimport` definition files.

use super::{Overlay, OverlayResult};
use crate::commands::AppCommand;
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::{self, Palette};
use crate::widgets::{self, IconButton};
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ConnectionDescriptor, ExportContent,
    ExportHistoryEntry, ImportHistoryEntry, Notification, NotificationSeverity, import_definition,
};
use gogosql_data::Session;
use std::sync::Arc;
use std::time::Duration;

const NAMES_SHOWN: usize = 3;

/// What a history row says about an export: its objects, then connection · what · when · rows.
pub fn export_title(entry: &ExportHistoryEntry) -> String {
    let names: Vec<String> = entry
        .objects
        .iter()
        .map(
            |o| match o.schema_name.as_deref().filter(|s| !s.is_empty()) {
                Some(s) => format!("{s}.{}", o.name),
                None => o.name.clone(),
            },
        )
        .collect();
    if names.is_empty() {
        return t("Wizard_Export_FromQuery");
    }
    let mut title = names
        .iter()
        .take(NAMES_SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > NAMES_SHOWN {
        title.push(' ');
        title.push_str(&tf("ExportHistory_More", &[&(names.len() - NAMES_SHOWN)]));
    }
    title
}

fn when(at: Option<chrono::DateTime<chrono::Utc>>) -> String {
    at.map(|a| {
        a.with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string()
    })
    .unwrap_or_default()
}

fn format_name(state: &AppState, id: Option<&str>) -> String {
    match id {
        Some(id) => state
            .transfer
            .registry()
            .find(id)
            .map(|f| t(f.display_name_key()))
            .unwrap_or_else(|| id.to_string()),
        None => "-".into(),
    }
}

fn export_details(state: &AppState, entry: &ExportHistoryEntry) -> String {
    let what = match entry.content {
        ExportContent::Structure => t("Wizard_Export_ContentStructure"),
        ExportContent::StructureAndData => t("Wizard_Export_ContentStructureAndData"),
        ExportContent::Data => format_name(state, entry.format_id.as_deref()),
    };
    let mut parts = vec![entry.connection_name.clone(), what, when(entry.exported_at)];
    if entry.content != ExportContent::Structure {
        parts.push(tf("ExportHistory_Rows", &[&entry.row_count]));
    }
    parts.join(" · ")
}

fn import_details(state: &AppState, entry: &ImportHistoryEntry) -> String {
    [
        entry.connection_name.clone(),
        format_name(state, Some(&entry.format_id)),
        entry.target_table.clone(),
        when(entry.imported_at),
        tf("ExportHistory_Rows", &[&entry.row_count]),
    ]
    .join(" · ")
}

/// The open session for a connection, by identity, else (when `by_name`) by name.
fn open_session(
    state: &AppState,
    id: uuid::Uuid,
    name: &str,
    by_name: bool,
) -> Option<Arc<Session>> {
    let sessions: Vec<Arc<Session>> = state
        .sessions()
        .into_iter()
        .filter(|s| s.is_open())
        .collect();
    sessions
        .iter()
        .find(|s| s.descriptor().id == id)
        .or_else(|| {
            if by_name {
                sessions
                    .iter()
                    .find(|s| s.descriptor().display_name.eq_ignore_ascii_case(name))
            } else {
                None
            }
        })
        .cloned()
}

fn saved_connection(
    state: &AppState,
    id: uuid::Uuid,
    name: &str,
    by_name: bool,
) -> Option<ConnectionDescriptor> {
    state
        .saved_connections
        .iter()
        .find(|d| d.id == id)
        .or_else(|| {
            if by_name {
                state
                    .saved_connections
                    .iter()
                    .find(|d| d.display_name.eq_ignore_ascii_case(name))
            } else {
                None
            }
        })
        .cloned()
}

fn connect(state: &AppState, descriptor: ConnectionDescriptor) -> Pending<Arc<Session>> {
    let manager = state.connections.clone();
    let task = BackgroundTaskDescriptor::new("Connection_Opening")
        .category(BackgroundTaskCategory::Connection)
        .args(&[&descriptor.display_name]);
    state.spawn(task, move |_, cancel| manager.connect(&descriptor, cancel))
}

enum Repeat {
    Export(ExportHistoryEntry),
    Import(ImportHistoryEntry),
}

/// Starts repeating a transfer: the wizard opens at once when its connection is open, after the
/// connection opens when it is only saved. Returns the connect to wait for, if any.
fn repeat(state: &mut AppState, what: Repeat) -> Option<(Pending<Arc<Session>>, Repeat)> {
    match what {
        Repeat::Export(entry) => {
            if let Some(session) =
                open_session(state, entry.connection_id, &entry.connection_name, false)
            {
                let wizard = super::export_wizard::ExportWizard::restore(state, session, entry);
                state.send(AppCommand::ShowOverlay(Box::new(wizard)));
                return None;
            }
            match saved_connection(state, entry.connection_id, &entry.connection_name, false) {
                Some(descriptor) => Some((connect(state, descriptor), Repeat::Export(entry))),
                None => {
                    state.notify(
                        Notification::new(
                            "ExportHistory_ConnectionGoneTitle",
                            NotificationSeverity::Warning,
                        )
                        .message("ExportHistory_ConnectionGone", &[&entry.connection_name])
                        .dismiss_after(Duration::from_secs(8)),
                    );
                    None
                }
            }
        }
        Repeat::Import(entry) => {
            if let Some(session) =
                open_session(state, entry.connection_id, &entry.connection_name, true)
            {
                let wizard =
                    super::import_wizard::ImportWizard::restore(state, Some(session), entry);
                state.send(AppCommand::ShowOverlay(Box::new(wizard)));
                return None;
            }
            match saved_connection(state, entry.connection_id, &entry.connection_name, true) {
                Some(descriptor) => Some((connect(state, descriptor), Repeat::Import(entry))),
                None => {
                    // The rest of the import is still worth having: the wizard opens on the
                    // target, where the user picks the connection to use instead.
                    state.notify(
                        Notification::new(
                            "ImportHistory_ConnectionNotFoundTitle",
                            NotificationSeverity::Warning,
                        )
                        .message(
                            "ImportHistory_ConnectionNotFound",
                            &[&entry.connection_name],
                        )
                        .dismiss_after(Duration::from_secs(10)),
                    );
                    let wizard = super::import_wizard::ImportWizard::restore(state, None, entry);
                    state.send(AppCommand::ShowOverlay(Box::new(wizard)));
                    None
                }
            }
        }
    }
}

/// The two histories share a dialog: only the list and the extra buttons differ.
pub enum HistoryKind {
    Export(Vec<ExportHistoryEntry>),
    Import(Vec<ImportHistoryEntry>),
}

pub struct TransferHistory {
    kind: HistoryKind,
    connecting: Option<(Pending<Arc<Session>>, Repeat)>,
    dialog: Option<PendingDialog>,
}

impl TransferHistory {
    pub fn exports(state: &AppState) -> Self {
        let entries = state.stores.exports().load().unwrap_or_else(|error| {
            state.report(&error, "ExportHistory_LoadFailed");
            Vec::new()
        });
        Self {
            kind: HistoryKind::Export(entries),
            connecting: None,
            dialog: None,
        }
    }

    pub fn imports(state: &AppState) -> Self {
        let entries = state.stores.imports().load().unwrap_or_else(|error| {
            state.report(&error, "ImportHistory_LoadFailed");
            Vec::new()
        });
        Self {
            kind: HistoryKind::Import(entries),
            connecting: None,
            dialog: None,
        }
    }

    fn poll(&mut self, state: &mut AppState) -> bool {
        if let Some((pending, _)) = &self.connecting
            && let Some(result) = pending.poll()
        {
            let (_, what) = self.connecting.take().expect("checked above");
            // A failure is reported by the task service.
            if let Ok(session) = result {
                state.send(AppCommand::Connected {
                    session: session.clone(),
                    open_editor: false,
                });
                match what {
                    Repeat::Export(entry) => {
                        let wizard =
                            super::export_wizard::ExportWizard::restore(state, session, entry);
                        state.send(AppCommand::ShowOverlay(Box::new(wizard)));
                    }
                    Repeat::Import(entry) => {
                        let wizard = super::import_wizard::ImportWizard::restore(
                            state,
                            Some(session),
                            entry,
                        );
                        state.send(AppCommand::ShowOverlay(Box::new(wizard)));
                    }
                }
                return true;
            }
        }
        if let Some(dialog) = &self.dialog
            && let Some(answer) = dialog.poll()
        {
            self.dialog = None;
            if let Some(path) = answer {
                match import_definition::read(&path) {
                    Ok(entry) => {
                        self.connecting = repeat(state, Repeat::Import(entry));
                        return self.connecting.is_none();
                    }
                    Err(error) => {
                        state.report(&error.into(), "ImportDefinition_OpenFailed");
                    }
                }
            }
        }
        false
    }
}

impl Overlay for TransferHistory {
    fn width(&self) -> f32 {
        640.0
    }

    fn cancel(&mut self, state: &mut AppState) -> bool {
        if let Some((connect, _)) = self.connecting.take() {
            // A connection that opens after all is closed by the shell.
            connect.cancel();
            state.abandoned_connects.push(connect);
        }
        true
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        if self.poll(state) {
            return OverlayResult::Close;
        }
        let p = Palette::of(ui.ctx());
        let (title, intro, empty) = match &self.kind {
            HistoryKind::Export(_) => (
                "ExportHistory_Title",
                "ExportHistory_Intro",
                "ExportHistory_Empty",
            ),
            HistoryKind::Import(_) => (
                "ImportHistory_Title",
                "ImportHistory_Intro",
                "ImportHistory_Empty",
            ),
        };
        ui.label(
            RichText::new(format!("{}  {}", icons::HISTORY, t(title)))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(4.0);
        widgets::hint(ui, t(intro));
        ui.add_space(8.0);

        let busy = self.connecting.is_some();
        let mut repeat_this = None;
        let mut delete = None;
        let rows: Vec<(uuid::Uuid, String, String, String)> = match &self.kind {
            HistoryKind::Export(entries) => entries
                .iter()
                .map(|e| {
                    (
                        e.id,
                        export_title(e),
                        export_details(state, e),
                        e.destination_path.clone(),
                    )
                })
                .collect(),
            HistoryKind::Import(entries) => entries
                .iter()
                .map(|e| {
                    let file = std::path::Path::new(&e.source_path)
                        .file_name()
                        .map(|f| f.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    (e.id, file, import_details(state, e), e.source_path.clone())
                })
                .collect(),
        };
        if rows.is_empty() {
            ui.label(RichText::new(t(empty)).color(p.muted));
        }
        egui::ScrollArea::vertical()
            .id_salt("transfer_history")
            .max_height(420.0)
            .show(ui, |ui| {
                for (index, (id, title, details, path)) in rows.iter().enumerate() {
                    widgets::card_frame(p).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width() - 150.0);
                                ui.label(RichText::new(title).family(theme::semibold_family()));
                                ui.label(RichText::new(details).size(12.0).color(p.muted));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(path).size(11.0).color(p.muted).monospace(),
                                    )
                                    .truncate(),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(
                                            IconButton::new(
                                                icons::DELETE,
                                                t("ExportHistory_Delete"),
                                            )
                                            .danger()
                                            .enabled(!busy),
                                        )
                                        .clicked()
                                    {
                                        delete = Some(*id);
                                    }
                                    if widgets::button_enabled(
                                        ui,
                                        !busy,
                                        Some(icons::REFRESH),
                                        &t("ExportHistory_Repeat"),
                                    )
                                    .clicked()
                                    {
                                        repeat_this = Some(index);
                                    }
                                },
                            );
                        });
                    });
                    ui.add_space(4.0);
                }
            });

        if let Some(id) = delete {
            let result = match &mut self.kind {
                HistoryKind::Export(entries) => state
                    .stores
                    .exports()
                    .delete(id)
                    .map(|_| entries.retain(|e| e.id != id)),
                HistoryKind::Import(entries) => state
                    .stores
                    .imports()
                    .delete(id)
                    .map(|_| entries.retain(|e| e.id != id)),
            };
            if let Err(error) = result {
                state.report(&error, "ExportHistory_SaveFailed");
            }
        }
        let mut close = false;
        if let Some(index) = repeat_this {
            let what = match &self.kind {
                HistoryKind::Export(entries) => Repeat::Export(entries[index].clone()),
                HistoryKind::Import(entries) => Repeat::Import(entries[index].clone()),
            };
            self.connecting = repeat(state, what);
            close = self.connecting.is_none();
        }

        ui.add_space(10.0);
        widgets::hairline(ui);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let empty = rows.is_empty();
            if widgets::button_enabled(
                ui,
                !empty && !busy,
                Some(icons::CLEAR),
                &t("ExportHistory_Clear"),
            )
            .clicked()
            {
                let result = match &mut self.kind {
                    HistoryKind::Export(entries) => {
                        state.stores.exports().clear().map(|_| entries.clear())
                    }
                    HistoryKind::Import(entries) => {
                        state.stores.imports().clear().map(|_| entries.clear())
                    }
                };
                if let Err(error) = result {
                    state.report(&error, "ExportHistory_SaveFailed");
                }
            }
            if matches!(self.kind, HistoryKind::Import(_))
                && widgets::button_enabled(
                    ui,
                    !busy && self.dialog.is_none(),
                    Some(icons::OPEN),
                    &t("ImportHistory_OpenDefinition"),
                )
                .clicked()
            {
                self.dialog = Some(file_dialogs::open_file(
                    ui.ctx(),
                    DialogPurpose::Other("open-import-definition".into()),
                    t("ImportDefinition_OpenTitle"),
                    vec![("GoGoSql".into(), vec![import_definition::EXTENSION.into()])],
                ));
            }
            if busy {
                widgets::indeterminate_bar(ui, 80.0, 4.0);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::button(ui, None, &t("Common_Close")).clicked() {
                    close = self.cancel(state);
                }
            });
        });
        if busy || self.dialog.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        if close {
            OverlayResult::Close
        } else {
            OverlayResult::Keep
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::ExportedObject;

    #[test]
    fn an_export_is_titled_by_its_first_objects() {
        let object = |n: &str| ExportedObject {
            name: n.into(),
            schema_name: Some("s".into()),
            kind: "Table".into(),
            qualified_name: n.into(),
        };
        let entry = ExportHistoryEntry {
            objects: vec![object("a"), object("b"), object("c"), object("d")],
            ..Default::default()
        };
        let title = export_title(&entry);
        assert!(title.starts_with("s.a, s.b, s.c "));
        let query = ExportHistoryEntry {
            query: Some("select 1".into()),
            ..Default::default()
        };
        assert_eq!(export_title(&query), t("Wizard_Export_FromQuery"));
    }
}
