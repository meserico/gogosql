//! Reads the catalogue through ODBC's own catalogue functions.
//!
//! This is the lowest common denominator: the driver, not the engine, decides what is available,
//! so the tree is flat and carries only what `SQLTables` and `SQLColumns` report. A table's
//! design adds its key (`SQLPrimaryKeys`), indexes (`SQLStatistics`) and foreign keys
//! (`SQLForeignKeys`); CHECK constraints have no catalogue function, so none is listed. A native
//! provider always describes its engine better; this exists so that an engine with no native
//! provider is still usable.

use crate::driver::{OdbcConnection, map_error, primary_key_columns};
use gogosql_abstractions::{
    ColumnDefinition, ConnectionDescriptor, DetailProperty, DetailTable, ForeignKeyAction,
    ForeignKeyDefinition, GgsError, GgsResult, IndexColumn, IndexDefinition, MetadataNode,
    MetadataNodeKind, ObjectDetail, TableDefinition,
};
use gogosql_data::{CatalogReader, DriverConnection};
use gogosql_sql::Dialect;
use odbc_api::parameter::VarCharArray;

pub const TABLES_FOLDER_ID: &str = "folder:tables";
pub const VIEWS_FOLDER_ID: &str = "folder:views";

/// One column as `SQLColumns` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OdbcColumn {
    pub name: String,
    /// The type as it is declared: the driver's name with its length or precision.
    pub type_name: String,
    pub is_nullable: bool,
    pub default: Option<String>,
}

/// SQL type codes of `SQLColumns`' DATA_TYPE whose declaration carries a length.
const SIZED_TYPES: &[i16] = &[1, 12, -8, -9, -2, -3]; // CHAR, VARCHAR, WCHAR, WVARCHAR, BINARY, VARBINARY
/// DECIMAL and NUMERIC: a precision and a scale.
const SCALED_TYPES: &[i16] = &[2, 3];

/// The declared type of a column from what `SQLColumns` reports: `varchar(50)`,
/// `numeric(10, 2)`, `int4`. A name that already carries its size is kept as it is.
pub fn declared_type(
    type_name: &str,
    data_type: i16,
    size: Option<i32>,
    digits: Option<i16>,
) -> String {
    if type_name.contains('(') {
        return type_name.to_string();
    }
    match (size, digits) {
        (Some(size), _) if size > 0 && SIZED_TYPES.contains(&data_type) => {
            format!("{type_name}({size})")
        }
        (Some(size), Some(digits)) if size > 0 && SCALED_TYPES.contains(&data_type) => {
            format!("{type_name}({size}, {digits})")
        }
        _ => type_name.to_string(),
    }
}

/// `SQLForeignKeys`' UPDATE_RULE / DELETE_RULE codes as actions.
pub fn foreign_key_action(rule: Option<i16>) -> ForeignKeyAction {
    match rule {
        Some(0) => ForeignKeyAction::Cascade,
        Some(1) => ForeignKeyAction::Restrict,
        Some(2) => ForeignKeyAction::SetNull,
        Some(4) => ForeignKeyAction::SetDefault,
        _ => ForeignKeyAction::NoAction,
    }
}

/// Strategy: the catalogue of an engine reached through ODBC.
#[derive(Default)]
pub struct OdbcCatalogReader;

/// The ODBC adapter behind a connection; the catalogue functions are not reachable through SQL.
fn native(conn: &mut dyn DriverConnection) -> GgsResult<&mut OdbcConnection> {
    conn.as_any_mut()
        .and_then(|any| any.downcast_mut::<OdbcConnection>())
        .ok_or_else(|| GgsError::other("The ODBC catalogue needs an ODBC connection."))
}

fn text<const N: usize>(field: &VarCharArray<N>) -> String {
    field
        .as_str()
        .ok()
        .flatten()
        .unwrap_or_default()
        .to_string()
}

/// The catalogue to look in. `odbc-api` takes no NULL for these arguments, and an empty catalogue
/// means "objects with no catalogue" to drivers that have catalogues (SQL Server listed nothing),
/// so the connection's current one is named. Drivers without catalogues report it empty and
/// ignore the argument. Schema and table use `%`, which matches everything, for the same reason.
fn current_catalog(odbc: &OdbcConnection) -> String {
    odbc.native().current_catalog().unwrap_or_default()
}

impl OdbcCatalogReader {
    fn load_relations(
        conn: &mut dyn DriverConnection,
        parent: &MetadataNode,
        table_type: &str,
        kind: MetadataNodeKind,
        dialect: &dyn Dialect,
    ) -> GgsResult<Vec<MetadataNode>> {
        let odbc = native(conn)?;
        let catalog = current_catalog(odbc);
        let mut rows = Vec::new();
        // Every table is listed and filtered here: drivers disagree on whether the
        // type filter must be quoted, and an empty answer is worse than a longer one.
        for row in odbc
            .native()
            .tables(&catalog, "%", "%", "")
            .map_err(map_error)?
        {
            let row = row.map_err(map_error)?;
            if text(&row.table_type).eq_ignore_ascii_case(table_type) {
                rows.push((text(&row.schema), text(&row.table)));
            }
        }
        let mut nodes: Vec<MetadataNode> = rows
            .into_iter()
            .filter(|(_, name)| !name.is_empty())
            .map(|(owner, name)| relation_node(dialect, parent, &owner, &name, kind))
            .collect();
        nodes.sort_by_key(|n| n.name.to_lowercase());
        Ok(nodes)
    }

