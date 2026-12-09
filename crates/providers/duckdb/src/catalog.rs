//! Reads the DuckDB catalogue through the standard information schema.

use gogosql_abstractions::{
    ColumnDefinition, ForeignKeyDefinition, GgsResult, IndexColumn, IndexDefinition, MetadataNode,
    MetadataNodeKind, StoredIndex, TableConstraintDefinition, TableDependents, Value,
};
use gogosql_data::DriverConnection;
use gogosql_data::information_schema::{
    InformationSchemaCatalog, InformationSchemaHooks, query_rows, text,
};
use gogosql_sql::{Dialect, TokenKind};

/// Template Method: the hooks where DuckDB's information schema differs from the standard.
#[derive(Default)]
pub struct DuckDbCatalogHooks;

/// The DuckDB catalogue reader.
pub type DuckDbCatalogReader = InformationSchemaCatalog<DuckDbCatalogHooks>;

/// A new DuckDB catalogue reader.
pub fn catalog_reader() -> DuckDbCatalogReader {
    InformationSchemaCatalog(DuckDbCatalogHooks)
}

impl InformationSchemaHooks for DuckDbCatalogHooks {
    fn collations_query(&self) -> Option<&'static str> {
        Some("SELECT collname FROM pragma_collations() ORDER BY collname")
    }

    fn system_schemas(&self) -> &[&str] {
        &["information_schema", "pg_catalog"]
    }

    /// DuckDB's information schema has no routines view; the folder only ever failed.
    fn supports_routines(&self) -> bool {
        false
    }

    /// DuckDB lists the comment set by `COMMENT ON COLUMN` in its information schema.
    fn column_comment_expression(&self) -> &'static str {
        "column_comment"
    }

    fn sequences_query(&self, dialect: &dyn Dialect) -> Option<String> {
        Some(format!(
            "SELECT sequence_name\nFROM duckdb_sequences()\nWHERE schema_name = {} AND database_name = current_database() AND NOT temporary\nORDER BY sequence_name",
            self.parameter_name(dialect, 0)
        ))
    }

    fn find_objects_query(&self) -> Option<String> {
        Some(
            "SELECT table_schema, table_name, CASE WHEN table_type = 'VIEW' THEN 'V' ELSE 'T' END\n\
             FROM information_schema.tables\n\
             WHERE table_catalog = current_database() AND table_schema NOT IN ('information_schema', 'pg_catalog')\n\
             AND lower(table_name) LIKE {p0} ESCAPE '!'\n\
             ORDER BY table_name LIMIT {limit}"
                .into(),
        )
    }

    /// DuckDB always lists its own `system` and `temp` catalogues next to the user's database.
    fn resolve_catalog(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
    ) -> GgsResult<Option<String>> {
        Ok(conn
            .query_strings("SELECT current_database()", &[])?
            .into_iter()
            .next())
    }

    /// From `duckdb_constraints()`: DuckDB's referential_constraints view has neither the table
    /// a key belongs to nor its rules. DuckDB knows no referential actions, so none are lost.
    fn read_foreign_keys(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<ForeignKeyDefinition>> {
        let rows = query_rows(
            self,
            conn,
            dialect,
            &format!(
                "SELECT constraint_name, referenced_table,\n       \
                 array_to_string(constraint_column_names, chr(31)),\n       \
                 array_to_string(referenced_column_names, chr(31))\n\
                 FROM duckdb_constraints()\n\
                 WHERE schema_name = {} AND table_name = {} AND database_name = current_database()\n  \
                 AND constraint_type = 'FOREIGN KEY'\n\
                 ORDER BY constraint_index",
                self.parameter_name(dialect, 0),
                self.parameter_name(dialect, 1)
            ),
            &[
                Value::Text(schema.to_string()),
                Value::Text(name.to_string()),
            ],
        )?;
        let split = |s: String| -> Vec<String> {
            s.split('\u{1f}')
                .filter(|c| !c.is_empty())
                .map(str::to_string)
                .collect()
        };
        Ok(rows
            .iter()
            .filter_map(|r| {
                let name = text(r, 0).unwrap_or_default();
                Some(ForeignKeyDefinition {
                    deferral: Default::default(),
                    match_kind: Default::default(),
                    original_name: Some(name.clone()),
                    name,
                    columns: split(text(r, 2)?),
                    // DuckDB keys reference a table of the same schema.
                    referenced_schema: Some(schema.to_string()).filter(|s| !s.is_empty()),
                    referenced_table: text(r, 1)?,
                    referenced_columns: split(text(r, 3)?),
                    on_delete: Default::default(),
                    on_update: Default::default(),
                })
            })
            .collect())
    }

    /// The information schema shows a generated column as an ordinary one, so its expression is
    /// read from the CREATE TABLE statement `duckdb_tables()` keeps: without it a rebuild would
    /// write the column back as a plain one holding its last values. DuckDB generates on read
    /// only (VIRTUAL).
    fn read_design_columns(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<ColumnDefinition>> {
        let mut columns = gogosql_data::information_schema::read_design_columns(
            self, conn, dialect, schema, name,
        )?;
        let Some(created) = read_table_sql(self, conn, dialect, schema, name)? else {
            return Ok(columns);
        };
        let stored = gogosql_sql::ddl_reader::read_stored_table(
            &created,
            Some(crate::DuckDbDialect::instance().splitter_options()),
        );
        for column in &mut columns {
            // The collation, which no catalogue function reports, is in the statement too.
            column.collation = stored
                .column(&column.name)
                .and_then(|c| c.collation.clone())
                .filter(|c| !c.eq_ignore_ascii_case("binary"));
            if let Some((expression, is_stored)) = stored
                .column(&column.name)
                .and_then(|c| c.generated.clone())
            {
                column.computed_expression = Some(expression);
                column.is_computed_stored = is_stored;
                // A generated column takes no default; whatever the schema showed is its rule.
                column.default_expression = None;
            }
        }
        Ok(columns)
    }

    /// The tables whose foreign keys reference this one: DuckDB can neither drop such a table
    /// nor drop their keys, so a rebuild must know of them before it starts.
    fn read_dependents(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        schema: &str,
        name: &str,
    ) -> GgsResult<TableDependents> {
        let rows = query_rows(
            self,
            conn,
            dialect,
            &format!(
                "SELECT DISTINCT schema_name, table_name\n\
                 FROM duckdb_constraints()\n\
                 WHERE constraint_type = 'FOREIGN KEY' AND database_name = current_database()\n  \
                 AND schema_name = {} AND referenced_table = {} AND table_name <> {}\n\
                 ORDER BY 1, 2",
                self.parameter_name(dialect, 0),
                self.parameter_name(dialect, 1),
                self.parameter_name(dialect, 2)
            ),
            &[
                Value::Text(schema.to_string()),
                Value::Text(name.to_string()),
                Value::Text(name.to_string()),
            ],
        )?;
        // Each referencing table is read in full (its own referencing tables included), so a
        // rebuild can take it down and put it back. DuckDB adds foreign keys only in CREATE
        // TABLE, to tables that already exist, so the references cannot form a cycle.
        let mut referencing_definitions = Vec::new();
        for r in &rows {
            let (Some(table_schema), Some(table)) = (text(r, 0), text(r, 1)) else {
                continue;
            };
            let mut node = MetadataNode::new(
                format!("{table_schema}.{table}"),
                table.clone(),
                MetadataNodeKind::Table,
            );
            node.schema_name = Some(table_schema);
            if let Some(definition) =
                gogosql_data::information_schema::table_definition(self, conn, dialect, &node)?
            {
                referencing_definitions.push(definition);
            }
        }
        Ok(TableDependents {
            referencing_definitions,
            referencing_tables: rows
                .iter()
                .filter_map(|r| {
                    let table = text(r, 1)?;
                    Some(match text(r, 0).filter(|s| s != "main" && !s.is_empty()) {
                        Some(schema) => format!("{schema}.{table}"),
                        None => table,
                    })
                })
                .collect(),
            indexes: read_stored_indexes(self, conn, dialect, schema, name)?
                .into_iter()
                .map(|(_, stored)| stored)
                .collect(),
            ..Default::default()
        })
    }

    /// From `duckdb_indexes()`, whose statement is parsed for its column list (DuckDB lists
    /// the columns only as expression text). An index on an expression is listed with the
    /// plain columns it names; its statement, kept with the dependents, brings it back whole.
    fn read_indexes(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<IndexDefinition>> {
        Ok(read_stored_indexes(self, conn, dialect, schema, name)?
            .into_iter()
            .map(|(index, _)| index)
            .collect())
    }

    /// From `duckdb_constraints()`: the information schema has no CHECK text in DuckDB.
    fn read_constraints(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<TableConstraintDefinition>> {
        let rows = query_rows(
            self,
            conn,
            dialect,
            &format!(
                "SELECT constraint_type, constraint_name, expression,\n       \
                 array_to_string(constraint_column_names, chr(31))\n\
                 FROM duckdb_constraints()\n\
                 WHERE schema_name = {} AND table_name = {} AND database_name = current_database()\n  \
                 AND constraint_type IN ('CHECK', 'UNIQUE')\n\
                 ORDER BY constraint_index",
                self.parameter_name(dialect, 0),
                self.parameter_name(dialect, 1)
            ),
            &[
                Value::Text(schema.to_string()),
                Value::Text(name.to_string()),
            ],
        )?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                let name = text(r, 1).unwrap_or_default();
                Some(match text(r, 0)?.as_str() {
                    "CHECK" => TableConstraintDefinition::check(name, text(r, 2)?),
                    _ => TableConstraintDefinition::unique(
                        name,
                        text(r, 3)?
                            .split('\u{1f}')
                            .filter(|c| !c.is_empty())
                            .map(str::to_string)
                            .collect(),
                    ),
                })
            })
            .collect())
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
        read_view_sql(self, conn, dialect, node)
    }
}

