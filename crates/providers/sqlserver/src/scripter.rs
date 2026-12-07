//! Scripts SQL Server objects.
//! Views, routines and triggers are read back through `OBJECT_DEFINITION`; tables have no such function on
//! the server, so their definition is rebuilt through the designer's own reader and generator,
//! which carry the primary key, and shown to the user before it can run.

use crate::catalog::SqlServerCatalog;
use gogosql_abstractions::{GgsResult, MetadataNode, MetadataNodeKind, Value};
use gogosql_data::{CatalogReader, DriverConnection, ScripterTemplate};
use gogosql_sql::Dialect;

#[derive(Debug, Default)]
pub struct SqlServerScripter;

const ROUTINES_AND_RELATIONS: &[MetadataNodeKind] = &[
    MetadataNodeKind::Table,
    MetadataNodeKind::View,
    MetadataNodeKind::Procedure,
    MetadataNodeKind::Function,
    MetadataNodeKind::Sequence,
    MetadataNodeKind::Trigger,
];

/// Template Method over [`ScripterTemplate`]: only the CREATE script is SQL Server's own.
impl ScripterTemplate for SqlServerScripter {
    fn creatable_kinds(&self) -> &[MetadataNodeKind] {
        ROUTINES_AND_RELATIONS
    }

    fn selectable_kinds(&self) -> &[MetadataNodeKind] {
        &[MetadataNodeKind::Table, MetadataNodeKind::View]
    }

    fn droppable_kinds(&self) -> &[MetadataNodeKind] {
        &[
            MetadataNodeKind::Table,
            MetadataNodeKind::View,
            MetadataNodeKind::Procedure,
            MetadataNodeKind::Function,
            MetadataNodeKind::Sequence,
            MetadataNodeKind::Trigger,
        ]
    }

    fn script_create(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        qualified_name: &str,
    ) -> GgsResult<Option<String>> {
        if node.kind == MetadataNodeKind::Table {
            let table = SqlServerCatalog.table_definition(conn, dialect, node)?;
            return Ok(table.map(|t| dialect.ddl().generate_create(dialect, &t).to_script()));
        }
        if node.kind == MetadataNodeKind::Sequence {
            return script_sequence(conn, qualified_name);
        }
        // OBJECT_ID parses its argument as a name, so an unquoted one with a dot or a space in it
        // would name a different object or none.
        let (_, rows) = conn.query(
            "SELECT OBJECT_DEFINITION(OBJECT_ID(@p0))",
            &[("@p0".into(), Value::Text(qualified_name.to_string()))],
        )?;
        Ok(rows
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next())
            .and_then(|v| v.to_invariant_string()))
    }
}

/// A sequence has no stored definition: its CREATE is rebuilt from `sys.sequences`, with the
/// start value it was declared with (not the current one), so two copies compare equal.
fn script_sequence(
    conn: &mut dyn DriverConnection,
    qualified_name: &str,
) -> GgsResult<Option<String>> {
    let (_, rows) = conn.query(
        "SELECT TYPE_NAME(q.user_type_id), CONVERT(nvarchar(64), q.start_value), \
         CONVERT(nvarchar(64), q.increment), CONVERT(nvarchar(64), q.minimum_value), \
         CONVERT(nvarchar(64), q.maximum_value), CONVERT(int, q.is_cycling), \
         CONVERT(int, q.is_cached), q.cache_size, CONVERT(int, q.precision), CONVERT(int, q.scale) \
         FROM sys.sequences q WHERE q.object_id = OBJECT_ID(@p0)",
        &[("@p0".into(), Value::Text(qualified_name.to_string()))],
    )?;
    Ok(rows.first().map(|r| {
        let cell = |i: usize| {
            r.get(i)
                .and_then(|v| v.to_invariant_string())
                .unwrap_or_default()
        };
        let declared = sequence_type(
            &cell(0),
            crate::util::int(r.get(8)),
            crate::util::int(r.get(9)),
        );
        sequence_statement(
            qualified_name,
            &[
                &declared,
                &cell(1),
                &cell(2),
                &cell(3),
                &cell(4),
                &cell(5),
                &cell(6),
                &cell(7),
            ],
        )
    }))
}

