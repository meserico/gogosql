//! Reads the SQL Server catalogue. The shape comes from the information schema; what it
//! does not describe faithfully (foreign keys, indexes, identity and computed columns) is read
//! from SQL Server's own `sys` views; the definition of a view is read through
//! `OBJECT_DEFINITION`, which returns what the server actually stores rather than a
//! reconstruction.
//!
//! Strategy: one [`CatalogReader`] per engine; caching lives in the session.

use crate::util::{flag, int, text};
use gogosql_abstractions::{
    ColumnDefinition, ColumnIdentity, ConnectionDescriptor, DetailProperty, DetailTable,
    ForeignKeyAction, ForeignKeyDefinition, GgsResult, IndexColumn, IndexDefinition, MetadataNode,
    MetadataNodeKind, ObjectDetail, RoutineDefinition, RoutineParameter, RoutineParameterDirection,
    TableDefinition, Value,
};
use gogosql_data::{CatalogReader, DriverConnection};
use gogosql_sql::Dialect;

pub const SCHEMA_PREFIX: &str = "schema:";
pub const TABLES_SUFFIX: &str = "/tables";
pub const VIEWS_SUFFIX: &str = "/views";
pub const ROUTINES_SUFFIX: &str = "/routines";
pub const SEQUENCES_SUFFIX: &str = "/sequences";
pub const TRIGGERS_SUFFIX: &str = "/triggers";

/// The schemas that hold engine internals and are hidden from the tree.
pub const SYSTEM_SCHEMAS: &[&str] = &[
    "INFORMATION_SCHEMA",
    "sys",
    "db_owner",
    "db_accessadmin",
    "db_securityadmin",
    "db_ddladmin",
    "db_backupoperator",
    "db_datareader",
    "db_datawriter",
    "db_denydatareader",
    "db_denydatawriter",
    "guest",
];

#[derive(Debug, Default)]
pub struct SqlServerCatalog;

