//! Reads the PostgreSQL catalogue from the system
//! catalogues. The tree is schema first, matching how PostgreSQL users think about a database.
//!
//! Strategy: one engine's way of reading its catalogue; caching lives in the session.

use crate::util::{Row, query};
use gogosql_abstractions::{
    ColumnDefinition, ColumnIdentity, ConnectionDescriptor, DetailProperty, DetailTable,
    ForeignKeyAction, ForeignKeyDefinition, GgsResult, IndexColumn, IndexDefinition, MetadataNode,
    MetadataNodeKind, ObjectDetail, RoutineDefinition, RoutineParameter, TableDefinition,
};
use gogosql_data::information_schema::{TypeSource, direction_of, postgresql_type_expression};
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

/// The server's `server_version_num` (e.g. 160002); 0 when it cannot be read, which the gates
/// below treat as "old", keeping to columns every version has. A [`PgConnection`] answers from
/// its cache, so the gates cost no round trip after the first.
///
/// [`PgConnection`]: crate::driver::PgConnection
pub fn server_version(conn: &mut dyn DriverConnection) -> i32 {
    if let Some(pg) = conn
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<crate::driver::PgConnection>())
    {
        return pg.server_version_num();
    }
    query(conn, "SELECT current_setting('server_version_num')", &[])
        .ok()
        .and_then(|rows| rows.first().and_then(|r| r.text(0).trim().parse().ok()))
        .unwrap_or(0)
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

impl CatalogReader for PostgreSqlCatalog {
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
    let sql = if server_version(conn) >= 110_000 {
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
    // One overload, by its specific name (`name_oid`); the oid is on nodes the tree made, and
    // otherwise found from the identity arguments the annotation shows.
    let oid = match node.attributes.get("oid").filter(|o| !o.is_empty()) {
        Some(oid) => Some(oid.clone()),
        None => match node
            .annotation
            .as_deref()
            .and_then(|a| a.strip_prefix('('))
            .and_then(|a| a.strip_suffix(')'))
        {
            Some(arguments) => query(
                conn,
                "SELECT p.oid::text FROM pg_catalog.pg_proc p \
                 JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
                 WHERE n.nspname = @p0 AND p.proname = @p1 \
                   AND pg_catalog.pg_get_function_identity_arguments(p.oid) = @p2",
                &[&schema, &node.name, arguments],
            )?
            .first()
            .map(|r| r.text(0)),
            None => None,
        },
    };
    if let Some(oid) = oid {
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
        return Ok(Some(routine_from_rows(node, schema, first, &parameters)));
    }
    let routines = query(
        conn,
        &format!(
            "SELECT routine_type, {return_type} FROM information_schema.routines \
             WHERE routine_schema = @p0 AND routine_name = @p1"
        ),
        &[&schema, &node.name],
    )?;
    let Some(first) = routines.first() else {
        return Ok(None);
    };
    let parameters = query(
        conn,
        &format!(
            "SELECT parameter_name, {parameter_type}, parameter_mode, ordinal_position \
             FROM information_schema.parameters \
             WHERE specific_schema = @p0 AND specific_name IN ( \
                 SELECT specific_name FROM information_schema.routines \
                 WHERE routine_schema = @p0 AND routine_name = @p1) \
             ORDER BY ordinal_position"
        ),
        &[&schema, &node.name],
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
    let version = server_version(conn);
    let sql = gate_columns(
        "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
                CASE WHEN a.attgenerated = '' THEN pg_catalog.pg_get_expr(d.adbin, d.adrelid) END, \
                k.position, a.attidentity::text, \
                CASE WHEN a.attgenerated = 's' THEN pg_catalog.pg_get_expr(d.adbin, d.adrelid) END, \
                seq.seqstart, seq.seqincrement, seq.seqrelid IS NOT NULL AND a.attidentity = '', \
                pg_catalog.col_description(a.attrelid, a.attnum) \
         FROM pg_catalog.pg_attribute a \
         JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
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
        seed: row.int(7),
        increment: row.int(8),
    });
    // The key's own order, not the columns': PRIMARY KEY (b, a) is not (a, b).
    column.is_primary_key = !row.is_null(4);
    column.key_ordinal = row.int(4).map(|p| p as u32);
    column.comment = row.opt_text(10).filter(|c| !c.trim().is_empty());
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
        "SELECT con.conname, att.attname, rn.nspname, rc.relname, ratt.attname, con.confdeltype, con.confupdtype \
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
    })))
}

