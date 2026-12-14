//! The export wizard:
//! Source → Format → Script options → Destination → Summary. The format step is skipped for a
//! script (a script of definitions is SQL), the script options are skipped for data. Nothing is
//! written until the user presses Export; the work runs on the background task service with
//! progress, and the finished export is remembered in the export history so it can be run again.
//!
//! The same wizard generates scripts: opened from a database or schema node it starts
//! on a structure export with that node's objects selected.
//!
//! [`ExportModel`] holds every choice and every rule about them, with no egui and no session, so
//! the rules are tested on their own; [`ExportWizard`] draws it and runs it.

use super::transfer_history::{self, HistoryAction, HistoryPanel, Repeated};
use super::wizard::{self, WizardAction, WizardNav, WizardView};
use super::{Overlay, OverlayResult};
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::Palette;
use crate::widgets;
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ExportContent, ExportHistoryEntry,
    ExportItemOutcome, ExportLayout, ExportSource, ExportedObject, FormatOptions,
    FormatSettingKind, MetadataNode, MetadataNodeKind, Notification, NotificationSeverity,
};
use gogosql_data::Session;
use gogosql_transfer::{
    DataFormat, ExportBatchRequest, ExportBatchResult, ExportErrorPolicy, ExportExistingFilePolicy,
    ExportRequest, ExportResult, ExportScriptRequest, ExportScriptResult,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const STEP_SOURCE: usize = 0;
const STEP_FORMAT: usize = 1;
const STEP_SCRIPT: usize = 2;
const STEP_DESTINATION: usize = 3;
const STEP_SUMMARY: usize = 4;
const STEP_HEADERS: [&str; 5] = [
    "Wizard_Export_Source",
    "Wizard_Export_Format",
    "Wizard_Export_ScriptOptions",
    "Wizard_Export_Destination",
    "Wizard_Export_Summary",
];
const NAMES_SHOWN: usize = 8;

/// One object the export can pick.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportObject {
    pub node: MetadataNode,
    pub selected: bool,
}

impl ExportObject {
    pub fn is_routine(&self) -> bool {
        matches!(
            self.node.kind,
            MetadataNodeKind::Procedure | MetadataNodeKind::Function
        )
    }
    pub fn qualified_name(&self) -> String {
        self.node
            .qualified_name
            .clone()
            .unwrap_or_else(|| self.node.name.clone())
    }
    pub fn display_name(&self) -> String {
        match self.node.schema_name.as_deref().filter(|s| !s.is_empty()) {
            Some(schema) => format!("{schema}.{}", self.node.name),
            None => self.node.name.clone(),
        }
    }
    /// The object as an export source, named as saved and scheduled exports name it.
    pub fn source(&self) -> ExportSource {
        table_source(
            &self.qualified_name(),
            self.node.schema_name.as_deref(),
            &self.node.name,
        )
    }
}

/// Every choice the wizard makes, and the rules about them.
#[derive(Debug, Clone)]
pub struct ExportModel {
    pub exports_objects: bool,
    pub content: ExportContent,
    pub query: String,
    pub filter: String,
    pub objects: Vec<ExportObject>,
    pub loading: bool,
    pub load_failed: bool,
    pub format_id: Option<String>,
    pub options: FormatOptions,
    pub include_drop: bool,
    pub include_indexes: bool,
    pub include_foreign_keys: bool,
    pub destination: String,
    proposed: Option<String>,
    pub max_rows: String,
    pub layout: ExportLayout,
    pub skip_existing_files: bool,
    pub continue_on_error: bool,
    pub missing: Vec<String>,
    /// Qualified names to tick once the objects have been read.
    pending_selection: Vec<String>,
    /// A one-file text export is also put on the clipboard.
    pub copy_to_clipboard: bool,
    /// Bumped whenever `objects` is replaced: part of the key of `groups`.
    objects_generation: u64,
    /// The visible groups and the offered count, kept until the filter, the objects or the
    /// content change, so drawing the list does not format and lower-case every name each frame.
    groups: std::cell::RefCell<Option<GroupsCache>>,
}

/// What [`ExportModel::visible_groups`] last computed, and for what.
#[derive(Debug, Clone)]
struct GroupsCache {
    /// The filter as typed (trimmed), the objects' generation and count, and script mode: a
    /// hit compares them without allocating.
    key: (String, u64, usize, bool),
    groups: Arc<Vec<(String, Vec<usize>)>>,
    /// The groups flattened into the lines of the object list, labels written once.
    rows: Arc<Vec<ObjectRow>>,
    offered: usize,
}

/// One line of the object list: a schema heading or an object with its checkbox label.
#[derive(Debug, Clone, PartialEq)]
pub enum ObjectRow {
    Schema(String),
    Object {
        index: usize,
        label: String,
        indented: bool,
    },
}

impl Default for ExportModel {
    fn default() -> Self {
        Self {
            exports_objects: true,
            content: ExportContent::Data,
            query: String::new(),
            filter: String::new(),
            objects: Vec::new(),
            loading: false,
            load_failed: false,
            format_id: None,
            options: FormatOptions::default(),
            include_drop: false,
            include_indexes: true,
            include_foreign_keys: true,
            destination: String::new(),
            proposed: None,
            max_rows: "0".into(),
            layout: ExportLayout::FilePerObjectInFolder,
            skip_existing_files: false,
            continue_on_error: true,
            missing: Vec::new(),
            pending_selection: Vec::new(),
            copy_to_clipboard: false,
            objects_generation: 0,
            groups: Default::default(),
        }
    }
}

pub use gogosql_transfer::saved::{expand_destination, sanitize_file_name};
use gogosql_transfer::saved::{resolve_destination, table_source};

impl ExportModel {
    pub fn is_script(&self) -> bool {
        self.content != ExportContent::Data
    }

    /// Sets what is exported; a script is always of objects, never of a query's rows.
    pub fn set_content(&mut self, content: ExportContent) {
        self.content = content;
        if content != ExportContent::Data {
            self.exports_objects = true;
        }
    }

    /// A routine holds no rows: it is offered only in a script.
    pub fn is_offered(&self, object: &ExportObject) -> bool {
        !object.is_routine() || self.is_script()
    }

    pub fn selected(&self) -> Vec<&ExportObject> {
        self.objects
            .iter()
            .filter(|o| o.selected && self.is_offered(o))
            .collect()
    }

    pub fn selected_count(&self) -> usize {
        self.objects
            .iter()
            .filter(|o| o.selected && self.is_offered(o))
            .count()
    }

    pub fn offered_count(&self) -> usize {
        self.with_groups(|c| c.offered)
    }

    /// One file is written: a script, a query, or a single object.
    pub fn is_single(&self) -> bool {
        self.is_script() || !self.exports_objects || self.selected_count() == 1
    }

    pub fn suggested_name(&self) -> String {
        let selected = self.selected();
        if self.exports_objects && selected.len() == 1 {
            sanitize_file_name(&selected[0].display_name())
        } else {
            "export".into()
        }
    }

    /// The offered objects matching the filter, grouped by schema in the order they were read.
    /// Computed once per filter, object list and content, then shared.
    pub fn visible_groups(&self) -> Arc<Vec<(String, Vec<usize>)>> {
        self.with_groups(|c| c.groups.clone())
    }

    /// The visible groups as the lines of the object list, so only the lines on screen are laid
    /// out and none formats its label while being drawn.
    pub fn visible_rows(&self) -> Arc<Vec<ObjectRow>> {
        self.with_groups(|c| c.rows.clone())
    }

    /// Replaces the objects, so every cache built from them is recomputed.
    fn set_objects(&mut self, objects: Vec<ExportObject>) {
        self.objects = objects;
        self.objects_generation += 1;
    }

    /// Reads the cached groups through `read`, building them first when the filter, the
    /// objects or the mode changed. A hit allocates nothing and clones nothing.
    fn with_groups<R>(&self, read: impl FnOnce(&GroupsCache) -> R) -> R {
        let filter = self.filter.trim();
        let fresh = self.groups.borrow().as_ref().is_some_and(|cache| {
            cache.key.0 == filter
                && cache.key.1 == self.objects_generation
                && cache.key.2 == self.objects.len()
                && cache.key.3 == self.is_script()
        });
        if !fresh {
            let groups = self.compute_groups(&filter.to_lowercase());
            let rows = self.object_rows(&groups);
            *self.groups.borrow_mut() = Some(GroupsCache {
                groups: Arc::new(groups),
                rows: Arc::new(rows),
                offered: self.objects.iter().filter(|o| self.is_offered(o)).count(),
                key: (
                    filter.to_string(),
                    self.objects_generation,
                    self.objects.len(),
                    self.is_script(),
                ),
            });
        }
        let cache = self.groups.borrow();
        read(cache.as_ref().expect("built above"))
    }

