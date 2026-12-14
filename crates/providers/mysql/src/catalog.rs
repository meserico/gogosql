//! Reads the MySQL catalogue. MySQL calls a database a
//! schema, so the tree's top level is the set of databases the account can see.
//!
//! Template Method: the shared information-schema reader does the work, shaped by
//! [`MySqlHooks`]; this catalogue adds what MySQL keeps elsewhere (indexes, the declared column
//! type, defaults, triggers).

use gogosql_abstractions::{
    ColumnDefinition, ColumnIdentity, ConnectionDescriptor, GgsResult, IndexColumn,
    IndexDefinition, IndexKind, MetadataNode, MetadataNodeKind, ObjectDetail, RoutineDefinition,
    TableDefinition, Value,
};
use gogosql_data::information_schema::{
    self as schema, InformationSchemaHooks, TypeSource, folder, int, query_rows, text,
    text_or_empty,
};
use gogosql_data::{CatalogReader, DriverConnection};
use gogosql_sql::Dialect;

pub const TRIGGERS_SUFFIX: &str = "/triggers";

/// MySQL's answers to the information-schema reader's questions.
#[derive(Default)]
pub struct MySqlHooks;

impl InformationSchemaHooks for MySqlHooks {
    fn system_schemas(&self) -> &[&str] {
        &["information_schema", "mysql", "performance_schema", "sys"]
    }

    /// MariaDB's sequences are tables of type SEQUENCE; MySQL has none and lists nothing.
    fn sequences_query(&self, dialect: &dyn Dialect) -> Option<String> {
        Some(format!(
            "SELECT table_name FROM information_schema.tables WHERE table_schema = {} AND table_type = 'SEQUENCE' ORDER BY table_name",
            self.parameter_name(dialect, 0)
        ))
    }

    /// MariaDB reports a system-versioned table as SYSTEM VERSIONED, and such a table was
    /// missing from the tree altogether.
    fn base_table_types(&self) -> &[&str] {
        &["BASE TABLE", "SYSTEM VERSIONED"]
    }

    /// MySQL names every primary key `PRIMARY`, so the standard route through the referenced
    /// unique constraint matches the key of every table in the schema; the referenced table and
    /// column it records on the key itself are used instead.
    fn foreign_key_query(&self, dialect: &dyn Dialect, catalog_filter: &str) -> String {
        format!(
            "SELECT column_name, referenced_table_name, referenced_column_name\n\
             FROM information_schema.key_column_usage\n\
             WHERE table_schema = {} AND table_name = {}{catalog_filter} AND referenced_table_name IS NOT NULL\n\
             ORDER BY constraint_name, ordinal_position",
            self.parameter_name(dialect, 0),
            self.parameter_name(dialect, 1)
        )
    }

    fn foreign_key_catalog_column(&self) -> &str {
        "table_catalog"
    }

    /// MySQL spells the declared type whole in `column_type` (`int unsigned`, `enum('a','b')`),
    /// and a routine's in `dtd_identifier`.
    fn type_expression(&self, source: TypeSource) -> String {
        match source {
            TypeSource::Column => "column_type",
            TypeSource::RoutineReturn | TypeSource::Parameter => {
                "COALESCE(dtd_identifier, data_type)"
            }
        }
        .into()
    }

