//! Reads the SQLite catalogue.
//!
//! SQLite has no schemas and no users, so the tree starts directly at the object folders the
//! engine actually has, rather than showing empty branches.

use gogosql_abstractions::{
    ColumnDefinition, ColumnIdentity, ConnectionDescriptor, DetailProperty, DetailTable, GgsResult,
    MetadataNode, MetadataNodeKind, ObjectDetail, TableDefinition, Value,
};
use gogosql_data::information_schema::{
    ForeignKeyRow, action_of, group_foreign_keys, int, text as opt_text_at,
    text_or_empty as text_at,
};
use gogosql_data::{CatalogReader, DriverConnection};
use gogosql_sql::Dialect;

pub const TABLES_FOLDER_ID: &str = "folder:tables";
pub const VIEWS_FOLDER_ID: &str = "folder:views";
pub const INDEXES_FOLDER_ID: &str = "folder:indexes";
pub const TRIGGERS_FOLDER_ID: &str = "folder:triggers";

/// Strategy reading SQLite's `sqlite_master` and pragmas.
#[derive(Default)]
pub struct SqliteCatalogReader;

/// The `sqlite_master` type a node kind is stored under.
pub fn master_type(kind: MetadataNodeKind) -> &'static str {
    match kind {
        MetadataNodeKind::View => "view",
        MetadataNodeKind::Index => "index",
        MetadataNodeKind::Trigger => "trigger",
        _ => "table",
    }
}

fn param(name: &str, value: &str) -> (String, Value) {
    (name.to_string(), Value::Text(value.to_string()))
}

impl SqliteCatalogReader {
    fn load_objects(
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        parent: &MetadataNode,
        sqlite_type: &str,
        kind: MetadataNodeKind,
    ) -> GgsResult<Vec<MetadataNode>> {
        let (_, rows) = conn.query(
            "SELECT name\nFROM sqlite_master\nWHERE type = $p0 AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'\nORDER BY name",
            &[param("$p0", sqlite_type)],
        )?;
        Ok(rows
            .iter()
            .map(|row| {
                let name = text_at(row, 0);
                let mut node = MetadataNode::new(
                    MetadataNode::child_id(&parent.id, &name),
                    name.clone(),
                    kind,
                );
                node.parent_id = Some(parent.id.clone());
                node.qualified_name = Some(dialect.quote_identifier(&name));
                node.has_children =
                    matches!(kind, MetadataNodeKind::Table | MetadataNodeKind::View);
                node
            })
            .collect())
    }

    fn load_columns(
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        parent: &MetadataNode,
    ) -> GgsResult<Vec<MetadataNode>> {
        let rows = Self::read_xinfo(conn, dialect, &parent.name)?;
        Ok(rows
            .iter()
            .map(|row| {
                let name = text_at(row, 1);
                let mut node = MetadataNode::new(
                    MetadataNode::child_id(&parent.id, &format!("col:{name}")),
                    name.clone(),
                    MetadataNodeKind::Column,
                );
                node.parent_id = Some(parent.id.clone());
                node.annotation = Some(build_annotation(
                    &text_at(row, 2),
                    int_at(row, 3) == 1,
                    int_at(row, 5) > 0,
                    generation(row),
                ));
                node
            })
            .collect())
    }

    fn read_source(
        conn: &mut dyn DriverConnection,
        name: &str,
        sqlite_type: &str,
    ) -> GgsResult<Option<String>> {
        // By type as well as name: a trigger may share its table's name, and showed its SQL.
        let (_, rows) = conn.query(
            "SELECT sql FROM sqlite_master WHERE name = $p0 AND type = $p1",
            &[param("$p0", name), param("$p1", sqlite_type)],
        )?;
        Ok(rows.first().and_then(|r| opt_text_at(r, 0)))
    }

    /// The table's columns from `PRAGMA table_xinfo`, which (unlike `table_info`) lists
    /// generated columns, with `hidden` (column 6) 2 for a virtual and 3 for a stored one; the
    /// hidden columns of a virtual table (`hidden` 1) are left out. PRAGMA does not accept bound
    /// parameters, so the identifier is quoted through the dialect instead; the name comes from
    /// sqlite_master, never from user input.
    fn read_xinfo(
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        name: &str,
    ) -> GgsResult<Vec<Vec<Value>>> {
        let (_, rows) = conn.query(
            &format!("PRAGMA table_xinfo({})", dialect.quote_identifier(name)),
            &[],
        )?;
        Ok(rows.into_iter().filter(|r| int_at(r, 6) != 1).collect())
    }

