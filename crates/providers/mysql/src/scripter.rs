//! Scripts MySQL objects. MySQL answers `SHOW CREATE` with the
//! exact statement it would use to recreate the object, so nothing is reconstructed here.
//!
//! Template Method: the shared scripter writes the preview and the DROP; this writes CREATE.

use gogosql_abstractions::{GgsResult, MetadataNode, MetadataNodeKind};
use gogosql_data::{DriverConnection, ScripterTemplate};
use gogosql_sql::Dialect;

#[derive(Default)]
pub struct MySqlScripter;

use MetadataNodeKind as K;

impl ScripterTemplate for MySqlScripter {
    fn creatable_kinds(&self) -> &[MetadataNodeKind] {
        &[
            K::Table,
            K::View,
            K::Procedure,
            K::Function,
            K::Trigger,
            K::Sequence,
        ]
    }

    fn selectable_kinds(&self) -> &[MetadataNodeKind] {
        &[K::Table, K::View]
    }

    fn droppable_kinds(&self) -> &[MetadataNodeKind] {
        &[
            K::Table,
            K::View,
            K::Procedure,
            K::Function,
            K::Trigger,
            K::Sequence,
        ]
    }

    fn script_create(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        node: &MetadataNode,
        qualified_name: &str,
    ) -> GgsResult<Option<String>> {
        let Some(statement) = show_create_statement(node.kind, qualified_name) else {
            return Ok(None);
        };
        // SHOW CREATE takes an identifier, not a bound parameter. The name comes from the
        // catalogue and is quoted by the dialect, never interpolated raw from user input.
        let (_, rows) = conn.query(&statement, &[])?;
        // The statement is in the second column for a table and a view, and in the third for a
        // routine or a trigger, where the second holds the SQL mode that was in force.
        let ordinal = if matches!(node.kind, K::Procedure | K::Function | K::Trigger) {
            2
        } else {
            1
        };
        Ok(rows
            .first()
            .and_then(|r| r.get(ordinal))
            .and_then(|v| v.to_invariant_string())
            .map(|s| s + ";"))
    }
}

/// The `SHOW CREATE` statement for a kind of object.
pub fn show_create_statement(kind: MetadataNodeKind, qualified_name: &str) -> Option<String> {
    let keyword = match kind {
        K::Table => "TABLE",
        K::View => "VIEW",
        K::Procedure => "PROCEDURE",
        K::Function => "FUNCTION",
        K::Trigger => "TRIGGER",
        // MariaDB only; the statement is in the second column, as for a table.
        K::Sequence => "SEQUENCE",
        _ => return None,
    };
    Some(format!("SHOW CREATE {keyword} {qualified_name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::ScriptKind;
    use gogosql_data::ObjectScripter;

    #[test]
    fn every_kind_is_scripted_through_show_create() {
        assert_eq!(
            show_create_statement(K::View, "`shop`.`v`").as_deref(),
            Some("SHOW CREATE VIEW `shop`.`v`")
        );
        assert_eq!(
            show_create_statement(K::Sequence, "x").as_deref(),
            Some("SHOW CREATE SEQUENCE x")
        );
        let node = MetadataNode::new("t", "orders", K::Table);
        assert!(MySqlScripter.can_script(&node, ScriptKind::Create));
        assert!(MySqlScripter.can_script(&node, ScriptKind::SelectRows));
        let trigger = MetadataNode::new("t", "audit", K::Trigger);
        assert!(MySqlScripter.can_script(&trigger, ScriptKind::Drop));
        assert!(!MySqlScripter.can_script(&trigger, ScriptKind::SelectRows));
    }
}