    fn object_rows(&self, groups: &[(String, Vec<usize>)]) -> Vec<ObjectRow> {
        let mut rows = Vec::with_capacity(groups.iter().map(|(_, i)| i.len() + 1).sum());
        for (schema, items) in groups {
            if !schema.is_empty() {
                rows.push(ObjectRow::Schema(format!("{}  {schema}", icons::SCHEMA)));
            }
            for &index in items {
                let node = &self.objects[index].node;
                let icon = match node.kind {
                    MetadataNodeKind::View | MetadataNodeKind::MaterializedView => icons::VIEW,
                    MetadataNodeKind::Procedure => icons::PROCEDURE,
                    MetadataNodeKind::Function => icons::FUNCTION,
                    _ => icons::TABLE,
                };
                rows.push(ObjectRow::Object {
                    index,
                    label: format!("{icon}  {}", node.name),
                    indented: !schema.is_empty(),
                });
            }
        }
        rows
    }

    fn compute_groups(&self, text: &str) -> Vec<(String, Vec<usize>)> {
        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        for (index, object) in self.objects.iter().enumerate() {
            if !self.is_offered(object)
                || (!text.is_empty() && !object.display_name().to_lowercase().contains(text))
            {
                continue;
            }
            let schema = object.node.schema_name.clone().unwrap_or_default();
            match groups
                .iter_mut()
                .find(|(s, _)| s.eq_ignore_ascii_case(&schema))
            {
                Some((_, items)) => items.push(index),
                None => groups.push((schema, vec![index])),
            }
        }
        groups
    }

    pub fn set_visible_selection(&mut self, selected: bool) {
        let visible: Vec<usize> = self
            .visible_groups()
            .iter()
            .flat_map(|(_, items)| items.iter().copied())
            .collect();
        for index in visible {
            self.objects[index].selected = selected;
        }
    }

    /// The objects were read: what was asked to be ticked before they arrived is ticked now.
    pub fn show_objects(&mut self, nodes: Vec<MetadataNode>) {
        self.set_objects(
            nodes
                .into_iter()
                .map(|node| ExportObject {
                    node,
                    selected: false,
                })
                .collect(),
        );
        let wanted = std::mem::take(&mut self.pending_selection);
        for object in &mut self.objects {
            if wanted.iter().any(|w| *w == object.qualified_name()) {
                object.selected = true;
            }
        }
    }

    pub fn preselect(&mut self, qualified_names: Vec<String>) {
        self.pending_selection = qualified_names;
    }

    /// Ticks the objects of a history entry; returns the names that are gone.
    pub fn select_exported(&mut self, exported: &[ExportedObject]) -> Vec<String> {
        for object in &mut self.objects {
            object.selected = false;
        }
        let mut missing = Vec::new();
        for wanted in exported {
            // By the name it was read by, or else by schema and name: a quoting that changed
            // between versions must not lose an object that is still there.
            let found = self
                .objects
                .iter()
                .position(|o| o.qualified_name() == wanted.qualified_name)
                .or_else(|| {
                    self.objects.iter().position(|o| {
                        ExportedObject::kind_of(o.node.kind) == wanted.kind
                            && o.node.name.eq_ignore_ascii_case(&wanted.name)
                            && o.node
                                .schema_name
                                .clone()
                                .unwrap_or_default()
                                .eq_ignore_ascii_case(wanted.schema_name.as_deref().unwrap_or(""))
                    })
                });
            match found {
                Some(index) => self.objects[index].selected = true,
                None => missing.push(
                    match wanted.schema_name.as_deref().filter(|s| !s.is_empty()) {
                        Some(schema) => format!("{schema}.{}", wanted.name),
                        None => wanted.name.clone(),
                    },
                ),
            }
        }
        missing
    }

    /// Ticks the objects of a restored export. Returns true when objects that are gone turned
    /// an export of several files into one: the folder or archive path no longer fits, so it is
    /// cleared for the destination step to propose a file.
    pub fn restore_exported(&mut self, entry: &ExportHistoryEntry) -> bool {
        self.missing = self.select_exported(&entry.objects);
        let shrank = !self.is_script() && entry.objects.len() > 1 && self.is_single();
        if shrank {
            self.destination.clear();
            self.proposed = None;
        }
        shrank
    }

    pub fn source_errors(&self, has_session: bool) -> Vec<&'static str> {
        let mut errors = Vec::new();
        if !has_session {
            errors.push("Validation_ChooseConnection");
        }
        if self.exports_objects && self.loading {
            errors.push("Validation_StillReadingObjects");
        } else if self.exports_objects && self.selected_count() == 0 {
            errors.push("Validation_PickObjects");
        }
        if !self.exports_objects && self.query.trim().is_empty() {
            errors.push("Validation_QueryRequired");
        }
        errors
    }

    pub fn format_errors(&self) -> Vec<&'static str> {
        if self.format_id.is_none() {
            vec!["Validation_ChooseFormat"]
        } else {
            Vec::new()
        }
    }

    pub fn destination_errors(&self) -> Vec<&'static str> {
        let mut errors = Vec::new();
        if self.destination.trim().is_empty() {
            errors.push(if self.uses_folder() {
                "Validation_ChooseFolder"
            } else {
                "Validation_ChooseFile"
            });
        }
        // A limit that is not a number used to mean "no limit" without a word; it is said instead.
        // Only when the field is shown: a hidden limit cannot be corrected, so it cannot block.
        if self.shows_row_limit() && self.max_rows.trim().parse::<i64>().map_or(true, |n| n < 0) {
            errors.push("Validation_WholeNumber");
        }
        errors
    }

    pub fn row_cap(&self) -> usize {
        self.max_rows.trim().parse::<usize>().unwrap_or(0)
    }

    pub fn shows_row_limit(&self) -> bool {
        self.content != ExportContent::Structure
    }

    pub fn uses_folder(&self) -> bool {
        !self.is_single() && self.layout == ExportLayout::FilePerObjectInFolder
    }

    pub fn shows_item_policies(&self) -> bool {
        !self.is_single() && self.layout != ExportLayout::SingleFile
    }

    pub fn destination_label_key(&self) -> &'static str {
        if self.uses_folder() {
            "Wizard_Export_Folder"
        } else if !self.is_single() && self.layout == ExportLayout::FilePerObjectInZip {
            "Wizard_Export_Archive"
        } else {
            "Wizard_Export_File"
        }
    }

    /// Entering the destination: a layout the format cannot write falls back, and a path is
    /// proposed unless the user typed one.
    pub fn enter_destination(
        &mut self,
        can_write_several: bool,
        format_extension: Option<&str>,
        home: &std::path::Path,
    ) {
        if self.layout == ExportLayout::SingleFile && !can_write_several {
            self.layout = ExportLayout::FilePerObjectInFolder;
        }
        self.propose_path(format_extension, home);
    }

    /// A path proposed earlier (for the old format's extension, say) is proposed again; one the
    /// user typed or chose is kept.
    pub fn propose_path(&mut self, format_extension: Option<&str>, home: &std::path::Path) {
        if !self.destination.is_empty() && Some(&self.destination) != self.proposed.as_ref() {
            return;
        }
        let name = self.suggested_name();
        let proposal = if self.uses_folder() {
            Some(home.join(&name))
        } else if !self.is_single() && self.layout == ExportLayout::FilePerObjectInZip {
            Some(home.join(format!("{name}.zip")))
        } else if self.is_script() {
            Some(home.join(format!("{name}.sql")))
        } else {
            format_extension.map(|ext| home.join(format!("{name}{ext}")))
        };
        if let Some(path) = proposal {
            let text = path.to_string_lossy().into_owned();
            self.proposed = Some(text.clone());
            self.destination = text;
        }
    }

    pub fn sources(&self) -> Vec<ExportSource> {
        if self.exports_objects {
            self.selected()
                .into_iter()
                .map(ExportObject::source)
                .collect()
        } else {
            vec![ExportSource::Query {
                sql: self.query.clone(),
                display_name: "query".into(),
            }]
        }
    }

    /// Where the export writes, its template expanded through the rule saved and scheduled
    /// exports share ([`resolve_destination`]): the overwrite check and the run use this one path.
    pub fn resolved_destination(&self, connection: &str) -> String {
        let script = self.is_script();
        let sources = if script {
            self.selected()
                .into_iter()
                .map(ExportObject::source)
                .collect()
        } else {
            self.sources()
        };
        resolve_destination(&self.destination, &sources, script, connection)
    }

    /// The names of the selected objects, the first few then "and n more".
    pub fn names_text(&self) -> String {
        let selected = self.selected();
        let names: Vec<String> = selected
            .iter()
            .take(NAMES_SHOWN)
            .map(|o| o.display_name())
            .collect();
        let names = names.join(", ");
        if selected.len() > NAMES_SHOWN {
            tf(
                "Wizard_Export_Summary_More",
                &[&names, &(selected.len() - NAMES_SHOWN)],
            )
        } else {
            names
        }
    }

    /// What the history keeps of this export.
    pub fn history_entry(
        &self,
        session: &gogosql_abstractions::ConnectionDescriptor,
        database: Option<String>,
        row_count: u64,
    ) -> ExportHistoryEntry {
        ExportHistoryEntry {
            database,
            exported_at: Some(chrono::Utc::now()),
            connection_id: session.id,
            connection_name: session.display_name.clone(),
            content: self.content,
            objects: if self.exports_objects {
                self.selected()
                    .into_iter()
                    .map(|o| ExportedObject {
                        name: o.node.name.clone(),
                        schema_name: o.node.schema_name.clone(),
                        kind: ExportedObject::kind_of(o.node.kind),
                        qualified_name: o.qualified_name(),
                    })
                    .collect()
            } else {
                Vec::new()
            },
            query: (!self.exports_objects).then(|| self.query.clone()),
            format_id: if self.is_script() {
                None
            } else {
                self.format_id.clone()
            },
            format_settings: if self.is_script() {
                Default::default()
            } else {
                self.options.to_map()
            },
            include_drop: self.include_drop,
            include_indexes: self.include_indexes,
            include_foreign_keys: self.include_foreign_keys,
            layout: self.layout,
            destination_path: self.destination.trim().to_string(),
            skip_existing_files: self.skip_existing_files,
            continue_on_error: self.continue_on_error,
            max_rows: self.row_cap() as u64,
            row_count,
            ..Default::default()
        }
    }
}

