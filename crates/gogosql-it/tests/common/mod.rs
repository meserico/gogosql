//! Shared scenarios: each engine file builds a session and the SQL of its own dialect, then runs
//! these. A scenario collects every failure it meets and asserts once at the end, so one run
//! reports all the broken pieces of an engine rather than the first.

#![allow(dead_code)]

use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ExecutionOptions, ExecutionRequest, ExportSource,
    MetadataNode, MetadataNodeKind, NullTaskContext, ProviderId, ResultSet, RowChange,
    RowChangeKind, StatementResult, TableConstraintDefinition, TableConstraintKind, Value,
};
use gogosql_data::admin::{AdminView, MaintenanceOp};
use gogosql_data::{DatabaseProvider, Session};
use gogosql_transfer::{
    CsvDataFormat, ExportRequest, ImportRequest, JsonDataFormat, ParquetDataFormat, TransferService,
};
use std::collections::BTreeMap;
use std::sync::Arc;

pub fn env(name: &str, fallback: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| fallback.to_string())
}

/// Opens a session on `provider` with the given connection parameters.
pub fn open(provider: Arc<dyn DatabaseProvider>, parameters: &[(&str, String)]) -> Arc<Session> {
    let descriptor = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "it".into(),
        provider_id: provider.id(),
        parameters: parameters
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect::<BTreeMap<_, _>>(),
        environment: Default::default(),
        is_read_only: false,
    };
    let _ = ProviderId::new("");
    let session = Arc::new(Session::new(provider, descriptor));
    session
        .open(&CancellationToken::none())
        .unwrap_or_else(|e| panic!("connect: {e}"));
    session
}

/// Runs a script through the session as the editor would; the outcomes, errors included.
pub fn execute(session: &Session, sql: &str) -> Vec<StatementResult> {
    let script = session.dialect().split_script(sql);
    let request = ExecutionRequest {
        repeats: script.repeats,
        statements: script.statements,
        options: ExecutionOptions {
            stop_on_error: true,
            ..ExecutionOptions::default()
        },
    };
    let mut out = Vec::new();
    let outcome = session.execute(
        &request,
        &NullTaskContext,
        &CancellationToken::none(),
        &mut |r| out.push(r),
    );
    if let Err(e) = outcome {
        panic!("execute {sql}: {e}");
    }
    out
}

fn first_error(results: &[StatementResult]) -> Option<String> {
    results.iter().find_map(|r| match r {
        StatementResult::Error { .. } => Some(format!("{r:?}")),
        _ => None,
    })
}

/// Runs a script; panics on the first error.
pub fn run(session: &Session, sql: &str) -> Vec<StatementResult> {
    let results = execute(session, sql);
    if let Some(e) = first_error(&results) {
        panic!("{sql}\n=> {e}");
    }
    results
}

/// Runs one statement directly on the driver (no splitting: routine bodies, PL/SQL blocks).
pub fn exec_raw(session: &Session, sql: &str) {
    session
        .with_connection(|c| c.execute(sql, &[]))
        .unwrap_or_else(|e| panic!("{sql}\n=> {e}"));
}

/// Like [`exec_raw`], ignoring a failure (cleanup of objects that may not exist).
pub fn try_raw(session: &Session, sql: &str) {
    let _ = session.with_connection(|c| c.execute(sql, &[]));
}

/// The rows of a query, as text (NULL as `None`), engine types smoothed out.
pub fn rows(session: &Session, sql: &str) -> Vec<Vec<Option<String>>> {
    let (_, rows) = session
        .with_connection(|c| c.query(sql, &[]))
        .unwrap_or_else(|e| panic!("{sql}\n=> {e}"));
    rows.iter().map(|r| r.iter().map(text).collect()).collect()
}

pub fn text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

