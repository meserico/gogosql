//! Reads the PostgreSQL catalogue from the system
//! catalogues. The tree is schema first, matching how PostgreSQL users think about a database.
//!
//! Strategy: one engine's way of reading its catalogue; caching lives in the session.

use crate::util::{Row, query};
use gogosql_abstractions::{
    ColumnDefinition, ColumnIdentity, ConnectionDescriptor, DetailProperty, DetailTable,
    ForeignKeyAction, ForeignKeyDefinition, GgsResult, IndexDefinition, MetadataNode,
    MetadataNodeKind, ObjectDetail, RoutineDefinition, RoutineParameter, TableDefinition,
};
use gogosql_data::information_schema::{
    ForeignKeyRow, TypeSource, direction_of, group_foreign_keys, postgresql_type_expression,
};
use gogosql_data::{CatalogReader, DriverConnection};
use gogosql_sql::Dialect;

pub const SCHEMA_PREFIX: &str = "schema:";
pub const TABLES_SUFFIX: &str = "/tables";
pub const VIEWS_SUFFIX: &str = "/views";
pub const ROUTINES_SUFFIX: &str = "/routines";
pub const SEQUENCES_SUFFIX: &str = "/sequences";
pub const TRIGGERS_SUFFIX: &str = "/triggers";

#[derive(Default)]
pub struct PostgreSqlCatalog;

/// The server's `server_version_num` (e.g. 160002). A [`PgConnection`] answers from the value it
/// read when it opened, so the gates cost no round trip; a failed read is an error, never a
/// guess that would send the gates down the old-server branch.
///
/// [`PgConnection`]: crate::driver::PgConnection
pub fn server_version(conn: &mut dyn DriverConnection) -> GgsResult<i32> {
    if let Some(pg) = conn
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<crate::driver::PgConnection>())
    {
        return Ok(pg.server_version_num());
    }
    let rows = query(conn, "SELECT current_setting('server_version_num')", &[])?;
    crate::driver::parse_server_version(&rows.first().map(|r| r.text(0)).unwrap_or_default())
}

/// The join to `pg_sequence` (PostgreSQL 10) that gives an owned sequence's start and step.
const SEQUENCE_JOIN: &str = "JOIN pg_catalog.pg_sequence s ON s.seqrelid = dep.objid";
/// The start and step read through [`SEQUENCE_JOIN`].
const SEQUENCE_START_STEP: &str = "s.seqstart, s.seqincrement";

/// Replaces catalogue columns the server is too old to have with the value they would hold:
/// `attidentity` (PostgreSQL 10) and `attgenerated` (12) read as empty, and before 10 the
/// [`SEQUENCE_JOIN`] is left out with [`SEQUENCE_START_STEP`] read as NULL (only identity
/// columns, which such a server does not have, use them).
pub fn gate_columns(sql: &str, version: i32) -> String {
    let mut sql = sql.to_string();
    if version < 120_000 {
        sql = sql.replace("a.attgenerated", "''::\"char\"");
    }
    if version < 100_000 {
        sql = sql
            .replace("a.attidentity", "''::\"char\"")
            .replace(SEQUENCE_JOIN, "")
            .replace(
                SEQUENCE_START_STEP,
                "NULL::bigint AS seqstart, NULL::bigint AS seqincrement",
            );
    }
    sql
}

fn folder(parent: &MetadataNode, suffix: &str, key: &str) -> MetadataNode {
    let mut node = MetadataNode::folder(
        format!("{}{suffix}", parent.id),
        key,
        Some(parent.id.clone()),
    );
    node.schema_name = parent.schema_name.clone();
    node
}

/// The databases the login can connect to: not templates, open to connections, with CONNECT.
pub const ACCESSIBLE_DATABASES_QUERY: &str = "SELECT datname FROM pg_catalog.pg_database \
     WHERE datallowconn AND NOT datistemplate \
     AND has_database_privilege(datname, 'CONNECT') ORDER BY datname";

impl CatalogReader for PostgreSqlCatalog {
    fn referencing_keys(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        schema: &str,
        table: &str,
    ) -> GgsResult<Option<Vec<gogosql_data::information_schema::ReferencingKey>>> {
        // conkey and confkey are walked together, as for the table's own keys.
        let rows = query(
            conn,
            "SELECT n.nspname, c.relname, con.conname, att.attname, ratt.attname \
             FROM pg_catalog.pg_constraint con \
             JOIN pg_catalog.pg_class c ON c.oid = con.conrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             JOIN pg_catalog.pg_class rc ON rc.oid = con.confrelid \
             JOIN pg_catalog.pg_namespace rn ON rn.oid = rc.relnamespace \
             CROSS JOIN LATERAL unnest(con.conkey, con.confkey) WITH ORDINALITY AS k(attnum, rattnum, ord) \
             JOIN pg_catalog.pg_attribute att ON att.attrelid = c.oid AND att.attnum = k.attnum \
             JOIN pg_catalog.pg_attribute ratt ON ratt.attrelid = rc.oid AND ratt.attnum = k.rattnum \
             WHERE con.contype = 'f' AND rn.nspname = @p0 AND rc.relname = @p1 \
             ORDER BY n.nspname, c.relname, con.conname, k.ord",
            &[schema, table],
        )?;
        Ok(Some(
            gogosql_data::information_schema::group_referencing_keys(rows.iter().map(|r| {
                (
                    Some(r.text(0)),
                    r.text(1),
                    gogosql_data::information_schema::ForeignKeyRow {
                        name: r.text(2),
                        column: r.text(3),
                        referenced_schema: Some(schema.to_string()),
                        referenced_table: table.to_string(),
                        referenced_column: r.text(4),
                        ..Default::default()
                    },
                )
            })),
        ))
    }

