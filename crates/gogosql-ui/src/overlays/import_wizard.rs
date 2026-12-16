//! The import wizard: File →
//! Preview → Target → Mapping → Summary. The format is guessed from the file's extension, the
//! preview reads the first rows, the target is an existing table or a new one, and the mapping
//! pairs each file column with a table column (and, for a new table, a type proposed from the
//! values). Nothing is written until the user presses Import; the import runs on the background
//! task service and is remembered in the import history. The choices can be saved to a
//! `.ggsimport` definition file and opened again.
//!
//! The mapping keeps the user's edits when they step back and forth: it is rebuilt only when the
//! file, the target or the connection changed. (Comparing the file's schema by reference would make a revisit look like a new file and
//! throw the edits away.)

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
    BackgroundTaskCategory, BackgroundTaskDescriptor, ColumnMapping, DataSchema, FormatOptions,
    ImportConflictPolicy, ImportErrorPolicy, ImportHistoryEntry, ImportResult, ImportedColumn,
    InferredColumn, InferredColumnType, MetadataNode, MetadataNodeKind, Notification,
    NotificationSeverity, import_definition,
};
use gogosql_data::Session;
use gogosql_transfer::{DataFormat, ImportRequest};
use std::sync::Arc;
use std::time::Duration;

const STEP_FILE: usize = 0;
const STEP_PREVIEW: usize = 1;
const STEP_TARGET: usize = 2;
const STEP_MAPPING: usize = 3;
const STEP_SUMMARY: usize = 4;
const STEP_HEADERS: [&str; 5] = [
    "Wizard_Import_File",
    "Wizard_Import_Preview",
    "Wizard_Import_Target",
    "Wizard_Import_Mapping",
    "Wizard_Import_Summary",
];
const PREVIEW_ROWS: usize = 20;
/// How many rows the background preview reads to propose the column types of a new table: far
/// more than it shows, so a value that only turns up on row 21 still decides the type.
const TYPE_SAMPLE_ROWS: usize = 10_000;
const COLUMNS_SHOWN: usize = 12;

/// One file column and where it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMappingRow {
    pub source_column: String,
    pub source_index: usize,
    pub inferred: InferredColumnType,
    /// The translated name of `inferred`, written once with the mapping.
    pub inferred_label: String,
    pub is_included: bool,
    pub target_column: String,
    pub type_name: String,
    /// A new table: the column's type is chosen here.
    pub chooses_type: bool,
    pub available_types: Vec<String>,
}

impl ColumnMappingRow {
    /// The problems of this row, as localization keys.
    pub fn errors(&self) -> Vec<&'static str> {
        let mut errors = Vec::new();
        if !self.is_included {
            return errors;
        }
        if self.target_column.trim().is_empty() {
            errors.push("Validation_Required");
        }
        if self.chooses_type {
            if self.type_name.trim().is_empty() {
                errors.push("Validation_Required");
            } else if !is_type_name(self.type_name.trim()) {
                errors.push("Validation_TypeNameInvalid");
            }
        }
        errors
    }
}

/// What a mapping was built for; rebuilt only when one of these changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappingKey {
    pub file: String,
    pub target: String,
    pub session: Option<uuid::Uuid>,
    pub columns: Vec<String>,
}

/// The mapping step's verdict, with the fingerprint of what it was computed from.
#[derive(Debug, Clone, Default)]
pub struct MappingCheck {
    key: u64,
    /// The target columns written by more than one included mapping.
    pub duplicates: Vec<String>,
    /// The step's problems, as localization keys.
    pub errors: Vec<&'static str>,
}

/// The localization key of a conflict policy's name.
fn conflict_key(policy: ImportConflictPolicy) -> &'static str {
    match policy {
        ImportConflictPolicy::Insert => "Enum_ImportConflictPolicy_Insert",
        ImportConflictPolicy::ReplaceAll => "Enum_ImportConflictPolicy_ReplaceAll",
    }
}

/// Every choice of the import, and the rules about them.
#[derive(Debug, Clone, Default)]
pub struct ImportModel {
    /// [`Self::mapping_check`]'s last verdict: computed again only when the mapping changed,
    /// never on an idle frame of the grid.
    check: std::cell::RefCell<Option<MappingCheck>>,
    pub source_path: String,
    pub format_id: Option<String>,
    pub options: FormatOptions,
    pub schema: Option<DataSchema>,
    /// The preview's rows as shown (`None` for a null), formatted once when they arrive.
    pub preview_cells: Vec<Vec<Option<String>>>,
    /// The column types proposed from the sampled rows, one per column of `schema`.
    pub inferred: Vec<InferredColumnType>,
    pub preview_loading: bool,
    pub preview_failure: Option<String>,
    pub tables: Vec<MetadataNode>,
    pub tables_loading: bool,
    pub is_new_table: bool,
    pub selected_table: Option<usize>,
    pub new_table_name: String,
    pub conflict_policy: ImportConflictPolicy,
    pub error_policy: ImportErrorPolicy,
    /// Key columns for "update if exists" (comma-separated target columns; empty: plain insert).
    pub upsert_keys: String,
    pub mappings: Vec<ColumnMappingRow>,
    pub available_targets: Vec<String>,
    /// The target-column choices of the mapping grid ("" then every target column), built
    /// with the mapping rather than for every row of every frame.
    pub target_choices: Vec<String>,
    /// The display names of `tables`, built when the tables arrive.
    pub table_labels: Vec<String>,
    pub target_exists: bool,
    pub built_for: Option<MappingKey>,
    pub pending_columns: Vec<ImportedColumn>,
    /// The target table could not be read: the mapping step says so and offers a retry instead
    /// of passing the table off as one to create.
    pub mapping_failure: Option<String>,
    /// Where skipped rows are written (empty: not written).
    pub rejected_file: String,
    /// The rejected-rows file was chosen in a save dialog, which asked before replacing it;
    /// a typed or restored path never replaces an existing file.
    pub rejected_overwrite: bool,
    /// What is switched off on the target while the rows go in.
    pub relax: Vec<gogosql_data::admin::RelaxKind>,
    /// The CREATE TABLE for a new target, as the user edited it.
    pub create_statement: Option<String>,
    /// The [`ImportModel::shape_fingerprint`] `create_statement` was written for: a mapping
    /// edited after a Back no longer matches, and the statement is written again.
    pub create_for: Option<u64>,
}

/// Whether `sql` holds more than comments and blanks: an edited CREATE that starts with a
/// comment is still run, a failed preview (written as a `-- ` comment) is not.
pub fn has_statement(sql: &str) -> bool {
    let mut rest = sql.trim_start();
    loop {
        if let Some(line) = rest.strip_prefix("--") {
            rest = line.split_once('\n').map_or("", |(_, r)| r).trim_start();
        } else if let Some(block) = rest.strip_prefix("/*") {
            rest = block.split_once("*/").map_or("", |(_, r)| r).trim_start();
        } else {
            return !rest.is_empty();
        }
    }
}

/// `name`, `name(n)`, `name(n, m)`, optionally `[]`: a type and its size, nothing that would be a
/// statement of its own once written into the CREATE TABLE.
pub fn is_type_name(text: &str) -> bool {
    let mut rest = text.trim();
    if let Some(stripped) = rest.strip_suffix("[]") {
        rest = stripped.trim_end();
    }
    let (name, args) = match rest.find('(') {
        Some(open) => {
            let Some(inner) = rest[open + 1..].strip_suffix(')') else {
                return false;
            };
            (&rest[..open], Some(inner))
        }
        None => (rest, None),
    };
    let name = name.trim_end();
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ' ')
    {
        return false;
    }
    match args {
        None => true,
        Some(inner) => {
            let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
            if parts.is_empty()
                || parts.len() > 2
                || parts[0].is_empty()
                || !parts[0].chars().all(|c| c.is_ascii_digit())
            {
                return false;
            }
            parts.get(1).is_none_or(|second| {
                let digits = second.strip_prefix('-').unwrap_or(second);
                !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
            })
        }
    }
}

/// The parts of a dotted name, unquoted: a dot inside `"…"`, `[…]` or `` `…` `` is part of
/// the name, and a doubled closing quote inside quotes stands for one.
pub fn split_name(typed: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut close: Option<char> = None;
    let mut chars = typed.chars().peekable();
    while let Some(c) = chars.next() {
        match close {
            Some(q) if c == q => {
                if chars.peek() == Some(&q) {
                    chars.next();
                    current.push(q);
                } else {
                    close = None;
                }
            }
            Some(_) => current.push(c),
            None => match c {
                '"' => close = Some('"'),
                '`' => close = Some('`'),
                '[' => close = Some(']'),
                '.' => parts.push(std::mem::take(&mut current).trim().to_string()),
                c => current.push(c),
            },
        }
    }
    parts.push(current.trim().to_string());
    parts
}

/// `schema.table` as the engine writes it, each part quoted once.
pub fn qualify_target(quote: impl Fn(&str) -> String, target: &str) -> String {
    split_name(target)
        .iter()
        .map(|p| quote(p))
        .collect::<Vec<_>>()
        .join(".")
}

/// Whether a path is a file, asked on a background thread and remembered per path: drawing a
/// step never touches the filesystem, so a network path that does not answer cannot stall a
/// frame. Until the answer arrives the path counts as a file; reading it then reports the
/// failure.
#[derive(Default)]
struct FileProbe {
    state: std::sync::Mutex<FileProbeState>,
}

#[derive(Default)]
struct FileProbeState {
    path: String,
    answer: Option<bool>,
    pending: Option<std::sync::mpsc::Receiver<bool>>,
}

impl FileProbe {
    fn is_file(&self, path: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.path != path {
            let (tx, rx) = std::sync::mpsc::channel();
            let probed = std::path::PathBuf::from(path);
            std::thread::spawn(move || {
                let _ = tx.send(probed.is_file());
            });
            *state = FileProbeState {
                path: path.to_string(),
                answer: None,
                pending: Some(rx),
            };
        }
        if let Some(rx) = &state.pending
            && let Ok(answer) = rx.try_recv()
        {
            state.answer = Some(answer);
            state.pending = None;
        }
        state.answer.unwrap_or(true)
    }

    /// Whether an answer is still awaited (the dialog repaints until it arrives).
    fn is_pending(&self) -> bool {
        self.state
            .lock()
            .map(|s| s.pending.is_some())
            .unwrap_or(false)
    }
}

/// One part of a name as the user would type it for [`split_name`]: quoted when it holds a dot
/// or a quote character, so `sales.2024` stays one name rather than two parts.
pub fn typed_part(name: &str) -> String {
    if name.contains(['.', '"', '`', '[', ']']) {
        format!("\"{}\"", name.replace('"', "\"\""))
    } else {
        name.to_string()
    }
}

/// How many columns the preview lays out.
const PREVIEW_COLUMNS: usize = 50;

fn table_display(node: &MetadataNode) -> String {
    match node.schema_name.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => format!("{s}.{}", node.name),
        None => node.name.clone(),
    }
}

impl ImportModel {
    /// The file changed: the format follows its extension when one can read it.
    pub fn set_source_path(
        &mut self,
        path: String,
        find: impl Fn(&str) -> Option<Arc<dyn DataFormat>>,
    ) {
        if let Some(format) = find(&path).filter(|f| f.can_read()) {
            if self.format_id.as_deref() != Some(format.id().0.as_str()) {
                self.options = format.create_options();
            }
            self.format_id = Some(format.id().0);
        }
        self.source_path = path;
    }

