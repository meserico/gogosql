//! PostgreSQL 16 with pldebugger. `GOGOSQL_IT_PG_HOST`, `_PORT`, `_DATABASE`, `_USER`,
//! `_PASSWORD` (defaults: the container of scripts/integration-tests.py).

mod common;
use common::*;
use gogosql_data::admin::AdminView;

const UNIQUE_AS_INDEX: bool = false;
const OPTIONAL_VIEWS: &[AdminView] = &[AdminView::ScheduledJobs, AdminView::ExpensiveQueries];
use gogosql_abstractions::{CancellationToken, MetadataNodeKind};
use gogosql_data::{DatabaseProvider, Session};
use gogosql_provider_postgresql as pg;
use std::sync::Arc;
use std::time::Duration;

const IGNORE: &str = "needs PostgreSQL (scripts/integration-tests.py)";

fn parameters() -> Vec<(&'static str, String)> {
    vec![
        (pg::HOST_PARAMETER, env("GOGOSQL_IT_PG_HOST", "127.0.0.1")),
        (pg::PORT_PARAMETER, env("GOGOSQL_IT_PG_PORT", "55432")),
        (
            pg::DATABASE_PARAMETER,
            env("GOGOSQL_IT_PG_DATABASE", "postgres"),
        ),
        (
            pg::USERNAME_PARAMETER,
            env("GOGOSQL_IT_PG_USER", "postgres"),
        ),
        (
            pg::PASSWORD_PARAMETER,
            env("GOGOSQL_IT_PG_PASSWORD", "GoGoSql2026"),
        ),
        (pg::SSL_MODE_PARAMETER, "Disable".to_string()),
    ]
}

fn provider() -> Arc<dyn DatabaseProvider> {
    Arc::new(pg::PostgreSqlProvider::new())
}

fn session() -> Arc<Session> {
    open(provider(), &parameters())
}

/// A fresh `it.<name>` with ids 1..=3, CHECK `ck_qty`, UNIQUE `uq_code`.
fn table(s: &Session, name: &str) -> String {
    exec_raw(s, "CREATE SCHEMA IF NOT EXISTS it");
    exec_raw(s, &format!("DROP TABLE IF EXISTS it.{name} CASCADE"));
    exec_raw(
        s,
        &format!(
            "CREATE TABLE it.{name} (id integer PRIMARY KEY, name varchar(50) NOT NULL, \
             qty integer, code varchar(10), \
             CONSTRAINT {name}_ck_qty CHECK (qty >= 0), CONSTRAINT {name}_uq_code UNIQUE (code))"
        ),
    );
    exec_raw(
        s,
        &format!(
            "INSERT INTO it.{name} VALUES (1, 'one', 1, 'a'), (2, 'two', 2, 'b'), (3, 'three', 3, 'c')"
        ),
    );
    format!("it.{name}")
}

