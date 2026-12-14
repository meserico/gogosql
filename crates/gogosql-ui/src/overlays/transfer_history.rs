//! The history of a transfer wizard: the exports or imports that ran, newest first, shown inside
//! the export and import wizards ("Recent exports" / "Recent imports"). Repeating one hands it
//! back to its wizard, which loads it on its summary with the same choices (nothing runs until
//! the user presses Export or Import). The connection is the open one with the same identity,
//! else (imports: or the same name) the saved one, opened now. The import history also opens
//! `.ggsimport` definition files.
//!
//! **Memento** (GoF): every entry is the snapshot of a wizard's choices; the panel hands one
//! back and the wizard restores itself from it. **Template Method** (GoF): [`HistoryPanel`] owns
//! the list, the repeat and the file writes; [`TransferRecord`] fills in what differs between
//! exports and imports.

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
    ExportHistoryEntry, GgsResult, ImportHistoryEntry, Notification, NotificationSeverity,
    import_definition,
};
use gogosql_data::Session;
use gogosql_persistence::{ExportHistoryStore, ImportHistoryStore};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const NAMES_SHOWN: usize = 3;

/// **Adapter** (GoF): the export and import history stores behind one interface, so the panel
/// reads and writes either the same way.
pub trait HistoryFile<E>: Send + Sync {
    fn load(&self) -> GgsResult<Vec<E>>;
    fn add(&self, entry: E) -> GgsResult<()>;
    fn delete(&self, id: uuid::Uuid) -> GgsResult<()>;
    fn clear(&self) -> GgsResult<()>;
}

macro_rules! history_file {
    ($store:ty, $entry:ty) => {
        impl HistoryFile<$entry> for $store {
            fn load(&self) -> GgsResult<Vec<$entry>> {
                <$store>::load(self)
            }
            fn add(&self, entry: $entry) -> GgsResult<()> {
                <$store>::add(self, entry)
            }
            fn delete(&self, id: uuid::Uuid) -> GgsResult<()> {
                <$store>::delete(self, id)
            }
            fn clear(&self) -> GgsResult<()> {
                <$store>::clear(self)
            }
        }
    };
}
history_file!(ExportHistoryStore, ExportHistoryEntry);
history_file!(ImportHistoryStore, ImportHistoryEntry);

/// The texts of one history.
pub struct HistoryLabels {
    /// "Recent exports": the task names and the switch while the history is read.
    pub title: &'static str,
    /// "Recent exports ({0})": the switch once the history is read.
    pub title_count: &'static str,
    pub intro: &'static str,
    pub empty: &'static str,
    pub save_failed: &'static str,
    /// Said when no connection of the entry's can be found.
    pub gone_title: &'static str,
    pub gone: &'static str,
}

/// One history row as drawn, built when the entries change rather than every frame.
struct Row {
    id: uuid::Uuid,
    title: String,
    details: String,
    path: String,
}

/// What differs between the export and the import history.
pub trait TransferRecord: Clone + Send + 'static {
    const LABELS: HistoryLabels;
    /// Whether the connection is also looked for by name, and the wizard opens without one
    /// when none is found: the rest of an import is still worth having, an export is not.
    const LENIENT: bool;
    /// Reads a definition file into an entry, for the histories that have them.
    const DEFINITION: Option<fn(&std::path::Path) -> GgsResult<Self>> = None;
    fn store(state: &AppState) -> Arc<dyn HistoryFile<Self>>;
    fn id(&self) -> uuid::Uuid;
    /// The connection the transfer ran on: identity and name.
    fn connection(&self) -> (uuid::Uuid, &str);
    /// The database the transfer worked on, when the explorer had added it beside the
    /// connection's own.
    fn database(&self) -> Option<&str>;
    fn row(&self, state: &AppState) -> (String, String, String);
}

impl TransferRecord for ExportHistoryEntry {
    const LABELS: HistoryLabels = HistoryLabels {
        title: "ExportHistory_Title",
        title_count: "ExportHistory_TitleCount",
        intro: "ExportHistory_Intro",
        empty: "ExportHistory_Empty",
        save_failed: "ExportHistory_SaveFailed",
        gone_title: "ExportHistory_ConnectionGoneTitle",
        gone: "ExportHistory_ConnectionGone",
    };
    const LENIENT: bool = false;

    fn store(state: &AppState) -> Arc<dyn HistoryFile<Self>> {
        state.stores.exports()
    }
    fn id(&self) -> uuid::Uuid {
        self.id
    }
    fn connection(&self) -> (uuid::Uuid, &str) {
        (self.connection_id, &self.connection_name)
    }
    fn database(&self) -> Option<&str> {
        self.database.as_deref()
    }
    fn row(&self, state: &AppState) -> (String, String, String) {
        (
            export_title(self),
            export_details(state, self),
            self.destination_path.clone(),
        )
    }
}