/// The table's indexes (other than the key's), each with its description for the designer and
/// the statement DuckDB keeps for it.
fn read_stored_indexes(
    hooks: &DuckDbCatalogHooks,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    schema: &str,
    name: &str,
) -> GgsResult<Vec<(IndexDefinition, StoredIndex)>> {
    let rows = query_rows(
        hooks,
        conn,
        dialect,
        &format!(
            "SELECT index_name, is_unique, sql\n\
             FROM duckdb_indexes()\n\
             WHERE schema_name = {} AND table_name = {} AND database_name = current_database()\n  \
             AND NOT is_primary AND sql IS NOT NULL\n\
             ORDER BY index_name",
            hooks.parameter_name(dialect, 0),
            hooks.parameter_name(dialect, 1)
        ),
        &[
            Value::Text(schema.to_string()),
            Value::Text(name.to_string()),
        ],
    )?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let name = text(r, 0)?;
            let sql = text(r, 2)?;
            let parsed = index_columns(&sql);
            let index = IndexDefinition {
                included_columns: Vec::new(),
                owner: Default::default(),
                original_name: Some(name.clone()),
                name: name.clone(),
                is_unique: matches!(r.get(1), Some(Value::Bool(true))),
                columns: parsed.clone().unwrap_or_default(),
                ..Default::default()
            };
            let stored = StoredIndex {
                name,
                create_sql: sql,
                described_exactly: parsed.is_some(),
            };
            Some((index, stored))
        })
        .collect())
}

