//! Export and import histories.
//!
//! **Template Method** (GoF): [`JsonHistoryStore`] owns the algorithm — newest first, capped,
//! the same choices made again replace their earlier entry — and each entry type supplies its
//! identity and its signature through [`HistoryRecord`].

use std::marker::PhantomData;
use std::path::PathBuf;

use gogosql_abstractions::{ExportHistoryEntry, GgsError, GgsResult, ImportHistoryEntry};
use parking_lot::Mutex;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::connections::strip_bom;
use crate::json::{set_aside, to_camel_case, to_pascal_case, to_pretty_bytes, write_atomic};

/// Properties whose keys are user data and keep their casing in the file.
const OPAQUE: &[&str] = &["formatSettings"];

/// What a history needs to know about its entries.
pub trait HistoryRecord: Serialize + DeserializeOwned + Clone + Send {
    fn id(&self) -> uuid::Uuid;
    /// Describes an entry by its choices alone — not when it ran, nor what it produced — so two
    /// entries made with the same choices have equal signatures.
    fn signature(&self) -> String;
}

impl HistoryRecord for ExportHistoryEntry {
    fn id(&self) -> uuid::Uuid {
        self.id
    }
    fn signature(&self) -> String {
        let choices = ExportHistoryEntry {
            id: uuid::Uuid::nil(),
            exported_at: None,
            connection_name: String::new(),
            row_count: 0,
            ..self.clone()
        };
        // The settings are a BTreeMap, so equal settings serialise equally whatever their order.
        serde_json::to_string(&choices).unwrap_or_default()
    }
}

impl HistoryRecord for ImportHistoryEntry {
    fn id(&self) -> uuid::Uuid {
        self.id
    }
    fn signature(&self) -> String {
        let choices = ImportHistoryEntry {
            id: uuid::Uuid::nil(),
            imported_at: None,
            connection_name: String::new(),
            row_count: 0,
            ..self.clone()
        };
        serde_json::to_string(&choices).unwrap_or_default()
    }
}

/// A history kept as a readable JSON file, newest first and capped.
pub struct JsonHistoryStore<E: HistoryRecord> {
    path: PathBuf,
    capacity: usize,
    gate: Mutex<()>,
    _entry: PhantomData<fn() -> E>,
}

impl<E: HistoryRecord> JsonHistoryStore<E> {
    pub fn new(paths: &gogosql_core::AppPaths, file_name: &str, capacity: usize) -> Self {
        Self {
            path: paths.user_data_dir().join(file_name),
            capacity: capacity.max(1),
            gate: Mutex::new(()),
            _entry: PhantomData,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// The entries, newest first.
    pub fn load(&self) -> GgsResult<Vec<E>> {
        let _gate = self.gate.lock();
        self.read_file()
    }

    /// Puts an entry at the top, in place of an earlier one with the same choices.
    pub fn add(&self, entry: E) -> GgsResult<()> {
        let _gate = self.gate.lock();
        let signature = entry.signature();
        let earlier = self.read_file()?;
        let mut kept = Vec::with_capacity(self.capacity);
        kept.push(entry);
        kept.extend(
            earlier
                .into_iter()
                .filter(|candidate| candidate.signature() != signature)
                .take(self.capacity - 1),
        );
        self.write_file(&kept)
    }

    pub fn delete(&self, id: uuid::Uuid) -> GgsResult<()> {
        let _gate = self.gate.lock();
        let mut entries = self.read_file()?;
        entries.retain(|entry| entry.id() != id);
        self.write_file(&entries)
    }

    pub fn clear(&self) -> GgsResult<()> {
        let _gate = self.gate.lock();
        self.write_file(&[])
    }

    fn read_file(&self) -> GgsResult<Vec<E>> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let parsed =
            serde_json::from_slice::<serde_json::Value>(strip_bom(&bytes)).and_then(|value| {
                serde_json::from_value::<Option<Vec<E>>>(to_camel_case(value, OPAQUE))
            });
        match parsed {
            Ok(entries) => Ok(entries.unwrap_or_default()),
            Err(error) => {
                // A damaged history must not stop a transfer, nor be written over by the next
                // one: it is moved aside, and the history starts again empty.
                tracing::error!(target: "gogosql_persistence", "The history in {} could not be read: {error}", self.path.display());
                set_aside(&self.path);
                Ok(Vec::new())
            }
        }
    }

    fn write_file(&self, entries: &[E]) -> GgsResult<()> {
        let value = serde_json::to_value(entries).map_err(|e| GgsError::other(e.to_string()))?;
        write_atomic(&self.path, &to_pretty_bytes(&to_pascal_case(value, OPAQUE)))?;
        Ok(())
    }
}

/// The export history, `exports.json`, 50 entries.
pub struct ExportHistoryStore(JsonHistoryStore<ExportHistoryEntry>);

impl ExportHistoryStore {
    pub const CAPACITY: usize = 50;
    pub const FILE_NAME: &'static str = "exports.json";

