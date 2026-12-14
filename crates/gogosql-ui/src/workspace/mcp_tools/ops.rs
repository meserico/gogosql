//! The tool implementations behind [`super::TOOLS`]. Each checks the extra powers that depend on
//! its arguments or the engine (a DuckDB export, a MySQL KILL), and every SQL it builds goes
//! through the same classifier as `run_query`.

use super::files::{FileAccess, FileRequest};
use super::{Ctx, power_name, results_json, value_json};
use gogosql_abstractions::{
    McpPower as P, MetadataNode, ResultColumn, ResultEditability, ResultIdentity, ResultSet,
    RowChange, RowChangeKind, RowStore, ScriptKind, StatementInfo, StatementKind, TableDefinition,
    Value, ValueKind,
};
use gogosql_data::admin::{self, AdminView, BackupOptions, BackupPlan, ObjectAdmin};
use gogosql_data::mcp_exec;
use gogosql_data::writer::{self, WriteOptions};
use gogosql_data::{DriverResult, Session};
use gogosql_sql::mcp_guard::McpEngine;
use serde_json::{Value as Json, json};
use std::fmt::Write as _;

/// The furthest `run_query` pages: each page refetches the rows before it.
const MAX_OFFSET: usize = 100_000;

pub(super) fn dispatch(name: &str, c: &Ctx) -> Result<Json, String> {
    match name {
        "list_connections" => Ok(Json::Array(c.host.connections())),
        "connect" => c.session("connection").map(|s| super::session_json(&s)),
        "disconnect" => c
            .host
            .disconnect(&c.arg("connection"))
            .map(|()| json!("closed")),
        "browse" => browse(c),
        "list_objects" => list_objects(c),
        "describe_table" => {
            let s = c.session("connection")?;
            let def = definition(c, &s, &c.arg("table"))?;
            Ok(table_json(&def))
        }
        "object_ddl" => object_ddl(c),
        "search_objects" => {
            let s = c.session("connection")?;
            let found = s
                .find_objects(&c.arg("text"), 200)
                .map_err(|e| e.to_string())?
                .ok_or("This engine cannot search objects.")?;
            Ok(Json::Array(
                found.iter().map(|(n, _)| node_json(n)).collect(),
            ))
        }
        "search_data" => search_data(c),
        "run_query" => {
            let s = c.session("connection")?;
            let limit = c.int("limit").unwrap_or(c.max_rows()).min(c.max_rows());
            let offset = c.int("offset").unwrap_or(0);
            if offset > MAX_OFFSET {
                return Err(format!(
                    "The offset may be at most {MAX_OFFSET}: narrow the query (WHERE, ORDER BY with a key) instead of paging that far."
                ));
            }
            let results = c.run_sql(
                &s,
                &c.arg("sql"),
                offset.saturating_add(limit).saturating_add(1),
            )?;
            Ok(results_json(results, offset, limit))
        }
        "explain" => {
            let s = c.session("connection")?;
            let sql = c.arg("sql");
            mcp_exec::check(&s, &sql, c.grant())
                .map_err(|r| mcp_exec::refusal_text(&r, power_name))?;
            let plan = s
                // Bounded like every MCP statement: a planner stuck on a lock must not hold the
                // session the user's editor shares.
                .explain(&sql, c.cancel(), mcp_exec::COMMAND_TIMEOUT_SECONDS)
                .map_err(|e| c.deadline.stopped(e.to_string()))?;
            Ok(json!({"text": plan.text, "native": plan.native, "estimated": plan.is_estimated}))
        }
        "classify_sql" => classify(c),
        "apply_ddl" => {
            let s = c.session("connection")?;
            preview_or_run(c, &s, &c.arg("sql"))
        }
        "edit_rows" => edit_rows(c),
        "export_query" => export_query(c),
        "import_csv" => import_csv(c),
        "schema_compare" => schema_compare(c),
        "data_compare" => data_compare(c),
        "transfer_table" => transfer(c),
        "admin_view" => admin_view(c),
        "list_sessions" => {
            let s = c.session("connection")?;
            let (cols, rows) = s
                .activity()
                .map_err(|e| e.to_string())?
                .ok_or("This engine cannot list sessions.")?;
            Ok(rowset_json(&cols, &rows))
        }
        "kill_session" => kill(c),
        "backup" | "restore" => backup(c, name == "restore"),
        "grant" => grant(c),
        "query_history" => {
            let lib = c
                .host
                .library()
                .ok_or("The query history is not available here.")?;
            let limit = c.int("limit").unwrap_or(50).min(1000);
            let entries = lib
                .history
                .search(&c.arg("filter"), limit)
                .map_err(|e| e.to_string())?;
            let allowed = c.connection_filter();
            Ok(Json::Array(
                entries
                    .into_iter()
                    .filter(|e| allowed(Some(e.connection_id), &e.connection_name))
                    .map(|e| serde_json::to_value(e).unwrap_or_default())
                    .collect(),
            ))
        }
        "saved_queries" => {
            let bookmarks = c
                .host
                .library()
                .map(|l| l.bookmarks.load())
                .unwrap_or_default();
            let allowed = c.connection_filter();
            let bookmarks: Vec<_> = bookmarks
                .into_iter()
                .filter(|b| {
                    (b.connection_id.is_none() && b.connection_name.is_empty())
                        || allowed(b.connection_id, &b.connection_name)
                })
                .collect();
            Ok(json!({
                "bookmarks": bookmarks,
                "snippets": crate::editor::snippets::SNIPPETS.iter().map(|s| json!({"label": s.label, "body": s.body})).collect::<Vec<_>>(),
            }))
        }
        "work_sessions" => {
            let lib = c
                .host
                .library()
                .ok_or("Work sessions are not available here.")?;
            let sessions = lib.work.load();
            let allowed = c.connection_filter();
            Ok(Json::Array(
                sessions
                    .sessions
                    .iter()
                    .map(|w| {
                        json!({
                            "id": w.id.to_string(),
                            "name": w.name,
                            "active": sessions.active == Some(w.id),
                            "connectionIds": w
                                .connection_ids
                                .iter()
                                .filter(|id| allowed(Some(**id), ""))
                                .map(|id| id.to_string())
                                .collect::<Vec<_>>(),
                            "documents": w.documents.len(),
                            "updated": w.updated,
                        })
                    })
                    .collect(),
            ))
        }
        "er_diagram" => er_diagram(c),
        _ => Err(format!("Unknown tool {name}")),
    }
}

