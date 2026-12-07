//! **Memento** (GoF): what a document needs to be opened again in a later run or after it was
//! closed — the text and caret of a SQL editor (unsaved text included), the filter of a data
//! editor, the object a designer or editor works on. Connections are named by the id of their
//! saved descriptor, so a restored document finds its connection once it is open again.

use gogosql_abstractions::MetadataNode;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A grid's pending edits by row key: what a data editor keeps across a restart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct PendingEdits {
    /// The columns whose values identify a row (the primary key or the chosen virtual key).
    pub key_columns: Vec<String>,
    pub updates: Vec<PendingUpdate>,
    /// The key values of rows marked deleted.
    pub deletes: Vec<Vec<gogosql_abstractions::Value>>,
    /// New rows: the cells filled in, by column name (a row added and not filled yet is an
    /// empty map, kept so it survives a page change).
    pub inserts: Vec<std::collections::BTreeMap<String, gogosql_abstractions::Value>>,
    /// The names of the columns of `originals`' rows.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<String>,
    /// The rows updated or deleted as they were read, by key: written as the change's original
    /// values, exactly as for an edit of the page shown.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub originals: Vec<PendingOriginal>,
}

/// An existing row as it was read, found by its key values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct PendingOriginal {
    pub key: Vec<gogosql_abstractions::Value>,
    pub row: Vec<gogosql_abstractions::Value>,
}

impl PendingEdits {
    pub fn is_empty(&self) -> bool {
        self.updates.is_empty() && self.deletes.is_empty() && self.inserts.is_empty()
    }

    /// The row a key was read as, by column name; `None` when it was not kept.
    pub fn original(
        &self,
        key: &[gogosql_abstractions::Value],
    ) -> Option<&[gogosql_abstractions::Value]> {
        self.originals
            .iter()
            .find(|o| o.key == key && o.row.len() == self.columns.len())
            .map(|o| o.row.as_slice())
    }

    /// Keeps only the originals of rows still updated or deleted here.
    pub fn prune_originals(&mut self) {
        let (updates, deletes) = (&self.updates, &self.deletes);
        self.originals
            .retain(|o| updates.iter().any(|u| u.key == o.key) || deletes.contains(&o.key));
        if self.originals.is_empty() {
            self.columns.clear();
        }
    }

    /// These edits together with `other` (edits of another page still waiting to be restored);
    /// when both change the same row, the cells here win.
    pub fn merged(mut self, other: &PendingEdits) -> PendingEdits {
        if self.key_columns.is_empty() {
            self.key_columns = other.key_columns.clone();
        }
        if self.key_columns != other.key_columns {
            return self;
        }
        for u in &other.updates {
            match self.updates.iter_mut().find(|m| m.key == u.key) {
                Some(mine) => {
                    for (c, v) in &u.cells {
                        mine.cells.entry(c.clone()).or_insert_with(|| v.clone());
                    }
                }
                None => self.updates.push(u.clone()),
            }
        }
        for d in &other.deletes {
            if !self.deletes.contains(d) {
                self.deletes.push(d.clone());
            }
        }
        self.inserts.extend(other.inserts.iter().cloned());
        if self.columns.is_empty() {
            self.columns = other.columns.clone();
        }
        if self.columns == other.columns {
            for o in &other.originals {
                if !self.originals.iter().any(|m| m.key == o.key) {
                    self.originals.push(o.clone());
                }
            }
        }
        self.prune_originals();
        self
    }
}