    pub fn file_errors(&self, exists: impl Fn(&str) -> bool) -> Vec<&'static str> {
        let mut errors = Vec::new();
        if self.source_path.trim().is_empty() {
            errors.push("Validation_ChooseFileToImport");
        } else if !exists(self.source_path.trim()) {
            errors.push("Validation_FileNotFound");
        }
        if self.format_id.is_none() {
            errors.push("Validation_ChooseFormat");
        }
        errors
    }

    pub fn preview_errors(&self) -> Vec<&'static str> {
        if self.schema.as_ref().is_some_and(|s| !s.columns.is_empty()) {
            return Vec::new();
        }
        vec![if self.preview_loading {
            "Validation_StillReadingFile"
        } else if self.preview_failure.is_none() {
            "Validation_FileHasNoColumns"
        } else {
            "Validation_FileUnreadable"
        }]
    }

    /// The table as typed or chosen.
    pub fn target_table(&self) -> String {
        if self.is_new_table {
            self.new_table_name.clone()
        } else {
            self.selected_table
                .and_then(|i| self.tables.get(i))
                .map(table_display)
                .unwrap_or_default()
        }
    }

    /// Typing a table name: an existing table is chosen, anything else is a new one.
    pub fn set_target_table(&mut self, typed: &str) {
        let typed = typed.trim();
        match self.find_table(typed) {
            Some(index) => {
                self.selected_table = Some(index);
                self.is_new_table = false;
            }
            None => {
                self.new_table_name = typed.to_string();
                self.is_new_table = true;
            }
        }
    }

    pub fn find_table(&self, typed: &str) -> Option<usize> {
        if typed.is_empty() {
            return None;
        }
        let parts = split_name(typed);
        let name = parts[parts.len() - 1].as_str();
        let schema = (parts.len() > 1).then(|| parts[..parts.len() - 1].join("."));
        self.tables.iter().position(|t| {
            t.name.eq_ignore_ascii_case(name)
                && schema.as_deref().is_none_or(|s| {
                    t.schema_name
                        .as_deref()
                        .is_some_and(|ts| ts.eq_ignore_ascii_case(s))
                })
        })
    }

    pub fn qualified_target(&self, quote: impl Fn(&str) -> String) -> String {
        if self.is_new_table {
            if self.new_table_name.trim().is_empty() {
                String::new()
            } else {
                qualify_target(quote, &self.new_table_name)
            }
        } else {
            self.selected_table
                .and_then(|i| self.tables.get(i))
                .map(|t| t.qualified_name.clone().unwrap_or_else(|| t.name.clone()))
                .unwrap_or_default()
        }
    }

    /// The tables of the connection were read; what was typed before is matched against them.
    pub fn show_tables(&mut self, tables: Vec<MetadataNode>) {
        let wanted = self.target_table();
        self.tables = tables
            .into_iter()
            .filter(|n| n.kind == MetadataNodeKind::Table)
            .collect();
        self.table_labels = self.tables.iter().map(table_display).collect();
        self.selected_table = None;
        self.tables_loading = false;
        if !wanted.is_empty() {
            self.set_target_table(&wanted);
        } else if self.tables.is_empty() {
            self.is_new_table = true;
        }
    }

    pub fn target_errors(&self, has_session: bool) -> Vec<String> {
        let mut errors = Vec::new();
        if !has_session {
            errors.push(t("Validation_ChooseConnection").to_string());
        }
        if !self.is_new_table {
            if self.selected_table.is_none() {
                errors.push(t("Validation_ChooseTable").to_string());
            }
        } else if self.new_table_name.trim().is_empty() {
            errors.push(t("Validation_TableNameRequired").to_string());
        } else if split_name(&self.new_table_name)
            .iter()
            .any(|p| p.is_empty())
        {
            // "sales." or ".orders" names a schema without a table, or a table in no schema.
            errors.push(t("Validation_TableNameParts").to_string());
        } else if let Some(existing) = self.find_table(self.new_table_name.trim()) {
            // Creating a table that is already there could only fail once the import had started.
            errors.push(tf(
                "Validation_TableExists",
                &[&table_display(&self.tables[existing])],
            ));
        }
        // Compared by spelling here, as typed (no disk access on the UI thread); the import
        // service compares the resolved files again before it opens anything.
        if self.writes_rejected_file()
            && same_spelling(self.rejected_file.trim(), self.source_path.trim())
        {
            // Writing the skipped rows over the file being read would destroy it.
            errors.push(t("Validation_RejectedIsSource").to_string());
        }
        errors
    }

    /// Whether skipped rows go to a file.
    pub fn writes_rejected_file(&self) -> bool {
        self.error_policy == ImportErrorPolicy::SkipRow && !self.rejected_file.trim().is_empty()
    }

    pub fn mapping_key(&self, session: Option<uuid::Uuid>) -> MappingKey {
        MappingKey {
            file: self.source_path.trim().to_string(),
            target: self.target_table().trim().to_string(),
            session,
            columns: self.schema.as_ref().map(|s| s.names()).unwrap_or_default(),
        }
    }

    /// Whether the mapping on show still fits the file and target chosen.
    pub fn mapping_is_current(&self, key: &MappingKey) -> bool {
        !self.mappings.is_empty() && self.built_for.as_ref() == Some(key)
    }

    /// Builds the mapping from the file's columns and the target's (when it exists).
    pub fn build_mappings(
        &mut self,
        key: MappingKey,
        existing: Option<&DataSchema>,
        inferred: &[InferredColumnType],
        proposed: impl Fn(InferredColumnType) -> String,
        engine_types: &[String],
    ) {
        self.built_for = Some(key);
        self.mappings.clear();
        self.target_exists = existing.is_some();
        self.available_targets = existing.map(|s| s.names()).unwrap_or_default();
        self.target_choices = std::iter::once(String::new())
            .chain(self.available_targets.iter().cloned())
            .collect();
        let Some(schema) = self.schema.clone() else {
            return;
        };
        for (index, column) in schema.columns.iter().enumerate() {
            let source = column.name.clone();
            // A name that exists in the target is matched to it; otherwise the column is proposed
            // under its own name, which is right when the table is about to be created and is
            // left unticked when it is not, since there is nowhere for it to go.
            let matched = self
                .available_targets
                .iter()
                .find(|c| c.eq_ignore_ascii_case(&source))
                .cloned();
            let kind = inferred.get(index).copied().unwrap_or_default();
            let proposal = proposed(kind);
            let mut types = engine_types.to_vec();
            if !types.iter().any(|t| t.eq_ignore_ascii_case(&proposal)) {
                types.insert(0, proposal.clone());
            }
            self.mappings.push(ColumnMappingRow {
                source_column: source.clone(),
                source_index: index,
                inferred: kind,
                inferred_label: t(&format!("ColumnType_{kind:?}")).to_string(),
                is_included: !self.target_exists || matched.is_some(),
                target_column: matched.unwrap_or_else(|| {
                    if self.target_exists {
                        String::new()
                    } else {
                        source
                    }
                }),
                type_name: if self.target_exists {
                    String::new()
                } else {
                    proposal
                },
                chooses_type: !self.target_exists,
                available_types: types,
            });
        }
        self.apply_pending_columns();
    }

    /// Choices saved with a history entry or a definition file, applied once the mapping exists.
    pub fn apply_pending_columns(&mut self) {
        let pending = std::mem::take(&mut self.pending_columns);
        for mapping in &mut self.mappings {
            // By position; an entry saved without positions by name, exact first.
            let Some(saved) = gogosql_abstractions::choice_for_source(
                &pending,
                mapping.source_index,
                &mapping.source_column,
            ) else {
                continue;
            };
            mapping.target_column = saved.target_column.clone();
            mapping.is_included = saved.is_included;
            if mapping.chooses_type
                && saved
                    .type_name
                    .as_deref()
                    .is_some_and(|t| !t.trim().is_empty())
            {
                mapping.type_name = saved.type_name.clone().unwrap_or_default();
            }
        }
    }

    /// A hash of everything the CREATE TABLE is written from: the target name and every
    /// included column with its name and type.
    pub fn shape_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.is_new_table.hash(&mut h);
        self.new_table_name.trim().hash(&mut h);
        for m in &self.mappings {
            m.is_included.hash(&mut h);
            m.source_index.hash(&mut h);
            m.target_column.trim().hash(&mut h);
            m.type_name.trim().hash(&mut h);
        }
        h.finish()
    }

    /// Drops a CREATE TABLE written for another mapping.
    pub fn forget_stale_create(&mut self) {
        if self.create_statement.is_some() && self.create_for != Some(self.shape_fingerprint()) {
            self.create_statement = None;
            self.create_for = None;
        }
    }

    /// A CREATE TABLE preview finished for the mapping whose fingerprint was `written_for`: kept
    /// only when the mapping is still that one (a preview started before a Back and an edit is
    /// dropped). Returns whether it was kept.
    pub fn accept_create_preview(&mut self, sql: String, written_for: u64) -> bool {
        if written_for != self.shape_fingerprint() {
            return false;
        }
        self.create_statement = Some(sql);
        self.create_for = Some(written_for);
        true
    }

    /// The edited CREATE TABLE the import runs: only one written for the current mapping and
    /// holding a statement; otherwise the service writes it from the mapping.
    pub fn create_statement_to_run(&self) -> Option<String> {
        self.create_statement
            .as_deref()
            .filter(|s| has_statement(s))
            .filter(|_| self.create_for == Some(self.shape_fingerprint()))
            .map(str::to_string)
    }

    pub fn included_mappings(&self) -> Vec<ColumnMapping> {
        self.mappings
            .iter()
            .filter(|m| m.is_included && !m.target_column.trim().is_empty())
            .map(|m| ColumnMapping {
                source_column: m.source_column.clone(),
                target_column: m.target_column.trim().to_string(),
                source_index: m.source_index,
            })
            .collect()
    }

    pub fn target_columns(&self) -> Vec<InferredColumn> {
        if self.target_exists {
            return Vec::new();
        }
        self.mappings
            .iter()
            .filter(|m| m.is_included && !m.target_column.trim().is_empty())
            .map(|m| InferredColumn {
                name: m.source_column.clone(),
                kind: m.inferred,
                is_nullable: true,
                type_name: Some(m.type_name.trim().to_string()),
                source_index: Some(m.source_index),
            })
            .collect()
    }

    /// The target columns more than one included mapping writes to, each once, case ignored.
    /// Linear in the mappings, with no copy of them: it runs while the grid is drawn.
    pub fn duplicate_targets(&self) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        let mut reported = std::collections::HashSet::new();
        let mut duplicates: Vec<String> = Vec::new();
        for m in &self.mappings {
            let target = m.target_column.trim();
            if !m.is_included || target.is_empty() {
                continue;
            }
            let lower = target.to_lowercase();
            if !seen.insert(lower.clone()) && reported.insert(lower) {
                duplicates.push(target.to_string());
            }
        }
        duplicates
    }

    /// A hash of everything [`Self::mapping_errors`] reads (hashed in place, nothing copied).
    fn check_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.mapping_failure.is_some().hash(&mut h);
        self.target_exists.hash(&mut h);
        self.is_new_table.hash(&mut h);
        for m in &self.mappings {
            m.is_included.hash(&mut h);
            m.chooses_type.hash(&mut h);
            m.target_column.hash(&mut h);
            m.type_name.hash(&mut h);
        }
        h.finish()
    }

    /// The duplicates and problems of the mapping, kept until the mapping changes.
    pub fn mapping_check(&self) -> std::cell::Ref<'_, MappingCheck> {
        let key = self.check_key();
        if self.check.borrow().as_ref().is_none_or(|c| c.key != key) {
            *self.check.borrow_mut() = Some(MappingCheck {
                key,
                duplicates: self.duplicate_targets(),
                errors: self.mapping_errors(),
            });
        }
        std::cell::Ref::map(self.check.borrow(), |c| {
            c.as_ref().expect("filled just above")
        })
    }

    pub fn mapping_errors(&self) -> Vec<&'static str> {
        if self.mapping_failure.is_some() {
            return vec!["Wizard_Import_TargetReadFailed"];
        }
        let mut errors = Vec::new();
        if !self.mappings.iter().any(|m| m.is_included) {
            errors.push("Validation_IncludeOneColumn");
        }
        if self.mappings.iter().any(|m| !m.errors().is_empty()) {
            errors.push("Validation_Required");
        }
        if !self.duplicate_targets().is_empty() {
            errors.push("Wizard_Import_Mapping_Duplicate");
        }
        // A table that is not there and is not to be created leaves the rows nowhere to go.
        if !self.target_exists && !self.is_new_table {
            errors.push("Validation_TargetMissing");
        }
        errors
    }

    /// What the history and a definition file keep of this import.
    pub fn describe(
        &self,
        connection: &gogosql_abstractions::ConnectionDescriptor,
        database: Option<String>,
        row_count: u64,
    ) -> Option<ImportHistoryEntry> {
        let format_id = self.format_id.clone()?;
        Some(ImportHistoryEntry {
            database,
            imported_at: Some(chrono::Utc::now()),
            connection_id: connection.id,
            connection_name: connection.display_name.clone(),
            source_path: self.source_path.trim().to_string(),
            format_id,
            format_settings: self.options.to_map(),
            is_new_table: self.is_new_table,
            target_table: self.target_table().trim().to_string(),
            conflict_policy: self.conflict_policy,
            error_policy: self.error_policy,
            columns: self
                .mappings
                .iter()
                .map(|m| ImportedColumn {
                    source_column: m.source_column.clone(),
                    target_column: m.target_column.trim().to_string(),
                    is_included: m.is_included,
                    type_name: m.chooses_type.then(|| m.type_name.trim().to_string()),
                    source_index: Some(m.source_index),
                })
                .collect(),
            row_count,
            upsert_keys: self.upsert_keys.trim().to_string(),
            rejected_file: self.rejected_file.trim().to_string(),
            relax: self.relax.iter().map(|k| format!("{k:?}")).collect(),
            create_statement: self
                .is_new_table
                .then(|| self.create_statement.clone())
                .flatten(),
            ..Default::default()
        })
    }

    /// The columns line of the summary: "a → b (type), …".
    pub fn columns_summary(&self) -> String {
        let types: Vec<(Option<usize>, Option<String>)> = self
            .target_columns()
            .into_iter()
            .map(|c| (c.source_index, c.type_name))
            .collect();
        let pairs: Vec<String> = self
            .included_mappings()
            .into_iter()
            .map(|pair| {
                let text = if pair.source_column == pair.target_column {
                    pair.source_column.clone()
                } else {
                    format!("{} → {}", pair.source_column, pair.target_column)
                };
                match types
                    .iter()
                    .find(|(n, _)| *n == Some(pair.source_index))
                    .and_then(|(_, t)| t.clone())
                    .filter(|t| !t.is_empty())
                {
                    Some(ty) => format!("{text} ({ty})"),
                    None => text,
                }
            })
            .collect();
        let mut columns = pairs
            .iter()
            .take(COLUMNS_SHOWN)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if pairs.len() > COLUMNS_SHOWN {
            columns.push(' ');
            columns.push_str(&tf("ExportHistory_More", &[&(pairs.len() - COLUMNS_SHOWN)]));
        }
        tf(
            "Wizard_Import_Summary_ColumnCount",
            &[&pairs.len(), &columns],
        )
    }
}

