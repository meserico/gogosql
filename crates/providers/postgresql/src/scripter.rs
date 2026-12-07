//! Scripts PostgreSQL objects. Views and routines are
//! read back from the engine itself, which reproduces exactly what the server stores; tables have
//! no such function, so their definition is rebuilt through the designer's reader and generator,
//! and the result is always shown to the user before it can run.

use crate::catalog::read_table_definition;
use crate::util::query;
use gogosql_abstractions::{GgsResult, MetadataNode, MetadataNodeKind, ScriptKind};
use gogosql_data::{DriverConnection, ObjectScripter};
use gogosql_sql::Dialect;

pub const PREVIEW_ROW_LIMIT: u32 = 200;

#[derive(Default)]
pub struct PostgreSqlScripter;

fn keyword_for(kind: MetadataNodeKind) -> &'static str {
    match kind {
        MetadataNodeKind::View => "VIEW",
        MetadataNodeKind::MaterializedView => "MATERIALIZED VIEW",
        MetadataNodeKind::Sequence => "SEQUENCE",
        _ => "TABLE",
    }
}

impl ObjectScripter for PostgreSqlScripter {
    fn can_script(&self, node: &MetadataNode, kind: ScriptKind) -> bool {
        use MetadataNodeKind as K;
        match kind {
            ScriptKind::Create => {
                matches!(
                    node.kind,
                    K::Table
                        | K::View
                        | K::MaterializedView
                        | K::Function
                        | K::Procedure
                        | K::Trigger
                        | K::Sequence
                )
            }
            ScriptKind::SelectRows => matches!(node.kind, K::Table | K::View | K::MaterializedView),
            ScriptKind::Drop => matches!(
                node.kind,
                K::Table
                    | K::View
                    | K::MaterializedView
                    | K::Sequence
                    | K::Trigger
                    | K::Function
                    | K::Procedure
            ),
        }
    }

    fn script(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        kind: ScriptKind,
    ) -> GgsResult<Option<String>> {
        if !self.can_script(node, kind) {
            return Ok(None);
        }
        let qualified = node
            .qualified_name
            .clone()
            .unwrap_or_else(|| dialect.quote_identifier(&node.name));
        match kind {
            ScriptKind::SelectRows => Ok(Some(format!(
                "SELECT *\nFROM {qualified}\nLIMIT {PREVIEW_ROW_LIMIT};"
            ))),
            ScriptKind::Drop if node.kind == MetadataNodeKind::Trigger => Ok(Some(format!(
                "DROP TRIGGER {} ON {};",
                dialect.quote_identifier(&node.name),
                dialect.qualified_name(node.schema_name.as_deref(), &trigger_table(node))
            ))),
            // A routine is identified by its arguments: without them, DROP fails on an overloaded
            // name, and on a single one it would not say which signature the script meant.
            ScriptKind::Drop
                if matches!(
                    node.kind,
                    MetadataNodeKind::Function | MetadataNodeKind::Procedure
                ) =>
            {
                Ok(Some(routine_drop(node, &qualified)))
            }
            ScriptKind::Drop => Ok(Some(format!(
                "DROP {} {qualified};",
                keyword_for(node.kind)
            ))),
            ScriptKind::Create => match node.kind {
                MetadataNodeKind::View | MetadataNodeKind::MaterializedView => {
                    script_view(conn, node, &qualified)
                }
                MetadataNodeKind::Function | MetadataNodeKind::Procedure => {
                    script_routine(conn, node)
                }
                MetadataNodeKind::Trigger => script_trigger(conn, dialect, node),
                MetadataNodeKind::Sequence => script_sequence(conn, &qualified),
                _ => Ok(read_table_definition(
                    conn,
                    node.schema_name.as_deref().unwrap_or("public"),
                    &node.name,
                )?
                .map(|definition| {
                    dialect
                        .ddl()
                        .generate_create(dialect, &definition)
                        .to_script()
                })),
            },
        }
    }
}

fn trigger_table(node: &MetadataNode) -> String {
    node.attributes
        .get("table")
        .cloned()
        .or_else(|| node.annotation.clone())
        .unwrap_or_default()
}

fn script_view(
    conn: &mut dyn DriverConnection,
    node: &MetadataNode,
    qualified: &str,
) -> GgsResult<Option<String>> {
    // The regclass is resolved from the quoted name: unquoted, a view called "MyView" would be
    // folded to myview and not found at all.
    let rows = query(
        conn,
        "SELECT pg_catalog.pg_get_viewdef(to_regclass(@p0), true)",
        &[qualified],
    )?;
    let Some(definition) = rows.first().and_then(|r| r.opt_text(0)) else {
        return Ok(None);
    };
    // A materialized view cannot be replaced in place: PostgreSQL has no CREATE OR REPLACE
    // MATERIALIZED VIEW, and the script would be a syntax error.
    Ok(Some(if node.kind == MetadataNodeKind::MaterializedView {
        format!(
            "CREATE MATERIALIZED VIEW {qualified} AS\n{}",
            definition.trim_end()
        )
    } else {
        format!(
            "CREATE OR REPLACE VIEW {qualified} AS\n{}",
            definition.trim_end()
        )
    }))
}