/// The user's home folder, where paths are proposed.
pub fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
}

enum ExportOutcome {
    One(ExportResult),
    Many(ExportBatchResult),
    Script(ExportScriptResult),
}

/// The export wizard dialog.
pub struct ExportWizard {
    /// Finish was pressed once on a file that already exists; a second press overwrites it.
    /// Raised by the confirmation dialog once the user agrees to go ahead.
    /// Carries the expanded destination the confirmation was about, so the run writes there.
    overwrite_armed: Option<(Arc<std::sync::atomic::AtomicBool>, String)>,
    /// Finish was pressed: whether the expanded destination exists is being asked off the
    /// interface thread (a network path that does not answer must not stall a frame).
    exists_check: Option<(String, std::sync::mpsc::Receiver<bool>)>,
    title_key: &'static str,
    pub model: ExportModel,
    nav: WizardNav,
    sessions: wizard::OpenSessions,
    session: Option<Arc<Session>>,
    formats: wizard::FormatChoices,
    /// The format of a restored export that is no longer offered (a plugin's, removed since).
    missing_format: Option<String>,
    loading: Option<Pending<Vec<MetadataNode>>>,
    /// Errors are shown once the user tried to leave the step.
    revealed: bool,
    running: Option<Pending<ExportOutcome>>,
    dialog: Option<PendingDialog>,
    /// A history entry to restore once the objects have been read.
    restore: Option<ExportHistoryEntry>,
    /// The explorer node Generate scripts was opened on; its objects are ticked once read.
    scope: Option<MetadataNode>,
    /// The summary's lines, written once while the summary step is shown.
    summary: Option<Vec<(String, String)>>,
    /// The summary's line about objects that are gone, written with the summary.
    summary_missing: Option<String>,
    done: bool,
    /// The scheduled task this wizard saved: saving again updates it instead of adding another.
    saved_task: Option<uuid::Uuid>,
    /// Whether the steps or the history of the exports that ran are shown.
    view: WizardView,
    /// "New export", the switch's other side, built once.
    steps_label: String,
    history: HistoryPanel<ExportHistoryEntry>,
}

impl ExportWizard {
    pub fn new(state: &AppState, session: Option<Arc<Session>>) -> Self {
        Self::build(state, session, HistoryPanel::new(state))
    }

    /// The wizard with its history already at hand (a repeat keeps the one it came from).
    fn build(
        state: &AppState,
        session: Option<Arc<Session>>,
        history: HistoryPanel<ExportHistoryEntry>,
    ) -> Self {
        let sessions = wizard::OpenSessions::new(state);
        let session = session
            .filter(|s| s.is_open())
            .or_else(|| sessions.list().first().cloned());
        let mut formats = state.transfer.registry().writable();
        formats.extend(crate::workspace::plugins::export_formats(state));
        let mut model = ExportModel::default();
        if let Some(first) = formats.first() {
            model.format_id = Some(first.id().0);
            model.options = first.create_options();
        }
        let mut wizard = Self {
            overwrite_armed: None,
            exists_check: None,
            title_key: "Wizard_Export_Title",
            model,
            nav: WizardNav::new(STEP_HEADERS.len()),
            sessions,
            session: None,
            formats: wizard::FormatChoices::new(formats),
            missing_format: None,
            loading: None,
            revealed: false,
            running: None,
            dialog: None,
            restore: None,
            scope: None,
            summary: None,
            summary_missing: None,
            done: false,
            saved_task: None,
            view: WizardView::Steps,
            steps_label: wizard::steps_label(icons::EXPORT, "Wizard_Export_NewTab"),
            history,
        };
        wizard.set_session(state, session);
        wizard
    }

    /// The export wizard on given sources (a table from the explorer or the data editor, or the
    /// query of a result).
    pub fn with_sources(
        state: &AppState,
        session: Option<Arc<Session>>,
        sources: Vec<ExportSource>,
    ) -> Self {
        let mut wizard = Self::new(state, session);
        let mut tables = Vec::new();
        for source in sources {
            match source {
                ExportSource::Table { qualified_name, .. } => tables.push(qualified_name),
                ExportSource::Query { sql, .. } => {
                    wizard.model.exports_objects = false;
                    wizard.model.query = sql.trim().to_string();
                }
            }
        }
        if !tables.is_empty() {
            wizard.model.exports_objects = true;
            wizard.model.preselect(tables);
        }
        wizard
    }

    /// Generate scripts: a structure script of the objects under `scope`.
    pub fn generate_scripts(
        state: &AppState,
        session: Arc<Session>,
        scope: Option<MetadataNode>,
    ) -> Self {
        let mut wizard = Self::new(state, Some(session));
        wizard.title_key = "GenerateScripts_Title";
        wizard.model.set_content(ExportContent::Structure);
        wizard.scope = scope;
        wizard
    }

    /// Opens on the history of the exports that ran rather than on a new one.
    pub fn showing_history(mut self) -> Self {
        self.view = WizardView::History;
        self
    }

    /// Opens on the summary of an export that ran before, with the same choices.
    fn restore(
        state: &AppState,
        session: Arc<Session>,
        entry: ExportHistoryEntry,
        history: HistoryPanel<ExportHistoryEntry>,
    ) -> Self {
        let mut wizard = Self::build(state, Some(session), history);
        wizard.model.set_content(entry.content);
        if let Some(format) = entry.format_id.as_deref().and_then(|id| {
            wizard
                .formats
                .formats
                .iter()
                .find(|f| f.id().0.eq_ignore_ascii_case(id))
        }) {
            wizard.model.format_id = Some(format.id().0);
            wizard.model.options = format.create_options();
            wizard.model.options.apply_map(&entry.format_settings);
        } else if entry.content == ExportContent::Data {
            // The format the export used is gone: no other one stands in for it silently. The
            // summary names it and asks for a choice, as running the saved export refuses it.
            wizard.model.format_id = None;
            wizard.model.options = FormatOptions::default();
            wizard.missing_format = entry.format_id.clone();
        }
        wizard.model.include_drop = entry.include_drop;
        wizard.model.include_indexes = entry.include_indexes;
        wizard.model.include_foreign_keys = entry.include_foreign_keys;
        wizard.model.layout = entry.layout;
        wizard.model.destination = entry.destination_path.clone();
        wizard.model.skip_existing_files = entry.skip_existing_files;
        wizard.model.continue_on_error = entry.continue_on_error;
        wizard.model.max_rows = entry.max_rows.to_string();
        if entry.content == ExportContent::Data
            && entry.objects.is_empty()
            && entry.query.as_deref().is_some_and(|q| !q.is_empty())
        {
            wizard.model.exports_objects = false;
            wizard.model.query = entry.query.clone().unwrap_or_default();
            wizard.nav.current = STEP_SUMMARY;
        } else {
            wizard.model.exports_objects = true;
            wizard.restore = Some(entry);
        }
        wizard
    }

    /// Loads an export of the history into this wizard, in place of what it held: the steps
    /// come back on its summary with the same choices, and the history stays as it is.
    fn repeat(&mut self, state: &AppState, repeated: Repeated<ExportHistoryEntry>) {
        let Some(session) = repeated.session else {
            return;
        };
        let history = std::mem::replace(&mut self.history, HistoryPanel::idle());
        // The wizard it replaces is dropped: its catalogue read is cancelled with it.
        *self = Self::restore(state, session, repeated.entry, history);
    }