fn s(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn qualify(dialect: &dyn Dialect, schema: &str, name: &str) -> String {
    if schema.is_empty() {
        dialect.quote_identifier(name)
    } else {
        dialect.qualified_name(Some(schema), name)
    }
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

/// A row's column, `""` when absent.
fn col(row: &[Value], i: usize) -> String {
    text(row.get(i)).unwrap_or_default()
}

impl SqlServerCatalog {
    fn relations(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        parent: &MetadataNode,
        table_type: &str,
        kind: MetadataNodeKind,
    ) -> GgsResult<Vec<MetadataNode>> {
        let schema = parent.schema_name.clone().unwrap_or_default();
        let (_, rows) = conn.query(
            "SELECT table_name FROM information_schema.tables WHERE table_schema = @p0 AND table_type IN (@p1) ORDER BY table_name",
            &[("@p0".into(), s(&schema)), ("@p1".into(), s(table_type))],
        )?;
        Ok(rows
            .iter()
            .map(|row| {
                let name = col(row, 0);
                let mut node = MetadataNode::new(
                    MetadataNode::child_id(&parent.id, &name),
                    name.clone(),
                    kind,
                );
                node.parent_id = Some(parent.id.clone());
                node.schema_name = Some(schema.clone());
                node.qualified_name = Some(qualify(dialect, &schema, &name));
                node.has_children = true;
                node
            })
            .collect())
    }

    fn routines(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        parent: &MetadataNode,
    ) -> GgsResult<Vec<MetadataNode>> {
        let schema = parent.schema_name.clone().unwrap_or_default();
        let (_, rows) = conn.query(
            "SELECT routine_name, routine_type FROM information_schema.routines WHERE routine_schema = @p0 ORDER BY routine_name",
            &[("@p0".into(), s(&schema))],
        )?;
        Ok(rows
            .iter()
            .map(|row| {
                let name = col(row, 0);
                let kind = if col(row, 1).eq_ignore_ascii_case("PROCEDURE") {
                    MetadataNodeKind::Procedure
                } else {
                    MetadataNodeKind::Function
                };
                let mut node = MetadataNode::new(
                    MetadataNode::child_id(&parent.id, &name),
                    name.clone(),
                    kind,
                );
                node.parent_id = Some(parent.id.clone());
                node.schema_name = Some(schema.clone());
                node.qualified_name = Some(qualify(dialect, &schema, &name));
                node
            })
            .collect())
    }

    /// The DML triggers of the schema's tables and views; the annotation names the table.
    fn triggers(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        parent: &MetadataNode,
    ) -> GgsResult<Vec<MetadataNode>> {
        let schema = parent.schema_name.clone().unwrap_or_default();
        let (_, rows) = conn.query(
            "SELECT tr.name, o.name FROM sys.triggers tr \
             JOIN sys.objects o ON o.object_id = tr.parent_id \
             JOIN sys.schemas s ON s.schema_id = o.schema_id \
             WHERE tr.parent_class = 1 AND s.name = @p0 ORDER BY tr.name",
            &[("@p0".into(), s(&schema))],
        )?;
        Ok(rows
            .iter()
            .map(|row| {
                let (name, table) = (col(row, 0), col(row, 1));
                let mut node = MetadataNode::new(
                    MetadataNode::child_id(&parent.id, &name),
                    name.clone(),
                    MetadataNodeKind::Trigger,
                );
                node.parent_id = Some(parent.id.clone());
                node.schema_name = Some(schema.clone());
                node.qualified_name = Some(qualify(dialect, &schema, &name));
                node.annotation = Some(table.clone());
                node.attributes.insert("table".into(), table);
                node
            })
            .collect())
    }

    fn sequences(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        parent: &MetadataNode,
    ) -> GgsResult<Vec<MetadataNode>> {
        let schema = parent.schema_name.clone().unwrap_or_default();
        let (_, rows) = conn.query(
            "SELECT q.name FROM sys.sequences q JOIN sys.schemas s ON s.schema_id = q.schema_id WHERE s.name = @p0 ORDER BY q.name",
            &[("@p0".into(), s(&schema))],
        )?;
        Ok(rows
            .iter()
            .map(|row| {
                let name = col(row, 0);
                let mut node = MetadataNode::new(
                    MetadataNode::child_id(&parent.id, &name),
                    name.clone(),
                    MetadataNodeKind::Sequence,
                );
                node.parent_id = Some(parent.id.clone());
                node.schema_name = Some(schema.clone());
                node.qualified_name = Some(qualify(dialect, &schema, &name));
                node
            })
            .collect())
    }

    /// Name, type, nullability and default of every column, as the tree and the detail show them.
    fn columns(
        conn: &mut dyn DriverConnection,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<(String, String, bool, String)>> {
        let (_, rows) = conn.query(
            "SELECT column_name, data_type, is_nullable, column_default FROM information_schema.columns \
             WHERE table_schema = @p0 AND table_name = @p1 ORDER BY ordinal_position",
            &[("@p0".into(), s(schema)), ("@p1".into(), s(name))],
        )?;
        Ok(rows
            .iter()
            .map(|r| {
                (
                    col(r, 0),
                    col(r, 1),
                    col(r, 2).eq_ignore_ascii_case("YES"),
                    col(r, 3),
                )
            })
            .collect())
    }

    /// The columns in the shape the designer edits, with identity and computed columns told
    /// apart: without them a scripted CREATE TABLE declared an identity as a plain int, so the
    /// recreated table stopped generating keys.
    fn design_columns(
        conn: &mut dyn DriverConnection,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<ColumnDefinition>> {
        let args = [("@p0".to_string(), s(schema)), ("@p1".to_string(), s(name))];
        let (_, rows) = conn.query(
            "SELECT column_name, data_type, is_nullable, column_default, character_maximum_length, numeric_precision, \
             numeric_scale, datetime_precision FROM information_schema.columns \
             WHERE table_schema = @p0 AND table_name = @p1 ORDER BY ordinal_position",
            &args,
        )?;
        let mut columns: Vec<ColumnDefinition> = rows
            .iter()
            .map(|r| {
                let mut c = ColumnDefinition::new(col(r, 0), format_declared_type(r));
                c.original_name = Some(c.name.clone());
                c.is_nullable = col(r, 2).eq_ignore_ascii_case("YES");
                c.default_expression = text(r.get(3));
                c
            })
            .collect();

        let (_, generated) = conn.query(
            "SELECT c.name, CAST(ic.seed_value AS nvarchar(40)), CAST(ic.increment_value AS nvarchar(40)), \
             cc.definition, cc.is_persisted, CAST(ep.value AS nvarchar(4000)) \
             FROM sys.columns c \
             LEFT JOIN sys.identity_columns ic ON ic.object_id = c.object_id AND ic.column_id = c.column_id \
             LEFT JOIN sys.computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id \
             LEFT JOIN sys.extended_properties ep ON ep.class = 1 AND ep.major_id = c.object_id \
               AND ep.minor_id = c.column_id AND ep.name = 'MS_Description' \
             WHERE c.object_id = OBJECT_ID(QUOTENAME(@p0) + '.' + QUOTENAME(@p1)) \
               AND (ic.column_id IS NOT NULL OR cc.column_id IS NOT NULL OR ep.value IS NOT NULL)",
            &args,
        )?;
        for row in &generated {
            let column_name = col(row, 0);
            let Some(column) = columns
                .iter_mut()
                .find(|c| c.name.eq_ignore_ascii_case(&column_name))
            else {
                continue;
            };
            // The column's description, kept as the `MS_Description` extended property.
            column.comment = text(row.get(5)).filter(|c| !c.trim().is_empty());
            let seed = int(row.get(1));
            column.identity = seed.map(|seed| ColumnIdentity {
                always: true,
                seed: Some(seed),
                increment: int(row.get(2)),
            });
            let expression = text(row.get(3));
            column.is_computed_stored = flag(row.get(4));
            if expression.is_some() {
                column.default_expression = None;
            }
            column.computed_expression = expression;
        }
        Ok(columns)
    }

    fn primary_key(
        conn: &mut dyn DriverConnection,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<String>> {
        // In key order: the query sorts by ordinal_position, and that order is part of the key.
        conn.query_strings(
            "SELECT kcu.column_name FROM information_schema.table_constraints tc \
             JOIN information_schema.key_column_usage kcu \
               ON kcu.constraint_name = tc.constraint_name AND kcu.constraint_schema = tc.constraint_schema \
              AND kcu.table_schema = tc.table_schema AND kcu.table_name = tc.table_name \
             WHERE tc.constraint_type = 'PRIMARY KEY' AND tc.table_schema = @p0 AND tc.table_name = @p1 \
             ORDER BY kcu.ordinal_position",
            &[("@p0".into(), s(schema)), ("@p1".into(), s(name))],
        )
    }

    /// Foreign keys from SQL Server's own catalogue: its information schema reports neither the
    /// schema of the table pointed at nor the pairing of the columns, so a key over two columns
    /// came back paired the wrong way round.
    fn foreign_keys(
        conn: &mut dyn DriverConnection,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<ForeignKeyDefinition>> {
        let (_, rows) = conn.query(
            "SELECT fk.name, pc.name, rs.name, rt.name, rc.name, fk.delete_referential_action, fk.update_referential_action \
             FROM sys.foreign_keys fk \
             JOIN sys.foreign_key_columns fkc ON fkc.constraint_object_id = fk.object_id \
             JOIN sys.columns pc ON pc.object_id = fkc.parent_object_id AND pc.column_id = fkc.parent_column_id \
             JOIN sys.tables rt ON rt.object_id = fk.referenced_object_id \
             JOIN sys.schemas rs ON rs.schema_id = rt.schema_id \
             JOIN sys.columns rc ON rc.object_id = fkc.referenced_object_id AND rc.column_id = fkc.referenced_column_id \
             WHERE fk.parent_object_id = OBJECT_ID(QUOTENAME(@p0) + '.' + QUOTENAME(@p1)) \
             ORDER BY fk.name, fkc.constraint_column_id",
            &[("@p0".into(), s(schema)), ("@p1".into(), s(name))],
        )?;
        Ok(group_foreign_keys(rows.iter().map(|r| {
            (
                col(r, 0),
                col(r, 1),
                text(r.get(2)),
                col(r, 3),
                col(r, 4),
                action(int(r.get(5))),
                action(int(r.get(6))),
            )
        })))
    }

    /// Indexes from SQL Server's own catalogue. The index behind a primary key or a unique
    /// constraint is left out (it belongs to the constraint and is dropped with it); so are
    /// indexes with included columns or a filter, so one is not silently recreated without them.
    fn indexes(
        conn: &mut dyn DriverConnection,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<IndexDefinition>> {
        let (_, rows) = conn.query(
            "SELECT i.name, i.is_unique, c.name, ic.is_descending_key \
             FROM sys.indexes i \
             JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
             JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
             WHERE i.object_id = OBJECT_ID(QUOTENAME(@p0) + '.' + QUOTENAME(@p1)) \
               AND i.is_primary_key = 0 AND i.is_unique_constraint = 0 AND i.is_hypothetical = 0 \
               AND i.type IN (1, 2) AND i.has_filter = 0 AND ic.is_included_column = 0 AND i.name IS NOT NULL \
             ORDER BY i.name, ic.key_ordinal",
            &[("@p0".into(), s(schema)), ("@p1".into(), s(name))],
        )?;
        Ok(group_indexes(rows.iter().map(|r| {
            (col(r, 0), flag(r.get(1)), col(r, 2), flag(r.get(3)))
        })))
    }

    /// CHECK constraints from `sys.check_constraints`, UNIQUE ones from `sys.key_constraints`
    /// with their index's key columns in order.
    fn constraints(
        conn: &mut dyn DriverConnection,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<gogosql_abstractions::TableConstraintDefinition>> {
        use gogosql_abstractions::TableConstraintDefinition;
        let params = [("@p0".into(), s(schema)), ("@p1".into(), s(name))];
        let (_, checks) = conn.query(
            "SELECT cc.name, cc.definition FROM sys.check_constraints cc \
             WHERE cc.parent_object_id = OBJECT_ID(QUOTENAME(@p0) + '.' + QUOTENAME(@p1)) \
             ORDER BY cc.name",
            &params,
        )?;
        let mut out: Vec<TableConstraintDefinition> = checks
            .iter()
            .map(|r| TableConstraintDefinition::check(col(r, 0), col(r, 1)))
            .collect();
        let (_, uniques) = conn.query(
            "SELECT kc.name, c.name FROM sys.key_constraints kc \
             JOIN sys.index_columns ic ON ic.object_id = kc.parent_object_id AND ic.index_id = kc.unique_index_id \
             JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
             WHERE kc.type = 'UQ' AND ic.is_included_column = 0 \
               AND kc.parent_object_id = OBJECT_ID(QUOTENAME(@p0) + '.' + QUOTENAME(@p1)) \
             ORDER BY kc.name, ic.key_ordinal",
            &params,
        )?;
        for r in &uniques {
            let (constraint, column) = (col(r, 0), col(r, 1));
            match out.last_mut() {
                Some(last)
                    if last.kind == gogosql_abstractions::TableConstraintKind::Unique
                        && last.name == constraint =>
                {
                    last.columns.push(column)
                }
                _ => out.push(TableConstraintDefinition::unique(constraint, vec![column])),
            }
        }
        Ok(out)
    }

    fn foreign_key_table(
        conn: &mut dyn DriverConnection,
        schema: &str,
        name: &str,
    ) -> GgsResult<Option<DetailTable>> {
        // sys.foreign_key_columns records each referencing column together with the one it
        // points at; the information schema has no position_in_unique_constraint here.
        let (_, rows) = conn.query(
            "SELECT pc.name, rt.name, rc.name FROM sys.foreign_key_columns fkc \
             JOIN sys.tables t ON t.object_id = fkc.parent_object_id \
             JOIN sys.schemas sch ON sch.schema_id = t.schema_id \
             JOIN sys.columns pc ON pc.object_id = fkc.parent_object_id AND pc.column_id = fkc.parent_column_id \
             JOIN sys.tables rt ON rt.object_id = fkc.referenced_object_id \
             JOIN sys.columns rc ON rc.object_id = fkc.referenced_object_id AND rc.column_id = fkc.referenced_column_id \
             WHERE sch.name = @p0 AND t.name = @p1 \
             ORDER BY fkc.constraint_object_id, fkc.constraint_column_id",
            &[("@p0".into(), s(schema)), ("@p1".into(), s(name))],
        )?;
        if rows.is_empty() {
            return Ok(None);
        }
        Ok(Some(DetailTable {
            title_key: "Detail_ForeignKeys".into(),
            column_name_keys: vec![
                "Detail_Column".into(),
                "Detail_ReferencedTable".into(),
                "Detail_ReferencedColumn".into(),
            ],
            rows: rows
                .iter()
                .map(|r| vec![col(r, 0), col(r, 1), col(r, 2)])
                .collect(),
        }))
    }
}

/// Spells a declared type the way SQL Server accepts it back. The row carries data_type,
/// character_maximum_length, numeric_precision, numeric_scale and datetime_precision at ordinals
/// 1 and 4 to 7.
pub fn format_declared_type(row: &[Value]) -> String {
    let type_name = text(row.get(1)).unwrap_or_else(|| "nvarchar".into());
    let lower = type_name.to_ascii_lowercase();
    let length = int(row.get(4));

    // SQL Server reports an unbounded varchar, nvarchar or varbinary as length -1; its own word
    // for that is max.
    if matches!(lower.as_str(), "varchar" | "nvarchar" | "varbinary")
        && length.is_some_and(|l| l < 0)
    {
        return format!("{type_name}(max)");
    }
    // The fractional precision of these three is part of the type; without it a datetime2(3)
    // was scripted, and redesigned, as datetime2, which is datetime2(7).
    if matches!(lower.as_str(), "datetime2" | "time" | "datetimeoffset")
        && let Some(precision) = int(row.get(7))
    {
        return format!("{type_name}({precision})");
    }
    // The standard rules: a length only for the types that take one (SQL Server reports one for
    // xml, text and image too, which no engine accepts back), precision and scale for decimals.
    if type_name.contains('(') {
        return type_name;
    }
    let takes_length = lower.contains("char")
        || lower.contains("binary")
        || matches!(lower.as_str(), "bit varying" | "varbit");
    if takes_length && let Some(length) = length {
        return if length < 0 {
            type_name
        } else {
            format!("{type_name}({length})")
        };
    }
    if (lower.contains("decimal") || lower.contains("numeric"))
        && let Some(precision) = int(row.get(5))
    {
        return format!("{type_name}({precision},{})", int(row.get(6)).unwrap_or(0));
    }
    type_name
}

/// The number SQL Server records a referential action as.
pub fn action(code: Option<i64>) -> ForeignKeyAction {
    match code {
        Some(1) => ForeignKeyAction::Cascade,
        Some(2) => ForeignKeyAction::SetNull,
        Some(3) => ForeignKeyAction::SetDefault,
        _ => ForeignKeyAction::NoAction,
    }
}

type ForeignKeyRow = (
    String,
    String,
    Option<String>,
    String,
    String,
    ForeignKeyAction,
    ForeignKeyAction,
);

/// Groups one row per column into one key per constraint name, keeping the first-seen order.
pub fn group_foreign_keys(rows: impl Iterator<Item = ForeignKeyRow>) -> Vec<ForeignKeyDefinition> {
    let mut keys: Vec<ForeignKeyDefinition> = Vec::new();
    for (name, column, ref_schema, ref_table, ref_column, on_delete, on_update) in rows {
        match keys.iter_mut().find(|k| k.name == name) {
            Some(key) => {
                key.columns.push(column);
                key.referenced_columns.push(ref_column);
            }
            None => keys.push(ForeignKeyDefinition {
                original_name: Some(name.clone()),
                name,
                columns: vec![column],
                referenced_schema: ref_schema,
                referenced_table: ref_table,
                referenced_columns: vec![ref_column],
                on_delete,
                on_update,
            }),
        }
    }
    keys
}

/// Groups one row per column into one index per name.
pub fn group_indexes(
    rows: impl Iterator<Item = (String, bool, String, bool)>,
) -> Vec<IndexDefinition> {
    let mut indexes: Vec<IndexDefinition> = Vec::new();
    for (name, unique, column, descending) in rows {
        let column = IndexColumn {
            name: column,
            is_descending: descending,
        };
        match indexes.iter_mut().find(|i| i.name == name) {
            Some(index) => index.columns.push(column),
            None => indexes.push(IndexDefinition {
                // Loaded from the table, so editing the name is a rename rather than a drop of
                // the index and a new one beside it.
                original_name: Some(name.clone()),
                name,
                is_unique: unique,
                columns: vec![column],
            }),
        }
    }
    indexes
}

fn direction_of(mode: Option<&str>, position: i64) -> RoutineParameterDirection {
    match mode.map(str::to_ascii_uppercase).as_deref() {
        None if position == 0 => RoutineParameterDirection::Return,
        Some("OUT") => RoutineParameterDirection::Out,
        Some("INOUT") => RoutineParameterDirection::InOut,
        _ if position == 0 => RoutineParameterDirection::Return,
        _ => RoutineParameterDirection::In,
    }
}

impl CatalogReader for SqlServerCatalog {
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
            "SELECT TOP ({limit}) s.name, o.name,\n\
             CASE WHEN o.type = 'V' THEN 'V' WHEN o.type = 'P' THEN 'P' WHEN o.type = 'U' THEN 'T' ELSE 'F' END\n\
             FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id\n\
             WHERE o.type IN ('U', 'V', 'P', 'FN', 'IF', 'TF') AND o.is_ms_shipped = 0\n\
             AND LOWER(o.name) LIKE {p0} ESCAPE '!'\n\
             ORDER BY o.name",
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
        let schemas = conn.query_strings(
            "SELECT schema_name FROM information_schema.schemata ORDER BY schema_name",
            &[],
        )?;
        Ok(schemas
            .into_iter()
            .filter(|schema| {
                !SYSTEM_SCHEMAS
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(schema))
            })
            .map(|schema| {
                let mut node = MetadataNode::new(
                    format!("{SCHEMA_PREFIX}{schema}"),
                    schema.clone(),
                    MetadataNodeKind::Schema,
                );
                node.schema_name = Some(schema.clone());
                node.qualified_name = Some(dialect.quote_identifier(&schema));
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
            MetadataNodeKind::Folder if node.id.ends_with(TABLES_SUFFIX) => {
                self.relations(conn, dialect, node, "BASE TABLE", MetadataNodeKind::Table)
            }
            MetadataNodeKind::Folder if node.id.ends_with(TRIGGERS_SUFFIX) => {
                self.triggers(conn, dialect, node)
            }
            MetadataNodeKind::Folder if node.id.ends_with(VIEWS_SUFFIX) => {
                self.relations(conn, dialect, node, "VIEW", MetadataNodeKind::View)
            }
            MetadataNodeKind::Folder if node.id.ends_with(ROUTINES_SUFFIX) => {
                self.routines(conn, dialect, node)
            }
            MetadataNodeKind::Folder if node.id.ends_with(SEQUENCES_SUFFIX) => {
                self.sequences(conn, dialect, node)
            }
            MetadataNodeKind::Table | MetadataNodeKind::View => {
                let columns = Self::columns(
                    conn,
                    node.schema_name.as_deref().unwrap_or_default(),
                    &node.name,
                )?;
                Ok(columns
                    .into_iter()
                    .map(|(name, type_name, nullable, _)| {
                        let mut c = MetadataNode::new(
                            MetadataNode::child_id(&node.id, &format!("col:{name}")),
                            name,
                            MetadataNodeKind::Column,
                        );
                        c.parent_id = Some(node.id.clone());
                        c.schema_name = node.schema_name.clone();
                        c.annotation = Some(if nullable {
                            type_name
                        } else {
                            format!("{type_name} NOT NULL")
                        });
                        c
                    })
                    .collect())
            }
            _ => Ok(Vec::new()),
        }
    }

    fn detail(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<ObjectDetail>> {
        if !matches!(node.kind, MetadataNodeKind::Table | MetadataNodeKind::View) {
            return Ok(None);
        }
        let schema = node.schema_name.clone().unwrap_or_default();
        let columns = Self::columns(conn, &schema, &node.name)?;
        let mut tables = vec![DetailTable {
            title_key: "Detail_Columns".into(),
            column_name_keys: vec![
                "Detail_Column".into(),
                "Detail_Type".into(),
                "Detail_Nullable".into(),
                "Detail_Default".into(),
            ],
            rows: columns
                .into_iter()
                .map(|(n, t, nullable, d)| {
                    vec![n, t, if nullable { "YES" } else { "NO" }.to_string(), d]
                })
                .collect(),
        }];
        if let Some(keys) = Self::foreign_key_table(conn, &schema, &node.name)? {
            tables.push(keys);
        }
        // A view's definition as the server stores it.
        let source = if node.kind == MetadataNodeKind::View {
            let qualified = node.qualified_name.clone().unwrap_or_else(|| {
                qualify(
                    dialect,
                    if schema.is_empty() { "dbo" } else { &schema },
                    &node.name,
                )
            });
            conn.query_strings(
                "SELECT OBJECT_DEFINITION(OBJECT_ID(@p0))",
                &[("@p0".into(), s(&qualified))],
            )?
            .into_iter()
            .next()
        } else {
            None
        };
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
            source,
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
        let schema = node.schema_name.clone().unwrap_or_default();
        let args = [
            ("@p0".to_string(), s(&schema)),
            ("@p1".to_string(), s(&node.name)),
        ];
        let (_, routines) = conn.query(
            "SELECT routine_type, data_type FROM information_schema.routines WHERE routine_schema = @p0 AND routine_name = @p1",
            &args,
        )?;
        let Some(routine) = routines.first() else {
            return Ok(None);
        };
        let (_, parameters) = conn.query(
            "SELECT parameter_name, data_type, parameter_mode, ordinal_position FROM information_schema.parameters \
             WHERE specific_schema = @p0 AND specific_name IN ( \
               SELECT specific_name FROM information_schema.routines WHERE routine_schema = @p0 AND routine_name = @p1) \
             ORDER BY ordinal_position",
            &args,
        )?;
        Ok(Some(RoutineDefinition {
            name: node.name.clone(),
            schema_name: (!schema.is_empty()).then_some(schema),
            is_function: !col(routine, 0).eq_ignore_ascii_case("PROCEDURE"),
            return_type_name: text(routine.get(1)),
            parameters: parameters
                .iter()
                .map(|r| {
                    let position = int(r.get(3)).unwrap_or(0);
                    RoutineParameter {
                        name: col(r, 0),
                        type_name: col(r, 1),
                        direction: direction_of(text(r.get(2)).as_deref(), position),
                        position: usize::try_from(position).unwrap_or(0),
                    }
                })
                .collect(),
        }))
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
        let schema = node.schema_name.clone().unwrap_or_default();
        let mut columns = Self::design_columns(conn, &schema, &node.name)?;
        if columns.is_empty() {
            return Ok(None);
        }
        let key = Self::primary_key(conn, &schema, &node.name)?;
        for column in &mut columns {
            if let Some(position) = key
                .iter()
                .position(|k| k.eq_ignore_ascii_case(&column.name))
            {
                column.is_primary_key = true;
                column.key_ordinal = u32::try_from(position).ok();
            }
        }
        Ok(Some(TableDefinition {
            triggers: Vec::new(),
            dependents: Default::default(),
            name: node.name.clone(),
            schema_name: (!schema.is_empty()).then_some(schema.clone()),
            indexes: Self::indexes(conn, &schema, &node.name)?,
            foreign_keys: Self::foreign_keys(conn, &schema, &node.name)?,
            constraints: Self::constraints(conn, &schema, &node.name)?,
            columns,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        type_name: &str,
        length: Option<i64>,
        precision: Option<i64>,
        scale: Option<i64>,
        dt: Option<i64>,
    ) -> Vec<Value> {
        let v = |o: Option<i64>| o.map_or(Value::Null, Value::Int);
        vec![
            Value::Text("c".into()),
            Value::Text(type_name.into()),
            Value::Null,
            Value::Null,
            v(length),
            v(precision),
            v(scale),
            v(dt),
        ]
    }

    #[test]
    fn declared_types_are_spelled_as_sql_server_reads_them() {
        assert_eq!(
            format_declared_type(&row("nvarchar", Some(-1), None, None, None)),
            "nvarchar(max)"
        );
        assert_eq!(
            format_declared_type(&row("varchar", Some(50), None, None, None)),
            "varchar(50)"
        );
        assert_eq!(
            format_declared_type(&row("datetime2", None, None, None, Some(3))),
            "datetime2(3)"
        );
        assert_eq!(
            format_declared_type(&row("decimal", None, Some(18), Some(2), None)),
            "decimal(18,2)"
        );
        assert_eq!(
            format_declared_type(&row("xml", Some(-1), None, None, None)),
            "xml"
        );
        assert_eq!(
            format_declared_type(&row("int", None, Some(10), Some(0), None)),
            "int"
        );
    }

    #[test]
    fn foreign_key_rows_group_by_constraint() {
        let keys = group_foreign_keys(
            vec![
                (
                    "fk".to_string(),
                    "a".to_string(),
                    Some("dbo".to_string()),
                    "t".to_string(),
                    "x".to_string(),
                    action(Some(1)),
                    action(None),
                ),
                (
                    "fk".to_string(),
                    "b".to_string(),
                    Some("dbo".to_string()),
                    "t".to_string(),
                    "y".to_string(),
                    action(Some(1)),
                    action(None),
                ),
            ]
            .into_iter(),
        );
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].columns, vec!["a", "b"]);
        assert_eq!(keys[0].referenced_columns, vec!["x", "y"]);
        assert_eq!(keys[0].on_delete, ForeignKeyAction::Cascade);
    }

    #[test]
    fn a_return_value_is_position_zero() {
        assert_eq!(direction_of(None, 0), RoutineParameterDirection::Return);
        assert_eq!(direction_of(Some("OUT"), 0), RoutineParameterDirection::Out);
        assert_eq!(
            direction_of(Some("INOUT"), 2),
            RoutineParameterDirection::InOut
        );
        assert_eq!(direction_of(Some("IN"), 1), RoutineParameterDirection::In);
    }
}
