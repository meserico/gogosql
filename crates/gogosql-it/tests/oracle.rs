//! Oracle Database Free (gvenzl/oracle-free). `GOGOSQL_IT_ORACLE_HOST`, `_PORT`, `_SERVICE`,
//! `_USER`, `_PASSWORD` (defaults: the container of scripts/integration-tests.py, application
//! user `it` in FREEPDB1). The Oracle client library (Instant Client) must be on the loader path.

mod common;
use common::*;
use gogosql_data::admin::AdminView;

const UNIQUE_AS_INDEX: bool = false;
/// The alert log view needs a grant from SYS beyond SELECT_CATALOG_ROLE.
const OPTIONAL_VIEWS: &[AdminView] = &[AdminView::ServerLog];
use gogosql_abstractions::{MetadataNode, MetadataNodeKind, RowChange, RowChangeKind, Value};
use gogosql_data::{DatabaseProvider, Session};
use std::collections::BTreeMap;
use std::sync::Arc;

fn provider() -> Arc<dyn DatabaseProvider> {
    Arc::new(gogosql_provider_oracle::OracleProvider)
}

/// A session as SYSTEM, the DBA of the container.
fn system() -> Arc<Session> {
    open(
        provider(),
        &[
            ("Host", env("GOGOSQL_IT_ORACLE_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_ORACLE_PORT", "51521")),
            ("ConnectionType", "ServiceName".to_string()),
            ("ServiceName", env("GOGOSQL_IT_ORACLE_SERVICE", "FREEPDB1")),
            ("Username", "system".to_string()),
            (
                "Password",
                env("GOGOSQL_IT_ORACLE_SYSTEM_PASSWORD", "GoGoSql2026"),
            ),
        ],
    )
}

fn session() -> Arc<Session> {
    // The admin views and the activity monitor read DBA_ and V$ views, which a DBA grants with
    // SELECT_CATALOG_ROLE; the container's application user does not have it. Scheduled jobs
    // need CREATE JOB, ending a session ALTER SYSTEM.
    let system = system();
    try_raw(&system, "GRANT SELECT_CATALOG_ROLE TO it");
    try_raw(&system, "GRANT CREATE JOB TO it");
    try_raw(&system, "GRANT ALTER SYSTEM TO it");
    system.close();
    open(
        provider(),
        &[
            ("Host", env("GOGOSQL_IT_ORACLE_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_ORACLE_PORT", "51521")),
            ("ConnectionType", "ServiceName".to_string()),
            ("ServiceName", env("GOGOSQL_IT_ORACLE_SERVICE", "FREEPDB1")),
            ("Username", env("GOGOSQL_IT_ORACLE_USER", "it")),
            ("Password", env("GOGOSQL_IT_ORACLE_PASSWORD", "GoGoSql2026")),
        ],
    )
}

fn table(s: &Session, name: &str) -> String {
    try_raw(s, &format!("DROP TABLE {name} CASCADE CONSTRAINTS PURGE"));
    exec_raw(
        s,
        &format!(
            "CREATE TABLE {name} (id NUMBER(10) PRIMARY KEY, name VARCHAR2(50) NOT NULL, \
             qty NUMBER(10), code VARCHAR2(10), \
             CONSTRAINT {name}_ck_qty CHECK (qty >= 0), CONSTRAINT {name}_uq_code UNIQUE (code))"
        ),
    );
    for (id, n, q, c) in [
        (1, "one", 1, "'a'"),
        (2, "two", 2, "'b'"),
        (3, "three", 3, "'c'"),
    ] {
        exec_raw(
            s,
            &format!("INSERT INTO {name} VALUES ({id}, '{n}', {q}, {c})"),
        );
    }
    let _ = s.with_connection(|c| c.commit());
    name.to_uppercase()
}

fn opener(n: &MetadataNode) -> bool {
    n.name.eq_ignore_ascii_case("it")
}