/// What the preview task reads: the file's columns, the rows shown (already formatted), and the
/// column types proposed from a larger sample.
type PreviewSample = (
    DataSchema,
    Vec<Vec<Option<String>>>,
    Vec<InferredColumnType>,
);

/// What the relax support was asked for: the connection and the target table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RelaxKey {
    session: uuid::Uuid,
    is_new_table: bool,
    selected_table: Option<usize>,
    new_table_name: String,
}

/// Where a restored import is on its way to the summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Restore {
    /// Waiting for the preview and the tables before the target can be matched.
    Preview,
    /// Waiting for the mapping to be built.
    Mapping,
}

/// The import wizard dialog.
pub struct ImportWizard {
    /// Finish was pressed once on a Replace-all import; a second press runs it.
    /// Raised by the confirmation dialog once the user agrees to go ahead.
    replace_armed: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub model: ImportModel,
    nav: WizardNav,
    sessions: wizard::OpenSessions,
    session: Option<Arc<Session>>,
    formats: wizard::FormatChoices,
    revealed: bool,
    tables: Option<Pending<Vec<MetadataNode>>>,
    preview: Option<Pending<PreviewSample>>,
    /// A free rejected-rows path next to the source, looked for off the interface thread.
    rejected_proposal: Option<std::sync::mpsc::Receiver<std::path::PathBuf>>,
    /// Which engine hooks can switch things off for the target, and for which target: asked
    /// once per connection and target rather than on every frame.
    relax_support: Option<(RelaxKey, Vec<bool>)>,
    target: Option<(Pending<Option<DataSchema>>, MappingKey)>,
    running: Option<Pending<ImportResult>>,
    dialog: Option<PendingDialog>,
    restore: Option<Restore>,
    /// The table name typed while the tables were still being read.
    restore_target: Option<(bool, String)>,
    /// The edited CREATE TABLE of a restored import, put back once its mapping is rebuilt.
    restore_create: Option<String>,
    /// Whether the chosen file exists, asked off the interface thread.
    file_probe: FileProbe,
    done: bool,
    /// The CREATE TABLE being written for the summary's preview.
    /// With the [`ImportModel::shape_fingerprint`] it was started for.
    ddl_preview: Option<(Pending<String>, u64)>,
    /// The summary's lines, written once while the summary step is shown.
    summary: Option<Vec<(String, String)>>,
    /// Whether the steps or the history of the imports that ran are shown.
    view: WizardView,
    /// "New import", the switch's other side, built once.
    steps_label: String,
    history: HistoryPanel<ImportHistoryEntry>,
}

impl ImportWizard {
    pub fn new(
        state: &AppState,
        session: Option<Arc<Session>>,
        target: Option<MetadataNode>,
    ) -> Self {
        Self::build(state, session, target, HistoryPanel::new(state))
    }

    /// The wizard with its history already at hand (a repeat keeps the one it came from).
    fn build(
        state: &AppState,
        session: Option<Arc<Session>>,
        target: Option<MetadataNode>,
        history: HistoryPanel<ImportHistoryEntry>,
    ) -> Self {
        let sessions = wizard::OpenSessions::new(state);
        let session = session
            .filter(|s| s.is_open())
            .or_else(|| sessions.list().first().cloned());
        let formats = wizard::FormatChoices::new(state.transfer.registry().readable());
        let mut model = ImportModel::default();
        if let Some(first) = formats.formats.first() {
            model.format_id = Some(first.id().0);
            model.options = first.create_options();
        }
        if let Some(node) = target.filter(|n| n.kind == MetadataNodeKind::Table) {
            model.new_table_name = table_display(&node);
            model.is_new_table = true;
        }
        let mut wizard = Self {
            replace_armed: None,
            model,
            nav: WizardNav::new(STEP_HEADERS.len()),
            sessions,
            session: None,
            formats,
            revealed: false,
            tables: None,
            preview: None,
            rejected_proposal: None,
            relax_support: None,
            target: None,
            running: None,
            dialog: None,
            restore: None,
            restore_target: None,
            restore_create: None,
            summary: None,
            file_probe: FileProbe::default(),
            done: false,
            ddl_preview: None,
            view: WizardView::Steps,
            steps_label: wizard::steps_label(icons::IMPORT, "Wizard_Import_NewTab"),
            history,
        };
        wizard.set_session(state, session);
        wizard
    }

    /// Starts on a file already chosen (a file dropped on the explorer).
    pub fn with_file(mut self, state: &AppState, path: &std::path::Path) -> Self {
        let registry = state.transfer.registry().clone();
        self.model
            .set_source_path(path.to_string_lossy().into_owned(), |p| {
                registry.find_by_extension(p)
            });
        self
    }

    /// The target as a node, for the engine's import hooks.
    /// The target as a catalogue node: the chosen table's own node when it exists (its display
    /// name, split on dots, mistook a dot inside a name for a schema separator), the typed name
    /// split as typed for a new one.
    fn target_node(&self) -> MetadataNode {
        if !self.model.is_new_table
            && let Some(node) = self
                .model
                .selected_table
                .and_then(|i| self.model.tables.get(i))
        {
            return node.clone();
        }
        let mut parts = split_name(&self.model.target_table());
        let name = parts.pop().unwrap_or_default();
        let mut node = MetadataNode::new(name.clone(), name, MetadataNodeKind::Table);
        node.schema_name = parts.pop();
        node
    }

    /// The statements that switch the chosen things off and back on.
    fn relax_statements(&self) -> (Vec<String>, Vec<String>) {
        let Some(session) = &self.session else {
            return (Vec::new(), Vec::new());
        };
        let admin = session.provider().admin();
        let node = self.target_node();
        let dialect = session.dialect();
        let mut before = Vec::new();
        let mut after = Vec::new();
        for kind in &self.model.relax {
            if let Some((b, a)) = admin.import_relax(dialect.as_ref(), &node, *kind) {
                before.extend(b);
                // Switched back on in the reverse order.
                after.splice(0..0, a);
            }
        }
        (before, after)
    }

    fn start_ddl_preview(&mut self, state: &AppState) {
        let (Some(session), Some(format)) = (self.session.clone(), self.format()) else {
            return;
        };
        let m = &self.model;
        let mut request = ImportRequest::new(
            m.source_path.trim(),
            format,
            m.qualified_target(self.quote()),
        );
        request.options = m.options.clone();
        request.mappings = m.included_mappings();
        request.target_columns = m.target_columns();
        let written_for = self.model.shape_fingerprint();
        let transfer = state.transfer.clone();
        let descriptor = BackgroundTaskDescriptor::new("Wizard_Import_DdlPreview")
            .category(BackgroundTaskCategory::Import)
            .owner(session.id().to_string());
        let pending = state.spawn(descriptor, move |_, cancel| {
            transfer.preview_create_statement(session.dialect(), &request, cancel)
        });
        self.ddl_preview = Some((pending, written_for));
    }

    /// Opens on the history of the imports that ran rather than on a new one.
    pub fn showing_history(mut self) -> Self {
        self.view = WizardView::History;
        self
    }

    /// Opens with every choice of an earlier import (history or definition file).
    pub fn restore(
        state: &AppState,
        session: Option<Arc<Session>>,
        entry: ImportHistoryEntry,
    ) -> Self {
        Self::restore_with(state, session, entry, HistoryPanel::new(state))
    }

