//! Reads the Oracle catalogue from the `ALL_*` dictionary views. Oracle has no
//! information schema, and its schemas are database users, so the tree's top level is the set of
//! owners that actually hold objects rather than every account on the instance.
//!
//! Strategy: one [`CatalogReader`] per engine; caching lives in the session.

use crate::util::{int, text};
use gogosql_abstractions::{
    ColumnDefinition, ColumnIdentity, ConnectionDescriptor, DetailProperty, DetailTable,
    ForeignKeyAction, ForeignKeyDeferral, ForeignKeyDefinition, ForeignKeyMatch, GgsResult,
    IndexColumn, IndexDefinition, MetadataNode, MetadataNodeKind, ObjectDetail, RoutineDefinition,
    RoutineParameter, RoutineParameterDirection, TableDefinition, Value,
};
use gogosql_data::{CatalogReader, DriverConnection};
use gogosql_sql::Dialect;
use regex::Regex;
use std::sync::LazyLock;

pub const SCHEMA_PREFIX: &str = "owner:";
pub const TABLES_SUFFIX: &str = "/tables";
pub const VIEWS_SUFFIX: &str = "/views";
pub const ROUTINES_SUFFIX: &str = "/routines";
pub const SEQUENCES_SUFFIX: &str = "/sequences";
pub const PACKAGES_SUFFIX: &str = "/packages";
pub const TRIGGERS_SUFFIX: &str = "/triggers";
/// The attribute naming the package a specification or body node belongs to.
pub const PACKAGE_ATTRIBUTE: &str = "package";

/// The specification and body nodes under a package node, for the object types found
/// (`PACKAGE`, `PACKAGE BODY`).
fn package_parts(package: &MetadataNode, object_types: &[String]) -> Vec<MetadataNode> {
    [
        ("PACKAGE", "spec", "PACKAGE SPEC"),
        ("PACKAGE BODY", "body", "PACKAGE BODY"),
    ]
    .into_iter()
    .filter(|(t, _, _)| object_types.iter().any(|o| o == t))
    .map(|(_, suffix, annotation)| {
        let mut n = MetadataNode::new(
            format!("{}/{suffix}", package.id),
            package.name.clone(),
            MetadataNodeKind::Procedure,
        );
        n.parent_id = Some(package.id.clone());
        n.schema_name = package.schema_name.clone();
        n.qualified_name = package.qualified_name.clone();
        n.annotation = Some(annotation.to_string());
        n.attributes
            .insert(PACKAGE_ATTRIBUTE.to_string(), package.name.clone());
        n
    })
    .collect()
}

#[derive(Debug, Default)]
pub struct OracleCatalog;