/// The first result set of a query run through the session (with its edit identity).
pub fn result_set(session: &Session, sql: &str) -> ResultSet {
    run(session, sql)
        .into_iter()
        .find_map(|r| match r {
            StatementResult::ResultSet(rs) => Some(rs),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no result set from {sql}"))
}

/// Every node of the tree under `node` down to `depth` levels, folders and containers only
/// opened.
pub fn walk(session: &Session, depth: usize) -> Vec<MetadataNode> {
    fn go(s: &Session, n: &MetadataNode, d: usize, out: &mut Vec<MetadataNode>) {
        out.push(n.clone());
        let container = matches!(
            n.kind,
            MetadataNodeKind::Folder | MetadataNodeKind::Database | MetadataNodeKind::Schema
        );
        if d == 0 || !container || !n.has_children {
            return;
        }
        match s.children(n) {
            Ok(children) => {
                for c in children {
                    go(s, &c, d - 1, out);
                }
            }
            Err(e) => panic!("children of {}: {e}", n.id),
        }
    }
    let mut out = Vec::new();
    for root in session.roots().expect("roots") {
        go(session, &root, depth, &mut out);
    }
    out
}

/// Finds a node by name (case ignored) and kind, searching the tree to `depth` levels below the
/// containers whose name passes `open` (the database and schema of the test, typically).
pub fn find(
    session: &Session,
    name: &str,
    kind: MetadataNodeKind,
    open: &dyn Fn(&MetadataNode) -> bool,
) -> Option<MetadataNode> {
    fn go(
        s: &Session,
        n: &MetadataNode,
        name: &str,
        kind: MetadataNodeKind,
        open: &dyn Fn(&MetadataNode) -> bool,
        d: usize,
    ) -> Option<MetadataNode> {
        if n.kind == kind && n.name.eq_ignore_ascii_case(name) {
            return Some(n.clone());
        }
        let container = match n.kind {
            MetadataNodeKind::Folder => true,
            MetadataNodeKind::Database | MetadataNodeKind::Schema => open(n),
            _ => false,
        };
        if d == 0 || !container || !n.has_children {
            return None;
        }
        for c in s.children(n).ok()? {
            if let Some(found) = go(s, &c, name, kind, open, d - 1) {
                return Some(found);
            }
        }
        None
    }
    for root in session.roots().expect("roots") {
        if let Some(f) = go(session, &root, name, kind, open, 6) {
            return Some(f);
        }
    }
    None
}

/// A list of failures, asserted empty at the end.
#[derive(Default)]
pub struct Failures(pub Vec<String>);

impl Failures {
    pub fn check(&mut self, what: &str, ok: bool, detail: impl std::fmt::Debug) {
        if !ok {
            self.0.push(format!("{what}: {detail:?}"));
        }
    }
    pub fn assert_none(&self, scenario: &str) {
        assert!(
            self.0.is_empty(),
            "{scenario}: {} failure(s)\n  - {}",
            self.0.len(),
            self.0.join("\n  - ")
        );
    }
}

/// Data editor: reads `select` (columns `id`, `name`, `qty`, key `id`), changes `name` of the
/// first row, deletes the second, inserts one with `new_id`, then checks the table.
pub fn data_editor(session: &Session, select: &str, table: &str, new_id: i64) {
    data_editor_with(session, select, table, new_id, None)
}

/// [`data_editor`]; `identity`, when given, replaces what the engine reported (for a driver that
/// cannot describe where its columns come from, so the writer's own path is still exercised).
pub fn data_editor_with(
    session: &Session,
    select: &str,
    table: &str,
    new_id: i64,
    identity: Option<gogosql_abstractions::ResultIdentity>,
) {
    let mut rs = result_set(session, select);
    if let Some(identity) = identity {
        rs.identity = identity;
    }
    assert!(
        rs.identity.is_editable(),
        "the result is not editable: {:?}",
        rs.identity
    );
    let ord = |n: &str| {
        rs.columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(n))
            .unwrap_or_else(|| panic!("column {n} in {:?}", rs.columns))
    };
    let (id, name, qty) = (ord("id"), ord("name"), ord("qty"));
    let first = rs.rows.rows[0].clone();
    let second = rs.rows.rows[1].clone();
    let second_id = text(&second[id]).unwrap();
    let changes = vec![
        RowChange {
            kind: RowChangeKind::Update,
            original_values: Some(first.clone()),
            changed_values: BTreeMap::from([(name, Value::Text("edited 'quoted'".into()))]),
            original_is_complete: true,
        },
        RowChange {
            kind: RowChangeKind::Delete,
            original_values: Some(second),
            changed_values: BTreeMap::new(),
            original_is_complete: true,
        },
        RowChange {
            kind: RowChangeKind::Insert,
            original_values: None,
            changed_values: BTreeMap::from([
                (id, Value::Int(new_id)),
                (name, Value::Text("inserted".into())),
                (qty, Value::Int(7)),
            ]),
            original_is_complete: false,
        },
    ];
    let preview = gogosql_data::writer::try_preview(session.dialect().as_ref(), &rs, &changes)
        .expect("preview");
    assert_eq!(preview.len(), 3, "{preview:?}");
    let applied = apply_grid(session, &rs, &changes)
        .unwrap_or_else(|e| panic!("apply: {e}\npreview: {preview:#?}"));
    assert_eq!(applied.affected_rows, 3, "{applied:?}");
    let first_id = text(&first[id]).unwrap();
    let got = rows(
        session,
        &format!("SELECT name FROM {table} WHERE id = {first_id}"),
    );
    assert_eq!(got, vec![vec![Some("edited 'quoted'".to_string())]]);
    let got = rows(
        session,
        &format!("SELECT COUNT(*) FROM {table} WHERE id = {second_id}"),
    );
    assert_eq!(got[0][0].as_deref(), Some("0"));
    let got = rows(
        session,
        &format!("SELECT name, qty FROM {table} WHERE id = {new_id}"),
    );
    assert_eq!(
        got,
        vec![vec![Some("inserted".to_string()), Some("7".to_string())]]
    );
}

/// Table designer: `node` has CHECK `qty >= 0` (named `<p>ck_qty`) and UNIQUE (`code`) named
/// `<p>uq_code`. Reads them, then drops the check, adds `<p>ck_name` and `<p>uq_name`
/// (`name`, `code`), runs the ALTER and reads again. (Constraint names are per schema on most
/// engines, hence the prefix.) `unique_as_index`: the engine lists a UNIQUE constraint as a
/// unique index (MySQL), so it is read and added there.
pub fn designer(session: &Session, node: &MetadataNode, p: &str, unique_as_index: bool) {
    let n = |s: &str| format!("{p}{s}");
    let read = || {
        session.invalidate(None);
        session
            .table_definition(node)
            .expect("table definition")
            .expect("a definition")
    };
    let uniques = |d: &gogosql_abstractions::TableDefinition| -> Vec<(String, Vec<String>)> {
        if unique_as_index {
            d.indexes
                .iter()
                .filter(|i| i.is_unique)
                .map(|i| {
                    (
                        i.name.to_lowercase(),
                        i.columns.iter().map(|c| c.name.to_lowercase()).collect(),
                    )
                })
                .collect()
        } else {
            d.constraints
                .iter()
                .filter(|c| c.kind == TableConstraintKind::Unique)
                .map(|c| {
                    (
                        c.name.to_lowercase(),
                        c.columns.iter().map(|c| c.to_lowercase()).collect(),
                    )
                })
                .collect()
        }
    };
    let checks = |d: &gogosql_abstractions::TableDefinition| -> Vec<(String, String)> {
        d.constraints
            .iter()
            .filter(|c| c.kind == TableConstraintKind::Check)
            .map(|c| (c.name.to_lowercase(), c.expression.to_lowercase()))
            .collect()
    };
    let def = read();
    assert!(
        checks(&def)
            .iter()
            .any(|(name, e)| *name == n("ck_qty") && e.contains("qty")),
        "CHECK not read: {:#?}",
        def.constraints
    );
    assert!(
        uniques(&def).contains(&(n("uq_code"), vec!["code".to_string()])),
        "UNIQUE not read: {:#?} {:#?}",
        def.constraints,
        def.indexes
    );
    let mut modified = def.clone();
    modified
        .constraints
        .retain(|c| !c.name.eq_ignore_ascii_case(&n("ck_qty")));
    // Columns as the design names them (Oracle: NAME), the way the designer offers them.
    let column = |name: &str| {
        def.columns
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
            .map(|c| c.name.clone())
            .unwrap()
    };
    let mut check = TableConstraintDefinition::check(n("ck_name"), "name <> 'x'");
    check.original_name = None;
    modified.constraints.push(check);
    if unique_as_index {
        modified
            .indexes
            .push(gogosql_abstractions::IndexDefinition {
                included_columns: Vec::new(),
                owner: Default::default(),
                name: n("uq_name"),
                original_name: None,
                is_unique: true,
                columns: ["name", "code"]
                    .map(|c| gogosql_abstractions::IndexColumn {
                        name: column(c),
                        is_descending: false,
                        ..Default::default()
                    })
                    .to_vec(),
                ..Default::default()
            });
    } else {
        let mut unique =
            TableConstraintDefinition::unique(n("uq_name"), vec![column("name"), column("code")]);
        unique.original_name = None;
        modified.constraints.push(unique);
    }
    let dialect = session.dialect();
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &def, &modified);
    assert!(
        script.limitations.is_empty(),
        "limitations: {:?}",
        script.limitations
    );
    assert!(script.has_statements(), "no ALTER statements");
    for statement in &script.statements {
        exec_raw(session, statement);
    }
    let after = read();
    let check_names: Vec<String> = checks(&after).into_iter().map(|c| c.0).collect();
    let unique_after = uniques(&after);
    assert!(
        !check_names.contains(&n("ck_qty")) && check_names.contains(&n("ck_name")),
        "checks after ALTER: {check_names:?}\nscript: {:#?}",
        script.statements
    );
    assert!(
        unique_after.contains(&(n("uq_code"), vec!["code".to_string()]))
            && unique_after.contains(&(n("uq_name"), vec!["name".to_string(), "code".to_string()])),
        "uniques after ALTER: {unique_after:?}\nscript: {:#?}",
        script.statements
    );
    // Nothing left to change: a second ALTER from the re-read design is empty.
    let again = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &after, &after);
    assert!(!again.has_statements(), "{:?}", again.statements);
}