    fn set_session(&mut self, state: &AppState, session: Option<Arc<Session>>) {
        if let Some(p) = self.loading.take() {
            p.cancel();
        }
        self.session = session.clone();
        // A restored selection, a preselection and the explorer scope all belong to the
        // connection they were made on: same-named objects elsewhere are not ticked.
        self.restore = None;
        self.scope = None;
        self.model.preselect(Vec::new());
        self.model.missing.clear();
        self.model.set_objects(Vec::new());
        self.model.load_failed = false;
        self.model.loading = session.is_some();
        if let Some(session) = session {
            let descriptor = BackgroundTaskDescriptor::new("Wizard_Export_LoadingObjects")
                .category(BackgroundTaskCategory::Metadata)
                .owner(session.id().to_string());
            self.loading = Some(state.spawn(descriptor, move |_, cancel| {
                gogosql_transfer::export_catalogue(session.as_ref(), true, cancel)
            }));
        }
    }

    /// "Copy to clipboard" is offered only for one text file: a script or a batch is not one
    /// file of rows, and a binary format (a workbook, Parquet) has no text to copy.
    fn offers_clipboard(&self) -> bool {
        self.model.is_single()
            && !self.model.is_script()
            && self.format().is_some_and(|f| f.is_text())
    }

    fn format(&self) -> Option<Arc<dyn DataFormat>> {
        let id = self.model.format_id.as_deref()?;
        self.formats.find(id).cloned()
    }

    fn skipped(&self, step: usize) -> bool {
        match step {
            STEP_FORMAT => self.model.is_script(),
            STEP_SCRIPT => !self.model.is_script(),
            _ => false,
        }
    }