fn s(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn p(name: &str, value: &str) -> (String, Value) {
    (name.to_string(), s(value))
}

fn col(row: &[Value], i: usize) -> String {
    text(row.get(i)).unwrap_or_default()
}

fn qualify(dialect: &dyn Dialect, owner: &str, name: &str) -> String {
    format!(
        "{}.{}",
        dialect.quote_identifier(owner),
        dialect.quote_identifier(name)
    )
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

/// Whether a check condition is the `"COL" IS NOT NULL` Oracle keeps for a NOT NULL column.
fn is_not_null_check(condition: &str) -> bool {
    let c = condition.trim();
    let Some(column) = c.strip_suffix("IS NOT NULL").map(str::trim) else {
        return false;
    };
    column.len() >= 2
        && column.starts_with('"')
        && column.ends_with('"')
        && !column[1..column.len() - 1].contains('"')
}

/// A package is filed with the routines; the scripter tells it apart by its annotation.
fn map_kind(object_type: &str, fallback: MetadataNodeKind) -> MetadataNodeKind {
    match object_type {
        "FUNCTION" => MetadataNodeKind::Function,
        "PROCEDURE" | "PACKAGE" => MetadataNodeKind::Procedure,
        "TRIGGER" => MetadataNodeKind::Trigger,
        _ => fallback,
    }
}

impl OracleCatalog {
    fn objects(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        parent: &MetadataNode,
        object_types: &[&str],
        kind: MetadataNodeKind,
    ) -> GgsResult<Vec<MetadataNode>> {
        let owner = parent.schema_name.clone().unwrap_or_default();
        // The owner occupies the first slot, so the object types start at one.
        let placeholders: Vec<String> =
            (1..=object_types.len()).map(|i| format!(":p{i}")).collect();
        let mut params = vec![p("p0", &owner)];
        params.extend(
            object_types
                .iter()
                .enumerate()
                .map(|(i, t)| p(&format!("p{}", i + 1), t)),
        );
        let (_, rows) = conn.query(
            &format!(
                "SELECT object_name, object_type FROM all_objects WHERE owner = :p0 AND object_type IN ({}) ORDER BY object_name",
                placeholders.join(", ")
            ),
            &params,
        )?;
        Ok(rows
            .iter()
            .map(|row| {
                let (name, object_type) = (col(row, 0), col(row, 1));
                let mut node = MetadataNode::new(
                    MetadataNode::child_id(&parent.id, &name),
                    name.clone(),
                    map_kind(&object_type, kind),
                );
                node.parent_id = Some(parent.id.clone());
                node.schema_name = Some(owner.clone());
                node.qualified_name = Some(qualify(dialect, &owner, &name));
                node.has_children =
                    matches!(kind, MetadataNodeKind::Table | MetadataNodeKind::View)
                        || object_type == "PACKAGE";
                node.annotation = (kind == MetadataNodeKind::Procedure).then_some(object_type);
                node
            })
            .collect())
    }

    /// CHECK constraints (not the ones Oracle writes for NOT NULL) and UNIQUE constraints.
    /// `search_condition_vc` (12c) is read where it exists; `search_condition` is a LONG.
    fn constraints(
        conn: &mut dyn DriverConnection,
        owner: &str,
        name: &str,
    ) -> GgsResult<Vec<gogosql_abstractions::TableConstraintDefinition>> {
        use gogosql_abstractions::{TableConstraintDefinition, TableConstraintKind};
        let params = [p("p0", owner), p("p1", name)];
        let sql = |condition: &str| {
            format!(
                "SELECT c.constraint_name, c.constraint_type, {condition}, cc.column_name \
                 FROM all_constraints c \
                 LEFT JOIN all_cons_columns cc ON c.constraint_type = 'U' AND cc.owner = c.owner \
                   AND cc.constraint_name = c.constraint_name \
                 WHERE c.owner = :p0 AND c.table_name = :p1 AND c.constraint_type IN ('C', 'U') \
                 ORDER BY c.constraint_name, cc.position"
            )
        };
        let rows = match conn.query(&sql("c.search_condition_vc"), &params) {
            Ok((_, rows)) => rows,
            Err(error) if is_missing_dictionary_object(&error) => {
                conn.query(&sql("c.search_condition"), &params)?.1
            }
            Err(error) => return Err(error),
        };
        let mut out: Vec<TableConstraintDefinition> = Vec::new();
        for r in &rows {
            let constraint = col(r, 0);
            if col(r, 1) == "C" {
                let condition = col(r, 2);
                if !is_not_null_check(&condition) {
                    out.push(TableConstraintDefinition::check(constraint, condition));
                }
                continue;
            }
            match out.last_mut() {
                Some(last)
                    if last.kind == TableConstraintKind::Unique && last.name == constraint =>
                {
                    last.columns.push(col(r, 3))
                }
                _ => out.push(TableConstraintDefinition::unique(
                    constraint,
                    vec![col(r, 3)],
                )),
            }
        }
        Ok(out)
    }

    fn columns(
        conn: &mut dyn DriverConnection,
        owner: &str,
        name: &str,
    ) -> GgsResult<Vec<(String, String, bool, String)>> {
        let (_, rows) = conn.query(
            "SELECT column_name, data_type, nullable, data_default FROM all_tab_columns \
             WHERE owner = :p0 AND table_name = :p1 ORDER BY column_id",
            &[p("p0", owner), p("p1", name)],
        )?;
        Ok(rows
            .iter()
            .map(|r| (col(r, 0), col(r, 1), col(r, 2) == "Y", col(r, 3)))
            .collect())
    }

    /// Oracle records what happens on delete and nothing else: it has no ON UPDATE.
    fn foreign_keys(
        conn: &mut dyn DriverConnection,
        owner: &str,
        name: &str,
    ) -> GgsResult<Vec<ForeignKeyDefinition>> {
        let (_, rows) = conn.query(
            "SELECT c.constraint_name, cc.column_name, rc.owner, rc.table_name, rcc.column_name, c.delete_rule, \
                    c.deferrable, c.deferred \
             FROM all_constraints c \
             JOIN all_cons_columns cc ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name \
             JOIN all_constraints rc ON rc.owner = c.r_owner AND rc.constraint_name = c.r_constraint_name \
             JOIN all_cons_columns rcc ON rcc.owner = rc.owner AND rcc.constraint_name = rc.constraint_name \
              AND rcc.position = cc.position \
             WHERE c.owner = :p0 AND c.table_name = :p1 AND c.constraint_type = 'R' \
             ORDER BY c.constraint_name, cc.position",
            &[p("p0", owner), p("p1", name)],
        )?;
        let mut keys: Vec<ForeignKeyDefinition> = Vec::new();
        for r in &rows {
            let key_name = col(r, 0);
            match keys.iter_mut().find(|k| k.name == key_name) {
                Some(key) => {
                    key.columns.push(col(r, 1));
                    key.referenced_columns.push(col(r, 4));
                }
                None => keys.push(ForeignKeyDefinition {
                    deferral: ForeignKeyDeferral::from_flags(
                        col(r, 6).eq_ignore_ascii_case("DEFERRABLE"),
                        col(r, 7).eq_ignore_ascii_case("DEFERRED"),
                    ),
                    match_kind: ForeignKeyMatch::Simple,
                    original_name: Some(key_name.clone()),
                    name: key_name,
                    columns: vec![col(r, 1)],
                    referenced_schema: text(r.get(2)),
                    referenced_table: col(r, 3),
                    referenced_columns: vec![col(r, 4)],
                    on_delete: ForeignKeyAction::parse(&col(r, 5)),
                    on_update: ForeignKeyAction::NoAction,
                }),
            }
        }
        Ok(keys)
    }

    /// Oracle backs a primary key and a unique constraint with an index of its own; those are
    /// left out, since dropping one is refused while the constraint stands. Only plain indexes
    /// are read: a function-based or a domain index cannot be restated from its columns.
    fn indexes(
        conn: &mut dyn DriverConnection,
        owner: &str,
        name: &str,
    ) -> GgsResult<Vec<IndexDefinition>> {
        // An index may belong to another user than the table's (a DBA's index on the table): it
        // keeps its owner, so the designer drops and recreates it in that schema. The backing
        // constraint belongs to the table's owner and is matched through its index_owner. A descending key makes the index FUNCTION-BASED NORMAL; it is
        // kept when every expression is a bare column.
        let (_, rows) = conn.query(
            "SELECT i.index_name, i.uniqueness, c.column_name, c.descend, i.index_type, c.column_position, i.owner \
             FROM all_indexes i \
             JOIN all_ind_columns c ON c.index_owner = i.owner AND c.index_name = i.index_name \
             WHERE i.table_owner = :p0 AND i.table_name = :p1 \
               AND i.index_type IN ('NORMAL', 'FUNCTION-BASED NORMAL') \
               AND NOT EXISTS (SELECT 1 FROM all_constraints k WHERE k.owner = i.table_owner \
                 AND k.table_name = i.table_name AND k.index_owner = i.owner AND k.index_name = i.index_name \
                 AND k.constraint_type IN ('P', 'U')) \
             ORDER BY i.index_name, c.column_position",
            &[p("p0", owner), p("p1", name)],
        )?;
        let expressions: Vec<(String, String, i64, String)> = if rows
            .iter()
            .any(|r| col(r, 4) != "NORMAL")
        {
            conn.query(
                    "SELECT index_owner, index_name, column_position, column_expression FROM all_ind_expressions \
                     WHERE table_owner = :p0 AND table_name = :p1",
                    &[p("p0", owner), p("p1", name)],
                )?
                .1
                .iter()
                .map(|r| (col(r, 0), col(r, 1), int(r.get(2)).unwrap_or(0), col(r, 3)))
                .collect()
        } else {
            Vec::new()
        };
        let mut rejected: Vec<String> = Vec::new();
        let rows: Vec<Vec<Value>> = rows
            .into_iter()
            .filter_map(|mut r| {
                if col(&r, 4) == "NORMAL" {
                    return Some(r);
                }
                let (index_owner, index_name, position) =
                    (col(&r, 6), col(&r, 0), int(r.get(5)).unwrap_or(0));
                let expression = expressions
                    .iter()
                    .find(|(o, n, pos, _)| {
                        *o == index_owner && *n == index_name && *pos == position
                    })
                    .map(|(.., e)| e.as_str());
                match expression {
                    // A plain column of a function-based index: its own name is already right.
                    None => Some(r),
                    Some(e) => match descending_key_column(e) {
                        Some(column) => {
                            r[2] = Value::Text(column);
                            Some(r)
                        }
                        None => {
                            rejected.push(index_name);
                            None
                        }
                    },
                }
            })
            .collect();
        let rows: Vec<Vec<Value>> = rows
            .into_iter()
            .filter(|r| !rejected.contains(&col(r, 0)))
            .collect();
        let mut indexes: Vec<IndexDefinition> = Vec::new();
        for r in &rows {
            let index_name = col(r, 0);
            let column = IndexColumn {
                name: col(r, 2),
                is_descending: col(r, 3).eq_ignore_ascii_case("DESC"),
                ..Default::default()
            };
            match indexes.iter_mut().find(|i| i.name == index_name) {
                Some(index) => index.columns.push(column),
                None => indexes.push(IndexDefinition {
                    included_columns: Vec::new(),
                    owner: Some(col(r, 6)).filter(|o| o.as_str() != owner),
                    original_name: Some(index_name.clone()),
                    name: index_name,
                    is_unique: col(r, 1).eq_ignore_ascii_case("UNIQUE"),
                    columns: vec![column],
                    ..Default::default()
                }),
            }
        }
        Ok(indexes)
    }
}

/// Spells an Oracle type the way a statement would declare it, from data_type, char_length,
/// data_precision and data_scale at ordinals 1 to 4, and, where the row has them, data_length
/// and char_used at ordinals 13 and 14.
pub fn format_oracle_type(row: &[Value]) -> String {
    let type_name = col(row, 1);
    let data_length = int(row.get(13));
    // The length in characters, not in bytes: an NVARCHAR2(100) takes 200 bytes, and reading the
    // byte length back would double the column the first time it was restated. CHAR and VARCHAR2
    // also say which semantics they were declared with, since the session default may differ.
    if type_name.contains("CHAR")
        && let Some(length) = int(row.get(2))
    {
        let national = type_name.starts_with('N');
        return match (national, col(row, 14).as_str()) {
            (false, "B") => format!("{type_name}({} BYTE)", data_length.unwrap_or(length)),
            (false, "C") => format!("{type_name}({length} CHAR)"),
            _ => format!("{type_name}({length})"),
        };
    }
    if matches!(type_name.as_str(), "RAW" | "UROWID")
        && let Some(length) = data_length
    {
        return format!("{type_name}({length})");
    }
    // FLOAT keeps its binary precision; data_precision holds it.
    if type_name == "FLOAT"
        && let Some(precision) = int(row.get(3))
    {
        return format!("FLOAT({precision})");
    }
    let (precision, scale) = (int(row.get(3)), int(row.get(4)));
    if type_name == "NUMBER" {
        // An INTEGER column is a NUMBER with no precision and a scale of zero. Reported as a bare
        // NUMBER it would turn into a floating decimal the first time it was restated.
        // `NUMBER(*, s)` likewise keeps its scale: dropped, it read as a floating decimal.
        if precision.is_none()
            && let Some(scale) = scale
        {
            return format!("NUMBER(*, {scale})");
        }
        if let Some(precision) = precision {
            return match scale.unwrap_or(0) {
                0 => format!("NUMBER({precision})"),
                scale => format!("NUMBER({precision}, {scale})"),
            };
        }
    }
    type_name
}

static IDENTITY_OPTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(START WITH|INCREMENT BY):\s*(-?\d+)").expect("valid pattern")
});