    fn restore_with(
        state: &AppState,
        session: Option<Arc<Session>>,
        entry: ImportHistoryEntry,
        history: HistoryPanel<ImportHistoryEntry>,
    ) -> Self {
        let mut wizard = Self::build(state, session.clone(), None, history);
        wizard.model.source_path = entry.source_path.clone();
        if let Some(format) = wizard
            .formats
            .formats
            .iter()
            .find(|f| f.id().0.eq_ignore_ascii_case(&entry.format_id))
        {
            wizard.model.format_id = Some(format.id().0);
            wizard.model.options = format.create_options();
        }
        wizard.model.options.apply_map(&entry.format_settings);
        wizard.model.conflict_policy = entry.conflict_policy;
        wizard.model.error_policy = entry.error_policy;
        wizard.model.pending_columns = entry.columns.clone();
        wizard.model.upsert_keys = entry.upsert_keys.clone();
        wizard.model.rejected_file = entry.rejected_file.clone();
        wizard.model.relax = gogosql_data::admin::RelaxKind::ALL
            .into_iter()
            .filter(|k| entry.relax.iter().any(|r| *r == format!("{k:?}")))
            .collect();
        wizard.restore_create = entry.create_statement.clone();
        wizard.restore_target = Some((entry.is_new_table, entry.target_table.clone()));
        if entry.is_new_table {
            wizard.model.is_new_table = true;
            wizard.model.new_table_name = entry.target_table.clone();
        } else {
            wizard.model.new_table_name = entry.target_table.clone();
        }
        // Whether the file is still there is asked off the interface thread: the restore waits
        // for the answer with the preview, and goes back to the file step when it is gone.
        wizard.file_probe.is_file(wizard.model.source_path.trim());
        if !wizard.model.file_errors(|_| true).is_empty() {
            wizard.nav.current = STEP_FILE;
            wizard.revealed = true;
            return wizard;
        }
        wizard.enter(state, STEP_PREVIEW);
        wizard.nav.current = STEP_FILE;
        wizard.restore = Some(Restore::Preview);
        if session.is_none() {
            wizard.restore = None;
            wizard.nav.current = STEP_TARGET;
            wizard.revealed = true;
        }
        wizard
    }

    /// Loads an import of the history (or of a definition file) into this wizard, in place of
    /// what it held: the steps come back with the same choices, and the history stays as it is.
    fn repeat(&mut self, state: &AppState, repeated: Repeated<ImportHistoryEntry>) {
        let history = std::mem::replace(&mut self.history, HistoryPanel::idle());
        // The wizard it replaces is dropped: its background reads are cancelled with it.
        *self = Self::restore_with(state, repeated.session, repeated.entry, history);
    }

    fn set_session(&mut self, state: &AppState, session: Option<Arc<Session>>) {
        if let Some(p) = self.tables.take() {
            p.cancel();
        }
        self.session = session.clone();
        // A restore in progress was for the connection it was saved with.
        self.restore = None;
        self.restore_target = None;
        // The table chosen on the old connection is looked for again by name on the new one
        // (show_tables picks it, or keeps it as a new table to create).
        let wanted = self.model.target_table();
        if !wanted.is_empty() {
            self.model.new_table_name = wanted;
            self.model.is_new_table = true;
        }
        self.model.tables.clear();
        self.model.selected_table = None;
        self.model.tables_loading = session.is_some();
        match session {
            Some(session) => {
                let descriptor = BackgroundTaskDescriptor::new("Wizard_Import_LoadingTables")
                    .category(BackgroundTaskCategory::Metadata)
                    .owner(session.id().to_string());
                self.tables = Some(state.spawn(descriptor, move |_, cancel| {
                    gogosql_transfer::export_catalogue(session.as_ref(), false, cancel)
                }));
            }
            None => self.model.is_new_table = true,
        }
    }

    fn format(&self) -> Option<Arc<dyn DataFormat>> {
        let id = self.model.format_id.as_deref()?;
        self.formats.find(id).cloned()
    }

    fn quote(&self) -> impl Fn(&str) -> String + use<> {
        let dialect = self.session.as_ref().map(|s| s.dialect());
        move |part: &str| match &dialect {
            Some(d) => d.quote_identifier(part),
            None => part.to_string(),
        }
    }

    fn step_errors(&self, step: usize) -> Vec<String> {
        match step {
            STEP_FILE => self
                .model
                .file_errors(|p| self.file_probe.is_file(p))
                .into_iter()
                .map(|k| t(k).to_string())
                .collect(),
            STEP_PREVIEW => self
                .model
                .preview_errors()
                .into_iter()
                .map(|k| t(k).to_string())
                .collect(),
            STEP_TARGET => self.model.target_errors(self.session.is_some()),
            STEP_MAPPING => {
                if self.target.is_some() {
                    vec![t("Validation_StillReadingObjects").to_string()]
                } else {
                    self.model
                        .mapping_check()
                        .errors
                        .iter()
                        .map(|k| t(k).to_string())
                        .collect()
                }
            }
            STEP_SUMMARY => {
                let ok = self.step_errors(STEP_FILE).is_empty()
                    && self.step_errors(STEP_TARGET).is_empty()
                    && self.model.mapping_check().errors.is_empty();
                if ok {
                    Vec::new()
                } else {
                    vec![t("Validation_ChoicesIncomplete").to_string()]
                }
            }
            _ => Vec::new(),
        }
    }

    fn enter(&mut self, state: &AppState, step: usize) {
        if step < STEP_SUMMARY {
            // The mapping may change: the CREATE TABLE is written again from it.
            self.model.create_statement = None;
        } else {
            // Back then Next: a statement written for another mapping is not run.
            self.model.forget_stale_create();
        }
        self.nav.current = step;
        self.revealed = false;
        match step {
            STEP_PREVIEW => {
                let Some(format) = self.format() else { return };
                self.model.preview_loading = true;
                self.model.preview_failure = None;
                self.model.schema = None;
                self.model.preview_cells.clear();
                self.model.inferred.clear();
                let path = std::path::PathBuf::from(self.model.source_path.trim());
                let options = self.model.options.clone();
                let transfer = state.transfer.clone();
                let descriptor = BackgroundTaskDescriptor::new("Wizard_Import_Preview")
                    .category(BackgroundTaskCategory::Import);
                self.preview = Some(state.spawn(descriptor, move |_, cancel| {
                    // One read serves both: the first rows are shown, and the whole sample
                    // proposes the column types the summary's CREATE TABLE declares.
                    let (schema, rows) = transfer.preview(
                        &path,
                        format.as_ref(),
                        &options,
                        TYPE_SAMPLE_ROWS,
                        cancel,
                    )?;
                    let inferred = gogosql_transfer::infer_column_types(&schema, &rows)
                        .into_iter()
                        .map(|c| c.kind)
                        .collect();
                    let cells = rows
                        .iter()
                        .take(PREVIEW_ROWS)
                        .map(|row| {
                            row.iter()
                                .take(PREVIEW_COLUMNS)
                                .map(|v| (!v.is_null()).then(|| crate::results::copy::display(v)))
                                .collect()
                        })
                        .collect();
                    Ok((schema, cells, inferred))
                }));
            }
            STEP_MAPPING => {
                self.model.mapping_failure = None;
                let key = self
                    .model
                    .mapping_key(self.session.as_ref().map(|s| s.id()));
                if self.model.mapping_is_current(&key) {
                    return;
                }
                let Some(session) = self.session.clone() else {
                    return;
                };
                let qualified = self.model.qualified_target(self.quote());
                if self.model.target_table().trim().is_empty() {
                    self.build_mapping(key, None);
                    return;
                }
                let transfer = state.transfer.clone();
                let descriptor = BackgroundTaskDescriptor::new("Wizard_Import_Mapping")
                    .category(BackgroundTaskCategory::Metadata)
                    .owner(session.id().to_string());
                let pending = state.spawn(descriptor, move |_, cancel| {
                    transfer.read_target_schema(session.as_ref(), &qualified, cancel)
                });
                self.target = Some((pending, key));
            }
            _ => {}
        }
    }