    fn read_column_table(
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        name: &str,
    ) -> GgsResult<DetailTable> {
        let rows = Self::read_xinfo(conn, dialect, name)?;
        Ok(DetailTable {
            title_key: "Detail_Columns".into(),
            column_name_keys: [
                "Detail_Column",
                "Detail_Type",
                "Detail_Nullable",
                "Detail_Default",
                "Detail_Key",
            ]
            .map(String::from)
            .to_vec(),
            rows: rows
                .iter()
                .map(|row| {
                    vec![
                        text_at(row, 1),
                        build_annotation(&text_at(row, 2), false, false, generation(row)),
                        if int_at(row, 3) == 1 { "NO" } else { "YES" }.to_string(),
                        text_at(row, 4),
                        if int_at(row, 5) > 0 { "PK" } else { "" }.to_string(),
                    ]
                })
                .collect(),
        })
    }

    fn read_index_table(
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        name: &str,
    ) -> GgsResult<Option<DetailTable>> {
        let (_, rows) = conn.query(
            &format!("PRAGMA index_list({})", dialect.quote_identifier(name)),
            &[],
        )?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let index = text_at(row, 1);
            let unique = int_at(row, 2) == 1;
            let (_, columns) = conn.query(
                &format!("PRAGMA index_info({})", dialect.quote_identifier(&index)),
                &[],
            )?;
            let columns: Vec<String> = columns.iter().map(|c| text_at(c, 2)).collect();
            out.push(vec![
                index,
                columns.join(", "),
                if unique { "UNIQUE" } else { "" }.to_string(),
            ]);
        }
        Ok(Some(DetailTable {
            title_key: "Detail_Indexes".into(),
            column_name_keys: ["Detail_Name", "Detail_Columns", "Detail_Kind"]
                .map(String::from)
                .to_vec(),
            rows: out,
        }))
    }

    fn read_foreign_key_table(
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        name: &str,
    ) -> GgsResult<Option<DetailTable>> {
        let (_, rows) = conn.query(
            &format!(
                "PRAGMA foreign_key_list({})",
                dialect.quote_identifier(name)
            ),
            &[],
        )?;
        if rows.is_empty() {
            return Ok(None);
        }
        Ok(Some(DetailTable {
            title_key: "Detail_ForeignKeys".into(),
            column_name_keys: [
                "Detail_Column",
                "Detail_ReferencedTable",
                "Detail_ReferencedColumn",
                "Detail_OnUpdate",
                "Detail_OnDelete",
            ]
            .map(String::from)
            .to_vec(),
            // The pragma's columns 3, 2, 4, 5, 6.
            rows: rows
                .iter()
                .map(|row| {
                    vec![
                        text_at(row, 3),
                        text_at(row, 2),
                        text_at(row, 4),
                        text_at(row, 5),
                        text_at(row, 6),
                    ]
                })
                .collect(),
        }))
    }

    /// The foreign keys of a table. SQLite does not report a name for them, so each is named
    /// after the table and its position: the designer shows what the table declares, and SQLite
    /// cannot change one anyway.
    fn read_foreign_keys(
        conn: &mut dyn DriverConnection,
        name: &str,
    ) -> GgsResult<Vec<gogosql_abstractions::ForeignKeyDefinition>> {
        let (_, rows) = conn.query(
            "SELECT id, \"table\", \"from\", \"to\", on_delete, on_update, seq\nFROM pragma_foreign_key_list($p0)\nORDER BY id, seq",
            &[param("$p0", name)],
        )?;
        // `REFERENCES parent` with no column list points at the parent's primary key: SQLite
        // reports the target as NULL, and the key's columns are the parent's, in key order.
        let mut parent_keys: Vec<(String, Vec<String>)> = Vec::new();
        for row in &rows {
            let parent = text_at(row, 1);
            if opt_text_at(row, 3).is_none() && !parent_keys.iter().any(|(p, _)| *p == parent) {
                let (_, keys) = conn.query(
                    "SELECT name FROM pragma_table_info($p0) WHERE pk > 0 ORDER BY pk",
                    &[param("$p0", &parent)],
                )?;
                parent_keys.push((parent, keys.iter().map(|k| text_at(k, 0)).collect()));
            }
        }
        Ok(group_foreign_keys(rows.iter().map(|row| {
            let from = text_at(row, 2);
            let parent = text_at(row, 1);
            let to = opt_text_at(row, 3).unwrap_or_else(|| {
                let seq = usize::try_from(int_at(row, 6)).unwrap_or(0);
                parent_keys
                    .iter()
                    .find(|(p, _)| *p == parent)
                    .and_then(|(_, keys)| keys.get(seq).cloned())
                    // A parent without a declared key: the engine refuses the key anyway, so
                    // the column keeps the child's name rather than none.
                    .unwrap_or_else(|| from.clone())
            });
            ForeignKeyRow {
                name: format!("fk_{name}_{}", int_at(row, 0)),
                column: from,
                referenced_schema: None,
                referenced_table: parent,
                referenced_column: to,
                on_delete: action_of(opt_text_at(row, 4).as_deref()),
                on_update: action_of(opt_text_at(row, 5).as_deref()),
                ..Default::default()
            }
        })))
    }

    /// The table's indexes: only those the schema declares with CREATE INDEX. SQLite also lists
    /// the ones it makes for a UNIQUE column and for the key itself, and neither can be dropped
    /// on its own. Beside the designer's description (plain columns only), each index keeps the
    /// statement `sqlite_master` holds for it, so a rebuild can replay a partial, expression or
    /// collated index as it was.
    fn read_indexes(
        conn: &mut dyn DriverConnection,
        name: &str,
    ) -> GgsResult<(
        Vec<gogosql_abstractions::IndexDefinition>,
        Vec<gogosql_abstractions::StoredIndex>,
    )> {
        let (_, rows) = conn.query(
            "SELECT l.name, l.\"unique\", x.name, x.desc, x.coll, l.partial, m.sql\nFROM pragma_index_list($p0) AS l\nJOIN pragma_index_xinfo(l.name) AS x\nJOIN sqlite_master AS m ON m.type = 'index' AND m.name = l.name\nWHERE l.origin = 'c' AND x.key = 1\nORDER BY l.name, x.seqno",
            &[param("$p0", name)],
        )?;
        let mut indexes: Vec<gogosql_abstractions::IndexDefinition> = Vec::new();
        let mut stored: Vec<gogosql_abstractions::StoredIndex> = Vec::new();
        for row in &rows {
            let index = text_at(row, 0);
            if stored.last().is_none_or(|s| s.name != index) {
                indexes.push(gogosql_abstractions::IndexDefinition {
                    included_columns: Vec::new(),
                    owner: Default::default(),
                    original_name: Some(index.clone()),
                    name: index.clone(),
                    is_unique: int_at(row, 1) != 0,
                    columns: Vec::new(),
                    ..Default::default()
                });
                stored.push(gogosql_abstractions::StoredIndex {
                    name: index,
                    create_sql: text_at(row, 6),
                    described_exactly: int_at(row, 5) == 0,
                });
            }
            let (Some(definition), Some(statement)) = (indexes.last_mut(), stored.last_mut())
            else {
                continue;
            };
            let collated = opt_text_at(row, 4).is_some_and(|c| !c.eq_ignore_ascii_case("BINARY"));
            if collated {
                statement.described_exactly = false;
            }
            match opt_text_at(row, 2) {
                Some(column) => definition.columns.push(gogosql_abstractions::IndexColumn {
                    name: column,
                    is_descending: int_at(row, 3) != 0,
                    ..Default::default()
                }),
                // An expression has no column name: only the statement says what it is.
                None => statement.described_exactly = false,
            }
        }
        Ok((indexes, stored))
    }
}