fn node_json(n: &MetadataNode) -> Json {
    json!({
        "id": n.id,
        "name": n.name,
        "kind": format!("{:?}", n.kind),
        "schema": n.schema_name,
        "qualifiedName": n.qualified_name,
        "hasChildren": n.has_children,
        "annotation": n.annotation,
    })
}

fn rowset_json(cols: &[gogosql_data::DriverColumn], rows: &[Vec<Value>]) -> Json {
    json!({
        "columns": cols.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
        "rows": rows.iter().map(|r| r.iter().map(value_json).collect::<Vec<_>>()).collect::<Vec<_>>(),
    })
}

/// A node by id: walks down from the roots along the ids that prefix it.
fn find_node(c: &Ctx, s: &Session, id: &str) -> Result<MetadataNode, String> {
    let mut level = s.roots_cancellable(c.cancel()).map_err(|e| e.to_string())?;
    for _ in 0..16 {
        c.checkpoint()?;
        if let Some(n) = level.iter().find(|n| n.id == id) {
            return Ok(n.clone());
        }
        let Some(parent) = level
            .iter()
            .filter(|n| n.has_children && id.starts_with(&n.id))
            .max_by_key(|n| n.id.len())
            .cloned()
        else {
            break;
        };
        level = s
            .children_cancellable(&parent, c.cancel())
            .map_err(|e| e.to_string())?;
    }
    Err(format!("Node {id} not found. Use browse to get node ids."))
}

fn browse(c: &Ctx) -> Result<Json, String> {
    let s = c.session("connection")?;
    let node = c.arg("node");
    let nodes = if node.is_empty() {
        s.roots_cancellable(c.cancel())
    } else {
        s.children_cancellable(&find_node(c, &s, &node)?, c.cancel())
    }
    .map_err(|e| e.to_string())?;
    Ok(Json::Array(nodes.iter().map(node_json).collect()))
}

fn list_objects(c: &Ctx) -> Result<Json, String> {
    let s = c.session("connection")?;
    let filter = c.arg("filter").to_lowercase();
    let schema = c.arg("schema");
    let tables = crate::documents::canvas::collect_tables(
        &s,
        (!schema.is_empty()).then_some(&*schema),
        c.cancel(),
    )
    .map_err(|e| c.deadline.stopped(e.to_string()))?;
    Ok(Json::Array(
        tables
            .iter()
            .filter(|n| filter.is_empty() || n.name.to_lowercase().contains(&filter))
            .take(2000)
            .map(node_json)
            .collect(),
    ))
}

/// `schema.table` → its parts, the quotes taken off. The separating dot is the last one outside
/// quotes (`"…"`, `[…]`, `` `…` ``), so a quoted name may hold dots of its own.
fn split_name(table: &str) -> (Option<&str>, &str) {
    const Q: [char; 4] = ['"', '[', ']', '`'];
    let mut close: Option<char> = None;
    let mut dot = None;
    for (i, c) in table.char_indices() {
        match (close, c) {
            (Some(end), c) if c == end => close = None,
            (Some(_), _) => {}
            (None, '"') => close = Some('"'),
            (None, '`') => close = Some('`'),
            (None, '[') => close = Some(']'),
            (None, '.') => dot = Some(i),
            _ => {}
        }
    }
    match dot {
        Some(i) => (
            Some(table[..i].trim_matches(Q)),
            table[i + 1..].trim_matches(Q),
        ),
        None => (None, table.trim_matches(Q)),
    }
}

fn table_node(c: &Ctx, s: &Session, table: &str) -> Result<MetadataNode, String> {
    let (schema, name) = split_name(table);
    let tables = crate::documents::canvas::collect_tables(s, schema, c.cancel())
        .map_err(|e| c.deadline.stopped(e.to_string()))?;
    tables
        .iter()
        .find(|n| n.name == name)
        .or_else(|| tables.iter().find(|n| n.name.eq_ignore_ascii_case(name)))
        .cloned()
        .ok_or_else(|| format!("Table {table} not found"))
}

fn definition(c: &Ctx, s: &Session, table: &str) -> Result<TableDefinition, String> {
    let node = table_node(c, s, table)?;
    c.checkpoint()?;
    s.table_definition_cancellable(&node, c.cancel())
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("The definition of {table} is not available"))
}

fn table_json(def: &TableDefinition) -> Json {
    json!({
        "name": def.name,
        "schema": def.schema_name,
        "columns": def.columns.iter().map(|c| json!({
            "name": c.name,
            "type": c.type_name,
            "nullable": c.is_nullable,
            "primaryKey": c.is_primary_key,
            "default": c.default_expression,
            "comment": c.comment,
        })).collect::<Vec<_>>(),
        "indexes": def.indexes.iter().map(|i| format!("{i:?}")).collect::<Vec<_>>(),
        "foreignKeys": def.foreign_keys.iter().map(|f| json!({
            "name": f.name,
            "columns": f.columns,
            "referencedSchema": f.referenced_schema,
            "referencedTable": f.referenced_table,
            "referencedColumns": f.referenced_columns,
        })).collect::<Vec<_>>(),
    })
}

fn qualified(s: &Session, def: &TableDefinition) -> String {
    s.dialect()
        .qualified_name(def.schema_name.as_deref(), &def.name)
}

fn object_ddl(c: &Ctx) -> Result<Json, String> {
    let s = c.session("connection")?;
    let node = if c.arg("node").is_empty() {
        table_node(c, &s, &c.arg("table"))?
    } else {
        find_node(c, &s, &c.arg("node"))?
    };
    let ddl = s
        .script(&node, ScriptKind::Create)
        .map_err(|e| e.to_string())?
        .ok_or("This object cannot be scripted.")?;
    Ok(json!({"object": node.qualified_name.unwrap_or(node.name), "ddl": ddl}))
}

fn search_data(c: &Ctx) -> Result<Json, String> {
    let s = c.session("connection")?;
    let def = definition(c, &s, &c.arg("table"))?;
    let d = s.dialect();
    // The data search's own filter: each column cast to text by the dialect (a uuid or json
    // column has no LIKE of its own), case folded, the wildcards in the text escaped.
    let pattern = gogosql_data::text_search::contains_pattern(d.as_ref(), &c.arg("text"), false);
    let filter =
        gogosql_data::text_search::table_text_filter(d.as_ref(), &def.columns, &pattern, false)
            .ok_or("The table has no columns that hold text.")?;
    let sql = format!("SELECT * FROM {} WHERE {filter}", qualified(&s, &def));
    let results = c.run_sql(&s, &sql, c.max_rows())?;
    Ok(json!({"sql": sql, "results": results_json(results, 0, c.max_rows())}))
}

