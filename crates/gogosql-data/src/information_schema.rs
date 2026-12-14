//! Shared INFORMATION_SCHEMA readers that engines with a standard catalogue reuse.
//!
//! SQL Server, MySQL, PostgreSQL and DuckDB all expose the standard information schema, so the
//! tree shape, the column details and the folder layout are written once here. Template Method:
//! an engine implements [`InformationSchemaHooks`], overriding only what it genuinely does
//! differently, and either wraps it in [`InformationSchemaCatalog`] (a ready [`CatalogReader`]) or
//! calls the free functions from its own reader.
//!
//! Node ids: `schema:<name>` for a schema, `<schema id>/tables|views|routines` for its folders,
//! `<folder id>/<name>` for an object and `<object id>/col:<name>` for a column.

use crate::driver::{DriverConnection, Parameter};
use crate::provider::CatalogReader;
use gogosql_abstractions::{
    ColumnDefinition, ConnectionDescriptor, DetailProperty, DetailTable, ForeignKeyAction,
    ForeignKeyDefinition, GgsResult, IndexColumn, IndexDefinition, MetadataNode, MetadataNodeKind,
    ObjectDetail, RoutineDefinition, RoutineParameter, RoutineParameterDirection, TableDefinition,
    Value,
};
use gogosql_sql::Dialect;

pub const SCHEMA_PREFIX: &str = "schema:";
pub const TABLES_SUFFIX: &str = "/tables";
pub const VIEWS_SUFFIX: &str = "/views";
pub const ROUTINES_SUFFIX: &str = "/routines";
pub const SEQUENCES_SUFFIX: &str = "/sequences";

/// Which information-schema view a type name is read from; each spells the type's columns
/// differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeSource {
    /// `information_schema.columns`.
    Column,
    /// `information_schema.routines`, the return type.
    RoutineReturn,
    /// `information_schema.parameters`.
    Parameter,
}

/// PostgreSQL's real name for a type the information schema reports only as `USER-DEFINED` or
/// `ARRAY` (an enum, a composite, `integer[]`), and a domain's own name rather than its base
/// type's: the `udt_*`/`domain_*` columns resolved through `format_type`, falling back to
/// `data_type` whenever they do not resolve.
pub fn postgresql_type_expression(source: TypeSource) -> String {
    let regtype = |schema: &str, name: &str| {
        format!(
            "pg_catalog.format_type(pg_catalog.to_regtype(pg_catalog.quote_ident({schema}) || '.' || pg_catalog.quote_ident({name})), NULL)"
        )
    };
    let udt = match source {
        TypeSource::Column | TypeSource::Parameter => regtype("udt_schema", "udt_name"),
        TypeSource::RoutineReturn => regtype("type_udt_schema", "type_udt_name"),
    };
    let domain = match source {
        TypeSource::Column => format!(
            "WHEN domain_name IS NOT NULL THEN {} ",
            regtype("domain_schema", "domain_name")
        ),
        _ => String::new(),
    };
    format!(
        "COALESCE(CASE {domain}WHEN data_type IN ('USER-DEFINED', 'ARRAY') THEN {udt} END, data_type)"
    )
}

/// The engine-specific parts of an information-schema catalogue.
pub trait InformationSchemaHooks: Send + Sync {
    /// Schemas that hold engine internals and are hidden from the tree.
    fn system_schemas(&self) -> &[&str];

    /// Whether this engine reports routines.
    fn supports_routines(&self) -> bool {
        true
    }

    /// The query behind [`CatalogReader::find_objects`], in the shape
    /// [`crate::provider::run_find_query`] runs; `None` leaves the search unsupported.
    fn find_objects_query(&self) -> Option<String> {
        None
    }