fn int_at(row: &[Value], index: usize) -> i64 {
    int(row, index).unwrap_or(0)
}

/// `type [PK] [NOT NULL]`, `?` for a column declared without a type.
/// Whether a `table_xinfo` row is a generated column: `Some(true)` stored, `Some(false)`
/// virtual, `None` an ordinary column.
pub fn generation(row: &[Value]) -> Option<bool> {
    match int_at(row, 6) {
        2 => Some(false),
        3 => Some(true),
        _ => None,
    }
}

pub fn build_annotation(
    type_name: &str,
    not_null: bool,
    is_primary_key: bool,
    generated: Option<bool>,
) -> String {
    let mut annotation = if type_name.is_empty() {
        "?".to_string()
    } else {
        type_name.to_string()
    };
    match generated {
        Some(true) => annotation.push_str(" GENERATED STORED"),
        Some(false) => annotation.push_str(" GENERATED VIRTUAL"),
        None => {}
    }
    if is_primary_key {
        annotation.push_str(" PK");
    }
    if not_null {
        annotation.push_str(" NOT NULL");
    }
    annotation
}

impl CatalogReader for SqliteCatalogReader {
    /// The built-in collations and any the connection registered.
    fn collations(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
    ) -> GgsResult<Vec<String>> {
        conn.query_strings("SELECT name FROM pragma_collation_list ORDER BY name", &[])
    }