    /// The columns of one table, in their declared order.
    pub fn read_columns(
        conn: &mut dyn DriverConnection,
        node: &MetadataNode,
    ) -> GgsResult<Vec<OdbcColumn>> {
        let odbc = native(conn)?;
        let schema = node.schema_name.clone().unwrap_or_default();
        let catalog = current_catalog(odbc);
        let schema_pattern = if schema.is_empty() {
            "%"
        } else {
            schema.as_str()
        };
        let mut columns = Vec::new();
        for row in odbc
            .native()
            .columns(&catalog, schema_pattern, &node.name, "%")
            .map_err(map_error)?
        {
            let row = row.map_err(map_error)?;
            let name = text(&row.column_name);
            if name.is_empty() {
                continue;
            }
            // The arguments are search patterns, where an underscore stands for any character:
            // the columns of order_item also listed those of orderXitem, and of a same-named table
            // in another schema. Only the table asked for is kept.
            if text(&row.table) != node.name || (!schema.is_empty() && text(&row.schema) != schema)
            {
                continue;
            }
            let default = text(&row.column_default);
            columns.push((
                row.ordinal_position,
                OdbcColumn {
                    name,
                    type_name: declared_type(
                        &text(&row.type_name),
                        row.data_type,
                        row.column_size.into_opt(),
                        row.decimal_digits.into_opt(),
                    ),
                    is_nullable: text(&row.is_nullable).eq_ignore_ascii_case("YES"),
                    default: (!default.is_empty()).then_some(default),
                },
            ));
        }
        columns.sort_by_key(|(ordinal, _)| *ordinal);
        Ok(columns.into_iter().map(|(_, c)| c).collect())
    }
}

/// The design of one table from the catalogue functions: columns, key, indexes (the key's
/// own left out) and foreign keys.
pub fn read_table_definition(
    conn: &mut dyn DriverConnection,
    node: &MetadataNode,
) -> GgsResult<TableDefinition> {
    let columns = OdbcCatalogReader::read_columns(conn, node)?;
    let odbc = native(conn)?;
    let catalog = current_catalog(odbc);
    let schema = node.schema_name.clone().unwrap_or_default();
    let native = odbc.native();
    let key = primary_key_columns(native, &catalog, &schema, &node.name)?;
    let columns = columns
        .into_iter()
        .map(|c| {
            let ordinal = key.iter().position(|k| *k == c.name);
            let mut column = ColumnDefinition::new(c.name, c.type_name);
            column.original_name = Some(column.name.clone());
            column.is_nullable = c.is_nullable && ordinal.is_none();
            column.is_primary_key = ordinal.is_some();
            column.key_ordinal = ordinal.map(|o| o as u32 + 1);
            column.default_expression = c.default;
            column
        })
        .collect();
    let indexes = group_indexes(
        crate::ffi::statistics(native, &catalog, &schema, &node.name)?,
        &key,
    );
    let mut foreign_keys: Vec<(String, ForeignKeyDefinition)> = Vec::new();
    for row in native
        .foreign_keys("", "", "", &catalog, &schema, &node.name)
        .map_err(map_error)?
    {
        let row = row.map_err(map_error)?;
        if text(&row.fk_table) != node.name {
            continue;
        }
        let name = text(&row.fk_name);
        let (column, referenced) = (text(&row.fk_column), text(&row.pk_column));
        match foreign_keys.iter_mut().find(|(n, _)| *n == name) {
            Some((_, fk)) => {
                fk.columns.push(column);
                fk.referenced_columns.push(referenced);
            }
            None => {
                let referenced_schema = text(&row.pk_schema);
                foreign_keys.push((
                    name.clone(),
                    ForeignKeyDefinition {
                        original_name: Some(name.clone()),
                        name,
                        columns: vec![column],
                        referenced_schema: (!referenced_schema.is_empty())
                            .then_some(referenced_schema),
                        referenced_table: text(&row.pk_table),
                        referenced_columns: vec![referenced],
                        on_delete: foreign_key_action(row.delete_rule.into_opt()),
                        on_update: foreign_key_action(row.update_rule.into_opt()),
                    },
                ));
            }
        }
    }
    Ok(TableDefinition {
        name: node.name.clone(),
        schema_name: node.schema_name.clone(),
        columns,
        indexes,
        foreign_keys: foreign_keys.into_iter().map(|(_, fk)| fk).collect(),
        ..Default::default()
    })
}