    fn step_errors(&self, step: usize) -> Vec<&'static str> {
        match step {
            STEP_SOURCE => self.model.source_errors(self.session.is_some()),
            STEP_FORMAT => self.model.format_errors(),
            STEP_DESTINATION => self.model.destination_errors(),
            STEP_SUMMARY => {
                let incomplete = !self.model.source_errors(self.session.is_some()).is_empty()
                    || !self.model.destination_errors().is_empty()
                    || (!self.skipped(STEP_FORMAT) && !self.model.format_errors().is_empty())
                    // Nothing runs until the connection's objects have been read.
                    || self.model.loading;
                if incomplete {
                    vec!["Validation_ChoicesIncomplete"]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn enter(&mut self, step: usize) {
        self.nav.current = step;
        self.revealed = false;
        if step == STEP_DESTINATION {
            let format = self.format();
            let can_several = format
                .as_ref()
                .is_some_and(|f| f.can_write_several_tables());
            let ext = format.as_ref().map(|f| f.default_extension());
            self.model.enter_destination(can_several, ext, &home_dir());
        }
    }

    fn poll(&mut self, state: &mut AppState) {
        if let Some(result) = take_finished(&mut self.loading) {
            self.model.loading = false;
            match result {
                Ok(nodes) => {
                    if let Some(scope) = self.scope.take() {
                        self.model.preselect(scope_selection(&scope, &nodes));
                    }
                    self.model.show_objects(nodes);
                    if let Some(entry) = self.restore.take() {
                        if self.model.restore_exported(&entry) {
                            // One file now: its path is chosen on the destination step.
                            self.enter(STEP_DESTINATION);
                        } else {
                            self.nav.current = STEP_SUMMARY;
                        }
                    }
                }
                Err(error) => {
                    self.model.load_failed = !error.is_cancelled();
                }
            }
        }
        if let Some(dialog) = &self.dialog
            && let Some(answer) = dialog.poll()
        {
            self.dialog = None;
            if let Some(path) = answer {
                self.model.destination = path.to_string_lossy().into_owned();
            }
        }
        // A failure has already been reported by the task service; the wizard stays open so the
        // user can correct what went wrong and try again.
        if let Some(Ok(outcome)) = take_finished(&mut self.running) {
            self.finished(state, outcome);
        }
    }

    fn finished(&mut self, state: &mut AppState, outcome: ExportOutcome) {
        let rows = match &outcome {
            ExportOutcome::One(r) => r.row_count,
            ExportOutcome::Many(r) => r.row_count(),
            ExportOutcome::Script(r) => r.row_count(),
        };
        let notification = match outcome {
            ExportOutcome::One(result) => {
                if self.model.copy_to_clipboard && self.offers_clipboard() {
                    copy_file_to_clipboard(state, result.destination_path.clone());
                }
                Notification::new("Transfer_ExportDone", NotificationSeverity::Success)
                    .message(
                        "Transfer_ExportSummary",
                        &[&result.row_count, &result.destination_path.display()],
                    )
                    .dismiss_after(Duration::from_secs(10))
            }
            ExportOutcome::Many(result) => many_summary(&result),
            ExportOutcome::Script(result) => script_summary(&result),
        };
        state.notify(notification);
        if let Some(session) = &self.session {
            let entry = self.model.history_entry(
                session.descriptor(),
                crate::documents::database_of(session),
                rows,
            );
            transfer_history::remember(state, entry);
        }
        self.done = true;
    }

    /// Runs the export into `destination`, the path [`ExportModel::resolved_destination`]
    /// expanded once for both the overwrite check and the run.
    fn run(&mut self, state: &mut AppState, destination: String) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let model = &self.model;
        let transfer = state.transfer.clone();
        if model.is_script() {
            let mut request = ExportScriptRequest::new(
                model
                    .selected()
                    .into_iter()
                    .map(|o| o.node.clone())
                    .collect(),
                destination.as_str(),
            );
            request.include_drop = model.include_drop;
            request.include_indexes = model.include_indexes;
            request.include_foreign_keys = model.include_foreign_keys;
            request.include_data = model.content == ExportContent::StructureAndData;
            request.max_rows = model.row_cap();
            let descriptor = BackgroundTaskDescriptor::new("Transfer_ScriptTask")
                .category(BackgroundTaskCategory::Export)
                .owner(session.id().to_string())
                .args(&[&request.objects.len()]);
            self.running = Some(state.spawn(descriptor, move |ctx, cancel| {
                transfer
                    .export_script(session.as_ref(), &request, ctx, cancel)
                    .map(ExportOutcome::Script)
            }));
            return;
        }
        let Some(format) = self.format() else { return };
        let sources = model.sources();
        if sources.len() == 1 {
            let mut request = ExportRequest::new(sources[0].clone(), format, destination.as_str());
            request.options = model.options.clone();
            request.max_rows = model.row_cap();
            let file = request
                .destination_path
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default();
            let descriptor = BackgroundTaskDescriptor::new("Transfer_ExportTask")
                .category(BackgroundTaskCategory::Export)
                .owner(session.id().to_string())
                .args(&[&file]);
            self.running = Some(state.spawn(descriptor, move |ctx, cancel| {
                transfer
                    .export(session.as_ref(), &request, ctx, cancel)
                    .map(ExportOutcome::One)
            }));
        } else {
            let count = sources.len();
            let mut request = ExportBatchRequest::new(sources, format, destination.as_str());
            request.options = model.options.clone();
            request.layout = model.layout;
            request.existing_files = if model.skip_existing_files {
                ExportExistingFilePolicy::Skip
            } else {
                ExportExistingFilePolicy::Overwrite
            };
            request.error_policy = if model.continue_on_error {
                ExportErrorPolicy::Continue
            } else {
                ExportErrorPolicy::Stop
            };
            request.max_rows = model.row_cap();
            let descriptor = BackgroundTaskDescriptor::new("Transfer_ExportManyTask")
                .category(BackgroundTaskCategory::Export)
                .owner(session.id().to_string())
                .args(&[&count]);
            self.running = Some(state.spawn(descriptor, move |ctx, cancel| {
                transfer
                    .export_many(session.as_ref(), &request, ctx, cancel)
                    .map(ExportOutcome::Many)
            }));
        }
    }

    fn browse(&mut self, ctx: &egui::Context) {
        let purpose = DialogPurpose::Other("export-destination".into());
        let model = &self.model;
        let name = model.suggested_name();
        self.dialog = Some(if model.uses_folder() {
            file_dialogs::pick_folder(ctx, purpose, t("Wizard_Export_ChooseFolder").to_string())
        } else if !model.is_single() && model.layout == ExportLayout::FilePerObjectInZip {
            file_dialogs::save_file(
                ctx,
                purpose,
                t("Wizard_Export_Destination").to_string(),
                format!("{name}.zip"),
                vec![("ZIP".into(), vec!["zip".into()])],
            )
        } else if model.is_script() {
            file_dialogs::save_file(
                ctx,
                purpose,
                t("Wizard_Export_Destination").to_string(),
                format!("{name}.sql"),
                vec![("SQL".into(), vec!["sql".into()])],
            )
        } else if let Some(format) = self.format() {
            let extensions: Vec<String> = format
                .extensions()
                .iter()
                .map(|e| e.trim_start_matches('.').to_string())
                .collect();
            file_dialogs::save_file(
                ctx,
                purpose,
                t("Wizard_Export_Destination").to_string(),
                format!("{name}{}", format.default_extension()),
                vec![(t(format.display_name_key()).to_string(), extensions)],
            )
        } else {
            return;
        });
    }

    /// Reads the answer of the background existence check Finish started: a file already at the
    /// expanded destination is never overwritten silently, the user is asked first.
    fn poll_exists_check(&mut self, state: &mut AppState) {
        let Some((destination, rx)) = &self.exists_check else {
            return;
        };
        let exists = match rx.try_recv() {
            Ok(exists) => exists,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            // The check could not answer: asking costs nothing, writing over a file would.
            Err(std::sync::mpsc::TryRecvError::Disconnected) => true,
        };
        let destination = destination.clone();
        self.exists_check = None;
        if !exists {
            self.run(state, destination);
            return;
        }
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let confirmation = super::confirmation::Confirmation::new(
            t("Wizard_Export_OverwriteTitle"),
            tf("Wizard_Export_OverwriteMessage", &[&destination]),
            t("Wizard_Export_Overwrite"),
            Vec::new(),
        )
        .signal(flag.clone());
        self.overwrite_armed = Some((flag, destination));
        state.send(crate::commands::AppCommand::ShowConfirmation(Box::new(
            confirmation,
        )));
    }

    // ---- steps -------------------------------------------------------------------------------

    fn source_step(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        let errors = if self.revealed {
            self.step_errors(STEP_SOURCE)
        } else {
            Vec::new()
        };
        let mut new_session = None;
        widgets::field(
            ui,
            t("Wizard_Connection"),
            errors
                .contains(&"Validation_ChooseConnection")
                .then(|| t("Validation_ChooseConnection")),
            |ui| {
                let current = self.session.as_ref().map(|s| s.id());
                let label = self
                    .session
                    .as_ref()
                    .map(|s| crate::workspace::connection_name(s.descriptor()))
                    .unwrap_or_else(|| "-".into());
                let named = egui::ComboBox::from_id_salt("export_session")
                    .width(320.0)
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        for s in self.sessions.list() {
                            if ui
                                .selectable_label(
                                    Some(s.id()) == current,
                                    crate::workspace::connection_name(s.descriptor()),
                                )
                                .clicked()
                                && Some(s.id()) != current
                            {
                                new_session = Some(s.clone());
                            }
                        }
                    });
                crate::widgets::name_combo(&named.response, t("Wizard_Connection"));
            },
        );
        if let Some(s) = new_session {
            self.set_session(state, Some(s));
        }

        ui.label(
            RichText::new(t("Wizard_Export_Content"))
                .size(12.0)
                .color(p.ink_muted),
        );
        ui.horizontal(|ui| {
            for (content, key) in [
                (ExportContent::Data, "Wizard_Export_ContentData"),
                (ExportContent::Structure, "Wizard_Export_ContentStructure"),
                (
                    ExportContent::StructureAndData,
                    "Wizard_Export_ContentStructureAndData",
                ),
            ] {
                if widgets::radio(ui, self.model.content == content, t(key)).clicked() {
                    self.model.set_content(content);
                }
            }
        });
        ui.add_space(6.0);
        if !self.model.is_script() {
            ui.horizontal(|ui| {
                if widgets::radio(
                    ui,
                    self.model.exports_objects,
                    t("Wizard_Export_WholeTable"),
                )
                .clicked()
                {
                    self.model.exports_objects = true;
                }
                if widgets::radio(
                    ui,
                    !self.model.exports_objects,
                    t("Wizard_Export_FromQuery"),
                )
                .clicked()
                {
                    self.model.exports_objects = false;
                }
            });
            ui.add_space(6.0);
        }

        if !self.model.exports_objects {
            crate::widgets::name_field(
                ui.add(
                    egui::TextEdit::multiline(&mut self.model.query)
                        .code_editor()
                        .desired_rows(8)
                        .desired_width(f32::INFINITY)
                        .hint_text("SELECT …"),
                ),
                t("A11y_SqlText"),
            );
            widgets::hint(ui, t("Hint_Export_Query"));
            if errors.contains(&"Validation_QueryRequired") {
                widgets::field_error(ui, t("Validation_QueryRequired"));
            }
            return;
        }

        ui.horizontal(|ui| {
            widgets::search_field(
                ui,
                &mut self.model.filter,
                t("Wizard_Export_FilterObjects"),
                260.0,
            );
            if ui.small_button(t("Wizard_Export_SelectAll")).clicked() {
                self.model.set_visible_selection(true);
            }
            if ui.small_button(t("Wizard_Export_SelectNone")).clicked() {
                self.model.set_visible_selection(false);
            }
            ui.label(
                RichText::new(tf(
                    "Wizard_Export_SelectedCount",
                    &[&self.model.selected_count(), &self.model.offered_count()],
                ))
                .size(12.0)
                .color(p.ink_muted),
            );
        });
        let groups = self.model.visible_groups();
        let rows = self.model.visible_rows();
        let message = if self.model.loading {
            Some(t("Wizard_Export_LoadingObjects"))
        } else if self.model.load_failed {
            Some(t("Wizard_Export_LoadFailed"))
        } else if self.session.is_some() && self.model.offered_count() == 0 {
            Some(t("Wizard_Export_NoObjects"))
        } else if groups.is_empty() && self.model.offered_count() > 0 {
            Some(t("Wizard_Export_NoMatch"))
        } else {
            None
        };
        widgets::card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if let Some(message) = message {
                if self.model.loading {
                    widgets::indeterminate_bar(ui, 120.0, 4.0);
                }
                ui.label(RichText::new(message).color(p.ink_muted));
            }
            // Only the lines on screen are laid out: a catalogue of tens of thousands of objects
            // costs no more a frame than one of twenty.
            let row_height = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
            egui::ScrollArea::vertical()
                .id_salt("export_objects")
                .max_height(260.0)
                .min_scrolled_height(260.0)
                .show_rows(ui, row_height, rows.len(), |ui, range| {
                    ui.set_width(ui.available_width());
                    for row in &rows[range] {
                        match row {
                            ObjectRow::Schema(label) => {
                                ui.add_sized(
                                    [
                                        ui.available_width(),
                                        row_height - ui.spacing().item_spacing.y,
                                    ],
                                    egui::Label::new(
                                        RichText::new(label)
                                            .family(crate::theme::semibold_family())
                                            .size(12.0),
                                    ),
                                );
                            }
                            ObjectRow::Object {
                                index,
                                label,
                                indented,
                            } => {
                                let object = &mut self.model.objects[*index];
                                ui.horizontal(|ui| {
                                    ui.add_space(if *indented { 14.0 } else { 0.0 });
                                    ui.checkbox(&mut object.selected, label.as_str());
                                });
                            }
                        }
                    }
                });
        });
        for key in errors
            .iter()
            .filter(|k| **k != "Validation_ChooseConnection")
        {
            widgets::field_error(ui, t(key));
        }
    }

    fn format_step(&mut self, ui: &mut Ui) {
        let errors = if self.revealed {
            self.step_errors(STEP_FORMAT)
        } else {
            Vec::new()
        };
        let mut chosen = self.model.format_id.clone().unwrap_or_default();
        let formats = &self.formats;
        let changed = widgets::field(ui, t("Wizard_Format"), errors.first().map(|k| t(k)), |ui| {
            widgets::combo(
                ui,
                "export_format",
                t("Wizard_Format"),
                &mut chosen,
                &formats.ids,
                260.0,
                |id| formats.name(id).to_string(),
            )
        });
        if changed {
            // The settings belong to the format, so switching format replaces them wholesale.
            if let Some(format) = self.formats.find(&chosen) {
                self.model.options = format.create_options();
            }
            self.missing_format = None;
            self.model.format_id = Some(chosen);
        }
        ui.add_space(6.0);
        wizard::format_settings(
            ui,
            egui::Id::unique("export_format_settings"),
            &mut self.model.options,
        );
    }

    fn script_step(&mut self, ui: &mut Ui) {
        let product = self
            .session
            .as_ref()
            .map(|s| {
                s.server_info()
                    .map(|i| i.product_name)
                    .unwrap_or_else(|| crate::workspace::connection_name(s.descriptor()))
            })
            .unwrap_or_else(|| "-".into());
        widgets::hint(ui, tf("Hint_Export_ScriptDialect", &[&product]));
        ui.add_space(6.0);
        ui.checkbox(&mut self.model.include_drop, t("Wizard_Export_IncludeDrop"));
        widgets::hint(ui, t("Hint_Export_IncludeDrop"));
        ui.checkbox(
            &mut self.model.include_indexes,
            t("Wizard_Export_IncludeIndexes"),
        );
        ui.checkbox(
            &mut self.model.include_foreign_keys,
            t("Wizard_Export_IncludeForeignKeys"),
        );
        widgets::hint(ui, t("Hint_Export_IncludeForeignKeys"));
    }

    fn destination_step(&mut self, ui: &mut Ui) {
        let errors = if self.revealed {
            self.step_errors(STEP_DESTINATION)
        } else {
            Vec::new()
        };
        let can_several = self.format().is_some_and(|f| f.can_write_several_tables());
        if !self.model.is_single() {
            ui.label(RichText::new(t("Wizard_Export_Layout")).size(12.0));
            let before = self.model.layout;
            widgets::radio_value(
                ui,
                &mut self.model.layout,
                ExportLayout::FilePerObjectInFolder,
                t("Wizard_Export_LayoutFolder"),
            );
            widgets::radio_value(
                ui,
                &mut self.model.layout,
                ExportLayout::FilePerObjectInZip,
                t("Wizard_Export_LayoutZip"),
            );
            if !self.model.is_script() {
                ui.add_enabled_ui(can_several, |ui| {
                    widgets::radio_value(
                        ui,
                        &mut self.model.layout,
                        ExportLayout::SingleFile,
                        t("Wizard_Export_LayoutSingleFile"),
                    );
                });
                widgets::hint(
                    ui,
                    t(if can_several {
                        "Wizard_Export_LayoutSingleFile_Hint"
                    } else {
                        "Wizard_Export_LayoutSingleFile_Unavailable"
                    }),
                );
            }
            if before != self.model.layout {
                let ext = self.format().map(|f| f.default_extension());
                self.model.propose_path(ext, &home_dir());
            }
            ui.add_space(6.0);
        }
        let path_error = errors
            .iter()
            .find(|k| k.starts_with("Validation_Choose"))
            .map(|k| t(k));
        let mut browse = false;
        widgets::field(
            ui,
            t(self.model.destination_label_key()),
            path_error,
            |ui| {
                ui.horizontal(|ui| {
                    crate::widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(&mut self.model.destination)
                                .desired_width(480.0),
                        ),
                        t(self.model.destination_label_key()),
                    );
                    if ui
                        .add_enabled(
                            self.dialog.is_none(),
                            egui::Button::new(t("Connection_Browse")),
                        )
                        .clicked()
                    {
                        browse = true;
                    }
                });
            },
        );
        widgets::hint(ui, t("Wizard_Export_TemplateHint"));
        if self.offers_clipboard() {
            ui.checkbox(
                &mut self.model.copy_to_clipboard,
                t("Wizard_Export_CopyToClipboard"),
            );
        }
        if browse {
            self.browse(ui.ctx());
        }
        if self.model.shows_row_limit() {
            let error = errors
                .contains(&"Validation_WholeNumber")
                .then(|| t("Validation_WholeNumber"));
            widgets::field(ui, t("Wizard_Export_MaxRows"), error, |ui| {
                crate::widgets::name_field(
                    ui.add(
                        egui::TextEdit::singleline(&mut self.model.max_rows).desired_width(120.0),
                    ),
                    t("Wizard_Export_MaxRows"),
                );
                widgets::hint(
                    ui,
                    t(if self.model.is_single() {
                        "Wizard_Export_MaxRows_Hint"
                    } else {
                        "Wizard_Export_MaxRows_HintMany"
                    }),
                );
            });
        }
        if self.model.shows_item_policies() {
            if self.model.uses_folder() {
                ui.checkbox(
                    &mut self.model.skip_existing_files,
                    t("Wizard_Export_SkipExisting"),
                );
            }
            ui.checkbox(
                &mut self.model.continue_on_error,
                t("Wizard_Export_ContinueOnError"),
            );
        }
    }

    fn summary_lines(&self) -> Vec<(String, String)> {
        let m = &self.model;
        let mut lines = Vec::new();
        let yes_no = |v: bool| {
            t(if v {
                "Wizard_Export_Summary_Yes"
            } else {
                "Wizard_Export_Summary_No"
            })
            .to_string()
        };
        lines.push((
            t("Wizard_Connection").to_string(),
            self.session
                .as_ref()
                .map(|s| crate::workspace::connection_name(s.descriptor()))
                .unwrap_or_else(|| "-".into()),
        ));
        lines.push((
            t("Wizard_Export_Content").to_string(),
            t(match m.content {
                ExportContent::Structure => "Wizard_Export_ContentStructure",
                ExportContent::StructureAndData => "Wizard_Export_ContentStructureAndData",
                ExportContent::Data => "Wizard_Export_ContentData",
            })
            .to_string(),
        ));
        if m.exports_objects {
            lines.push((
                t("Wizard_Export_Summary_Objects").to_string(),
                m.names_text(),
            ));
        } else {
            lines.push((
                t("Wizard_Export_FromQuery").to_string(),
                m.query.trim().to_string(),
            ));
        }
        if m.is_script() {
            lines.push((
                t("Wizard_Export_IncludeDrop").to_string(),
                yes_no(m.include_drop).to_string(),
            ));
            lines.push((
                t("Wizard_Export_IncludeIndexes").to_string(),
                yes_no(m.include_indexes).to_string(),
            ));
            lines.push((
                t("Wizard_Export_IncludeForeignKeys").to_string(),
                yes_no(m.include_foreign_keys).to_string(),
            ));
        } else {
            if let Some(format) = self.format() {
                lines.push((
                    t("Wizard_Format").to_string(),
                    t(format.display_name_key()).to_string(),
                ));
            } else if let Some(missing) = &self.missing_format {
                lines.push((
                    t("Wizard_Format").to_string(),
                    tf("Wizard_Export_FormatMissing", &[missing]),
                ));
            }
            for setting in &m.options.settings {
                if !setting.value.trim().is_empty() {
                    let value = if setting.kind == FormatSettingKind::Boolean {
                        yes_no(setting.value.eq_ignore_ascii_case("true"))
                    } else {
                        setting.value.clone()
                    };
                    lines.push((t(setting.display_name_key).to_string(), value));
                }
            }
        }
        if !m.is_single() {
            lines.push((
                t("Wizard_Export_Layout").to_string(),
                t(match m.layout {
                    ExportLayout::FilePerObjectInZip => "Wizard_Export_LayoutZip",
                    ExportLayout::SingleFile => "Wizard_Export_LayoutSingleFile",
                    ExportLayout::FilePerObjectInFolder => "Wizard_Export_LayoutFolder",
                })
                .to_string(),
            ));
        }
        lines.push((
            t(m.destination_label_key()).to_string(),
            m.destination.trim().to_string(),
        ));
        if m.shows_item_policies() {
            if m.uses_folder() {
                lines.push((
                    t("Wizard_Export_Summary_ExistingFiles").to_string(),
                    t(if m.skip_existing_files {
                        "Wizard_Export_Summary_Kept"
                    } else {
                        "Wizard_Export_Summary_Replaced"
                    })
                    .to_string(),
                ));
            }
            lines.push((
                t("Wizard_Export_Summary_OnError").to_string(),
                t(if m.continue_on_error {
                    "Wizard_Export_Summary_Continue"
                } else {
                    "Wizard_Export_Summary_Stop"
                })
                .to_string(),
            ));
        }
        if m.shows_row_limit() {
            let cap = m.row_cap();
            lines.push((
                t("Wizard_Export_MaxRows").to_string(),
                if cap == 0 {
                    t("Wizard_Export_Summary_AllRows").to_string()
                } else {
                    tf(
                        if m.is_single() {
                            "Wizard_Export_Summary_Rows"
                        } else {
                            "Wizard_Export_Summary_RowsEach"
                        },
                        &[&cap],
                    )
                },
            ));
        }
        lines
    }

    fn summary_step(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        widgets::hint(ui, t("Wizard_Export_Summary_Intro"));
        ui.add_space(6.0);
        if self.model.loading {
            widgets::indeterminate_bar(ui, 120.0, 4.0);
            ui.label(RichText::new(t("Wizard_Export_LoadingObjects")).color(p.ink_muted));
            return;
        }
        if self.summary.is_none() {
            self.summary = Some(self.summary_lines());
            self.summary_missing = (!self.model.missing.is_empty()).then(|| {
                tf(
                    "Wizard_Export_Summary_Missing",
                    &[&self.model.missing.join(", ")],
                )
            });
        }
        wizard::summary(ui, self.summary.as_deref().unwrap_or_default());
        if let Some(missing) = &self.summary_missing {
            ui.add_space(6.0);
            ui.label(RichText::new(missing.as_str()).color(p.warning));
        }
        if self.revealed {
            for key in self.step_errors(STEP_SUMMARY) {
                widgets::field_error(ui, t(key));
            }
        }
    }
}