    fn find_objects(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        text: &str,
        limit: usize,
    ) -> GgsResult<Option<Vec<gogosql_data::FoundObject>>> {
        // The name is folded the dialect's way (Unicode-aware), as the pattern is: SQLite's own
        // `lower` folds ASCII letters only.
        let template = format!(
            "SELECT NULL, name, CASE type WHEN 'view' THEN 'V' ELSE 'T' END\n\
             FROM sqlite_master\n\
             WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite!_%' ESCAPE '!' AND {} LIKE {{p0}} ESCAPE '!'\n\
             ORDER BY name LIMIT {{limit}}",
            dialect.case_fold("name")
        );
        gogosql_data::run_find_query(conn, dialect, &template, text, limit).map(Some)
    }

    fn roots(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _descriptor: &ConnectionDescriptor,
    ) -> GgsResult<Vec<MetadataNode>> {
        Ok(vec![
            MetadataNode::folder(TABLES_FOLDER_ID, "Metadata_Tables", None),
            MetadataNode::folder(VIEWS_FOLDER_ID, "Metadata_Views", None),
            MetadataNode::folder(INDEXES_FOLDER_ID, "Metadata_Indexes", None),
            MetadataNode::folder(TRIGGERS_FOLDER_ID, "Metadata_Triggers", None),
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
                Self::load_objects(conn, dialect, node, "table", MetadataNodeKind::Table)
            }
            VIEWS_FOLDER_ID => {
                Self::load_objects(conn, dialect, node, "view", MetadataNodeKind::View)
            }
            INDEXES_FOLDER_ID => {
                Self::load_objects(conn, dialect, node, "index", MetadataNodeKind::Index)
            }
            TRIGGERS_FOLDER_ID => {
                Self::load_objects(conn, dialect, node, "trigger", MetadataNodeKind::Trigger)
            }
            _ if matches!(node.kind, MetadataNodeKind::Table | MetadataNodeKind::View) => {
                Self::load_columns(conn, dialect, node)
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
        if !matches!(
            node.kind,
            MetadataNodeKind::Table
                | MetadataNodeKind::View
                | MetadataNodeKind::Index
                | MetadataNodeKind::Trigger
        ) {
            return Ok(None);
        }
        let source = Self::read_source(conn, &node.name, master_type(node.kind))?;
        let mut detail = ObjectDetail {
            node: node.clone(),
            properties: vec![DetailProperty {
                name_key: "Detail_Name".into(),
                value: node.name.clone(),
            }],
            tables: Vec::new(),
            source,
        };
        if !matches!(node.kind, MetadataNodeKind::Table | MetadataNodeKind::View) {
            return Ok(Some(detail));
        }
        detail
            .tables
            .push(Self::read_column_table(conn, dialect, &node.name)?);
        if let Some(indexes) = Self::read_index_table(conn, dialect, &node.name)? {
            detail.tables.push(indexes);
        }
        if let Some(keys) = Self::read_foreign_key_table(conn, dialect, &node.name)? {
            detail.tables.push(keys);
        }
        Ok(Some(detail))
    }

    fn table_definition(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<TableDefinition>> {
        if node.kind != MetadataNodeKind::Table {
            return Ok(None);
        }
        let rows = Self::read_xinfo(conn, dialect, &node.name)?;
        if rows.is_empty() {
            return Ok(None);
        }
        // What only the CREATE TABLE says: generation expressions, collations, WITHOUT ROWID
        // and STRICT, and the keys' deferral and MATCH; the designer shows and edits them, and
        // a rebuild writes them back.
        let created = Self::read_source(conn, &node.name, "table")?.unwrap_or_default();
        let stored = gogosql_sql::ddl_reader::read_stored_table(
            &created,
            Some(crate::SqliteDialect::instance().splitter_options()),
        );
        let mut columns: Vec<ColumnDefinition> = rows
            .iter()
            .map(|row| {
                let declared = text_at(row, 2);
                let pk = int_at(row, 5);
                let mut column = ColumnDefinition::new(
                    text_at(row, 1),
                    if declared.is_empty() {
                        "TEXT".to_string()
                    } else {
                        declared
                    },
                );
                // SQLite does not mark an INTEGER PRIMARY KEY as NOT NULL, because that column is
                // an alias for the rowid and a null there means "assign one". A key column still
                // cannot hold a null, and reporting it as nullable would make the designer see a
                // change the moment it opened an untouched table.
                column.is_nullable = int_at(row, 3) == 0 && pk == 0;
                column.is_primary_key = pk > 0;
                // table_info's pk is the column's 1-based position within the key.
                column.key_ordinal = if pk > 0 { u32::try_from(pk).ok() } else { None };
                column.default_expression = opt_text_at(row, 4);
                let declared = stored.column(&column.name);
                if let Some(stored_value) = generation(row) {
                    column.computed_expression = declared
                        .and_then(|d| d.generated.as_ref())
                        .map(|(expression, _)| expression.clone());
                    column.is_computed_stored = stored_value;
                }
                // SQLite's own default is BINARY, which the statement may also spell out.
                column.collation = declared
                    .and_then(|d| d.collation.as_deref())
                    .filter(|c| !c.eq_ignore_ascii_case("BINARY"))
                    .map(str::to_string);
                column
            })
            .collect();

        // SQLite says AUTOINCREMENT only in the statement that created the table: the pragma does
        // not report it. Read as an ordinary column, the key would be written back as one and
        // the table would stop filling it in.
        if declares_autoincrement(&created) {
            for column in columns.iter_mut().filter(|c| c.is_primary_key) {
                column.identity = Some(ColumnIdentity {
                    always: false,
                    seed: None,
                    increment: None,
                });
            }
        }

        // Kept so that a rebuild of the table (to change a constraint) can recreate them. A
        // trigger's tbl_name is spelled as its ON clause wrote it, and table names ignore case.
        let (_, trigger_rows) = conn.query(
            "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND tbl_name = $p0 COLLATE NOCASE \
             AND sql IS NOT NULL ORDER BY name",
            &[param("$p0", &node.name)],
        )?;
        // Views go too: once the table is dropped, SQLite refuses the rename of its replacement
        // while any view still names it.
        let (_, view_rows) = conn.query(
            "SELECT name, sql FROM sqlite_master WHERE type = 'view' AND sql IS NOT NULL \
             ORDER BY rowid",
            &[],
        )?;
        let views: Vec<(String, String)> = view_rows
            .iter()
            .filter_map(|r| Some((opt_text_at(r, 0)?, opt_text_at(r, 1)?)))
            .collect();
        let (_, enforced) = conn.query("PRAGMA foreign_keys", &[])?;
        let (indexes, stored_indexes) = Self::read_indexes(conn, &node.name)?;
        let dependents = gogosql_abstractions::TableDependents {
            referencing_tables: Vec::new(),
            referencing_definitions: Vec::new(),
            views: gogosql_sql::ddl::dependent_views(&node.name, &views),
            foreign_keys_enforced: enforced.first().map(|r| int_at(r, 0) != 0),
            indexes: stored_indexes,
        };
        // Deferral and MATCH are only in the statement: the pragma reports neither.
        let mut foreign_keys = Self::read_foreign_keys(conn, &node.name)?;
        for key in &mut foreign_keys {
            if let Some(declared) = stored.foreign_key(key) {
                key.deferral = declared.deferral;
                key.match_kind = declared.match_kind;
            }
        }
        Ok(Some(TableDefinition {
            storage: stored.storage,
            dependents,
            triggers: trigger_rows
                .iter()
                .filter_map(|r| opt_text_at(r, 0))
                .collect(),
            name: node.name.clone(),
            schema_name: None,
            columns,
            indexes,
            foreign_keys,
            // SQLite keeps CHECK and UNIQUE constraints only in the CREATE TABLE statement.
            constraints: gogosql_sql::ddl_reader::read_table_constraints(&created),
        }))
    }
}

/// Whether a CREATE TABLE says AUTOINCREMENT as a keyword, not in a comment, a string, a quoted
/// name or as part of a longer word.
pub(crate) fn declares_autoincrement(create_sql: &str) -> bool {
    gogosql_sql::tokenizer::tokenize(
        create_sql,
        Some(crate::SqliteDialect::instance().splitter_options()),
    )
    .iter()
    .any(|t| t.kind == gogosql_sql::TokenKind::Word && t.text.eq_ignore_ascii_case("AUTOINCREMENT"))
}