/// Reads `START WITH: 1, INCREMENT BY: 1, ...` from all_tab_identity_cols.identity_options.
pub fn identity_option(options: &str, name: &str) -> Option<i64> {
    IDENTITY_OPTION
        .captures_iter(options)
        .find(|c| c[1].eq_ignore_ascii_case(name))
        .and_then(|c| c[2].parse().ok())
}

/// One column of the designer's table. An identity and a virtual column both keep something in
/// data_default that is not a default (the sequence's NEXTVAL, the expression); scripted as
/// defaults, neither table could be created again from its own script.
pub fn read_design_column(row: &[Value]) -> ColumnDefinition {
    let stored_default = text(row.get(6))
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty());
    let is_identity = col(row, 9) == "YES";
    let is_virtual = col(row, 10) == "YES";
    let options = col(row, 12);
    let mut column = ColumnDefinition::new(col(row, 0), format_oracle_type(row));
    column.original_name = Some(column.name.clone());
    column.is_nullable = col(row, 5) == "Y";
    column.default_expression = if is_identity || is_virtual {
        None
    } else {
        stored_default.clone()
    };
    column.computed_expression = if is_virtual { stored_default } else { None };
    column.is_computed_stored = false;
    column.identity = is_identity.then(|| ColumnIdentity {
        always: col(row, 11) == "ALWAYS",
        seed: identity_option(&options, "START WITH").map(i128::from),
        increment: identity_option(&options, "INCREMENT BY").map(i128::from),
    });
    column.is_primary_key = int(row.get(7)) == Some(1);
    // The column's place in the key, which is not its place in the table.
    column.key_ordinal = int(row.get(8)).and_then(|k| u32::try_from(k).ok());
    column.comment = text(row.get(15)).filter(|c| !c.trim().is_empty());
    column.collation = text(row.get(16)).filter(|c| !c.trim().is_empty());
    column
}

