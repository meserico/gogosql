//! Scripts Oracle objects through `DBMS_METADATA.GET_DDL`,
//! which returns the definition the server itself would emit. Nothing is reconstructed here, so
//! the script cannot drift from what the database actually holds.

use gogosql_abstractions::{GgsResult, MetadataNode, MetadataNodeKind, Value};
use gogosql_data::scripting::drop_keyword;
use gogosql_data::{DriverConnection, ScripterTemplate};
use gogosql_sql::Dialect;

#[derive(Debug, Default)]
pub struct OracleScripter;

fn is_package(node: &MetadataNode) -> bool {
    node.annotation
        .as_deref()
        .is_some_and(|a| a.starts_with("PACKAGE"))
}

/// The object name `DBMS_METADATA` knows the node by: a package's specification and body
/// nodes carry the package's name.
fn object_name(node: &MetadataNode) -> String {
    node.attributes
        .get(crate::catalog::PACKAGE_ATTRIBUTE)
        .cloned()
        .unwrap_or_else(|| node.name.clone())
}

/// The object type `DBMS_METADATA` knows the node by.
pub fn ddl_object_type(node: &MetadataNode) -> &'static str {
    match node.annotation.as_deref() {
        Some("PACKAGE SPEC") => return "PACKAGE_SPEC",
        Some("PACKAGE BODY") => return "PACKAGE_BODY",
        _ if is_package(node) => return "PACKAGE",
        _ => {}
    }
    match node.kind {
        MetadataNodeKind::View => "VIEW",
        MetadataNodeKind::Procedure => "PROCEDURE",
        MetadataNodeKind::Function => "FUNCTION",
        MetadataNodeKind::Sequence => "SEQUENCE",
        MetadataNodeKind::Trigger => "TRIGGER",
        _ => "TABLE",
    }
}

const SCRIPTABLE: &[MetadataNodeKind] = &[
    MetadataNodeKind::Table,
    MetadataNodeKind::View,
    MetadataNodeKind::Procedure,
    MetadataNodeKind::Function,
    MetadataNodeKind::Sequence,
    MetadataNodeKind::Trigger,
];

/// Template Method over [`ScripterTemplate`]: only the CREATE script and the package keyword are
/// Oracle's own.
impl ScripterTemplate for OracleScripter {
    fn creatable_kinds(&self) -> &[MetadataNodeKind] {
        SCRIPTABLE
    }

    fn selectable_kinds(&self) -> &[MetadataNodeKind] {
        &[MetadataNodeKind::Table, MetadataNodeKind::View]
    }

    fn droppable_kinds(&self) -> &[MetadataNodeKind] {
        SCRIPTABLE
    }