    /// The query listing the collations a column can take, one name per row in the first
    /// column (see [`CatalogReader::collations`]); `None` where the engine lists none.
    fn collations_query(&self) -> Option<&'static str> {
        None
    }

    /// The catalogue this session is attached to, when the engine reports more than one through
    /// its information schema. DuckDB always lists its own `system` and `temp` catalogues next to
    /// the user's database, so without this the tree shows several schemas with the same name.
    fn resolve_catalog(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
    ) -> GgsResult<Option<String>> {
        Ok(None)
    }

    /// The query listing the sequence names of the schema bound as the first parameter
    /// ([`Self::parameter_name`] 0), for an engine that has sequences outside the standard
    /// views; `None` (the default) shows no Sequences folder.
    fn sequences_query(&self, _dialect: &dyn Dialect) -> Option<String> {
        None
    }

    /// The table types reported for a table the user owns, as opposed to a view. MariaDB reports a
    /// system-versioned table as SYSTEM VERSIONED, and such a table was missing from the tree.
    fn base_table_types(&self) -> &[&str] {
        &["BASE TABLE"]
    }

    /// The placeholder written into the SQL for the parameter at `index`.
    fn parameter_name(&self, dialect: &dyn Dialect, index: usize) -> String {
        dialect.parameter_reference(&format!("p{index}"))
    }

    /// The name the parameter at `index` is bound under; separate because some drivers want the
    /// sigil that appears in the SQL text and others reject it.
    fn parameter_binding_name(&self, dialect: &dyn Dialect, index: usize) -> String {
        dialect.parameter_binding_name(&format!("p{index}"))
    }

    /// The quoted, qualified name used when scripting or querying an object.
    fn qualify(&self, dialect: &dyn Dialect, schema: &str, name: &str) -> String {
        dialect.qualified_name(Some(schema).filter(|s| !s.is_empty()), name)
    }

    /// Spells a declared type the way the engine would accept it back.
    fn format_declared_type(&self, declared: &DeclaredType) -> String {
        format_declared_type(declared)
    }

    /// The table's own indexes, which the information schema does not describe at all. An engine
    /// that says nothing shows no index in the designer rather than an empty list it would then
    /// offer to drop.
    fn read_indexes(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _schema: &str,
        _name: &str,
    ) -> GgsResult<Vec<IndexDefinition>> {
        Ok(Vec::new())
    }

    /// The table's CHECK and UNIQUE constraints for the designer; none by default.
    fn read_constraints(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _schema: &str,
        _name: &str,
    ) -> GgsResult<Vec<gogosql_abstractions::TableConstraintDefinition>> {
        Ok(Vec::new())
    }

    /// What depends on the table from outside (referencing tables, views), for engines that
    /// rebuild a table to change it; nothing by default.
    fn read_dependents(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _schema: &str,
        _name: &str,
    ) -> GgsResult<gogosql_abstractions::TableDependents> {
        Ok(Default::default())
    }

    /// The table's columns for the designer; an engine whose information schema leaves
    /// something out (generation expressions, say) completes them here.
    fn read_design_columns(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<ColumnDefinition>> {
        read_design_columns(self, conn, dialect, schema, name)
    }

    /// The table's foreign keys for the designer.
    fn read_foreign_keys(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        schema: &str,
        name: &str,
    ) -> GgsResult<Vec<ForeignKeyDefinition>> {
        read_foreign_keys(self, conn, dialect, schema, name)
    }

    /// The query listing a table's foreign keys as referencing column, referenced table and
    /// referenced column, bound to the schema and the table name in that order.
    ///
    /// The referenced side is found through the unique constraint the key points at, matched by
    /// position. The shortcut through `constraint_column_usage` is wrong on two counts: SQL Server
    /// lists the referencing columns there, and a composite key comes back as every pairing of its
    /// columns instead of the pairs it is made of.
    ///
    /// `catalog_filter` is empty or an ` AND <column> = <parameter>` clause on
    /// [`Self::foreign_key_catalog_column`] (the session's catalogue, bound third), to be appended
    /// to the WHERE clause.
    fn foreign_key_query(&self, dialect: &dyn Dialect, catalog_filter: &str) -> String {
        format!(
            "SELECT kcu.column_name, pk.table_name, pk.column_name\n\
             FROM information_schema.referential_constraints rc\n\
             JOIN information_schema.key_column_usage kcu\n  \
               ON kcu.constraint_schema = rc.constraint_schema\n \
              AND kcu.constraint_name = rc.constraint_name\n\
             JOIN information_schema.key_column_usage pk\n  \
               ON pk.constraint_schema = rc.unique_constraint_schema\n \
              AND pk.constraint_name = rc.unique_constraint_name\n \
              AND pk.ordinal_position = kcu.position_in_unique_constraint\n\
             WHERE kcu.table_schema = {} AND kcu.table_name = {}{catalog_filter}\n\
             ORDER BY kcu.constraint_name, kcu.ordinal_position",
            self.parameter_name(dialect, 0),
            self.parameter_name(dialect, 1)
        )
    }

    /// The column [`Self::foreign_key_query`] filters on to stay in the session's catalogue.
    fn foreign_key_catalog_column(&self) -> &str {
        "kcu.table_catalog"
    }

    /// The SQL expression naming a type in an information-schema view. The standard `data_type`
    /// says only `USER-DEFINED` or `ARRAY` for enums, domains, composite and array types, so an
    /// engine that knows better (PostgreSQL through `udt_name`/`format_type`, MySQL through
    /// `column_type`) answers with its own expression.
    fn type_expression(&self, source: TypeSource) -> String {
        let _ = source;
        "data_type".into()
    }

    /// The SQL expression reading a column's comment in `information_schema.columns`, which
    /// the standard does not define: `NULL` for an engine without one.
    fn column_comment_expression(&self) -> &'static str {
        "NULL"
    }

    /// The object's own definition, when the engine can report one.
    fn read_source(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _node: &MetadataNode,
    ) -> GgsResult<Option<String>> {
        Ok(None)
    }
}

/// What the information schema says about a column's declared type.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeclaredType {
    pub data_type: Option<String>,
    pub character_maximum_length: Option<i64>,
    pub numeric_precision: Option<i64>,
    pub numeric_scale: Option<i64>,
    pub datetime_precision: Option<i64>,
}

/// A [`CatalogReader`] over the information schema, shaped by `H`.
pub struct InformationSchemaCatalog<H: InformationSchemaHooks>(pub H);

impl<H: InformationSchemaHooks> CatalogReader for InformationSchemaCatalog<H> {
    fn roots(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        _descriptor: &ConnectionDescriptor,
    ) -> GgsResult<Vec<MetadataNode>> {
        load_roots(&self.0, conn, dialect)
    }
    fn children(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Vec<MetadataNode>> {
        load_children(&self.0, conn, dialect, node)
    }
    fn detail(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<ObjectDetail>> {
        detail(&self.0, conn, dialect, node)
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
            read_routine(&self.0, conn, dialect, node)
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
        table_definition(&self.0, conn, dialect, node)
    }
    fn collations(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
    ) -> GgsResult<Vec<String>> {
        match self.0.collations_query() {
            Some(sql) => conn.query_strings(sql, &[]),
            None => Ok(Vec::new()),
        }
    }
    fn find_objects(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        text: &str,
        limit: usize,
    ) -> GgsResult<Option<Vec<crate::provider::FoundObject>>> {
        match self.0.find_objects_query() {
            Some(sql) => {
                crate::provider::run_find_query(conn, dialect, &sql, text, limit).map(Some)
            }
            None => Ok(None),
        }
    }
}

// ---- value helpers ------------------------------------------------------------------------------

/// A cell as text; `None` for NULL.
pub fn text(row: &[Value], index: usize) -> Option<String> {
    row.get(index).and_then(Value::to_invariant_string)
}

/// A cell as text, empty for NULL.
pub fn text_or_empty(row: &[Value], index: usize) -> String {
    text(row, index).unwrap_or_default()
}

/// A cell as a whole number, whatever numeric shape the driver handed back.
pub fn int(row: &[Value], index: usize) -> Option<i64> {
    match row.get(index)? {
        Value::Int(i) => Some(*i),
        Value::UInt(u) => i64::try_from(*u).ok(),
        Value::Float(f) if f.is_finite() => Some(*f as i64),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Decimal(d) | Value::Text(d) => {
            let d = d.trim();
            d.parse::<i64>().ok().or_else(|| {
                d.parse::<f64>()
                    .ok()
                    .filter(|f| f.is_finite())
                    .map(|f| f as i64)
            })
        }
        _ => None,
    }
}

/// Runs a catalogue query with positional values bound as `p0`, `p1`, ...
pub fn query_rows<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    sql: &str,
    args: &[Value],
) -> GgsResult<Vec<Vec<Value>>> {
    let params: Vec<Parameter> = args
        .iter()
        .enumerate()
        .map(|(i, v)| (hooks.parameter_binding_name(dialect, i), v.clone()))
        .collect();
    Ok(conn.query(sql, &params)?.1)
}

fn txt(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// Restricts a query to the session's catalogue where the engine reports one: on DuckDB an
/// attached database and the temporary catalogue each have a `main` schema of their own, and a
/// same-named table there doubled every column of the one the user opened.
fn catalog_filter<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    column: &str,
    mut args: Vec<Value>,
) -> GgsResult<(String, Vec<Value>)> {
    match hooks.resolve_catalog(conn, dialect)? {
        None => Ok((String::new(), args)),
        Some(catalog) => {
            let filter = format!(
                " AND {column} = {}",
                hooks.parameter_name(dialect, args.len())
            );
            args.push(Value::Text(catalog));
            Ok((filter, args))
        }
    }
}

// ---- tree ---------------------------------------------------------------------------------------

pub fn load_roots<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
) -> GgsResult<Vec<MetadataNode>> {
    let rows = match hooks.resolve_catalog(conn, dialect)? {
        None => query_rows(
            hooks,
            conn,
            dialect,
            "SELECT schema_name FROM information_schema.schemata ORDER BY schema_name",
            &[],
        )?,
        Some(catalog) => query_rows(
            hooks,
            conn,
            dialect,
            &format!(
                "SELECT schema_name FROM information_schema.schemata WHERE catalog_name = {} ORDER BY schema_name",
                hooks.parameter_name(dialect, 0)
            ),
            &[Value::Text(catalog)],
        )?,
    };
    let system = hooks.system_schemas();
    Ok(rows
        .iter()
        .filter_map(|r| text(r, 0))
        .filter(|schema| !system.contains(&schema.as_str()))
        .map(|schema| {
            let mut node = MetadataNode::new(
                format!("{SCHEMA_PREFIX}{schema}"),
                schema.clone(),
                MetadataNodeKind::Schema,
            );
            node.qualified_name = Some(dialect.quote_identifier(&schema));
            node.schema_name = Some(schema);
            node.has_children = true;
            node
        })
        .collect())
}