/// What the server's data dictionary can tell the designer about a column, newest first: the
/// design query is tried at each level until the dictionary has what it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictionaryLevel {
    /// 12.2 and later: identity columns and column collations.
    Collations,
    /// 12.1: identity columns.
    Identity,
    /// Before 12c.
    Plain,
}

impl DictionaryLevel {
    pub const NEWEST_FIRST: [Self; 3] = [Self::Collations, Self::Identity, Self::Plain];
}

/// The designer's column query at a dictionary level. Ordinals match [`read_design_column`];
/// 13 and 14 are data_length and char_used, 15 the comment, 16 the column's collation when it
/// differs from its table's default.
pub fn design_columns_sql(level: DictionaryLevel) -> String {
    let (identity_select, identity_join) = if level != DictionaryLevel::Plain {
        (
            "c.identity_column, c.virtual_column, i.generation_type, i.identity_options",
            "LEFT JOIN all_tab_identity_cols i \
               ON i.owner = c.owner AND i.table_name = c.table_name AND i.column_name = c.column_name ",
        )
    } else {
        ("'NO', c.virtual_column, NULL, NULL", "")
    };
    let (collation_select, collation_join) = if level == DictionaryLevel::Collations {
        (
            "CASE WHEN c.collation <> t.default_collation THEN c.collation END",
            "LEFT JOIN all_tables t ON t.owner = c.owner AND t.table_name = c.table_name ",
        )
    } else {
        ("NULL", "")
    };
    format!(
        "SELECT c.column_name, c.data_type, c.char_length, c.data_precision, c.data_scale, \
                c.nullable, c.data_default, \
                CASE WHEN k.column_name IS NULL THEN 0 ELSE 1 END, \
                k.position, \
                {identity_select}, c.data_length, c.char_used, cm.comments, {collation_select} \
         FROM all_tab_cols c \
         {identity_join}{collation_join}\
         LEFT JOIN all_col_comments cm \
           ON cm.owner = c.owner AND cm.table_name = c.table_name AND cm.column_name = c.column_name \
         LEFT JOIN ( \
             SELECT cc.column_name, cc.position \
             FROM all_constraints con \
             JOIN all_cons_columns cc ON cc.constraint_name = con.constraint_name AND cc.owner = con.owner \
             WHERE con.constraint_type = 'P' AND con.owner = :p0 AND con.table_name = :p1 \
         ) k ON k.column_name = c.column_name \
         WHERE c.owner = :p0 AND c.table_name = :p1 AND c.hidden_column = 'NO' \
         ORDER BY c.column_id"
    )
}

/// ORA-00904 (invalid identifier) or ORA-00942 (no such table or view): a dictionary column or
/// view the server's release does not have.
fn is_missing_dictionary_object(error: &gogosql_abstractions::GgsError) -> bool {
    matches!(error, gogosql_abstractions::GgsError::Database { engine_code: Some(code), .. }
        if code == "ORA-00904" || code == "ORA-00942")
}

/// A procedure without arguments still has one all_arguments row, with no name and no type; it
/// is no argument. A function's return value (position 0) has no name either and is kept.
pub fn is_phantom_argument(name: Option<&str>, data_type: Option<&str>, position: i64) -> bool {
    position != 0 && name.is_none() && data_type.is_none()
}