/// Admin: every admin view, the statistics queries and the object operations on `node`. The
/// table is renamed to `renamed` and back, truncated, commented and maintained.
pub fn admin(
    session: &Session,
    node: &MetadataNode,
    renamed: &str,
    optional_views: &[AdminView],
    failures: &mut Failures,
) {
    let admin = session.provider().admin();
    let dialect = session.dialect();
    let d = dialect.as_ref();
    let try_query = |what: &str, sql: Option<String>, failures: &mut Failures| {
        if let Some(sql) = sql {
            let r = execute(session, &sql);
            failures.check(what, first_error(&r).is_none(), (&sql, first_error(&r)));
        }
    };
    for view in AdminView::ALL {
        // Views over optional extensions (pgAgent, pg_stat_statements) fail where they are not
        // installed; the app shows the engine's message there.
        if optional_views.contains(&view) {
            continue;
        }
        try_query(&format!("view {view:?}"), admin.view_query(view), failures);
    }
    try_query(
        "table statistics",
        admin.table_statistics_query(d, node),
        failures,
    );
    try_query("dependencies", admin.dependencies_query(d, node), failures);
    try_query(
        "table counts",
        admin.table_counts_query(d, node.schema_name.as_deref()),
        failures,
    );
    try_query(
        "comment",
        admin.set_table_comment(d, node, "it's a comment"),
        failures,
    );
    for op in admin.maintenance_ops() {
        if matches!(op, MaintenanceOp::Repair) {
            continue;
        }
        try_query(
            &format!("maintenance {op:?}"),
            admin.maintenance(d, node, op),
            failures,
        );
    }
    if let Some(sql) = admin.rename(d, node, renamed) {
        let r = execute(session, &sql);
        let ok = first_error(&r).is_none();
        failures.check("rename", ok, (&sql, first_error(&r)));
        if ok {
            let mut moved = node.clone();
            moved.name = renamed.to_string();
            moved.qualified_name = Some(match &node.schema_name {
                Some(s) => format!("{}.{}", d.quote_identifier(s), d.quote_identifier(renamed)),
                None => d.quote_identifier(renamed),
            });
            let back = admin.rename(d, &moved, &node.name).unwrap();
            let r = execute(session, &back);
            failures.check(
                "rename back",
                first_error(&r).is_none(),
                (&back, first_error(&r)),
            );
        }
    }
    try_query("truncate", admin.truncate(d, node), failures);
    let q = node.qualified_name.clone().unwrap_or_default();
    let count = rows(session, &format!("SELECT COUNT(*) FROM {q}"));
    failures.check(
        "truncate emptied the table",
        count[0][0].as_deref() == Some("0"),
        &count,
    );
    // Activity monitor.
    match session.activity() {
        Ok(_) => {}
        Err(e) => failures.check("activity", false, e.to_string()),
    }
}

/// Export `qualified` to CSV and JSON and import each into a new table `target_prefix_csv` /
/// `_json` created from the file; the contents must match `select_sorted`, which must select
/// `id, name, qty` ordered by id with `{t}` standing for the table.
pub fn transfer_roundtrip(
    session: &Arc<Session>,
    qualified: &str,
    target_csv: &str,
    target_json: &str,
    select_sorted: &str,
) {
    let service = TransferService::default();
    let dir = tempfile::tempdir().unwrap();
    let expected = rows(session, &select_sorted.replace("{t}", qualified));
    assert!(!expected.is_empty());
    let formats: [(Arc<dyn gogosql_transfer::DataFormat>, &str, &str); 2] = [
        (Arc::new(CsvDataFormat), "csv", target_csv),
        (Arc::new(JsonDataFormat), "json", target_json),
    ];
    for (format, ext, target) in formats {
        let path = dir.path().join(format!("export.{ext}"));
        let request = ExportRequest::new(
            ExportSource::Table {
                qualified_name: qualified.to_string(),
                display_name: "t".into(),
            },
            format.clone(),
            &path,
        );
        let exported = service
            .export(
                session.as_ref(),
                &request,
                &NullTaskContext,
                &CancellationToken::none(),
            )
            .unwrap_or_else(|e| panic!("export {ext}: {e}"));
        assert_eq!(exported.row_count as usize, expected.len(), "{ext}");
        let mut import = ImportRequest::new(&path, format, target);
        import.create_target_if_missing = true;
        let imported = service
            .import(
                session.as_ref(),
                &import,
                &NullTaskContext,
                &CancellationToken::none(),
            )
            .unwrap_or_else(|e| panic!("import {ext}: {e}"));
        assert_eq!(
            imported.inserted_rows as usize,
            expected.len(),
            "{ext}: {:?}",
            imported.rejected
        );
        let got = rows(session, &select_sorted.replace("{t}", target));
        let norm = |r: &Vec<Vec<Option<String>>>| -> Vec<Vec<Option<String>>> {
            r.iter()
                .map(|row| {
                    row.iter()
                        .map(|v| {
                            v.as_ref().map(|s| {
                                // 7 and 7.0 and 7.000 are the same number after a roundtrip
                                // through a format without types.
                                match s.parse::<f64>() {
                                    Ok(n) => format!("{n}"),
                                    Err(_) => s.clone(),
                                }
                            })
                        })
                        .collect()
                })
                .collect()
        };
        assert_eq!(norm(&got), norm(&expected), "{ext} roundtrip");
    }
}

/// Zoned timestamps through Parquet: `source` (a table whose `at` column holds zoned values,
/// ordered by `id`) is exported to a Parquet file and imported into `target`, a table the import
/// creates. Every value must come back as the same instant, whatever the session's time zone.
pub fn transfer_parquet_zoned_timestamps(session: &Arc<Session>, source: &str, target: &str) {
    let service = TransferService::default();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zoned.parquet");
    let format: Arc<dyn gogosql_transfer::DataFormat> = Arc::new(ParquetDataFormat);
    let request = ExportRequest::new(
        ExportSource::Table {
            qualified_name: source.to_string(),
            display_name: "zoned".into(),
        },
        format.clone(),
        &path,
    );
    service
        .export(
            session.as_ref(),
            &request,
            &NullTaskContext,
            &CancellationToken::none(),
        )
        .unwrap_or_else(|e| panic!("export: {e}"));
    let mut import = ImportRequest::new(&path, format, target);
    import.create_target_if_missing = true;
    service
        .import(
            session.as_ref(),
            &import,
            &NullTaskContext,
            &CancellationToken::none(),
        )
        .unwrap_or_else(|e| panic!("import: {e}"));
    let instants = |table: &str| -> Vec<Value> {
        let (_, rows) = session
            .with_connection(|c| c.query(&format!("SELECT at FROM {table} ORDER BY id"), &[]))
            .unwrap_or_else(|e| panic!("{table}: {e}"));
        rows.into_iter().map(|mut r| r.remove(0)).collect()
    };
    let expected = instants(source);
    assert!(
        expected
            .iter()
            .all(|v| matches!(v, Value::DateTimeTz(_) | Value::Null)),
        "{expected:?}"
    );
    // Zoned values compare as instants: the offsets may differ, the moments may not.
    assert_eq!(
        instants(target),
        expected,
        "zoned roundtrip through Parquet"
    );
}