/// What a node chosen in the explorer selects among the catalogue's objects.
pub fn scope_selection(scope: &MetadataNode, nodes: &[MetadataNode]) -> Vec<String> {
    let qualified = |n: &MetadataNode| n.qualified_name.clone().unwrap_or_else(|| n.name.clone());
    match scope.kind {
        MetadataNodeKind::Schema => nodes
            .iter()
            .filter(|n| {
                n.schema_name
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&scope.name))
            })
            .map(qualified)
            .collect(),
        MetadataNodeKind::Database | MetadataNodeKind::Folder => {
            // Everything below the node: its id is a prefix of theirs.
            let prefix = format!("{}/", scope.id);
            nodes
                .iter()
                .filter(|n| n.id.starts_with(&prefix))
                .map(qualified)
                .collect()
        }
        _ => nodes
            .iter()
            .filter(|n| n.id == scope.id)
            .map(qualified)
            .collect(),
    }
}

fn many_summary(result: &ExportBatchResult) -> Notification {
    if result.skipped_count() == 0 && result.failed_count() == 0 {
        return Notification::new("Transfer_ExportDone", NotificationSeverity::Success)
            .message(
                "Transfer_ExportManySummary",
                &[
                    &result.exported_count(),
                    &result.row_count(),
                    &result.destination_path.display(),
                ],
            )
            .dismiss_after(Duration::from_secs(10));
    }
    // Each object that did not go out is named, with the engine's reason: "2 not exported"
    // alone would leave the user to find out which, and why.
    let not_exported: Vec<String> = result
        .items
        .iter()
        .filter(|i| {
            matches!(
                i.outcome,
                ExportItemOutcome::Failed | ExportItemOutcome::NotRun
            )
        })
        .map(|i| match &i.error {
            Some(e) => format!(
                "{} ({})",
                i.source.display_name(),
                crate::workbench::query::failure_text(e)
            ),
            None => i.source.display_name().to_string(),
        })
        .collect();
    let failed = result.failed_count() > 0;
    Notification::new(
        if failed {
            "Transfer_ExportManyIssuesTitle"
        } else {
            "Transfer_ExportDone"
        },
        if failed {
            NotificationSeverity::Warning
        } else {
            NotificationSeverity::Success
        },
    )
    .message(
        "Transfer_ExportManyIssues",
        &[
            &result.exported_count(),
            &result.skipped_count(),
            &result.failed_count(),
            &result.row_count(),
            &result.destination_path.display(),
            &if not_exported.is_empty() {
                "-".to_string()
            } else {
                not_exported.join("; ")
            },
        ],
    )
}