/// A sequence's type as declared: `decimal` and `numeric` keep their precision and scale (a bare
/// `decimal` is decimal(18,0), too narrow for the original's MAXVALUE).
pub fn sequence_type(type_name: &str, precision: Option<i64>, scale: Option<i64>) -> String {
    crate::catalog::sql_server_declared_type(&gogosql_data::information_schema::DeclaredType {
        data_type: Some(type_name.to_string()),
        numeric_precision: precision,
        numeric_scale: scale,
        ..Default::default()
    })
}

/// `CREATE SEQUENCE` from type, start, increment, minimum, maximum, cycling (0/1), cached (0/1)
/// and cache size (empty for the server's default).
pub fn sequence_statement(qualified_name: &str, f: &[&str; 8]) -> String {
    let cycle = if f[5] == "1" { "CYCLE" } else { "NO CYCLE" };
    let cache = match (f[6], f[7]) {
        ("1", "") => "CACHE".to_string(),
        ("1", size) => format!("CACHE {size}"),
        _ => "NO CACHE".to_string(),
    };
    format!(
        "CREATE SEQUENCE {qualified_name} AS {}\n    START WITH {}\n    INCREMENT BY {}\n    \
         MINVALUE {}\n    MAXVALUE {}\n    {cycle}\n    {cache};",
        f[0], f[1], f[2], f[3], f[4]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::SqlServerDialect;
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
    fn select_and_drop_scripts_need_no_server() {
        let d = SqlServerDialect::instance();
        let mut node = MetadataNode::new("schema:dbo/tables/t", "t", MetadataNodeKind::Table);
        node.qualified_name = Some("[dbo].[t]".into());
        let select = SqlServerScripter
            .script(&mut NoServer, d.as_ref(), &node, ScriptKind::SelectRows)
            .unwrap()
            .unwrap();
        assert!(select.contains("TOP (200)") && select.contains("[dbo].[t]"));
        let drop = SqlServerScripter
            .script(&mut NoServer, d.as_ref(), &node, ScriptKind::Drop)
            .unwrap()
            .unwrap();
        assert_eq!(drop, "DROP TABLE [dbo].[t];");
        let column = MetadataNode::new("x/col:a", "a", MetadataNodeKind::Column);
        assert!(!SqlServerScripter.can_script(&column, ScriptKind::Create));
        assert!(
            SqlServerScripter
                .script(&mut NoServer, d.as_ref(), &column, ScriptKind::Drop)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn triggers_are_scripted_and_dropped() {
        let d = SqlServerDialect::instance();
        let mut node =
            MetadataNode::new("schema:dbo/triggers/trg", "trg", MetadataNodeKind::Trigger);
        node.qualified_name = Some("[dbo].[trg]".into());
        assert!(SqlServerScripter.can_script(&node, ScriptKind::Create));
        let drop = SqlServerScripter
            .script(&mut NoServer, d.as_ref(), &node, ScriptKind::Drop)
            .unwrap()
            .unwrap();
        assert_eq!(drop, "DROP TRIGGER [dbo].[trg];");
    }

    #[test]
    fn sequences_are_rebuilt_from_their_declaration() {
        let sql = sequence_statement("[s].[q]", &["bigint", "1", "1", "1", "100", "0", "1", "10"]);
        assert!(sql.starts_with("CREATE SEQUENCE [s].[q] AS bigint"));
        assert!(sql.contains("NO CYCLE") && sql.contains("CACHE 10;"));
        let wide = sequence_type("decimal", Some(38), Some(0));
        assert_eq!(wide, "decimal(38,0)");
        assert_eq!(sequence_type("numeric", Some(10), Some(2)), "numeric(10,2)");
        assert_eq!(sequence_type("bigint", Some(19), Some(0)), "bigint");
        let max = "99999999999999999999999999999999999999";
        let sql = sequence_statement("[s].[d]", &[&wide, "1", "1", "1", max, "0", "0", ""]);
        assert!(sql.starts_with("CREATE SEQUENCE [s].[d] AS decimal(38,0)"));
        assert!(SqlServerScripter.can_script(
            &MetadataNode::new("q", "q", MetadataNodeKind::Sequence),
            ScriptKind::Create
        ));
    }
}