pub fn load_children<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    node: &MetadataNode,
) -> GgsResult<Vec<MetadataNode>> {
    match node.kind {
        MetadataNodeKind::Schema => {
            let mut folders = vec![
                folder(node, TABLES_SUFFIX, "Metadata_Tables"),
                folder(node, VIEWS_SUFFIX, "Metadata_Views"),
            ];
            if hooks.supports_routines() {
                folders.push(folder(node, ROUTINES_SUFFIX, "Metadata_Routines"));
            }
            if hooks.sequences_query(dialect).is_some() {
                folders.push(folder(node, SEQUENCES_SUFFIX, "Metadata_Sequences"));
            }
            Ok(folders)
        }
        MetadataNodeKind::Folder if node.id.ends_with(TABLES_SUFFIX) => load_relations(
            hooks,
            conn,
            dialect,
            node,
            hooks.base_table_types(),
            MetadataNodeKind::Table,
        ),
        MetadataNodeKind::Folder if node.id.ends_with(VIEWS_SUFFIX) => load_relations(
            hooks,
            conn,
            dialect,
            node,
            &["VIEW"],
            MetadataNodeKind::View,
        ),
        MetadataNodeKind::Folder if node.id.ends_with(ROUTINES_SUFFIX) => {
            load_routines(hooks, conn, dialect, node)
        }
        MetadataNodeKind::Folder if node.id.ends_with(SEQUENCES_SUFFIX) => {
            load_sequences(hooks, conn, dialect, node)
        }
        MetadataNodeKind::Table | MetadataNodeKind::View => {
            load_column_nodes(hooks, conn, dialect, node)
        }
        _ => Ok(Vec::new()),
    }
}

fn load_sequences<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    parent: &MetadataNode,
) -> GgsResult<Vec<MetadataNode>> {
    let Some(sql) = hooks.sequences_query(dialect) else {
        return Ok(Vec::new());
    };
    let schema = parent.schema_name.clone().unwrap_or_default();
    Ok(query_rows(hooks, conn, dialect, &sql, &[txt(&schema)])?
        .iter()
        .filter_map(|r| text(r, 0))
        .map(|name| {
            let mut n = MetadataNode::new(
                MetadataNode::child_id(&parent.id, &name),
                name.clone(),
                MetadataNodeKind::Sequence,
            );
            n.parent_id = Some(parent.id.clone());
            n.qualified_name = Some(hooks.qualify(dialect, &schema, &name));
            n.schema_name = Some(schema.clone());
            n
        })
        .collect())
}

/// A folder node under `parent`.
pub fn folder(parent: &MetadataNode, suffix: &str, display_name_key: &str) -> MetadataNode {
    let mut f = MetadataNode::folder(
        format!("{}{suffix}", parent.id),
        display_name_key,
        Some(parent.id.clone()),
    );
    f.schema_name = parent.schema_name.clone();
    f
}

fn load_relations<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    parent: &MetadataNode,
    table_types: &[&str],
    kind: MetadataNodeKind,
) -> GgsResult<Vec<MetadataNode>> {
    let schema = parent.schema_name.clone().unwrap_or_default();
    // The schema first, then one parameter per table type, then the catalogue when there is one.
    let types: Vec<String> = (0..table_types.len())
        .map(|i| hooks.parameter_name(dialect, i + 1))
        .collect();
    let mut args = vec![txt(&schema)];
    args.extend(table_types.iter().map(|t| txt(t)));
    let (filter, args) = catalog_filter(hooks, conn, dialect, "table_catalog", args)?;
    let sql = format!(
        "SELECT table_name\nFROM information_schema.tables\nWHERE table_schema = {} AND table_type IN ({}){filter}\nORDER BY table_name",
        hooks.parameter_name(dialect, 0),
        types.join(", ")
    );
    Ok(query_rows(hooks, conn, dialect, &sql, &args)?
        .iter()
        .filter_map(|r| text(r, 0))
        .map(|name| {
            let mut n = MetadataNode::new(
                MetadataNode::child_id(&parent.id, &name),
                name.clone(),
                kind,
            );
            n.parent_id = Some(parent.id.clone());
            n.qualified_name = Some(hooks.qualify(dialect, &schema, &name));
            n.schema_name = Some(schema.clone());
            n.has_children = true;
            n
        })
        .collect())
}