/// Strips the parentheses the tree shows around a routine's identity arguments.
pub fn identity_arguments(node: &MetadataNode) -> String {
    match node.annotation.as_deref() {
        Some(a) if a.len() >= 2 && a.starts_with('(') && a.ends_with(')') => {
            a[1..a.len() - 1].to_string()
        }
        Some(a) => a.to_string(),
        None => String::new(),
    }
}

/// `DROP FUNCTION|PROCEDURE name(identity arguments);`, the arguments as
/// `pg_get_function_identity_arguments` reports them (the tree's annotation).
pub fn routine_drop(node: &MetadataNode, qualified: &str) -> String {
    let keyword = if node.kind == MetadataNodeKind::Procedure {
        "PROCEDURE"
    } else {
        "FUNCTION"
    };
    format!("DROP {keyword} {qualified}({});", identity_arguments(node))
}

/// A sequence's CREATE, with the start value it was declared with rather than the one it has
/// reached, so two copies of the same sequence compare equal. From PostgreSQL 10 it is read from
/// `pg_sequence`; older servers have no such catalogue (nor `AS type`), and keep the same values
/// in the sequence relation itself, which `qualified` (quoted by the dialect) names.
fn script_sequence(conn: &mut dyn DriverConnection, qualified: &str) -> GgsResult<Option<String>> {
    let modern = crate::catalog::server_version(conn)? >= 100_000;
    let rows = if modern {
        query(
            conn,
            "SELECT ' AS ' || pg_catalog.format_type(s.seqtypid, NULL), s.seqincrement::text, \
             s.seqmin::text, s.seqmax::text, s.seqstart::text, s.seqcache::text, \
             CASE WHEN s.seqcycle THEN 'CYCLE' ELSE 'NO CYCLE' END \
             FROM pg_catalog.pg_sequence s WHERE s.seqrelid = to_regclass(@p0)",
            &[qualified],
        )?
    } else {
        query(
            conn,
            &format!(
                "SELECT '', increment_by::text, min_value::text, max_value::text, \
                 start_value::text, cache_value::text, \
                 CASE WHEN is_cycled THEN 'CYCLE' ELSE 'NO CYCLE' END FROM {qualified}"
            ),
            &[],
        )?
    };
    Ok(rows.first().map(|r| {
        format!(
            "CREATE SEQUENCE {qualified}{}\n    INCREMENT BY {}\n    MINVALUE {}\n    \
             MAXVALUE {}\n    START WITH {}\n    CACHE {}\n    {};",
            r.text(0),
            r.text(1),
            r.text(2),
            r.text(3),
            r.text(4),
            r.text(5),
            r.text(6)
        )
    }))
}

fn script_routine(
    conn: &mut dyn DriverConnection,
    node: &MetadataNode,
) -> GgsResult<Option<String>> {
    // A function is identified by its arguments as well as its name: picking the first of
    // several overloads would script a different function from the one the user clicked. The
    // overload is matched on the identity arguments the tree shows, rather than through
    // to_regprocedure, which accepts type names only and fails on "a integer".
    let schema = node.schema_name.clone().unwrap_or_else(|| "public".into());
    let rows = query(
        conn,
        "SELECT pg_catalog.pg_get_functiondef(p.oid) FROM pg_catalog.pg_proc p \
         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = @p0 AND p.proname = @p1 \
           AND pg_catalog.pg_get_function_identity_arguments(p.oid) = @p2",
        &[&schema, &node.name, &identity_arguments(node)],
    )?;
    Ok(rows.first().and_then(|r| r.opt_text(0)))
}

fn script_trigger(
    conn: &mut dyn DriverConnection,
    _dialect: &dyn Dialect,
    node: &MetadataNode,
) -> GgsResult<Option<String>> {
    let schema = node.schema_name.clone().unwrap_or_else(|| "public".into());
    let rows = query(
        conn,
        "SELECT pg_catalog.pg_get_triggerdef(t.oid, true) FROM pg_catalog.pg_trigger t \
         JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = @p0 AND c.relname = @p1 AND t.tgname = @p2",
        &[&schema, &trigger_table(node), &node.name],
    )?;
    Ok(rows
        .first()
        .and_then(|r| r.opt_text(0))
        .map(|d| format!("{d};")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_arguments_come_from_the_annotation() {
        let mut node = MetadataNode::new("x", "f", MetadataNodeKind::Function);
        node.annotation = Some("(a integer, b text)".into());
        assert_eq!(identity_arguments(&node), "a integer, b text");
        node.annotation = Some("()".into());
        assert_eq!(identity_arguments(&node), "");
    }

    #[test]
    fn routine_drops_name_the_signature() {
        let mut node = MetadataNode::new("x", "f", MetadataNodeKind::Function);
        node.annotation = Some("(a integer, text)".into());
        assert_eq!(
            routine_drop(&node, "\"s\".\"f\""),
            "DROP FUNCTION \"s\".\"f\"(a integer, text);"
        );
        node.kind = MetadataNodeKind::Procedure;
        node.annotation = Some("()".into());
        assert_eq!(routine_drop(&node, "p"), "DROP PROCEDURE p();");
    }
}