/// "Load more" through a server-side cursor: a query cut at the row limit keeps its cursor, the
/// next batches come from it without running the query again, and running anything else, or a
/// transaction ending, closes it. `series` is a query returning the integers 1..=n in order.
/// `begin` opens a transaction (empty: manual-commit mode does). `reads_keep_cursor`: catalogue
/// reads leave the cursor open (false where the connection can do nothing else while a result is
/// pending, as MySQL's protocol and DuckDB's streaming results: there a read closes it, and the
/// next fetch says so).
pub fn scenario_cursor_load_more(
    session: &Session,
    series: &str,
    n: usize,
    begin: &str,
    reads_keep_cursor: bool,
) {
    let request = |sql: &str| ExecutionRequest {
        repeats: Vec::new(),
        statements: session.dialect().split(sql),
        options: ExecutionOptions {
            max_rows: 10,
            keep_cursor: true,
            ..ExecutionOptions::default()
        },
    };
    let first = |sql: &str| -> ResultSet {
        let mut out = None;
        session
            .execute(
                &request(sql),
                &NullTaskContext,
                &CancellationToken::none(),
                &mut |r| {
                    if let StatementResult::ResultSet(rs) = r {
                        out = Some(rs);
                    }
                },
            )
            .unwrap();
        out.expect("a result set")
    };
    let set = first(series);
    assert_eq!(set.rows.rows.len(), 10);
    assert!(set.rows.is_truncated);
    let cursor = set.rows.cursor.expect("the cursor is kept open");
    let none = CancellationToken::none();
    let batch = session
        .fetch_cursor(cursor, 15, &none)
        .unwrap()
        .expect("open");
    assert_eq!(batch.rows.len(), 15);
    assert_eq!(text(&batch.rows[0][0]).as_deref(), Some("11"));
    assert!(batch.more);
    if reads_keep_cursor {
        // While the cursor is open, catalogue reads still work on the same connection.
        assert!(session.roots().is_ok());
    }
    let rest = session
        .fetch_cursor(cursor, 0, &none)
        .unwrap()
        .expect("open");
    assert_eq!(rest.rows.len(), n - 25);
    assert!(!rest.more);
    assert!(!session.has_cursor(cursor), "an exhausted cursor closes");
    if !reads_keep_cursor {
        // A catalogue read works and closes the pending result; the fetch then says it is gone.
        let set = first(series);
        let cursor = set.rows.cursor.expect("open");
        // Not from the cache: the read has to reach the connection.
        session.invalidate(None);
        // The roots may be fixed folders (ODBC): their first children are always a real read.
        let roots = session.roots().unwrap();
        assert!(session.children(&roots[0]).is_ok());
        assert!(session.fetch_cursor(cursor, 5, &none).unwrap().is_none());
    }
    // A new run closes an open cursor.
    let set = first(series);
    let cursor = set.rows.cursor.unwrap();
    run(session, "SELECT 1");
    assert!(session.fetch_cursor(cursor, 5, &none).unwrap().is_none());
    // A result that fits keeps no cursor.
    let small = first("SELECT 1");
    assert!(small.rows.cursor.is_none() && !small.rows.is_truncated);
    // Inside the user's transaction the cursor lives until the transaction ends.
    if begin.is_empty() {
        session.set_auto_commit(false).unwrap();
    } else {
        run(session, begin);
    }
    let set = first(series);
    let cursor = set.rows.cursor.expect("cursor inside a transaction");
    assert_eq!(
        session
            .fetch_cursor(cursor, 5, &none)
            .unwrap()
            .unwrap()
            .rows
            .len(),
        5
    );
    session.rollback().unwrap();
    assert!(!session.has_cursor(cursor));
    if begin.is_empty() {
        session.set_auto_commit(true).unwrap();
    }
    // An explicit close (the result tab closed).
    let set = first(series);
    let cursor = set.rows.cursor.unwrap();
    session.close_cursor(cursor);
    assert!(!session.has_cursor(cursor));
    run(session, "SELECT 1");
}

/// The trigger editor's Save, as the apply dialog runs it: the statements the engine's
/// `trigger_replace` gives for `definition`, atomic ones in one transaction, the others one
/// after the other, stopping at the first failure. `Err` carries the failure.
pub fn save_trigger(
    session: &Session,
    node: &MetadataNode,
    definition: &str,
) -> Result<(), String> {
    use gogosql_abstractions::{ScriptKind, StatementInfo};
    let drop = session
        .script(node, ScriptKind::Drop)
        .map_err(|e| e.to_string())?;
    let replace = session
        .provider()
        .admin()
        .trigger_replace(
            definition,
            &node.name,
            drop.as_deref(),
            Some(session.dialect().splitter_options()),
        )
        .ok_or("no replace strategy")?;
    if replace.atomic {
        let terminator = session.dialect().statement_terminator().to_string();
        return session
            .run_in_transaction(&gogosql_abstractions::CancellationToken::none(), |conn| {
                for text in &replace.statements {
                    let text = text.trim_end();
                    let text = match text.strip_suffix(terminator.as_str()) {
                        Some(rest) if !terminator.is_empty() => rest,
                        _ => text,
                    };
                    conn.execute(text, &[])?;
                }
                Ok(())
            })
            .map_err(|e| e.to_string());
    }
    let dialect = session.dialect();
    let statements: Vec<StatementInfo> = replace
        .statements
        .iter()
        .enumerate()
        .map(|(index, text)| StatementInfo {
            index,
            text: text.clone(),
            start_offset: 0,
            length: text.len(),
            start_line: 1,
            kind: gogosql_sql::classifier::classify(text, Some(dialect.splitter_options())),
        })
        .collect();
    let request = ExecutionRequest {
        repeats: Vec::new(),
        statements,
        options: ExecutionOptions {
            stop_on_error: true,
            ..ExecutionOptions::default()
        },
    };
    let mut results = Vec::new();
    session
        .execute(
            &request,
            &NullTaskContext,
            &CancellationToken::none(),
            &mut |r| results.push(r),
        )
        .map_err(|e| e.to_string())?;
    match first_error(&results) {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// The trigger's CREATE as the trigger editor loads it.
pub fn trigger_definition(session: &Session, node: &MetadataNode) -> String {
    session
        .script(node, gogosql_abstractions::ScriptKind::Create)
        .unwrap()
        .expect("a trigger script")
}

// ---- scheduled jobs, activity monitor, column privileges --------------------------------------

use gogosql_data::admin::Engine;
use gogosql_data::jobs::{IntervalUnit, Job, JobFlavour, JobSpec, Schedule, ScheduleChange};
use gogosql_data::monitor::{Counters, Sample};
use std::time::{Duration, Instant};

/// Runs one statement directly, the error as text.
pub fn exec_result(session: &Session, sql: &str) -> Result<(), String> {
    session
        .with_connection(|c| c.execute(sql, &[]).map(|_| ()))
        .map_err(|e| format!("{sql}\n=> {e}"))
}

/// The engine family of a session.
pub fn engine_of(session: &Session) -> Engine {
    Engine::of(&session.provider().id())
}

/// The jobs a flavour lists.
pub fn list_jobs(session: &Session, flavour: JobFlavour) -> Vec<Job> {
    rows(session, flavour.list_query())
        .iter()
        .map(|r| Job::from_row(r))
        .collect()
}

/// The listed job whose name (the part after its schema, if any) is `short`, case ignored.
pub fn find_job(session: &Session, flavour: JobFlavour, short: &str) -> Option<Job> {
    list_jobs(session, flavour).into_iter().find(|j| {
        j.name
            .rsplit('.')
            .next()
            .is_some_and(|n| n.eq_ignore_ascii_case(short))
    })
}

fn count(session: &Session, sql: &str) -> i64 {
    rows(session, sql)
        .first()
        .and_then(|r| r.first().cloned().flatten())
        .and_then(|v| v.trim().parse::<f64>().ok())
        .map_or(-1, |v| v as i64)
}

/// What a scheduled job scenario needs from the engine file.
pub struct JobCase<'a> {
    pub flavour: JobFlavour,
    /// Where SQL Server Agent runs the step.
    pub database: &'a str,
    /// The job's body: one row into the log table.
    pub body: &'a str,
    /// Counts the rows of the log table.
    pub count_sql: &'a str,
    /// For a scheduler that starts an enabled job's runs by itself (Oracle): counts the job's
    /// runs in flight. When set, the job is created and left disabled, and the scenario waits
    /// for no run to be in flight before "run now" and before the drop, so a run the scheduler
    /// started on its own never races the test.
    pub running_sql: Option<&'a str>,
}

/// Waits (up to 90 s) until `running_sql` counts no run in flight.
fn wait_idle(session: &Session, running_sql: Option<&str>, failures: &mut Failures) {
    let Some(sql) = running_sql else { return };
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut running = count(session, sql);
    while running != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
        running = count(session, sql);
    }
    failures.check("no run in flight", running == 0, running);
}