    fn accessible_databases(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
    ) -> GgsResult<Option<Vec<String>>> {
        conn.query_strings(ACCESSIBLE_DATABASES_QUERY, &[])
            .map(Some)
    }

    /// The collations usable in this database's encoding (-1: any encoding).
    fn collations(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
    ) -> GgsResult<Vec<String>> {
        conn.query_strings("SELECT DISTINCT collname FROM pg_collation WHERE collencoding IN (-1, pg_char_to_encoding(getdatabaseencoding())) ORDER BY collname", &[])
    }

    fn find_objects(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        text: &str,
        limit: usize,
    ) -> GgsResult<Option<Vec<gogosql_data::FoundObject>>> {
        gogosql_data::run_find_query(
            conn,
            dialect,
            "SELECT * FROM (\n\
             SELECT n.nspname, c.relname, CASE c.relkind WHEN 'v' THEN 'V' WHEN 'm' THEN 'M' ELSE 'T' END\n\
             FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace\n\
             WHERE c.relkind IN ('r', 'p', 'v', 'm') AND n.nspname NOT LIKE 'pg!_%' ESCAPE '!' AND n.nspname <> 'information_schema'\n\
             AND lower(c.relname) LIKE {p0} ESCAPE '!'\n\
             UNION ALL\n\
             SELECT routine_schema, routine_name, CASE WHEN routine_type = 'PROCEDURE' THEN 'P' ELSE 'F' END\n\
             FROM information_schema.routines\n\
             WHERE routine_schema NOT LIKE 'pg!_%' ESCAPE '!' AND routine_schema <> 'information_schema'\n\
             AND lower(routine_name) LIKE {p1} ESCAPE '!'\n\
             ) found ORDER BY 2 LIMIT {limit}",
            text,
            limit,
        )
        .map(Some)
    }

    fn roots(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        _descriptor: &ConnectionDescriptor,
    ) -> GgsResult<Vec<MetadataNode>> {
        let rows = query(
            conn,
            "SELECT nspname FROM pg_catalog.pg_namespace \
             WHERE nspname NOT LIKE 'pg\\_%' AND nspname <> 'information_schema' ORDER BY nspname",
            &[],
        )?;
        Ok(rows
            .iter()
            .map(|row| {
                let schema = row.text(0);
                let mut node = MetadataNode::new(
                    format!("{SCHEMA_PREFIX}{schema}"),
                    &schema,
                    MetadataNodeKind::Schema,
                );
                node.qualified_name = Some(dialect.quote_identifier(&schema));
                node.schema_name = Some(schema);
                node.has_children = true;
                node
            })
            .collect())
    }