    fn build_mapping(&mut self, key: MappingKey, existing: Option<DataSchema>) {
        if self.model.schema.is_none() {
            return;
        }
        let inferred = self.model.inferred.clone();
        let dialect = self.session.as_ref().map(|s| s.dialect());
        let engine_types: Vec<String> = dialect
            .as_ref()
            .map(|d| {
                d.ddl()
                    .column_types()
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default();
        let proposed = |kind: InferredColumnType| {
            dialect
                .as_ref()
                .map(|d| d.column_type_name(kind))
                .unwrap_or_else(|| "TEXT".into())
        };
        self.model
            .build_mappings(key, existing.as_ref(), &inferred, proposed, &engine_types);
    }

    fn poll(&mut self, state: &mut AppState) {
        if let Some(result) = take_finished(&mut self.tables) {
            match result {
                Ok(nodes) => self.model.show_tables(nodes),
                // The list is a convenience: a catalogue that cannot be read still leaves a new table.
                Err(_) => {
                    self.model.tables_loading = false;
                    self.model.is_new_table = true;
                }
            }
            if let Some((is_new, name)) = self.restore_target.clone() {
                if is_new {
                    self.model.is_new_table = true;
                    self.model.new_table_name = name;
                } else {
                    self.model.set_target_table(&name);
                }
            }
        }
        if let Some(result) = take_finished(&mut self.preview) {
            self.model.preview_loading = false;
            match result {
                Ok((schema, cells, inferred)) => {
                    self.model.schema = Some(schema);
                    self.model.preview_cells = cells;
                    self.model.inferred = inferred;
                }
                Err(error) => {
                    if !error.is_cancelled() {
                        // A file that cannot be read is the user's problem to fix, so the wizard
                        // says so and stays on this step rather than failing half-way through.
                        self.model.preview_failure =
                            Some(crate::results::file_io::error_text(&error));
                        state.report(&error, "Error_ImportPreviewFailed");
                    }
                }
            }
        }
        if let Some((pending, _)) = &self.target
            && let Some(result) = pending.poll()
        {
            let (_, key) = self.target.take().expect("checked above");
            match result {
                Ok(existing) => self.build_mapping(key, existing),
                Err(error) => {
                    // Said here, on the step, instead of escaping the Next button; the step then
                    // offers to read the table again.
                    if !error.is_cancelled() {
                        state.report(&error, "Wizard_Import_TargetReadFailed");
                    }
                    self.model.mappings.clear();
                    self.model.built_for = None;
                    self.model.mapping_failure = Some(crate::results::file_io::error_text(&error));
                }
            }
        }
        if let Some(dialog) = &self.dialog
            && let Some(answer) = dialog.poll()
        {
            let purpose = dialog.purpose.clone();
            self.dialog = None;
            if let Some(path) = answer {
                match purpose {
                    DialogPurpose::Other(tag) if tag == "import-source" => {
                        let registry = state.transfer.registry().clone();
                        self.model
                            .set_source_path(path.to_string_lossy().into_owned(), |p| {
                                registry.find_by_extension(p)
                            });
                    }
                    DialogPurpose::Other(tag) if tag == "import-definition" => {
                        self.save_definition(state, &path)
                    }
                    DialogPurpose::Other(tag) if tag == "import-rejected" => {
                        self.model.rejected_file = path.to_string_lossy().into_owned();
                        // The save dialog asked before replacing a file that is there.
                        self.model.rejected_overwrite = true;
                    }
                    _ => {}
                }
            }
        }
        if let Some(rx) = &self.rejected_proposal
            && let Ok(path) = rx.try_recv()
        {
            self.rejected_proposal = None;
            if self.model.rejected_file.trim().is_empty() {
                self.model.rejected_file = path.to_string_lossy().into_owned();
                self.model.rejected_overwrite = false;
            }
        }
        if let Some(result) = take_finished(&mut self.running)
            && let Ok(result) = result
        {
            self.finished(state, result);
        }
        if let Some((pending, written_for)) = &self.ddl_preview
            && let Some(result) = pending.poll()
        {
            let written_for = *written_for;
            self.ddl_preview = None;
            // A preview written for a mapping edited since is dropped by the model.
            match result {
                Ok(sql) => {
                    self.model.accept_create_preview(sql, written_for);
                }
                Err(error) if !error.is_cancelled() => {
                    self.model.accept_create_preview(
                        format!("-- {}", crate::results::file_io::error_text(&error)),
                        written_for,
                    );
                }
                Err(_) => {}
            }
        }
        self.advance_restore(state);
    }

    /// A restored import moves on by itself as far as its choices are still valid.
    fn advance_restore(&mut self, state: &AppState) {
        match self.restore {
            Some(Restore::Preview)
                if self.preview.is_none()
                    && self.tables.is_none()
                    && !self.file_probe.is_pending() =>
            {
                if !self.file_probe.is_file(self.model.source_path.trim()) {
                    self.restore = None;
                    self.nav.current = STEP_FILE;
                    self.revealed = true;
                } else if !self.model.preview_errors().is_empty() {
                    self.restore = None;
                    self.nav.current = STEP_PREVIEW;
                    self.revealed = true;
                } else if !self.step_errors(STEP_TARGET).is_empty() {
                    self.restore = None;
                    self.nav.current = STEP_TARGET;
                    self.revealed = true;
                } else {
                    self.restore = Some(Restore::Mapping);
                    self.enter(state, STEP_MAPPING);
                }
            }
            Some(Restore::Mapping) if self.target.is_none() => {
                self.restore = None;
                if self.model.mapping_errors().is_empty() {
                    self.nav.current = STEP_SUMMARY;
                    if self.model.is_new_table && !self.model.target_exists {
                        self.model.create_statement = self.restore_create.take();
                        self.model.create_for = Some(self.model.shape_fingerprint());
                    }
                } else {
                    self.nav.current = STEP_MAPPING;
                    self.revealed = true;
                }
            }
            _ => {}
        }
    }

    fn finished(&mut self, state: &mut AppState, result: ImportResult) {
        // Rejected rows are a warning rather than a success: an import that says "done" while
        // having discarded rows is the outcome users notice far too late.
        let rejects = result.rejected_count;
        let notification = if rejects > 0 {
            Notification::new("Transfer_ImportDone", NotificationSeverity::Warning).message(
                "Transfer_ImportSummaryWithRejects",
                &[&result.inserted_rows, &rejects],
            )
        } else {
            Notification::new("Transfer_ImportDone", NotificationSeverity::Success)
                .message("Transfer_ImportSummary", &[&result.inserted_rows])
                .dismiss_after(Duration::from_secs(10))
        };
        state.notify(notification);
        if let Some(session) = &self.session {
            if let Some(entry) = self.model.describe(
                session.descriptor(),
                crate::documents::database_of(session),
                result.inserted_rows,
            ) {
                transfer_history::remember(state, entry);
            }
            // The table may be new: the explorer shows what is there now.
            session.invalidate(None);
            state.send(crate::commands::AppCommand::InvalidateExplorer {
                session_id: session.id(),
            });
        }
        self.done = true;
    }

    fn run(&mut self, state: &mut AppState) {
        let (Some(session), Some(format)) = (self.session.clone(), self.format()) else {
            return;
        };
        let m = &self.model;
        let mut request = ImportRequest::new(
            m.source_path.trim(),
            format,
            m.qualified_target(self.quote()),
        );
        request.options = m.options.clone();
        request.mappings = m.included_mappings();
        request.target_columns = m.target_columns();
        // The table is created only when it is genuinely missing, whatever was chosen: the
        // mapping step has just asked the engine, so the answer here is not a guess.
        request.create_target_if_missing = m.is_new_table && !m.target_exists;
        // A table made for this import holds nothing to replace.
        request.conflict_policy = if m.is_new_table {
            ImportConflictPolicy::Insert
        } else {
            m.conflict_policy
        };
        request.error_policy = m.error_policy;
        if m.writes_rejected_file() {
            request.rejected_rows_file = Some(m.rejected_file.trim().into());
            request.overwrite_rejected_rows_file = m.rejected_overwrite;
        }
        if request.create_target_if_missing {
            request.create_statement = m.create_statement_to_run();
        }
        let (before, after) = self.relax_statements();
        request.before_statements = before;
        request.after_statements = after;
        let m = &self.model;
        if !m.is_new_table && request.conflict_policy == ImportConflictPolicy::Insert {
            request.upsert_keys = m
                .upsert_keys
                .split(',')
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty())
                .collect();
        }
        let file = std::path::Path::new(m.source_path.trim())
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        let transfer = state.transfer.clone();
        let descriptor = BackgroundTaskDescriptor::new("Transfer_ImportTask")
            .category(BackgroundTaskCategory::Import)
            .owner(session.id().to_string())
            .args(&[&file]);
        self.running = Some(state.spawn(descriptor, move |ctx, cancel| {
            transfer.import(session.as_ref(), &request, ctx, cancel)
        }));
    }

    /// Writes the definition file on a background task: a slow or network folder never stalls
    /// a frame. A failure is reported by the task service, success by a notification.
    fn save_definition(&self, state: &AppState, path: &std::path::Path) {
        let Some(session) = &self.session else { return };
        let Some(entry) = self.model.describe(
            session.descriptor(),
            crate::documents::database_of(session),
            0,
        ) else {
            return;
        };
        let path = path.to_path_buf();
        let notifications = state.notifications.clone();
        let descriptor = BackgroundTaskDescriptor::new("ImportDefinition_SaveTitle")
            .category(BackgroundTaskCategory::Import);
        state
            .spawn(descriptor, move |_, _| {
                import_definition::write(&path, &entry)?;
                notifications.notify(
                    Notification::new("ImportDefinition_SavedTitle", NotificationSeverity::Success)
                        .message("ImportDefinition_Saved", &[&path.display()])
                        .dismiss_after(Duration::from_secs(6)),
                );
                Ok(())
            })
            .detach();
    }

    /// Proposes a rejected-rows file next to the source under a name no file holds yet, found
    /// off the interface thread.
    fn propose_rejected_file(&mut self) {
        if !self.model.rejected_file.trim().is_empty()
            || self.rejected_proposal.is_some()
            || self.model.source_path.trim().is_empty()
        {
            return;
        }
        let source = std::path::PathBuf::from(self.model.source_path.trim());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(gogosql_transfer::fresh_rejected_rows_path(&source));
        });
        self.rejected_proposal = Some(rx);
    }

    /// Which relax kinds the engine supports for the current target, asked again only when the
    /// connection or the target changed.
    fn relax_support(&mut self) -> Option<&[bool]> {
        let session = self.session.as_ref()?;
        let fresh = self.relax_support.as_ref().is_none_or(|(key, _)| {
            key.session != session.id()
                || key.is_new_table != self.model.is_new_table
                || key.selected_table != self.model.selected_table
                || key.new_table_name != self.model.new_table_name
        });
        if fresh {
            let admin = session.provider().admin();
            let dialect = session.dialect();
            let node = self.target_node();
            let supported = gogosql_data::admin::RelaxKind::ALL
                .into_iter()
                .map(|kind| admin.import_relax(dialect.as_ref(), &node, kind).is_some())
                .collect();
            self.relax_support = Some((
                RelaxKey {
                    session: session.id(),
                    is_new_table: self.model.is_new_table,
                    selected_table: self.model.selected_table,
                    new_table_name: self.model.new_table_name.clone(),
                },
                supported,
            ));
        }
        self.relax_support.as_ref().map(|(_, s)| s.as_slice())
    }

    // ---- steps -------------------------------------------------------------------------------

    fn file_step(&mut self, ui: &mut Ui, state: &AppState) {
        let errors = if self.revealed {
            self.model.file_errors(|p| self.file_probe.is_file(p))
        } else {
            Vec::new()
        };
        let path_error = errors
            .iter()
            .find(|k| **k != "Validation_ChooseFormat")
            .map(|k| t(k));
        let mut browse = false;
        let mut typed = None;
        widgets::field(ui, t("Wizard_Import_SourceFile"), path_error, |ui| {
            ui.horizontal(|ui| {
                // Edited in place; only a change is handed to `set_source_path`.
                if crate::widgets::name_field(
                    ui.add(
                        egui::TextEdit::singleline(&mut self.model.source_path)
                            .desired_width(480.0),
                    ),
                    t("Wizard_Import_SourceFile"),
                )
                .changed()
                {
                    typed = Some(self.model.source_path.clone());
                }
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
        });
        if let Some(text) = typed {
            let registry = state.transfer.registry().clone();
            self.model
                .set_source_path(text, |p| registry.find_by_extension(p));
        }
        if browse {
            let mut extensions: Vec<String> = self
                .formats
                .formats
                .iter()
                .flat_map(|f| {
                    f.extensions()
                        .iter()
                        .map(|e| e.trim_start_matches('.').to_string())
                })
                .collect();
            extensions.sort();
            extensions.dedup();
            self.dialog = Some(file_dialogs::open_file(
                ui.ctx(),
                DialogPurpose::Other("import-source".into()),
                t("Wizard_Import_File").to_string(),
                vec![(t("Wizard_Format").to_string(), extensions)],
            ));
        }
        let mut chosen = self.model.format_id.clone().unwrap_or_default();
        let formats = &self.formats;
        let format_error = errors
            .contains(&"Validation_ChooseFormat")
            .then(|| t("Validation_ChooseFormat"));
        let changed = widgets::field(ui, t("Wizard_Format"), format_error, |ui| {
            let changed = widgets::combo(
                ui,
                "import_format",
                t("Wizard_Format"),
                &mut chosen,
                &formats.ids,
                260.0,
                |id| formats.name(id).to_string(),
            );
            widgets::hint(ui, t("Hint_Import_Format"));
            changed
        });
        if changed {
            if let Some(format) = self.formats.find(&chosen) {
                self.model.options = format.create_options();
            }
            self.model.format_id = Some(chosen);
        }
        wizard::format_settings(
            ui,
            egui::Id::unique("import_format_settings"),
            &mut self.model.options,
        );
    }

    fn preview_step(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        if self.model.preview_loading {
            widgets::indeterminate_bar(ui, 160.0, 4.0);
            return;
        }
        if let Some(failure) = &self.model.preview_failure {
            widgets::field_error(ui, t("Validation_FileUnreadable"));
            widgets::hint(ui, failure.clone());
            return;
        }
        let Some(schema) = &self.model.schema else {
            return;
        };
        widgets::card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::both()
                .id_salt("import_preview")
                .max_height(320.0)
                .show(ui, |ui| {
                    egui::Grid::new("import_preview_grid")
                        .striped(true)
                        .spacing([14.0, 4.0])
                        .show(ui, |ui| {
                            // A very wide file would lay out thousands of labels a frame: the first
                            // columns show, the rest are counted.
                            let hidden = schema.columns.len().saturating_sub(PREVIEW_COLUMNS);
                            for column in schema.columns.iter().take(PREVIEW_COLUMNS) {
                                ui.label(
                                    RichText::new(&column.name)
                                        .family(crate::theme::semibold_family()),
                                );
                            }
                            if hidden > 0 {
                                ui.label(
                                    RichText::new(tf("ExportHistory_More", &[&hidden]))
                                        .italics()
                                        .color(p.ink_muted),
                                );
                            }
                            ui.end_row();
                            for row in &self.model.preview_cells {
                                for cell in row {
                                    match cell {
                                        Some(text) => ui.label(text.as_str()),
                                        None => ui.label(
                                            RichText::new("NULL").italics().color(p.ink_faint),
                                        ),
                                    };
                                }
                                ui.end_row();
                            }
                        });
                });
        });
        if self.revealed {
            for e in self.model.preview_errors() {
                widgets::field_error(ui, t(e));
            }
        }
    }

    fn target_step(&mut self, ui: &mut Ui, state: &AppState) {
        let p = Palette::of(ui.ctx());
        let errors = if self.revealed {
            self.model.target_errors(self.session.is_some())
        } else {
            Vec::new()
        };
        let mut new_session = None;
        widgets::field(ui, t("Wizard_Connection"), None, |ui| {
            let current = self.session.as_ref().map(|s| s.id());
            let label = self
                .session
                .as_ref()
                .map(|s| crate::workspace::connection_name(s.descriptor()))
                .unwrap_or_else(|| "-".into());
            let named = egui::ComboBox::from_id_salt("import_session")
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
        });
        if let Some(s) = new_session {
            self.set_session(state, Some(s));
        }
        if self.model.tables_loading {
            ui.horizontal(|ui| {
                widgets::indeterminate_bar(ui, 80.0, 4.0);
                ui.label(RichText::new(t("Wizard_Import_LoadingTables")).color(p.ink_muted));
            });
        } else if self.model.tables.is_empty() {
            widgets::hint(ui, t("Wizard_Import_NoTables"));
        }
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!self.model.tables.is_empty(), |ui| {
                if widgets::radio(
                    ui,
                    !self.model.is_new_table,
                    t("Wizard_Import_ExistingTable"),
                )
                .clicked()
                {
                    self.model.is_new_table = false;
                }
            });
            if widgets::radio(ui, self.model.is_new_table, t("Wizard_Import_NewTable")).clicked() {
                self.model.is_new_table = true;
            }
        });
        ui.add_space(4.0);
        if self.model.is_new_table {
            widgets::field(ui, t("Wizard_Import_TargetTable"), None, |ui| {
                crate::widgets::name_field(
                    ui.add(
                        egui::TextEdit::singleline(&mut self.model.new_table_name)
                            .desired_width(320.0),
                    ),
                    t("Wizard_Import_TargetTable"),
                );
                widgets::hint(ui, t("Hint_Import_NewTable"));
            });
        } else {
            if self.model.table_labels.len() != self.model.tables.len() {
                self.model.table_labels = self.model.tables.iter().map(table_display).collect();
            }
            let labels = &self.model.table_labels;
            let mut selected = self.model.selected_table;
            widgets::field(ui, t("Wizard_Import_ChooseTable"), None, |ui| {
                let text = selected
                    .and_then(|i| labels.get(i))
                    .cloned()
                    .unwrap_or_default();
                let named = egui::ComboBox::from_id_salt("import_table")
                    .width(320.0)
                    .selected_text(text)
                    .show_ui(ui, |ui| {
                        for (i, label) in labels.iter().enumerate() {
                            if ui.selectable_label(selected == Some(i), label).clicked() {
                                selected = Some(i);
                            }
                        }
                    });
                crate::widgets::name_combo(&named.response, t("Wizard_Import_TargetTable"));
            });
            self.model.selected_table = selected;
            widgets::field(ui, t("Wizard_Import_Conflict"), None, |ui| {
                for policy in [
                    ImportConflictPolicy::Insert,
                    ImportConflictPolicy::ReplaceAll,
                ] {
                    widgets::radio_value(
                        ui,
                        &mut self.model.conflict_policy,
                        policy,
                        t(conflict_key(policy)),
                    );
                }
            });
            if self.model.conflict_policy == ImportConflictPolicy::Insert {
                widgets::field(ui, t("Wizard_Import_UpsertKeys"), None, |ui| {
                    crate::widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(&mut self.model.upsert_keys)
                                .hint_text(t("Wizard_Import_UpsertHint"))
                                .desired_width(300.0),
                        ),
                        t("Wizard_Import_UpsertKeys"),
                    );
                });
            }
        }
        let mut skip_chosen = false;
        widgets::field(ui, t("Wizard_Import_OnError"), None, |ui| {
            for (policy, key) in [
                (ImportErrorPolicy::Abort, "Enum_ImportErrorPolicy_Abort"),
                (ImportErrorPolicy::SkipRow, "Enum_ImportErrorPolicy_SkipRow"),
            ] {
                if widgets::radio_value(ui, &mut self.model.error_policy, policy, t(key))
                    && policy == ImportErrorPolicy::SkipRow
                {
                    skip_chosen = true;
                }
            }
        });
        if skip_chosen {
            self.propose_rejected_file();
        }
        if self.model.error_policy == ImportErrorPolicy::SkipRow {
            let mut browse = false;
            widgets::field(ui, t("Wizard_Import_RejectedFile"), None, |ui| {
                ui.horizontal(|ui| {
                    if crate::widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(&mut self.model.rejected_file)
                                .hint_text(t("Wizard_Import_RejectedHint"))
                                .desired_width(300.0),
                        ),
                        t("Wizard_Import_RejectedFile"),
                    )
                    .changed()
                    {
                        // A typed path never replaces a file that is there.
                        self.model.rejected_overwrite = false;
                    }
                    browse = ui.button(t("Connection_Browse")).clicked();
                });
            });
            if browse && self.dialog.is_none() {
                let suggested = std::path::Path::new(self.model.source_path.trim())
                    .file_stem()
                    .map(|s| format!("{}_rejected.csv", s.to_string_lossy()))
                    .unwrap_or_else(|| "rejected.csv".into());
                self.dialog = Some(file_dialogs::save_file(
                    ui.ctx(),
                    DialogPurpose::Other("import-rejected".into()),
                    t("Wizard_Import_RejectedFile").to_string(),
                    suggested,
                    vec![("CSV".into(), vec!["csv".into()])],
                ));
            }
        }
        // Copied into a fixed array (no allocation): the loop below changes the model.
        let support = self.relax_support().map(|s| {
            let mut a = [false; gogosql_data::admin::RelaxKind::ALL.len()];
            for (to, from) in a.iter_mut().zip(s) {
                *to = *from;
            }
            a
        });
        if let Some(support) = support {
            widgets::field(ui, t("Wizard_Import_Relax"), None, |ui| {
                ui.vertical(|ui| {
                    for (kind, supported) in gogosql_data::admin::RelaxKind::ALL
                        .into_iter()
                        .zip(support.iter().copied())
                    {
                        let mut on = self.model.relax.contains(&kind);
                        let r = ui
                            .add_enabled(
                                supported,
                                egui::Checkbox::new(&mut on, t(kind.label_key())),
                            )
                            .on_disabled_hover_text(t("Admin_NotSupported"));
                        if r.changed() {
                            if on {
                                self.model.relax.push(kind);
                            } else {
                                self.model.relax.retain(|k| *k != kind);
                            }
                        }
                    }
                });
            });
        }
        for e in errors {
            widgets::field_error(ui, e);
        }
    }

    fn mapping_step(&mut self, ui: &mut Ui, state: &AppState) {
        let p = Palette::of(ui.ctx());
        if self.target.is_some() {
            widgets::indeterminate_bar(ui, 160.0, 4.0);
            return;
        }
        if let Some(failure) = self.model.mapping_failure.clone() {
            widgets::field_error(ui, t("Wizard_Import_TargetReadFailed"));
            widgets::hint(ui, failure);
            ui.add_space(6.0);
            if ui
                .button(format!("{}  {}", icons::REFRESH, t("Common_Retry")))
                .clicked()
            {
                self.enter(state, STEP_MAPPING);
            }
            return;
        }
        widgets::hint(
            ui,
            t(if self.model.target_exists {
                "Wizard_Import_Mapping_Existing"
            } else {
                "Wizard_Import_Mapping_New"
            }),
        );
        ui.add_space(6.0);
        // The verdict is brought up to date, then lent to the grid for the frame (no copy):
        // the rows are borrowed mutably meanwhile, and the next frame checks its key again.
        drop(self.model.mapping_check());
        let check = self.model.check.take();
        let duplicates: &[String] = check.as_ref().map_or(&[], |c| c.duplicates.as_slice());
        // Lent to the grid for the frame and put back: the rows are borrowed mutably meanwhile.
        let choices = std::mem::take(&mut self.model.target_choices);
        let target_exists = self.model.target_exists;
        let revealed = self.revealed;
        // A table that lays out only the rows in view: a file with hundreds of columns costs
        // what the visible ones cost. Each row holds a control and one line under it.
        let row_height = ui.spacing().interact_size.y + 18.0;
        let header_height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
        let mappings = &mut self.model.mappings;
        ui.push_id("import_mapping", |ui| {
            use egui_extras::{Column, TableBuilder};
            TableBuilder::new(ui)
                .striped(true)
                .max_scroll_height(340.0)
                .column(Column::exact(24.0))
                .column(Column::auto().at_least(140.0).clip(true))
                .column(Column::exact(212.0))
                .column(Column::remainder().at_least(190.0))
                .header(header_height, |mut header| {
                    header.col(|ui| crate::widgets::header_band(ui));
                    for caption in [
                        t("Wizard_Import_File"),
                        t("Wizard_Import_TargetTable"),
                        if target_exists {
                            ""
                        } else {
                            t("Wizard_Import_Mapping_Type")
                        },
                    ] {
                        header.col(|ui| {
                            crate::widgets::header_band(ui);
                            ui.label(RichText::new(caption).size(12.0).color(p.ink_muted));
                        });
                    }
                })
                .body(|body| {
                    body.rows(row_height, mappings.len(), |mut row| {
                        let index = row.index();
                        let Some(mapping) = mappings.get_mut(index) else {
                            return;
                        };
                        row.col(|ui| {
                            widgets::name_checkbox(
                                ui,
                                &mut mapping.is_included,
                                &mapping.source_column,
                            );
                        });
                        row.col(|ui| {
                            ui.vertical(|ui| {
                                ui.label(&mapping.source_column);
                                ui.label(
                                    RichText::new(mapping.inferred_label.as_str())
                                        .size(11.0)
                                        .color(p.ink_muted),
                                );
                            });
                        });
                        row.col(|ui| {
                            ui.add_enabled_ui(mapping.is_included, |ui| {
                                ui.vertical(|ui| {
                                    if target_exists {
                                        widgets::combo(
                                            ui,
                                            ("map_target", index),
                                            t("A11y_TargetColumn"),
                                            &mut mapping.target_column,
                                            &choices,
                                            200.0,
                                            |c| c.clone(),
                                        );
                                    } else {
                                        crate::widgets::name_field(
                                            ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut mapping.target_column,
                                                )
                                                .desired_width(200.0),
                                            ),
                                            t("A11y_TargetColumn"),
                                        );
                                    }
                                    let duplicate = duplicates.iter().any(|d| {
                                        d.eq_ignore_ascii_case(mapping.target_column.trim())
                                    });
                                    if duplicate {
                                        ui.label(
                                            RichText::new(format!(
                                                "{}  {}",
                                                icons::WARNING,
                                                t("Wizard_Import_Mapping_Duplicate")
                                            ))
                                            .size(11.0)
                                            .color(p.danger),
                                        );
                                    } else if revealed
                                        && mapping.is_included
                                        && mapping.target_column.trim().is_empty()
                                    {
                                        widgets::field_error(ui, t("Validation_Required"));
                                    }
                                });
                            });
                        });
                        row.col(|ui| {
                            ui.add_enabled_ui(mapping.is_included, |ui| {
                                ui.vertical(|ui| {
                                    if mapping.chooses_type {
                                        widgets::editable_combo(
                                            ui,
                                            ("map_type", index),
                                            t("Wizard_Import_Mapping_Type"),
                                            &mut mapping.type_name,
                                            &mapping.available_types,
                                            180.0,
                                        );
                                        if revealed
                                            && let Some(e) = mapping
                                                .errors()
                                                .into_iter()
                                                .find(|e| *e == "Validation_TypeNameInvalid")
                                        {
                                            widgets::field_error(ui, t(e));
                                        }
                                    }
                                });
                            });
                        });
                    });
                });
        });
        self.model.target_choices = choices;
        *self.model.check.borrow_mut() = check;
        if self.revealed {
            for &e in self.model.mapping_check().errors.iter() {
                if e != "Wizard_Import_Mapping_Duplicate" {
                    widgets::field_error(ui, t(e));
                }
            }
        }
    }

    /// The summary's lines, written once while the summary step is shown.
    fn summary_lines(&self) -> Vec<(String, String)> {
        let m = &self.model;
        let mut lines: Vec<(&str, String)> = vec![
            (
                t("Wizard_Connection"),
                self.session
                    .as_ref()
                    .map(|s| crate::workspace::connection_name(s.descriptor()))
                    .unwrap_or_else(|| "-".into()),
            ),
            (t("Wizard_Import_SourceFile"), m.source_path.clone()),
            (
                t("Wizard_Format"),
                self.format()
                    .map(|f| t(f.display_name_key()))
                    .unwrap_or_else(|| "-")
                    .to_string(),
            ),
            (
                t("Wizard_Import_TargetTable"),
                tf(
                    if m.is_new_table {
                        "Wizard_Import_Summary_NewTable"
                    } else {
                        "Wizard_Import_Summary_ExistingTable"
                    },
                    &[&m.target_table()],
                ),
            ),
        ];
        if !m.is_new_table {
            lines.push((
                t("Wizard_Import_Conflict"),
                t(conflict_key(m.conflict_policy)).to_string(),
            ));
        }
        lines.push((
            t("Wizard_Import_OnError"),
            t(&format!("Enum_ImportErrorPolicy_{:?}", m.error_policy)).to_string(),
        ));
        if m.error_policy == ImportErrorPolicy::SkipRow {
            lines.push((
                t("Wizard_Import_RejectedFile"),
                if m.writes_rejected_file() {
                    m.rejected_file.trim().to_string()
                } else {
                    t("Wizard_Import_Summary_RejectedNone").to_string()
                },
            ));
        }
        lines.push((t("Wizard_Import_Summary_Columns"), m.columns_summary()));
        lines.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
    }

    fn summary_step(&mut self, ui: &mut Ui, state: &AppState) {
        // A preview started for a mapping edited since (Back, edit, Next) is cancelled on drop.
        if self
            .ddl_preview
            .as_ref()
            .is_some_and(|(_, written_for)| *written_for != self.model.shape_fingerprint())
        {
            self.ddl_preview = None;
        }
        if self.model.is_new_table
            && !self.model.target_exists
            && self.model.create_statement.is_none()
            && self.ddl_preview.is_none()
        {
            self.start_ddl_preview(state);
        }
        widgets::hint(ui, t("Wizard_Import_Summary_Intro"));
        ui.add_space(6.0);
        if self.summary.is_none() {
            self.summary = Some(self.summary_lines());
        }
        wizard::summary(ui, self.summary.as_deref().unwrap_or_default());
        let m = &self.model;
        if m.is_new_table && !m.target_exists {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(t("Wizard_Import_DdlPreview")).strong());
                if self.ddl_preview.is_some() {
                    ui.spinner();
                } else if ui.button(t("Wizard_Import_DdlRegenerate")).clicked() {
                    self.model.create_statement = None;
                }
            });
            if let Some(sql) = &mut self.model.create_statement {
                egui::ScrollArea::vertical()
                    .id_salt("import_ddl")
                    .max_height(180.0)
                    .show(ui, |ui| {
                        crate::widgets::name_field(
                            ui.add(
                                egui::TextEdit::multiline(sql)
                                    .code_editor()
                                    .desired_rows(6)
                                    .desired_width(f32::INFINITY),
                            ),
                            t("A11y_Preview"),
                        );
                    });
                widgets::hint(ui, t("Wizard_Import_DdlHint"));
            }
        }
        if self.revealed {
            for e in self.step_errors(STEP_SUMMARY) {
                widgets::field_error(ui, e);
            }
        }
    }
}