/// Scheduled jobs end to end: the scheduler is detected, a job is created, listed, changed,
/// disabled and enabled, run now (its row reaches the log table) and dropped.
pub fn job_scenario(session: &Session, case: &JobCase, failures: &mut Failures) {
    let flavour = case.flavour;
    let d = session.dialect();
    let d = d.as_ref();
    let engine = engine_of(session);
    let detect = gogosql_data::jobs::detect_query(engine).expect("a scheduler");
    let tokens: Vec<String> = rows(session, detect)
        .into_iter()
        .filter_map(|r| r.into_iter().next().flatten())
        .collect();
    let found = gogosql_data::jobs::flavours_from(&tokens);
    failures.check("detected", found.contains(&flavour), &found);

    let short = "it_job";
    if let Some(old) = find_job(session, flavour, short) {
        try_raw(session, &flavour.drop(d, &old));
    }
    let spec = JobSpec {
        name: short.into(),
        enabled: case.running_sql.is_none(),
        schedule: ScheduleChange::Set(Schedule::Every(5, IntervalUnit::Minute)),
        body: case.body.into(),
        description: "it job".into(),
        database: case.database.into(),
    };
    let run_all = |statements: Vec<String>, what: &str, failures: &mut Failures| {
        for sql in statements {
            if let Err(e) = exec_result(session, &sql) {
                failures.check(what, false, e);
                return false;
            }
        }
        true
    };
    match flavour.create(d, &spec) {
        Ok(s) => {
            if !run_all(s, "create", failures) {
                return;
            }
        }
        Err(k) => return failures.check("create", false, k),
    }
    let Some(job) = find_job(session, flavour, short) else {
        return failures.check("listed", false, list_jobs(session, flavour));
    };
    failures.check("listed enabled", job.enabled == spec.enabled, &job);
    failures.check("listed schedule", !job.schedule.trim().is_empty(), &job);
    failures.check(
        "listed body",
        job.body.to_ascii_lowercase().contains("job_log"),
        &job,
    );
    if flavour.supports_description() {
        failures.check("listed description", job.description == "it job", &job);
    }
    if flavour == JobFlavour::SqlServerAgent {
        failures.check(
            "listed step database",
            job.database.eq_ignore_ascii_case(case.database),
            &job,
        );
    }

    // Change the description, the body (two rows) and the schedule.
    let changed = JobSpec {
        name: job.name.clone(),
        schedule: ScheduleChange::Set(Schedule::Every(2, IntervalUnit::Hour)),
        description: "changed".into(),
        database: job.database.clone(),
        ..spec.clone()
    };
    match flavour.alter(d, &job, &changed) {
        Ok(s) => {
            run_all(s, "alter", failures);
        }
        Err(k) => failures.check("alter", false, k),
    }
    match find_job(session, flavour, short) {
        Some(after) => {
            failures.check(
                "schedule changed",
                after.schedule != job.schedule,
                (&job.schedule, &after.schedule),
            );
            if flavour == JobFlavour::SqlServerAgent {
                failures.check(
                    "step database kept",
                    after.database == job.database,
                    (&job.database, &after.database),
                );
            }
            if flavour.supports_description() {
                failures.check(
                    "description changed",
                    after.description == "changed",
                    &after,
                );
            }
        }
        None => failures.check("listed after alter", false, list_jobs(session, flavour)),
    }

    // A self-starting scheduler ends disabled, so it starts no run of its own before "run now".
    let toggles = if case.running_sql.is_some() {
        [true, false]
    } else {
        [false, true]
    };
    for on in toggles {
        if let Err(e) = exec_result(session, &flavour.set_enabled(d, &job, on)) {
            failures.check("enable/disable", false, e);
        }
        let now = find_job(session, flavour, short).map(|j| j.enabled);
        failures.check(&format!("enabled = {on}"), now == Some(on), now);
    }

    wait_idle(session, case.running_sql, failures);
    let before = count(session, case.count_sql);
    match flavour.run_now(d, &job) {
        Ok(sql) => {
            if let Err(e) = exec_result(session, &sql) {
                failures.check("run now", false, e);
            } else {
                let _ = session.with_connection(|c| c.commit());
                let deadline = Instant::now() + Duration::from_secs(90);
                let mut after = before;
                while Instant::now() < deadline {
                    after = count(session, case.count_sql);
                    if after > before {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
                failures.check("run now wrote its row", after > before, (before, after));
            }
        }
        Err(k) => failures.check("run now", false, k),
    }

    wait_idle(session, case.running_sql, failures);
    if let Err(e) = exec_result(session, &flavour.drop(d, &job)) {
        failures.check("drop", false, e);
    }
    failures.check(
        "dropped",
        find_job(session, flavour, short).is_none(),
        list_jobs(session, flavour),
    );
}

fn counters(session: &Session, sql: &str) -> Option<Counters> {
    let (columns, data) = session
        .with_connection(|c| c.query(sql, &[]))
        .unwrap_or_else(|e| panic!("{sql}\n=> {e}"));
    let names: Vec<String> = columns.into_iter().map(|c| c.name).collect();
    let data: Vec<Vec<Option<String>>> =
        data.iter().map(|r| r.iter().map(text).collect()).collect();
    Counters::from_rows(&names, &data)
}

/// The activity monitor's overview: two samples a second apart read back as counters, the
/// point between them has sane, non-negative rates.
pub fn monitor_overview(session: &Session, workload: &str, failures: &mut Failures) {
    let sql = gogosql_data::monitor::overview_query(engine_of(session)).expect("overview");
    let Some(first) = counters(session, sql) else {
        return failures.check("first sample", false, sql);
    };
    let started = Instant::now();
    for _ in 0..20 {
        let _ = rows(session, workload);
        let _ = session.with_connection(|c| c.commit());
    }
    std::thread::sleep(Duration::from_millis(1200));
    let Some(second) = counters(session, sql) else {
        return failures.check("second sample", false, sql);
    };
    let point = Sample::between(&first, &second, started.elapsed().as_secs_f64());
    failures.check("a connection is counted", second.connections >= 1.0, second);
    failures.check(
        "active within connections",
        second.active >= 0.0 && second.active <= second.connections,
        second,
    );
    failures.check(
        "cumulative counters do not go down",
        second.transactions >= first.transactions
            && second.reads >= first.reads
            && second.writes >= first.writes,
        (first, second),
    );
    let rates = [
        point.transactions_per_second,
        point.reads_per_second,
        point.writes_per_second,
    ];
    failures.check(
        "rates finite and non-negative",
        rates.iter().all(|r| r.is_finite() && *r >= 0.0),
        point,
    );
}

/// The columns holding `privilege` for `grantee` (matched as a substring, case ignored), as
/// the catalogue reads them back.
fn granted_columns(
    session: &Session,
    schema: Option<&str>,
    table: &str,
    grantee: &str,
    privilege: &str,
) -> Vec<String> {
    let sql = session
        .provider()
        .admin()
        .column_grants_query(schema, table)
        .expect("column grants");
    let who = grantee.to_ascii_lowercase();
    let mut out: Vec<String> = rows(session, &sql)
        .into_iter()
        .filter(|r| {
            r[0].as_deref()
                .is_some_and(|g| g.to_ascii_lowercase().contains(&who))
                && r[1]
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(privilege))
        })
        .filter_map(|r| r[2].clone())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Column privileges: every privilege the engine grants on columns is granted on the two
/// `columns` (as the catalogue spells them, in sorted order) of the table, read back from the catalogue, then revoked (column by column where the
/// engine can, from the whole table otherwise) and gone from the catalogue.
pub fn column_privilege_scenario(
    session: &Session,
    schema: Option<&str>,
    table: &str,
    qualified: &str,
    grantee: &str,
    columns: [&str; 2],
    failures: &mut Failures,
) {
    let admin = session.provider().admin();
    let dialect = session.dialect();
    let d = dialect.as_ref();
    let both = columns;
    let lower = |c: &str| c.to_ascii_lowercase();
    for privilege in admin.column_privileges() {
        let list = vec![privilege.to_string()];
        let grant = admin
            .grant(
                d,
                &gogosql_data::admin::on_columns(d, &list, &both),
                Some(qualified),
                grantee,
                false,
            )
            .expect("grant");
        let r = execute(session, &grant);
        if let Some(e) = first_error(&r) {
            failures.check(&format!("grant {privilege}"), false, (&grant, e));
            continue;
        }
        let _ = session.with_connection(|c| c.commit());
        let now = granted_columns(session, schema, table, grantee, privilege);
        failures.check(
            &format!("{privilege} read back on both columns"),
            now == vec![lower(both[0]), lower(both[1])],
            (&grant, &now),
        );
        let steps: Vec<(Vec<String>, Vec<String>)> = if admin.revokes_columns() {
            vec![
                (
                    gogosql_data::admin::on_columns(d, &list, &[both[1]]),
                    vec![lower(both[0])],
                ),
                (
                    gogosql_data::admin::on_columns(d, &list, &[both[0]]),
                    Vec::new(),
                ),
            ]
        } else {
            vec![(list.clone(), Vec::new())]
        };
        for (privileges, expected) in steps {
            let revoke = admin
                .revoke(d, &privileges, Some(qualified), grantee)
                .expect("revoke");
            let r = execute(session, &revoke);
            if let Some(e) = first_error(&r) {
                failures.check(&format!("revoke {privilege}"), false, (&revoke, e));
                break;
            }
            let _ = session.with_connection(|c| c.commit());
            let now = granted_columns(session, schema, table, grantee, privilege);
            failures.check(
                &format!("after {revoke}"),
                now == expected,
                (&expected, &now),
            );
        }
    }
}

/// The server properties' variables and sizes views answer rows.
pub fn server_properties(session: &Session, failures: &mut Failures) {
    let admin = session.provider().admin();
    for view in [
        AdminView::ServerVariables,
        AdminView::DatabaseSizes,
        AdminView::TableSizes,
    ] {
        let Some(sql) = admin.view_query(view) else {
            failures.check(&format!("{view:?} offered"), false, ());
            continue;
        };
        let r = execute(session, &sql);
        if let Some(e) = first_error(&r) {
            failures.check(&format!("{view:?}"), false, (&sql, e));
            continue;
        }
        let n = r
            .iter()
            .find_map(|r| match r {
                StatementResult::ResultSet(rs) => Some(rs.rows.rows.len()),
                _ => None,
            })
            .unwrap_or(0);
        failures.check(&format!("{view:?} has rows"), n > 0, &sql);
    }
}

/// EXPLAIN within Stop and the command timeout: a plan comes back; a stopped request ends as
/// cancelled, and the connection still explains afterwards.
pub fn scenario_explain(session: &Session, sql: &str) {
    let none = CancellationToken::none();
    let plan = session
        .explain(sql, &none, 30)
        .unwrap_or_else(|e| panic!("{sql}\n=> {e}"));
    assert!(
        !plan.text.trim().is_empty() || plan.has_tree(),
        "an empty plan"
    );
    let stopped = CancellationToken::new();
    stopped.cancel();
    match session.explain(sql, &stopped, 30) {
        Err(error) => assert!(error.is_cancelled(), "{error}"),
        Ok(_) => panic!("a stopped explain returned a plan"),
    }
    session
        .explain(sql, &none, 30)
        .expect("the connection still explains after a stop");
}

/// Table designer: gives the `name` column of `node` a comment, saves, reads it back from the
/// catalogue, then clears it the same way. The table needs a `name` column (see each engine's
/// `table`).
pub fn designer_column_comment(session: &Session, node: &MetadataNode) {
    let read = || {
        session.invalidate(None);
        session
            .table_definition(node)
            .expect("table definition")
            .expect("a definition")
    };
    let name_of = |d: &gogosql_abstractions::TableDefinition| {
        d.columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case("name"))
            .expect("a name column")
    };
    let dialect = session.dialect();
    let save = |before: &gogosql_abstractions::TableDefinition,
                after: &gogosql_abstractions::TableDefinition| {
        let script = dialect
            .ddl()
            .generate_alter(dialect.as_ref(), before, after);
        assert!(
            script.limitations.is_empty(),
            "limitations: {:?}",
            script.limitations
        );
        assert!(script.has_statements(), "no statements for the comment");
        for statement in &script.statements {
            exec_raw(session, statement);
        }
        script.statements
    };

    let original = read();
    let i = name_of(&original);
    let mut commented = original.clone();
    commented.columns[i].comment = Some("the person's name".into());
    let script = save(&original, &commented);
    let after = read();
    assert_eq!(
        after.columns[name_of(&after)].comment.as_deref(),
        Some("the person's name"),
        "comment not read back; script: {script:#?}"
    );
    let again = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &after, &after);
    assert!(!again.has_statements(), "{:?}", again.statements);

    let mut cleared = after.clone();
    cleared.columns[name_of(&after)].comment = None;
    let script = save(&after, &cleared);
    let after = read();
    assert_eq!(
        after.columns[name_of(&after)].comment,
        None,
        "comment not removed; script: {script:#?}"
    );
}