fn load_routines<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    parent: &MetadataNode,
) -> GgsResult<Vec<MetadataNode>> {
    let schema = parent.schema_name.clone().unwrap_or_default();
    let (filter, args) =
        catalog_filter(hooks, conn, dialect, "routine_catalog", vec![txt(&schema)])?;
    let sql = format!(
        "SELECT routine_name, routine_type, specific_name\nFROM information_schema.routines\nWHERE routine_schema = {}{filter}\nORDER BY routine_name, specific_name",
        hooks.parameter_name(dialect, 0)
    );
    Ok(query_rows(hooks, conn, dialect, &sql, &args)?
        .iter()
        .filter_map(|r| {
            let name = text(r, 0)?;
            let kind = if text_or_empty(r, 1).eq_ignore_ascii_case("PROCEDURE") {
                MetadataNodeKind::Procedure
            } else {
                MetadataNodeKind::Function
            };
            let mut n = MetadataNode::new(
                MetadataNode::child_id(&parent.id, &name),
                name.clone(),
                kind,
            );
            n.parent_id = Some(parent.id.clone());
            n.qualified_name = Some(hooks.qualify(dialect, &schema, &name));
            n.schema_name = Some(schema.clone());
            // Overloads share a name; the specific name tells them apart when the routine is read.
            if let Some(specific) = text(r, 2) {
                n.attributes
                    .insert(SPECIFIC_NAME_ATTRIBUTE.to_string(), specific);
            }
            Some(n)
        })
        .collect())
}

/// The node attribute holding a routine's specific name (unique among overloads).
pub const SPECIFIC_NAME_ATTRIBUTE: &str = "specific_name";

/// One column as the tree and the properties panel show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSummary {
    pub name: String,
    pub type_name: String,
    pub is_nullable: bool,
    pub default: String,
}

/// The columns of a table or view, in ordinal order.
pub fn read_columns<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    schema: &str,
    name: &str,
) -> GgsResult<Vec<ColumnSummary>> {
    let (filter, args) = catalog_filter(
        hooks,
        conn,
        dialect,
        "table_catalog",
        vec![txt(schema), txt(name)],
    )?;
    let sql = format!(
        "SELECT column_name, {}, is_nullable, column_default\nFROM information_schema.columns\n\
         WHERE table_schema = {} AND table_name = {}{filter}\nORDER BY ordinal_position",
        hooks.type_expression(TypeSource::Column),
        hooks.parameter_name(dialect, 0),
        hooks.parameter_name(dialect, 1)
    );
    Ok(query_rows(hooks, conn, dialect, &sql, &args)?
        .iter()
        .filter_map(|r| {
            Some(ColumnSummary {
                name: text(r, 0)?,
                type_name: text_or_empty(r, 1),
                is_nullable: text(r, 2).is_some_and(|v| v.eq_ignore_ascii_case("YES")),
                default: text_or_empty(r, 3),
            })
        })
        .collect())
}

fn load_column_nodes<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    parent: &MetadataNode,
) -> GgsResult<Vec<MetadataNode>> {
    let schema = parent.schema_name.clone().unwrap_or_default();
    Ok(read_columns(hooks, conn, dialect, &schema, &parent.name)?
        .into_iter()
        .map(|c| {
            let mut n = MetadataNode::new(
                MetadataNode::child_id(&parent.id, &format!("col:{}", c.name)),
                c.name.clone(),
                MetadataNodeKind::Column,
            );
            n.parent_id = Some(parent.id.clone());
            n.schema_name = parent.schema_name.clone();
            n.annotation = Some(if c.is_nullable {
                c.type_name
            } else {
                format!("{} NOT NULL", c.type_name)
            });
            n
        })
        .collect())
}

// ---- properties panel ---------------------------------------------------------------------------

pub fn detail<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    node: &MetadataNode,
) -> GgsResult<Option<ObjectDetail>> {
    if !matches!(node.kind, MetadataNodeKind::Table | MetadataNodeKind::View) {
        return Ok(None);
    }
    let schema = node.schema_name.clone().unwrap_or_default();
    let columns = read_columns(hooks, conn, dialect, &schema, &node.name)?;
    let mut tables = vec![DetailTable {
        title_key: "Detail_Columns".into(),
        column_name_keys: [
            "Detail_Column",
            "Detail_Type",
            "Detail_Nullable",
            "Detail_Default",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        rows: columns
            .into_iter()
            .map(|c| {
                vec![
                    c.name,
                    c.type_name,
                    if c.is_nullable { "YES" } else { "NO" }.to_string(),
                    c.default,
                ]
            })
            .collect(),
    }];

    // Same-named tables in another catalogue (DuckDB's attached databases) must not add theirs.
    let (fk_filter, fk_args) = catalog_filter(
        hooks,
        conn,
        dialect,
        hooks.foreign_key_catalog_column(),
        vec![txt(&schema), txt(&node.name)],
    )?;
    let fk_rows = query_rows(
        hooks,
        conn,
        dialect,
        &hooks.foreign_key_query(dialect, &fk_filter),
        &fk_args,
    )?;
    if !fk_rows.is_empty() {
        tables.push(DetailTable {
            title_key: "Detail_ForeignKeys".into(),
            column_name_keys: [
                "Detail_Column",
                "Detail_ReferencedTable",
                "Detail_ReferencedColumn",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            rows: fk_rows
                .iter()
                .map(|r| (0..3).map(|i| text_or_empty(r, i)).collect())
                .collect(),
        });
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
        source: hooks.read_source(conn, dialect, node)?,
    }))
}

// ---- routines -----------------------------------------------------------------------------------