/// The import wizard for a file dropped on a table or schema of the explorer: built on its first
/// frame, where the application state it needs is at hand.
pub struct DroppedFileImport {
    session: Arc<Session>,
    node: MetadataNode,
    path: std::path::PathBuf,
    inner: Option<ImportWizard>,
}

impl DroppedFileImport {
    pub fn new(session: Arc<Session>, node: MetadataNode, path: std::path::PathBuf) -> Self {
        Self {
            session,
            node,
            path,
            inner: None,
        }
    }
}

impl Overlay for DroppedFileImport {
    fn width(&self) -> f32 {
        720.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let inner = self.inner.get_or_insert_with(|| {
            let target = (self.node.kind == MetadataNodeKind::Table).then(|| self.node.clone());
            let mut wizard = ImportWizard::new(state, Some(self.session.clone()), target)
                .with_file(state, &self.path);
            if self.node.kind == MetadataNodeKind::Schema {
                // A new table in the schema, named after the file.
                let stem = self
                    .path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "imported".into());
                wizard.model.is_new_table = true;
                wizard.model.new_table_name =
                    format!("{}.{}", typed_part(&self.node.name), typed_part(&stem));
            }
            wizard
        });
        inner.ui(ui, state)
    }

    fn cancel(&mut self, state: &mut AppState) -> bool {
        self.inner.as_mut().is_none_or(|w| w.cancel(state))
    }
}