fn classify(c: &Ctx) -> Result<Json, String> {
    let s = c.session("connection")?;
    let sql = c.arg("sql");
    let engine = mcp_exec::engine_of(&s);
    let req = mcp_exec::classify(&s, &sql);
    let verdict = req.check(c.grant().powers, c.grant().allow_procedures, engine);
    Ok(json!({
        "powers": req.powers.iter().map(power_name).collect::<Vec<_>>(),
        "procedure": req.procedure,
        "dynamic": req.dynamic,
        "unrecognised": req.unrecognised,
        "functions": req.functions,
        "rowLock": req.row_lock,
        "readOnlyTransaction": req.is_read(),
        "allowed": verdict.is_ok(),
        "reason": verdict.err().map(|r| mcp_exec::refusal_text(&r, power_name)),
    }))
}

/// Without `apply`, the SQL and what it needs; with it, the SQL run.
fn preview_or_run(c: &Ctx, s: &Session, sql: &str) -> Result<Json, String> {
    if !c.flag("apply") {
        let req = mcp_exec::classify(s, sql);
        return Ok(json!({
            "preview": sql,
            "powers": req.powers.iter().map(power_name).collect::<Vec<_>>(),
            "applied": false,
        }));
    }
    let results = c.run_sql(s, sql, c.max_rows())?;
    Ok(json!({"applied": true, "sql": sql, "results": results_json(results, 0, c.max_rows())}))
}

/// The one rule for a value an MCP client sends: JSON carries its own types, so only JSON
/// `null` is NULL and a string is taken literally (`""` stays an empty text). With the column's
/// kind, a string that spells a value of that kind exactly (a date, a uuid, a number) is bound
/// as that kind; anything else stays text and the engine decides. This is not the grid's rule
/// for typed input, where an emptied cell means NULL and spaces around a number are dropped.
pub(super) fn json_value(v: &Json, kind: Option<ValueKind>) -> Value {
    match v {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => n
            .as_i64()
            .map(Value::Int)
            .or_else(|| n.as_u64().map(Value::UInt))
            .unwrap_or_else(|| Value::Decimal(n.to_string())),
        Json::String(text) => match kind {
            Some(kind) if !text.is_empty() && text.trim() == text => {
                match crate::results::grid::parse_input(text, kind) {
                    Value::Text(_) => Value::Text(text.clone()),
                    typed => typed,
                }
            }
            _ => Value::Text(text.clone()),
        },
        other => Value::Text(other.to_string()),
    }
}

fn where_clause(s: &Session, key: &Json) -> Result<String, String> {
    let d = s.dialect();
    let obj = key.as_object().filter(|o| !o.is_empty()).ok_or(
        "Each update and delete needs a non-empty {column: value} key: whole-table changes are refused.",
    )?;
    Ok(obj
        .iter()
        .map(|(k, v)| match v {
            Json::Null => format!("{} IS NULL", d.quote_identifier(k)),
            v => format!(
                "{} = {}",
                d.quote_identifier(k),
                d.format_literal(&json_value(v, None))
            ),
        })
        .collect::<Vec<_>>()
        .join(" AND "))
}

fn object<'j>(v: &'j Json, what: &str) -> Result<&'j serde_json::Map<String, Json>, String> {
    v.as_object()
        .filter(|o| !o.is_empty())
        .ok_or_else(|| format!("{what} must be a non-empty {{column: value}} object."))
}

/// The table as the grid writer sees an editable result: the table's columns with the kinds the
/// driver reports, keyed by the primary key (or, without one, by the columns of the first
/// `where`), every non-computed column writable.
fn editable_result(
    c: &Ctx,
    s: &Session,
    def: &TableDefinition,
    fallback_key: Option<&serde_json::Map<String, Json>>,
) -> Result<ResultSet, String> {
    let d = s.dialect();
    let table = qualified(s, def);
    let list = def
        .columns
        .iter()
        .map(|col| d.quote_identifier(&col.name))
        .collect::<Vec<_>>()
        .join(", ");
    let probe = format!("SELECT {list} FROM {table} WHERE 1 = 0");
    let kinds: Vec<(String, ValueKind)> = c
        .run_sql(s, &probe, 1)?
        .into_iter()
        .find_map(|r| match r {
            DriverResult::Rows { columns, .. } => Some(
                columns
                    .into_iter()
                    .map(|col| (col.engine_type_name, col.kind))
                    .collect(),
            ),
            DriverResult::Affected(_) => None,
        })
        .unwrap_or_default();
    let columns: Vec<ResultColumn> = def
        .columns
        .iter()
        .enumerate()
        .map(|(i, col)| {
            let (engine_type_name, kind) = kinds
                .get(i)
                .cloned()
                .unwrap_or_else(|| (col.type_name.clone(), ValueKind::Text));
            ResultColumn {
                ordinal: i,
                name: col.name.clone(),
                engine_type_name,
                kind,
                hidden: false,
            }
        })
        .collect();
    let mut key: Vec<usize> = def
        .columns
        .iter()
        .enumerate()
        .filter(|(_, col)| col.is_primary_key)
        .map(|(i, _)| i)
        .collect();
    if key.is_empty()
        && let Some(k) = fallback_key
    {
        key = k
            .keys()
            .map(|name| column_index(def, name))
            .collect::<Result<_, _>>()?;
    }
    Ok(ResultSet {
        statement: StatementInfo {
            index: 0,
            text: probe,
            start_offset: 0,
            length: 0,
            start_line: 1,
            kind: StatementKind::Query,
        },
        elapsed: std::time::Duration::ZERO,
        result_set_index: 0,
        columns,
        rows: std::sync::Arc::new(RowStore::default()),
        identity: ResultIdentity {
            reason: ResultEditability::Editable,
            qualified_name: Some(table),
            schema_name: def.schema_name.clone(),
            table_name: Some(def.name.clone()),
            key_ordinals: key,
            writable_ordinals: def
                .columns
                .iter()
                .enumerate()
                .filter(|(_, col)| col.computed_expression.is_none())
                .map(|(i, _)| i)
                .collect(),
            base_column_names: def
                .columns
                .iter()
                .map(|col| Some(col.name.clone()))
                .collect(),
            ..Default::default()
        },
    })
}

fn column_index(def: &TableDefinition, name: &str) -> Result<usize, String> {
    def.columns
        .iter()
        .position(|col| col.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("Column {name} is not in {}", def.name))
}

