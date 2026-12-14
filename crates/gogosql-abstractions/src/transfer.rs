//! Import/export contracts. Formats are registered explicitly and the wizard is generated from
//! what they declare.

use crate::{MetadataNodeKind, Value, ValueKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The kind of value a file column appears to hold, inferred from the data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum InferredColumnType {
    #[default]
    Text,
    WholeNumber,
    FractionalNumber,
    Boolean,
    Date,
    DateTime,
    /// A timestamp with its UTC offset: an instant, declared with the engine's zoned type.
    ZonedDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferredColumn {
    pub name: String,
    pub kind: InferredColumnType,
    pub is_nullable: bool,
    /// The engine type the user chose, in the dialect's words; `None` uses the dialect's match.
    pub type_name: Option<String>,
    /// The position of the source column it describes ([`ColumnMapping::source_index`]): two
    /// file columns whose names differ only by case (`Id`, `ID`) keep their own types. `None`
    /// in definitions saved before it existed, which are matched by name.
    #[serde(default)]
    pub source_index: Option<usize>,
}

/// A saved choice about one source column of an import: its position, when it was saved with
/// one, and its name.
pub trait SourceColumnChoice {
    fn source_position(&self) -> Option<usize>;
    fn source_name(&self) -> &str;
}

impl SourceColumnChoice for InferredColumn {
    fn source_position(&self) -> Option<usize> {
        self.source_index
    }
    fn source_name(&self) -> &str {
        &self.name
    }
}

impl SourceColumnChoice for ImportedColumn {
    fn source_position(&self) -> Option<usize> {
        self.source_index
    }
    fn source_name(&self) -> &str {
        &self.source_column
    }
}

/// The saved choice for the source column at `index` named `name`: the one saved with that
/// position; else, among choices saved without positions (older definitions), the one with that
/// exact name, then the one spelled alike ignoring case. The one lookup the import and its
/// wizard share, so `Id` and `ID` keep their own choices.
pub fn choice_for_source<'a, T: SourceColumnChoice>(
    choices: &'a [T],
    index: usize,
    name: &str,
) -> Option<&'a T> {
    let unpositioned = || choices.iter().filter(|c| c.source_position().is_none());
    choices
        .iter()
        .find(|c| c.source_position() == Some(index))
        .or_else(|| unpositioned().find(|c| c.source_name() == name))
        .or_else(|| unpositioned().find(|c| c.source_name().eq_ignore_ascii_case(name)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataColumn {
    pub name: String,
    pub kind: ValueKind,
    pub is_nullable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DataSchema {
    pub columns: Vec<DataColumn>,
}

impl DataSchema {
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    }
    pub fn names(&self) -> Vec<String> {
        self.columns.iter().map(|c| c.name.clone()).collect()
    }
}

pub type DataRow = Vec<Value>;

/// Stable key of a format, for example `csv`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FormatId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatSettingKind {
    Text,
    Boolean,
    Choice,
}

/// One editable setting of a format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatSetting {
    pub name: &'static str,
    pub display_name_key: &'static str,
    pub value: String,
    pub kind: FormatSettingKind,
    pub allowed_values: Vec<&'static str>,
    pub description_key: Option<&'static str>,
}

impl FormatSetting {
    pub fn text(name: &'static str, key: &'static str, value: &str) -> Self {
        Self {
            name,
            display_name_key: key,
            value: value.into(),
            kind: FormatSettingKind::Text,
            allowed_values: vec![],
            description_key: None,
        }
    }
    pub fn flag(name: &'static str, key: &'static str, value: bool) -> Self {
        Self {
            kind: FormatSettingKind::Boolean,
            ..Self::text(name, key, if value { "True" } else { "False" })
        }
    }
    pub fn choice(
        name: &'static str,
        key: &'static str,
        value: &str,
        allowed: &[&'static str],
    ) -> Self {
        Self {
            kind: FormatSettingKind::Choice,
            allowed_values: allowed.to_vec(),
            ..Self::text(name, key, value)
        }
    }
    pub fn hint(mut self, key: &'static str) -> Self {
        self.description_key = Some(key);
        self
    }
}

/// A format's options: the settings in display order, read by name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FormatOptions {
    pub settings: Vec<FormatSetting>,
}

impl FormatOptions {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.settings
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.value.as_str())
    }
    /// Text value, or `fallback` when empty.
    pub fn text(&self, name: &str, fallback: &str) -> String {
        match self.get(name) {
            Some(v) if !v.is_empty() => v.to_string(),
            _ => fallback.to_string(),
        }
    }
    pub fn flag(&self, name: &str, fallback: bool) -> bool {
        self.get(name)
            .and_then(crate::connection_options::parse_bool)
            .unwrap_or(fallback)
    }
    pub fn set(&mut self, name: &str, value: &str) {
        if let Some(s) = self.settings.iter_mut().find(|s| s.name == name) {
            s.value = value.to_string();
        }
    }
    pub fn to_map(&self) -> BTreeMap<String, String> {
        self.settings
            .iter()
            .map(|s| (s.name.to_string(), s.value.clone()))
            .collect()
    }
    pub fn apply_map(&mut self, map: &BTreeMap<String, String>) {
        for (k, v) in map {
            self.set(k, v);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ExportContent {
    #[default]
    Data,
    Structure,
    StructureAndData,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportSource {
    /// Every row of a catalogue object.
    Table {
        qualified_name: String,
        display_name: String,
    },
    /// The rows a statement returns.
    Query { sql: String, display_name: String },
}

impl ExportSource {
    pub fn display_name(&self) -> &str {
        match self {
            Self::Table { display_name, .. } | Self::Query { display_name, .. } => display_name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ImportErrorPolicy {
    #[default]
    Abort,
    SkipRow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ImportConflictPolicy {
    #[default]
    Insert,
    ReplaceAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ExportLayout {
    #[default]
    FilePerObjectInFolder,
    FilePerObjectInZip,
    SingleFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ExportItemOutcome {
    #[default]
    Exported,
    Skipped,
    Failed,
    NotRun,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMapping {
    pub source_column: String,
    pub target_column: String,
    pub source_index: usize,
}

#[derive(Debug, Clone)]
pub struct ExportItemResult {
    pub source: ExportSource,
    pub outcome: ExportItemOutcome,
    pub row_count: u64,
    pub file_name: Option<String>,
    /// Why the object was not exported: coded and localized.
    pub error: Option<crate::GgsError>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RejectedRow {
    /// One-based data row in the file.
    pub row_number: u64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ImportResult {
    pub inserted_rows: u64,
    /// Every row skipped under "skip rows", counted; `rejected` keeps only the first ones.
    pub rejected_count: u64,
    /// The first [`ImportResult::REJECTED_KEPT`] skipped rows with their reasons. All of them,
    /// values included, go to the rejected-rows file when one is asked for.
    pub rejected: Vec<RejectedRow>,
    pub elapsed: std::time::Duration,
}

impl ImportResult {
    /// The most skipped rows an import keeps in memory with their reasons.
    pub const REJECTED_KEPT: usize = 1000;
}

/// An object an export read, remembered by name so it is found again in a later session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedObject {
    pub name: String,
    pub schema_name: Option<String>,
    pub kind: String,
    pub qualified_name: String,
}

impl ExportedObject {
    pub fn kind_of(kind: MetadataNodeKind) -> String {
        format!("{kind:?}")
    }
}

/// An export with every choice it was made with, so it can be made again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExportHistoryEntry {
    pub id: uuid::Uuid,
    pub exported_at: Option<chrono::DateTime<chrono::Utc>>,
    pub connection_id: uuid::Uuid,
    pub connection_name: String,
    pub content: ExportContent,
    pub objects: Vec<ExportedObject>,
    pub query: Option<String>,
    pub format_id: Option<String>,
    pub format_settings: BTreeMap<String, String>,
    pub include_drop: bool,
    pub include_indexes: bool,
    pub include_foreign_keys: bool,
    pub layout: ExportLayout,
    pub destination_path: String,
    pub skip_existing_files: bool,
    pub continue_on_error: bool,
    pub max_rows: u64,
    pub row_count: u64,
    /// The database of the server it was exported from, when that was one the object
    /// explorer added beside the connection's own: repeating it reads that database again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
}

impl Default for ExportHistoryEntry {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            exported_at: None,
            connection_id: uuid::Uuid::nil(),
            connection_name: String::new(),
            content: ExportContent::Data,
            objects: Vec::new(),
            query: None,
            format_id: None,
            format_settings: BTreeMap::new(),
            include_drop: false,
            include_indexes: true,
            include_foreign_keys: true,
            layout: ExportLayout::FilePerObjectInFolder,
            destination_path: String::new(),
            skip_existing_files: false,
            continue_on_error: true,
            max_rows: 0,
            row_count: 0,
            database: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedColumn {
    pub source_column: String,
    pub target_column: String,
    pub is_included: bool,
    pub type_name: Option<String>,
    /// The source column's position: a restored choice goes back to that column even when
    /// another one differs from it only by case. `None` in entries saved before it existed,
    /// which are matched by name.
    #[serde(default)]
    pub source_index: Option<usize>,
}

/// An import with every choice it was made with; also the body of a `.ggsimport` file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ImportHistoryEntry {
    pub id: uuid::Uuid,
    pub imported_at: Option<chrono::DateTime<chrono::Utc>>,
    pub connection_id: uuid::Uuid,
    pub connection_name: String,
    pub source_path: String,
    pub format_id: String,
    pub format_settings: BTreeMap<String, String>,
    pub is_new_table: bool,
    pub target_table: String,
    pub conflict_policy: ImportConflictPolicy,
    pub error_policy: ImportErrorPolicy,
    pub columns: Vec<ImportedColumn>,
    pub row_count: u64,
    /// Key columns for "update if exists", comma-separated; empty for plain inserts.
    pub upsert_keys: String,
    /// Where skipped rows were written; empty when they were not.
    pub rejected_file: String,
    /// What was switched off on the target while the rows went in, by name (`Constraints`,
    /// `Triggers`, `Indexes`).
    pub relax: Vec<String>,
    /// The CREATE TABLE of a new target, as the user edited it.
    pub create_statement: Option<String>,
    /// The database of the server it was imported into, when that was one the object
    /// explorer added beside the connection's own: repeating it targets that database again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
}

impl Default for ImportHistoryEntry {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            imported_at: None,
            connection_id: uuid::Uuid::nil(),
            connection_name: String::new(),
            source_path: String::new(),
            format_id: String::new(),
            format_settings: BTreeMap::new(),
            is_new_table: false,
            target_table: String::new(),
            conflict_policy: ImportConflictPolicy::Insert,
            error_policy: ImportErrorPolicy::Abort,
            columns: Vec::new(),
            row_count: 0,
            upsert_keys: String::new(),
            rejected_file: String::new(),
            relax: Vec::new(),
            create_statement: None,
            database: None,
        }
    }
}

/// `.ggsimport` definition files: a readable JSON document handed to a colleague.
pub mod import_definition {
    use super::ImportHistoryEntry;
    use serde::{Deserialize, Serialize};

    pub const EXTENSION: &str = "ggsimport";
    pub const FORMAT_NAME: &str = "gogosql-import";
    pub const CURRENT_VERSION: u32 = 1;

    #[derive(Serialize, Deserialize)]
    struct Document {
        format: String,
        version: u32,
        import: ImportHistoryEntry,
    }

    /// Writes through [`crate::atomic_file::write_atomic`], so an interrupted write leaves no
    /// half a definition.
    pub fn write(path: &std::path::Path, entry: &ImportHistoryEntry) -> std::io::Result<()> {
        let doc = Document {
            format: FORMAT_NAME.into(),
            version: CURRENT_VERSION,
            import: ImportHistoryEntry {
                row_count: 0,
                imported_at: None,
                ..entry.clone()
            },
        };
        let json = serde_json::to_vec_pretty(&doc).map_err(std::io::Error::other)?;
        crate::atomic_file::write_atomic(path, &json)
    }

    /// Reads a definition; refuses another format or a later version.
    pub fn read(path: &std::path::Path) -> std::io::Result<ImportHistoryEntry> {
        let bytes = std::fs::read(path)?;
        let invalid = || {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "The file is not an import definition.",
            )
        };
        let doc: Document = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if doc.format != FORMAT_NAME {
            return Err(invalid());
        }
        if doc.version > CURRENT_VERSION {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "The import definition was written by a later version.",
            ));
        }
        Ok(ImportHistoryEntry {
            id: uuid::Uuid::new_v4(),
            row_count: 0,
            ..doc.import
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_read_common_spellings() {
        let mut options = FormatOptions {
            settings: vec![FormatSetting::flag("h", "K", false)],
        };
        for (text, expected) in [
            ("1", true),
            ("True", true),
            ("yes", true),
            ("0", false),
            ("off", false),
            ("??", true),
        ] {
            options.set("h", text);
            assert_eq!(options.flag("h", true), expected, "{text}");
        }
    }
}
