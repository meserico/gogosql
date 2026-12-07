//! Finds every table and view a connection's catalogue holds, for an export to pick from.

use crate::endpoint::CatalogueSource;
use gogosql_abstractions::{CancellationToken, GgsResult, MetadataNode, MetadataNodeKind};
use std::collections::VecDeque;

/// Reads the tables and views of a catalogue, and its procedures and functions when asked.
///
/// Engines arrange their catalogues differently: a SQLite file lists its folders at the top, a
/// server lists databases or schemas holding them. The tree is walked the way the explorer shows
/// it, through databases, schemas and the folders of tables and views only, so neither a routine
/// nor a column is ever read on the way. The result is by schema, tables before views before
/// routines, each by name.
pub fn export_catalogue(
    source: &dyn CatalogueSource,
    include_routines: bool,
    cancel: &CancellationToken,
) -> GgsResult<Vec<MetadataNode>> {
    let mut found = Vec::new();
    let mut pending: VecDeque<MetadataNode> = source.roots()?.into();

    while let Some(node) = pending.pop_front() {
        cancel.check()?;
        let is_object = node.is_relation()
            || (include_routines
                && matches!(
                    node.kind,
                    MetadataNodeKind::Procedure | MetadataNodeKind::Function
                ));
        if is_object {
            found.push(node);
            continue;
        }
        let key = node.display_name_key.as_deref();
        let holds_objects = matches!(
            node.kind,
            MetadataNodeKind::Database | MetadataNodeKind::Schema
        ) || (node.kind == MetadataNodeKind::Folder
            && (matches!(key, Some("Metadata_Tables" | "Metadata_Views"))
                || (include_routines && key == Some("Metadata_Routines"))));
        if !holds_objects {
            continue;
        }
        pending.extend(source.children(&node)?);
    }

    let rank = |kind: MetadataNodeKind| match kind {
        MetadataNodeKind::Table => 0,
        MetadataNodeKind::View | MetadataNodeKind::MaterializedView => 1,
        _ => 2,
    };
    found.sort_by(|a, b| {
        let schema = |n: &MetadataNode| n.schema_name.clone().unwrap_or_default().to_lowercase();
        schema(a)
            .cmp(&schema(b))
            .then(rank(a.kind).cmp(&rank(b.kind)))
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Tree(HashMap<String, Vec<MetadataNode>>);

    impl CatalogueSource for Tree {
        fn roots(&self) -> GgsResult<Vec<MetadataNode>> {
            Ok(self.0.get("").cloned().unwrap_or_default())
        }
        fn children(&self, node: &MetadataNode) -> GgsResult<Vec<MetadataNode>> {
            Ok(self.0.get(&node.id).cloned().unwrap_or_default())
        }
    }

    fn node(id: &str, name: &str, kind: MetadataNodeKind, schema: Option<&str>) -> MetadataNode {
        let mut n = MetadataNode::new(id, name, kind);
        n.schema_name = schema.map(str::to_string);
        n
    }

    #[test]
    fn tables_and_views_are_found_through_schemas_and_folders() {
        let mut tree = HashMap::new();
        tree.insert(
            String::new(),
            vec![
                node("s2", "zeta", MetadataNodeKind::Schema, None),
                node("s1", "alpha", MetadataNodeKind::Schema, None),
            ],
        );
        tree.insert(
            "s1".into(),
            vec![
                MetadataNode::folder("s1/t", "Metadata_Tables", Some("s1".into())),
                MetadataNode::folder("s1/v", "Metadata_Views", Some("s1".into())),
                MetadataNode::folder("s1/r", "Metadata_Routines", Some("s1".into())),
            ],
        );
        tree.insert(
            "s1/t".into(),
            vec![
                node("s1/t/b", "b", MetadataNodeKind::Table, Some("alpha")),
                node("s1/t/a", "A", MetadataNodeKind::Table, Some("alpha")),
            ],
        );
        tree.insert(
            "s1/v".into(),
            vec![node(
                "s1/v/v",
                "a_view",
                MetadataNodeKind::View,
                Some("alpha"),
            )],
        );
        tree.insert(
            "s1/r".into(),
            vec![node(
                "s1/r/p",
                "proc",
                MetadataNodeKind::Procedure,
                Some("alpha"),
            )],
        );
        tree.insert(
            "s2".into(),
            vec![node("s2/x", "x", MetadataNodeKind::Table, Some("zeta"))],
        );

        let found =
            export_catalogue(&Tree(tree.clone()), false, &CancellationToken::new()).unwrap();
        let names: Vec<&str> = found.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["A", "b", "a_view", "x"]);

        let with_routines = export_catalogue(&Tree(tree), true, &CancellationToken::new()).unwrap();
        assert!(with_routines.iter().any(|n| n.name == "proc"));
    }
}
