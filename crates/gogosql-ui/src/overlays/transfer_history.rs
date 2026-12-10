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
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::{self, IconButton};
use crate::workspace::{WorkbenchCommand as W, wb};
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
        return t("Wizard_Export_FromQuery").to_string();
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
            .map(|f| t(f.display_name_key()).to_string())
            .unwrap_or_else(|| id.to_string()),
        None => "-".into(),
    }
}

fn export_details(state: &AppState, entry: &ExportHistoryEntry) -> String {
    let what = match entry.content {
        ExportContent::Structure => t("Wizard_Export_ContentStructure").to_string(),
        ExportContent::StructureAndData => t("Wizard_Export_ContentStructureAndData").to_string(),
        ExportContent::Data => format_name(state, entry.format_id.as_deref()),
    };
    let mut parts = vec![
        crate::workspace::stored_connection_name(&entry.connection_name, &entry.connection_id),
        what,
        when(entry.exported_at),
    ];
    if entry.content != ExportContent::Structure {
        parts.push(tf("ExportHistory_Rows", &[&entry.row_count]));
    }
    parts.join(" · ")
}

fn import_details(state: &AppState, entry: &ImportHistoryEntry) -> String {
    [
        crate::workspace::stored_connection_name(&entry.connection_name, &entry.connection_id),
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
        .iter()
        .filter(|&s| s.is_open())
        .cloned()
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

enum Repeat {
    Export(ExportHistoryEntry),
    Import(ImportHistoryEntry),
}

impl Repeat {
    /// The database the transfer worked on, when the explorer had added it beside the
    /// connection's own.
    fn database(&self) -> Option<&str> {
        match self {
            Self::Export(e) => e.database.as_deref(),
            Self::Import(e) => e.database.as_deref(),
        }
    }
}

/// The session a repeat runs on: `session`, positioned on the transfer's database when it was
/// one the explorer added; `None`, with a warning naming it, when that database is no longer
/// listed under the connection (the transfer never falls back to another database silently).
pub fn on_database(
    state: &mut AppState,
    session: Arc<Session>,
    database: Option<&str>,
) -> Option<Arc<Session>> {
    let Some(database) = database else {
        return Some(session);
    };
    let listed = session
        .default_database()
        .is_some_and(|d| d.eq_ignore_ascii_case(database))
        || session
            .explorer_databases()
            .iter()
            .any(|d| d.eq_ignore_ascii_case(database));
    let scoped = listed.then(|| session.database_session(database)).flatten();
    if scoped.is_none() {
        state.notify(
            Notification::new(
                "TransferHistory_DatabaseGoneTitle",
                NotificationSeverity::Warning,
            )
            .message(
                "TransferHistory_DatabaseGone",
                &[
                    &database,
                    &crate::workspace::connection_name(session.descriptor()),
                ],
            )
            .dismiss_after(Duration::from_secs(10)),
        );
    }
    scoped
}

/// Opens the wizard of a repeat on its connection's session, on the transfer's database. An
/// import whose database is gone still opens, on no connection, for the user to pick one; an
/// export does not.
fn open_on(state: &mut AppState, session: Arc<Session>, what: Repeat) {
    let database = what.database().map(str::to_string);
    match on_database(state, session, database.as_deref()) {
        Some(session) => open_wizard(state, Some(session), what),
        None => open_wizard(state, None, what),
    }
}

/// A repeat waiting for its saved connection to open. The connection is opened by the shell's
/// own connect (quietly, no editor), so a connection that asks for its password every time
/// asks for it here too.
struct Waiting {
    connection: uuid::Uuid,
    what: Repeat,
    /// Whether the shell was seen asking for the password or opening the connection; once it
    /// is neither, and the connection is not open, the connect was given up or failed (and
    /// reported).
    seen: bool,
    /// Frames waited for the shell to take the connect up.
    frames: u8,
}

/// Opens the wizard of a repeated transfer on `session`.
fn open_wizard(state: &mut AppState, session: Option<Arc<Session>>, what: Repeat) {
    let wizard: Box<dyn super::Overlay> = match (what, session) {
        (Repeat::Export(entry), Some(session)) => Box::new(
            super::export_wizard::ExportWizard::restore(state, session, entry),
        ),
        (Repeat::Export(_), None) => return,
        (Repeat::Import(entry), session) => Box::new(super::import_wizard::ImportWizard::restore(
            state, session, entry,
        )),
    };
    state.send(AppCommand::ShowOverlay(wizard));
}

/// Starts repeating a transfer: the wizard opens at once when its connection is open, after the
/// connection opens when it is only saved. Returns the connect to wait for, if any.
fn repeat(state: &mut AppState, what: Repeat) -> Option<Waiting> {
    let (id, name, by_name) = match &what {
        Repeat::Export(e) => (e.connection_id, e.connection_name.clone(), false),
        Repeat::Import(e) => (e.connection_id, e.connection_name.clone(), true),
    };
    if let Some(session) = open_session(state, id, &name, by_name) {
        open_on(state, session, what);
        return None;
    }
    match saved_connection(state, id, &name, by_name) {
        Some(descriptor) => {
            let connection = descriptor.id;
            state.send(wb(W::Reconnect {
                connections: vec![descriptor],
                remember: None,
            }));
            Some(Waiting {
                connection,
                what,
                seen: false,
                frames: 0,
            })
        }
        None => {
            match &what {
                Repeat::Export(_) => state.notify(
                    Notification::new(
                        "ExportHistory_ConnectionGoneTitle",
                        NotificationSeverity::Warning,
                    )
                    .message("ExportHistory_ConnectionGone", &[&name])
                    .dismiss_after(Duration::from_secs(8)),
                ),
                // The rest of the import is still worth having: the wizard opens on the
                // target, where the user picks the connection to use instead.
                Repeat::Import(_) => state.notify(
                    Notification::new(
                        "ImportHistory_ConnectionNotFoundTitle",
                        NotificationSeverity::Warning,
                    )
                    .message("ImportHistory_ConnectionNotFound", &[&name])
                    .dismiss_after(Duration::from_secs(10)),
                ),
            }
            open_wizard(state, None, what);
            None
        }
    }
}

/// The two histories share a dialog: only the list and the extra buttons differ.
pub enum HistoryKind {
    Export(Vec<ExportHistoryEntry>),
    Import(Vec<ImportHistoryEntry>),
}

/// One history row as drawn: id, title, details, path. Built when the entries change.
type Row = (uuid::Uuid, String, String, String);

pub struct TransferHistory {
    kind: HistoryKind,
    /// The rows drawn, derived from `kind` whenever it changes rather than every frame.
    rows: Vec<Row>,
    /// The history being read from disk when the dialog opens.
    loading: Option<Pending<HistoryKind>>,
    waiting: Option<Waiting>,
    dialog: Option<PendingDialog>,
    /// A `.ggsimport` definition being read.
    definition: Option<Pending<ImportHistoryEntry>>,
    /// A Delete (`Some(id)`) or Clear (`None`) being written to the history file off the UI
    /// thread; the rows change once it has been written.
    writing: Option<Pending<Option<uuid::Uuid>>>,
    /// Raised by the confirmation of "Clear the history": the history is emptied only then.
    clear_confirmed: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl TransferHistory {
    fn with(state: &AppState, kind: HistoryKind, loading: Pending<HistoryKind>) -> Self {
        let mut me = Self {
            kind,
            rows: Vec::new(),
            loading: Some(loading),
            waiting: None,
            dialog: None,
            definition: None,
            writing: None,
            clear_confirmed: None,
        };
        me.rebuild_rows(state);
        me
    }

    pub fn exports(state: &AppState) -> Self {
        let store = state.stores.exports();
        let task = BackgroundTaskDescriptor::new("ExportHistory_Title")
            .category(BackgroundTaskCategory::General);
        let loading = state.spawn(task, move |_, _| store.load().map(HistoryKind::Export));
        Self::with(state, HistoryKind::Export(Vec::new()), loading)
    }

    pub fn imports(state: &AppState) -> Self {
        let store = state.stores.imports();
        let task = BackgroundTaskDescriptor::new("ImportHistory_Title")
            .category(BackgroundTaskCategory::General);
        let loading = state.spawn(task, move |_, _| store.load().map(HistoryKind::Import));
        Self::with(state, HistoryKind::Import(Vec::new()), loading)
    }

    fn rebuild_rows(&mut self, state: &AppState) {
        self.rows = match &self.kind {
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
    }

    /// Deletes one entry (`Some(id)`) or clears the history (`None`) on a background task.
    fn write(&mut self, state: &AppState, delete: Option<uuid::Uuid>) {
        let export = matches!(self.kind, HistoryKind::Export(_));
        let exports = state.stores.exports();
        let imports = state.stores.imports();
        let task = BackgroundTaskDescriptor::new("ExportHistory_Clear")
            .category(BackgroundTaskCategory::General)
            .not_cancellable();
        self.writing = Some(state.spawn(task, move |_, _| {
            match (export, delete) {
                (true, Some(id)) => exports.delete(id)?,
                (true, None) => exports.clear()?,
                (false, Some(id)) => imports.delete(id)?,
                (false, None) => imports.clear()?,
            }
            Ok(delete)
        }));
    }

    /// Applies a finished Delete or Clear to the rows, or reports why it failed.
    fn written(
        &mut self,
        state: &AppState,
        done: gogosql_abstractions::GgsResult<Option<uuid::Uuid>>,
    ) {
        match done {
            Ok(Some(id)) => match &mut self.kind {
                HistoryKind::Export(entries) => entries.retain(|e| e.id != id),
                HistoryKind::Import(entries) => entries.retain(|e| e.id != id),
            },
            Ok(None) => match &mut self.kind {
                HistoryKind::Export(entries) => entries.clear(),
                HistoryKind::Import(entries) => entries.clear(),
            },
            Err(error) => {
                state.report(&error, "ExportHistory_SaveFailed");
                return;
            }
        }
        self.rebuild_rows(state);
    }

    /// Advances the background work; true when the dialog is done (a wizard opened).
    fn poll(&mut self, state: &mut AppState) -> bool {
        if let Some(done) = take_finished(&mut self.writing) {
            self.written(state, done);
        }
        // A failed read is reported by the task service; the list stays empty.
        if let Some(Ok(kind)) = take_finished(&mut self.loading) {
            self.kind = kind;
            self.rebuild_rows(state);
        }
        if let Some(waiting) = &mut self.waiting {
            let connection = waiting.connection;
            if let Some(session) = state
                .sessions()
                .iter()
                .find(|&s| s.descriptor().id == connection && s.is_open())
                .cloned()
            {
                let waiting = self.waiting.take().expect("checked above");
                open_on(state, session, waiting.what);
                return true;
            }
            if state.is_open_or_opening(connection) {
                waiting.seen = true;
            } else if waiting.seen || waiting.frames > 2 {
                self.waiting = None;
            }
            if let Some(waiting) = &mut self.waiting {
                waiting.frames = waiting.frames.saturating_add(1);
            }
        }
        if let Some(dialog) = &self.dialog
            && let Some(answer) = dialog.poll()
        {
            self.dialog = None;
            if let Some(path) = answer {
                let task = BackgroundTaskDescriptor::new("ImportDefinition_OpenTitle")
                    .category(BackgroundTaskCategory::Import);
                self.definition = Some(state.spawn(task, move |_, _| {
                    import_definition::read(&path).map_err(Into::into)
                }));
            }
        }
        match take_finished(&mut self.definition) {
            Some(Ok(entry)) => {
                self.waiting = repeat(state, Repeat::Import(entry));
                return self.waiting.is_none();
            }
            Some(Err(error)) if !error.is_cancelled() => {
                state.report(&error, "ImportDefinition_OpenFailed");
            }
            _ => {}
        }
        false
    }
}

impl Overlay for TransferHistory {
    fn width(&self) -> f32 {
        640.0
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

        let busy = self.waiting.is_some() || self.definition.is_some() || self.writing.is_some();
        let mut repeat_this = None;
        let mut delete = None;
        if self.loading.is_some() {
            widgets::placeholder(ui, t("Metadata_Loading"));
        } else if self.rows.is_empty() {
            ui.label(RichText::new(t(empty)).color(p.muted));
        }
        egui::ScrollArea::vertical()
            .id_salt("transfer_history")
            .max_height(420.0)
            .show(ui, |ui| {
                for (index, (id, title, details, path)) in self.rows.iter().enumerate() {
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
                                        t("ExportHistory_Repeat"),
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
            self.write(state, Some(id));
        }
        if self
            .clear_confirmed
            .as_ref()
            .is_some_and(|f| f.load(std::sync::atomic::Ordering::SeqCst))
        {
            self.clear_confirmed = None;
            self.write(state, None);
        }
        let mut close = false;
        if let Some(index) = repeat_this {
            let what = match &self.kind {
                HistoryKind::Export(entries) => entries.get(index).cloned().map(Repeat::Export),
                HistoryKind::Import(entries) => entries.get(index).cloned().map(Repeat::Import),
            };
            if let Some(what) = what {
                self.waiting = repeat(state, what);
                close = self.waiting.is_none();
            }
        }

        ui.add_space(10.0);
        widgets::hairline(ui);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let empty = self.rows.is_empty();
            if widgets::button_enabled(
                ui,
                !empty && !busy,
                Some(icons::CLEAR),
                t("ExportHistory_Clear"),
            )
            .clicked()
            {
                // Clearing cannot be undone: asked first, as the query history does.
                let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                self.clear_confirmed = Some(flag.clone());
                let confirmation = super::confirmation::Confirmation::new(
                    t("ExportHistory_ClearTitle"),
                    t("ExportHistory_ClearMessage"),
                    t("ExportHistory_Clear"),
                    Vec::new(),
                )
                .signal(flag);
                state.send(crate::commands::AppCommand::ShowConfirmation(Box::new(
                    confirmation,
                )));
            }
            if matches!(self.kind, HistoryKind::Import(_))
                && widgets::button_enabled(
                    ui,
                    !busy && self.dialog.is_none(),
                    Some(icons::OPEN),
                    t("ImportHistory_OpenDefinition"),
                )
                .clicked()
            {
                self.dialog = Some(file_dialogs::open_file(
                    ui.ctx(),
                    DialogPurpose::Other("open-import-definition".into()),
                    t("ImportDefinition_OpenTitle").to_string(),
                    vec![("GoGoSql".into(), vec![import_definition::EXTENSION.into()])],
                ));
            }
            if busy {
                widgets::indeterminate_bar(ui, 80.0, 4.0);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::button(ui, None, t("Common_Close")).clicked() {
                    close = true;
                }
            });
        });
        if busy || self.dialog.is_some() || self.loading.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        if close {
            OverlayResult::Close
        } else {
            OverlayResult::Keep
        }
    }
}

/// Remembers a finished export or import in its history, on a background task: the store
/// writes a file, never on the UI thread. A failure is reported from there; the transfer
/// itself went well.
pub fn remember(state: &AppState, entry: Remembered) {
    let exports = state.stores.exports();
    let imports = state.stores.imports();
    let reporter = state.reporter.clone();
    let task = BackgroundTaskDescriptor::new("ExportHistory_Title")
        .category(BackgroundTaskCategory::General)
        .not_cancellable();
    state
        .spawn(task, move |_, _| {
            let (written, key) = match entry {
                Remembered::Export(e) => (exports.add(e), "ExportHistory_SaveFailed"),
                Remembered::Import(e) => (imports.add(e), "ImportHistory_SaveFailed"),
            };
            if let Err(error) = &written {
                reporter.report(error, key, gogosql_abstractions::CorrelationId::new());
            }
            Ok(())
        })
        .detach();
}

/// An entry for [`remember`].
pub enum Remembered {
    Export(ExportHistoryEntry),
    Import(ImportHistoryEntry),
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