/// The column a descending index key stands for: Oracle files `col DESC` as a function-based
/// index on the expression `"COL"`. `None` for a real expression, which cannot be restated
/// from columns.
pub fn descending_key_column(expression: &str) -> Option<String> {
    let e = expression.trim();
    let inner = e.strip_prefix('"')?.strip_suffix('"')?;
    (!inner.is_empty() && !inner.contains('"')).then(|| inner.to_string())
}

/// Accounts Oracle installs, for servers before 12c, whose dictionary cannot say which accounts
/// it maintains.
pub const SYSTEM_OWNERS: &[&str] = &[
    "SYS",
    "SYSTEM",
    "XDB",
    "OUTLN",
    "DBSNMP",
    "APPQOSSYS",
    "AUDSYS",
    "GSMADMIN_INTERNAL",
    "GSMCATUSER",
    "GSMUSER",
    "ORDSYS",
    "ORDPLUGINS",
    "ORDDATA",
    "SI_INFORMTN_SCHEMA",
    "MDSYS",
    "CTXSYS",
    "WMSYS",
    "LBACSYS",
    "OLAPSYS",
    "DVSYS",
    "DVF",
    "EXFSYS",
    "OJVMSYS",
    "DBSFWUSER",
    "REMOTE_SCHEDULER_AGENT",
    "SYSBACKUP",
    "SYSDG",
    "SYSKM",
    "SYSRAC",
    "SYS$UMF",
    "ANONYMOUS",
    "FLOWS_FILES",
    "APEX_PUBLIC_USER",
    "MGMT_VIEW",
    "SPATIAL_CSW_ADMIN_USR",
    "SPATIAL_WFS_ADMIN_USR",
    "MDDATA",
    "DIP",
    "ORACLE_OCM",
    "XS$NULL",
];

/// The condition on `owner` that keeps the users' own schemas: the accounts the dictionary does
/// not mark as Oracle-maintained (12c and later), or, on an older dictionary, the ones outside
/// [`SYSTEM_OWNERS`] and the APEX schemas.
pub fn owner_condition(maintained_flag: bool) -> String {
    if maintained_flag {
        return "owner IN (SELECT username FROM all_users WHERE oracle_maintained = 'N')".into();
    }
    let names: Vec<String> = SYSTEM_OWNERS.iter().map(|o| format!("'{o}'")).collect();
    format!(
        "owner NOT IN ({}) AND owner NOT LIKE 'APEX!_%' ESCAPE '!'",
        names.join(", ")
    )
}

/// Runs `template` with `{owners}` replaced by the user-schema condition; an 11g dictionary
/// without `oracle_maintained` (ORA-00904) is asked again with the fixed list. The one owner of
/// "which schemas are the system's".
fn with_user_owners<T>(template: &str, mut run: impl FnMut(&str) -> GgsResult<T>) -> GgsResult<T> {
    match run(&template.replace("{owners}", &owner_condition(true))) {
        Err(error) if is_missing_dictionary_object(&error) => {
            run(&template.replace("{owners}", &owner_condition(false)))
        }
        outcome => outcome,
    }
}

impl CatalogReader for OracleCatalog {
    fn referencing_keys(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        owner: &str,
        table: &str,
    ) -> GgsResult<Option<Vec<gogosql_data::information_schema::ReferencingKey>>> {
        let (_, rows) = conn.query(
            "SELECT c.owner, c.table_name, c.constraint_name, cc.column_name, rcc.column_name \
             FROM all_constraints rc \
             JOIN all_constraints c ON c.r_owner = rc.owner AND c.r_constraint_name = rc.constraint_name \
             JOIN all_cons_columns cc ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name \
             JOIN all_cons_columns rcc ON rcc.owner = rc.owner AND rcc.constraint_name = rc.constraint_name \
             AND rcc.position = cc.position \
             WHERE rc.owner = :p0 AND rc.table_name = :p1 AND c.constraint_type = 'R' \
             ORDER BY c.owner, c.table_name, c.constraint_name, cc.position",
            &[p("p0", owner), p("p1", table)],
        )?;
        Ok(Some(
            gogosql_data::information_schema::group_referencing_keys(rows.iter().map(|r| {
                (
                    Some(col(r, 0)),
                    col(r, 1),
                    gogosql_data::information_schema::ForeignKeyRow {
                        name: col(r, 2),
                        column: col(r, 3),
                        referenced_schema: Some(owner.to_string()),
                        referenced_table: table.to_string(),
                        referenced_column: col(r, 4),
                        ..Default::default()
                    },
                )
            })),
        ))
    }

    /// The collations a column can take (12.2+).
    fn collations(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
    ) -> GgsResult<Vec<String>> {
        // The linguistic sorts, each also case- and accent-insensitive (`_CI`, `_AI`), and the
        // pseudo-collations; a server that hides the view still offers the latter.
        let sorts = conn
            .query_strings(
                "SELECT value FROM v$nls_valid_values WHERE parameter = 'SORT' ORDER BY value",
                &[],
            )
            .unwrap_or_default();
        let mut names: Vec<String> = ["BINARY", "USING_NLS_COMP", "USING_NLS_SORT"]
            .into_iter()
            .map(str::to_string)
            .chain(
                std::iter::once("BINARY".to_string())
                    .chain(sorts)
                    .flat_map(|s| [format!("{s}_CI"), format!("{s}_AI")]),
            )
            .collect();
        names.sort();
        names.dedup();
        Ok(names)
    }