fn script_summary(result: &ExportScriptResult) -> Notification {
    if result.failed_count() == 0 {
        Notification::new("Transfer_ExportDone", NotificationSeverity::Success)
            .message(
                "Transfer_ScriptSummary",
                &[
                    &result.scripted_count(),
                    &result.row_count(),
                    &result.destination_path.display(),
                ],
            )
            .dismiss_after(Duration::from_secs(10))
    } else {
        let left_out: Vec<String> = result
            .items
            .iter()
            .filter(|i| i.outcome != ExportItemOutcome::Exported)
            .map(|i| match &i.error {
                Some(e) => format!(
                    "{} ({})",
                    i.node.name,
                    crate::workbench::query::failure_text(e)
                ),
                None => i.node.name.clone(),
            })
            .collect();
        Notification::new(
            "Transfer_ExportManyIssuesTitle",
            NotificationSeverity::Warning,
        )
        .message(
            "Transfer_ScriptIssues",
            &[
                &result.scripted_count(),
                &result.failed_count(),
                &result.destination_path.display(),
                &left_out.join("; "),
            ],
        )
    }
}

impl Overlay for ExportWizard {
    fn width(&self) -> f32 {
        700.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        if self
            .overwrite_armed
            .as_ref()
            .is_some_and(|(f, _)| f.load(std::sync::atomic::Ordering::SeqCst))
            && let Some((_, destination)) = self.overwrite_armed.take()
        {
            self.run(state, destination);
        }
        self.poll_exists_check(state);
        // Connections opened or closed while the wizard is up show in its list.
        self.sessions.refresh(state);
        self.poll(state);
        if self.done {
            return OverlayResult::Close;
        }
        if let Some(repeated) = self.history.poll(state) {
            self.repeat(state, repeated);
        }
        let skipped = |s: &Self, i: usize| s.skipped(i);
        let number = self.nav.step_number(|i| skipped(self, i));
        let count = self.nav.step_count(|i| skipped(self, i));
        let switch_enabled = self.running.is_none() && !self.history.busy();
        wizard::header(
            ui,
            self.title_key,
            wizard::ViewSwitch {
                view: &mut self.view,
                steps_label: &self.steps_label,
                history_label: self.history.tab_label(),
                enabled: switch_enabled,
            },
            STEP_HEADERS[self.nav.current],
            number,
            count,
        );
        if self.view == WizardView::History {
            match self.history.ui(ui, state) {
                HistoryAction::Repeat(repeated) => self.repeat(state, repeated),
                HistoryAction::Close if Overlay::cancel(self, state) => {
                    return OverlayResult::Close;
                }
                HistoryAction::Close | HistoryAction::None => {}
            }
            return OverlayResult::Keep;
        }
        egui::ScrollArea::vertical()
            .id_salt("export_step")
            .max_height(480.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                if self.nav.current != STEP_SUMMARY {
                    // The choices can change on any other step: the summary is written again.
                    self.summary = None;
                }
                match self.nav.current {
                    STEP_SOURCE => self.source_step(ui, state),
                    STEP_FORMAT => self.format_step(ui),
                    STEP_SCRIPT => self.script_step(ui),
                    STEP_DESTINATION => self.destination_step(ui),
                    _ => self.summary_step(ui),
                }
            });
        let can_back = self.nav.previous_index(|i| skipped(self, i)).is_some();
        let is_last = self.nav.is_last(|i| skipped(self, i));
        let busy = self.running.is_some();
        let mut save_task = false;
        // A task is saved under the rules a run follows: what Export would refuse is not
        // scheduled to fail later.
        let task_problem = if is_last && self.session.is_some() {
            self.step_errors(STEP_SUMMARY).first().copied()
        } else {
            None
        };
        let task_label = if self.saved_task.is_some() {
            "Export_UpdateTask"
        } else {
            "Export_SaveAsTask"
        };
        let action = wizard::footer(ui, can_back, is_last, busy, "Wizard_Export_Run", |ui| {
            if is_last && self.session.is_some() {
                let response = widgets::button_enabled(
                    ui,
                    task_problem.is_none() && !busy,
                    Some(crate::icons::SAVE),
                    t(task_label),
                );
                let response = match task_problem {
                    Some(key) => response.on_disabled_hover_text(t(key)),
                    None => response.on_hover_text(t("Export_SaveAsTaskHint")),
                };
                save_task = response.clicked();
            }
        });
        if save_task
            && task_problem.is_none()
            && let Some(session) = &self.session
        {
            let mut entry = self.model.history_entry(
                session.descriptor(),
                crate::documents::database_of(session),
                0,
            );
            entry.exported_at = None;
            let name = entry
                .objects
                .first()
                .map(|o| o.name.clone())
                .unwrap_or_else(|| t("Export_SavedQuery").to_string());
            let id = *self.saved_task.get_or_insert_with(uuid::Uuid::new_v4);
            state.send(crate::commands::AppCommand::SaveExportAsTask(Box::new(
                gogosql_persistence::scheduler::SavedExport {
                    id,
                    name: format!(
                        "{name} ({})",
                        crate::workspace::connection_name(session.descriptor())
                    ),
                    entry,
                },
            )));
        }
        match action {
            WizardAction::Next => {
                if self.step_errors(self.nav.current).is_empty() {
                    if let Some(next) = self.nav.next_index(|i| skipped(self, i)) {
                        self.enter(next);
                    }
                } else {
                    self.revealed = true;
                }
            }
            WizardAction::Back => {
                if let Some(previous) = self.nav.previous_index(|i| skipped(self, i)) {
                    self.enter(previous);
                }
            }
            WizardAction::Finish => {
                if !self.step_errors(self.nav.current).is_empty() {
                    self.revealed = true;
                } else if self.exists_check.is_none()
                    && let Some(session) = self.session.clone()
                {
                    let destination = self
                        .model
                        .resolved_destination(&session.descriptor().display_name);
                    if self.model.uses_folder() || destination.is_empty() {
                        self.run(state, destination);
                    } else {
                        let (tx, rx) = std::sync::mpsc::channel();
                        let path = std::path::PathBuf::from(&destination);
                        std::thread::spawn(move || {
                            let _ = tx.send(path.exists());
                        });
                        self.exists_check = Some((destination, rx));
                    }
                }
            }
            WizardAction::Cancel if Overlay::cancel(self, state) => return OverlayResult::Close,
            WizardAction::Cancel => {}
            WizardAction::None => {}
        }
        if self.loading.is_some() || self.running.is_some() || self.exists_check.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        OverlayResult::Keep
    }

    fn cancel(&mut self, _state: &mut AppState) -> bool {
        // A running export is the user's work: the wizard waits for it (it can be cancelled from
        // the Task center): Cancel is disabled while busy.
        if self.running.is_some() {
            return false;
        }
        if let Some(p) = self.loading.take() {
            p.cancel();
        }
        true
    }
}