    pub fn new(paths: &gogosql_core::AppPaths) -> Self {
        Self(JsonHistoryStore::new(
            paths,
            Self::FILE_NAME,
            Self::CAPACITY,
        ))
    }
    pub fn load(&self) -> GgsResult<Vec<ExportHistoryEntry>> {
        self.0.load()
    }
    pub fn add(&self, entry: ExportHistoryEntry) -> GgsResult<()> {
        self.0.add(entry)
    }
    pub fn delete(&self, id: uuid::Uuid) -> GgsResult<()> {
        self.0.delete(id)
    }
    pub fn clear(&self) -> GgsResult<()> {
        self.0.clear()
    }
}

/// The import history, `imports.json`, 50 entries.
pub struct ImportHistoryStore(JsonHistoryStore<ImportHistoryEntry>);

impl ImportHistoryStore {
    pub const CAPACITY: usize = 50;
    pub const FILE_NAME: &'static str = "imports.json";

    pub fn new(paths: &gogosql_core::AppPaths) -> Self {
        Self(JsonHistoryStore::new(
            paths,
            Self::FILE_NAME,
            Self::CAPACITY,
        ))
    }
    pub fn load(&self) -> GgsResult<Vec<ImportHistoryEntry>> {
        self.0.load()
    }
    pub fn add(&self, entry: ImportHistoryEntry) -> GgsResult<()> {
        self.0.add(entry)
    }
    pub fn delete(&self, id: uuid::Uuid) -> GgsResult<()> {
        self.0.delete(id)
    }
    pub fn clear(&self) -> GgsResult<()> {
        self.0.clear()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{ExportContent, ExportLayout, ExportedObject, ImportedColumn};
    use gogosql_core::AppPaths;

    fn paths() -> (tempfile::TempDir, AppPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path().join("GoGoSql"));
        (dir, paths)
    }

    fn export(destination: &str) -> ExportHistoryEntry {
        ExportHistoryEntry {
            exported_at: Some(chrono::Utc::now()),
            connection_id: uuid::Uuid::parse_str("7f1f8f7e-2a4b-4d2a-9d41-4c8a0f7f9c11").unwrap(),
            connection_name: "shop".into(),
            content: ExportContent::Data,
            objects: vec![ExportedObject {
                name: "orders".into(),
                schema_name: Some("sales".into()),
                kind: "Table".into(),
                qualified_name: "\"sales\".\"orders\"".into(),
            }],
            format_id: Some("csv".into()),
            destination_path: destination.into(),
            ..ExportHistoryEntry::default()
        }
    }

    #[test]
    fn an_export_comes_back_with_every_choice() {
        let (_dir, paths) = paths();
        let store = ExportHistoryStore::new(&paths);
        let mut entry = export("orders.csv");
        entry.format_settings.insert("Delimiter".into(), ";".into());
        entry.max_rows = 100;
        entry.layout = ExportLayout::FilePerObjectInZip;
        store.add(entry.clone()).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, entry.id);
        assert_eq!(loaded[0].objects[0].name, "orders");
        assert_eq!(loaded[0].objects[0].kind, "Table");
        assert_eq!(loaded[0].format_settings["Delimiter"], ";");
        assert_eq!(loaded[0].max_rows, 100);
        assert_eq!(loaded[0].layout, ExportLayout::FilePerObjectInZip);
        let text = std::fs::read_to_string(paths.user_data_dir().join("exports.json")).unwrap();
        assert!(text.contains("\"FormatSettings\""));
        assert!(text.contains("\"Delimiter\": \";\""));
        assert!(text.contains("\"Layout\": \"FilePerObjectInZip\""));
    }

    #[test]
    fn the_newest_export_comes_first() {
        let (_dir, paths) = paths();
        let store = ExportHistoryStore::new(&paths);
        store.add(export("first.csv")).unwrap();
        store.add(export("second.csv")).unwrap();
        let names: Vec<_> = store
            .load()
            .unwrap()
            .into_iter()
            .map(|e| e.destination_path)
            .collect();
        assert_eq!(names, ["second.csv", "first.csv"]);
    }

    #[test]
    fn the_same_export_made_again_takes_the_earlier_ones_place() {
        let (_dir, paths) = paths();
        let store = ExportHistoryStore::new(&paths);
        store
            .add(ExportHistoryEntry {
                row_count: 10,
                ..export("same.csv")
            })
            .unwrap();
        store.add(export("other.csv")).unwrap();
        store
            .add(ExportHistoryEntry {
                row_count: 12,
                ..export("same.csv")
            })
            .unwrap();
        let entries = store.load().unwrap();
        let names: Vec<_> = entries
            .iter()
            .map(|e| e.destination_path.as_str())
            .collect();
        assert_eq!(names, ["same.csv", "other.csv"]);
        assert_eq!(entries[0].row_count, 12);
    }