    /// Names a package as a package. The tree files packages with the routines, but dropping one
    /// as a procedure is a statement Oracle rejects.
    fn drop_keyword(&self, node: &MetadataNode) -> &'static str {
        if node.annotation.as_deref() == Some("PACKAGE BODY") {
            "PACKAGE BODY"
        } else if is_package(node) {
            "PACKAGE"
        } else {
            drop_keyword(node.kind)
        }
    }

    fn script_create(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        node: &MetadataNode,
        _qualified_name: &str,
    ) -> GgsResult<Option<String>> {
        let owner = node.schema_name.clone().map_or(Value::Null, Value::Text);
        let (_, rows) = conn.query(
            "SELECT DBMS_METADATA.GET_DDL(:p0, :p1, :p2) FROM dual",
            &[
                ("p0".into(), Value::Text(ddl_object_type(node).into())),
                ("p1".into(), Value::Text(object_name(node))),
                ("p2".into(), owner),
            ],
        )?;
        Ok(rows
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next())
            .and_then(|v| v.to_invariant_string())
            .map(|s| s.trim().to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::OracleDialect;
    use gogosql_abstractions::{CancellationToken, GgsError, ScriptKind, ServerInfo};
    use gogosql_data::{CommandOptions, DriverResult, ObjectScripter, Parameter};

    /// A connection that must not be used: the scripts tested here need no server.
    struct NoServer;
    impl DriverConnection for NoServer {
        fn run(
            &mut self,
            _: &str,
            _: &[Parameter],
            _: &CommandOptions,
            _: &CancellationToken,
        ) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
            Err(GgsError::other("no server"))
        }
        fn server_info(&mut self) -> GgsResult<ServerInfo> {
            Err(GgsError::other("no server"))
        }
        fn begin(&mut self) -> GgsResult<()> {
            Ok(())
        }
        fn commit(&mut self) -> GgsResult<()> {
            Ok(())
        }
        fn rollback(&mut self) -> GgsResult<()> {
            Ok(())
        }
    }

    #[test]
    fn select_rows_uses_fetch_first_and_no_semicolon() {
        let d = OracleDialect::instance();
        let mut node = MetadataNode::new("owner:HR/tables/T", "T", MetadataNodeKind::Table);
        node.qualified_name = Some("\"HR\".\"T\"".into());
        let select = OracleScripter
            .script(&mut NoServer, d.as_ref(), &node, ScriptKind::SelectRows)
            .unwrap()
            .unwrap();
        assert!(select.contains("FETCH FIRST 200 ROWS ONLY"), "{select}");
        assert!(!select.ends_with(';'));
    }

    #[test]
    fn a_package_is_dropped_and_scripted_as_a_package() {
        let d = OracleDialect::instance();
        let mut node =
            MetadataNode::new("owner:HR/routines/PKG", "PKG", MetadataNodeKind::Procedure);
        node.qualified_name = Some("\"HR\".\"PKG\"".into());
        node.annotation = Some("PACKAGE".into());
        assert_eq!(ddl_object_type(&node), "PACKAGE");
        let drop = OracleScripter
            .script(&mut NoServer, d.as_ref(), &node, ScriptKind::Drop)
            .unwrap()
            .unwrap();
        // Oracle rejects a trailing semicolon, so the dialect leaves it off.
        assert_eq!(drop, "DROP PACKAGE \"HR\".\"PKG\"");
        let sequence = MetadataNode::new("s", "S", MetadataNodeKind::Sequence);
        assert!(OracleScripter.can_script(&sequence, ScriptKind::Create));
        assert!(!OracleScripter.can_script(&sequence, ScriptKind::SelectRows));
    }

    #[test]
    fn a_trigger_is_scripted_and_dropped_as_a_trigger() {
        let d = OracleDialect::instance();
        let mut node = MetadataNode::new("owner:HR/triggers/TRG", "TRG", MetadataNodeKind::Trigger);
        node.qualified_name = Some("\"HR\".\"TRG\"".into());
        assert_eq!(ddl_object_type(&node), "TRIGGER");
        assert!(OracleScripter.can_script(&node, ScriptKind::Create));
        let drop = OracleScripter
            .script(&mut NoServer, d.as_ref(), &node, ScriptKind::Drop)
            .unwrap()
            .unwrap();
        assert_eq!(drop, "DROP TRIGGER \"HR\".\"TRG\"");
    }

    #[test]
    fn a_package_body_drops_only_the_body() {
        let d = OracleDialect::instance();
        let mut node = MetadataNode::new(
            "owner:HR/packages/PKG/body",
            "PKG",
            MetadataNodeKind::Procedure,
        );
        node.qualified_name = Some("\"HR\".\"PKG\"".into());
        node.annotation = Some("PACKAGE BODY".into());
        assert_eq!(ddl_object_type(&node), "PACKAGE_BODY");
        let drop = OracleScripter
            .script(&mut NoServer, d.as_ref(), &node, ScriptKind::Drop)
            .unwrap()
            .unwrap();
        assert_eq!(drop, "DROP PACKAGE BODY \"HR\".\"PKG\"");
    }
}
