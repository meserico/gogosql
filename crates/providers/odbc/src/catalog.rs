//! Reads the catalogue through ODBC's own catalogue functions.
//!
//! This is the lowest common denominator: the driver, not the engine, decides what is available,
//! so the tree is flat and carries only what `SQLTables` and `SQLColumns` report. A table's
//! design adds its key (`SQLPrimaryKeys`), indexes (`SQLStatistics`) and foreign keys
//! (`SQLForeignKeys`); CHECK constraints have no catalogue function, so none is listed. A native
//! provider always describes its engine better; this exists so that an engine with no native
//! provider is still usable.
//!
//! Every read runs inside [`OdbcConnection::catalogue`], which allocates each statement, so Stop
//! and the catalogue timeout reach all of them.

use crate::driver::{CatalogueStatements, OdbcConnection, map_error, primary_key_columns};
use crate::ffi::{catalogue_rows, number};
use gogosql_abstractions::{
    ColumnDefinition, ConnectionDescriptor, DetailProperty, DetailTable, ForeignKeyAction,
    ForeignKeyDefinition, GgsError, GgsResult, IndexColumn, IndexDefinition, MetadataNode,
    MetadataNodeKind, ObjectDetail, TableDefinition,
};
use gogosql_data::{CatalogReader, DriverConnection};
use gogosql_sql::Dialect;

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