/// The largest export copied to the clipboard: past it the task fails with a coded
/// "larger than" error instead of doubling a huge file in memory.
pub const CLIPBOARD_LIMIT: u64 = 32 * 1024 * 1024;

/// Copies a finished export to the clipboard from a background task, so reading the file
/// never stalls a frame; a file over [`CLIPBOARD_LIMIT`] is refused and reported by the task
/// service.
fn copy_file_to_clipboard(state: &AppState, path: std::path::PathBuf) {
    let ctx = state.ctx.clone();
    let descriptor =
        BackgroundTaskDescriptor::new("Task_ReadingFile").category(BackgroundTaskCategory::Export);
    // Detached: the work ends by itself and its failure is reported once.
    state
        .spawn(descriptor, move |_, _| {
            let bytes = crate::results::file_io::read_limited(&path, CLIPBOARD_LIMIT)?;
            let text = match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
            };
            ctx.copy_text(text);
            ctx.request_repaint();
            Ok(())
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(schema: Option<&str>, name: &str, kind: MetadataNodeKind) -> MetadataNode {
        let mut n = MetadataNode::new(format!("db/{}/{name}", schema.unwrap_or("-")), name, kind);
        n.schema_name = schema.map(str::to_string);
        n.qualified_name = Some(match schema {
            Some(s) => format!("\"{s}\".\"{name}\""),
            None => format!("\"{name}\""),
        });
        n
    }

    fn model() -> ExportModel {
        let mut m = ExportModel::default();
        m.show_objects(vec![
            node(Some("sales"), "orders", MetadataNodeKind::Table),
            node(Some("sales"), "customers", MetadataNodeKind::Table),
            node(Some("hr"), "people", MetadataNodeKind::View),
            node(Some("hr"), "raise", MetadataNodeKind::Procedure),
        ]);
        m
    }

    #[test]
    fn a_hidden_row_limit_does_not_block() {
        let mut m = ExportModel {
            destination: "/tmp/x.sql".into(),
            max_rows: "abc".into(),
            ..Default::default()
        };
        m.set_content(ExportContent::Data);
        assert_eq!(m.destination_errors(), vec!["Validation_WholeNumber"]);
        m.set_content(ExportContent::Structure);
        assert!(m.destination_errors().is_empty());
    }

    #[test]
    fn routines_are_offered_only_in_a_script() {
        let mut m = model();
        assert_eq!(m.offered_count(), 3);
        m.set_content(ExportContent::Structure);
        assert_eq!(m.offered_count(), 4);
    }

    #[test]
    fn a_script_is_always_of_objects() {
        let mut m = model();
        m.exports_objects = false;
        m.set_content(ExportContent::StructureAndData);
        assert!(m.exports_objects);
        assert!(m.is_single());
    }

    #[test]
    fn groups_follow_schemas_and_the_filter() {
        let mut m = model();
        let groups = m.visible_groups();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, "sales");
        m.filter = "PEO".into();
        let groups = m.visible_groups();
        assert_eq!(*groups, vec![("hr".to_string(), vec![2])]);
        m.set_visible_selection(true);
        assert_eq!(m.selected_count(), 1);
    }

    #[test]
    fn validation_names_what_is_missing() {
        let mut m = model();
        assert_eq!(
            m.source_errors(false),
            vec!["Validation_ChooseConnection", "Validation_PickObjects"]
        );
        m.objects[0].selected = true;
        assert!(m.source_errors(true).is_empty());
        m.exports_objects = false;
        assert_eq!(m.source_errors(true), vec!["Validation_QueryRequired"]);
        m.max_rows = "abc".into();
        m.destination = "x".into();
        assert_eq!(m.destination_errors(), vec!["Validation_WholeNumber"]);
        m.max_rows = "-1".into();
        assert_eq!(m.destination_errors(), vec!["Validation_WholeNumber"]);
    }

    #[test]
    fn a_path_is_proposed_until_the_user_types_one() {
        let mut m = model();
        m.objects[0].selected = true;
        let home = std::path::Path::new("home");
        m.enter_destination(false, Some(".csv"), home);
        assert_eq!(
            m.destination,
            home.join("sales_orders.csv").to_string_lossy()
        );
        m.objects[1].selected = true;
        m.propose_path(Some(".csv"), home);
        assert_eq!(m.destination, home.join("export").to_string_lossy());
        m.destination = "mine".into();
        m.propose_path(Some(".csv"), home);
        assert_eq!(m.destination, "mine");
    }

    #[test]
    fn a_single_file_layout_falls_back_when_the_format_cannot() {
        let mut m = model();
        m.objects[0].selected = true;
        m.objects[1].selected = true;
        m.layout = ExportLayout::SingleFile;
        m.enter_destination(false, Some(".csv"), std::path::Path::new("h"));
        assert_eq!(m.layout, ExportLayout::FilePerObjectInFolder);
        assert!(m.uses_folder());
        assert_eq!(m.destination_label_key(), "Wizard_Export_Folder");
    }

    #[test]
    fn exported_objects_are_found_again_by_name_when_quoting_changed() {
        let mut m = model();
        let missing = m.select_exported(&[
            ExportedObject {
                name: "ORDERS".into(),
                schema_name: Some("Sales".into()),
                kind: "Table".into(),
                qualified_name: "[sales].[orders]".into(),
            },
            ExportedObject {
                name: "gone".into(),
                schema_name: Some("x".into()),
                kind: "Table".into(),
                qualified_name: "x.gone".into(),
            },
        ]);
        assert_eq!(missing, vec!["x.gone".to_string()]);
        assert!(m.objects[0].selected);
    }

    #[test]
    fn a_restored_folder_export_left_with_one_object_asks_for_a_file() {
        let object = |name: &str| ExportedObject {
            name: name.into(),
            schema_name: Some("sales".into()),
            kind: "Table".into(),
            qualified_name: format!("\"sales\".\"{name}\""),
        };
        let entry = ExportHistoryEntry {
            objects: vec![object("orders"), object("gone")],
            destination_path: "/home/u/export".into(),
            ..Default::default()
        };
        let mut m = model();
        m.destination = entry.destination_path.clone();
        assert!(m.restore_exported(&entry), "two files became one");
        assert!(
            m.destination.is_empty(),
            "the folder path is not reused as a file"
        );
        assert_eq!(m.missing, vec!["sales.gone".to_string()]);
        // Both still there: the folder export is kept as it was.
        let entry = ExportHistoryEntry {
            objects: vec![object("orders"), object("customers")],
            destination_path: "/home/u/export".into(),
            ..Default::default()
        };
        let mut m = model();
        m.destination = entry.destination_path.clone();
        assert!(!m.restore_exported(&entry));
        assert_eq!(m.destination, "/home/u/export");
    }

    #[test]
    fn objects_asked_for_before_the_list_arrives_are_ticked() {
        let mut m = ExportModel::default();
        m.preselect(vec!["\"hr\".\"people\"".into()]);
        m.show_objects(vec![node(Some("hr"), "people", MetadataNodeKind::View)]);
        assert_eq!(m.selected_count(), 1);
    }

    #[test]
    fn file_names_lose_what_a_file_system_refuses() {
        assert_eq!(sanitize_file_name("[dbo.orders]"), "dbo_orders");
        assert_eq!(sanitize_file_name("a/b:c"), "a_b_c");
    }

    #[test]
    fn a_schema_scope_selects_its_objects() {
        let nodes = vec![
            node(Some("sales"), "orders", MetadataNodeKind::Table),
            node(Some("hr"), "people", MetadataNodeKind::View),
        ];
        let mut schema = MetadataNode::new("db/sales", "sales", MetadataNodeKind::Schema);
        schema.schema_name = Some("sales".into());
        assert_eq!(
            scope_selection(&schema, &nodes),
            vec!["\"sales\".\"orders\"".to_string()]
        );
    }

    #[test]
    fn the_history_keeps_the_query_or_the_objects() {
        let mut m = model();
        m.objects[2].selected = true;
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "c".into(),
            provider_id: gogosql_abstractions::ProviderId("sqlite".into()),
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        let entry = m.history_entry(&descriptor, None, 5);
        assert_eq!(entry.objects.len(), 1);
        assert_eq!(entry.objects[0].kind, "View");
        assert!(entry.query.is_none());
        assert_eq!(entry.row_count, 5);
    }
}