/// `SQLStatistics` rows (one per index column) as indexes in key order; the index that is the
/// primary key (unique, over exactly its columns) is left out, as the design keeps it apart.
pub fn group_indexes(rows: Vec<crate::ffi::StatisticsRow>, key: &[String]) -> Vec<IndexDefinition> {
    let mut grouped: Vec<(IndexDefinition, Vec<i16>)> = Vec::new();
    for row in rows {
        let column = IndexColumn {
            name: row.column,
            is_descending: row.is_descending,
        };
        match grouped.iter_mut().find(|(i, _)| i.name == row.index_name) {
            Some((index, ordinals)) => {
                index.columns.push(column);
                ordinals.push(row.ordinal);
            }
            None => grouped.push((
                IndexDefinition {
                    original_name: Some(row.index_name.clone()),
                    name: row.index_name,
                    is_unique: row.is_unique,
                    columns: vec![column],
                },
                vec![row.ordinal],
            )),
        }
    }
    grouped
        .into_iter()
        .map(|(mut index, ordinals)| {
            let mut paired: Vec<_> = ordinals.into_iter().zip(index.columns).collect();
            paired.sort_by_key(|(o, _)| *o);
            index.columns = paired.into_iter().map(|(_, c)| c).collect();
            index
        })
        .filter(|index| {
            let is_key = index.is_unique
                && !key.is_empty()
                && index.columns.len() == key.len()
                && index.columns.iter().zip(key).all(|(c, k)| c.name == *k);
            !is_key
        })
        .collect()
}

/// A table or view node, with its id, name and annotation.
pub fn relation_node(
    dialect: &dyn Dialect,
    parent: &MetadataNode,
    owner: &str,
    name: &str,
    kind: MetadataNodeKind,
) -> MetadataNode {
    let mut node = MetadataNode::new(
        MetadataNode::child_id(&parent.id, &format!("{owner}.{name}")),
        name,
        kind,
    );
    node.parent_id = Some(parent.id.clone());
    node.schema_name = (!owner.is_empty()).then(|| owner.to_string());
    node.qualified_name = Some(qualify(dialect, owner, name));
    node.annotation = (!owner.is_empty()).then(|| owner.to_string());
    node.has_children = true;
    node
}

/// A column node under its table.
pub fn column_node(parent: &MetadataNode, column: &OdbcColumn) -> MetadataNode {
    let mut node = MetadataNode::new(
        MetadataNode::child_id(&parent.id, &format!("col:{}", column.name)),
        &column.name,
        MetadataNodeKind::Column,
    );
    node.parent_id = Some(parent.id.clone());
    node.schema_name = parent.schema_name.clone();
    node.annotation = Some(if column.is_nullable {
        column.type_name.clone()
    } else {
        format!("{} NOT NULL", column.type_name)
    });
    node
}

fn qualify(dialect: &dyn Dialect, owner: &str, name: &str) -> String {
    if owner.is_empty() {
        dialect.quote_identifier(name)
    } else {
        format!(
            "{}.{}",
            dialect.quote_identifier(owner),
            dialect.quote_identifier(name)
        )
    }
}

impl CatalogReader for OdbcCatalogReader {
    fn roots(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _descriptor: &ConnectionDescriptor,
    ) -> GgsResult<Vec<MetadataNode>> {
        Ok(vec![
            MetadataNode::folder(TABLES_FOLDER_ID, "Metadata_Tables", None),
            MetadataNode::folder(VIEWS_FOLDER_ID, "Metadata_Views", None),
        ])
    }

    fn children(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Vec<MetadataNode>> {
        match node.id.as_str() {
            TABLES_FOLDER_ID => {
                Self::load_relations(conn, node, "TABLE", MetadataNodeKind::Table, dialect)
            }
            VIEWS_FOLDER_ID => {
                Self::load_relations(conn, node, "VIEW", MetadataNodeKind::View, dialect)
            }
            _ if matches!(node.kind, MetadataNodeKind::Table | MetadataNodeKind::View) => {
                Ok(Self::read_columns(conn, node)?
                    .iter()
                    .map(|c| column_node(node, c))
                    .collect())
            }
            _ => Ok(Vec::new()),
        }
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
        read_table_definition(conn, node).map(Some)
    }

    fn detail(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<ObjectDetail>> {
        if !matches!(node.kind, MetadataNodeKind::Table | MetadataNodeKind::View) {
            return Ok(None);
        }
        let columns = Self::read_columns(conn, node)?;
        Ok(Some(ObjectDetail {
            node: node.clone(),
            properties: vec![DetailProperty {
                name_key: "Detail_Name".into(),
                value: node.name.clone(),
            }],
            tables: vec![DetailTable {
                title_key: "Detail_Columns".into(),
                column_name_keys: vec![
                    "Detail_Column".into(),
                    "Detail_Type".into(),
                    "Detail_Nullable".into(),
                ],
                rows: columns
                    .into_iter()
                    .map(|c| {
                        vec![
                            c.name,
                            c.type_name,
                            if c.is_nullable { "YES" } else { "NO" }.to_string(),
                        ]
                    })
                    .collect(),
            }],
            source: None,
        }))
    }
}