impl Overlay for ImportWizard {
    fn width(&self) -> f32 {
        720.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        if self
            .replace_armed
            .as_ref()
            .is_some_and(|f| f.load(std::sync::atomic::Ordering::SeqCst))
        {
            self.replace_armed = None;
            self.run(state);
        }
        // Connections opened or closed while the wizard is up show in its list.
        self.sessions.refresh(state);
        self.poll(state);
        if self.done {
            return OverlayResult::Close;
        }
        if let Some(repeated) = self.history.poll(state) {
            self.repeat(state, repeated);
        }
        let number = self.nav.step_number(|_| false);
        let count = self.nav.step_count(|_| false);
        let switch_enabled = self.running.is_none() && !self.history.busy();
        wizard::header(
            ui,
            "Wizard_Import_Title",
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
        let restoring = self.restore.is_some();
        egui::ScrollArea::vertical()
            .id_salt("import_step")
            .max_height(480.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                if restoring {
                    widgets::indeterminate_bar(ui, 160.0, 4.0);
                    return;
                }
                if self.nav.current != STEP_SUMMARY {
                    // The choices can change on any other step: the summary is written again.
                    self.summary = None;
                }
                match self.nav.current {
                    STEP_FILE => self.file_step(ui, state),
                    STEP_PREVIEW => self.preview_step(ui),
                    STEP_TARGET => self.target_step(ui, state),
                    STEP_MAPPING => self.mapping_step(ui, state),
                    _ => self.summary_step(ui, state),
                }
            });
        let busy = self.running.is_some() || restoring;
        let can_save =
            self.session.is_some() && self.model.format_id.is_some() && self.dialog.is_none();
        let mut save = false;
        let action = wizard::footer(
            ui,
            self.nav.current > 0,
            self.nav.current == STEP_SUMMARY,
            busy,
            "Wizard_Import_Run",
            |ui| {
                if widgets::button_enabled(
                    ui,
                    can_save && !busy,
                    Some(icons::SAVE),
                    t("ImportHistory_SaveDefinition"),
                )
                .clicked()
                {
                    save = true;
                }
            },
        );
        if save {
            let name = std::path::Path::new(self.model.source_path.trim())
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "import".into());
            self.dialog = Some(file_dialogs::save_file(
                ui.ctx(),
                DialogPurpose::Other("import-definition".into()),
                t("ImportDefinition_SaveTitle").to_string(),
                format!("{name}.{}", import_definition::EXTENSION),
                vec![("GoGoSql".into(), vec![import_definition::EXTENSION.into()])],
            ));
        }
        match action {
            WizardAction::Next => {
                if self.step_errors(self.nav.current).is_empty() {
                    let next = self.nav.current + 1;
                    self.enter(state, next);
                } else {
                    self.revealed = true;
                }
            }
            WizardAction::Back => {
                if self.nav.current > 0 {
                    // Going back never reloads anything: what was chosen further on is kept.
                    self.nav.current -= 1;
                    self.revealed = false;
                }
            }
            WizardAction::Finish => {
                let replaces = !self.model.is_new_table
                    && self.model.conflict_policy == ImportConflictPolicy::ReplaceAll;
                if !self.step_errors(STEP_SUMMARY).is_empty() {
                    self.revealed = true;
                } else if replaces {
                    // Replace all deletes every row of the table first: asked, and named loudly
                    // on a production connection.
                    let production = self.session.as_ref().is_some_and(|s| {
                        s.descriptor().environment
                            == gogosql_abstractions::ConnectionEnvironment::Production
                    });
                    let key = if production {
                        "Wizard_Import_ReplaceAllProduction"
                    } else {
                        "Wizard_Import_ReplaceAllConfirm"
                    };
                    let table = self.model.target_table().trim().to_string();
                    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    self.replace_armed = Some(flag.clone());
                    let confirmation = super::confirmation::Confirmation::new(
                        t("Wizard_Import_ReplaceAllTitle"),
                        tf(key, &[&table]),
                        t("Wizard_Import_ReplaceAllAction"),
                        Vec::new(),
                    )
                    .signal(flag);
                    state.send(crate::commands::AppCommand::ShowConfirmation(Box::new(
                        confirmation,
                    )));
                } else {
                    self.run(state);
                }
            }
            WizardAction::Cancel if Overlay::cancel(self, state) => return OverlayResult::Close,
            WizardAction::Cancel => {}
            WizardAction::None => {}
        }
        if self.tables.is_some()
            || self.preview.is_some()
            || self.target.is_some()
            || self.running.is_some()
            || self.file_probe.is_pending()
            || self.rejected_proposal.is_some()
        {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        OverlayResult::Keep
    }

    fn cancel(&mut self, _state: &mut AppState) -> bool {
        if self.running.is_some() {
            return false;
        }
        if let Some(p) = self.tables.take() {
            p.cancel();
        }
        if let Some(p) = self.preview.take() {
            p.cancel();
        }
        if let Some((p, _)) = self.target.take() {
            p.cancel();
        }
        true
    }
}