    /// Indexes from the statistics view, where MySQL keeps them; PRIMARY goes with the key.
    /// Every kind is read whole, so the designer, compare and copy write it back as it is: a
    /// prefix part keeps its length (`name(10)`), a functional part its expression (MySQL 8,
    /// `expression`; MariaDB has none), a FULLTEXT or SPATIAL index its kind and a full-text
    /// parser its name (only `SHOW CREATE TABLE` states it).
    fn read_indexes(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<IndexDefinition>> {
        let sql = |expression: &str| {
            format!(
                "SELECT index_name, non_unique, column_name, collation, sub_part, index_type, \
                 {expression}\n\
                 FROM information_schema.statistics\n\
                 WHERE table_schema = {} AND table_name = {} AND index_name <> 'PRIMARY'\n\
                 ORDER BY index_name, seq_in_index",
                self.parameter_name(dialect, 0),
                self.parameter_name(dialect, 1)
            )
        };
        let args = [txt(schema), txt(name)];
        let rows = match query_rows(self, conn, dialect, &sql("expression"), &args) {
            Ok(rows) => rows,
            // No `expression` column (MariaDB, MySQL before 8.0.13): no functional parts either.
            Err(_) => query_rows(self, conn, dialect, &sql("NULL"), &args)?,
        };
        let mut indexes = index_definitions(&rows);
        if indexes.iter().any(|i| i.kind == IndexKind::FullText) {
            // The statement is the second column of SHOW CREATE TABLE's one row.
            let statement = conn
                .query(
                    &format!(
                        "SHOW CREATE TABLE {}",
                        dialect.qualified_name(Some(schema), name)
                    ),
                    &[],
                )
                .ok()
                .and_then(|(_, rows)| rows.into_iter().next())
                .and_then(|row| text(&row, 1))
                .unwrap_or_default();
            for index in indexes.iter_mut().filter(|i| i.kind == IndexKind::FullText) {
                index.parser = fulltext_parser(&statement, &index.name);
            }
        }
        Ok(indexes)
    }

    fn read_source(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<String>> {
        if node.kind != MetadataNodeKind::View {
            return Ok(None);
        }
        let sql = format!(
            "SELECT view_definition FROM information_schema.views WHERE table_schema = {} AND table_name = {}",
            self.parameter_name(dialect, 0),
            self.parameter_name(dialect, 1)
        );
        let rows = query_rows(
            self,
            conn,
            dialect,
            &sql,
            &[
                txt(node.schema_name.as_deref().unwrap_or("")),
                txt(&node.name),
            ],
        )?;
        Ok(rows.first().and_then(|r| text(r, 0)))
    }
}

/// One definition per index from statistics rows (name, non_unique, column, collation, sub_part,
/// index_type, expression), ordered by index and position.
pub fn index_definitions(rows: &[Vec<Value>]) -> Vec<IndexDefinition> {
    let mut indexes: Vec<IndexDefinition> = Vec::new();
    for r in rows {
        let Some(index) = text(r, 0) else { continue };
        let expression = text(r, 6).filter(|e| !e.trim().is_empty());
        let Some(column_name) = text(r, 2).or_else(|| expression.clone()) else {
            continue;
        };
        let part = IndexColumn {
            name: column_name,
            // The catalogue spells the direction as the collation of the entry: D descending.
            is_descending: text(r, 3).is_some_and(|c| c.eq_ignore_ascii_case("D")),
            prefix_length: int(r, 4).and_then(|n| u32::try_from(n).ok()),
            expression,
        };
        match indexes.iter_mut().find(|i| i.name == index) {
            Some(existing) => existing.columns.push(part),
            None => indexes.push(IndexDefinition {
                original_name: Some(index.clone()),
                name: index,
                is_unique: int(r, 1) == Some(0),
                kind: match text(r, 5).unwrap_or_default().to_ascii_uppercase().as_str() {
                    "FULLTEXT" => IndexKind::FullText,
                    "SPATIAL" => IndexKind::Spatial,
                    _ => IndexKind::Plain,
                },
                columns: vec![part],
                ..Default::default()
            }),
        }
    }
    // MySQL reports the whole geometry of a SPATIAL key as a 32-byte prefix it does not accept
    // back: the key is always the whole column.
    for index in indexes.iter_mut().filter(|i| i.kind == IndexKind::Spatial) {
        for part in &mut index.columns {
            part.prefix_length = None;
        }
    }
    indexes
}

/// The parser a full-text index names in `SHOW CREATE TABLE`
/// (`FULLTEXT KEY `ft` (`body`) /*!50100 WITH PARSER `ngram` */`).
pub fn fulltext_parser(create_table: &str, index: &str) -> Option<String> {
    let key = format!("KEY `{}`", index.replace('`', "``"));
    let line = create_table
        .lines()
        .find(|l| l.contains("FULLTEXT") && l.contains(&key))?;
    let rest = &line[line.find("WITH PARSER")? + "WITH PARSER".len()..];
    let name = rest.trim_start().strip_prefix('`')?;
    let end = name.find('`')?;
    Some(name[..end].to_string())
}

fn txt(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// The MySQL catalogue reader.
#[derive(Default)]
pub struct MySqlCatalog {
    hooks: MySqlHooks,
}

/// The root schemas the object explorer lists for a connection: only its own database when it
/// names one and "Show all databases" is off, else all of them; its own marked either way, so
/// the tree draws it in bold and opens it.
pub(crate) fn own_database_roots(
    mut roots: Vec<MetadataNode>,
    descriptor: &ConnectionDescriptor,
) -> Vec<MetadataNode> {
    let own = descriptor.parameter(crate::DATABASE_PARAMETER, "");
    let own = own.trim();
    if own.is_empty() {
        return roots;
    }
    if !gogosql_abstractions::connection_options::show_all_databases(descriptor) {
        roots.retain(|n| n.name.eq_ignore_ascii_case(own));
    }
    for node in roots
        .iter_mut()
        .filter(|n| n.name.eq_ignore_ascii_case(own))
    {
        node.mark_connection_database();
    }
    roots
}

impl CatalogReader for MySqlCatalog {
    fn referencing_keys(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        schema: &str,
        table: &str,
    ) -> GgsResult<Option<Vec<gogosql_data::information_schema::ReferencingKey>>> {
        let sql = format!(
            "SELECT table_schema, table_name, constraint_name, column_name, referenced_column_name\n\
             FROM information_schema.key_column_usage\n\
             WHERE referenced_table_schema = {} AND referenced_table_name = {}\n\
             ORDER BY table_schema, table_name, constraint_name, ordinal_position",
            self.hooks.parameter_name(dialect, 0),
            self.hooks.parameter_name(dialect, 1)
        );
        let rows = gogosql_data::information_schema::query_rows(
            &self.hooks,
            conn,
            dialect,
            &sql,
            &[Value::Text(schema.into()), Value::Text(table.into())],
        )?;
        let text = |r: &[Value], i: usize| {
            gogosql_data::information_schema::text(r, i).unwrap_or_default()
        };
        Ok(Some(
            gogosql_data::information_schema::group_referencing_keys(rows.iter().map(|r| {
                (
                    Some(text(r, 0)),
                    text(r, 1),
                    gogosql_data::information_schema::ForeignKeyRow {
                        name: text(r, 2),
                        column: text(r, 3),
                        referenced_schema: Some(schema.to_string()),
                        referenced_table: table.to_string(),
                        referenced_column: text(r, 4),
                        ..Default::default()
                    },
                )
            })),
        ))
    }

    /// Every collation, of every character set (the name says which).
    fn collations(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
    ) -> GgsResult<Vec<String>> {
        conn.query_strings(
            "SELECT collation_name FROM information_schema.collations ORDER BY collation_name",
            &[],
        )
    }

    fn find_objects(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        text: &str,
        limit: usize,
    ) -> GgsResult<Option<Vec<gogosql_data::FoundObject>>> {
        // The system schemas come from the hooks, the one list the tree uses too.
        let system: Vec<String> = self
            .hooks
            .system_schemas()
            .iter()
            .map(|s| dialect.escape_literal(s))
            .collect();
        gogosql_data::run_find_query(
            conn,
            dialect,
            &"SELECT * FROM (\n\
             SELECT table_schema AS s, table_name AS n, CASE WHEN table_type = 'VIEW' THEN 'V' ELSE 'T' END AS k\n\
             FROM information_schema.tables\n\
             WHERE table_schema NOT IN ({system})\n\
             AND LOWER(table_name) LIKE {p0} ESCAPE '!'\n\
             UNION ALL\n\
             SELECT routine_schema, routine_name, CASE WHEN routine_type = 'PROCEDURE' THEN 'P' ELSE 'F' END\n\
             FROM information_schema.routines\n\
             WHERE routine_schema NOT IN ({system})\n\
             AND LOWER(routine_name) LIKE {p1} ESCAPE '!'\n\
             ) found ORDER BY n LIMIT {limit}"
                .replace("{system}", &system.join(", ")),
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
        schema::load_roots(&self.hooks, conn, dialect)
    }

    fn children(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Vec<MetadataNode>> {
        match node.kind {
            MetadataNodeKind::Schema => {
                let mut folders = schema::load_children(&self.hooks, conn, dialect, node)?;
                folders.push(folder(node, TRIGGERS_SUFFIX, "Metadata_Triggers"));
                Ok(folders)
            }
            MetadataNodeKind::Folder if node.id.ends_with(TRIGGERS_SUFFIX) => {
                load_triggers(&self.hooks, conn, dialect, node)
            }
            _ => schema::load_children(&self.hooks, conn, dialect, node),
        }
    }

    fn detail(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<ObjectDetail>> {
        schema::detail(&self.hooks, conn, dialect, node)
    }

    fn routine_definition(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<RoutineDefinition>> {
        if matches!(
            node.kind,
            MetadataNodeKind::Procedure | MetadataNodeKind::Function
        ) {
            schema::read_routine(&self.hooks, conn, dialect, node)
        } else {
            Ok(None)
        }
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
        let schema_name = node.schema_name.clone().unwrap_or_default();
        let columns = read_design_columns(&self.hooks, conn, dialect, &schema_name, &node.name)?;
        if columns.is_empty() {
            return Ok(None);
        }
        let key = schema::read_primary_key(&self.hooks, conn, dialect, &schema_name, &node.name)?;
        let indexes = self
            .hooks
            .read_indexes(conn, dialect, &schema_name, &node.name)?;
        let foreign_keys = self
            .hooks
            .read_foreign_keys(conn, dialect, &schema_name, &node.name)?;
        // A UNIQUE constraint is a unique index in MySQL, listed with the indexes.
        let constraints = gogosql_data::information_schema::read_check_constraints(
            &self.hooks,
            conn,
            dialect,
            &schema_name,
            &node.name,
        );
        Ok(Some(TableDefinition {
            storage: Default::default(),
            triggers: Vec::new(),
            dependents: Default::default(),
            name: node.name.clone(),
            schema_name: Some(schema_name).filter(|s| !s.is_empty()),
            columns: columns
                .into_iter()
                .map(|mut c| {
                    let position = key.iter().position(|k| k.eq_ignore_ascii_case(&c.name));
                    c.is_primary_key = position.is_some();
                    c.key_ordinal = position.map(|p| p as u32);
                    c
                })
                .collect(),
            indexes,
            foreign_keys,
            constraints,
        }))
    }
}

/// Triggers of the schema; the annotation names the table each belongs to.
fn load_triggers(
    hooks: &MySqlHooks,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    parent: &MetadataNode,
) -> GgsResult<Vec<MetadataNode>> {
    let schema_name = parent.schema_name.clone().unwrap_or_default();
    let sql = format!(
        "SELECT trigger_name, event_object_table FROM information_schema.triggers \
         WHERE trigger_schema = {} ORDER BY trigger_name",
        hooks.parameter_name(dialect, 0)
    );
    Ok(
        query_rows(hooks, conn, dialect, &sql, &[txt(&schema_name)])?
            .iter()
            .filter_map(|r| {
                let name = text(r, 0)?;
                let table = text_or_empty(r, 1);
                let mut node = MetadataNode::new(
                    MetadataNode::child_id(&parent.id, &name),
                    name.clone(),
                    MetadataNodeKind::Trigger,
                );
                node.parent_id = Some(parent.id.clone());
                node.schema_name = Some(schema_name.clone());
                node.qualified_name =
                    Some(dialect.qualified_name(Some(schema_name.as_str()), &name));
                node.annotation = Some(table.clone());
                node.attributes.insert("table".into(), table);
                Some(node)
            })
            .collect(),
    )
}

/// The columns in the shape the designer edits.
///
/// MySQL reports the declared type whole in `column_type` — unsigned, the values of an enum, the
/// display width — where assembling it from the length columns would turn a `longtext` into a
/// `longtext(4294967295)` the engine rejects. Its defaults need the same care: MySQL reports a
/// string default without its quotes, and one written back unquoted would be read as an
/// expression or a column name.
pub fn read_design_columns(
    hooks: &MySqlHooks,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    schema_name: &str,
    name: &str,
) -> GgsResult<Vec<ColumnDefinition>> {
    // MariaDB quotes a literal default and leaves an expression bare; MySQL leaves both bare and
    // marks the expression. Which of the two is answering decides how a default is read.
    // The session's dialect knows the server; a shared instance (no session) asks it.
    let is_mariadb = crate::dialect::is_mariadb_dialect(dialect);
    let quotes_defaults = is_mariadb
        && match dialect.server_version() {
            Some(version) => mariadb_quotes_defaults(version),
            None => conn
                .query_strings("SELECT VERSION()", &[])?
                .first()
                .is_some_and(|v| mariadb_quotes_defaults(v)),
        };
    let sql = format!(
        "SELECT c.column_name, c.column_type, c.is_nullable, c.column_default, c.data_type, c.extra,\n       \
         c.column_comment, c.generation_expression,\n       \
         CASE WHEN c.collation_name <> t.table_collation THEN c.collation_name END\n\
         FROM information_schema.columns c\n\
         JOIN information_schema.tables t\n  \
           ON t.table_schema = c.table_schema AND t.table_name = c.table_name\n\
         WHERE c.table_schema = {} AND c.table_name = {}\n\
         ORDER BY c.ordinal_position",
        hooks.parameter_name(dialect, 0),
        hooks.parameter_name(dialect, 1)
    );
    let rows = query_rows(hooks, conn, dialect, &sql, &[txt(schema_name), txt(name)])?;
    Ok(rows
        .iter()
        .filter_map(|r| design_column_for(r, is_mariadb, quotes_defaults, dialect))
        .collect())
}

/// MariaDB quotes a literal default in the catalogue from 10.2.7 on; before, it reported it
/// bare, as MySQL does.
pub fn mariadb_quotes_defaults(version: &str) -> bool {
    let numbers: Vec<u32> = version
        .split(|c: char| !c.is_ascii_digit())
        .take_while(|p| !p.is_empty())
        .filter_map(|p| p.parse().ok())
        .collect();
    let at = |i: usize| numbers.get(i).copied().unwrap_or(0);
    (at(0), at(1), at(2)) >= (10, 2, 7)
}

/// One designer column from an `information_schema.columns` row (see [`read_design_columns`]),
/// with whether literal defaults arrive already quoted known apart from which engine answered.
pub fn design_column_for(
    r: &[Value],
    is_mariadb: bool,
    quotes_defaults: bool,
    dialect: &dyn Dialect,
) -> Option<ColumnDefinition> {
    let name = text(r, 0)?;
    let mut column = ColumnDefinition::new(name.clone(), text_or_empty(r, 1));
    column.original_name = Some(name);
    column.is_nullable = text_or_empty(r, 2).eq_ignore_ascii_case("YES");
    let extra = text_or_empty(r, 5);
    column.default_expression = text(r, 3)
        .map(|raw| default_for(&raw, &text_or_empty(r, 4), &extra, quotes_defaults, dialect));
    // MySQL reports a generated column's expression with its quotes escaped, as they would be
    // inside a string; MariaDB reports it as written.
    column.computed_expression = text(r, 7)
        .filter(|e| !e.is_empty())
        .map(|e| if is_mariadb { e } else { e.replace("\\'", "'") });
    let upper = extra.to_ascii_uppercase();
    column.is_computed_stored =
        upper.contains("STORED GENERATED") || upper.contains("PERSISTENT GENERATED");
    // Both are part of the column as MODIFY restates it; left out, a change of type silently
    // dropped AUTO_INCREMENT and wiped the comment.
    // AUTO_INCREMENT is the column's identity: the designer's field alone decides it, and the
    // DDL generator leaves the word out of the restated attributes.
    if upper.split_whitespace().any(|w| w == "AUTO_INCREMENT") {
        column.identity = Some(ColumnIdentity::default());
    }
    column.engine_attributes = Some(extra).filter(|e| !e.is_empty());
    column.comment = text(r, 6).filter(|c| !c.is_empty());
    // Only a collation other than the table's default is the column's own.
    column.collation = text(r, 8).filter(|c| !c.is_empty());
    Some(column)
}

/// Recognizes the time functions MySQL 5.7 reports as a default without the marker 8.0 adds;
/// quoted, CURRENT_TIMESTAMP became a string, and MySQL rejected it (1067).
fn is_expression_default(raw: &str) -> bool {
    let upper = raw.trim().to_ascii_uppercase();
    [
        "CURRENT_TIMESTAMP",
        "NOW(",
        "LOCALTIMESTAMP",
        "LOCALTIME",
        "CURRENT_DATE",
        "CURRENT_TIME",
    ]
    .iter()
    .any(|p| upper.starts_with(p))
}

/// Turns a reported default back into the expression that declares it.
pub fn default_for(
    raw: &str,
    data_type: &str,
    extra: &str,
    is_mariadb: bool,
    dialect: &dyn Dialect,
) -> String {
    // MariaDB already quotes a literal default and reports an expression such as
    // current_timestamp() bare, with no marker; quoting that turned it into a string the engine
    // rejects as a default. MySQL marks an expression default as generated.
    if is_mariadb || extra.to_ascii_uppercase().contains("DEFAULT_GENERATED") {
        return raw.to_string();
    }
    // MySQL reports a literal bare, so a character default is always quoted back, even one that
    // reads `NULL` or starts with a quote (a real NULL default arrives as no value at all). Only
    // a temporal type can hold a time function, which 5.7 reports without the marker.
    match data_type.to_ascii_lowercase().as_str() {
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set"
        | "binary" | "varbinary" => dialect.escape_literal(raw),
        "date" | "datetime" | "timestamp" | "time" | "year" => {
            if is_expression_default(raw) || raw.eq_ignore_ascii_case("NULL") {
                raw.to_string()
            } else {
                dialect.escape_literal(raw)
            }
        }
        _ => raw.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MySqlDialect;

    fn row(values: &[Option<&str>]) -> Vec<Value> {
        values
            .iter()
            .map(|v| v.map_or(Value::Null, |s| Value::Text(s.to_string())))
            .collect()
    }

    #[test]
    fn a_connection_lists_its_own_database_unless_all_are_shown() {
        let schemas = || {
            ["app", "logs", "shop"]
                .map(|n| MetadataNode::new(format!("schema:{n}"), n, MetadataNodeKind::Schema))
                .to_vec()
        };
        let mut d = ConnectionDescriptor {
            id: uuid::Uuid::nil(),
            display_name: "x".into(),
            provider_id: gogosql_abstractions::ProviderId::new("mysql"),
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        // No database named: every one, none marked.
        let all = own_database_roots(schemas(), &d);
        assert_eq!(all.len(), 3);
        assert!(!all.iter().any(MetadataNode::is_connection_database));
        // A database named: that one only, marked.
        d.parameters.insert("Database".into(), "SHOP".into());
        let own = own_database_roots(schemas(), &d);
        assert_eq!(own.len(), 1);
        assert!(own[0].is_connection_database());
        // "Show all databases": every one, the own marked.
        gogosql_abstractions::connection_options::set_show_all_databases(&mut d, true);
        let shown = own_database_roots(schemas(), &d);
        let marked: Vec<&str> = shown
            .iter()
            .filter(|n| n.is_connection_database())
            .map(|n| n.name.as_str())
            .collect();
        assert_eq!((shown.len(), marked), (3, vec!["shop"]));
    }

    #[test]
    fn indexes_are_read_with_kind_prefix_and_expression() {
        let rows = vec![
            row(&[
                Some("ft"),
                Some("1"),
                Some("body"),
                None,
                None,
                Some("FULLTEXT"),
                None,
            ]),
            row(&[
                Some("ix"),
                Some("0"),
                Some("name"),
                Some("A"),
                Some("10"),
                Some("BTREE"),
                None,
            ]),
            row(&[
                Some("ix"),
                Some("0"),
                None,
                Some("D"),
                None,
                Some("BTREE"),
                Some("lower(`code`)"),
            ]),
            row(&[
                Some("sp"),
                Some("1"),
                Some("g"),
                Some("A"),
                Some("32"),
                Some("SPATIAL"),
                None,
            ]),
        ];
        let indexes = index_definitions(&rows);
        assert_eq!(indexes[0].kind, IndexKind::FullText);
        assert!(!indexes[0].is_unique);
        assert!(indexes[1].is_unique);
        assert_eq!(indexes[1].columns[0].prefix_length, Some(10));
        assert_eq!(
            indexes[1].columns[1].expression.as_deref(),
            Some("lower(`code`)")
        );
        assert!(indexes[1].columns[1].is_descending);
        assert_eq!(indexes[2].kind, IndexKind::Spatial);
        assert_eq!(indexes[2].columns[0].prefix_length, None);
        let create = "CREATE TABLE `t` (\n  `body` text,\n  FULLTEXT KEY `ft` (`body`) /*!50100 WITH PARSER `ngram` */ \n) ENGINE=InnoDB";
        assert_eq!(fulltext_parser(create, "ft").as_deref(), Some("ngram"));
        assert_eq!(fulltext_parser(create, "other"), None);
    }

    #[test]
    fn a_string_default_is_quoted_back_and_an_expression_is_not() {
        let d = MySqlDialect::instance();
        assert_eq!(
            default_for("abc", "varchar", "", false, d.as_ref()),
            "'abc'"
        );
        assert_eq!(
            default_for("C:\\x", "varchar", "", false, d.as_ref()),
            "'C:\\\\x'"
        );
        assert_eq!(default_for("0", "int", "", false, d.as_ref()), "0");
        assert_eq!(
            default_for("CURRENT_TIMESTAMP", "timestamp", "", false, d.as_ref()),
            "CURRENT_TIMESTAMP"
        );
        assert_eq!(
            default_for(
                "(now() + 1)",
                "datetime",
                "DEFAULT_GENERATED",
                false,
                d.as_ref()
            ),
            "(now() + 1)"
        );
        assert_eq!(
            default_for("'abc'", "varchar", "", true, d.as_ref()),
            "'abc'"
        );
        assert_eq!(
            default_for("current_timestamp()", "timestamp", "", true, d.as_ref()),
            "current_timestamp()"
        );
    }

    #[test]
    fn a_character_default_is_always_quoted_on_mysql() {
        let d = MySqlDialect::instance();
        assert_eq!(
            default_for("NULL", "varchar", "", false, d.as_ref()),
            "'NULL'"
        );
        assert_eq!(default_for("'x", "varchar", "", false, d.as_ref()), "'''x'");
        assert_eq!(
            default_for("CURRENT_TIMESTAMP", "varchar", "", false, d.as_ref()),
            "'CURRENT_TIMESTAMP'"
        );
        assert_eq!(
            default_for("2024-01-01", "date", "", false, d.as_ref()),
            "'2024-01-01'"
        );
    }

    #[test]
    fn a_collation_other_than_the_tables_is_read() {
        let d = MySqlDialect::instance();
        let cells = |collation| {
            row(&[
                Some("name"),
                Some("varchar(20)"),
                Some("YES"),
                None,
                Some("varchar"),
                Some(""),
                Some(""),
                Some(""),
                collation,
            ])
        };
        let read = |collation| design_column_for(&cells(collation), false, false, d.as_ref());
        assert_eq!(
            read(Some("utf8mb4_bin")).unwrap().collation.as_deref(),
            Some("utf8mb4_bin")
        );
        assert_eq!(read(None).unwrap().collation, None);
    }

    #[test]
    fn the_declared_type_auto_increment_comment_and_generation_are_kept() {
        let d = MySqlDialect::instance();
        let column = design_column_for(
            &row(&[
                Some("id"),
                Some("int unsigned"),
                Some("NO"),
                None,
                Some("int"),
                Some("auto_increment"),
                Some("the key"),
                Some(""),
            ]),
            false,
            false,
            d.as_ref(),
        )
        .unwrap();
        assert_eq!(column.type_name, "int unsigned");
        assert!(!column.is_nullable);
        assert_eq!(column.engine_attributes.as_deref(), Some("auto_increment"));
        assert!(
            column.identity.is_some(),
            "AUTO_INCREMENT is read as the identity"
        );
        assert_eq!(column.comment.as_deref(), Some("the key"));
        assert_eq!(column.computed_expression, None);

        let generated = design_column_for(
            &row(&[
                Some("g"),
                Some("varchar(10)"),
                Some("YES"),
                None,
                Some("varchar"),
                Some("STORED GENERATED"),
                Some(""),
                Some("concat(\\'a\\',`b`)"),
            ]),
            false,
            false,
            d.as_ref(),
        )
        .unwrap();
        assert_eq!(
            generated.computed_expression.as_deref(),
            Some("concat('a',`b`)")
        );
        assert!(generated.is_computed_stored);
        assert_eq!(generated.comment, None);
    }

    #[test]
    fn old_mariadb_reports_literal_defaults_bare() {
        assert!(mariadb_quotes_defaults("10.2.7-MariaDB"));
        assert!(mariadb_quotes_defaults("11.4.2-MariaDB-ubu2404"));
        assert!(!mariadb_quotes_defaults("10.2.6-MariaDB"));
        assert!(!mariadb_quotes_defaults("10.1.48-MariaDB"));
        let d = MySqlDialect::instance();
        let old = design_column_for(
            &row(&[
                Some("s"),
                Some("varchar(10)"),
                Some("YES"),
                Some("abc"),
                Some("varchar"),
                Some(""),
                Some(""),
                None,
            ]),
            true,
            false,
            d.as_ref(),
        )
        .unwrap();
        assert_eq!(old.default_expression.as_deref(), Some("'abc'"));
    }

    #[test]
    fn the_hooks_hide_system_schemas_and_find_versioned_tables() {
        let hooks = MySqlHooks;
        assert!(hooks.system_schemas().contains(&"performance_schema"));
        assert!(hooks.base_table_types().contains(&"SYSTEM VERSIONED"));
        let query = hooks.foreign_key_query(MySqlDialect::instance().as_ref(), "");
        assert!(query.contains("referenced_table_name IS NOT NULL"));
        assert!(query.contains("@p0") && query.contains("@p1"));
    }
}
