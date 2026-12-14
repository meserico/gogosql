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
        /// The database of the server the document works on, when it was opened on one the
        /// explorer added beside the connection's own (see `Session::database_session`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
        /// The editor's own "Maximum rows per result" (`None`: the preference).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        row_limit: Option<usize>,
        /// The name of a generated script: its caption is made again in the language of the
        /// day it is restored, never stored already translated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        script: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    DataEditor {
        connection_id: uuid::Uuid,
        /// The database of the server the document works on, when it was opened on one the
        /// explorer added beside the connection's own (see `Session::database_session`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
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
        /// The database of the server the document works on, when it was opened on one the
        /// explorer added beside the connection's own (see `Session::database_session`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
        node: Option<MetadataNode>,
        schema: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    ViewEditor {
        connection_id: uuid::Uuid,
        /// The database of the server the document works on, when it was opened on one the
        /// explorer added beside the connection's own (see `Session::database_session`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
        node: MetadataNode,
    },
    #[serde(rename_all = "camelCase")]
    RoutineEditor {
        connection_id: uuid::Uuid,
        /// The database of the server the document works on, when it was opened on one the
        /// explorer added beside the connection's own (see `Session::database_session`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
        node: MetadataNode,
    },
    #[serde(rename_all = "camelCase")]
    TriggerEditor {
        connection_id: uuid::Uuid,
        /// The database of the server the document works on, when it was opened on one the
        /// explorer added beside the connection's own (see `Session::database_session`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
        node: MetadataNode,
    },
    #[serde(rename_all = "camelCase")]
    QueryBuilder {
        connection_id: uuid::Uuid,
        /// The database of the server the document works on, when it was opened on one the
        /// explorer added beside the connection's own (see `Session::database_session`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    ErDiagram {
        connection_id: uuid::Uuid,
        /// The database of the server the document works on, when it was opened on one the
        /// explorer added beside the connection's own (see `Session::database_session`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
        schema: Option<String>,
        tables: Option<Vec<MetadataNode>>,
        /// Foreign-key hops of neighbours drawn around the picked tables.
        #[serde(default)]
        depth: usize,
    },
    #[serde(rename_all = "camelCase")]
    ActivityMonitor {
        connection_id: uuid::Uuid,
        /// The database of the server the document works on, when it was opened on one the
        /// explorer added beside the connection's own (see `Session::database_session`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
    },
    /// A routine debugger: it reopens in its parameter form with the values typed.
    #[serde(rename_all = "camelCase")]
    RoutineDebugger {
        connection_id: uuid::Uuid,
        /// The database of the server the document works on, when it was opened on one the
        /// explorer added beside the connection's own (see `Session::database_session`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
        node: MetadataNode,
        #[serde(default)]
        values: Vec<String>,
    },
    /// A dashboard: its file (when saved to one) and its spec as it stands, with the spec as
    /// last saved when they differ, so unsaved tiles survive and the tab restores as modified.
    /// It finds its own connection (the spec names it), so it opens without one.
    #[serde(rename_all = "camelCase")]
    Dashboard {
        path: Option<PathBuf>,
        spec: crate::documents::dashboard::DashboardSpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saved: Option<crate::documents::dashboard::DashboardSpec>,
    },
    /// A monitor: its query and the connections it compares, in order (the first is the
    /// baseline). Lanes join as their connections open.
    #[serde(rename_all = "camelCase")]
    Monitor {
        sql: String,
        connection_ids: Vec<uuid::Uuid>,
        #[serde(default)]
        refresh_seconds: u64,
        #[serde(default)]
        by_key: bool,
    },
    #[serde(rename_all = "camelCase")]
    QueryStore {
        connection_id: uuid::Uuid,
        /// The database of the server the document works on, when it was opened on one the
        /// explorer added beside the connection's own (see `Session::database_session`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
        view: crate::documents::query_store::View,
        metric: crate::documents::query_store::Metric,
        hours: u32,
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
            | Self::QueryBuilder { connection_id, .. }
            | Self::ErDiagram { connection_id, .. }
            | Self::ActivityMonitor { connection_id, .. }
            | Self::QueryStore { connection_id, .. }
            | Self::RoutineDebugger { connection_id, .. } => Some(*connection_id),
            Self::Dashboard { .. } | Self::Monitor { .. } | Self::Welcome => None,
        }
    }

    /// The database the document works on, when the explorer added it beside the connection's
    /// own: a restore positions the document there again, never on the connection's database.
    pub fn database(&self) -> Option<&str> {
        match self {
            Self::SqlEditor { database, .. }
            | Self::DataEditor { database, .. }
            | Self::TableDesigner { database, .. }
            | Self::ViewEditor { database, .. }
            | Self::RoutineEditor { database, .. }
            | Self::TriggerEditor { database, .. }
            | Self::QueryBuilder { database, .. }
            | Self::ErDiagram { database, .. }
            | Self::ActivityMonitor { database, .. }
            | Self::QueryStore { database, .. }
            | Self::RoutineDebugger { database, .. } => database.as_deref(),
            Self::Dashboard { .. } | Self::Monitor { .. } | Self::Welcome => None,
        }
    }

    /// Whether the document can open without its connection (a SQL editor can, unconnected).
    pub fn works_offline(&self) -> bool {
        matches!(
            self,
            Self::SqlEditor { .. } | Self::Dashboard { .. } | Self::Monitor { .. } | Self::Welcome
        )
    }

    /// A caption for lists (reopen closed tab, the palette).
    pub fn caption(&self) -> String {
        match self {
            Self::SqlEditor {
                title,
                path,
                script,
                ..
            } => path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .or_else(|| title.clone())
                .or_else(|| {
                    script
                        .as_ref()
                        .map(|n| crate::i18n::tf("Editor_ScriptTitle", &[n]))
                })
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
            Self::ErDiagram { schema, .. } => crate::i18n::tf(
                "Snapshot_ErDiagram",
                &[&schema.as_deref().unwrap_or_default()],
            ),
            Self::ActivityMonitor { .. } => {
                crate::i18n::t("Menu_Database_ActivityMonitor").to_string()
            }
            Self::Dashboard { path, spec, .. } => path
                .as_ref()
                .and_then(|p| p.file_stem())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| spec.name.clone()),
            Self::Monitor { .. } => crate::i18n::t("Monitor_Title").to_string(),
            Self::QueryStore { .. } => crate::i18n::t("QueryStore_Title").to_string(),
            Self::Welcome => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A generated script's tab keeps its name, not a caption already translated, so it comes
    /// back in the language of the day.
    #[test]
    fn a_script_tab_keeps_its_name_not_its_caption() {
        let snapshot = DocumentSnapshot::SqlEditor {
            title: None,
            path: None,
            text: "select 1".into(),
            saved_text: String::new(),
            caret: 0,
            connection_id: None,
            database: None,
            row_limit: None,
            script: Some("orders".into()),
        };
        let json = serde_json::to_value(&snapshot).expect("written");
        assert_eq!(json["script"], "orders");
        assert!(json["title"].is_null());
        let back: DocumentSnapshot = serde_json::from_value(json).expect("read");
        assert_eq!(back, snapshot);
        assert_eq!(
            back.caption(),
            crate::i18n::tf("Editor_ScriptTitle", &[&"orders"])
        );
    }

    #[test]
    fn dashboards_monitors_and_query_store_tabs_round_trip() {
        let spec = crate::documents::dashboard::DashboardSpec {
            name: "ops".into(),
            connection: Some(uuid::Uuid::new_v4()),
            ..Default::default()
        };
        let snapshots = [
            DocumentSnapshot::Dashboard {
                path: None,
                spec: spec.clone(),
                saved: Some(Default::default()),
            },
            DocumentSnapshot::Monitor {
                sql: "select 1".into(),
                connection_ids: vec![uuid::Uuid::new_v4(), uuid::Uuid::new_v4()],
                refresh_seconds: 5,
                by_key: true,
            },
            DocumentSnapshot::QueryStore {
                connection_id: uuid::Uuid::new_v4(),
                database: None,
                view: crate::documents::query_store::View::TopConsumers,
                metric: crate::documents::query_store::Metric::Cpu,
                hours: 48,
            },
        ];
        for snapshot in snapshots {
            let json = serde_json::to_value(&snapshot).expect("written");
            let back: DocumentSnapshot = serde_json::from_value(json).expect("read");
            assert_eq!(back, snapshot);
        }
        let dashboard = DocumentSnapshot::Dashboard {
            path: None,
            spec,
            saved: None,
        };
        // A dashboard and a monitor find their own connections, so they open without one.
        assert!(dashboard.works_offline());
        assert_eq!(dashboard.connection_id(), None);
        assert_eq!(dashboard.caption(), "ops");
    }
}