/// Reads a routine's signature from the information schema. A routine is looked up through its
/// specific name: PostgreSQL allows two functions to share a name and tells them apart only by it.
pub fn read_routine<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    node: &MetadataNode,
) -> GgsResult<Option<RoutineDefinition>> {
    let schema = node.schema_name.clone().unwrap_or_default();
    let p = |i| hooks.parameter_name(dialect, i);

    let routines = query_rows(
        hooks,
        conn,
        dialect,
        &format!(
            "SELECT routine_type, {}, specific_name\nFROM information_schema.routines\n\
             WHERE routine_schema = {} AND routine_name = {}\nORDER BY specific_name",
            hooks.type_expression(TypeSource::RoutineReturn),
            p(0),
            p(1)
        ),
        &[txt(&schema), txt(&node.name)],
    )?;
    // Overloads: the one the node names by its specific name, else the first in a stable order.
    // Their parameters are never merged.
    let wanted = node.attributes.get(SPECIFIC_NAME_ATTRIBUTE);
    let Some(first) = wanted
        .and_then(|w| {
            routines
                .iter()
                .find(|r| text(r, 2).as_deref() == Some(w.as_str()))
        })
        .or_else(|| routines.first())
    else {
        return Ok(None);
    };
    let specific = text(first, 2).unwrap_or_else(|| node.name.clone());

    let parameters = query_rows(
        hooks,
        conn,
        dialect,
        &format!(
            "SELECT parameter_name, {}, parameter_mode, ordinal_position\n\
             FROM information_schema.parameters\n\
             WHERE specific_schema = {} AND specific_name = {}\n\
             ORDER BY ordinal_position",
            hooks.type_expression(TypeSource::Parameter),
            p(0),
            p(1)
        ),
        &[txt(&schema), txt(&specific)],
    )?
    .iter()
    .map(|r| {
        let position = int(r, 3).unwrap_or(0);
        RoutineParameter {
            name: text_or_empty(r, 0),
            type_name: text_or_empty(r, 1),
            direction: direction_of(text(r, 2).as_deref(), position),
            position: usize::try_from(position).unwrap_or(0),
        }
    })
    .collect();

    Ok(Some(RoutineDefinition {
        name: node.name.clone(),
        schema_name: Some(schema).filter(|s| !s.is_empty()),
        is_function: !text_or_empty(first, 0).eq_ignore_ascii_case("PROCEDURE"),
        return_type_name: text(first, 1),
        parameters,
    }))
}

/// The direction the information schema reports for one parameter, shared by every engine that
/// reads it. A function's return value sits at position zero whatever its mode says: SQL Server
/// reports it with mode `OUT` (and `IS_RESULT = 'YES'`), the others with no mode.
pub fn direction_of(mode: Option<&str>, position: i64) -> RoutineParameterDirection {
    if position == 0 {
        return RoutineParameterDirection::Return;
    }
    match mode {
        Some(m) if m.eq_ignore_ascii_case("OUT") => RoutineParameterDirection::Out,
        Some(m) if m.eq_ignore_ascii_case("INOUT") => RoutineParameterDirection::InOut,
        _ => RoutineParameterDirection::In,
    }
}

// ---- table designer -----------------------------------------------------------------------------

pub fn table_definition<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    node: &MetadataNode,
) -> GgsResult<Option<TableDefinition>> {
    if node.kind != MetadataNodeKind::Table {
        return Ok(None);
    }
    let schema = node.schema_name.clone().unwrap_or_default();
    let columns = hooks.read_design_columns(conn, dialect, &schema, &node.name)?;
    // An engine that cannot describe the table says so, and the designer refuses to open rather
    // than showing an empty design that would generate a destructive script.
    if columns.is_empty() {
        return Ok(None);
    }
    let key = read_primary_key(hooks, conn, dialect, &schema, &node.name)?;
    let indexes = hooks.read_indexes(conn, dialect, &schema, &node.name)?;
    let foreign_keys = hooks.read_foreign_keys(conn, dialect, &schema, &node.name)?;
    let constraints = hooks.read_constraints(conn, dialect, &schema, &node.name)?;
    let dependents = hooks.read_dependents(conn, dialect, &schema, &node.name)?;

    Ok(Some(TableDefinition {
        storage: Default::default(),
        triggers: Vec::new(),
        dependents,
        name: node.name.clone(),
        schema_name: Some(schema).filter(|s| !s.is_empty()),
        columns: columns
            .into_iter()
            .map(|mut c| {
                // Exact: both names come from the same catalogue, and on a case-sensitive engine
                // "ID" and id are two columns.
                let position = key.iter().position(|k| *k == c.name);
                c.is_primary_key = position.is_some();
                c.key_ordinal = position.map(|p| p as u32);
                if c.original_name.is_none() {
                    c.original_name = Some(c.name.clone());
                }
                c
            })
            .collect(),
        indexes,
        foreign_keys,
        constraints,
    }))
}