impl TransferRecord for ImportHistoryEntry {
    const LABELS: HistoryLabels = HistoryLabels {
        title: "ImportHistory_Title",
        title_count: "ImportHistory_TitleCount",
        intro: "ImportHistory_Intro",
        empty: "ImportHistory_Empty",
        save_failed: "ImportHistory_SaveFailed",
        gone_title: "ImportHistory_ConnectionNotFoundTitle",
        gone: "ImportHistory_ConnectionNotFound",
    };
    const LENIENT: bool = true;
    const DEFINITION: Option<fn(&std::path::Path) -> GgsResult<Self>> =
        Some(|path| import_definition::read(path).map_err(Into::into));

    fn store(state: &AppState) -> Arc<dyn HistoryFile<Self>> {
        state.stores.imports()
    }
    fn id(&self) -> uuid::Uuid {
        self.id
    }
    fn connection(&self) -> (uuid::Uuid, &str) {
        (self.connection_id, &self.connection_name)
    }
    fn database(&self) -> Option<&str> {
        self.database.as_deref()
    }
    fn row(&self, state: &AppState) -> (String, String, String) {
        let file = std::path::Path::new(&self.source_path)
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        (file, import_details(state, self), self.source_path.clone())
    }
}

/// What a history row says about an export: its objects, then connection · what · when · rows.
pub fn export_title(entry: &ExportHistoryEntry) -> String {
    if entry.objects.is_empty() {
        return t("Wizard_Export_FromQuery").to_string();
    }
    let mut title = entry
        .objects
        .iter()
        .take(NAMES_SHOWN)
        .map(
            |o| match o.schema_name.as_deref().filter(|s| !s.is_empty()) {
                Some(s) => format!("{s}.{}", o.name),
                None => o.name.clone(),
            },
        )
        .collect::<Vec<_>>()
        .join(", ");
    if entry.objects.len() > NAMES_SHOWN {
        title.push(' ');
        title.push_str(&tf(
            "ExportHistory_More",
            &[&(entry.objects.len() - NAMES_SHOWN)],
        ));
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
    let sessions = state.sessions();
    let open = || sessions.iter().filter(|s| s.is_open());
    open()
        .find(|s| s.descriptor().id == id)
        .or_else(|| {
            by_name
                .then(|| open().find(|s| s.descriptor().display_name.eq_ignore_ascii_case(name)))
                .flatten()
        })
        .cloned()
}

fn saved_connection(
    state: &AppState,
    id: uuid::Uuid,
    name: &str,
    by_name: bool,
) -> Option<ConnectionDescriptor> {
    let saved = &state.saved_connections;
    saved
        .iter()
        .find(|d| d.id == id)
        .or_else(|| {
            by_name
                .then(|| {
                    saved
                        .iter()
                        .find(|d| d.display_name.eq_ignore_ascii_case(name))
                })
                .flatten()
        })
        .cloned()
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

/// A transfer to load into its wizard, on the session to run it on (an import may come with
/// none, for the user to pick one; an export always has one).
pub struct Repeated<E> {
    pub session: Option<Arc<Session>>,
    pub entry: E,
}

/// What the panel was asked to do this frame.
pub enum HistoryAction<E> {
    None,
    /// Close the wizard.
    Close,
    /// Load this transfer into the wizard.
    Repeat(Repeated<E>),
}

/// A repeat waiting for its saved connection to open. The connection is opened by the shell's
/// own connect (quietly, no editor), so a connection that asks for its password every time
/// asks for it here too.
struct Waiting<E> {
    connection: uuid::Uuid,
    entry: E,
    /// Whether the shell was seen asking for the password or opening the connection; once it
    /// is neither, and the connection is not open, the connect was given up or failed (and
    /// reported).
    seen: bool,
    /// Frames waited for the shell to take the connect up.
    frames: u8,
}

/// The history view a transfer wizard embeds: the list, read in the background when the wizard
/// opens; Repeat, Remove from the history and Clear the history (asked first), written in the
/// background; and, for imports, Open definition….
pub struct HistoryPanel<E: TransferRecord> {
    entries: Vec<E>,
    /// The rows drawn and the switch's label, derived from `entries` whenever they change.
    rows: Vec<Row>,
    tab_label: String,
    /// The history being read from disk when the wizard opens.
    loading: Option<Pending<Vec<E>>>,
    waiting: Option<Waiting<E>>,
    dialog: Option<PendingDialog>,
    /// A definition file being read.
    definition: Option<Pending<E>>,
    /// A Delete (`Some(id)`) or Clear (`None`) being written to the history file off the UI
    /// thread; the rows change once it has been written.
    writing: Option<Pending<Option<uuid::Uuid>>>,
    /// Raised by the confirmation of "Clear the history": the history is emptied only then.
    clear_confirmed: Option<Arc<AtomicBool>>,
}

impl<E: TransferRecord> HistoryPanel<E> {
    /// The panel, its history read on a background task.
    pub fn new(state: &AppState) -> Self {
        let store = E::store(state);
        let task = BackgroundTaskDescriptor::new(E::LABELS.title)
            .category(BackgroundTaskCategory::General);
        let loading = state.spawn(task, move |_, _| store.load());
        Self {
            tab_label: format!("{}  {}", icons::HISTORY, t(E::LABELS.title)),
            loading: Some(loading),
            ..Self::idle()
        }
    }

    /// A panel that reads nothing: held for the moment a wizard is rebuilt around its history.
    pub fn idle() -> Self {
        Self {
            entries: Vec::new(),
            rows: Vec::new(),
            tab_label: String::new(),
            loading: None,
            waiting: None,
            dialog: None,
            definition: None,
            writing: None,
            clear_confirmed: None,
        }
    }

    /// The switch's label: "Recent exports (3)", without the count while it is read.
    pub fn tab_label(&self) -> &str {
        &self.tab_label
    }

    /// Whether a repeat, a definition or a write is under way: the wizard is not switched away.
    pub fn busy(&self) -> bool {
        self.waiting.is_some() || self.definition.is_some() || self.writing.is_some()
    }

    fn rebuild_rows(&mut self, state: &AppState) {
        self.rows = self
            .entries
            .iter()
            .map(|e| {
                let (title, details, path) = e.row(state);
                Row {
                    id: e.id(),
                    title,
                    details,
                    path,
                }
            })
            .collect();
        self.tab_label = format!(
            "{}  {}",
            icons::HISTORY,
            tf(E::LABELS.title_count, &[&self.entries.len()])
        );
    }

    /// Deletes one entry (`Some(id)`) or clears the history (`None`) on a background task.
    fn write(&mut self, state: &AppState, delete: Option<uuid::Uuid>) {
        let store = E::store(state);
        let task = BackgroundTaskDescriptor::new("ExportHistory_Clear")
            .category(BackgroundTaskCategory::General)
            .not_cancellable();
        self.writing = Some(state.spawn(task, move |_, _| {
            match delete {
                Some(id) => store.delete(id)?,
                None => store.clear()?,
            }
            Ok(delete)
        }));
    }

    /// Starts repeating a transfer: ready at once when its connection is open, after the
    /// connection opens when it is only saved.
    fn repeat(&mut self, state: &mut AppState, entry: E) -> Option<Repeated<E>> {
        let (id, name) = entry.connection();
        if let Some(session) = open_session(state, id, name, E::LENIENT) {
            return Self::on(state, session, entry);
        }
        match saved_connection(state, id, name, E::LENIENT) {
            Some(descriptor) => {
                let connection = descriptor.id;
                state.send(wb(W::Reconnect {
                    connections: vec![descriptor],
                    remember: None,
                }));
                self.waiting = Some(Waiting {
                    connection,
                    entry,
                    seen: false,
                    frames: 0,
                });
                None
            }
            None => {
                state.notify(
                    Notification::new(E::LABELS.gone_title, NotificationSeverity::Warning)
                        .message(E::LABELS.gone, &[&name])
                        .dismiss_after(Duration::from_secs(10)),
                );
                E::LENIENT.then_some(Repeated {
                    session: None,
                    entry,
                })
            }
        }
    }

    /// The repeat on `session`, on the transfer's database. An import whose database is gone
    /// still loads, on no connection; an export does not.
    fn on(state: &mut AppState, session: Arc<Session>, entry: E) -> Option<Repeated<E>> {
        match on_database(state, session, entry.database()) {
            Some(session) => Some(Repeated {
                session: Some(session),
                entry,
            }),
            None => E::LENIENT.then_some(Repeated {
                session: None,
                entry,
            }),
        }
    }

    /// Advances the background work, every frame whichever view is shown: the count in the
    /// switch follows the read, and a repeat waiting for its connection goes on.
    pub fn poll(&mut self, state: &mut AppState) -> Option<Repeated<E>> {
        match take_finished(&mut self.writing) {
            Some(Ok(Some(id))) => {
                self.entries.retain(|e| e.id() != id);
                self.rebuild_rows(state);
            }
            Some(Ok(None)) => {
                self.entries.clear();
                self.rebuild_rows(state);
            }
            Some(Err(error)) => {
                state.report(&error, E::LABELS.save_failed);
            }
            None => {}
        }
        // A failed read is reported by the task service; the list stays empty.
        if let Some(read) = take_finished(&mut self.loading) {
            self.entries = read.unwrap_or_default();
            self.rebuild_rows(state);
        }
        if self
            .clear_confirmed
            .as_ref()
            .is_some_and(|f| f.load(Ordering::SeqCst))
        {
            self.clear_confirmed = None;
            self.write(state, None);
        }
        if let Some(dialog) = &self.dialog
            && let Some(answer) = dialog.poll()
        {
            self.dialog = None;
            if let (Some(path), Some(read)) = (answer, E::DEFINITION) {
                let task = BackgroundTaskDescriptor::new("ImportDefinition_OpenTitle")
                    .category(BackgroundTaskCategory::Import);
                self.definition = Some(state.spawn(task, move |_, _| read(&path)));
            }
        }
        if self.loading.is_some() || self.busy() || self.dialog.is_some() {
            state.ctx.request_repaint_after(Duration::from_millis(100));
        }
        match take_finished(&mut self.definition) {
            Some(Ok(entry)) => return self.repeat(state, entry),
            Some(Err(error)) if !error.is_cancelled() => {
                state.report(&error, "ImportDefinition_OpenFailed");
            }
            _ => {}
        }
        let waiting = self.waiting.as_mut()?;
        let connection = waiting.connection;
        if let Some(session) = state
            .sessions()
            .iter()
            .find(|&s| s.descriptor().id == connection && s.is_open())
            .cloned()
        {
            let waiting = self.waiting.take()?;
            return Self::on(state, session, waiting.entry);
        }
        if state.is_open_or_opening(connection) {
            waiting.seen = true;
        } else if waiting.seen || waiting.frames > 2 {
            self.waiting = None;
            return None;
        }
        waiting.frames = waiting.frames.saturating_add(1);
        None
    }

    /// The history view: the intro, the cards, then Clear the history, Open definition… (imports)
    /// and Close.
    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> HistoryAction<E> {
        let p = Palette::of(ui.ctx());
        widgets::hint(ui, t(E::LABELS.intro));
        ui.add_space(8.0);

        let busy = self.busy();
        let mut repeat_this = None;
        let mut delete = None;
        if self.loading.is_some() {
            widgets::placeholder(ui, t("Metadata_Loading"));
        } else if self.rows.is_empty() {
            ui.label(RichText::new(t(E::LABELS.empty)).color(p.ink_muted));
        }
        egui::ScrollArea::vertical()
            .id_salt("transfer_history")
            .max_height(440.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (index, row) in self.rows.iter().enumerate() {
                    widgets::card_frame(p).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width() - 150.0);
                                ui.label(
                                    RichText::new(&row.title).family(theme::semibold_family()),
                                );
                                ui.label(RichText::new(&row.details).size(12.0).color(p.ink_muted));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&row.path)
                                            .size(11.0)
                                            .color(p.ink_muted)
                                            .monospace(),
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
                                        delete = Some(row.id);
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
        let mut action = HistoryAction::None;
        if let Some(entry) = repeat_this.and_then(|i| self.entries.get(i).cloned())
            && let Some(repeated) = self.repeat(state, entry)
        {
            action = HistoryAction::Repeat(repeated);
        }

        ui.add_space(12.0);
        widgets::hairline(ui);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if widgets::button_enabled(
                ui,
                !self.rows.is_empty() && !busy,
                Some(icons::CLEAR),
                t("ExportHistory_Clear"),
            )
            .clicked()
            {
                // Clearing cannot be undone: asked first, as the query history does.
                let flag = Arc::new(AtomicBool::new(false));
                self.clear_confirmed = Some(flag.clone());
                let confirmation = super::confirmation::Confirmation::new(
                    t("ExportHistory_ClearTitle"),
                    t("ExportHistory_ClearMessage"),
                    t("ExportHistory_Clear"),
                    Vec::new(),
                )
                .signal(flag);
                state.send(AppCommand::ShowConfirmation(Box::new(confirmation)));
            }
            if E::DEFINITION.is_some()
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
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::button(ui, None, t("Common_Close")).clicked() {
                    action = HistoryAction::Close;
                }
                if busy {
                    widgets::indeterminate_bar(ui, 80.0, 4.0);
                }
            });
        });
        action
    }
}

/// Remembers a finished export or import in its history, on a background task: the store
/// writes a file, never on the UI thread. A failure is reported from there; the transfer
/// itself went well.
pub fn remember<E: TransferRecord>(state: &AppState, entry: E) {
    let store = E::store(state);
    let reporter = state.reporter.clone();
    let task = BackgroundTaskDescriptor::new(E::LABELS.title)
        .category(BackgroundTaskCategory::General)
        .not_cancellable();
    state
        .spawn(task, move |_, _| {
            if let Err(error) = store.add(entry) {
                reporter.report(
                    &error,
                    E::LABELS.save_failed,
                    gogosql_abstractions::CorrelationId::new(),
                );
            }
            Ok(())
        })
        .detach();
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