/// A catalogue field as text; SQL NULL is empty.
fn field(row: &[Option<String>], index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

/// The catalogue to look in. `odbc-api` takes no NULL for the pattern arguments of `SQLTables`
/// and `SQLColumns`, and an empty catalogue means "objects with no catalogue" to drivers that
/// have catalogues (SQL Server listed nothing), so the connection's current one is named. Drivers
/// without catalogues report it empty and ignore the argument. Schema and table use `%`, which
/// matches everything, for the same reason. The exact-name calls (keys, indexes, foreign keys)
/// pass an empty catalogue or schema as absent instead ([`absent_if_empty`]).
fn current_catalog(statements: &CatalogueStatements) -> String {
    statements.current_catalog()
}

/// An exact-name catalogue argument: absent (NULL, "any") when empty, never the empty string,
/// which ODBC reads as "objects with none".
pub fn absent_if_empty(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

impl OdbcCatalogReader {
    fn load_relations(
        conn: &mut dyn DriverConnection,
        parent: &MetadataNode,
        table_type: &str,
        kind: MetadataNodeKind,
        dialect: &dyn Dialect,
    ) -> GgsResult<Vec<MetadataNode>> {
        let rows = native(conn)?.catalogue(|statements| {
            let catalog = current_catalog(statements);
            // Every table is listed and filtered here: drivers disagree on whether the
            // type filter must be quoted, and an empty answer is worse than a longer one.
            let cursor = statements
                .statement()?
                .into_tables_cursor(&catalog, "%", "%", "")
                .map_err(map_error)?;
            // TABLE_SCHEM, TABLE_NAME, TABLE_TYPE.
            catalogue_rows(cursor, &[2, 3, 4])
        })?;
        let rows: Vec<(String, String)> = rows
            .into_iter()
            .filter(|row| field(row, 2).eq_ignore_ascii_case(table_type))
            .map(|row| (field(&row, 0), field(&row, 1)))
            .collect();
        let mut nodes: Vec<MetadataNode> = rows
            .into_iter()
            .filter(|(_, name)| !name.is_empty())
            .map(|(owner, name)| relation_node(dialect, parent, &owner, &name, kind))
            .collect();
        nodes.sort_by_cached_key(|n| n.name.to_lowercase());
        Ok(nodes)
    }

    /// The columns of one table, in their declared order.
    pub fn read_columns(
        conn: &mut dyn DriverConnection,
        node: &MetadataNode,
    ) -> GgsResult<Vec<OdbcColumn>> {
        let node = node.clone();
        native(conn)?.catalogue(move |statements| columns_of(statements, &node))
    }
}

/// The columns of one table, in their declared order, on the statements of one catalogue read.
fn columns_of(statements: &CatalogueStatements, node: &MetadataNode) -> GgsResult<Vec<OdbcColumn>> {
    let schema = node.schema_name.clone().unwrap_or_default();
    let catalog = current_catalog(statements);
    let schema_pattern = if schema.is_empty() {
        "%"
    } else {
        schema.as_str()
    };
    let cursor = statements
        .statement()?
        .into_columns_cursor(&catalog, schema_pattern, &node.name, "%")
        .map_err(map_error)?;
    // TABLE_SCHEM, TABLE_NAME, COLUMN_NAME, DATA_TYPE, TYPE_NAME, COLUMN_SIZE,
    // DECIMAL_DIGITS, COLUMN_DEF, ORDINAL_POSITION, IS_NULLABLE.
    let mut columns = Vec::new();
    for row in catalogue_rows(cursor, &[2, 3, 4, 5, 6, 7, 9, 13, 17, 18])? {
        let name = field(&row, 2);
        if name.is_empty() {
            continue;
        }
        // The arguments are search patterns, where an underscore stands for any character:
        // the columns of order_item also listed those of orderXitem, and of a same-named table
        // in another schema. Only the table asked for is kept.
        if field(&row, 1) != node.name || (!schema.is_empty() && field(&row, 0) != schema) {
            continue;
        }
        let default = field(&row, 7);
        let small = |i: usize| number(&row[i]).and_then(|n| i16::try_from(n).ok());
        columns.push((
            number(&row[8]).unwrap_or(0),
            OdbcColumn {
                name,
                type_name: declared_type(
                    &field(&row, 4),
                    small(3).unwrap_or(0),
                    number(&row[5]).and_then(|n| i32::try_from(n).ok()),
                    small(6),
                ),
                is_nullable: field(&row, 9).eq_ignore_ascii_case("YES"),
                default: (!default.is_empty()).then_some(default),
            },
        ));
    }
    columns.sort_by_key(|(ordinal, _)| *ordinal);
    Ok(columns.into_iter().map(|(_, c)| c).collect())
}

/// The design of one table from the catalogue functions: columns, key, indexes (the key's
/// own left out) and foreign keys.
pub fn read_table_definition(
    conn: &mut dyn DriverConnection,
    node: &MetadataNode,
) -> GgsResult<TableDefinition> {
    let node = node.clone();
    native(conn)?.catalogue(move |statements| definition_of(statements, &node))
}

/// [`read_table_definition`] on the statements of one catalogue read.
fn definition_of(
    statements: &CatalogueStatements,
    node: &MetadataNode,
) -> GgsResult<TableDefinition> {
    let columns = columns_of(statements, node)?;
    let catalog = current_catalog(statements);
    let schema = node.schema_name.clone().unwrap_or_default();
    let (catalog_arg, schema_arg) = (absent_if_empty(&catalog), absent_if_empty(&schema));
    let key = primary_key_columns(statements.statement()?, catalog_arg, schema_arg, &node.name)?;
    let columns: Vec<ColumnDefinition> = columns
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
    let names: Vec<String> = columns
        .iter()
        .map(|c: &ColumnDefinition| c.name.clone())
        .collect();
    let indexes = group_indexes(
        crate::ffi::statistics(statements.statement()?, catalog_arg, schema_arg, &node.name)?,
        &key,
        &names,
    );
    let foreign_keys = group_foreign_keys(
        crate::ffi::foreign_keys(
            statements.statement()?,
            catalog_arg,
            schema_arg,
            &node.name,
            &FOREIGN_KEY_FIELDS,
        )?,
        &node.name,
    );
    Ok(TableDefinition {
        name: node.name.clone(),
        schema_name: node.schema_name.clone(),
        columns,
        indexes,
        foreign_keys,
        ..Default::default()
    })
}

/// `SQLStatistics` rows (one per index column) as indexes in key order; the index that is the
/// primary key (unique, over exactly its columns) is left out, as the design keeps it apart.
/// The `SQLForeignKeys` fields read: PKTABLE_SCHEM, PKTABLE_NAME, PKCOLUMN_NAME, FKTABLE_NAME,
/// FKCOLUMN_NAME, KEY_SEQ, UPDATE_RULE, DELETE_RULE, FK_NAME.
pub const FOREIGN_KEY_FIELDS: [u16; 9] = [2, 3, 4, 7, 8, 9, 10, 11, 12];

/// Folds `SQLForeignKeys` rows (read as [`FOREIGN_KEY_FIELDS`]) of `table` into its keys.
///
/// Rows are grouped by FK_NAME when the driver reports one. The ODBC specification lets it be
/// NULL, so an unnamed row starts a new key whenever KEY_SEQ restarts (is not above the previous
/// row's) or the referenced table changes; otherwise it continues the current unnamed key.
/// Columns are ordered by KEY_SEQ within each key.
pub fn group_foreign_keys(
    rows: Vec<Vec<Option<String>>>,
    table: &str,
) -> Vec<ForeignKeyDefinition> {
    // Each key with its columns' KEY_SEQ, for the final ordering.
    let mut keys: Vec<(ForeignKeyDefinition, Vec<i64>)> = Vec::new();
    // The unnamed key rows are being added to, with its last KEY_SEQ.
    let mut open_unnamed: Option<(usize, i64)> = None;
    for row in rows {
        if field(&row, 3) != table {
            continue;
        }
        let name = field(&row, 8);
        let referenced_table = field(&row, 1);
        let sequence = number(&row[5]).unwrap_or(0);
        let (column, referenced) = (field(&row, 4), field(&row, 2));
        let existing = if name.is_empty() {
            match open_unnamed {
                Some((index, last))
                    if sequence > last && keys[index].0.referenced_table == referenced_table =>
                {
                    Some(index)
                }
                _ => None,
            }
        } else {
            keys.iter().position(|(fk, _)| fk.name == name)
        };
        let index = match existing {
            Some(index) => {
                let (fk, sequences) = &mut keys[index];
                fk.columns.push(column);
                fk.referenced_columns.push(referenced);
                sequences.push(sequence);
                index
            }
            None => {
                let referenced_schema = field(&row, 0);
                let rule = |i: usize| number(&row[i]).and_then(|n| i16::try_from(n).ok());
                keys.push((
                    ForeignKeyDefinition {
                        deferral: Default::default(),
                        match_kind: Default::default(),
                        original_name: Some(name.clone()),
                        name: name.clone(),
                        columns: vec![column],
                        referenced_schema: (!referenced_schema.is_empty())
                            .then_some(referenced_schema),
                        referenced_table,
                        referenced_columns: vec![referenced],
                        on_delete: foreign_key_action(rule(7)),
                        on_update: foreign_key_action(rule(6)),
                    },
                    vec![sequence],
                ));
                keys.len() - 1
            }
        };
        open_unnamed = name.is_empty().then_some((index, sequence));
    }
    keys.into_iter()
        .map(|(mut fk, sequences)| {
            if sequences.windows(2).any(|w| w[0] > w[1]) {
                let mut order: Vec<usize> = (0..sequences.len()).collect();
                order.sort_by_key(|&i| sequences[i]);
                fk.columns = order.iter().map(|&i| fk.columns[i].clone()).collect();
                fk.referenced_columns = order
                    .iter()
                    .map(|&i| fk.referenced_columns[i].clone())
                    .collect();
            }
            fk
        })
        .collect()
}

pub fn group_indexes(
    rows: Vec<crate::ffi::StatisticsRow>,
    key: &[String],
    table_columns: &[String],
) -> Vec<IndexDefinition> {
    let mut grouped: Vec<(IndexDefinition, Vec<i16>)> = Vec::new();
    for row in rows {
        // The ODBC rule: a part on an expression reports the expression's text as its column,
        // or nothing when the driver cannot spell it.
        let unknown = row.column.trim().is_empty();
        let expression =
            (!unknown && !table_columns.contains(&row.column)).then(|| row.column.clone());
        let column = IndexColumn {
            name: row.column,
            is_descending: row.is_descending,
            expression,
            ..Default::default()
        };
        let reason = if unknown {
            Some(UNDESCRIBED_PART)
        } else if row.filter.is_some() {
            Some(FILTERED)
        } else {
            None
        };
        let index = match grouped
            .iter_mut()
            .position(|(i, _)| i.name == row.index_name)
        {
            Some(at) => {
                let (index, ordinals) = &mut grouped[at];
                index.columns.push(column);
                ordinals.push(row.ordinal);
                index
            }
            None => {
                grouped.push((
                    IndexDefinition {
                        original_name: Some(row.index_name.clone()),
                        name: row.index_name,
                        is_unique: row.is_unique,
                        columns: vec![column],
                        ..Default::default()
                    },
                    vec![row.ordinal],
                ));
                &mut grouped.last_mut().expect("just pushed").0
            }
        };
        if let Some(reason) = reason {
            index
                .read_only_reason
                .get_or_insert_with(|| reason.to_string());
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

/// The reason an index with a part the driver cannot spell is kept as it is.
pub const UNDESCRIBED_PART: &str = "Ddl_IndexPartUndescribed";
/// The reason a filtered (partial) index is kept as it is: the design has no WHERE clause.
pub const FILTERED: &str = "Ddl_IndexFilterKept";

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