/// The row as read, for an UPDATE or DELETE: the key from `where`; with concurrency detection
/// and an `original` object, the whole row (read now, then overlaid with what the client says it
/// read), so a row someone else changed since matches nothing and the write reports a conflict.
fn original_row(
    c: &Ctx,
    s: &Session,
    def: &TableDefinition,
    result: &ResultSet,
    key: &serde_json::Map<String, Json>,
    original: Option<&serde_json::Map<String, Json>>,
) -> Result<(Vec<Value>, bool), String> {
    let mut row = vec![Value::Null; result.columns.len()];
    for &k in &result.identity.key_ordinals {
        let name = &result.columns[k].name;
        let v = key
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
            .ok_or_else(|| format!("The key column {name} is missing from `where`."))?;
        row[k] = json_value(v, Some(result.columns[k].kind));
    }
    // A `where` column outside the key would not narrow the write: refused, not ignored.
    if let Some(extra) = key.keys().find(|n| {
        !result
            .identity
            .key_ordinals
            .iter()
            .any(|&k| result.columns[k].name.eq_ignore_ascii_case(n))
    }) {
        return Err(format!(
            "Column {extra} in `where` is not part of the key; give its expected value in `original` instead."
        ));
    }
    let Some(original) = original else {
        return Ok((row, false));
    };
    let list = def
        .columns
        .iter()
        .map(|col| s.dialect().quote_identifier(&col.name))
        .collect::<Vec<_>>()
        .join(", ");
    let read = format!(
        "SELECT {list} FROM {} WHERE {}",
        qualified(s, def),
        where_clause(s, &Json::Object(key.clone()))?
    );
    let (_, rows) = first_rows(c.run_sql(s, &read, 2)?)?;
    let current = match rows.len() {
        1 => rows.into_iter().next().unwrap_or_default(),
        0 => {
            return Err("The row was changed or deleted by someone else since it was read.".into());
        }
        _ => return Err("The `where` key matches more than one row.".into()),
    };
    row = current;
    for (name, v) in original {
        let i = column_index(def, name)?;
        row[i] = json_value(v, Some(result.columns[i].kind));
    }
    Ok((row, true))
}

/// Grid edits through the app's grid writer (`gogosql_data::writer`): bound statements, one
/// transaction, each UPDATE/DELETE must touch exactly one row, optional concurrency detection.
fn edit_rows(c: &Ctx) -> Result<Json, String> {
    let s = c.session("connection")?;
    let def = definition(c, &s, &c.arg("table"))?;
    let updates: Vec<&Json> = c.args["update"].as_array().into_iter().flatten().collect();
    let deletes: Vec<&Json> = c.args["delete"].as_array().into_iter().flatten().collect();
    let first_key = updates
        .first()
        .map(|u| &u["where"])
        .or(deletes.first().map(|d| d.get("where").unwrap_or(d)))
        .and_then(Json::as_object);
    let result = editable_result(c, &s, &def, first_key)?;
    if result.identity.key_ordinals.is_empty() && (!updates.is_empty() || !deletes.is_empty()) {
        return Err(
            "The table has no primary key; give the identifying columns in `where`.".into(),
        );
    }
    let options = WriteOptions {
        detect_concurrent_changes: c.args["detectConcurrentChanges"].as_bool().unwrap_or(true),
    };
    let mut changes = Vec::new();
    for d in &deletes {
        let key = object(d.get("where").unwrap_or(d), "Each delete key")?;
        let original = if options.detect_concurrent_changes {
            d.get("original").and_then(Json::as_object)
        } else {
            None
        };
        let (row, complete) = original_row(c, &s, &def, &result, key, original)?;
        changes.push(RowChange {
            kind: RowChangeKind::Delete,
            original_values: Some(row),
            changed_values: Default::default(),
            original_is_complete: complete,
        });
    }
    for u in &updates {
        let key = object(&u["where"], "Each update's `where`")?;
        let set = object(&u["set"], "Each update's `set`")?;
        let original = if options.detect_concurrent_changes {
            u.get("original").and_then(Json::as_object)
        } else {
            None
        };
        let (row, complete) = original_row(c, &s, &def, &result, key, original)?;
        let mut changed = std::collections::BTreeMap::new();
        for (name, v) in set {
            let i = column_index(&def, name)?;
            changed.insert(i, json_value(v, Some(result.columns[i].kind)));
        }
        changes.push(RowChange {
            kind: RowChangeKind::Update,
            original_values: Some(row),
            changed_values: changed,
            original_is_complete: complete,
        });
    }
    for row in c.args["insert"].as_array().into_iter().flatten() {
        let row = object(row, "Each insert")?;
        let mut changed = std::collections::BTreeMap::new();
        for (name, v) in row {
            let i = column_index(&def, name)?;
            changed.insert(i, json_value(v, Some(result.columns[i].kind)));
        }
        changes.push(RowChange {
            kind: RowChangeKind::Insert,
            original_values: None,
            changed_values: changed,
            original_is_complete: false,
        });
    }
    if changes.is_empty() {
        return Err("Nothing to change.".into());
    }
    let d = s.dialect();
    let preview = writer::try_preview_with(d.as_ref(), &result, &changes, options)
        .map_err(|e| e.to_string())?
        .join("\n");
    let req = mcp_exec::check(&s, &preview, c.grant())
        .map_err(|r| mcp_exec::refusal_text(&r, power_name))?;
    if !c.flag("apply") {
        return Ok(json!({
            "preview": preview,
            "powers": req.powers.iter().map(power_name).collect::<Vec<_>>(),
            "detectConcurrentChanges": options.detect_concurrent_changes,
            "applied": false,
        }));
    }
    c.approve_write(&s, &preview)?;
    // Within a timeout: a write waiting on a row lock must not hold the session for ever.
    let limits = writer::WriteLimits {
        cancel: c.cancel(),
        timeout_seconds: mcp_exec::COMMAND_TIMEOUT_SECONDS,
    };
    let done = writer::apply_limited(&s, &result, &changes, options, limits)
        .map_err(|e| c.deadline.stopped(e.to_string()))?;
    Ok(json!({
        "applied": true,
        "affectedRows": done.affected_rows,
        "statements": done.statements,
    }))
}

fn first_rows(results: Vec<DriverResult>) -> Result<(Vec<String>, Vec<Vec<Value>>), String> {
    results
        .into_iter()
        .find_map(|r| match r {
            DriverResult::Rows { columns, rows, .. } => {
                Some((columns.into_iter().map(|c| c.name).collect(), rows))
            }
            DriverResult::Affected(_) => None,
        })
        .ok_or_else(|| "The statement returned no rows.".to_string())
}

/// The session seen through a read-only private connection: what [`export_query`] streams from.
/// An **Adapter** (GoF) over the session's transfer endpoint.
struct ReadOnlyEndpoint<'a> {
    session: &'a Session,
    req: gogosql_sql::mcp_guard::Requirement,
}