fn node(s: &Session, name: &str) -> MetadataNode {
    s.invalidate(None);
    find(s, name, MetadataNodeKind::Table, &opener)
        .unwrap_or_else(|| panic!("{name} not in the tree"))
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn explain_plan_within_stop() {
    scenario_explain(&session(), "SELECT 1 FROM dual");
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn connect_and_query() {
    let s = session();
    let info = s.server_info().expect("server info");
    assert!(
        info.product_name.to_lowercase().contains("oracle"),
        "{info:?}"
    );
    let t = table(&s, "q");
    let r = rows(&s, &format!("SELECT id, name, qty FROM {t} ORDER BY id"));
    assert_eq!(r.len(), 3);
    assert_eq!(r[1][1].as_deref(), Some("two"));
    run(
        &s,
        "SELECT 1 FROM dual;\nBEGIN NULL; END;\n/\nSELECT 2 FROM dual;",
    );
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn metadata_tree_with_packages() {
    let s = session();
    table(&s, "meta");
    exec_raw(&s, "CREATE OR REPLACE VIEW meta_v AS SELECT id FROM meta");
    exec_raw(
        &s,
        "CREATE OR REPLACE PACKAGE meta_pkg AS FUNCTION plus(a NUMBER) RETURN NUMBER; END meta_pkg;",
    );
    exec_raw(
        &s,
        "CREATE OR REPLACE PACKAGE BODY meta_pkg AS FUNCTION plus(a NUMBER) RETURN NUMBER IS BEGIN RETURN a + 1; END; END meta_pkg;",
    );
    exec_raw(
        &s,
        "CREATE OR REPLACE PROCEDURE meta_p(a IN NUMBER) AS x NUMBER; BEGIN x := a; END;",
    );
    s.invalidate(None);
    assert!(find(&s, "meta", MetadataNodeKind::Table, &opener).is_some());
    assert!(find(&s, "meta_v", MetadataNodeKind::View, &opener).is_some());
    assert!(find(&s, "meta_p", MetadataNodeKind::Procedure, &opener).is_some());
    // The package: somewhere under a "Packages" folder, whatever kind it is shown as.
    let all = walk_open(&s);
    let pkg = all
        .iter()
        .find(|n| n.name.eq_ignore_ascii_case("meta_pkg"))
        .unwrap_or_else(|| {
            panic!(
                "package not in the tree; folders: {:?}",
                all.iter()
                    .filter(|n| n.kind == MetadataNodeKind::Folder)
                    .map(|n| &n.id)
                    .collect::<Vec<_>>()
            )
        });
    // Below it: the specification and the body.
    let parts = s.children(pkg).expect("package parts");
    let annotations: Vec<_> = parts.iter().filter_map(|p| p.annotation.clone()).collect();
    assert!(
        annotations.contains(&"PACKAGE SPEC".to_string())
            && annotations.contains(&"PACKAGE BODY".to_string()),
        "{parts:?}"
    );
    let admin = s.provider().admin();
    let src = admin
        .package_source_query(Some("IT"), "META_PKG")
        .expect("package source query");
    let r = rows(&s, &src);
    assert!(!r.is_empty(), "no package source");
    let t = node(&s, "meta");
    let def = s.table_definition(&t).unwrap().unwrap();
    assert_eq!(def.columns.len(), 4);
    let script = s
        .script(&t, gogosql_abstractions::ScriptKind::Create)
        .unwrap()
        .unwrap_or_default();
    assert!(script.to_lowercase().contains("create table"), "{script}");
}

/// Every node down to five levels, opening only the `IT` schema.
fn walk_open(s: &Session) -> Vec<MetadataNode> {
    fn go(s: &Session, n: &MetadataNode, d: usize, out: &mut Vec<MetadataNode>) {
        out.push(n.clone());
        let open = match n.kind {
            MetadataNodeKind::Folder => true,
            MetadataNodeKind::Schema | MetadataNodeKind::Database => opener(n),
            _ => false,
        };
        if d == 0 || !open || !n.has_children {
            return;
        }
        for c in s.children(n).unwrap_or_default() {
            go(s, &c, d - 1, out);
        }
    }
    let mut out = Vec::new();
    for r in s.roots().unwrap() {
        go(s, &r, 5, &mut out);
    }
    out
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn data_editor_apply() {
    let s = session();
    let t = table(&s, "edit");
    // OCI does not say where a column comes from: the driver reads the single-table SELECT back
    // and resolves the table and its primary key from the dictionary.
    let rs = result_set(&s, &format!("SELECT id, name, qty FROM {t} ORDER BY id"));
    assert!(rs.identity.is_editable(), "{:?}", rs.identity);
    assert_eq!(rs.identity.key_ordinals, vec![0]);
    assert_eq!(rs.columns.len(), 3, "no ROWID with a complete key");
    data_editor(
        &s,
        &format!("SELECT id, name, qty FROM {t} ORDER BY id"),
        &t,
        10,
    );
    // The same through `SELECT *` and an alias.
    let t = table(&s, "edit_star");
    data_editor(&s, &format!("SELECT e.* FROM it.{t} e ORDER BY id"), &t, 11);
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn grid_edit_by_rowid() {
    let s = session();
    try_raw(&s, "DROP TABLE nokey PURGE");
    exec_raw(
        &s,
        "CREATE TABLE nokey (id NUMBER(10), name VARCHAR2(50), qty NUMBER(10))",
    );
    for (id, n) in [(1, "one"), (2, "two"), (3, "three")] {
        exec_raw(&s, &format!("INSERT INTO nokey VALUES ({id}, '{n}', {id})"));
    }
    let _ = s.with_connection(|c| c.commit());
    // No primary key: ROWID is appended and is the key.
    let rs = result_set(&s, "SELECT * FROM nokey ORDER BY id");
    assert!(rs.identity.is_editable(), "{:?}", rs.identity);
    assert_eq!(rs.columns.last().map(|c| c.name.as_str()), Some("ROWID"));
    assert_eq!(rs.identity.key_ordinals, vec![3]);
    // The appended ROWID is internal: kept in the rows as the key, never shown.
    assert!(rs.columns[3].hidden, "{:?}", rs.columns);
    assert_eq!(rs.shown_ordinals(), vec![0, 1, 2]);
    assert_eq!(rs.without_hidden().columns.len(), 3);
    assert!(!rs.rows.rows[0][3].is_null());
    data_editor(&s, "SELECT * FROM nokey ORDER BY id", "nokey", 12);

    // ROWID selected by the user is the key as it stands; nothing is appended.
    let rs = result_set(&s, "SELECT rowid, name FROM nokey ORDER BY id");
    assert!(rs.identity.is_editable(), "{:?}", rs.identity);
    assert_eq!(rs.columns.len(), 2);
    assert!(
        !rs.columns[0].hidden,
        "a ROWID the query selected stays visible"
    );
    let changes = vec![RowChange {
        kind: RowChangeKind::Update,
        original_values: Some(rs.rows.rows[0].clone()),
        changed_values: BTreeMap::from([(1, Value::Text("by rowid".into()))]),
        original_is_complete: true,
    }];
    let applied = apply_grid(&s, &rs, &changes).expect("apply");
    assert_eq!(applied.affected_rows, 1);
    assert_eq!(
        rows(&s, "SELECT name FROM nokey WHERE id = 1"),
        vec![vec![Some("by rowid".to_string())]]
    );

    // With concurrent change detection the hidden ROWID is still the key, and the other
    // original values (NUMBER, VARCHAR2) are compared too.
    let rs = result_set(&s, "SELECT * FROM nokey ORDER BY id");
    let checked = RowChange {
        kind: RowChangeKind::Update,
        original_values: Some(rs.rows.rows[0].clone()),
        changed_values: BTreeMap::from([(1, Value::Text("checked".into()))]),
        original_is_complete: true,
    };
    let detect = gogosql_data::writer::WriteOptions {
        detect_concurrent_changes: true,
    };
    let applied =
        apply_with(&s, &rs, std::slice::from_ref(&checked), detect).expect("checked apply");
    assert_eq!(applied.affected_rows, 1);
    assert!(
        applied.statements[0].contains("ROWID"),
        "{:?}",
        applied.statements
    );
    // Applied again from the same read, the row no longer matches: a conflict.
    let error = apply_with(&s, &rs, &[checked], detect).unwrap_err();
    assert!(
        matches!(&error, gogosql_abstractions::GgsError::Detailed(d) if d.message_key == "Grid_ConcurrentChange"),
        "{error:?}"
    );

    // A table with a key, the key left out: not editable, and nothing appended.
    let t = table(&s, "edit_part");
    let rs = result_set(&s, &format!("SELECT name, qty FROM {t} ORDER BY qty"));
    assert_eq!(
        rs.identity.reason,
        gogosql_abstractions::ResultEditability::NoKey
    );
    assert_eq!(rs.columns.len(), 2);

    // A join or an aggregate stays read-only.
    for sql in [
        format!("SELECT a.id, b.name FROM {t} a JOIN {t} b ON a.id = b.id"),
        format!("SELECT COUNT(*) FROM {t}"),
    ] {
        assert!(!result_set(&s, &sql).identity.is_editable(), "{sql}");
    }
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn table_designer_constraints() {
    let s = session();
    table(&s, "design");
    designer(&s, &node(&s, "design"), "design_", UNIQUE_AS_INDEX);
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn admin_functions() {
    let s = session();
    try_raw(&s, "DROP TABLE adm_renamed PURGE");
    table(&s, "adm");
    let mut failures = Failures::default();
    admin(
        &s,
        &node(&s, "adm"),
        "adm_renamed",
        OPTIONAL_VIEWS,
        &mut failures,
    );
    failures.assert_none("Oracle admin");
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn export_import_roundtrip() {
    let s = session();
    let t = table(&s, "xfer");
    try_raw(&s, "DROP TABLE xfer_csv PURGE");
    try_raw(&s, "DROP TABLE xfer_json PURGE");
    transfer_roundtrip(
        &s,
        &t,
        "XFER_CSV",
        "XFER_JSON",
        "SELECT id, name, qty FROM {t} ORDER BY id",
    );
}

/// The JDWP debugger: the session attaches to a listener of this process, so the container
/// must reach the host (`GOGOSQL_DEBUG_CALLBACK_HOST`, default `host.containers.internal`).
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn jdwp_debugger_session() {
    use gogosql_data::debugger::{DebugReadiness, oracle::CALLBACK_HOST_ENV};
    if std::env::var(CALLBACK_HOST_ENV).is_err() {
        // SAFETY: the integration tests run on one thread.
        unsafe { std::env::set_var(CALLBACK_HOST_ENV, "host.containers.internal") };
    }
    let s = session();
    let system = open(
        provider(),
        &[
            ("Host", env("GOGOSQL_IT_ORACLE_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_ORACLE_PORT", "51521")),
            ("ConnectionType", "ServiceName".to_string()),
            ("ServiceName", env("GOGOSQL_IT_ORACLE_SERVICE", "FREEPDB1")),
            ("Username", "system".to_string()),
            (
                "Password",
                env("GOGOSQL_IT_ORACLE_SYSTEM_PASSWORD", "GoGoSql2026"),
            ),
        ],
    );
    let source = "PROCEDURE ggs_dbg(n IN NUMBER, res OUT NUMBER) AS
  total NUMBER := 0;
  label VARCHAR2(20) := 'start';
BEGIN
  FOR i IN 1..n LOOP
    total := total + i;
  END LOOP;
  label := 'done';
  res := total;
END;";
    exec_raw(&s, &format!("CREATE OR REPLACE {source}"));
    let debugger = provider().debugger().expect("a debugger");
    let id = "IT.GGS_DBG";
    let readiness = || s.with_connection(|c| debugger.readiness(c, id)).unwrap();
    // The container's user may hold it through DB_DEVELOPER_ROLE already.
    exec_raw(&system, "GRANT DEBUG CONNECT SESSION TO it");
    try_raw(
        &system,
        "BEGIN DBMS_NETWORK_ACL_ADMIN.APPEND_HOST_ACE(host => '*', ace => xs$ace_type(\
         privilege_list => xs$name_list('jdwp'), principal_name => 'IT', \
         principal_type => xs_acl.ptype_db)); END;",
    );
    system.close();
    exec_raw(&s, "ALTER PROCEDURE ggs_dbg COMPILE");
    match readiness() {
        DebugReadiness::Missing { reason_key, hint } => {
            assert_eq!(reason_key, "Debugger_OracleNotDebugCompiled");
            exec_raw(&s, hint.unwrap().trim_end_matches(';'));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(readiness(), DebugReadiness::Ready);

    let line_of = |needle: &str| {
        source
            .lines()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("{needle}")) as i64
            + 1
    };
    let descriptor = s.descriptor().clone();
    let none = gogosql_abstractions::CancellationToken::none();
    let mut target = provider().connect(&descriptor, &none).unwrap();
    let proxy = provider().connect(&descriptor, &none).unwrap();
    let identity = debugger.target_identity(target.as_mut()).unwrap();
    let call = "DECLARE r NUMBER; BEGIN ggs_dbg(3, r); END;";
    let host = descriptor.parameter("Host", "");
    let mut protocol = debugger
        .prepare(proxy, &identity, id, call, Some(host.as_str()))
        .unwrap();
    let prelude = protocol.target_prelude().expect("a prelude");
    let epilogue = protocol.target_epilogue().expect("an epilogue");
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = target
            .execute(&prelude, &[])
            .and_then(|_| target.execute(call, &[]));
        let _ = target.execute(&epilogue, &[]);
        let _ = done_tx.send(r.map(|_| ()).map_err(|e| e.to_string()));
    });
    let first = protocol.wait_for_target().expect("first stop");
    assert_eq!(first.routine_id, id);
    let text = protocol.source(id).unwrap();
    assert!(text.starts_with("PROCEDURE ggs_dbg"), "{text}");
    assert!(first.line <= line_of("total NUMBER"), "{first:?}");
    let body = line_of("total := total + i");
    let mut at = first;
    for _ in 0..10 {
        if at.line == body {
            break;
        }
        at = protocol.step_over().unwrap();
    }
    assert_eq!(at.line, body);
    let stack = protocol.stack().unwrap();
    assert_eq!(stack[0].routine_id, id);
    assert_eq!(stack[0].line, body);
    let vars = protocol.variables().unwrap();
    let get = |vars: &[gogosql_data::debugger::DebugVariable], n: &str| {
        vars.iter()
            .find(|v| v.name == n)
            .unwrap_or_else(|| panic!("{n} in {vars:?}"))
            .clone()
    };
    assert_eq!(get(&vars, "N").value.as_deref(), Some("3"));
    assert_eq!(get(&vars, "TOTAL").value.as_deref(), Some("0"));
    assert_eq!(get(&vars, "LABEL").value.as_deref(), Some("start"));
    let done_line = line_of("label := 'done'");
    protocol.set_breakpoint(id, done_line).unwrap();
    let at = protocol.resume().unwrap();
    assert_eq!(at.line, done_line);
    let vars = protocol.variables().unwrap();
    assert_eq!(get(&vars, "TOTAL").value.as_deref(), Some("6"));
    assert!(protocol.deposit(&get(&vars, "TOTAL"), "40").unwrap());
    assert_eq!(
        get(&protocol.variables().unwrap(), "TOTAL")
            .value
            .as_deref(),
        Some("40")
    );
    protocol.drop_breakpoint(id, done_line).unwrap();
    assert!(protocol.resume().is_err(), "the session ended");
    drop(protocol);
    let result = done_rx
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the call ended");
    assert_eq!(result, Ok(()));
}

/// A result read page by page through the cursor stays editable (its table has a key).
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn cursor_paged_result_is_editable() {
    let s = session();
    let t = table(&s, "paged_edit");
    common::scenario_paged_result_is_editable(&s, &t);
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn cursor_load_more() {
    let s = session();
    scenario_cursor_load_more(
        &s,
        "SELECT LEVEL AS g FROM dual CONNECT BY LEVEL <= 100 ORDER BY g",
        100,
        "",
        true,
    );
}

/// The trigger editor's Save against the server: CREATE OR REPLACE edits in place, a rename
/// creates the new trigger and drops the old, and a definition that does not compile leaves the
/// working trigger as it was.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn trigger_edit_rename_and_failed_save() {
    let s = session();
    for name in ["TRG_AUDIT", "TRG_AUDIT2", "TRG_AUDIT3"] {
        try_raw(&s, &format!("DROP TRIGGER {name}"));
    }
    try_raw(&s, "DROP TABLE trg_t PURGE");
    try_raw(&s, "DROP TABLE trg_log PURGE");
    exec_raw(&s, "CREATE TABLE trg_t (id NUMBER(10) PRIMARY KEY)");
    exec_raw(&s, "CREATE TABLE trg_log (msg VARCHAR2(50))");
    exec_raw(
        &s,
        "CREATE OR REPLACE TRIGGER trg_audit AFTER INSERT ON trg_t FOR EACH ROW\nBEGIN\n  INSERT INTO trg_log VALUES ('v1');\nEND;",
    );
    let trigger = |name: &str| {
        s.invalidate(None);
        find(&s, name, MetadataNodeKind::Trigger, &opener)
            .unwrap_or_else(|| panic!("{name} not under Triggers"))
    };
    let log_after_insert = |id: i32| {
        exec_raw(&s, &format!("INSERT INTO trg_t VALUES ({id})"));
        let r = rows(&s, "SELECT MAX(msg) FROM trg_log");
        exec_raw(&s, "DELETE FROM trg_log");
        r[0][0].clone().unwrap_or_default()
    };
    let triggers = || {
        rows(
            &s,
            "SELECT o.object_name || ':' || o.status FROM user_objects o \
             WHERE o.object_type = 'TRIGGER' AND o.object_name LIKE 'TRG\\_AUDIT%' ESCAPE '\\' \
             ORDER BY 1",
        )
        .into_iter()
        .map(|r| r[0].clone().unwrap_or_default())
        .collect::<Vec<_>>()
    };

    let node = trigger("TRG_AUDIT");
    let definition = trigger_definition(&s, &node);
    assert!(definition.contains("'v1'"), "{definition}");
    save_trigger(&s, &node, &definition.replace("'v1'", "'v2'")).expect("edit");
    assert_eq!(log_after_insert(1), "v2");

    let node = trigger("TRG_AUDIT");
    let definition = trigger_definition(&s, &node);
    let renamed = definition
        .replace("\"TRG_AUDIT\"", "\"TRG_AUDIT2\"")
        .replace("trg_audit", "trg_audit2");
    save_trigger(&s, &node, &renamed).expect("rename");
    assert_eq!(triggers(), vec!["TRG_AUDIT2:VALID".to_string()]);
    assert_eq!(log_after_insert(2), "v2");

    // A body that does not compile: refused, and the trigger keeps working as it was.
    let node = trigger("TRG_AUDIT2");
    let definition = trigger_definition(&s, &node);
    let broken = definition.replace("INSERT INTO", "INSERT INTO no_such_table_x --");
    assert!(save_trigger(&s, &node, &broken).is_err(), "{broken}");
    assert_eq!(triggers(), vec!["TRG_AUDIT2:VALID".to_string()]);
    assert_eq!(log_after_insert(3), "v2");
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn job_scheduler_lifecycle() {
    let s = session();
    try_raw(&s, "CREATE TABLE job_log (n NUMBER)");
    let mut failures = Failures::default();
    job_scenario(
        &s,
        &JobCase {
            flavour: gogosql_data::jobs::JobFlavour::OracleScheduler,
            database: "FREEPDB1",
            body: "INSERT INTO job_log VALUES (1)",
            count_sql: "SELECT COUNT(*) FROM job_log",
            running_sql: Some(
                "SELECT COUNT(*) FROM user_scheduler_running_jobs WHERE job_name = 'IT_JOB'",
            ),
        },
        &mut failures,
    );
    failures.assert_none("Oracle scheduler");
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn admin_monitor_overview() {
    let s = session();
    let mut failures = Failures::default();
    monitor_overview(&s, "SELECT COUNT(*) FROM user_tables", &mut failures);
    failures.assert_none("Oracle monitor");
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn privilege_columns_grant_revoke() {
    let s = session();
    table(&s, "colpriv");
    let dba = system();
    try_raw(&dba, "DROP USER it_colpriv CASCADE");
    let admin = dba.provider().admin();
    run(
        &dba,
        &admin
            .create_user(dba.dialect().as_ref(), "IT_COLPRIV", "Secret_2026")
            .unwrap(),
    );
    dba.close();
    let mut failures = Failures::default();
    column_privilege_scenario(
        &s,
        Some("IT"),
        "COLPRIV",
        "COLPRIV",
        "IT_COLPRIV",
        ["NAME", "QTY"],
        &mut failures,
    );
    let dba = system();
    try_raw(&dba, "DROP USER it_colpriv CASCADE");
    dba.close();
    failures.assert_none("Oracle column privileges");
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn admin_server_properties_views() {
    let s = session();
    table(&s, "props");
    let mut failures = Failures::default();
    server_properties(&s, &mut failures);
    failures.assert_none("Oracle server properties");
}

/// A real block: one session holds a row, a second waits on it; the Locks view names both by
/// `sid,serial#`, and ending the blocker from there frees the waiter.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn lock_blocker_is_ended_from_locks() {
    use std::time::{Duration, Instant};
    let monitor = session();
    table(&monitor, "lockt");
    let holder = session();
    let holder_sid = rows(
        &holder,
        "SELECT SYS_CONTEXT('USERENV', 'SID') || ',' || serial# FROM v$session WHERE sid = SYS_CONTEXT('USERENV', 'SID')",
    )[0][0]
        .clone()
        .unwrap();
    // An open transaction: the driver commits each statement run outside one.
    holder
        .with_connection(|c| {
            c.begin()?;
            c.execute("UPDATE lockt SET qty = 10 WHERE id = 1", &[])
        })
        .expect("hold the row");
    let waiter = session();
    let (tx, rx) = std::sync::mpsc::channel();
    let w = waiter.clone();
    std::thread::spawn(move || {
        let r = exec_result(&w, "UPDATE lockt SET qty = 20 WHERE id = 1");
        let _ = w.with_connection(|c| c.rollback());
        let _ = tx.send(r);
    });
    let sql = monitor
        .provider()
        .admin()
        .view_query(AdminView::Locks)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut blocker = None;
    while Instant::now() < deadline && blocker.is_none() {
        let (columns, data) = monitor.with_connection(|c| c.query(&sql, &[])).unwrap();
        let at = columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case("blocking_sid"))
            .expect("blocking_sid column");
        blocker = data.iter().find_map(|r| text(&r[at]));
        if blocker.is_none() {
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    let blocker = blocker.expect("the block shows in Locks");
    assert_eq!(blocker, holder_sid, "the blocker is the holder");
    assert!(
        monitor.provider().kill_session_sql(&blocker).is_some(),
        "Locks offers ending {blocker}"
    );
    monitor
        .kill_session(&blocker)
        .unwrap_or_else(|e| panic!("kill {blocker}: {e}"));
    let freed = rx.recv_timeout(Duration::from_secs(30));
    assert!(matches!(freed, Ok(Ok(()))), "the waiter went on: {freed:?}");
    assert!(
        exec_result(&holder, "SELECT 1 FROM dual").is_err(),
        "the holder's session is gone"
    );
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn table_designer_column_comment() {
    let s = session();
    table(&s, "commented");
    designer_column_comment(&s, &node(&s, "commented"));
}

/// A select list whose last line ends in a `--` comment: the ROWID appended as the key must
/// not land inside the comment, and the grid saves through it.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn grid_edit_rowid_after_a_line_comment() {
    let s = session();
    try_raw(&s, "DROP TABLE nokey_note PURGE");
    exec_raw(
        &s,
        "CREATE TABLE nokey_note (id NUMBER(10), name VARCHAR2(50), qty NUMBER(10))",
    );
    for (id, n) in [(1, "one"), (2, "two"), (3, "three")] {
        exec_raw(
            &s,
            &format!("INSERT INTO nokey_note VALUES ({id}, '{n}', {id})"),
        );
    }
    let _ = s.with_connection(|c| c.commit());
    let select = "SELECT id, name, qty -- every column\nFROM nokey_note ORDER BY id";
    let rs = result_set(&s, select);
    assert!(rs.identity.is_editable(), "{:?}", rs.identity);
    assert_eq!(rs.columns.last().map(|c| c.name.as_str()), Some("ROWID"));
    assert!(rs.columns[3].hidden, "{:?}", rs.columns);
    assert_eq!(rs.rows.rows.len(), 3);
    data_editor(&s, select, "nokey_note", 13);
}

/// Oracle has no implicit transaction of its own, but manual-commit mode leaves the user's
/// UPDATE pending: an MCP read, which brackets itself in `SET TRANSACTION READ ONLY` ... `ROLLBACK`,
/// would roll the user's work back, so it is refused until the user ends the transaction.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn mcp_read_waits_for_a_pending_transaction() {
    use gogosql_abstractions::{CancellationToken, McpMode};
    use gogosql_data::mcp_exec::{McpGrant, run_checked};
    let s = session();
    let t = table(&s, "mcp_pending");
    let read = |s: &Session| {
        run_checked(
            s,
            &format!("SELECT name FROM {t} WHERE id = 1"),
            McpGrant {
                powers: McpMode::ReadOnly.preset(),
                allow_procedures: false,
            },
            10,
            &CancellationToken::new(),
            |p| format!("{p:?}"),
        )
    };
    s.set_auto_commit(false).expect("manual commit");
    run(&s, &format!("UPDATE {t} SET name = 'pending' WHERE id = 1"));
    assert!(s.in_transaction());
    let refused = read(&s).unwrap_err();
    assert!(refused.contains("transaction is open"), "{refused}");
    assert_eq!(
        rows(&s, &format!("SELECT name FROM {t} WHERE id = 1")),
        vec![vec![Some("pending".to_string())]],
        "the refused read must leave the user's work alone"
    );
    s.rollback().expect("rollback");
    s.set_auto_commit(true).expect("auto commit");
    assert!(!s.in_transaction());
    let read_rows = read(&s).expect("a read once the transaction is over");
    assert!(!read_rows.is_empty());
    assert!(!s.in_transaction(), "the read's own transaction is over");
    let names = rows(&s, &format!("SELECT name FROM {t} WHERE id = 1"));
    assert_eq!(names[0][0].as_deref(), Some("one"));
}

/// Connecting by instance SID instead of a service name: the container's SID is `FREE`.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn connect_by_sid() {
    let s = open(
        provider(),
        &[
            ("Host", env("GOGOSQL_IT_ORACLE_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_ORACLE_PORT", "51521")),
            ("ConnectionType", "Sid".to_string()),
            ("ServiceName", env("GOGOSQL_IT_ORACLE_SID", "FREE")),
            ("Username", "system".to_string()),
            (
                "Password",
                env("GOGOSQL_IT_ORACLE_SYSTEM_PASSWORD", "GoGoSql2026"),
            ),
        ],
    );
    assert_eq!(
        rows(&s, "SELECT 1 FROM dual"),
        vec![vec![Some("1".to_string())]]
    );
    s.close();
}

/// An empty service name is sent as `SERVICE_NAME=`: the listener hands the connection to its
/// default service, which the container's listener has.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn connect_with_an_empty_service_name() {
    let s = open(
        provider(),
        &[
            ("Host", env("GOGOSQL_IT_ORACLE_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_ORACLE_PORT", "51521")),
            ("ConnectionType", "ServiceName".to_string()),
            ("ServiceName", String::new()),
            ("Username", "system".to_string()),
            (
                "Password",
                env("GOGOSQL_IT_ORACLE_SYSTEM_PASSWORD", "GoGoSql2026"),
            ),
        ],
    );
    assert_eq!(
        rows(&s, "SELECT 1 FROM dual"),
        vec![vec![Some("1".to_string())]]
    );
    s.close();
}

/// `q'[…]'` is one literal: a function call written after a quote inside it is still seen, so
/// read-only mode refuses it (and the autonomous-transaction check would see it too).
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn mcp_q_quotes_hide_no_function() {
    use gogosql_abstractions::{CancellationToken, McpMode};
    use gogosql_data::mcp_exec::{McpGrant, run_checked};
    let s = session();
    let t = table(&s, "mcp_qquote");
    let read_only = |sql: &str| {
        run_checked(
            &s,
            sql,
            McpGrant {
                powers: McpMode::ReadOnly.preset(),
                allow_procedures: false,
            },
            10,
            &CancellationToken::new(),
            |p| format!("{p:?}"),
        )
    };
    for sql in [
        "SELECT q'[ ' ]', app.evil_fn(1), ']' FROM dual",
        "SELECT q'{ ' }', evil_fn(1), '}' FROM dual",
        "SELECT nq'! ' !', evil_fn(1), '!' FROM dual",
    ] {
        let refused = read_only(sql).unwrap_err();
        assert!(!refused.is_empty(), "{sql}");
    }
    let read = read_only(&format!("SELECT q'[it's; ok]' AS v, name FROM {t}")).expect("a read");
    assert!(!read.is_empty());
}

/// Audit cycle 9: a function declared `PRAGMA AUTONOMOUS_TRANSACTION` is refused when called
/// without brackets, package-qualified or not, and through a view that selects it.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn mcp_cycle_nine_bare_autonomous_calls_are_refused() {
    let s = session();
    let t = table(&s, "mcp_cycle9");
    exec_raw(
        &s,
        &format!(
            "CREATE OR REPLACE FUNCTION mcp_auto RETURN NUMBER IS \
             PRAGMA AUTONOMOUS_TRANSACTION; \
             BEGIN DELETE FROM {t}; COMMIT; RETURN 1; END;"
        ),
    );
    exec_raw(
        &s,
        "CREATE OR REPLACE PACKAGE mcp_pkg AS FUNCTION f RETURN NUMBER; END;",
    );
    exec_raw(
        &s,
        &format!(
            "CREATE OR REPLACE PACKAGE BODY mcp_pkg AS FUNCTION f RETURN NUMBER IS \
             PRAGMA AUTONOMOUS_TRANSACTION; \
             BEGIN DELETE FROM {t}; COMMIT; RETURN 1; END; END;"
        ),
    );
    exec_raw(
        &s,
        "CREATE OR REPLACE VIEW mcp_auto_v AS SELECT mcp_auto AS v FROM dual",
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
        "SELECT mcp_auto FROM dual".to_string(),
        "SELECT mcp_pkg.f FROM dual".to_string(),
        format!("SELECT name FROM {t} WHERE mcp_auto = 1"),
        "SELECT v FROM mcp_auto_v".to_string(),
    ] {
        assert!(read_only(&sql).is_err(), "must be refused: {sql}");
        assert_eq!(
            rows(&s, &format!("SELECT COUNT(*) AS n FROM {t}")),
            vec![vec![Some("3".to_string())]],
            "nothing deleted: {sql}"
        );
    }
    read_only(&format!("SELECT name FROM {t} WHERE id = 1")).expect("a plain read");
}

/// Audit cycle 10: the user's pending work survives an MCP read, and manual-commit mode
/// applies to MCP writes.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn mcp_transactions_follow_the_session() {
    let s = session();
    let t = table(&s, "mcp_tx");
    mcp_transaction_scenario(&s, &t, None);
}

/// Audit cycle 10: the read-only transaction of an MCP export connection is not committed
/// away by the driver: a write on it is refused by the server (ORA-01456).
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn mcp_read_only_transaction_holds() {
    use gogosql_abstractions::CancellationToken;
    use gogosql_data::mcp_exec::{classify, open_read_only};
    let s = session();
    let t = table(&s, "mcp_ro_hold");
    let select = format!("SELECT name FROM {t}");
    let req = classify(&s, &select);
    let mut conn = open_read_only(&s, &req, &CancellationToken::new()).expect("read-only");
    let refused = conn
        .execute(&format!("UPDATE {t} SET name = 'x' WHERE id = 1"), &[])
        .unwrap_err()
        .to_string();
    assert!(refused.contains("1456"), "{refused}");
}

/// Audit cycle 13: a wrapped routine hides its autonomous pragma and a quoted lower-case name is
/// another routine than its upper-case twin; both are refused, and nothing is deleted. A plain
/// built-in still passes.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn mcp_cycle_thirteen_wrapped_and_quoted_routines_are_refused() {
    use gogosql_abstractions::McpMode;
    let s = session();
    let t = table(&s, "mcp_cycle13");
    exec_raw(
        &s,
        &format!(
            "BEGIN DBMS_DDL.CREATE_WRAPPED('CREATE OR REPLACE FUNCTION mcp_c13_wrapped \
             RETURN NUMBER IS PRAGMA AUTONOMOUS_TRANSACTION; BEGIN DELETE FROM {t}; COMMIT; \
             RETURN 1; END;'); END;"
        ),
    );
    exec_raw(
        &s,
        &format!(
            "CREATE OR REPLACE FUNCTION \"mcp_c13_q\" RETURN NUMBER IS \
             PRAGMA AUTONOMOUS_TRANSACTION; BEGIN DELETE FROM {t}; COMMIT; RETURN 1; END;"
        ),
    );
    let probe = format!("SELECT COUNT(*) FROM {t}");
    let read_only = McpMode::ReadOnly.preset();
    mcp_refuses_all(
        &s,
        read_only,
        &probe,
        &[
            "SELECT mcp_c13_wrapped FROM dual".to_string(),
            "SELECT mcp_c13_wrapped() FROM dual".to_string(),
            "SELECT \"mcp_c13_q\"() FROM dual".to_string(),
            "SELECT \"mcp_c13_q\" FROM dual".to_string(),
        ],
    );
    mcp_with(
        &s,
        read_only,
        &format!("SELECT UPPER(name) FROM {t} WHERE id = 1"),
    )
    .expect("a built-in");
    try_raw(&s, "DROP FUNCTION mcp_c13_wrapped");
    try_raw(&s, "DROP FUNCTION \"mcp_c13_q\"");
}

/// A binary value over the 2000 bytes a RAW literal may hold is written by the dialect as a
/// PL/SQL block that builds the BLOB, and the script runs and stores every byte.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn transfer_long_blob_literal_runs_as_plsql() {
    let s = session();
    let _ = s.with_connection(|c| c.execute("DROP TABLE long_blob PURGE", &[]));
    exec_raw(&s, "CREATE TABLE long_blob (id NUMBER PRIMARY KEY, b BLOB)");
    let bytes: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
    let d = s.dialect();
    let statement = d.finish_literal_statement(
        format!(
            "INSERT INTO long_blob (id, b) VALUES (1, {})",
            d.format_literal(&Value::Bytes(bytes.clone()))
        ),
        gogosql_sql::StatementEnd::Script(""),
    );
    assert!(statement.starts_with("DECLARE"), "{}", &statement[..80]);
    run(&s, &statement);
    // The same value through a data copy: the block is executed on its own.
    exec_raw(&s, "DELETE FROM long_blob");
    exec_raw(
        &s,
        &d.finish_literal_statement(
            format!(
                "INSERT INTO long_blob (id, b) VALUES (1, {})",
                d.format_literal(&Value::Bytes(bytes.clone()))
            ),
            gogosql_sql::StatementEnd::Executed,
        ),
    );
    let r = rows(
        &s,
        "SELECT DBMS_LOB.GETLENGTH(b), RAWTOHEX(DBMS_LOB.SUBSTR(b, 4, 69997)) FROM long_blob",
    );
    assert_eq!(r[0][0].as_deref(), Some("70000"));
    let tail: String = bytes[69_996..].iter().map(|b| format!("{b:02X}")).collect();
    assert_eq!(r[0][1].as_deref(), Some(tail.as_str()));
}

/// Native JSON (21c) and VECTOR (23ai) columns are read as their text, not a failed query.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn connect_json_and_vector_are_read_as_text() {
    let s = session();
    try_raw(&s, "DROP TABLE it_json_vector PURGE");
    exec_raw(
        &s,
        "CREATE TABLE it_json_vector (id NUMBER(5) PRIMARY KEY, doc JSON, v VECTOR(3, FLOAT32))",
    );
    exec_raw(
        &s,
        "INSERT INTO it_json_vector VALUES (1, JSON('{\"a\":1}'), TO_VECTOR('[1,2,3]'))",
    );
    let r = rows(&s, "SELECT id, doc, v FROM it_json_vector");
    assert_eq!(r.len(), 1);
    let doc = r[0][1].clone().unwrap_or_default();
    assert!(doc.contains("\"a\"") && doc.contains('1'), "{doc}");
    let vector = r[0][2].clone().unwrap_or_default();
    assert!(vector.starts_with('[') && vector.contains('2'), "{vector}");
}

/// A `SELECT ... FOR UPDATE` that fails while fetching, outside a transaction, leaves no row
/// locked behind it.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn connect_failed_locking_read_releases_its_locks() {
    let s = session();
    try_raw(&s, "DROP TABLE it_lock_release PURGE");
    exec_raw(
        &s,
        "CREATE TABLE it_lock_release (id NUMBER(5) PRIMARY KEY)",
    );
    exec_raw(
        &s,
        "INSERT INTO it_lock_release SELECT LEVEL FROM dual CONNECT BY LEVEL <= 3",
    );
    let failed = exec_result(
        &s,
        "SELECT id, 1 / (id - 3) FROM it_lock_release ORDER BY id FOR UPDATE",
    );
    assert!(failed.is_err(), "the division by zero must fail the read");
    let other = session();
    let locked = exec_result(
        &other,
        "SELECT id FROM it_lock_release WHERE id = 1 FOR UPDATE NOWAIT",
    );
    assert!(locked.is_ok(), "row 1 is still locked: {locked:?}");
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn admin_copy_user_grants_the_source_roles() {
    let s = system();
    let admin = s.provider().admin();
    let d = s.dialect();
    let clean = |s: &Session| {
        try_raw(s, "DROP USER it_copy_src CASCADE");
        try_raw(s, "DROP USER it_copy_dst CASCADE");
        try_raw(s, "DROP ROLE it_copy_role");
    };
    clean(&s);
    exec_raw(&s, &admin.create_role(d.as_ref(), "IT_COPY_ROLE").unwrap());
    exec_raw(
        &s,
        &admin
            .create_user(d.as_ref(), "IT_COPY_SRC", "Secret_2026")
            .unwrap(),
    );
    exec_raw(
        &s,
        &admin
            .create_user(d.as_ref(), "IT_COPY_DST", "Secret_2026")
            .unwrap(),
    );
    let mut failures = Failures::default();
    role_copy_scenario(
        &s,
        "IT_COPY_ROLE",
        "IT_COPY_SRC",
        "IT_COPY_DST",
        &mut failures,
    );
    clean(&s);
    s.close();
    failures.assert_none("Oracle copy user");
}

/// A session an administrator killed reports a lost connection (ORA-00028 / ORA-01012), so a
/// copy that skips bad rows stops instead of skipping every row after it.
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn connect_killed_session_is_a_lost_connection() {
    let s = session();
    let sid = rows(&s, "SELECT SYS_CONTEXT('USERENV', 'SID') FROM dual")[0][0]
        .clone()
        .expect("sid");
    let admin = system();
    let serial = rows(
        &admin,
        &format!("SELECT serial# FROM v$session WHERE sid = {sid}"),
    )[0][0]
        .clone()
        .expect("serial");
    exec_raw(
        &admin,
        &format!("ALTER SYSTEM KILL SESSION '{sid},{serial}' IMMEDIATE"),
    );
    // The driver call itself, so the session's reconnect cannot hide the error.
    let error = s
        .with_connection(|c| c.query("SELECT 1 FROM dual", &[]))
        .expect_err("the killed session must fail");
    assert!(error.is_connection_lost(), "{error:?}");
}

/// The keys pointing at a table, read with one catalogue query (the Properties panel's
/// References tab and the grid's "Rows referencing this one…").
#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn metadata_referencing_keys() {
    let s = session();
    try_raw(&s, "DROP TABLE refc CASCADE CONSTRAINTS PURGE");
    table(&s, "refp");
    exec_raw(
        &s,
        "CREATE TABLE refc (id NUMBER PRIMARY KEY, refp_id NUMBER REFERENCES refp(id))",
    );
    s.invalidate(None);
    referencing_keys_scenario(&s, &node(&s, "refp"), "refc");
}