/// The statement a view was created with. An attached database may have a view of the same
/// name in its own main schema, hence the database filter.
pub fn read_view_sql(
    hooks: &DuckDbCatalogHooks,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    node: &MetadataNode,
) -> GgsResult<Option<String>> {
    let rows = query_rows(
        hooks,
        conn,
        dialect,
        &format!(
            "SELECT sql\nFROM duckdb_views()\nWHERE schema_name = {} AND view_name = {} AND database_name = current_database()",
            hooks.parameter_name(dialect, 0),
            hooks.parameter_name(dialect, 1)
        ),
        &[
            Value::Text(
                node.schema_name
                    .clone()
                    .unwrap_or_else(|| "main".to_string()),
            ),
            Value::Text(node.name.clone()),
        ],
    )?;
    Ok(rows.first().and_then(|r| text(r, 0)))
}

/// The statement a table was created with, as `duckdb_tables()` keeps it.
fn read_table_sql(
    hooks: &DuckDbCatalogHooks,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    schema: &str,
    name: &str,
) -> GgsResult<Option<String>> {
    let rows = query_rows(
        hooks,
        conn,
        dialect,
        &format!(
            "SELECT sql\nFROM duckdb_tables()\nWHERE schema_name = {} AND table_name = {} AND database_name = current_database()",
            hooks.parameter_name(dialect, 0),
            hooks.parameter_name(dialect, 1)
        ),
        &[
            Value::Text(schema.to_string()),
            Value::Text(name.to_string()),
        ],
    )?;
    Ok(rows.first().and_then(|r| text(r, 0)))
}