impl gogosql_transfer::TransferEndpoint for ReadOnlyEndpoint<'_> {
    fn descriptor(&self) -> &gogosql_abstractions::ConnectionDescriptor {
        self.session.descriptor()
    }
    fn dialect(&self) -> std::sync::Arc<dyn gogosql_sql::Dialect> {
        self.session.dialect()
    }
    fn open_connection(
        &self,
        cancel: &gogosql_abstractions::CancellationToken,
    ) -> gogosql_abstractions::GgsResult<Box<dyn gogosql_data::DriverConnection>> {
        mcp_exec::open_read_only(self.session, &self.req, cancel)
    }
    fn table_definition(
        &self,
        conn: &mut dyn gogosql_data::DriverConnection,
        node: &gogosql_abstractions::MetadataNode,
    ) -> gogosql_abstractions::GgsResult<Option<gogosql_abstractions::TableDefinition>> {
        gogosql_transfer::TransferEndpoint::table_definition(self.session, conn, node)
    }
    fn can_script(
        &self,
        node: &gogosql_abstractions::MetadataNode,
        kind: gogosql_abstractions::ScriptKind,
    ) -> bool {
        self.session.can_script(node, kind)
    }
    fn script(
        &self,
        conn: &mut dyn gogosql_data::DriverConnection,
        node: &gogosql_abstractions::MetadataNode,
        kind: gogosql_abstractions::ScriptKind,
    ) -> gogosql_abstractions::GgsResult<Option<String>> {
        gogosql_transfer::TransferEndpoint::script(self.session, conn, node, kind)
    }
}

/// Streams the rows of a read into a CSV or JSON file with the app's export service: batch by
/// batch from a read-only private connection, never the whole result in memory.
fn export_query(c: &Ctx) -> Result<Json, String> {
    let s = c.session("connection")?;
    let sql = c.arg("sql");
    let req =
        mcp_exec::check(&s, &sql, c.grant()).map_err(|r| mcp_exec::refusal_text(&r, power_name))?;
    if !req.is_read() {
        return Err("Refused: export_query only exports reads.".into());
    }
    let file = FileRequest::check(&c.arg("path"), FileAccess::Write, &["csv", "json", "txt"])?;
    c.approve_file(&s, &file, &sql)?;
    let path = file.path;
    let service = gogosql_transfer::TransferService::new(std::sync::Arc::new(
        gogosql_transfer::FormatRegistry::with_colors(crate::theme::export_colors()),
    ));
    let id = if c.arg("format").eq_ignore_ascii_case("json") {
        "json"
    } else {
        "csv"
    };
    let format = service
        .registry()
        .find(id)
        .ok_or("The export format is not available.")?;
    let request = gogosql_transfer::ExportRequest::new(
        gogosql_abstractions::ExportSource::Query {
            sql,
            display_name: path
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        },
        format,
        &path,
    );
    let result = service
        .export(
            &ReadOnlyEndpoint { session: &s, req },
            &request,
            &gogosql_abstractions::NullTaskContext,
            c.cancel(),
        )
        .map_err(|e| c.deadline.stopped(format!("{}: {e}", path.display())))?;
    Ok(json!({"path": path.display().to_string(), "rows": result.row_count}))
}

/// The app's import service (`gogosql_transfer::TransferService`): the CSV reader, column
/// mapping by name, one transaction, batches, upsert keys and "replace all".
fn import_csv(c: &Ctx) -> Result<Json, String> {
    use gogosql_abstractions::{ImportConflictPolicy, NullTaskContext};
    let s = c.session("connection")?;
    let def = definition(c, &s, &c.arg("table"))?;
    let file = FileRequest::check(&c.arg("path"), FileAccess::Read, &["csv", "tsv", "txt"])?;
    let path = file.path.display().to_string();
    let service = gogosql_transfer::TransferService::new(std::sync::Arc::new(
        gogosql_transfer::FormatRegistry::with_colors(crate::theme::export_colors()),
    ));
    let format = service
        .registry()
        .find("csv")
        .ok_or("The CSV format is not available.")?;
    let mut request = gogosql_transfer::ImportRequest::new(&path, format, qualified(&s, &def));
    let replace = c.arg("mode").eq_ignore_ascii_case("replace");
    if replace {
        request.conflict_policy = ImportConflictPolicy::ReplaceAll;
    }
    request.upsert_keys = list_arg(c, "upsertKeys");
    let mut needs = vec![P::Files, P::Insert];
    if replace {
        needs.push(P::Delete);
    }
    if !request.upsert_keys.is_empty() {
        needs.push(P::Update);
    }
    c.require(&needs)?;
    let cancel = c.cancel();
    let target = format!(
        "Import into {}{}",
        qualified(&s, &def),
        if replace {
            " (replacing every row)"
        } else {
            ""
        }
    );
    if !c.flag("apply") {
        // A preview reads the file: the user approves that read like any other.
        c.approve_file(&s, &file, &format!("Preview for: {target}"))?;
        let (schema, rows) = service
            .preview(
                &file.path,
                request.format.as_ref(),
                &request.options,
                20,
                cancel,
            )
            .map_err(|e| c.deadline.stopped(e.to_string()))?;
        let columns: Vec<&str> = schema.columns.iter().map(|col| col.name.as_str()).collect();
        let mapped: Vec<&str> = columns
            .iter()
            .copied()
            .filter(|n| {
                def.columns
                    .iter()
                    .any(|col| col.name.eq_ignore_ascii_case(n))
            })
            .collect();
        return Ok(json!({
            "applied": false,
            "table": qualified(&s, &def),
            "fileColumns": columns,
            "mappedColumns": mapped,
            "mode": if replace { "replace" } else { "append" },
            "upsertKeys": request.upsert_keys,
            "firstRows": rows.iter().map(|r| r.iter().map(value_json).collect::<Vec<_>>()).collect::<Vec<_>>(),
        }));
    }
    c.approve_file_write(&s, &file, &target)?;
    let done = service
        .import(&*s, &request, &NullTaskContext, cancel)
        .map_err(|e| c.deadline.stopped(e.to_string()))?;
    Ok(json!({
        "applied": true,
        "rows": done.inserted_rows,
        "rejected": done.rejected_count,
    }))
}

