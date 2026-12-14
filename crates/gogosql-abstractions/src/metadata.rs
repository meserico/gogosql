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

/// On a node of an engine whose explorer lists several databases of one server: the database
/// the node belongs to (set on the database nodes themselves too).
pub const DATABASE_ATTRIBUTE: &str = "database";
/// On a database node: present on the database the connection itself opens, which is always
/// listed first and cannot be removed from the tree.
pub const DEFAULT_DATABASE_ATTRIBUTE: &str = "defaultDatabase";
/// On a node of a database other than the connection's own: its name qualified with the
/// database, which reaches it from a session positioned anywhere on the server (dropped into an
/// editor, copied).
pub const FULL_NAME_ATTRIBUTE: &str = "fullName";
/// The parent segment of database node ids.
const DATABASES_SEGMENT: &str = "databases";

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
        Self::push_escaped(&mut id, segment);
        id
    }

    /// `segment` as it is written inside an id (see [`MetadataNode::child_id`]).
    pub fn escape_segment(segment: &str) -> String {
        let mut out = String::with_capacity(segment.len());
        Self::push_escaped(&mut out, segment);
        out
    }

    fn push_escaped(id: &mut String, segment: &str) {
        for c in segment.chars() {
            match c {
                '%' => id.push_str("%25"),
                '/' => id.push_str("%2F"),
                c => id.push(c),
            }
        }
    }

    /// The id of the node of database `name` in an explorer that lists several databases;
    /// every node of that database has an id below it.
    pub fn database_id(name: &str) -> String {
        Self::child_id(DATABASES_SEGMENT, name)
    }

    /// The node of database `name` (`quoted`: its name as the engine quotes it), with the
    /// database attributes set; `is_default` for the database the connection opens.
    pub fn database(name: &str, quoted: String, is_default: bool) -> Self {
        let mut node = Self::new(Self::database_id(name), name, MetadataNodeKind::Database);
        node.qualified_name = Some(quoted);
        node.has_children = true;
        node.attributes
            .insert(DATABASE_ATTRIBUTE.to_string(), name.to_string());
        if is_default {
            node.mark_connection_database();
        }
        node
    }

    /// The database the node belongs to, where the explorer lists several.
    pub fn database_name(&self) -> Option<&str> {
        self.attributes.get(DATABASE_ATTRIBUTE).map(String::as_str)
    }

    /// Whether this is the node of the database the connection itself opens.
    pub fn is_default_database(&self) -> bool {
        self.kind == MetadataNodeKind::Database && self.is_connection_database()
    }

    /// Whether this node is the database the connection opens: its database node, or its
    /// schema node where databases are schemas (MySQL). The explorer draws it in bold and opens
    /// it from the start.
    pub fn is_connection_database(&self) -> bool {
        self.attributes.contains_key(DEFAULT_DATABASE_ATTRIBUTE)
    }

    /// Marks this node as the database the connection opens (see
    /// [`Self::is_connection_database`]).
    pub fn mark_connection_database(&mut self) {
        self.attributes
            .insert(DEFAULT_DATABASE_ATTRIBUTE.to_string(), "true".to_string());
    }

    /// The name to write the object by where any database of the server may be the current one
    /// (dropped into an editor, copied): qualified with its database when it belongs to one
    /// other than the connection's own, else [`MetadataNode::qualified_name`].
    pub fn reference_name(&self) -> Option<&str> {
        self.attributes
            .get(FULL_NAME_ATTRIBUTE)
            .map(String::as_str)
            .or(self.qualified_name.as_deref())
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

#[cfg(test)]
mod database_tests {
    use super::*;

    #[test]
    fn database_nodes_carry_their_database_and_reference_names_name_it() {
        let own = MetadataNode::database("a/b", "[a/b]".into(), true);
        assert_eq!(own.id, "databases/a%2Fb");
        assert_eq!(own.database_name(), Some("a/b"));
        assert!(own.is_default_database());
        assert!(!MetadataNode::database("x", "[x]".into(), false).is_default_database());
        let mut table = MetadataNode::new("t", "t", MetadataNodeKind::Table);
        table.qualified_name = Some("[dbo].[t]".into());
        assert_eq!(table.reference_name(), Some("[dbo].[t]"));
        table
            .attributes
            .insert(FULL_NAME_ATTRIBUTE.into(), "[sales].[dbo].[t]".into());
        assert_eq!(table.reference_name(), Some("[sales].[dbo].[t]"));
        assert_eq!(MetadataNode::escape_segment("a/b%"), "a%2Fb%25");
    }
}