/// The `name` column's own collation is listed, set, read back, changed and dropped through
/// the designer's DDL; read back unchanged the table needs no statement.
#[allow(dead_code)]
pub fn designer_column_collation(
    session: &Session,
    node: &MetadataNode,
    first: &str,
    second: &str,
) {
    let read = || {
        session.invalidate(None);
        let d = session
            .table_definition(node)
            .expect("table definition")
            .expect("a definition");
        let i = d
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case("name"))
            .expect("a name column");
        (d, i)
    };
    let dialect = session.dialect();
    assert!(dialect.ddl().supports_column_collation());
    let listed = session
        .collations(&gogosql_abstractions::CancellationToken::none())
        .expect("collations");
    for wanted in [first, second] {
        assert!(
            listed.iter().any(|c| c.eq_ignore_ascii_case(wanted)),
            "{wanted} not listed among {} collations",
            listed.len()
        );
    }
    let save = |before: &gogosql_abstractions::TableDefinition,
                after: &gogosql_abstractions::TableDefinition| {
        let script = dialect
            .ddl()
            .generate_alter(dialect.as_ref(), before, after);
        assert!(script.limitations.is_empty(), "{:?}", script.limitations);
        assert!(script.has_statements(), "no statements for the collation");
        for statement in &script.statements {
            exec_raw(session, statement);
        }
        script.statements
    };
    let (original, i) = read();
    assert_eq!(
        original.columns[i].collation, None,
        "the default is no collation of its own"
    );
    let mut current = original;
    for wanted in [Some(first), Some(second), None] {
        let mut changed = current.clone();
        changed.columns[i].collation = wanted.map(str::to_string);
        let script = save(&current, &changed);
        let (after, i) = read();
        assert_eq!(
            after.columns[i].collation.as_deref().map(str::to_lowercase),
            wanted.map(str::to_lowercase),
            "collation not read back; script: {script:#?}"
        );
        let again = dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &after, &after);
        assert!(!again.has_statements(), "{:?}", again.statements);
        current = after;
    }
}