/// A comma-separated list argument (also accepted as a JSON array).
fn list_arg(c: &Ctx, k: &str) -> Vec<String> {
    match &c.args[k] {
        Json::Array(a) => a
            .iter()
            .filter_map(Json::as_str)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .collect(),
        Json::String(v) => v
            .split(',')
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// The schema compare engine behind the document (`admin::schema_compare`): tables with their
/// columns, keys, indexes and constraints through the target's DDL generator, plus views,
/// routines, sequences and triggers by script on the same engine; with the sync script.
fn schema_compare(c: &Ctx) -> Result<Json, String> {
    use crate::admin::schema_compare::{CompareOptions, Status, compare_live_with, find_container};
    let (a, b) = (c.session("source")?, c.session("target")?);
    let schema = c.arg("schema");
    let target_schema = match c.arg("targetSchema") {
        t if t.is_empty() => schema.clone(),
        t => t,
    };
    c.checkpoint()?;
    let node = find_container(&a, &schema)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Schema {schema} not found on the source"))?;
    let rows = compare_live_with(
        &a,
        &node,
        &b,
        &target_schema,
        c.flag("includeDrops"),
        true,
        &CompareOptions::default(),
        c.cancel(),
    )
    .map_err(|e| c.deadline.stopped(e.to_string()))?;
    let script: Vec<&String> = rows
        .iter()
        .filter(|r| {
            r.status == Status::Different
                || r.status == Status::OnlySource
                || (r.status == Status::OnlyTarget && c.flag("includeDrops"))
        })
        .flat_map(|r| r.script.iter())
        .collect();
    let objects: Vec<Json> = rows
        .iter()
        .filter(|r| r.status != Status::Identical || c.flag("showIdentical"))
        .map(|r| {
            let mut o = json!({
                "kind": format!("{:?}", r.kind),
                "name": r.name,
                "status": r.status.code(),
                "script": r.script,
            });
            if let Some(e) = &r.error {
                o["error"] = json!(e);
            }
            if c.flag("ddl") {
                o["sourceDdl"] = json!(r.source_ddl);
                o["targetDdl"] = json!(r.target_ddl);
            }
            o
        })
        .collect();
    let count = |st: Status| rows.iter().filter(|r| r.status == st).count();
    Ok(json!({
        "identical": count(Status::Identical),
        "different": count(Status::Different),
        "onlyInSource": count(Status::OnlySource),
        "onlyInTarget": count(Status::OnlyTarget),
        "unreadable": count(Status::Error),
        "objects": objects,
        "syncScript": script,
    }))
}

/// The data compare engine behind the document (`admin::data_compare`): rows matched by key,
/// numbers within a tolerance, columns left out, and the sync script.
fn data_compare(c: &Ctx) -> Result<Json, String> {
    use crate::admin::data_compare::{CompareOptions, compare_rows};
    let (a, b) = (c.session("source")?, c.session("target")?);
    let table = c.arg("table");
    let def = definition(c, &a, &table)?;
    let target_def = match c.arg("targetTable") {
        t if t.is_empty() => definition(c, &b, &table)?,
        t => definition(c, &b, &t)?,
    };
    let target_table = qualified(&b, &target_def);
    // The engine reads both tables without the MCP read wrapper: check those reads as reads.
    for (s, d) in [(&a, &def), (&b, &target_def)] {
        let req = mcp_exec::check(s, &format!("SELECT * FROM {}", qualified(s, d)), c.grant())
            .map_err(|r| mcp_exec::refusal_text(&r, power_name))?;
        if !req.is_read() {
            return Err("Refused: the comparison would not only read.".into());
        }
    }
    let mut keys = list_arg(c, "keys");
    if keys.is_empty() {
        keys = list_arg(c, "key");
    }
    let options = CompareOptions {
        keys,
        tolerance: c.args["tolerance"].as_f64().unwrap_or(0.0).max(0.0),
        ignored: list_arg(c, "ignore"),
    };
    let out = compare_rows(&a, &def, &b, &target_table, &options, c.cancel())
        .map_err(|e| c.deadline.stopped(e.to_string()))?;
    let flag_or = |k: &str, default: bool| c.args[k].as_bool().unwrap_or(default);
    let kinds = (
        flag_or("inserts", true),
        flag_or("updates", true),
        flag_or("deletes", false),
    );
    // The script is spooled to disk; only its first statements are kept in memory and shown.
    let statements = out.statement_count(kinds.0, kinds.1, kinds.2);
    let shown: Vec<&str> = out
        .preview(kinds.0, kinds.1, kinds.2)
        .into_iter()
        .take(c.max_rows())
        .collect();
    let sample = |kind: char| -> Vec<&String> {
        out.samples
            .iter()
            .filter(|(k, _)| *k == kind)
            .map(|(_, v)| v)
            .collect()
    };
    Ok(json!({
        "identical": out.same,
        "toInsert": out.inserts.count,
        "toUpdate": out.updates.count,
        "toDelete": out.deletes.count,
        "samples": {"insert": sample('+'), "update": sample('~'), "delete": sample('-')},
        "syncScriptTruncated": statements > shown.len(),
        "syncScript": shown,
        "syncScriptStatements": statements,
    }))
}

/// The app's database copy (`gogosql_transfer::db_copy`): column mapping with type translation,
/// target mode (append, truncate, create, recreate), batches, optional upsert and source filter.
fn transfer(c: &Ctx) -> Result<Json, String> {
    use gogosql_data::admin::Engine;
    use gogosql_transfer::db_copy::{self, CopyOptions, TargetMode};
    let (a, b) = (c.session("source")?, c.session("target")?);
    let table = c.arg("table");
    let target_table = match c.arg("targetTable") {
        t if t.is_empty() => table.clone(),
        t => t,
    };
    let mode = match c.arg("mode").to_ascii_lowercase().as_str() {
        "" | "append" => TargetMode::Append,
        "truncate" => TargetMode::Truncate,
        "create" => TargetMode::Create,
        "recreate" => TargetMode::Recreate,
        other => {
            return Err(format!(
                "Unknown mode {other}: append, truncate, create or recreate."
            ));
        }
    };
    let upsert = c.flag("upsert");
    let mut needs = vec![P::ReadData, P::Insert];
    match mode {
        TargetMode::Append => {}
        TargetMode::Truncate => needs.push(P::Truncate),
        TargetMode::Create => needs.push(P::Create),
        TargetMode::Recreate => needs.extend([P::Drop, P::Create]),
    }
    if upsert {
        needs.extend([P::Update, P::Merge]);
    }
    c.require(&needs)?;
    let node = table_node(c, &a, &table)?;
    let def = a
        .table_definition_cancellable(&node, c.cancel())
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("The definition of {table} is not available"))?;
    let filter = c.arg("where");
    // The copy reads the source itself: its SELECT must be a plain read, with no user function
    // (it runs outside the read-only transaction MCP reads get).
    let read = format!(
        "SELECT * FROM {}{}",
        qualified(&a, &def),
        if filter.is_empty() {
            String::new()
        } else {
            format!(" WHERE {filter}")
        }
    );
    let req = mcp_exec::check(&a, &read, c.grant())
        .map_err(|r| mcp_exec::refusal_text(&r, power_name))?;
    if !req.is_read() || !req.functions.is_empty() || a.dialect().split(&read).len() != 1 {
        return Err("Refused: the source filter must only read, without user functions.".into());
    }
    let (schema, name) = split_name(&target_table);
    let existing = if mode == TargetMode::Create {
        None
    } else {
        Some(definition(c, &b, &target_table)?)
    };
    let mut map = db_copy::plan_table(
        &node,
        def,
        Engine::of(&a.provider().id()),
        Engine::of(&b.provider().id()),
        existing
            .as_ref()
            .and_then(|d| d.schema_name.clone())
            .or_else(|| schema.map(str::to_string)),
    );
    map.target_name = existing
        .as_ref()
        .map_or_else(|| name.to_string(), |d| d.name.clone());
    if let (Some(existing), TargetMode::Append | TargetMode::Truncate) = (&existing, mode) {
        // Into an existing table: the columns it has, under its own spelling.
        for col in &mut map.columns {
            match existing
                .columns
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(&col.target))
            {
                Some(t) => col.target = t.name.clone(),
                None => col.include = false,
            }
        }
    }
    let prepare = db_copy::prepare_statements(&b, &map, mode);
    let columns: Vec<Json> = map
        .columns
        .iter()
        .filter(|col| col.include)
        .map(|col| json!({"source": col.source, "target": col.target, "type": col.target_type}))
        .collect();
    let target_name = b
        .dialect()
        .qualified_name(map.target_schema.as_deref(), &map.target_name);
    if !c.flag("apply") {
        return Ok(json!({
            "applied": false,
            "target": target_name,
            "mode": format!("{mode:?}"),
            "upsert": upsert,
            "prepare": prepare,
            "columns": columns,
            "sourceQuery": read,
        }));
    }
    c.approve_write(
        &b,
        &format!(
            "Copy {} into {target_name} ({mode:?}{})\n{}",
            qualified(&a, &map.source_definition),
            if upsert { ", upsert" } else { "" },
            prepare.join(";\n")
        ),
    )?;
    let options = CopyOptions {
        mode,
        upsert,
        source_filter: filter,
        ..CopyOptions::default()
    };
    let rows = db_copy::CopyTarget::open(&b, c.cancel())
        .and_then(|target| {
            db_copy::copy_table(&a, &target, &map, &options, c.cancel(), &mut |_| {})
        })
        .map_err(|e| c.deadline.stopped(e.to_string()))?;
    Ok(json!({"applied": true, "rows": rows, "target": target_name}))
}