/// The statement a sequence was created with, as `duckdb_sequences()` keeps it.
pub fn read_sequence_sql(
    hooks: &DuckDbCatalogHooks,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    node: &MetadataNode,
) -> GgsResult<Option<String>> {
    let rows = query_rows(
        hooks,
        conn,
        dialect,
        &format!(
            "SELECT sql\nFROM duckdb_sequences()\nWHERE schema_name = {} AND sequence_name = {} AND database_name = current_database()",
            hooks.parameter_name(dialect, 0),
            hooks.parameter_name(dialect, 1)
        ),
        &[
            Value::Text(
                node.schema_name
                    .clone()
                    .unwrap_or_else(|| "main".to_string()),
            ),
            Value::Text(node.name.clone()),
        ],
    )?;
    Ok(rows.first().and_then(|r| text(r, 0)))
}

/// The columns of `CREATE [UNIQUE] INDEX name ON table (a, "b c" DESC)`; `None` when one of
/// them is an expression rather than a column.
pub fn index_columns(sql: &str) -> Option<Vec<IndexColumn>> {
    // The list is the first parenthesis after `ON <table>`; the dialect's tokenizer skips any
    // `(` inside a quoted index or table name.
    let dialect = crate::dialect::DuckDbDialect::instance();
    let tokens = gogosql_sql::tokenizer::tokenize(sql, Some(dialect.splitter_options()));
    let on = tokens
        .iter()
        .position(|t| t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case("ON"))?;
    let open = tokens[on..]
        .iter()
        .find(|t| t.kind == TokenKind::Punctuation && t.text == "(")?
        .start;
    let close = sql.rfind(')').filter(|&close| close > open)?;
    let list = sql.get(open + 1..close)?;
    let mut columns = Vec::new();
    for item in split_top_level(list) {
        let item = item.trim();
        let (name, rest) = if let Some(quoted) = item.strip_prefix('"') {
            // A doubled quote is a quote inside the name.
            let mut name = String::new();
            let mut chars = quoted.char_indices().peekable();
            let mut end = None;
            while let Some((i, c)) = chars.next() {
                if c == '"' {
                    if chars.peek().is_some_and(|&(_, n)| n == '"') {
                        chars.next();
                        name.push('"');
                    } else {
                        end = Some(i);
                        break;
                    }
                } else {
                    name.push(c);
                }
            }
            (name, quoted[end? + 1..].trim())
        } else {
            let end = item.find(char::is_whitespace).unwrap_or(item.len());
            let name = &item[..end];
            if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                return None;
            }
            (name.to_string(), item[end..].trim())
        };
        let is_descending = match rest.to_ascii_uppercase().as_str() {
            "" | "ASC" => false,
            "DESC" => true,
            _ => return None,
        };
        columns.push(IndexColumn {
            name,
            is_descending,
            ..Default::default()
        });
    }
    (!columns.is_empty()).then_some(columns)
}

fn split_top_level(list: &str) -> Vec<&str> {
    let (mut depth, mut quoted, mut start, mut out) = (0, false, 0, Vec::new());
    for (i, c) in list.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                out.push(&list[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&list[start..]);
    out
}