fn node(s: &Session, name: &str) -> gogosql_abstractions::MetadataNode {
    s.invalidate(None);
    find(s, name, MetadataNodeKind::Table, &|n| {
        n.name.eq_ignore_ascii_case("it") || n.kind == MetadataNodeKind::Database
    })
    .unwrap_or_else(|| panic!("{name} not in the tree"))
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn explain_plan_within_stop() {
    scenario_explain(&session(), "SELECT 1");
}

/// With `standard_conforming_strings = off` the server reads `'a\''` as one string while the
/// editor's splitter reads it differently: an Explain of such a text is refused instead of
/// running the statements after the first.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn explain_refuses_text_the_server_reads_as_several_statements() {
    let s = session();
    let t = table(&s, "explain_split");
    exec_raw(&s, "SET standard_conforming_strings = off");
    let sql = format!("SELECT 'a\\''; DELETE FROM {t}; SELECT 'b'");
    let none = gogosql_abstractions::CancellationToken::none();
    let refused = s.explain(&sql, &none, 30);
    exec_raw(&s, "SET standard_conforming_strings = on");
    let error = refused.expect_err("the explain must be refused");
    assert!(
        format!("{error:?}").contains("Error_PgExplainOneStatement"),
        "{error:?}"
    );
    let left = rows(&s, &format!("SELECT COUNT(*) FROM {t}"));
    assert_eq!(left[0][0].as_deref(), Some("3"));
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn connect_and_query() {
    let _ = IGNORE;
    let s = session();
    let info = s.server_info().expect("server info");
    assert!(
        info.product_name.to_lowercase().contains("postgres"),
        "{info:?}"
    );
    let t = table(&s, "q");
    let r = rows(&s, &format!("SELECT id, name, qty FROM {t} ORDER BY id"));
    assert_eq!(r.len(), 3);
    assert_eq!(r[1][1].as_deref(), Some("two"));
    let rs = result_set(&s, &format!("SELECT id, name FROM {t} WHERE id = 3"));
    assert_eq!(rs.rows.rows.len(), 1);
}

/// A result read page by page through the cursor stays editable (its table has a key).
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn cursor_paged_result_is_editable() {
    let s = session();
    let t = table(&s, "paged_edit");
    common::scenario_paged_result_is_editable(&s, &t);
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn cursor_load_more() {
    let s = session();
    scenario_cursor_load_more(
        &s,
        "SELECT g FROM generate_series(1, 100) AS g ORDER BY g",
        100,
        "BEGIN",
        true,
    );
    // A table read through the cursor stays editable: FETCH describes where columns come from.
    exec_raw(&s, "CREATE SCHEMA IF NOT EXISTS it");
    exec_raw(&s, "DROP TABLE IF EXISTS it.cursor_rows");
    exec_raw(
        &s,
        "CREATE TABLE it.cursor_rows (id integer PRIMARY KEY, v text)",
    );
    exec_raw(
        &s,
        "INSERT INTO it.cursor_rows SELECT g, 'v' || g FROM generate_series(1, 30) g",
    );
    let request = gogosql_abstractions::ExecutionRequest {
        repeats: Vec::new(),
        statements: s
            .dialect()
            .split("SELECT * FROM it.cursor_rows ORDER BY id"),
        options: gogosql_abstractions::ExecutionOptions {
            max_rows: 10,
            keep_cursor: true,
            ..Default::default()
        },
    };
    let mut set = None;
    s.execute(
        &request,
        &gogosql_abstractions::NullTaskContext,
        &CancellationToken::none(),
        &mut |r| {
            if let gogosql_abstractions::StatementResult::ResultSet(rs) = r {
                set = Some(rs);
            }
        },
    )
    .unwrap();
    let set = set.unwrap();
    assert!(set.rows.cursor.is_some());
    assert_eq!(
        set.identity.reason,
        gogosql_abstractions::ResultEditability::Editable
    );
    exec_raw(&s, "DROP TABLE it.cursor_rows");
}

/// "Show all databases": the tree gets a database level, the connection's own first and open,
/// then every database the login can connect to (templates left out), each read through a
/// connection of its own; without it the tree stays the schemas of the connection's database.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn metadata_show_all_databases() {
    let setup = session();
    let exists = setup
        .with_connection(|c| {
            c.query_strings(
                "SELECT datname FROM pg_database WHERE datname = 'it_other'",
                &[],
            )
        })
        .unwrap();
    if exists.is_empty() {
        exec_raw(&setup, "CREATE DATABASE it_other");
    }
    let plain = setup.explorer_roots().unwrap();
    assert!(plain.iter().all(|n| n.kind != MetadataNodeKind::Database));
    setup.close();
    let mut params = parameters();
    params.push((
        gogosql_abstractions::connection_options::SHOW_ALL_DATABASES,
        "true".to_string(),
    ));
    let s = open(provider(), &params);
    assert!(s.lists_databases() && s.shows_all_databases());
    let roots = s.explorer_roots().unwrap();
    let names: Vec<&str> = roots
        .iter()
        .filter(|n| n.kind == MetadataNodeKind::Database)
        .map(|n| n.name.as_str())
        .collect();
    let own = env("GOGOSQL_IT_PG_DATABASE", "postgres");
    assert_eq!(names[0], own);
    assert!(roots[0].is_default_database());
    assert!(names.contains(&"it_other"), "{names:?}");
    assert!(
        !names.iter().any(|n| n.starts_with("template")),
        "{names:?}"
    );
    // The other database's schemas, read through its own connection.
    let other = roots.iter().find(|n| n.name == "it_other").unwrap();
    let schemas = s.children(other).unwrap();
    assert!(schemas.iter().any(|n| n.name == "public"), "{schemas:?}");
    s.close();
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn metadata_tree() {
    let s = session();
    table(&s, "meta");
    exec_raw(
        &s,
        "CREATE OR REPLACE VIEW it.meta_v AS SELECT id FROM it.meta",
    );
    exec_raw(
        &s,
        "CREATE OR REPLACE FUNCTION it.meta_f(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a + 1'",
    );
    exec_raw(&s, "CREATE SEQUENCE IF NOT EXISTS it.meta_s");
    s.invalidate(None);
    let open = |n: &gogosql_abstractions::MetadataNode| {
        n.name.eq_ignore_ascii_case("it") || n.kind == MetadataNodeKind::Database
    };
    assert!(find(&s, "meta", MetadataNodeKind::Table, &open).is_some());
    assert!(find(&s, "meta_v", MetadataNodeKind::View, &open).is_some());
    assert!(find(&s, "meta_f", MetadataNodeKind::Function, &open).is_some());
    assert!(find(&s, "meta_s", MetadataNodeKind::Sequence, &open).is_some());
    let t = node(&s, "meta");
    let def = s.table_definition(&t).unwrap().unwrap();
    assert_eq!(def.columns.len(), 4);
    assert!(def.columns[0].is_primary_key);
    let f = find(&s, "meta_f", MetadataNodeKind::Function, &open).unwrap();
    let routine = s.routine_definition(&f).unwrap();
    assert!(routine.is_some(), "no routine definition for {f:?}");
    let script = s
        .script(&t, gogosql_abstractions::ScriptKind::Create)
        .unwrap()
        .unwrap_or_default();
    assert!(script.to_lowercase().contains("create table"), "{script}");
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn data_editor_apply() {
    let s = session();
    let t = table(&s, "edit");
    data_editor(
        &s,
        &format!("SELECT id, name, qty FROM {t} ORDER BY id"),
        &t,
        10,
    );
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn table_designer_constraints() {
    let s = session();
    table(&s, "design");
    designer(&s, &node(&s, "design"), "design_", UNIQUE_AS_INDEX);
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn admin_functions() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS it.adm_renamed");
    table(&s, "adm");
    let mut failures = Failures::default();
    admin(
        &s,
        &node(&s, "adm"),
        "adm_renamed",
        OPTIONAL_VIEWS,
        &mut failures,
    );
    failures.assert_none("PostgreSQL admin");
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn export_import_roundtrip() {
    let s = session();
    let t = table(&s, "xfer");
    exec_raw(&s, "DROP TABLE IF EXISTS it.xfer_csv");
    exec_raw(&s, "DROP TABLE IF EXISTS it.xfer_json");
    transfer_roundtrip(
        &s,
        &t,
        "it.xfer_csv",
        "it.xfer_json",
        "SELECT id, name, qty FROM {t} ORDER BY id",
    );
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn transfer_parquet_zoned_timestamps_keep_their_instant() {
    // A database whose sessions run in a time zone away from UTC: a zoned value bound without
    // its offset would land one or two hours off.
    let admin = session();
    try_raw(&admin, "CREATE DATABASE it_rome");
    exec_raw(
        &admin,
        "ALTER DATABASE it_rome SET timezone TO 'Europe/Rome'",
    );
    let mut params = parameters();
    for (key, value) in params.iter_mut() {
        if *key == pg::DATABASE_PARAMETER {
            *value = "it_rome".into();
        }
    }
    let s = open(provider(), &params);
    assert_eq!(
        rows(&s, "SHOW timezone")[0][0].as_deref(),
        Some("Europe/Rome")
    );
    exec_raw(&s, "DROP TABLE IF EXISTS public.zoned_src");
    exec_raw(&s, "DROP TABLE IF EXISTS public.zoned_copy");
    exec_raw(
        &s,
        "CREATE TABLE public.zoned_src (id integer PRIMARY KEY, at timestamptz)",
    );
    exec_raw(
        &s,
        "INSERT INTO public.zoned_src VALUES (1, '2024-01-15 08:00:00+00'), \
         (2, '2024-07-15 23:30:00.123456-05'), (3, NULL)",
    );
    transfer_parquet_zoned_timestamps(&s, "public.zoned_src", "public.zoned_copy");
    assert_eq!(
        rows(
            &s,
            "SELECT data_type FROM information_schema.columns \
             WHERE table_name = 'zoned_copy' AND column_name = 'at'"
        )[0][0]
            .as_deref(),
        Some("timestamp with time zone")
    );
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn routine_debugger_session() {
    let s = session();
    exec_raw(&s, "CREATE EXTENSION IF NOT EXISTS pldbgapi");
    exec_raw(&s, "CREATE SCHEMA IF NOT EXISTS it");
    exec_raw(
        &s,
        "CREATE OR REPLACE FUNCTION it.ggs_dbg(n integer) RETURNS integer LANGUAGE plpgsql AS $$\n\
         DECLARE\n\
           total integer := 0;\n\
           i integer;\n\
         BEGIN\n\
           FOR i IN 1..n LOOP\n\
             total := total + i;\n\
           END LOOP;\n\
           RETURN total;\n\
         END;\n\
         $$",
    );
    let oid = rows(&s, "SELECT 'it.ggs_dbg(integer)'::regprocedure::oid")[0][0]
        .clone()
        .unwrap();
    let debugger = provider().debugger().expect("a debugger");
    let readiness = s
        .with_connection(|c| debugger.readiness(c, &oid))
        .expect("readiness");
    assert_eq!(
        readiness,
        gogosql_data::debugger::DebugReadiness::Ready,
        "pldebugger missing"
    );

    let descriptor = s.descriptor().clone();
    let mut target = provider()
        .connect(&descriptor, &CancellationToken::none())
        .unwrap();
    let proxy = provider()
        .connect(&descriptor, &CancellationToken::none())
        .unwrap();
    let identity = debugger.target_identity(target.as_mut()).unwrap();
    let mut protocol = debugger
        .prepare(proxy, &identity, &oid, "SELECT it.ggs_dbg(3)", None)
        .unwrap();
    // The routine's stable key, and the key resolving back to it (with its source).
    let key = protocol.routine_key(&oid).expect("a routine key");
    assert_eq!(key, "it.ggs_dbg(integer)");
    let (resolved, prosrc) = s
        .with_connection(|c| debugger.resolve_key(c, &key))
        .unwrap()
        .expect("resolved");
    assert_eq!(resolved, oid);
    assert!(prosrc.contains("total := total + i"), "{prosrc}");

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = target.query("SELECT it.ggs_dbg(3)", &[]);
        let _ = done_tx.send(
            r.map(|(_, rows)| rows[0][0].to_string())
                .map_err(|e| e.to_string()),
        );
    });

    let first = protocol.wait_for_target().expect("first stop");
    assert_eq!(first.routine_id, oid, "{first:?}");
    let source = protocol.source(&oid).unwrap();
    let line_of = |needle: &str| {
        source
            .lines()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("{needle} in the source")) as i64
            + 1
    };
    let return_line = line_of("RETURN total");
    // Lines are those of the source text: the first statement is the FOR loop.
    assert_eq!(first.line, line_of("FOR i IN"), "{first:?}\n{source}");
    let stack = protocol.stack().unwrap();
    assert!(
        !stack.is_empty() && stack[0].routine_name.contains("ggs_dbg"),
        "{stack:?}"
    );
    assert_eq!(stack[0].line, first.line, "{stack:?}");
    let step = protocol.step_over().unwrap();
    assert_eq!(step.line, line_of("total := total + i"), "{step:?}");
    let vars = protocol.variables().unwrap();
    let names: Vec<&str> = vars.iter().map(|v| v.name.as_str()).collect();
    assert!(names.contains(&"total") && names.contains(&"n"), "{vars:?}");
    let n = vars.iter().find(|v| v.name == "n").unwrap();
    assert_eq!(n.value.as_deref(), Some("3"), "{n:?}");

    protocol.set_breakpoint(&oid, return_line).unwrap();
    let at = protocol.resume().unwrap();
    assert_eq!(at.line, return_line, "stopped at {at:?}, source:\n{source}");
    let vars = protocol.variables().unwrap();
    let total = vars.iter().find(|v| v.name == "total").unwrap();
    assert_eq!(total.value.as_deref(), Some("6"), "{vars:?}");
    protocol.drop_breakpoint(&oid, return_line).unwrap();

    // Let the call finish: the proxy's continue returns (or fails) when the target ends.
    std::thread::spawn(move || {
        let _ = protocol.resume();
        drop(protocol);
    });
    let result = done_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the target call ended");
    assert_eq!(result.as_deref(), Ok("6"));
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn routine_keys_survive_drop_and_recreate() {
    let s = session();
    exec_raw(&s, "CREATE SCHEMA IF NOT EXISTS it");
    let create = "CREATE FUNCTION it.ggs_key(a integer, b text) RETURNS integer LANGUAGE plpgsql \
                  AS $$ BEGIN RETURN a; END; $$";
    exec_raw(&s, "DROP FUNCTION IF EXISTS it.ggs_key(integer, text)");
    exec_raw(&s, create);
    let debugger = provider().debugger().expect("a debugger");
    let key = "it.ggs_key(integer, text)";
    let first = s
        .with_connection(|c| debugger.resolve_key(c, key))
        .unwrap()
        .expect("resolved")
        .0;
    exec_raw(&s, "DROP FUNCTION it.ggs_key(integer, text)");
    assert_eq!(
        s.with_connection(|c| debugger.resolve_key(c, key)).unwrap(),
        None,
        "a dropped routine resolves to nothing"
    );
    exec_raw(&s, create);
    let second = s
        .with_connection(|c| debugger.resolve_key(c, key))
        .unwrap()
        .expect("resolved again");
    assert_ne!(first, second.0, "a new oid");
    assert!(second.1.contains("RETURN a"));
    // Keys saved before (bare oids) still resolve.
    assert_eq!(
        s.with_connection(|c| debugger.resolve_key(c, &second.0))
            .unwrap()
            .map(|r| r.0),
        Some(second.0.clone())
    );
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn concurrent_change_is_a_conflict() {
    use gogosql_abstractions::{GgsError, RowChange, RowChangeKind, Value};
    use gogosql_data::writer::WriteOptions;
    use std::collections::BTreeMap;

    let s = session();
    let other = session();
    exec_raw(&s, "CREATE SCHEMA IF NOT EXISTS it");
    exec_raw(&s, "DROP TABLE IF EXISTS it.occ");
    exec_raw(
        &s,
        "CREATE TABLE it.occ (id integer PRIMARY KEY, name varchar(50), qty integer, doc jsonb)",
    );
    exec_raw(
        &s,
        "INSERT INTO it.occ VALUES (1, 'one', NULL, '{\"a\": 1}'), (2, 'two', 2, NULL)",
    );
    let detect = WriteOptions {
        detect_concurrent_changes: true,
    };
    let sql = "SELECT id, name, qty, doc FROM it.occ ORDER BY id";
    let rs = result_set(&s, sql);
    assert!(rs.identity.is_editable(), "{:?}", rs.identity);
    let update = |row: usize, name: &str| RowChange {
        kind: RowChangeKind::Update,
        original_values: Some(rs.rows.rows[row].clone()),
        changed_values: BTreeMap::from([(1, Value::Text(name.into()))]),
        original_is_complete: true,
    };

    // Unchanged since read (a NULL qty and a jsonb doc included): the checked update matches.
    let applied = apply_with(&s, &rs, &[update(0, "uno")], detect).expect("unchanged row");
    assert_eq!(applied.affected_rows, 1);
    assert!(
        applied.statements[0].contains("\"qty\" IS NULL") && !applied.statements[0].contains("doc"),
        "{:?}",
        applied.statements
    );

    // Someone else changes row 2: the checked update is a conflict and nothing is written.
    exec_raw(&other, "UPDATE it.occ SET qty = 20 WHERE id = 2");
    let error = apply_with(&s, &rs, &[update(1, "due")], detect).unwrap_err();
    match &error {
        GgsError::Detailed(d) => assert_eq!(d.message_key, "Grid_ConcurrentChange"),
        other => panic!("not a conflict: {other:?}"),
    }
    assert_eq!(
        rows(&s, "SELECT name, qty FROM it.occ WHERE id = 2"),
        vec![vec![Some("two".to_string()), Some("20".to_string())]]
    );

    // A delete of a row changed since: a conflict too.
    let delete = RowChange {
        kind: RowChangeKind::Delete,
        original_values: Some(rs.rows.rows[1].clone()),
        changed_values: BTreeMap::new(),
        original_is_complete: true,
    };
    assert!(apply_with(&s, &rs, &[delete], detect).is_err());
    assert_eq!(rows(&s, "SELECT id FROM it.occ WHERE id = 2").len(), 1);

    // Without detection the key alone finds the row and the other change is overwritten.
    let applied = apply_grid(&s, &rs, &[update(1, "due")]).expect("by key");
    assert_eq!(applied.affected_rows, 1);
    assert_eq!(
        rows(&s, "SELECT name FROM it.occ WHERE id = 2"),
        vec![vec![Some("due".to_string())]]
    );
}

/// MCP: procedures are refused in every mode unless allowed; a function that writes fails inside
/// the read-only transaction reads run in.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn mcp_procedures_and_read_only_functions() {
    use gogosql_abstractions::{McpMode, McpPowers};
    use gogosql_data::mcp_exec::{McpGrant, run_checked};
    let s = session();
    exec_raw(&s, "CREATE SCHEMA IF NOT EXISTS it");
    exec_raw(&s, "DROP TABLE IF EXISTS it.mcp_t");
    exec_raw(&s, "CREATE TABLE it.mcp_t (id integer)");
    exec_raw(
        &s,
        "CREATE OR REPLACE FUNCTION it.mcp_writer() RETURNS integer LANGUAGE plpgsql AS \
         $$ BEGIN INSERT INTO it.mcp_t VALUES (1); RETURN 1; END $$",
    );
    exec_raw(
        &s,
        "CREATE OR REPLACE PROCEDURE it.mcp_proc() LANGUAGE plpgsql AS \
         $$ BEGIN INSERT INTO it.mcp_t VALUES (2); END $$",
    );
    let grant = |mode: McpMode, procedures: bool| McpGrant {
        powers: mode.preset(),
        allow_procedures: procedures,
    };
    let go = |sql: &str, g: McpGrant| {
        run_checked(&s, sql, g, 100, &CancellationToken::new(), |p| {
            format!("{p:?}")
        })
    };
    let count = || rows(&s, "SELECT count(*) FROM it.mcp_t")[0][0].clone();

    for mode in [
        McpMode::ReadOnly,
        McpMode::ReadWrite,
        McpMode::Administrator,
    ] {
        for sql in [
            "CALL it.mcp_proc()",
            "DO $$ BEGIN DELETE FROM it.mcp_t; END $$",
        ] {
            let e = go(sql, grant(mode, false)).expect_err(sql);
            assert!(e.contains("procedures"), "{mode:?} {sql}: {e}");
        }
    }
    assert_eq!(count(), Some("0".into()));

    // Read-only: calling a user function needs "execute functions".
    let e = go("SELECT it.mcp_writer()", grant(McpMode::ReadOnly, false)).unwrap_err();
    assert!(e.contains("ExecuteFunctions"), "{e}");
    // Read-write grants it, but a read runs in a READ ONLY transaction: the insert fails.
    let e = go("SELECT it.mcp_writer()", grant(McpMode::ReadWrite, false)).unwrap_err();
    assert!(e.to_lowercase().contains("read-only"), "{e}");
    assert_eq!(count(), Some("0".into()));
    // Reads still work, and the session is usable after the rollback.
    assert!(go("SELECT 1", grant(McpMode::ReadOnly, false)).is_ok());
    // A plain write with the power runs (and is not wrapped).
    go(
        "INSERT INTO it.mcp_t VALUES (5)",
        grant(McpMode::ReadWrite, false),
    )
    .unwrap();
    assert_eq!(count(), Some("1".into()));
    // With the option on, a procedure runs.
    go(
        "CALL it.mcp_proc()",
        McpGrant {
            powers: McpPowers::ALL,
            allow_procedures: true,
        },
    )
    .unwrap();
    assert_eq!(count(), Some("2".into()));
    exec_raw(&s, "DROP TABLE it.mcp_t");
    exec_raw(&s, "DROP FUNCTION it.mcp_writer()");
    exec_raw(&s, "DROP PROCEDURE it.mcp_proc()");
}

/// MCP: locking reads need only row locking (Read-write yes, Read-only no), run in a rolled-back
/// transaction; ALTER TABLE … DROP COLUMN needs ALTER and DROP.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn mcp_row_locking_and_alter_drop() {
    use gogosql_abstractions::{McpMode, McpPower};
    use gogosql_data::mcp_exec::{McpGrant, run_checked};
    let s = session();
    exec_raw(&s, "CREATE SCHEMA IF NOT EXISTS it");
    exec_raw(&s, "DROP TABLE IF EXISTS it.mcp_l");
    exec_raw(
        &s,
        "CREATE TABLE it.mcp_l (id integer primary key, c integer)",
    );
    exec_raw(&s, "INSERT INTO it.mcp_l VALUES (1, 1)");
    let g = |mode: McpMode| McpGrant {
        powers: mode.preset(),
        allow_procedures: false,
    };
    let go = |sql: &str, g: McpGrant| {
        run_checked(&s, sql, g, 100, &CancellationToken::new(), |p| {
            format!("{p:?}")
        })
    };
    for sql in [
        "SELECT * FROM it.mcp_l FOR UPDATE",
        "SELECT * FROM it.mcp_l FOR SHARE",
    ] {
        let e = go(sql, g(McpMode::ReadOnly)).unwrap_err();
        assert!(e.contains("RowLocking"), "{e}");
        let out = go(sql, g(McpMode::ReadWrite)).unwrap();
        assert!(!out.is_empty());
    }
    assert!(!s.has_pending_transaction());
    let mut no_drop = McpMode::ReadWrite.preset();
    no_drop.set(McpPower::Drop, false);
    let e = go(
        "ALTER TABLE it.mcp_l DROP COLUMN c",
        McpGrant {
            powers: no_drop,
            allow_procedures: false,
        },
    )
    .unwrap_err();
    assert!(e.contains("Drop"), "{e}");
    go("ALTER TABLE it.mcp_l DROP COLUMN c", g(McpMode::ReadWrite)).unwrap();
    exec_raw(&s, "DROP TABLE it.mcp_l");
}

fn job_log(s: &Session) {
    exec_raw(s, "CREATE SCHEMA IF NOT EXISTS it");
    exec_raw(s, "CREATE TABLE IF NOT EXISTS it.job_log (n integer)");
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn job_pg_cron_lifecycle() {
    let s = session();
    exec_raw(&s, "CREATE EXTENSION IF NOT EXISTS pg_cron");
    job_log(&s);
    let mut failures = Failures::default();
    job_scenario(
        &s,
        &JobCase {
            flavour: gogosql_data::jobs::JobFlavour::PgCron,
            database: "postgres",
            body: "INSERT INTO it.job_log VALUES (1)",
            count_sql: "SELECT count(*) FROM it.job_log",
            running_sql: None,
        },
        &mut failures,
    );
    failures.assert_none("PostgreSQL pg_cron");
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn job_pgagent_lifecycle() {
    let s = session();
    exec_raw(&s, "CREATE EXTENSION IF NOT EXISTS pgagent");
    job_log(&s);
    let mut failures = Failures::default();
    job_scenario(
        &s,
        &JobCase {
            flavour: gogosql_data::jobs::JobFlavour::PgAgent,
            database: "postgres",
            body: "INSERT INTO it.job_log VALUES (1)",
            count_sql: "SELECT count(*) FROM it.job_log",
            running_sql: None,
        },
        &mut failures,
    );
    failures.assert_none("PostgreSQL pgAgent");
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn admin_monitor_overview() {
    let s = session();
    let mut failures = Failures::default();
    monitor_overview(
        &s,
        "SELECT count(*) FROM pg_catalog.pg_class",
        &mut failures,
    );
    failures.assert_none("PostgreSQL monitor");
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn privilege_columns_grant_revoke() {
    let s = session();
    let admin = s.provider().admin();
    let d = s.dialect();
    table(&s, "colpriv");
    try_raw(&s, "DROP OWNED BY it_colpriv");
    try_raw(&s, "DROP ROLE IF EXISTS it_colpriv");
    run(
        &s,
        &admin
            .create_user(d.as_ref(), "it_colpriv", "Secret_2026")
            .unwrap(),
    );
    let mut failures = Failures::default();
    column_privilege_scenario(
        &s,
        Some("it"),
        "colpriv",
        "it.colpriv",
        "it_colpriv",
        ["name", "qty"],
        &mut failures,
    );
    try_raw(&s, "DROP OWNED BY it_colpriv");
    try_raw(&s, &admin.drop_user(d.as_ref(), "it_colpriv").unwrap());
    failures.assert_none("PostgreSQL column privileges");
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn admin_server_properties_views() {
    let s = session();
    table(&s, "props");
    let mut failures = Failures::default();
    server_properties(&s, &mut failures);
    failures.assert_none("PostgreSQL server properties");
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn table_designer_column_comment() {
    let s = session();
    table(&s, "commented");
    designer_column_comment(&s, &node(&s, "commented"));
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn metadata_routines_after_an_aborted_transaction() {
    // The version gates must not fall back to the pre-10 catalogue after a failed transaction.
    let s = session();
    exec_raw(&s, "CREATE SCHEMA IF NOT EXISTS it");
    exec_raw(
        &s,
        "CREATE OR REPLACE FUNCTION it.f_after_abort() RETURNS integer LANGUAGE sql AS 'SELECT 1'",
    );
    exec_raw(&s, "BEGIN");
    try_raw(&s, "SELECT 1/0");
    // A catalogue read inside the failed transaction fails like any statement would.
    s.invalidate(None);
    if let Ok(roots) = s.roots() {
        for r in &roots {
            let _ = s.children(r);
        }
    }
    exec_raw(&s, "ROLLBACK");
    s.invalidate(None);
    let found = walk(&s, 6)
        .into_iter()
        .any(|n| n.kind == MetadataNodeKind::Function && n.name.contains("f_after_abort"));
    assert!(found, "the function is listed after the rollback");
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn connect_money_follows_the_session_locale() {
    let s = session();
    // Whatever lc_monetary the server runs with, money reads as the server's own numeric text.
    let r = rows(&s, "SELECT 1234.5::money, (1234.5::money)::numeric::text");
    assert_eq!(r[0][0], r[0][1]);
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn connect_listener_notify_sends_the_payload_verbatim() {
    let descriptor = gogosql_abstractions::ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "it".into(),
        provider_id: provider().id(),
        parameters: parameters()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    };
    let listener = pg::listener::PgListener::start(&descriptor, || {}).expect("listener");
    listener.listen("it_notify");
    let payload = r"it's \' a \\ test";
    // Give the LISTEN its turn before the notification is sent.
    std::thread::sleep(Duration::from_millis(500));
    listener.notify("it_notify", payload);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        {
            let shared = listener.shared.lock();
            assert_eq!(shared.error, None);
            if let Some(n) = shared.notifications().iter().next() {
                assert_eq!(n.channel, "it_notify");
                assert_eq!(n.payload, payload);
                break;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no notification arrived"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// MCP `search_data` (and the data search): uuid, jsonb and number columns are read as text, so
/// the filter runs, and a `%` in the text matches only itself.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn mcp_search_data_reads_every_column_as_text() {
    use gogosql_data::text_search::{contains_pattern, table_text_filter};
    let s = session();
    exec_raw(&s, "CREATE SCHEMA IF NOT EXISTS it");
    exec_raw(&s, "DROP TABLE IF EXISTS it.mcp_search");
    exec_raw(
        &s,
        "CREATE TABLE it.mcp_search (id uuid PRIMARY KEY, doc jsonb, n integer, note text)",
    );
    exec_raw(
        &s,
        "INSERT INTO it.mcp_search VALUES \
         ('6f1c6a52-0000-4000-8000-000000000001', '{\"k\": \"Needle\"}', 1, '50% off'), \
         ('6f1c6a52-0000-4000-8000-000000000002', '{\"k\": \"x\"}', 2, '5000 items')",
    );
    let def = s
        .table_definition(&node(&s, "mcp_search"))
        .unwrap()
        .expect("definition");
    let d = s.dialect();
    let count = |text: &str| {
        let pattern = contains_pattern(d.as_ref(), text, false);
        let filter = table_text_filter(d.as_ref(), &def.columns, &pattern, false).unwrap();
        rows(
            &s,
            &format!("SELECT count(*) FROM it.mcp_search WHERE {filter}"),
        )[0][0]
            .clone()
    };
    assert_eq!(count("000000000002"), Some("1".into()), "uuid as text");
    assert_eq!(count("50%"), Some("1".into()), "a % matches itself");
    assert_eq!(
        count("needle"),
        Some("0".into()),
        "jsonb is a binary-like type, left out"
    );
    exec_raw(&s, "DROP TABLE it.mcp_search");
}

/// Audit cycle 9: backslash readings under `standard_conforming_strings = off`, non-ASCII dollar
/// tags and names, record-returning calls with a column list, Unicode-escaped setting names and
/// lexing settings are refused in read-only mode.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn mcp_cycle_nine_bypasses_are_refused() {
    let s = session();
    exec_raw(&s, "CREATE SCHEMA IF NOT EXISTS it");
    exec_raw(&s, "DROP TABLE IF EXISTS it.mcp_cycle9");
    exec_raw(&s, "CREATE TABLE it.mcp_cycle9 (id integer, name text)");
    exec_raw(&s, "INSERT INTO it.mcp_cycle9 VALUES (1, 'one')");
    exec_raw(
        &s,
        "CREATE OR REPLACE FUNCTION it.mcp_rec() RETURNS SETOF record LANGUAGE sql AS \
         $$ SELECT 1 $$",
    );
    let read_only = |sql: &str| {
        gogosql_data::mcp_exec::run_checked(
            &s,
            sql,
            gogosql_data::mcp_exec::McpGrant {
                powers: gogosql_abstractions::McpMode::ReadOnly.preset(),
                allow_procedures: false,
            },
            10,
            &gogosql_abstractions::CancellationToken::new(),
            |p| format!("{p:?}"),
        )
    };
    for sql in [
        "SET standard_conforming_strings = off",
        "SET client_encoding = 'SJIS'",
        "SET U&\"transaction\\005fread\\005fonly\" = off",
        "SET U&\"default_\\0074ransaction_read\\005fonly\" = off",
        "SELECT 'a\\'' , pg_read_file('/etc/hostname') --'",
        "SELECT $€$'$€$, pg_read_file('/etc/hostname') --'",
        "SELECT 1 AS x€$a$, pg_read_file('/etc/hostname') AS y, 2 AS z€$a$",
        "SELECT * FROM it.mcp_rec() AS (x int)",
        "SELECT 1 -- \r'\nDROP TABLE it.mcp_cycle9 -- '",
    ] {
        assert!(read_only(sql).is_err(), "must be refused: {sql}");
        assert_eq!(
            rows(&s, "SELECT COUNT(*) FROM it.mcp_cycle9").len(),
            1,
            "{sql}"
        );
    }
    read_only("SELECT name FROM it.mcp_cycle9").expect("a plain read");
    read_only("SELECT $tag$x$tag$ AS v").expect("an ASCII dollar tag");
}

/// Audit cycle 10: the user's pending work survives an MCP read, and manual-commit mode
/// applies to MCP writes.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn mcp_transactions_follow_the_session() {
    let s = session();
    let t = table(&s, "mcp_tx");
    mcp_transaction_scenario(&s, &t, Some("BEGIN"));
}

/// Audit cycle 13: functions run by ALTER TABLE (defaults, USING) are classified, a session
/// search path and DISCARD are refused read-only, EXPLAIN ANALYZE … INTO creates, and the
/// statement after a routine body is checked. Each attack is refused and the table survives.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn mcp_cycle_thirteen_bypasses_are_refused() {
    use gogosql_abstractions::{McpMode, McpPower};
    let s = session();
    let t = table(&s, "mcp_cycle13");
    try_raw(&s, "DROP TABLE IF EXISTS it.mcp_c13_new");
    let probe = format!(
        "SELECT COUNT(*), SUM(qty), (SELECT COUNT(*) FROM information_schema.columns \
         WHERE table_schema = 'it' AND table_name = 'mcp_cycle13'), \
         to_regclass('it.mcp_c13_new') IS NULL FROM {t}"
    );
    let read_only = McpMode::ReadOnly.preset();
    mcp_refuses_all(
        &s,
        read_only,
        &probe,
        &[
            "SET search_path = it, pg_catalog".to_string(),
            "DISCARD ALL".to_string(),
            format!("EXPLAIN ANALYZE SELECT * INTO it.mcp_c13_new FROM {t}"),
            "SELECT pg_notify('c13', 'x')".to_string(),
            "SELECT pg_stat_reset()".to_string(),
        ],
    );
    let alter = read_only
        .with(McpPower::Alter)
        .with(McpPower::ExecuteFunctions);
    mcp_refuses_all(
        &s,
        alter,
        &probe,
        &[
            format!("ALTER TABLE {t} ADD COLUMN c13 text DEFAULT pg_read_file('/etc/hostname')"),
            format!(
                "ALTER TABLE {t} ALTER COLUMN code TYPE text USING pg_read_file('/etc/hostname')"
            ),
        ],
    );
    let create = read_only.with(McpPower::Create);
    mcp_refuses_all(
        &s,
        create,
        &probe,
        &[format!(
            "CREATE FUNCTION it.mcp_c13_f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; END; \
             DROP TABLE {t}"
        )],
    );
    try_raw(&s, "DROP FUNCTION IF EXISTS it.mcp_c13_f()");
    mcp_with(&s, read_only, &format!("SELECT lower(name) FROM {t}")).expect("a built-in");
}

/// Audit cycle 17: manual commit opens the transaction for a write behind EXPLAIN ANALYZE.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn cursor_manual_commit_sees_writes_past_the_first_word() {
    let s = session();
    let t = table(&s, "manual_hidden");
    manual_commit_holds_hidden_writes(
        &s,
        &t,
        &[format!(
            "EXPLAIN ANALYZE UPDATE {t} SET name = 'hidden' WHERE id = 1"
        )],
    );
}

/// Audit cycle 18: types without a binary decoder are rendered by the server as text, never shown
/// as raw wire bytes; with and without parameters, and through a statement that cannot be wrapped.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn connect_types_without_a_binary_decoder_read_as_text() {
    let s = session();
    let got = rows(
        &s,
        "SELECT 'pg_class'::regclass, ROW(1, 'a'), point(1, 2), \
         'a fat cat'::tsvector, '16/B374D848'::pg_lsn, 7 AS plain",
    );
    assert_eq!(
        got[0],
        vec![
            Some("pg_class".to_string()),
            Some("(1,a)".to_string()),
            Some("(1,2)".to_string()),
            Some("'a' 'cat' 'fat'".to_string()),
            Some("16/B374D848".to_string()),
            Some("7".to_string()),
        ]
    );
    // A FETCH cannot be wrapped: it is read through text as a whole.
    exec_raw(&s, "BEGIN");
    exec_raw(
        &s,
        "DECLARE ggs_types CURSOR FOR SELECT 'pg_type'::regclass, ARRAY[point(0, 1)]",
    );
    let fetched = rows(&s, "FETCH NEXT FROM ggs_types");
    exec_raw(&s, "ROLLBACK");
    assert_eq!(
        fetched[0],
        vec![Some("pg_type".to_string()), Some("{\"(0,1)\"}".to_string())]
    );
    // With a parameter, through the extended protocol.
    let none = CancellationToken::none();
    let mut conn = provider()
        .connect(
            &gogosql_abstractions::ConnectionDescriptor {
                id: uuid::Uuid::new_v4(),
                display_name: "it".into(),
                provider_id: provider().id(),
                parameters: parameters()
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect(),
                environment: Default::default(),
                is_read_only: false,
            },
            &none,
        )
        .expect("connect");
    let (_, values) = conn
        .query(
            "SELECT @name::regclass, @n + 1",
            &[
                (
                    "@name".into(),
                    gogosql_abstractions::Value::Text("pg_proc".into()),
                ),
                ("@n".into(), gogosql_abstractions::Value::Int(41)),
            ],
        )
        .expect("query");
    assert_eq!(
        values[0][0],
        gogosql_abstractions::Value::Text("pg_proc".into())
    );
    assert_eq!(values[0][1], gogosql_abstractions::Value::Int(42));
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn admin_copy_user_grants_the_source_roles() {
    let s = session();
    let admin = s.provider().admin();
    let d = s.dialect();
    let clean = |s: &Session| {
        try_raw(s, "DROP ROLE IF EXISTS it_copy_src");
        try_raw(s, "DROP ROLE IF EXISTS it_copy_dst");
        try_raw(s, "DROP ROLE IF EXISTS it_copy_role");
    };
    clean(&s);
    exec_raw(&s, &admin.create_role(d.as_ref(), "it_copy_role").unwrap());
    exec_raw(
        &s,
        &admin
            .create_user(d.as_ref(), "it_copy_src", "Secret_2026")
            .unwrap(),
    );
    exec_raw(
        &s,
        &admin
            .create_user(d.as_ref(), "it_copy_dst", "Secret_2026")
            .unwrap(),
    );
    let mut failures = Failures::default();
    role_copy_scenario(
        &s,
        "it_copy_role",
        "it_copy_src",
        "it_copy_dst",
        &mut failures,
    );
    clean(&s);
    failures.assert_none("PostgreSQL copy user");
}

/// A mixed-case account picked from the catalogue (`"Bob"`) is never folded into its
/// lower-case neighbour (`bob`): "Copy user" reads and grants the roles of the account picked.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn admin_copy_user_keeps_a_mixed_case_account_apart() {
    let s = session();
    let admin = s.provider().admin();
    let d = s.dialect();
    let clean = |s: &Session| {
        for name in [
            "\"Bob\"",
            "bob",
            "it_case_dst",
            "it_case_upper",
            "it_case_lower",
        ] {
            try_raw(s, &format!("DROP ROLE IF EXISTS {name}"));
        }
    };
    clean(&s);
    for sql in [
        "CREATE ROLE \"Bob\" LOGIN",
        "CREATE ROLE bob LOGIN",
        "CREATE ROLE it_case_dst LOGIN",
        "CREATE ROLE it_case_upper NOLOGIN",
        "CREATE ROLE it_case_lower NOLOGIN",
        "GRANT it_case_upper TO \"Bob\"",
        "GRANT it_case_lower TO bob",
    ] {
        exec_raw(&s, sql);
    }
    let mut failures = Failures::default();
    let picked = gogosql_data::admin::written_account(d.as_ref(), "Bob");
    let roles = s
        .with_connection(|c| admin.read_role_memberships(c, d.as_ref(), &picked))
        .expect("roles of \"Bob\"");
    failures.check(
        "the picked account's roles, not bob's",
        roles == ["it_case_upper"],
        &roles,
    );
    let typed = s
        .with_connection(|c| admin.read_role_memberships(c, d.as_ref(), "Bob"))
        .expect("roles of bob");
    failures.check(
        "typed unquoted folds to bob",
        typed == ["it_case_lower"],
        &typed,
    );
    for r in &roles {
        exec_raw(&s, &admin.grant_role(d.as_ref(), r, "it_case_dst").unwrap());
    }
    let copied = s
        .with_connection(|c| admin.read_role_memberships(c, d.as_ref(), "it_case_dst"))
        .expect("roles of the copy");
    failures.check(
        "the copy has Bob's roles",
        copied == roles,
        (&copied, &roles),
    );
    clean(&s);
    failures.assert_none("PostgreSQL mixed-case copy user");
}

/// Runs one text straight on the driver, telling it nothing about transactions: the driver must
/// learn from the server itself that a `BEGIN` sent earlier opened one.
fn run_in_transaction(s: &Session, sql: &str, max_rows: usize) -> Vec<gogosql_data::DriverResult> {
    let options = gogosql_data::CommandOptions {
        max_rows,
        ..Default::default()
    };
    s.with_connection(|c| c.run(sql, &[], &options, &CancellationToken::none()))
        .unwrap_or_else(|e| panic!("{sql}\n=> {e}"))
        .0
}

/// A result holding a type read through text (`tid`) from a data-modifying WITH is never wrapped
/// (the server refuses such a wrap, which would abort the transaction): the work done earlier in
/// the transaction survives and commits.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn connect_transaction_survives_a_text_read_result() {
    let s = session();
    let t = table(&s, "wrap_keep");
    exec_raw(&s, "BEGIN");
    exec_raw(&s, &format!("INSERT INTO {t} VALUES (10, 'ten', 10, 'z')"));
    let results = run_in_transaction(
        &s,
        &format!("WITH d AS (DELETE FROM {t} WHERE id = 1 RETURNING ctid, id) SELECT * FROM d"),
        0,
    );
    assert!(
        matches!(&results[0], gogosql_data::DriverResult::Rows { rows, .. } if rows.len() == 1),
        "{results:?}"
    );
    // A trial prepare the server refuses (several statements) leaves the transaction usable.
    let batch = run_in_transaction(&s, "SELECT 1; SELECT 2", 0);
    assert_eq!(batch.len(), 2, "{batch:?}");
    exec_raw(&s, "COMMIT");
    let ids = rows(&s, &format!("SELECT id FROM {t} ORDER BY id"));
    let ids: Vec<_> = ids
        .iter()
        .map(|r| r[0].clone().unwrap_or_default())
        .collect();
    assert_eq!(ids, ["2", "3", "10"]);
}

/// A text read through the simple protocol keeps at most `max_rows` rows and says it was cut.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn connect_simple_protocol_result_stops_at_max_rows() {
    let s = session();
    exec_raw(&s, "BEGIN");
    let results = run_in_transaction(
        &s,
        "SELECT g, point(g, g) FROM generate_series(1, 100000) g; SELECT 2",
        50,
    );
    exec_raw(&s, "ROLLBACK");
    match &results[0] {
        gogosql_data::DriverResult::Rows {
            rows, truncated, ..
        } => {
            assert_eq!(rows.len(), 50);
            assert!(truncated);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(results.len(), 2, "{results:?}");
}

/// Index shapes the designer cannot write back are kept as they are; expressions and INCLUDE are
/// read.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn table_designer_reads_index_shapes() {
    let s = session();
    let t = table(&s, "ix_shapes");
    for sql in [
        format!("CREATE INDEX ix_shapes_expr ON {t} (lower(name)) INCLUDE (qty)"),
        format!("CREATE INDEX ix_shapes_hash ON {t} USING hash (name)"),
        format!("CREATE INDEX ix_shapes_part ON {t} (qty) WHERE qty > 1"),
        format!("CREATE INDEX ix_shapes_nulls ON {t} (qty NULLS FIRST)"),
    ] {
        exec_raw(&s, &sql);
    }
    let definition = s
        .with_connection(|c| pg::catalog::read_table_definition(c, "it", "ix_shapes"))
        .expect("definition")
        .expect("table");
    let index = |name: &str| {
        definition
            .indexes
            .iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("{name} missing: {:?}", definition.indexes))
    };
    let expr = index("ix_shapes_expr");
    assert_eq!(
        expr.columns[0].expression.as_deref(),
        Some("lower(name::text)")
    );
    assert_eq!(expr.included_columns, ["qty"]);
    assert!(expr.read_only_reason.is_none());
    for kept in ["ix_shapes_hash", "ix_shapes_part", "ix_shapes_nulls"] {
        assert_eq!(
            index(kept).read_only_reason.as_deref(),
            Some(pg::catalog::INDEX_KEPT_AS_IS)
        );
    }
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn table_designer_column_collation() {
    let s = session();
    table(&s, "collated");
    designer_column_collation(&s, &node(&s, "collated"), "C", "POSIX");
}

/// The keys pointing at a table, read with one catalogue query (the Properties panel's
/// References tab and the grid's "Rows referencing this one…").
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn metadata_referencing_keys() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS it.refc");
    table(&s, "refp");
    exec_raw(
        &s,
        "CREATE TABLE it.refc (id int PRIMARY KEY, refp_id int REFERENCES it.refp(id))",
    );
    s.invalidate(None);
    referencing_keys_scenario(&s, &node(&s, "refp"), "refc");
}