/// The index behind a constraint is left out (it goes with the constraint, and DROP INDEX on it
/// is refused), and so is an index over an expression or part of the table, so the designer
/// cannot offer to recreate it as something narrower than it is.
fn read_indexes(
    conn: &mut dyn DriverConnection,
    schema: &str,
    name: &str,
) -> GgsResult<Vec<IndexDefinition>> {
    // An index with INCLUDE columns (PostgreSQL 11) is left out too: they follow the key
    // columns in indkey, and the designer would recreate them as key columns.
    let key_only = if server_version(conn) >= 110_000 {
        "AND i.indnkeyatts = i.indnatts "
    } else {
        ""
    };
    let sql = format!(
        "SELECT ic.relname, i.indisunique, a.attname, (i.indoption[k.ord - 1] & 1) = 1 \
         FROM pg_catalog.pg_index i \
         JOIN pg_catalog.pg_class c ON c.oid = i.indrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid \
         CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord) \
         JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum \
         WHERE n.nspname = @p0 AND c.relname = @p1 \
           AND NOT i.indisprimary AND i.indexprs IS NULL AND i.indpred IS NULL \
           AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint con WHERE con.conindid = i.indexrelid) \
         {key_only}ORDER BY ic.relname, k.ord"
    );
    let rows = query(conn, &sql, &[schema, name])?;
    Ok(group_indexes(
        rows.iter()
            .map(|r| (r.text(0), r.flag(1), r.text(2), r.flag(3))),
    ))
}

/// One column pair of a foreign key, as catalogues report them.
pub struct ForeignKeyRow {
    pub name: String,
    pub column: String,
    pub referenced_schema: Option<String>,
    pub referenced_table: String,
    pub referenced_column: String,
    pub on_delete: ForeignKeyAction,
    pub on_update: ForeignKeyAction,
}

/// One definition per key from rows ordered by key and column position.
pub fn group_foreign_keys(rows: impl Iterator<Item = ForeignKeyRow>) -> Vec<ForeignKeyDefinition> {
    let mut keys: Vec<ForeignKeyDefinition> = Vec::new();
    for row in rows {
        match keys.iter_mut().find(|k| k.name == row.name) {
            Some(key) => {
                key.columns.push(row.column);
                key.referenced_columns.push(row.referenced_column);
            }
            None => keys.push(ForeignKeyDefinition {
                original_name: Some(row.name.clone()),
                name: row.name,
                columns: vec![row.column],
                referenced_schema: row.referenced_schema,
                referenced_table: row.referenced_table,
                referenced_columns: vec![row.referenced_column],
                on_delete: row.on_delete,
                on_update: row.on_update,
            }),
        }
    }
    keys
}

/// One definition per index from `(index, unique, column, descending)` rows ordered by index
/// and column position.
pub fn group_indexes(
    rows: impl Iterator<Item = (String, bool, String, bool)>,
) -> Vec<IndexDefinition> {
    let mut indexes: Vec<IndexDefinition> = Vec::new();
    for (index, unique, column, descending) in rows {
        let entry = IndexColumn {
            name: column,
            is_descending: descending,
        };
        match indexes.iter_mut().find(|i| i.name == index) {
            Some(existing) => existing.columns.push(entry),
            None => indexes.push(IndexDefinition {
                // Loaded from the table, so editing the name is a rename rather than a drop of
                // the index and a new one beside it.
                original_name: Some(index.clone()),
                name: index,
                is_unique: unique,
                columns: vec![entry],
            }),
        }
    }
    indexes
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{RoutineParameterDirection, Value};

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
    fn composite_keys_and_indexes_are_grouped_in_order() {
        let keys = group_foreign_keys([("fk", "a", "x"), ("fk", "b", "y")].into_iter().map(
            |(n, c, r)| ForeignKeyRow {
                name: n.into(),
                column: c.into(),
                referenced_schema: Some("s".into()),
                referenced_table: "t".into(),
                referenced_column: r.into(),
                on_delete: ForeignKeyAction::Cascade,
                on_update: ForeignKeyAction::NoAction,
            },
        ));
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].columns, vec!["a", "b"]);
        assert_eq!(keys[0].referenced_columns, vec!["x", "y"]);

        let indexes = group_indexes(
            [
                ("i", true, "a", false),
                ("i", true, "b", true),
                ("j", false, "c", false),
            ]
            .into_iter()
            .map(|(i, u, c, d)| (i.to_string(), u, c.to_string(), d)),
        );
        assert_eq!(indexes.len(), 2);
        assert_eq!(indexes[0].columns.len(), 2);
        assert!(indexes[0].columns[1].is_descending);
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