    fn find_objects(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        text: &str,
        limit: usize,
    ) -> GgsResult<Option<Vec<gogosql_data::FoundObject>>> {
        let template = "SELECT * FROM (SELECT owner, object_name,\n\
             CASE object_type WHEN 'VIEW' THEN 'V' WHEN 'MATERIALIZED VIEW' THEN 'M' WHEN 'PROCEDURE' THEN 'P' WHEN 'FUNCTION' THEN 'F' ELSE 'T' END\n\
             FROM all_objects\n\
             WHERE object_type IN ('TABLE', 'VIEW', 'MATERIALIZED VIEW', 'PROCEDURE', 'FUNCTION')\n\
             AND {owners}\n\
             AND LOWER(object_name) LIKE {p0} ESCAPE '!'\n\
             ORDER BY object_name)\n\
             WHERE ROWNUM <= {limit}";
        with_user_owners(template, |sql| {
            gogosql_data::run_find_query(conn, dialect, sql, text, limit)
        })
        .map(Some)
    }

    fn roots(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        _descriptor: &ConnectionDescriptor,
    ) -> GgsResult<Vec<MetadataNode>> {
        let owners = with_user_owners(
            "SELECT DISTINCT owner FROM all_objects \
             WHERE object_type IN ('TABLE', 'VIEW', 'PROCEDURE', 'FUNCTION', 'PACKAGE', 'SEQUENCE') \
               AND {owners} \
             ORDER BY owner",
            |sql| conn.query_strings(sql, &[]),
        )?;
        Ok(owners
            .into_iter()
            .map(|owner| {
                let mut node = MetadataNode::new(
                    format!("{SCHEMA_PREFIX}{owner}"),
                    owner.clone(),
                    MetadataNodeKind::Schema,
                );
                node.schema_name = Some(owner.clone());
                node.qualified_name = Some(dialect.quote_identifier(&owner));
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
                folder(node, PACKAGES_SUFFIX, "Metadata_Packages"),
                folder(node, SEQUENCES_SUFFIX, "Metadata_Sequences"),
                folder(node, TRIGGERS_SUFFIX, "Metadata_Triggers"),
            ]),
            MetadataNodeKind::Folder if node.id.ends_with(TRIGGERS_SUFFIX) => {
                self.objects(conn, dialect, node, &["TRIGGER"], MetadataNodeKind::Trigger)
            }
            MetadataNodeKind::Folder if node.id.ends_with(TABLES_SUFFIX) => {
                self.objects(conn, dialect, node, &["TABLE"], MetadataNodeKind::Table)
            }
            MetadataNodeKind::Folder if node.id.ends_with(VIEWS_SUFFIX) => {
                self.objects(conn, dialect, node, &["VIEW"], MetadataNodeKind::View)
            }
            MetadataNodeKind::Folder if node.id.ends_with(ROUTINES_SUFFIX) => self.objects(
                conn,
                dialect,
                node,
                &["PROCEDURE", "FUNCTION"],
                MetadataNodeKind::Procedure,
            ),
            MetadataNodeKind::Folder if node.id.ends_with(PACKAGES_SUFFIX) => self.objects(
                conn,
                dialect,
                node,
                &["PACKAGE"],
                MetadataNodeKind::Procedure,
            ),
            MetadataNodeKind::Procedure if node.annotation.as_deref() == Some("PACKAGE") => {
                let types = conn.query_strings(
                    "SELECT object_type FROM all_objects WHERE owner = :p0 AND object_name = :p1 \
                     AND object_type IN ('PACKAGE', 'PACKAGE BODY')",
                    &[
                        p("p0", node.schema_name.as_deref().unwrap_or_default()),
                        p("p1", &node.name),
                    ],
                )?;
                Ok(package_parts(node, &types))
            }
            MetadataNodeKind::Folder if node.id.ends_with(SEQUENCES_SUFFIX) => self.objects(
                conn,
                dialect,
                node,
                &["SEQUENCE"],
                MetadataNodeKind::Sequence,
            ),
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
        _dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> GgsResult<Option<ObjectDetail>> {
        if !matches!(node.kind, MetadataNodeKind::Table | MetadataNodeKind::View) {
            return Ok(None);
        }
        let owner = node.schema_name.clone().unwrap_or_default();
        let columns = Self::columns(conn, &owner, &node.name)?;
        Ok(Some(ObjectDetail {
            node: node.clone(),
            properties: vec![
                DetailProperty {
                    name_key: "Detail_Schema".into(),
                    value: owner,
                },
                DetailProperty {
                    name_key: "Detail_Name".into(),
                    value: node.name.clone(),
                },
            ],
            tables: vec![DetailTable {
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
            }],
            source: None,
        }))
    }

    /// The signature from Oracle's own catalogue (it has no information schema). data_level 0
    /// leaves out the fields of a record argument, which are arguments of the type rather than
    /// of the call.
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
        let (_, rows) = conn.query(
            "SELECT argument_name, data_type, in_out, position FROM all_arguments \
             WHERE owner = :p0 AND object_name = :p1 AND package_name IS NULL AND data_level = 0 \
             ORDER BY position",
            &[
                p("p0", node.schema_name.as_deref().unwrap_or_default()),
                p("p1", &node.name),
            ],
        )?;
        let parameters: Vec<RoutineParameter> = rows
            .iter()
            .filter(|r| {
                !is_phantom_argument(
                    text(r.first()).as_deref(),
                    text(r.get(1)).as_deref(),
                    int(r.get(3)).unwrap_or(0),
                )
            })
            .map(|r| {
                let position = int(r.get(3)).unwrap_or(0);
                let direction = if position == 0 {
                    RoutineParameterDirection::Return
                } else {
                    match text(r.get(2)).as_deref().unwrap_or("IN") {
                        "OUT" => RoutineParameterDirection::Out,
                        "IN/OUT" => RoutineParameterDirection::InOut,
                        _ => RoutineParameterDirection::In,
                    }
                };
                RoutineParameter {
                    name: col(r, 0),
                    type_name: col(r, 1),
                    direction,
                    position: usize::try_from(position).unwrap_or(0),
                }
            })
            .collect();
        let return_type_name = parameters
            .iter()
            .find(|p| p.direction == RoutineParameterDirection::Return)
            .map(|p| p.type_name.clone());
        Ok(Some(RoutineDefinition {
            name: node.name.clone(),
            schema_name: node.schema_name.clone(),
            is_function: node.kind == MetadataNodeKind::Function,
            return_type_name,
            parameters,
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
        // A table named by a result rather than by the explorer carries no owner. An unqualified
        // name in a statement belongs to the current schema, so that is where the table is.
        let owner = match node.schema_name.as_deref().filter(|s| !s.is_empty()) {
            Some(owner) => owner.to_string(),
            None => conn
                .query_strings(
                    "SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM dual",
                    &[],
                )?
                .into_iter()
                .next()
                .unwrap_or_default(),
        };
        let params = [p("p0", &owner), p("p1", &node.name)];
        // Identity columns arrived in 12c and column collations in 12.2; an older dictionary
        // lacks the columns or views (ORA-00904 / ORA-00942), and is read at the next level.
        let mut rows = Vec::new();
        for (i, level) in DictionaryLevel::NEWEST_FIRST.into_iter().enumerate() {
            match conn.query(&design_columns_sql(level), &params) {
                Ok((_, read)) => {
                    rows = read;
                    break;
                }
                Err(error)
                    if is_missing_dictionary_object(&error)
                        && i + 1 < DictionaryLevel::NEWEST_FIRST.len() => {}
                Err(error) => return Err(error),
            }
        }
        if rows.is_empty() {
            return Ok(None);
        }
        let columns = rows.iter().map(|r| read_design_column(r)).collect();
        Ok(Some(TableDefinition {
            storage: Default::default(),
            triggers: Vec::new(),
            dependents: Default::default(),
            name: node.name.clone(),
            schema_name: Some(owner.clone()),
            indexes: Self::indexes(conn, &owner, &node.name)?,
            foreign_keys: Self::foreign_keys(conn, &owner, &node.name)?,
            constraints: Self::constraints(conn, &owner, &node.name)?,
            columns,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_schemas_are_told_by_the_dictionary_or_the_fixed_list() {
        assert!(owner_condition(true).contains("oracle_maintained = 'N'"));
        let old = owner_condition(false);
        assert!(old.contains("'SYS'") && old.contains("'OJVMSYS'") && old.contains("APEX!_%"));
        // ORA-00904 on 11g: asked again with the list.
        let mut asked = Vec::new();
        let outcome = with_user_owners("SELECT 1 WHERE {owners}", |sql| {
            asked.push(sql.to_string());
            if asked.len() == 1 {
                Err(gogosql_abstractions::GgsError::Database {
                    message: "invalid identifier".into(),
                    sql_state: None,
                    engine_code: Some("ORA-00904".into()),
                    position: None,
                })
            } else {
                Ok(())
            }
        });
        assert!(outcome.is_ok());
        assert_eq!(asked.len(), 2);
        assert!(asked[1].contains("NOT IN"));
    }

    fn type_row(
        t: &str,
        len: Option<i64>,
        precision: Option<i64>,
        scale: Option<i64>,
    ) -> Vec<Value> {
        let v = |o: Option<i64>| o.map_or(Value::Null, Value::Int);
        vec![
            Value::Text("C".into()),
            Value::Text(t.into()),
            v(len),
            v(precision),
            v(scale),
        ]
    }

    #[test]
    fn oracle_types_are_spelled_as_a_statement_declares_them() {
        assert_eq!(
            format_oracle_type(&type_row("NVARCHAR2", Some(100), None, None)),
            "NVARCHAR2(100)"
        );
        assert_eq!(
            format_oracle_type(&type_row("NUMBER", None, None, Some(0))),
            "NUMBER(*, 0)"
        );
        assert_eq!(
            format_oracle_type(&type_row("NUMBER", None, Some(10), Some(0))),
            "NUMBER(10)"
        );
        assert_eq!(
            format_oracle_type(&type_row("NUMBER", None, Some(18), Some(2))),
            "NUMBER(18, 2)"
        );
        assert_eq!(
            format_oracle_type(&type_row("NUMBER", None, None, None)),
            "NUMBER"
        );
        assert_eq!(
            format_oracle_type(&type_row("DATE", None, None, None)),
            "DATE"
        );
    }

    #[test]
    fn raw_float_urowid_and_char_semantics_survive() {
        let mut raw = type_row("RAW", None, None, None);
        raw.resize(15, Value::Null);
        raw[13] = Value::Int(16);
        assert_eq!(format_oracle_type(&raw), "RAW(16)");
        let mut urowid = type_row("UROWID", None, None, None);
        urowid.resize(15, Value::Null);
        urowid[13] = Value::Int(4000);
        assert_eq!(format_oracle_type(&urowid), "UROWID(4000)");
        assert_eq!(
            format_oracle_type(&type_row("FLOAT", None, Some(63), None)),
            "FLOAT(63)"
        );
        let mut byte = type_row("VARCHAR2", Some(100), None, None);
        byte.resize(15, Value::Null);
        byte[13] = Value::Int(100);
        byte[14] = Value::Text("B".into());
        assert_eq!(format_oracle_type(&byte), "VARCHAR2(100 BYTE)");
        byte[14] = Value::Text("C".into());
        byte[13] = Value::Int(400);
        assert_eq!(format_oracle_type(&byte), "VARCHAR2(100 CHAR)");
        let mut national = type_row("NVARCHAR2", Some(50), None, None);
        national.resize(15, Value::Null);
        national[14] = Value::Text("C".into());
        assert_eq!(format_oracle_type(&national), "NVARCHAR2(50)");
    }

    #[test]
    fn the_11g_design_query_needs_no_identity_dictionary() {
        let pre_12c = design_columns_sql(DictionaryLevel::Plain);
        assert!(!pre_12c.contains("identity_column") && !pre_12c.contains("all_tab_identity_cols"));
        let identity = design_columns_sql(DictionaryLevel::Identity);
        assert!(identity.contains("all_tab_identity_cols"));
        assert!(!identity.contains("default_collation") && !pre_12c.contains("c.collation"));
        assert!(design_columns_sql(DictionaryLevel::Collations).contains("t.default_collation"));
    }

    #[test]
    fn a_procedure_without_arguments_has_none() {
        assert!(is_phantom_argument(None, None, 1));
        assert!(!is_phantom_argument(None, Some("NUMBER"), 0));
        assert!(!is_phantom_argument(Some("P"), Some("NUMBER"), 1));
    }

    #[test]
    fn a_descending_key_is_its_column() {
        assert_eq!(descending_key_column("\"NAME\"").as_deref(), Some("NAME"));
        assert_eq!(descending_key_column("UPPER(\"NAME\")"), None);
    }

    #[test]
    fn identity_options_are_read_from_their_text() {
        let options = "START WITH: 5, INCREMENT BY: 3, MAX_VALUE: 9999999999999999999999999999";
        assert_eq!(identity_option(options, "START WITH"), Some(5));
        assert_eq!(identity_option(options, "INCREMENT BY"), Some(3));
        assert_eq!(identity_option("", "START WITH"), None);
    }

    #[test]
    fn identity_and_virtual_columns_are_not_defaults() {
        let t = |s: &str| Value::Text(s.into());
        let identity = vec![
            t("ID"),
            t("NUMBER"),
            Value::Null,
            Value::Null,
            Value::Int(0),
            t("N"),
            t("\"GOGOSQL\".\"ISEQ$$_1\".nextval"),
            Value::Int(1),
            Value::Int(1),
            t("YES"),
            t("NO"),
            t("BY DEFAULT"),
            t("START WITH: 1, INCREMENT BY: 1"),
        ];
        let column = read_design_column(&identity);
        assert_eq!(column.type_name, "NUMBER(*, 0)");
        assert!(column.default_expression.is_none());
        let id = column.identity.unwrap();
        assert!(!id.always);
        assert_eq!((id.seed, id.increment), (Some(1), Some(1)));
        assert!(column.is_primary_key);
        assert_eq!(column.key_ordinal, Some(1));

        let virtual_column = vec![
            t("D"),
            t("NUMBER"),
            Value::Null,
            Value::Null,
            Value::Null,
            t("Y"),
            t("\"A\"*2"),
            Value::Int(0),
            Value::Null,
            t("NO"),
            t("YES"),
            Value::Null,
            Value::Null,
        ];
        let column = read_design_column(&virtual_column);
        assert_eq!(column.computed_expression.as_deref(), Some("\"A\"*2"));
        assert!(column.default_expression.is_none() && column.identity.is_none());
    }

    #[test]
    fn not_null_checks_are_not_constraints_of_the_design() {
        assert!(is_not_null_check("\"A\" IS NOT NULL"));
        assert!(!is_not_null_check("\"A\" IS NOT NULL OR \"B\" IS NOT NULL"));
        assert!(!is_not_null_check("a > 0"));
    }

    #[test]
    fn a_package_lists_the_parts_it_has() {
        let mut pkg =
            MetadataNode::new("owner:HR/packages/PKG", "PKG", MetadataNodeKind::Procedure);
        pkg.annotation = Some("PACKAGE".into());
        pkg.qualified_name = Some("\"HR\".\"PKG\"".into());
        let parts = package_parts(&pkg, &["PACKAGE".into(), "PACKAGE BODY".into()]);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].annotation.as_deref(), Some("PACKAGE SPEC"));
        assert_eq!(parts[1].id, "owner:HR/packages/PKG/body");
        assert_eq!(parts[1].attributes[PACKAGE_ATTRIBUTE], "PKG");
        assert_eq!(package_parts(&pkg, &["PACKAGE".into()]).len(), 1);
    }

    #[test]
    fn a_package_is_filed_with_the_procedures() {
        assert_eq!(
            map_kind("PACKAGE", MetadataNodeKind::Procedure),
            MetadataNodeKind::Procedure
        );
        assert_eq!(
            map_kind("FUNCTION", MetadataNodeKind::Procedure),
            MetadataNodeKind::Function
        );
        assert_eq!(
            map_kind("TABLE", MetadataNodeKind::Table),
            MetadataNodeKind::Table
        );
    }
}