/// A grid write with the default options, without Stop or timeout.
#[allow(dead_code)]
pub fn apply_grid(
    session: &Session,
    rs: &gogosql_abstractions::ResultSet,
    changes: &[gogosql_abstractions::RowChange],
) -> gogosql_abstractions::GgsResult<gogosql_abstractions::RowChangeResult> {
    apply_with(session, rs, changes, Default::default())
}

/// A grid write with `options`, without Stop or timeout.
#[allow(dead_code)]
pub fn apply_with(
    session: &Session,
    rs: &gogosql_abstractions::ResultSet,
    changes: &[gogosql_abstractions::RowChange],
    options: gogosql_data::writer::WriteOptions,
) -> gogosql_abstractions::GgsResult<gogosql_abstractions::RowChangeResult> {
    gogosql_data::writer::apply_limited(
        session,
        rs,
        changes,
        options,
        gogosql_data::writer::WriteLimits::none(),
    )
}

/// Audit cycle 17: in manual-commit mode a write anywhere in the text opens the transaction,
/// not only a write in the leading word: each statement renames row 1 of `t`, which a rollback
/// must undo.
pub fn manual_commit_holds_hidden_writes(s: &Session, t: &str, statements: &[String]) {
    let name = || rows(s, &format!("SELECT name FROM {t} WHERE id = 1"))[0][0].clone();
    let before = name();
    s.set_auto_commit(false).expect("manual commit");
    for sql in statements {
        run(s, sql);
        assert!(s.has_pending_transaction(), "a transaction is open: {sql}");
        s.rollback().expect("rollback");
        assert_eq!(name(), before, "the write was rolled back: {sql}");
    }
    s.set_auto_commit(true).expect("auto commit");
}

/// Audit cycle 10: the session owns the transaction state for the MCP path too. On a table
/// `t` with rows 1..=3 named `one`, `two`, `three`:
/// - an MCP read while the user's work is pending is refused, and that work survives it;
/// - manual-commit mode applies to an MCP write (it stays pending until the user ends it);
/// - an MCP `begin` (when the engine has one) is followed: a later MCP read is refused rather
///   than wrapped in a transaction whose ROLLBACK would end it, and an MCP ROLLBACK ends it.
pub fn mcp_transaction_scenario(s: &Session, t: &str, begin: Option<&str>) {
    use gogosql_abstractions::McpMode;
    use gogosql_data::mcp_exec::{McpGrant, run_checked};
    let mcp = |sql: &str| {
        run_checked(
            s,
            sql,
            McpGrant {
                powers: McpMode::Administrator.preset(),
                allow_procedures: false,
            },
            10,
            &CancellationToken::new(),
            |p| format!("{p:?}"),
        )
    };
    let name = |id: i32| rows(s, &format!("SELECT name FROM {t} WHERE id = {id}"))[0][0].clone();
    let read = format!("SELECT name FROM {t} WHERE id = 1");

    s.set_auto_commit(false).expect("manual commit");
    run(s, &format!("UPDATE {t} SET name = 'pending' WHERE id = 1"));
    assert!(s.has_pending_transaction());
    let refused = mcp(&read).unwrap_err();
    assert!(refused.contains("transaction is open"), "{refused}");
    assert_eq!(
        name(1).as_deref(),
        Some("pending"),
        "the user's work survives"
    );
    s.rollback().expect("rollback");
    assert_eq!(name(1).as_deref(), Some("one"));

    mcp(&format!("UPDATE {t} SET name = 'mcp' WHERE id = 2")).expect("an MCP write");
    assert!(
        s.has_pending_transaction(),
        "manual commit applies to MCP writes"
    );
    s.rollback().expect("rollback");
    assert_eq!(
        name(2).as_deref(),
        Some("two"),
        "the MCP write was not committed"
    );
    s.set_auto_commit(true).expect("auto commit");

    if let Some(begin) = begin {
        mcp(begin).expect("an MCP begin");
        mcp(&format!("UPDATE {t} SET name = 'mcp' WHERE id = 3")).expect("an MCP write");
        assert!(s.has_pending_transaction(), "the MCP begin is followed");
        let refused = mcp(&read).unwrap_err();
        assert!(refused.contains("transaction is open"), "{refused}");
        assert_eq!(
            name(3).as_deref(),
            Some("mcp"),
            "still pending, not rolled back"
        );
        mcp("ROLLBACK").expect("an MCP rollback");
        assert!(!s.has_pending_transaction());
        assert_eq!(name(3).as_deref(), Some("three"));
    }

    assert!(
        !mcp(&read)
            .expect("a read once nothing is pending")
            .is_empty()
    );
    assert!(!s.in_transaction());
}

