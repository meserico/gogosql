//! The catalogue tree and what the properties panel shows.

use std::collections::BTreeMap;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum MetadataNodeKind {
    Folder,
    Database,
    Schema,
    Table,
    View,
    MaterializedView,
    Column,
    Index,
    Constraint,
    Trigger,
    Procedure,
    Function,
    Sequence,
    User,
    Role,
    /// A job of the server's scheduler (SQL Server Agent, pgAgent, pg_cron, MySQL events,
    /// Oracle `DBMS_SCHEDULER`), under the explorer's Jobs folder.
    Job,
}

/// One node of the catalogue tree. Immutable: a refresh rebuilds nodes rather than mutating them.
///
/// Node ids are hierarchical and `/`-separated; invalidating a node drops every id that starts
/// with `id + "/"`, so providers must keep to that convention.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MetadataNode {
    pub id: String,
    pub name: String,
    pub kind: MetadataNodeKind,
    /// Localization key, used when the node is a folder.
    pub display_name_key: Option<String>,
    pub parent_id: Option<String>,
    /// Quoted, qualified name used when scripting or querying the object.
    pub qualified_name: Option<String>,
    pub schema_name: Option<String>,
    pub has_children: bool,
    /// Secondary text such as a column type.
    pub annotation: Option<String>,
    pub attributes: BTreeMap<String, String>,
}

impl MetadataNode {
    /// The id of a child of `parent_id` named `segment`. Ids are paths: a `/` (or `%`) in the
    /// name is escaped, so `a/b` as one name never shares an id, or a subtree prefix, with
    /// child `b` of `a`. Every catalogue builds child ids through here.
    pub fn child_id(parent_id: &str, segment: &str) -> String {
        let mut id = String::with_capacity(parent_id.len() + segment.len() + 1);
        id.push_str(parent_id);
        id.push('/');
        for c in segment.chars() {
            match c {
                '%' => id.push_str("%25"),
                '/' => id.push_str("%2F"),
                c => id.push(c),
            }
        }
        id
    }

    pub fn new(id: impl Into<String>, name: impl Into<String>, kind: MetadataNodeKind) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            kind,
            display_name_key: None,
            parent_id: None,
            qualified_name: None,
            schema_name: None,
            has_children: false,
            annotation: None,
            attributes: BTreeMap::new(),
        }
    }

    /// A folder node such as "Tables".
    pub fn folder(id: impl Into<String>, key: &str, parent: Option<String>) -> Self {
        let mut n = Self::new(id, key, MetadataNodeKind::Folder);
        n.display_name_key = Some(key.to_string());
        n.parent_id = parent;
        n.has_children = true;
        n
    }

    pub fn is_relation(&self) -> bool {
        matches!(
            self.kind,
            MetadataNodeKind::Table | MetadataNodeKind::View | MetadataNodeKind::MaterializedView
        )
    }
}

/// One labelled fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailProperty {
    pub name_key: String,
    pub value: String,
}

/// A generic tabular section, so engines with very different attributes need not fake any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailTable {
    pub title_key: String,
    pub column_name_keys: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectDetail {
    pub node: MetadataNode,
    pub properties: Vec<DetailProperty>,
    pub tables: Vec<DetailTable>,
    pub source: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptKind {
    Create,
    SelectRows,
    Drop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineParameterDirection {
    In,
    Out,
    InOut,
    Return,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineParameter {
    /// Empty where the engine names none.
    pub name: String,
    pub type_name: String,
    pub direction: RoutineParameterDirection,
    /// One-based place in the signature.
    pub position: usize,
}

/// A stored procedure or function as the routine editor shows it. The body is read through the
/// scripter, not carried here.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoutineDefinition {
    pub name: String,
    pub schema_name: Option<String>,
    pub is_function: bool,
    pub return_type_name: Option<String>,
    pub parameters: Vec<RoutineParameter>,
}

impl RoutineDefinition {
    /// The parameters the caller supplies, in signature order.
    pub fn inputs(&self) -> Vec<&RoutineParameter> {
        let mut v: Vec<_> = self
            .parameters
            .iter()
            .filter(|p| {
                matches!(
                    p.direction,
                    RoutineParameterDirection::In | RoutineParameterDirection::InOut
                )
            })
            .collect();
        v.sort_by_key(|p| p.position);
        v
    }
}

/// One value passed to a routine, written into the call exactly as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineArgument {
    pub name: String,
    pub value: String,
}

#[cfg(test)]
mod tests {
    use super::MetadataNode;

    #[test]
    fn a_slash_in_a_name_never_reads_as_a_path() {
        let a = MetadataNode::child_id("db/s", "a/b");
        assert_eq!(a, "db/s/a%2Fb");
        assert!(!a.starts_with(&format!("{}/", MetadataNode::child_id("db/s", "a"))));
        // A name that looks escaped stays distinct from the escaped one.
        assert_ne!(MetadataNode::child_id("db/s", "a%2Fb"), a);
    }
}