/// The CHECK constraints of a table through `information_schema.check_constraints` (MySQL 8.0.16
/// and later, MariaDB). A server without that view reads none rather than failing the designer.
pub fn read_check_constraints<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    schema: &str,
    name: &str,
) -> Vec<gogosql_abstractions::TableConstraintDefinition> {
    let sql = format!(
        "SELECT tc.constraint_name, cc.check_clause\n\
         FROM information_schema.table_constraints tc\n\
         JOIN information_schema.check_constraints cc\n  \
           ON cc.constraint_schema = tc.constraint_schema AND cc.constraint_name = tc.constraint_name\n\
         WHERE tc.table_schema = {} AND tc.table_name = {} AND tc.constraint_type = 'CHECK'\n\
         ORDER BY tc.constraint_name",
        hooks.parameter_name(dialect, 0),
        hooks.parameter_name(dialect, 1)
    );
    query_rows(hooks, conn, dialect, &sql, &[txt(schema), txt(name)])
        .map(|rows| {
            rows.iter()
                .filter_map(|r| {
                    Some(gogosql_abstractions::TableConstraintDefinition::check(
                        text(r, 0)?,
                        text(r, 1)?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The columns in the shape the designer edits, with the declared type spelled the way the
/// engine would accept it back rather than the abstract name the information schema uses.
pub fn read_design_columns<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    schema: &str,
    name: &str,
) -> GgsResult<Vec<ColumnDefinition>> {
    let (filter, args) = catalog_filter(
        hooks,
        conn,
        dialect,
        "table_catalog",
        vec![txt(schema), txt(name)],
    )?;
    let sql = format!(
        "SELECT column_name, data_type, is_nullable, column_default,\n       \
         character_maximum_length, numeric_precision, numeric_scale, datetime_precision, {}, {}\n\
         FROM information_schema.columns\n\
         WHERE table_schema = {} AND table_name = {}{filter}\nORDER BY ordinal_position",
        hooks.type_expression(TypeSource::Column),
        hooks.column_comment_expression(),
        hooks.parameter_name(dialect, 0),
        hooks.parameter_name(dialect, 1)
    );
    Ok(query_rows(hooks, conn, dialect, &sql, &args)?
        .iter()
        .filter_map(|r| {
            let declared = DeclaredType {
                data_type: text(r, 1),
                character_maximum_length: int(r, 4),
                numeric_precision: int(r, 5),
                numeric_scale: int(r, 6),
                datetime_precision: int(r, 7),
            };
            // A type the standard columns cannot spell (an enum, a domain, an array) is taken
            // whole from the engine's own expression; lengths do not apply to it.
            let generic = declared.data_type.as_deref().is_none_or(|t| {
                t.eq_ignore_ascii_case("USER-DEFINED") || t.eq_ignore_ascii_case("ARRAY")
            });
            let type_name = match text(r, 8) {
                Some(own) if generic => own,
                _ => hooks.format_declared_type(&declared),
            };
            let mut c = ColumnDefinition::new(text(r, 0)?, type_name);
            c.is_nullable = text(r, 2).is_some_and(|v| v.eq_ignore_ascii_case("YES"));
            c.default_expression = text(r, 3);
            c.comment = text(r, 9).filter(|c| !c.trim().is_empty());
            // The name it was loaded under: without it a rename in the designer reads as a drop
            // and an add, and the column's data is lost.
            c.original_name = Some(c.name.clone());
            Some(c)
        })
        .collect())
}

/// The primary key's columns, in key order (the order is part of the key).
pub fn read_primary_key<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    schema: &str,
    name: &str,
) -> GgsResult<Vec<String>> {
    let (filter, args) = catalog_filter(
        hooks,
        conn,
        dialect,
        "tc.table_catalog",
        vec![txt(schema), txt(name)],
    )?;
    let sql = format!(
        "SELECT kcu.column_name\n\
         FROM information_schema.table_constraints tc\n\
         JOIN information_schema.key_column_usage kcu\n  \
           ON kcu.constraint_name = tc.constraint_name\n \
          AND kcu.constraint_schema = tc.constraint_schema\n \
          AND kcu.table_schema = tc.table_schema\n \
          AND kcu.table_name = tc.table_name\n\
         WHERE tc.constraint_type = 'PRIMARY KEY'\n  \
           AND tc.table_schema = {} AND tc.table_name = {}{filter}\n\
         ORDER BY kcu.ordinal_position",
        hooks.parameter_name(dialect, 0),
        hooks.parameter_name(dialect, 1)
    );
    Ok(query_rows(hooks, conn, dialect, &sql, &args)?
        .iter()
        .filter_map(|r| text(r, 0))
        .collect())
}

/// The foreign keys of a table through `key_column_usage.referenced_*` (MySQL's extension of the
/// standard); an engine without those columns overrides [`InformationSchemaHooks::read_foreign_keys`].
pub fn read_foreign_keys<H: InformationSchemaHooks + ?Sized>(
    hooks: &H,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    schema: &str,
    name: &str,
) -> GgsResult<Vec<ForeignKeyDefinition>> {
    // Same-named tables in another catalogue (DuckDB's attached databases) must not add theirs.
    let (filter, args) = catalog_filter(
        hooks,
        conn,
        dialect,
        "k.table_catalog",
        vec![txt(schema), txt(name)],
    )?;
    let sql = format!(
        "SELECT k.constraint_name, k.column_name, k.referenced_table_schema,\n       \
         k.referenced_table_name, k.referenced_column_name, r.delete_rule, r.update_rule\n\
         FROM information_schema.key_column_usage k\n\
         JOIN information_schema.referential_constraints r\n  \
           ON r.constraint_schema = k.constraint_schema\n \
          AND r.constraint_name = k.constraint_name\n \
          AND r.table_name = k.table_name\n\
         WHERE k.table_schema = {} AND k.table_name = {}{filter}\n  \
           AND k.referenced_table_name IS NOT NULL\n\
         ORDER BY k.constraint_name, k.ordinal_position",
        hooks.parameter_name(dialect, 0),
        hooks.parameter_name(dialect, 1)
    );
    let rows = query_rows(hooks, conn, dialect, &sql, &args)?;
    Ok(group_foreign_keys(rows.iter().filter_map(|r| {
        Some(ForeignKeyRow {
            name: text(r, 0)?,
            column: text(r, 1)?,
            referenced_schema: text(r, 2),
            referenced_table: text(r, 3)?,
            referenced_column: text(r, 4)?,
            on_delete: action_of(text(r, 5).as_deref()),
            on_update: action_of(text(r, 6).as_deref()),
            ..Default::default()
        })
    })))
}

/// One column pair of a foreign key, as catalogues report them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ForeignKeyRow {
    pub name: String,
    pub column: String,
    pub referenced_schema: Option<String>,
    pub referenced_table: String,
    pub referenced_column: String,
    pub on_delete: ForeignKeyAction,
    pub on_update: ForeignKeyAction,
    pub deferral: gogosql_abstractions::ForeignKeyDeferral,
    pub match_kind: gogosql_abstractions::ForeignKeyMatch,
}

/// A foreign key of another table that points at a table: the table that holds it and the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferencingKey {
    pub schema: Option<String>,
    pub table: String,
    pub key: ForeignKeyDefinition,
}

/// Turns the flat rows of the keys pointing at a table — the referencing table's schema and
/// name, then one row per column pair — into one [`ReferencingKey`] per key. The rows must
/// arrive ordered by table, key and column position.
pub fn group_referencing_keys(
    rows: impl IntoIterator<Item = (Option<String>, String, ForeignKeyRow)>,
) -> Vec<ReferencingKey> {
    let mut tables: Vec<(Option<String>, String, Vec<ForeignKeyRow>)> = Vec::new();
    for (schema, table, row) in rows {
        match tables.last_mut() {
            Some((s, t, list)) if *s == schema && *t == table => list.push(row),
            _ => tables.push((schema, table, vec![row])),
        }
    }
    tables
        .into_iter()
        .flat_map(|(schema, table, rows)| {
            group_foreign_keys(rows)
                .into_iter()
                .map(move |key| ReferencingKey {
                    schema: schema.clone(),
                    table: table.clone(),
                    key,
                })
        })
        .collect()
}

/// Turns the flat rows a catalogue reports a foreign key as — one per column pair — into one
/// definition per key. The rows must arrive ordered by key and by column position.
pub fn group_foreign_keys(
    rows: impl IntoIterator<Item = ForeignKeyRow>,
) -> Vec<ForeignKeyDefinition> {
    let mut keys: Vec<ForeignKeyDefinition> = Vec::new();
    for row in rows {
        match keys.iter_mut().find(|k| k.name == row.name) {
            Some(key) => {
                key.columns.push(row.column);
                key.referenced_columns.push(row.referenced_column);
            }
            None => keys.push(ForeignKeyDefinition {
                deferral: row.deferral,
                match_kind: row.match_kind,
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

/// One indexed column, as catalogues report them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexRow {
    pub index: String,
    pub is_unique: bool,
    pub column: String,
    pub is_descending: bool,
}

/// Turns the flat rows every catalogue reports an index as — one per indexed column — into one
/// definition per index. The rows must arrive ordered by index and by column position.
pub fn group_indexes(rows: impl IntoIterator<Item = IndexRow>) -> Vec<IndexDefinition> {
    let mut indexes: Vec<IndexDefinition> = Vec::new();
    for row in rows {
        let column = IndexColumn {
            name: row.column,
            is_descending: row.is_descending,
            ..Default::default()
        };
        match indexes.iter_mut().find(|i| i.name == row.index) {
            Some(index) => index.columns.push(column),
            // Loaded from the table, so editing the name is a rename rather than a drop of the
            // index and a new one beside it.
            None => indexes.push(IndexDefinition {
                included_columns: Vec::new(),
                owner: Default::default(),
                original_name: Some(row.index.clone()),
                name: row.index,
                is_unique: row.is_unique,
                columns: vec![column],
                ..Default::default()
            }),
        }
    }
    indexes
}

/// Reads one referential action as the standard spells it.
pub fn action_of(rule: Option<&str>) -> ForeignKeyAction {
    rule.map_or(ForeignKeyAction::NoAction, ForeignKeyAction::parse)
}

/// Spells a declared type the way the engine would accept it back. A length is written only for
/// the types that take one: SQL Server reports a length for xml, text and image as well, and
/// `xml(max)` or `text(2147483647)` is a type no engine accepts back.
pub fn format_declared_type(declared: &DeclaredType) -> String {
    let type_name = declared
        .data_type
        .clone()
        .unwrap_or_else(|| "varchar".to_string());

    // DuckDB already reports DECIMAL(18,2) whole; appending the precision again doubled it.
    if type_name.contains('(') {
        return type_name;
    }

    if let Some(length) = declared.character_maximum_length
        && takes_length(&type_name)
    {
        // A negative length is how an unbounded column is reported; the bare type is the one
        // spelling every engine accepts, and an engine with its own word for it overrides this.
        return if length < 0 {
            type_name
        } else {
            format!("{type_name}({length})")
        };
    }

    let lower = type_name.to_lowercase();
    if let Some(precision) = declared.numeric_precision
        && (lower.contains("decimal") || lower.contains("numeric"))
    {
        return format!(
            "{type_name}({precision},{})",
            declared.numeric_scale.unwrap_or(0)
        );
    }
    type_name
}

fn takes_length(type_name: &str) -> bool {
    let lower = type_name.to_lowercase();
    lower.contains("char")
        || lower.contains("binary")
        || matches!(lower.as_str(), "bit" | "bit varying" | "varbit")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn referencing_rows_group_into_one_key_per_table_and_name() {
        let row = |name: &str, column: &str, referenced: &str| ForeignKeyRow {
            name: name.into(),
            column: column.into(),
            referenced_table: "customer".into(),
            referenced_column: referenced.into(),
            ..Default::default()
        };
        let keys = group_referencing_keys([
            (Some("s".into()), "orders".into(), row("fk_a", "cust", "id")),
            (
                Some("s".into()),
                "orders".into(),
                row("fk_a", "region", "region"),
            ),
            (
                Some("s".into()),
                "orders".into(),
                row("fk_b", "payer", "id"),
            ),
            (Some("s".into()), "visits".into(), row("fk_a", "cust", "id")),
        ]);
        let shape: Vec<(&str, &str, usize)> = keys
            .iter()
            .map(|k| (k.table.as_str(), k.key.name.as_str(), k.key.columns.len()))
            .collect();
        assert_eq!(
            shape,
            [
                ("orders", "fk_a", 2),
                ("orders", "fk_b", 1),
                ("visits", "fk_a", 1)
            ]
        );
        assert_eq!(keys[0].key.referenced_columns, ["id", "region"]);
    }
    use crate::driver::{CommandOptions, DriverColumn, DriverResult};
    use crate::testing::TestDialect;
    use gogosql_abstractions::{CancellationToken, GgsResult, ServerInfo, ValueKind};

    struct Hooks;
    impl InformationSchemaHooks for Hooks {
        fn system_schemas(&self) -> &[&str] {
            &["information_schema"]
        }
    }

    /// Answers each catalogue query by the table it reads.
    struct Catalogue {
        log: Vec<(String, Vec<Parameter>)>,
    }

    fn rows(values: Vec<Vec<Value>>) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
        let width = values.first().map_or(1, Vec::len);
        let columns = (0..width)
            .map(|i| DriverColumn::new(format!("c{i}"), "TEXT", ValueKind::Text))
            .collect();
        Ok((
            vec![DriverResult::Rows {
                columns,
                rows: values,
                truncated: false,
                describes_source: false,
            }],
            vec![],
        ))
    }

    fn t(s: &str) -> Value {
        Value::Text(s.into())
    }

    impl DriverConnection for Catalogue {
        fn run(
            &mut self,
            sql: &str,
            params: &[Parameter],
            _options: &CommandOptions,
            _cancel: &CancellationToken,
        ) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
            self.log.push((sql.to_string(), params.to_vec()));
            if sql.contains("information_schema.schemata") {
                return rows(vec![vec![t("information_schema")], vec![t("main")]]);
            }
            if sql.contains("information_schema.tables") {
                return rows(vec![vec![t("people")]]);
            }
            if sql.contains("PRIMARY KEY") {
                return rows(vec![vec![t("id")]]);
            }
            if sql.contains("referenced_table_name IS NOT NULL") {
                return rows(vec![
                    vec![
                        t("fk"),
                        t("a"),
                        Value::Null,
                        t("other"),
                        t("x"),
                        t("CASCADE"),
                        t("NO ACTION"),
                    ],
                    vec![
                        t("fk"),
                        t("b"),
                        Value::Null,
                        t("other"),
                        t("y"),
                        t("CASCADE"),
                        t("NO ACTION"),
                    ],
                ]);
            }
            if sql.contains("character_maximum_length") {
                return rows(vec![
                    vec![
                        t("id"),
                        t("int"),
                        t("NO"),
                        Value::Null,
                        Value::Null,
                        Value::Int(32),
                        Value::Int(0),
                        Value::Null,
                    ],
                    vec![
                        t("name"),
                        t("varchar"),
                        t("YES"),
                        Value::Null,
                        Value::Int(50),
                        Value::Null,
                        Value::Null,
                        Value::Null,
                    ],
                    vec![
                        t("price"),
                        t("decimal"),
                        t("YES"),
                        t("0"),
                        Value::Null,
                        Value::Int(10),
                        Value::Int(2),
                        Value::Null,
                    ],
                    vec![
                        t("tags"),
                        t("ARRAY"),
                        t("YES"),
                        Value::Null,
                        Value::Int(50),
                        Value::Null,
                        Value::Null,
                        Value::Null,
                        t("text[]"),
                    ],
                ]);
            }
            rows(vec![])
        }
        fn server_info(&mut self) -> GgsResult<ServerInfo> {
            Ok(ServerInfo::new("x", "1", "db"))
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
    fn system_schemas_are_hidden_and_ids_are_hierarchical() {
        let mut conn = Catalogue { log: vec![] };
        let roots = load_roots(&Hooks, &mut conn, &TestDialect).unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].id, "schema:main");
        let folders = load_children(&Hooks, &mut conn, &TestDialect, &roots[0]).unwrap();
        assert_eq!(
            folders.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(),
            vec![
                "schema:main/tables",
                "schema:main/views",
                "schema:main/routines"
            ]
        );
        let tables = load_children(&Hooks, &mut conn, &TestDialect, &folders[0]).unwrap();
        assert_eq!(tables[0].id, "schema:main/tables/people");
        assert_eq!(
            tables[0].qualified_name.as_deref(),
            Some("\"main\".\"people\"")
        );
        let (sql, params) = conn.log.last().unwrap();
        assert!(sql.contains("table_type IN (@p1)"));
        assert_eq!(params[1], ("@p1".to_string(), t("BASE TABLE")));
    }

    #[test]
    fn a_table_definition_has_key_order_and_declared_types() {
        let mut conn = Catalogue { log: vec![] };
        let mut node = MetadataNode::new(
            "schema:main/tables/people",
            "people",
            MetadataNodeKind::Table,
        );
        node.schema_name = Some("main".into());
        let def = table_definition(&Hooks, &mut conn, &TestDialect, &node)
            .unwrap()
            .unwrap();
        assert_eq!(def.columns[0].type_name, "int");
        assert!(def.columns[0].is_primary_key);
        assert_eq!(def.columns[0].key_ordinal, Some(0));
        assert_eq!(def.columns[1].type_name, "varchar(50)");
        assert_eq!(def.columns[2].type_name, "decimal(10,2)");
        assert_eq!(def.columns[2].default_expression.as_deref(), Some("0"));
        // ARRAY says nothing; the engine's own expression names the type.
        assert_eq!(def.columns[3].type_name, "text[]");
        assert_eq!(def.foreign_keys.len(), 1);
        assert_eq!(def.foreign_keys[0].columns, vec!["a", "b"]);
        assert_eq!(def.foreign_keys[0].on_delete, ForeignKeyAction::Cascade);
    }

    struct CatalogueHooks;
    impl InformationSchemaHooks for CatalogueHooks {
        fn system_schemas(&self) -> &[&str] {
            &["information_schema"]
        }
        fn resolve_catalog(
            &self,
            _conn: &mut dyn DriverConnection,
            _dialect: &dyn Dialect,
        ) -> GgsResult<Option<String>> {
            Ok(Some("db1".into()))
        }
        fn type_expression(&self, source: TypeSource) -> String {
            postgresql_type_expression(source)
        }
    }

    #[test]
    fn the_detail_panel_uses_the_type_hook_and_filters_foreign_keys_by_catalogue() {
        let mut conn = Catalogue { log: vec![] };
        let mut node = MetadataNode::new(
            "schema:main/tables/people",
            "people",
            MetadataNodeKind::Table,
        );
        node.schema_name = Some("main".into());
        detail(&CatalogueHooks, &mut conn, &TestDialect, &node).unwrap();
        let (columns_sql, _) = conn
            .log
            .iter()
            .find(|(sql, _)| sql.contains("information_schema.columns"))
            .unwrap();
        assert!(columns_sql.contains("udt_name") && columns_sql.contains("format_type"));
        let (fk_sql, fk_params) = conn
            .log
            .iter()
            .find(|(sql, _)| sql.contains("referential_constraints"))
            .unwrap();
        assert!(fk_sql.contains("AND kcu.table_catalog = @p2"), "{fk_sql}");
        assert_eq!(fk_params[2], ("@p2".to_string(), t("db1")));
    }

    #[test]
    fn the_default_type_expression_is_data_type() {
        assert_eq!(Hooks.type_expression(TypeSource::Column), "data_type");
        let pg = postgresql_type_expression(TypeSource::Column);
        assert!(pg.contains("domain_name") && pg.ends_with("data_type)"));
        let ret = postgresql_type_expression(TypeSource::RoutineReturn);
        assert!(ret.contains("type_udt_name") && !ret.contains("domain_name"));
    }

    #[test]
    fn declared_types_are_spelled_back() {
        let d = |t: &str, len: Option<i64>| DeclaredType {
            data_type: Some(t.into()),
            character_maximum_length: len,
            ..Default::default()
        };
        assert_eq!(format_declared_type(&d("xml", Some(-1))), "xml");
        assert_eq!(format_declared_type(&d("text", Some(2147483647))), "text");
        assert_eq!(format_declared_type(&d("nvarchar", Some(-1))), "nvarchar");
        assert_eq!(
            format_declared_type(&d("DECIMAL(18,2)", None)),
            "DECIMAL(18,2)"
        );
    }

    #[test]
    fn routine_directions() {
        assert_eq!(direction_of(None, 0), RoutineParameterDirection::Return);
        assert_eq!(
            direction_of(Some("OUT"), 0),
            RoutineParameterDirection::Return
        );
        assert_eq!(direction_of(Some("OUT"), 1), RoutineParameterDirection::Out);
        assert_eq!(
            direction_of(Some("INOUT"), 2),
            RoutineParameterDirection::InOut
        );
        assert_eq!(direction_of(Some("IN"), 1), RoutineParameterDirection::In);
    }

    #[test]
    fn indexes_are_grouped() {
        let rows = vec![
            IndexRow {
                index: "ix".into(),
                is_unique: true,
                column: "a".into(),
                is_descending: false,
            },
            IndexRow {
                index: "ix".into(),
                is_unique: true,
                column: "b".into(),
                is_descending: true,
            },
        ];
        let ix = group_indexes(rows);
        assert_eq!(ix.len(), 1);
        assert_eq!(ix[0].columns.len(), 2);
        assert_eq!(ix[0].original_name.as_deref(), Some("ix"));
    }
}