/// Part of a composite key does not identify a row: a result holding only one of its columns
/// is not editable, one holding all of them is. `table` is the qualified name to (re)create,
/// `drop` the statement that drops it first.
pub fn partial_composite_key_scenario(session: &Session, table: &str, drop: &str) {
    exec_raw(session, drop);
    exec_raw(
        session,
        &format!(
            "CREATE TABLE {table} (a int NOT NULL, b int NOT NULL, v int, PRIMARY KEY (a, b))"
        ),
    );
    exec_raw(
        session,
        &format!("INSERT INTO {table} VALUES (1, 1, 10), (1, 2, 20)"),
    );
    let partial = result_set(session, &format!("SELECT a, v FROM {table}"));
    assert_eq!(
        partial.identity.reason,
        gogosql_abstractions::ResultEditability::NoKey,
        "{:?}",
        partial.identity
    );
    let whole = result_set(session, &format!("SELECT a, b, v FROM {table}"));
    assert_eq!(
        whole.identity.reason,
        gogosql_abstractions::ResultEditability::Editable,
        "{:?}",
        whole.identity
    );
}

/// Runs `sql` through the MCP guard with `powers` granted (procedures not allowed).
#[allow(dead_code)]
pub fn mcp_with(
    s: &Session,
    powers: gogosql_abstractions::McpPowers,
    sql: &str,
) -> Result<Vec<gogosql_data::DriverResult>, String> {
    gogosql_data::mcp_exec::run_checked(
        s,
        sql,
        gogosql_data::mcp_exec::McpGrant {
            powers,
            allow_procedures: false,
        },
        10,
        &gogosql_abstractions::CancellationToken::new(),
        |p| format!("{p:?}"),
    )
}

/// Asserts that each statement is refused by the MCP guard with `powers`, and that `probe`
/// (a query over the target table) reads the same before and after each attempt.
#[allow(dead_code)]
pub fn mcp_refuses_all(
    s: &Session,
    powers: gogosql_abstractions::McpPowers,
    probe: &str,
    statements: &[String],
) {
    let before = rows(s, probe);
    for sql in statements {
        assert!(mcp_with(s, powers, sql).is_err(), "must be refused: {sql}");
        assert_eq!(rows(s, probe), before, "the table survives: {sql}");
    }
}

/// "Copy user": `source` is made a member of `role`; the roles read for it through the provider
/// are granted to `copy` (already created), whose memberships must then read the same. The
/// caller creates the accounts and the role and removes them.
pub fn role_copy_scenario(
    session: &Session,
    role: &str,
    source: &str,
    copy: &str,
    failures: &mut Failures,
) {
    let admin = session.provider().admin();
    let d = session.dialect();
    let read = |account: &str| -> Vec<String> {
        session
            .with_connection(|c| admin.read_role_memberships(c, d.as_ref(), account))
            .unwrap_or_else(|e| panic!("roles of {account}\n=> {e}"))
    };
    exec_raw(
        session,
        &admin.grant_role(d.as_ref(), role, source).unwrap(),
    );
    let roles = read(source);
    failures.check(
        "the source's role is read",
        roles
            .iter()
            .any(|r| r.to_lowercase().starts_with(&role.to_lowercase())),
        &roles,
    );
    for r in &roles {
        exec_raw(session, &admin.grant_role(d.as_ref(), r, copy).unwrap());
    }
    let copied = read(copy);
    failures.check(
        "the copy has the same roles",
        copied == roles,
        (&copied, &roles),
    );
    failures.check(
        "the source account itself is not granted",
        !copied.iter().any(|r| r.eq_ignore_ascii_case(source)),
        &copied,
    );
}

/// A result read page by page through the engine's cursor stays editable when its table has a
/// key: the cursor's fetches return rows only, so the source of the columns is asked of the
/// engine for the statement itself (`DriverConnection::describe_result`) where the fetches cannot
/// say it. `table` is a fresh table of the engine's `table` helper (`id` its primary key).
pub fn scenario_paged_result_is_editable(session: &Session, table: &str) {
    for i in 101..=130 {
        exec_raw(
            session,
            &format!("INSERT INTO {table} (id, name, qty, code) VALUES ({i}, 'n{i}', {i}, 'p{i}')"),
        );
    }
    let _ = session.with_connection(|c| c.commit());
    let request = ExecutionRequest {
        repeats: Vec::new(),
        statements: session
            .dialect()
            .split(&format!("SELECT * FROM {table} WHERE id > 100 ORDER BY id")),
        options: ExecutionOptions {
            max_rows: 10,
            keep_cursor: true,
            ..ExecutionOptions::default()
        },
    };
    let mut set = None;
    session
        .execute(
            &request,
            &NullTaskContext,
            &CancellationToken::none(),
            &mut |r| {
                if let StatementResult::ResultSet(rs) = r {
                    set = Some(rs);
                }
            },
        )
        .unwrap();
    let set = set.expect("a result set");
    assert!(set.rows.is_truncated, "read page by page");
    assert!(set.rows.cursor.is_some(), "through a cursor");
    assert!(set.identity.is_editable(), "{:?}", set.identity);
    // Only the query's own columns: a status column the engine adds to cursor fetches is dropped.
    assert_eq!(set.shown_ordinals().len(), 4, "{:?}", set.columns);
    let name = set
        .columns
        .iter()
        .position(|c| c.name.eq_ignore_ascii_case("name"))
        .expect("the name column");
    let change = RowChange {
        kind: RowChangeKind::Update,
        original_values: Some(set.rows.rows[0].clone()),
        changed_values: BTreeMap::from([(name, Value::Text("edited".into()))]),
        original_is_complete: true,
    };
    // The grid gives the rest of the result up before writing, as the interface does.
    session.close_cursor(set.rows.cursor.expect("checked above"));
    let outcome = apply_grid(session, &set, &[change]).expect("apply");
    assert_eq!(outcome.affected_rows, 1);
    let edited = rows(session, &format!("SELECT name FROM {table} WHERE id = 101"));
    assert_eq!(edited[0][0].as_deref(), Some("edited"));
}

/// The keys pointing at `parent` come from one catalogue query, with the referencing table and
/// its columns paired with the parent's: `child` (column `refp_id`) points at `parent`'s `id`.
pub fn referencing_keys_scenario(session: &Session, parent: &MetadataNode, child: &str) {
    let keys = session
        .referencing_keys_cancellable(parent, &gogosql_abstractions::CancellationToken::none())
        .expect("referencing keys")
        .expect("the engine reads them with one query");
    let found = keys
        .iter()
        .find(|k| k.table.eq_ignore_ascii_case(child))
        .unwrap_or_else(|| panic!("no key of {child}: {keys:?}"));
    assert!(
        found.key.columns.len() == 1 && found.key.columns[0].eq_ignore_ascii_case("refp_id"),
        "{found:?}"
    );
    assert!(
        found.key.referenced_columns[0].eq_ignore_ascii_case("id"),
        "{found:?}"
    );
    assert!(
        found
            .key
            .referenced_table
            .eq_ignore_ascii_case(&parent.name)
    );
}