    fn children(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Vec<MetadataNode>> {
        match node.kind {
            MetadataNodeKind::Schema => Ok(vec![
                folder(node, TABLES_SUFFIX, "Metadata_Tables"),
                folder(node, VIEWS_SUFFIX, "Metadata_Views"),
                folder(node, ROUTINES_SUFFIX, "Metadata_Routines"),
                folder(node, SEQUENCES_SUFFIX, "Metadata_Sequences"),
                folder(node, TRIGGERS_SUFFIX, "Metadata_Triggers"),
            ]),
            MetadataNodeKind::Folder => {
                let id = node.id.as_str();
                if id.ends_with(TABLES_SUFFIX) {
                    load_relations(conn, dialect, node, "r", "p", MetadataNodeKind::Table)
                } else if id.ends_with(VIEWS_SUFFIX) {
                    load_relations(conn, dialect, node, "v", "m", MetadataNodeKind::View)
                } else if id.ends_with(ROUTINES_SUFFIX) {
                    load_routines(conn, dialect, node)
                } else if id.ends_with(SEQUENCES_SUFFIX) {
                    load_relations(conn, dialect, node, "S", "S", MetadataNodeKind::Sequence)
                } else if id.ends_with(TRIGGERS_SUFFIX) {
                    load_triggers(conn, dialect, node)
                } else {
                    Ok(Vec::new())
                }
            }
            MetadataNodeKind::Table
            | MetadataNodeKind::View
            | MetadataNodeKind::MaterializedView => load_columns(conn, node),
            _ => Ok(Vec::new()),
        }
    }

    fn detail(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<ObjectDetail>> {
        if !node.is_relation() {
            return Ok(None);
        }
        let schema = node.schema_name.clone().unwrap_or_else(|| "public".into());
        let mut tables = vec![read_column_table(conn, &schema, &node.name)?];
        if let Some(indexes) = read_index_table(conn, &schema, &node.name)? {
            tables.push(indexes);
        }
        if let Some(keys) = read_foreign_key_table(conn, &schema, &node.name)? {
            tables.push(keys);
        }
        Ok(Some(ObjectDetail {
            node: node.clone(),
            properties: vec![
                DetailProperty {
                    name_key: "Detail_Schema".into(),
                    value: schema,
                },
                DetailProperty {
                    name_key: "Detail_Name".into(),
                    value: node.name.clone(),
                },
            ],
            tables,
            source: None,
        }))
    }

    fn routine_definition(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<RoutineDefinition>> {
        if !matches!(
            node.kind,
            MetadataNodeKind::Procedure | MetadataNodeKind::Function
        ) {
            return Ok(None);
        }
        read_information_schema_routine(conn, node)
    }

    fn table_definition(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<TableDefinition>> {
        if node.kind != MetadataNodeKind::Table {
            return Ok(None);
        }
        read_table_definition(
            conn,
            node.schema_name.as_deref().unwrap_or("public"),
            &node.name,
        )
    }
}

fn relation_node(
    dialect: &dyn Dialect,
    parent: &MetadataNode,
    schema: &str,
    name: &str,
    kind: MetadataNodeKind,
) -> MetadataNode {
    let mut node = MetadataNode::new(MetadataNode::child_id(&parent.id, name), name, kind);
    node.parent_id = Some(parent.id.clone());
    node.schema_name = Some(schema.to_string());
    node.qualified_name = Some(dialect.qualified_name(Some(schema), name));
    node
}

fn load_relations(
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    parent: &MetadataNode,
    primary: &str,
    secondary: &str,
    kind: MetadataNodeKind,
) -> GgsResult<Vec<MetadataNode>> {
    let schema = parent
        .schema_name
        .clone()
        .unwrap_or_else(|| "public".into());
    let rows = query(
        conn,
        "SELECT c.relname, c.relkind FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = @p0 AND c.relkind IN (@p1, @p2) ORDER BY c.relname",
        &[&schema, primary, secondary],
    )?;
    Ok(rows
        .iter()
        .map(|row| {
            let name = row.text(0);
            let node_kind = if row.text(1) == "m" {
                MetadataNodeKind::MaterializedView
            } else {
                kind
            };
            let mut node = relation_node(dialect, parent, &schema, &name, node_kind);
            node.has_children = matches!(kind, MetadataNodeKind::Table | MetadataNodeKind::View);
            node
        })
        .collect())
}

fn load_routines(
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    parent: &MetadataNode,
) -> GgsResult<Vec<MetadataNode>> {
    let schema = parent
        .schema_name
        .clone()
        .unwrap_or_else(|| "public".into());
    // prokind (and procedures) arrived in PostgreSQL 11; before it, aggregates and window
    // functions are told apart by flags.
    let sql = if server_version(conn)? >= 110_000 {
        "SELECT p.proname, p.prokind, pg_catalog.pg_get_function_identity_arguments(p.oid), p.oid::text \
         FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = @p0 AND p.prokind IN ('f', 'p') ORDER BY p.proname"
    } else {
        "SELECT p.proname, 'f', pg_catalog.pg_get_function_identity_arguments(p.oid), p.oid::text \
         FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = @p0 AND NOT p.proisagg AND NOT p.proiswindow ORDER BY p.proname"
    };
    let rows = query(conn, sql, &[&schema])?;
    Ok(rows
        .iter()
        .map(|row| {
            let name = row.text(0);
            let arguments = row.text(2);
            let kind = if row.text(1) == "p" {
                MetadataNodeKind::Procedure
            } else {
                MetadataNodeKind::Function
            };
            // An overloaded function is identified by its arguments as well as its name.
            let mut node = MetadataNode::new(
                MetadataNode::child_id(&parent.id, &format!("{name}({arguments})")),
                &name,
                kind,
            );
            node.parent_id = Some(parent.id.clone());
            node.schema_name = Some(schema.clone());
            node.qualified_name = Some(dialect.qualified_name(Some(&schema), &name));
            node.annotation = Some(format!("({arguments})"));
            node.attributes.insert("oid".into(), row.text(3));
            node
        })
        .collect())
}

/// Triggers of every table in the schema; the annotation names the table, which the trigger
/// belongs to and is dropped through.
fn load_triggers(
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    parent: &MetadataNode,
) -> GgsResult<Vec<MetadataNode>> {
    let schema = parent
        .schema_name
        .clone()
        .unwrap_or_else(|| "public".into());
    let rows = query(
        conn,
        "SELECT t.tgname, c.relname FROM pg_catalog.pg_trigger t \
         JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = @p0 AND NOT t.tgisinternal ORDER BY c.relname, t.tgname",
        &[&schema],
    )?;
    Ok(rows
        .iter()
        .map(|row| {
            let (name, table) = (row.text(0), row.text(1));
            let mut node = MetadataNode::new(
                MetadataNode::child_id(&MetadataNode::child_id(&parent.id, &table), &name),
                &name,
                MetadataNodeKind::Trigger,
            );
            node.parent_id = Some(parent.id.clone());
            node.schema_name = Some(schema.clone());
            node.qualified_name = Some(dialect.quote_identifier(&name));
            node.annotation = Some(table.clone());
            node.attributes.insert("table".into(), table);
            node
        })
        .collect())
}

fn load_columns(
    conn: &mut dyn DriverConnection,
    parent: &MetadataNode,
) -> GgsResult<Vec<MetadataNode>> {
    let schema = parent
        .schema_name
        .clone()
        .unwrap_or_else(|| "public".into());
    // Read from the catalogue itself: the information schema leaves materialized views out
    // entirely, so expanding one showed no columns at all.
    let rows = query(
        conn,
        "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, a.atthasdef \
         FROM pg_catalog.pg_attribute a \
         JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = @p0 AND c.relname = @p1 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
        &[&schema, &parent.name],
    )?;
    Ok(rows
        .iter()
        .map(|row| {
            let name = row.text(0);
            let ty = row.text(1);
            let mut node = MetadataNode::new(
                MetadataNode::child_id(&parent.id, &format!("col:{name}")),
                &name,
                MetadataNodeKind::Column,
            );
            node.parent_id = Some(parent.id.clone());
            node.schema_name = Some(schema.clone());
            node.annotation = Some(if row.flag(2) {
                ty
            } else {
                format!("{ty} NOT NULL")
            });
            node
        })
        .collect())
}

fn detail_table(title: &str, columns: &[&str], rows: Vec<Vec<String>>) -> DetailTable {
    DetailTable {
        title_key: title.to_string(),
        column_name_keys: columns.iter().map(|c| c.to_string()).collect(),
        rows,
    }
}

fn texts(rows: &[Row], count: usize) -> Vec<Vec<String>> {
    rows.iter()
        .map(|r| (0..count).map(|i| r.text(i)).collect())
        .collect()
}

fn read_column_table(
    conn: &mut dyn DriverConnection,
    schema: &str,
    name: &str,
) -> GgsResult<DetailTable> {
    let rows = query(
        conn,
        "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), \
                CASE WHEN a.attnotnull THEN 'NO' ELSE 'YES' END, \
                COALESCE(pg_catalog.pg_get_expr(d.adbin, d.adrelid), ''), \
                CASE WHEN k.attnum IS NOT NULL THEN 'PK' ELSE '' END \
         FROM pg_catalog.pg_attribute a \
         JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
         LEFT JOIN (SELECT unnest(conkey) AS attnum, conrelid FROM pg_catalog.pg_constraint WHERE contype = 'p') k \
                ON k.conrelid = a.attrelid AND k.attnum = a.attnum \
         WHERE n.nspname = @p0 AND c.relname = @p1 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
        &[schema, name],
    )?;
    Ok(detail_table(
        "Detail_Columns",
        &[
            "Detail_Column",
            "Detail_Type",
            "Detail_Nullable",
            "Detail_Default",
            "Detail_Key",
        ],
        texts(&rows, 5),
    ))
}

fn read_index_table(
    conn: &mut dyn DriverConnection,
    schema: &str,
    name: &str,
) -> GgsResult<Option<DetailTable>> {
    let rows = query(
        conn,
        "SELECT indexname, indexdef FROM pg_catalog.pg_indexes \
         WHERE schemaname = @p0 AND tablename = @p1 ORDER BY indexname",
        &[schema, name],
    )?;
    Ok((!rows.is_empty()).then(|| {
        detail_table(
            "Detail_Indexes",
            &["Detail_Name", "Detail_Definition"],
            texts(&rows, 2),
        )
    }))
}

fn read_foreign_key_table(
    conn: &mut dyn DriverConnection,
    schema: &str,
    name: &str,
) -> GgsResult<Option<DetailTable>> {
    // Read straight from pg_constraint, pairing the key's columns with the referenced ones by
    // position. The information schema route dropped every key pointing into another schema and
    // paired every column of a composite key with every other.
    let rows = query(
        conn,
        "SELECT a.attname, fn.nspname || '.' || fc.relname, fa.attname, \
                CASE c.confupdtype WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' \
                     WHEN 'd' THEN 'SET DEFAULT' WHEN 'r' THEN 'RESTRICT' ELSE 'NO ACTION' END, \
                CASE c.confdeltype WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' \
                     WHEN 'd' THEN 'SET DEFAULT' WHEN 'r' THEN 'RESTRICT' ELSE 'NO ACTION' END \
         FROM pg_catalog.pg_constraint c \
         JOIN pg_catalog.pg_class t ON t.oid = c.conrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace \
         JOIN pg_catalog.pg_class fc ON fc.oid = c.confrelid \
         JOIN pg_catalog.pg_namespace fn ON fn.oid = fc.relnamespace \
         CROSS JOIN LATERAL unnest(c.conkey, c.confkey) WITH ORDINALITY AS k(attnum, fattnum, position) \
         JOIN pg_catalog.pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum \
         JOIN pg_catalog.pg_attribute fa ON fa.attrelid = c.confrelid AND fa.attnum = k.fattnum \
         WHERE c.contype = 'f' AND n.nspname = @p0 AND t.relname = @p1 \
         ORDER BY c.conname, k.position",
        &[schema, name],
    )?;
    Ok((!rows.is_empty()).then(|| {
        detail_table(
            "Detail_ForeignKeys",
            &[
                "Detail_Column",
                "Detail_ReferencedTable",
                "Detail_ReferencedColumn",
                "Detail_OnUpdate",
                "Detail_OnDelete",
            ],
            texts(&rows, 5),
        )
    }))
}

/// Reads a routine's signature from the information schema, by its specific name: PostgreSQL
/// allows two functions to share a name and tells them apart only by that.
pub fn read_information_schema_routine(
    conn: &mut dyn DriverConnection,
    node: &MetadataNode,
) -> GgsResult<Option<RoutineDefinition>> {
    let schema = node.schema_name.clone().unwrap_or_default();
    // `data_type` says only USER-DEFINED or ARRAY for enums, composites and arrays.
    let return_type = postgresql_type_expression(TypeSource::RoutineReturn);
    let parameter_type = postgresql_type_expression(TypeSource::Parameter);
    // One overload, by its specific name (`name_oid`): the oid is on nodes the tree made, and
    // otherwise found from the identity arguments the annotation shows. Without either, the
    // overload with the lowest oid stands for the name: the parameters of several overloads
    // are never merged into one list.
    let arguments = node
        .annotation
        .as_deref()
        .and_then(|a| a.strip_prefix('('))
        .and_then(|a| a.strip_suffix(')'));
    let oid = match (
        node.attributes.get("oid").filter(|o| !o.is_empty()),
        arguments,
    ) {
        (Some(oid), _) => Some(oid.clone()),
        (None, Some(arguments)) => query(
            conn,
            "SELECT p.oid::text FROM pg_catalog.pg_proc p \
             JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname = @p0 AND p.proname = @p1 \
               AND pg_catalog.pg_get_function_identity_arguments(p.oid) = @p2",
            &[&schema, &node.name, arguments],
        )?
        .first()
        .map(|r| r.text(0)),
        (None, None) => query(
            conn,
            "SELECT p.oid::text FROM pg_catalog.pg_proc p \
             JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname = @p0 AND p.proname = @p1 ORDER BY p.oid LIMIT 1",
            &[&schema, &node.name],
        )?
        .first()
        .map(|r| r.text(0)),
    };
    let Some(oid) = oid else {
        return Ok(None);
    };
    let specific = format!("{}_{oid}", node.name);
    let routines = query(
        conn,
        &format!(
            "SELECT routine_type, {return_type} FROM information_schema.routines \
             WHERE specific_schema = @p0 AND specific_name = @p1"
        ),
        &[&schema, &specific],
    )?;
    let Some(first) = routines.first() else {
        return Ok(None);
    };
    let parameters = query(
        conn,
        &format!(
            "SELECT parameter_name, {parameter_type}, parameter_mode, ordinal_position \
             FROM information_schema.parameters \
             WHERE specific_schema = @p0 AND specific_name = @p1 ORDER BY ordinal_position"
        ),
        &[&schema, &specific],
    )?;
    Ok(Some(routine_from_rows(node, schema, first, &parameters)))
}

fn routine_from_rows(
    node: &MetadataNode,
    schema: String,
    first: &Row,
    parameters: &[Row],
) -> RoutineDefinition {
    RoutineDefinition {
        name: node.name.clone(),
        schema_name: (!schema.is_empty()).then_some(schema),
        is_function: !first.text(0).eq_ignore_ascii_case("PROCEDURE"),
        return_type_name: first.opt_text(1),
        parameters: parameters
            .iter()
            .map(|row| {
                let position = row.int(3).unwrap_or(0).max(0) as usize;
                RoutineParameter {
                    name: row.text(0),
                    type_name: row.text(1),
                    direction: direction_of(row.opt_text(2).as_deref(), position as i64),
                    position,
                }
            })
            .collect(),
    }
}

/// The table as the designer edits it, read from the catalogue: `format_type` spells each type
/// exactly as the engine accepts it back, which the information schema splits across columns.
pub fn read_table_definition(
    conn: &mut dyn DriverConnection,
    schema: &str,
    name: &str,
) -> GgsResult<Option<TableDefinition>> {
    let version = server_version(conn)?;
    let sql = gate_columns(
        "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
                CASE WHEN a.attgenerated = '' THEN pg_catalog.pg_get_expr(d.adbin, d.adrelid) END, \
                k.position, a.attidentity::text, \
                CASE WHEN a.attgenerated = 's' THEN pg_catalog.pg_get_expr(d.adbin, d.adrelid) END, \
                seq.seqstart, seq.seqincrement, seq.seqrelid IS NOT NULL AND a.attidentity = '', \
                pg_catalog.col_description(a.attrelid, a.attnum), \
                CASE WHEN a.attcollation <> ty.typcollation THEN \
                  CASE WHEN cn.nspname IN ('pg_catalog', 'public') THEN co.collname \
                  ELSE '\"' || replace(cn.nspname, '\"', '\"\"') || '\".\"' \
                       || replace(co.collname, '\"', '\"\"') || '\"' END END \
         FROM pg_catalog.pg_attribute a \
         JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_catalog.pg_type ty ON ty.oid = a.atttypid \
         LEFT JOIN pg_catalog.pg_collation co ON co.oid = a.attcollation \
         LEFT JOIN pg_catalog.pg_namespace cn ON cn.oid = co.collnamespace \
         LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
         LEFT JOIN ( \
             SELECT u.attnum, u.position, p.conrelid FROM pg_catalog.pg_constraint p \
             CROSS JOIN LATERAL unnest(p.conkey) WITH ORDINALITY AS u(attnum, position) \
             WHERE p.contype = 'p') k ON k.conrelid = a.attrelid AND k.attnum = a.attnum \
         LEFT JOIN LATERAL ( \
             SELECT dep.objid AS seqrelid, s.seqstart, s.seqincrement FROM pg_catalog.pg_depend dep \
             JOIN pg_catalog.pg_sequence s ON s.seqrelid = dep.objid \
             WHERE dep.refobjid = a.attrelid AND dep.refobjsubid = a.attnum \
               AND dep.classid = 'pg_catalog.pg_class'::regclass AND dep.deptype IN ('a', 'i') \
             LIMIT 1) seq ON true \
         WHERE n.nspname = @p0 AND c.relname = @p1 AND a.attnum > 0 AND NOT a.attisdropped \
         ORDER BY a.attnum",
        version,
    );
    let rows = query(conn, &sql, &[schema, name])?;
    if rows.is_empty() {
        return Ok(None);
    }
    let columns = rows.iter().map(column_from_row).collect();
    Ok(Some(TableDefinition {
        storage: Default::default(),
        triggers: Vec::new(),
        dependents: Default::default(),
        name: name.to_string(),
        schema_name: Some(schema.to_string()),
        columns,
        indexes: read_indexes(conn, schema, name)?,
        foreign_keys: read_foreign_keys(conn, schema, name)?,
        constraints: read_constraints(conn, schema, name)?,
    }))
}

/// The CHECK and UNIQUE constraints of a table, the check as `pg_get_constraintdef` writes it.
fn read_constraints(
    conn: &mut dyn DriverConnection,
    schema: &str,
    name: &str,
) -> GgsResult<Vec<gogosql_abstractions::TableConstraintDefinition>> {
    use gogosql_abstractions::TableConstraintDefinition;
    let rows = query(
        conn,
        "SELECT con.conname, con.contype::text, pg_catalog.pg_get_constraintdef(con.oid), \
                (SELECT string_agg(a.attname, chr(31) ORDER BY k.ord) \
                 FROM unnest(con.conkey) WITH ORDINALITY AS k(attnum, ord) \
                 JOIN pg_catalog.pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.attnum) \
         FROM pg_catalog.pg_constraint con \
         JOIN pg_catalog.pg_class c ON c.oid = con.conrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = @p0 AND c.relname = @p1 AND con.contype IN ('c', 'u') \
         ORDER BY con.conname",
        &[schema, name],
    )?;
    Ok(rows
        .iter()
        .map(|r| {
            if r.text(1) == "c" {
                TableConstraintDefinition::check(r.text(0), r.text(2))
            } else {
                TableConstraintDefinition::unique(
                    r.text(0),
                    r.text(3).split('\u{1f}').map(str::to_string).collect(),
                )
            }
        })
        .collect())
}

/// One designer column from a catalogue row (see [`read_table_definition`] for the shape).
pub fn column_from_row(row: &Row) -> ColumnDefinition {
    let ty = row.text(1);
    let default_expression = row.opt_text(3);
    let identity = row.text(5);
    let computed = row.opt_text(6);
    let is_serial = row.flag(9)
        && default_expression
            .as_deref()
            .is_some_and(|d| d.starts_with("nextval("));
    // A serial column's default names a sequence the table owns and drops with it: scripted as
    // DEFAULT nextval('t_id_seq') the table could not be created again from its own script,
    // since the sequence was gone. It is scripted as serial.
    let serial_type = if is_serial {
        match ty.as_str() {
            "integer" => Some("serial"),
            "bigint" => Some("bigserial"),
            "smallint" => Some("smallserial"),
            _ => None,
        }
    } else {
        None
    };
    let mut column =
        ColumnDefinition::new(row.text(0), serial_type.map_or(ty.clone(), str::to_string));
    column.original_name = Some(column.name.clone());
    column.is_nullable = row.flag(2);
    // A generated column's expression lives in pg_attrdef too, but it is not a default: scripted
    // as DEFAULT (a * 2) it was refused, since a default cannot name a column.
    column.default_expression = if serial_type.is_none() {
        default_expression
    } else {
        None
    };
    column.is_computed_stored = computed.is_some();
    column.computed_expression = computed;
    column.identity = matches!(identity.as_str(), "a" | "d").then(|| ColumnIdentity {
        always: identity == "a",
        seed: row.int(7).map(i128::from),
        increment: row.int(8).map(i128::from),
    });
    // The key's own order, not the columns': PRIMARY KEY (b, a) is not (a, b).
    column.is_primary_key = !row.is_null(4);
    column.key_ordinal = row.int(4).map(|p| p as u32);
    column.comment = row.opt_text(10).filter(|c| !c.trim().is_empty());
    // Only a collation other than the type's own: the rest follow the database.
    column.collation = row.opt_text(11).filter(|c| !c.trim().is_empty());
    column
}

fn action_letter(letter: &str) -> ForeignKeyAction {
    match letter {
        "c" => ForeignKeyAction::Cascade,
        "n" => ForeignKeyAction::SetNull,
        "d" => ForeignKeyAction::SetDefault,
        "r" => ForeignKeyAction::Restrict,
        _ => ForeignKeyAction::NoAction,
    }
}

fn read_foreign_keys(
    conn: &mut dyn DriverConnection,
    schema: &str,
    name: &str,
) -> GgsResult<Vec<ForeignKeyDefinition>> {
    // conkey and confkey are walked together: they pair this table's columns with the ones
    // they point at, and reading them apart pairs them wrongly.
    let rows = query(
        conn,
        "SELECT con.conname, att.attname, rn.nspname, rc.relname, ratt.attname, con.confdeltype, con.confupdtype, \
         con.condeferrable, con.condeferred, con.confmatchtype \
         FROM pg_catalog.pg_constraint con \
         JOIN pg_catalog.pg_class c ON c.oid = con.conrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_catalog.pg_class rc ON rc.oid = con.confrelid \
         JOIN pg_catalog.pg_namespace rn ON rn.oid = rc.relnamespace \
         CROSS JOIN LATERAL unnest(con.conkey, con.confkey) WITH ORDINALITY AS k(attnum, rattnum, ord) \
         JOIN pg_catalog.pg_attribute att ON att.attrelid = c.oid AND att.attnum = k.attnum \
         JOIN pg_catalog.pg_attribute ratt ON ratt.attrelid = rc.oid AND ratt.attnum = k.rattnum \
         WHERE n.nspname = @p0 AND c.relname = @p1 AND con.contype = 'f' \
         ORDER BY con.conname, k.ord",
        &[schema, name],
    )?;
    Ok(group_foreign_keys(rows.iter().map(|r| ForeignKeyRow {
        name: r.text(0),
        column: r.text(1),
        referenced_schema: r.opt_text(2),
        referenced_table: r.text(3),
        referenced_column: r.text(4),
        on_delete: action_letter(&r.text(5)),
        on_update: action_letter(&r.text(6)),
        deferral: gogosql_abstractions::ForeignKeyDeferral::from_flags(
            gogosql_data::jobs::is_true(&r.text(7)),
            gogosql_data::jobs::is_true(&r.text(8)),
        ),
        match_kind: gogosql_abstractions::ForeignKeyMatch::parse(&r.text(9)),
    })))
}

/// The table's indexes as the designer edits them. The index behind a constraint is left out (it
/// goes with the constraint, and DROP INDEX on it is refused). Expression parts are read with the
/// text `pg_get_indexdef` gives them, and columns past the key as `INCLUDE`. An index the
/// designer cannot write back exactly (another access method than btree, a WHERE condition, a
/// NULLS ordering other than the default, a non-default operator class or collation) is kept
/// with a `read_only_reason`: shown, never recreated as something narrower than it is.
fn read_indexes(
    conn: &mut dyn DriverConnection,
    schema: &str,
    name: &str,
) -> GgsResult<Vec<IndexDefinition>> {
    // indnkeyatts (the key part, before INCLUDE) arrived in PostgreSQL 11.
    let key_count = if server_version(conn)? >= 110_000 {
        "i.indnkeyatts"
    } else {
        "i.indnatts"
    };
    let sql = format!(
        "SELECT ic.relname, i.indisunique, k.ord, a.attname, \
                pg_catalog.pg_get_indexdef(i.indexrelid, k.ord::int, true), \
                i.indoption[k.ord - 1], am.amname, {key_count}, i.indpred IS NOT NULL, \
                COALESCE((SELECT oc.opcdefault FROM pg_catalog.pg_opclass oc \
                          WHERE oc.oid = i.indclass[k.ord - 1]), true) \
                AND COALESCE(i.indcollation[k.ord - 1] IN (0, a.attcollation), true) \
         FROM pg_catalog.pg_index i \
         JOIN pg_catalog.pg_class c ON c.oid = i.indrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid \
         JOIN pg_catalog.pg_am am ON am.oid = ic.relam \
         CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord) \
         LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum \
         WHERE n.nspname = @p0 AND c.relname = @p1 AND NOT i.indisprimary \
           AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint con WHERE con.conindid = i.indexrelid) \
         ORDER BY ic.relname, k.ord"
    );
    let rows = query(conn, &sql, &[schema, name])?;
    Ok(indexes_from_rows(&rows))
}

/// The reason an index read from the catalogue is kept as it is.
pub const INDEX_KEPT_AS_IS: &str = "Ddl_IndexKeptAsIs";

/// Builds the indexes from [`read_indexes`]' rows (one per index part, in order): name, unique,
/// position, column name (NULL for an expression), the part's text, `indoption`, access method,
/// key part count, partial, default operator class and collation.
pub fn indexes_from_rows(rows: &[Row]) -> Vec<IndexDefinition> {
    let mut indexes: Vec<IndexDefinition> = Vec::new();
    for row in rows {
        let index_name = row.text(0);
        let position = row.int(2).unwrap_or(0);
        let option = row.int(5).unwrap_or(0);
        let (descending, nulls_first) = (option & 1 != 0, option & 2 != 0);
        let is_key = position <= row.int(7).unwrap_or(i64::MAX);
        let exact = row.text(6) == "btree"
            && !row.flag(8)
            && (!is_key || (descending == nulls_first && row.flag(9)));
        let index = match indexes.iter_mut().position(|i| i.name == index_name) {
            Some(at) => &mut indexes[at],
            None => {
                indexes.push(IndexDefinition {
                    // Loaded from the table, so editing the name is a rename.
                    original_name: Some(index_name.clone()),
                    name: index_name,
                    is_unique: row.flag(1),
                    ..Default::default()
                });
                let last = indexes.len() - 1;
                &mut indexes[last]
            }
        };
        if !exact {
            index.read_only_reason = Some(INDEX_KEPT_AS_IS.into());
        }
        let column = row.opt_text(3);
        if !is_key {
            index
                .included_columns
                .push(column.unwrap_or_else(|| row.text(4)));
            continue;
        }
        index.columns.push(match column {
            Some(name) => gogosql_abstractions::IndexColumn {
                name,
                is_descending: descending,
                ..Default::default()
            },
            None => {
                let expression = row.text(4);
                gogosql_abstractions::IndexColumn {
                    name: expression.clone(),
                    is_descending: descending,
                    expression: Some(expression),
                    ..Default::default()
                }
            }
        });
    }
    indexes
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{RoutineParameterDirection, Value};

    fn index_row(parts: (&str, i64, Option<&str>, &str, i64, &str, i64, bool, bool)) -> Row {
        let (name, ord, column, text, option, method, keys, partial, plain) = parts;
        Row(vec![
            Value::Text(name.into()),
            Value::Bool(false),
            Value::Int(ord),
            column.map_or(Value::Null, |c| Value::Text(c.into())),
            Value::Text(text.into()),
            Value::Int(option),
            Value::Text(method.into()),
            Value::Int(keys),
            Value::Bool(partial),
            Value::Bool(plain),
        ])
    }

    #[test]
    fn indexes_keep_expressions_include_and_what_cannot_be_written() {
        let rows = [
            index_row(("ix_a", 1, None, "lower(email)", 0, "btree", 1, false, true)),
            index_row(("ix_a", 2, Some("id"), "id", 0, "btree", 1, false, true)),
            index_row(("ix_desc", 1, Some("a"), "a", 3, "btree", 1, false, true)),
            index_row(("ix_gin", 1, Some("doc"), "doc", 0, "gin", 1, false, true)),
            index_row(("ix_part", 1, Some("a"), "a", 0, "btree", 1, true, true)),
            index_row(("ix_nulls", 1, Some("a"), "a", 2, "btree", 1, false, true)),
            index_row(("ix_ops", 1, Some("a"), "a", 0, "btree", 1, false, false)),
        ];
        let indexes = indexes_from_rows(&rows);
        let a = &indexes[0];
        assert_eq!(a.columns[0].expression.as_deref(), Some("lower(email)"));
        assert_eq!(a.included_columns, vec!["id".to_string()]);
        assert!(a.read_only_reason.is_none());
        // DESC NULLS FIRST is DESC's default.
        assert!(indexes[1].columns[0].is_descending && indexes[1].read_only_reason.is_none());
        for kept in &indexes[2..] {
            assert_eq!(
                kept.read_only_reason.as_deref(),
                Some(INDEX_KEPT_AS_IS),
                "{}",
                kept.name
            );
        }
    }

    #[test]
    fn a_serial_column_is_scripted_as_serial_without_its_default() {
        let row = Row(vec![
            Value::Text("id".into()),
            Value::Text("integer".into()),
            Value::Bool(false),
            Value::Text("nextval('t_id_seq'::regclass)".into()),
            Value::Int(1),
            Value::Text(String::new()),
            Value::Null,
            Value::Int(1),
            Value::Int(1),
            Value::Bool(true),
        ]);
        let column = column_from_row(&row);
        assert_eq!(column.type_name, "serial");
        assert_eq!(column.default_expression, None);
        assert!(column.is_primary_key);
        assert_eq!(column.key_ordinal, Some(1));
        assert!(column.identity.is_none());
    }

    #[test]
    fn an_identity_and_a_generated_column_keep_what_they_are() {
        let identity = Row(vec![
            Value::Text("id".into()),
            Value::Text("bigint".into()),
            Value::Bool(false),
            Value::Null,
            Value::Null,
            Value::Text("a".into()),
            Value::Null,
            Value::Int(10),
            Value::Int(5),
            Value::Bool(false),
        ]);
        let column = column_from_row(&identity);
        assert_eq!(
            column.identity,
            Some(ColumnIdentity {
                always: true,
                seed: Some(10),
                increment: Some(5)
            })
        );
        assert_eq!(column.type_name, "bigint");

        let generated = Row(vec![
            Value::Text("twice".into()),
            Value::Text("integer".into()),
            Value::Bool(true),
            Value::Null,
            Value::Null,
            Value::Text(String::new()),
            Value::Text("(a * 2)".into()),
            Value::Null,
            Value::Null,
            Value::Bool(false),
        ]);
        let column = column_from_row(&generated);
        assert_eq!(column.computed_expression.as_deref(), Some("(a * 2)"));
        assert!(column.is_computed_stored);
        assert_eq!(column.default_expression, None);
    }

    #[test]
    fn a_column_collation_is_read_when_it_is_its_own() {
        let mut cells = vec![
            Value::Text("name".into()),
            Value::Text("text".into()),
            Value::Bool(true),
            Value::Null,
            Value::Null,
            Value::Text(String::new()),
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Bool(false),
            Value::Null,
            Value::Text("C".into()),
        ];
        assert_eq!(
            column_from_row(&Row(cells.clone())).collation.as_deref(),
            Some("C")
        );
        cells[11] = Value::Null;
        assert_eq!(column_from_row(&Row(cells)).collation, None);
    }

    #[test]
    fn information_schema_directions() {
        assert_eq!(direction_of(None, 0), RoutineParameterDirection::Return);
        assert_eq!(direction_of(Some("IN"), 1), RoutineParameterDirection::In);
        assert_eq!(direction_of(Some("OUT"), 2), RoutineParameterDirection::Out);
        assert_eq!(
            direction_of(Some("INOUT"), 3),
            RoutineParameterDirection::InOut
        );
    }
}