/// Changed cells of one existing row, by column name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct PendingUpdate {
    pub key: Vec<gogosql_abstractions::Value>,
    pub cells: std::collections::BTreeMap<String, gogosql_abstractions::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DocumentSnapshot {
    #[serde(rename_all = "camelCase")]
    SqlEditor {
        title: Option<String>,
        path: Option<PathBuf>,
        text: String,
        /// The text as last saved: when it differs from `text` the tab restores as modified.
        saved_text: String,
        /// Char index of the caret.
        caret: usize,
        connection_id: Option<uuid::Uuid>,
        /// The editor's own "Maximum rows per result" (`None`: the preference).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        row_limit: Option<usize>,
    },
    #[serde(rename_all = "camelCase")]
    DataEditor {
        connection_id: uuid::Uuid,
        node: MetadataNode,
        filter: String,
        order: String,
        /// Edits not yet written, keyed by the rows' key values (never by position), so they
        /// survive a restart and land only on the rows they were made to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending: Option<PendingEdits>,
    },
    #[serde(rename_all = "camelCase")]
    TableDesigner {
        connection_id: uuid::Uuid,
        node: Option<MetadataNode>,
        schema: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    ViewEditor {
        connection_id: uuid::Uuid,
        node: MetadataNode,
    },
    #[serde(rename_all = "camelCase")]
    RoutineEditor {
        connection_id: uuid::Uuid,
        node: MetadataNode,
    },
    #[serde(rename_all = "camelCase")]
    TriggerEditor {
        connection_id: uuid::Uuid,
        node: MetadataNode,
    },
    #[serde(rename_all = "camelCase")]
    QueryBuilder {
        connection_id: uuid::Uuid,
    },
    #[serde(rename_all = "camelCase")]
    ErDiagram {
        connection_id: uuid::Uuid,
        schema: Option<String>,
        tables: Option<Vec<MetadataNode>>,
    },
    #[serde(rename_all = "camelCase")]
    ActivityMonitor {
        connection_id: uuid::Uuid,
    },
    /// A routine debugger: it reopens in its parameter form with the values typed.
    #[serde(rename_all = "camelCase")]
    RoutineDebugger {
        connection_id: uuid::Uuid,
        node: MetadataNode,
        #[serde(default)]
        values: Vec<String>,
    },
    Welcome,
}

impl DocumentSnapshot {
    /// The saved connection the document needs, if any.
    pub fn connection_id(&self) -> Option<uuid::Uuid> {
        match self {
            Self::SqlEditor { connection_id, .. } => *connection_id,
            Self::DataEditor { connection_id, .. }
            | Self::TableDesigner { connection_id, .. }
            | Self::ViewEditor { connection_id, .. }
            | Self::RoutineEditor { connection_id, .. }
            | Self::TriggerEditor { connection_id, .. }
            | Self::QueryBuilder { connection_id }
            | Self::ErDiagram { connection_id, .. }
            | Self::ActivityMonitor { connection_id }
            | Self::RoutineDebugger { connection_id, .. } => Some(*connection_id),
            Self::Welcome => None,
        }
    }

    /// Whether the document can open without its connection (a SQL editor can, unconnected).
    pub fn works_offline(&self) -> bool {
        matches!(self, Self::SqlEditor { .. } | Self::Welcome)
    }

    /// A caption for lists (reopen closed tab, the palette).
    pub fn caption(&self) -> String {
        match self {
            Self::SqlEditor { title, path, .. } => path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .or_else(|| title.clone())
                .unwrap_or_else(|| "SQL".into()),
            Self::DataEditor { node, .. }
            | Self::ViewEditor { node, .. }
            | Self::RoutineEditor { node, .. }
            | Self::TriggerEditor { node, .. } => node.name.clone(),
            Self::RoutineDebugger { node, .. } => crate::i18n::tf("Debugger_Title", &[&node.name]),
            Self::TableDesigner { node, .. } => {
                node.as_ref().map(|n| n.name.clone()).unwrap_or_default()
            }
            Self::QueryBuilder { .. } => crate::i18n::t("Menu_File_NewVisualQuery").to_string(),
            Self::ErDiagram { schema, .. } => {
                format!("ER {}", schema.clone().unwrap_or_default())
            }
            Self::ActivityMonitor { .. } => {
                crate::i18n::t("Menu_Database_ActivityMonitor").to_string()
            }
            Self::Welcome => String::new(),
        }
    }
}