    #[test]
    fn the_history_keeps_only_the_latest_exports() {
        let (_dir, paths) = paths();
        let store = ExportHistoryStore::new(&paths);
        for index in 0..ExportHistoryStore::CAPACITY + 5 {
            store.add(export(&format!("export-{index}.csv"))).unwrap();
        }
        let entries = store.load().unwrap();
        assert_eq!(entries.len(), ExportHistoryStore::CAPACITY);
        assert_eq!(
            entries[0].destination_path,
            format!("export-{}.csv", ExportHistoryStore::CAPACITY + 4)
        );
    }

    #[test]
    fn an_export_can_be_forgotten_and_the_history_cleared() {
        let (_dir, paths) = paths();
        let store = ExportHistoryStore::new(&paths);
        let kept = export("kept.csv");
        let forgotten = export("forgotten.csv");
        store.add(kept.clone()).unwrap();
        store.add(forgotten.clone()).unwrap();
        store.delete(forgotten.id).unwrap();
        let entries = store.load().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, kept.id);
        store.clear().unwrap();
        assert!(store.load().unwrap().is_empty());
    }

    #[test]
    fn an_unreadable_history_is_set_aside_rather_than_lost() {
        let (_dir, paths) = paths();
        paths.ensure_created().unwrap();
        std::fs::write(paths.user_data_dir().join("exports.json"), "{ not json").unwrap();
        let store = ExportHistoryStore::new(&paths);
        assert!(store.load().unwrap().is_empty());
        let aside = std::fs::read_dir(paths.user_data_dir())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("exports.json.unreadable-")
            })
            .count();
        assert_eq!(aside, 1);
    }

    fn import(table: &str) -> ImportHistoryEntry {
        ImportHistoryEntry {
            imported_at: Some(chrono::Utc::now()),
            connection_id: uuid::Uuid::parse_str("0b6f0d7c-4b8e-4f7e-9d9b-2c3a1f0e5a77").unwrap(),
            connection_name: "shop".into(),
            source_path: "/data/people.csv".into(),
            format_id: "csv".into(),
            format_settings: [("Delimiter".to_owned(), ";".to_owned())]
                .into_iter()
                .collect(),
            is_new_table: true,
            target_table: table.into(),
            columns: vec![
                ImportedColumn {
                    source_column: "id".into(),
                    target_column: "id".into(),
                    is_included: true,
                    type_name: Some("INTEGER".into()),
                },
                ImportedColumn {
                    source_column: "name".into(),
                    target_column: "name".into(),
                    is_included: true,
                    type_name: Some("VARCHAR(20)".into()),
                },
            ],
            ..ImportHistoryEntry::default()
        }
    }

    #[test]
    fn the_same_import_made_again_takes_the_earlier_ones_place() {
        let (_dir, paths) = paths();
        let store = ImportHistoryStore::new(&paths);
        store
            .add(ImportHistoryEntry {
                row_count: 3,
                ..import("people")
            })
            .unwrap();
        store.add(import("pets")).unwrap();
        store
            .add(ImportHistoryEntry {
                row_count: 5,
                ..import("people")
            })
            .unwrap();
        let entries = store.load().unwrap();
        let tables: Vec<_> = entries.iter().map(|e| e.target_table.as_str()).collect();
        assert_eq!(tables, ["people", "pets"]);
        assert_eq!(entries[0].row_count, 5);
        assert_eq!(
            entries[0].columns[1].type_name.as_deref(),
            Some("VARCHAR(20)")
        );
    }

    #[test]
    fn a_history_written_by_0_1_loads() {
        let (_dir, paths) = paths();
        paths.ensure_created().unwrap();
        let earlier_file = r#"[
  {
    "Id": "5d0c3f8e-1111-4c1e-9a55-7a7c2b9e0001",
    "ImportedAt": "2026-11-30T10:15:42.1234567+01:00",
    "ConnectionId": "0b6f0d7c-4b8e-4f7e-9d9b-2c3a1f0e5a77",
    "ConnectionName": "shop",
    "SourcePath": "C:\\data\\people.csv",
    "FormatId": "csv",
    "FormatSettings": { "Delimiter": ";", "hasHeader": "true" },
    "IsNewTable": false,
    "TargetTable": "people",
    "ConflictPolicy": "ReplaceAll",
    "ErrorPolicy": "SkipRow",
    "Columns": [ { "SourceColumn": "id", "TargetColumn": "id", "IsIncluded": true, "TypeName": null } ],
    "RowCount": 7
  }
]"#;
        std::fs::write(paths.user_data_dir().join("imports.json"), earlier_file).unwrap();
        let entries = ImportHistoryStore::new(&paths).load().unwrap();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.row_count, 7);
        assert_eq!(
            entry.conflict_policy,
            gogosql_abstractions::ImportConflictPolicy::ReplaceAll
        );
        assert_eq!(
            entry.error_policy,
            gogosql_abstractions::ImportErrorPolicy::SkipRow
        );
        assert_eq!(entry.format_settings["hasHeader"], "true");
        assert_eq!(entry.columns[0].source_column, "id");
        assert!(entry.imported_at.is_some());
    }
}