fn admin_view(c: &Ctx) -> Result<Json, String> {
    let s = c.session("connection")?;
    let view = match c.arg("view").to_ascii_lowercase().as_str() {
        "variables" => AdminView::ServerVariables,
        "databasesizes" => AdminView::DatabaseSizes,
        "tablesizes" => AdminView::TableSizes,
        "locks" => AdminView::Locks,
        "users" => AdminView::UsersAndRoles,
        "log" => AdminView::ServerLog,
        "jobs" => AdminView::ScheduledJobs,
        "expensivequeries" => AdminView::ExpensiveQueries,
        "waits" => AdminView::Waits,
        other => return Err(format!("Unknown view {other}")),
    };
    // These views carry other sessions' statement texts (with their literals) or the server
    // log: data, not metadata.
    if matches!(
        view,
        AdminView::ExpensiveQueries | AdminView::ServerLog | AdminView::Locks
    ) {
        c.require(&[P::ReadData])?;
    }
    let sql = admin::for_provider(&s.provider().id())
        .view_query(view)
        .ok_or("This engine has no such view.")?;
    // The app's own catalogue query: the tool's power is the gate, and it runs through the
    // guarded path (a read in a rolled-back read-only transaction), at most `max_rows` rows.
    let req = mcp_exec::classify(&s, &sql);
    let results = mcp_exec::run(&s, &sql, &req, c.max_rows(), c.cancel())
        .map_err(|e| c.deadline.stopped(e.to_string()))?;
    let (cols, rows) = results
        .into_iter()
        .find_map(|r| match r {
            DriverResult::Rows { columns, rows, .. } => Some((columns, rows)),
            DriverResult::Affected(_) => None,
        })
        .unwrap_or_default();
    Ok(rowset_json(&cols, &rows))
}

fn kill(c: &Ctx) -> Result<Json, String> {
    let s = c.session("connection")?;
    match mcp_exec::engine_of(&s) {
        McpEngine::PostgreSql => c.require(&[P::PgTerminateBackend])?,
        McpEngine::MySql => c.require(&[P::MyKill])?,
        McpEngine::Oracle => c.require(&[P::OraAlterSystem])?,
        _ => {}
    }
    let id = c.arg("id");
    // The exact statement the engine runs is what the user approves; an id the provider
    // rejects is refused before anyone is asked.
    let statement = s
        .provider()
        .kill_session_sql(&id)
        .ok_or("This engine cannot end that session (the id is not valid here).")?;
    c.approve_write(&s, &statement)?;
    s.kill_session(&id).map_err(|e| e.to_string())?;
    Ok(json!({"killed": id}))
}