/// Whether two paths name the same file once `.` parts are dropped and `..` parts resolved
/// (case ignored on Windows): `./f.csv` and `f.csv` are one file.
fn same_spelling(a: &str, b: &str) -> bool {
    use std::path::{Component, Path, PathBuf};
    fn normal(path: &str) -> PathBuf {
        let mut out = PathBuf::new();
        for part in Path::new(path).components() {
            match part {
                Component::CurDir => {}
                Component::ParentDir if out.file_name().is_some() => {
                    out.pop();
                }
                other => out.push(other),
            }
        }
        out
    }
    let (a, b) = (normal(a), normal(b));
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{DataColumn, ValueKind};

    fn schema(names: &[&str]) -> DataSchema {
        DataSchema {
            columns: names
                .iter()
                .map(|n| DataColumn {
                    name: n.to_string(),
                    kind: ValueKind::Text,
                    is_nullable: true,
                })
                .collect(),
        }
    }

    fn table(schema: Option<&str>, name: &str) -> MetadataNode {
        let mut n = MetadataNode::new(name, name, MetadataNodeKind::Table);
        n.schema_name = schema.map(str::to_string);
        n.qualified_name = Some(format!("q.{name}"));
        n
    }

    fn model_with_file() -> ImportModel {
        let mut m = ImportModel {
            source_path: "f.csv".into(),
            schema: Some(schema(&["id", "Name", "extra"])),
            ..Default::default()
        };
        m.is_new_table = true;
        m.new_table_name = "people".into();
        m
    }

    fn key(m: &ImportModel) -> MappingKey {
        m.mapping_key(None)
    }

    #[test]
    fn columns_differing_only_by_case_keep_their_own_choices() {
        let mut m = ImportModel {
            source_path: "f.csv".into(),
            schema: Some(schema(&["code", "Code"])),
            ..Default::default()
        };
        m.is_new_table = true;
        m.new_table_name = "t".into();
        m.pending_columns = vec![
            ImportedColumn {
                source_column: "code".into(),
                target_column: "a".into(),
                is_included: true,
                type_name: Some("INTEGER".into()),
                source_index: Some(0),
            },
            ImportedColumn {
                source_column: "Code".into(),
                target_column: "b".into(),
                is_included: true,
                type_name: Some("VARCHAR(20)".into()),
                source_index: Some(1),
            },
        ];
        let k = key(&m);
        m.build_mappings(k, None, &[], |_| "TEXT".into(), &[]);
        assert_eq!(m.mappings[1].target_column, "b");
        assert_eq!(m.mappings[1].type_name, "VARCHAR(20)");
        let columns = m.target_columns();
        assert_eq!(columns[1].source_index, Some(1));
        assert_eq!(columns[1].type_name.as_deref(), Some("VARCHAR(20)"));
        let summary = m.columns_summary();
        assert!(summary.contains("Code → b (VARCHAR(20))"), "{summary}");
        assert!(summary.contains("code → a (INTEGER)"), "{summary}");
    }

    #[test]
    fn the_rejected_file_check_ignores_dot_parts() {
        assert!(same_spelling("./f.csv", "f.csv"));
        assert!(same_spelling("dir/../f.csv", "f.csv"));
        assert!(!same_spelling("g.csv", "f.csv"));
    }

    #[test]
    fn type_names_are_a_type_and_its_size_only() {
        for good in [
            "INTEGER",
            "varchar(20)",
            "NUMERIC(10, 2)",
            "double precision",
            "int[]",
            "_x",
            "DECIMAL(5,-2)",
        ] {
            assert!(is_type_name(good), "{good}");
        }
        for bad in [
            "",
            "1int",
            "int; drop table x",
            "varchar(",
            "varchar(a)",
            "int(1,2,3)",
            "int) x",
        ] {
            assert!(!is_type_name(bad), "{bad}");
        }
    }

    #[test]
    fn targets_are_quoted_part_by_part_once() {
        let quote = |p: &str| format!("\"{p}\"");
        assert_eq!(
            qualify_target(quote, "sales.[orders]"),
            "\"sales\".\"orders\""
        );
        assert_eq!(qualify_target(quote, "s.\"a.b\""), "\"s\".\"a.b\"");
        assert_eq!(
            split_name("[x.y].\"q\"\"r\""),
            vec!["x.y".to_string(), "q\"r".to_string()]
        );
        // A dropped file's stem with dots stays one name.
        let typed = format!("{}.{}", typed_part("dbo"), typed_part("sales.2024"));
        assert_eq!(split_name(&typed), ["dbo", "sales.2024"]);
        assert_eq!(split_name(&typed_part("a\"b.c")), ["a\"b.c"]);
    }

    #[test]
    fn a_typed_name_finds_an_existing_table_or_makes_a_new_one() {
        let mut m = ImportModel {
            tables: vec![table(Some("sales"), "orders"), table(None, "people")],
            ..Default::default()
        };
        m.set_target_table("SALES.\"Orders\"");
        assert_eq!((m.is_new_table, m.selected_table), (false, Some(0)));
        m.tables.push(table(Some("dw"), "fact.sales"));
        m.set_target_table("dw.\"fact.sales\"");
        assert_eq!((m.is_new_table, m.selected_table), (false, Some(2)));
        m.set_target_table("other.orders");
        assert!(m.is_new_table);
        assert_eq!(m.new_table_name, "other.orders");
        assert!(m.target_errors(true).is_empty());
        m.new_table_name = "people".into();
        assert_eq!(m.target_errors(true).len(), 1);
        m.new_table_name = "sales.".into();
        assert_eq!(m.target_errors(true).len(), 1);
    }

    #[test]
    fn a_new_table_maps_every_column_with_a_proposed_type() {
        let mut m = model_with_file();
        let k = key(&m);
        m.build_mappings(
            k,
            None,
            &[InferredColumnType::WholeNumber],
            |kind| format!("{kind:?}"),
            &["TEXT".into()],
        );
        assert_eq!(m.mappings.len(), 3);
        assert!(m.mappings.iter().all(|r| r.is_included && r.chooses_type));
        assert_eq!(m.mappings[0].type_name, "WholeNumber");
        assert_eq!(
            m.mappings[0].available_types,
            vec!["WholeNumber".to_string(), "TEXT".to_string()]
        );
        assert!(m.mapping_errors().is_empty());
        assert_eq!(m.target_columns().len(), 3);
    }

    #[test]
    fn an_existing_table_maps_matching_names_only() {
        let mut m = model_with_file();
        m.is_new_table = false;
        let k = key(&m);
        m.build_mappings(
            k,
            Some(&schema(&["ID", "name"])),
            &[],
            |_| "TEXT".into(),
            &[],
        );
        assert_eq!(m.mappings[0].target_column, "ID");
        assert!(!m.mappings[2].is_included);
        assert!(m.target_columns().is_empty());
        assert_eq!(m.included_mappings().len(), 2);
    }

    #[test]
    fn mapping_edits_survive_a_revisit_and_change_with_the_target() {
        let mut m = model_with_file();
        let k = key(&m);
        m.build_mappings(k, None, &[], |_| "TEXT".into(), &[]);
        m.mappings[1].target_column = "full_name".into();
        m.mappings[2].is_included = false;
        // Stepping back and forward with the same file and table: the same key.
        assert!(m.mapping_is_current(&key(&m)));
        // A schema read again is equal by value, not by identity.
        m.schema = Some(schema(&["id", "Name", "extra"]));
        assert!(m.mapping_is_current(&key(&m)));
        m.new_table_name = "other".into();
        assert!(!m.mapping_is_current(&key(&m)));
    }

    #[test]
    fn a_new_table_name_is_checked_part_by_part_and_never_names_the_source_for_rejects() {
        let mut m = model_with_file();
        m.new_table_name = "\"\".orders".into();
        assert!(
            m.target_errors(true)
                .contains(&t("Validation_TableNameParts").to_string())
        );
        // A dot inside quotes belongs to the name.
        m.new_table_name = "\"sales.2024\"".into();
        assert!(m.target_errors(true).is_empty());
        m.error_policy = ImportErrorPolicy::SkipRow;
        m.rejected_file = " f.csv ".into();
        assert!(
            m.target_errors(true)
                .contains(&t("Validation_RejectedIsSource").to_string())
        );
        m.rejected_file = "f_rejected.csv".into();
        assert!(m.target_errors(true).is_empty());
    }

    #[test]
    fn duplicates_and_missing_targets_are_errors() {
        let mut m = model_with_file();
        let k = key(&m);
        m.build_mappings(k, None, &[], |_| "TEXT".into(), &[]);
        m.mappings[1].target_column = "ID".into();
        assert_eq!(m.duplicate_targets(), vec!["ID".to_string()]);
        assert!(
            m.mapping_errors()
                .contains(&"Wizard_Import_Mapping_Duplicate")
        );
        m.mappings[1].target_column = String::new();
        assert!(m.mapping_errors().contains(&"Validation_Required"));
        for r in &mut m.mappings {
            r.is_included = false;
        }
        assert!(m.mapping_errors().contains(&"Validation_IncludeOneColumn"));
    }

    #[test]
    fn saved_columns_are_applied_once_the_mapping_exists() {
        let mut m = model_with_file();
        m.pending_columns = vec![ImportedColumn {
            source_column: "NAME".into(),
            target_column: "n".into(),
            is_included: false,
            type_name: Some("VARCHAR(10)".into()),
            source_index: None,
        }];
        let k = key(&m);
        m.build_mappings(k, None, &[], |_| "TEXT".into(), &[]);
        assert_eq!(m.mappings[1].target_column, "n");
        assert!(!m.mappings[1].is_included);
        assert_eq!(m.mappings[1].type_name, "VARCHAR(10)");
        assert!(m.pending_columns.is_empty());
    }

    #[test]
    fn a_description_round_trips_through_a_definition_file() {
        let mut m = model_with_file();
        m.format_id = Some("csv".into());
        let k = key(&m);
        m.build_mappings(k, None, &[], |_| "TEXT".into(), &[]);
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "c".into(),
            provider_id: gogosql_abstractions::ProviderId("sqlite".into()),
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        m.upsert_keys = "id".into();
        m.rejected_file = "/tmp/rejected.csv".into();
        m.relax = vec![gogosql_data::admin::RelaxKind::Triggers];
        m.create_statement = Some("CREATE TABLE people (n TEXT)".into());
        let entry = m
            .describe(&descriptor, None, 0)
            .expect("a format is chosen");
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("x.ggsimport");
        import_definition::write(&path, &entry).expect("written");
        let read = import_definition::read(&path).expect("read");
        assert_eq!(read.columns, entry.columns);
        assert_eq!(read.target_table, "people");
        assert!(read.is_new_table);
        assert_eq!(read.upsert_keys, "id");
        assert_eq!(read.rejected_file, "/tmp/rejected.csv");
        assert_eq!(read.relax, ["Triggers"]);
        assert_eq!(
            read.create_statement.as_deref(),
            Some("CREATE TABLE people (n TEXT)")
        );
    }

    #[test]
    fn comment_led_create_is_kept() {
        assert!(has_statement("-- mine\nCREATE TABLE t (a INT)"));
        assert!(has_statement("/* x */ CREATE TABLE t (a INT)"));
        assert!(!has_statement("-- GGS-IMP-0001 failed"));
        assert!(!has_statement("  \n"));
    }

    #[test]
    fn edited_mapping_drops_the_old_create() {
        let mut m = ImportModel {
            is_new_table: true,
            new_table_name: "people".into(),
            ..Default::default()
        };
        m.create_statement = Some("CREATE TABLE people (n TEXT)".into());
        m.create_for = Some(m.shape_fingerprint());
        m.forget_stale_create();
        assert!(m.create_statement.is_some(), "same mapping keeps the edit");
        m.new_table_name = "persons".into();
        m.forget_stale_create();
        assert!(m.create_statement.is_none(), "a changed mapping drops it");
    }

    #[test]
    fn late_preview_for_an_edited_mapping_is_never_run() {
        let mut m = ImportModel {
            is_new_table: true,
            new_table_name: "people".into(),
            ..Default::default()
        };
        // The preview starts on the summary, then the user goes Back and edits the mapping.
        let started_for = m.shape_fingerprint();
        m.new_table_name = "persons".into();
        assert!(!m.accept_create_preview("CREATE TABLE people (n TEXT)".into(), started_for));
        assert!(m.create_statement.is_none());
        assert!(m.create_statement_to_run().is_none());
        // A preview for the current mapping is kept and run.
        let now = m.shape_fingerprint();
        assert!(m.accept_create_preview("CREATE TABLE persons (n TEXT)".into(), now));
        assert_eq!(
            m.create_statement_to_run().as_deref(),
            Some("CREATE TABLE persons (n TEXT)")
        );
        // A statement whose mapping changed afterwards is not run either.
        m.new_table_name = "folk".into();
        assert!(m.create_statement_to_run().is_none());
    }
}