fn backup(c: &Ctx, restore: bool) -> Result<Json, String> {
    let s = c.session("connection")?;
    let engine = mcp_exec::engine_of(&s);
    if engine == McpEngine::SqlServer {
        c.require(&[P::MsBackupRestore])?;
    }
    if restore {
        c.require(&[P::Drop, P::Create, P::Insert])?;
    }
    let a = admin::for_provider(&s.provider().id());
    // SQL Server reads and writes the path on the server; every other engine on this machine.
    let access = match (engine == McpEngine::SqlServer, restore) {
        (true, true) => FileAccess::ServerRead,
        (true, false) => FileAccess::ServerWrite,
        (false, true) => FileAccess::Read,
        (false, false) => FileAccess::Write,
    };
    let file = FileRequest::check(&c.arg("path"), access, &[a.backup_extension(false)])?;
    let options = BackupOptions {
        database: c.arg("database"),
        path: file.path.clone(),
        schema_only: c.flag("schemaOnly"),
        data_only: false,
        compressed: false,
        clean: false,
    };
    let plan = if restore {
        a.restore(&s.connected_descriptor(), &options)
    } else {
        a.backup(&s.connected_descriptor(), &options)
    }
    .ok_or("This engine has no backup here.")?;
    let shown = match &plan {
        BackupPlan::Sql(sql) => sql.clone(),
        BackupPlan::Command(cmd) => format!("{} {}", cmd.program, cmd.args.join(" ")),
    };
    if !c.flag("apply") {
        return Ok(json!({"plan": shown, "applied": false}));
    }
    c.approve_file_write(&s, &file, &shown)?;
    // The call's deadline (see `time_limit`): a dump of a large database takes far longer
    // than one statement, but never holds the session (or a child) for good.
    let token = c.cancel();
    let timed_out = |e: String| c.deadline.stopped(e);
    match plan {
        BackupPlan::Sql(sql) => {
            let options = gogosql_data::CommandOptions {
                timeout_seconds: u32::try_from(super::time_limit("backup").as_secs())
                    .unwrap_or(u32::MAX),
                ..Default::default()
            };
            s.with_connection_cancellable(token, |conn| {
                conn.run(&sql, &[], &options, token).map(|_| ())
            })
            .map_err(|e| timed_out(e.to_string()))?;
            Ok(json!({"plan": shown, "applied": true}))
        }
        BackupPlan::Command(cmd) => {
            let log = std::sync::Arc::new(parking_lot::Mutex::new(
                crate::admin::run_log::RunLog::default(),
            ));
            let code =
                crate::admin::backup::run_native(&cmd, &log, &egui::Context::default(), token)
                    .map_err(|e| timed_out(e.to_string()))?;
            let output = {
                let log = log.lock();
                let rows = log.rows();
                (rows.saturating_sub(40)..rows)
                    .filter_map(|i| log.row(i).map(|l| l.text))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if code != 0 {
                return Err(format!("{} failed ({code}): {output}", cmd.program));
            }
            Ok(json!({"plan": shown, "applied": true, "output": output}))
        }
    }
}

fn grant(c: &Ctx) -> Result<Json, String> {
    let s = c.session("connection")?;
    let privileges: Vec<String> = c
        .arg("privileges")
        .split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    let object = c.arg("object");
    let object = (!object.is_empty()).then_some(object.as_str());
    let a = admin::for_provider(&s.provider().id());
    let d = s.dialect();
    let sql = if c.flag("revoke") {
        a.revoke(d.as_ref(), &privileges, object, &c.arg("grantee"))
    } else {
        a.grant(d.as_ref(), &privileges, object, &c.arg("grantee"), false)
    }
    .ok_or("This engine cannot grant that here.")?;
    preview_or_run(c, &s, &sql)
}

fn er_diagram(c: &Ctx) -> Result<Json, String> {
    let s = c.session("connection")?;
    let schema = c.arg("schema");
    let nodes = crate::documents::canvas::collect_tables(
        &s,
        (!schema.is_empty()).then_some(&*schema),
        c.cancel(),
    )
    .map_err(|e| c.deadline.stopped(e.to_string()))?;
    let mut defs: Vec<TableDefinition> = Vec::new();
    for n in nodes.iter().take(200) {
        c.checkpoint()?;
        if let Ok(Some(d)) = s.table_definition_cancellable(n, c.cancel()) {
            defs.push(d);
        }
    }
    Ok(json!({"svg": er_svg(&defs), "tables": defs.len()}))
}

use gogosql_transfer::formats::html::escape_html as xml;

/// A plain SVG: tables in a grid, a line per foreign key.
pub(super) fn er_svg(defs: &[TableDefinition]) -> String {
    const W: f32 = 220.0;
    const ROW: f32 = 16.0;
    const GAP: f32 = 40.0;
    let per_row = (defs.len() as f32).sqrt().ceil().max(1.0) as usize;
    let height = |d: &TableDefinition| ROW * (d.columns.len() as f32 + 1.5);
    let mut boxes = Vec::with_capacity(defs.len());
    let (mut x, mut y, mut row_h, mut width, mut total_h) = (GAP, GAP, 0f32, 0f32, 0f32);
    for (i, d) in defs.iter().enumerate() {
        if i > 0 && i % per_row == 0 {
            x = GAP;
            y += row_h + GAP;
            row_h = 0.0;
        }
        boxes.push((x, y));
        row_h = row_h.max(height(d));
        width = width.max(x + W + GAP);
        total_h = total_h.max(y + height(d) + GAP);
        x += W + GAP;
    }
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{total_h}\" font-family=\"sans-serif\" font-size=\"11\">\n"
    );
    for (i, d) in defs.iter().enumerate() {
        for fk in &d.foreign_keys {
            if let Some(j) = defs
                .iter()
                .position(|t| t.name.eq_ignore_ascii_case(&fk.referenced_table))
            {
                let (a, b) = (boxes[i], boxes[j]);
                let _ = writeln!(
                    svg,
                    "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"currentColor\" stroke-opacity=\"0.5\"/>",
                    a.0 + W / 2.0,
                    a.1 + ROW,
                    b.0 + W / 2.0,
                    b.1 + ROW
                );
            }
        }
    }
    for (d, (x, y)) in defs.iter().zip(&boxes) {
        let _ = writeln!(
            svg,
            "<g><rect x=\"{x}\" y=\"{y}\" width=\"{W}\" height=\"{}\" fill=\"none\" stroke=\"currentColor\"/><text x=\"{}\" y=\"{}\" font-weight=\"bold\">{}</text>",
            height(d),
            x + 6.0,
            y + ROW,
            xml(&d.name)
        );
        for (k, col) in d.columns.iter().enumerate() {
            let _ = writeln!(
                svg,
                "<text x=\"{}\" y=\"{}\">{}{} {}</text>",
                x + 6.0,
                y + ROW * (k as f32 + 2.2),
                if col.is_primary_key { "PK " } else { "" },
                xml(&col.name),
                xml(&col.type_name)
            );
        }
        svg.push_str("</g>\n");
    }
    svg.push_str("</svg>\n");
    svg
}

#[cfg(test)]
mod engine_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_split_at_the_dot_outside_quotes() {
        assert_eq!(split_name("sales.orders"), (Some("sales"), "orders"));
        assert_eq!(split_name("\"sales.2024\""), (None, "sales.2024"));
        assert_eq!(split_name("[a.b].[c.d]"), (Some("a.b"), "c.d"));
        assert_eq!(split_name("`x`.`y.z`"), (Some("x"), "y.z"));
        assert_eq!(split_name("t"), (None, "t"));
    }

    #[test]
    fn svg_escapes_names() {
        let def = TableDefinition {
            name: "a<b".into(),
            ..Default::default()
        };
        let svg = er_svg(&[def]);
        assert!(svg.contains("a&lt;b") && svg.starts_with("<svg"));
    }
}
