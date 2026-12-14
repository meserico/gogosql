//! MySQL 8. `GOGOSQL_IT_MYSQL_HOST`, `_PORT`, `_USER`, `_PASSWORD` (defaults: the container of
//! scripts/integration-tests.py). The tests work in the database `it`.

mod common;
use common::*;
use gogosql_data::admin::AdminView;

/// MySQL lists a UNIQUE constraint as a unique index.
const UNIQUE_AS_INDEX: bool = true;
const OPTIONAL_VIEWS: &[AdminView] = &[];
use gogosql_abstractions::{MetadataNode, MetadataNodeKind};
use gogosql_data::{DatabaseProvider, Session};
use std::sync::Arc;

fn provider() -> Arc<dyn DatabaseProvider> {
    Arc::new(gogosql_provider_mysql::MySqlProvider::new())
}

fn session() -> Arc<Session> {
    open(
        provider(),
        &[
            ("Host", env("GOGOSQL_IT_MYSQL_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_MYSQL_PORT", "53306")),
            ("Database", "it".to_string()),
            ("Username", env("GOGOSQL_IT_MYSQL_USER", "root")),
            ("Password", env("GOGOSQL_IT_MYSQL_PASSWORD", "GoGoSql2026")),
        ],
    )
}

fn table(s: &Session, name: &str) -> String {
    exec_raw(s, &format!("DROP TABLE IF EXISTS it.{name}"));
    exec_raw(
        s,
        &format!(
            "CREATE TABLE it.{name} (id int PRIMARY KEY, name varchar(50) NOT NULL, \
             qty int, code varchar(10), \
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

fn opener(n: &MetadataNode) -> bool {
    n.name.eq_ignore_ascii_case("it")
}

fn node(s: &Session, name: &str) -> MetadataNode {
    s.invalidate(None);
    find(s, name, MetadataNodeKind::Table, &opener)
        .unwrap_or_else(|| panic!("{name} not in the tree"))
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn explain_plan_within_stop() {
    scenario_explain(&session(), "SELECT 1");
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn connect_and_query() {
    let s = session();
    let info = s.server_info().expect("server info");
    assert!(info.parsed_version.is_some_and(|v| v.0 >= 8), "{info:?}");
    let t = table(&s, "q");
    let r = rows(&s, &format!("SELECT id, name, qty FROM {t} ORDER BY id"));
    assert_eq!(r.len(), 3);
    assert_eq!(r[1][1].as_deref(), Some("two"));
    run(&s, "DELIMITER //\nSELECT 1 //\nDELIMITER ;\nSELECT 2;");
}

/// The explorer lists the connection's own database only unless "Show all databases" is on;
/// the catalogue's roots (schema pickers, compare, transfer) keep every database either way.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn metadata_show_all_databases() {
    let setup = session();
    exec_raw(&setup, "CREATE DATABASE IF NOT EXISTS it_other");
    let own_only: Vec<String> = setup
        .explorer_roots()
        .unwrap()
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert_eq!(own_only, ["it"]);
    assert!(setup.roots().unwrap().iter().any(|n| n.name == "it_other"));
    setup.close();
    let s = open(
        provider(),
        &[
            ("Host", env("GOGOSQL_IT_MYSQL_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_MYSQL_PORT", "53306")),
            ("Database", "it".to_string()),
            ("Username", env("GOGOSQL_IT_MYSQL_USER", "root")),
            ("Password", env("GOGOSQL_IT_MYSQL_PASSWORD", "GoGoSql2026")),
            (
                gogosql_abstractions::connection_options::SHOW_ALL_DATABASES,
                "true".to_string(),
            ),
        ],
    );
    let roots = s.explorer_roots().unwrap();
    assert!(roots.iter().any(|n| n.name == "it_other"));
    let marked: Vec<&str> = roots
        .iter()
        .filter(|n| n.is_connection_database())
        .map(|n| n.name.as_str())
        .collect();
    assert_eq!(marked, ["it"]);
    s.close();
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn metadata_tree() {
    let s = session();
    table(&s, "meta");
    exec_raw(
        &s,
        "CREATE OR REPLACE VIEW it.meta_v AS SELECT id FROM it.meta",
    );
    exec_raw(&s, "DROP PROCEDURE IF EXISTS it.meta_p");
    exec_raw(&s, "CREATE PROCEDURE it.meta_p(IN a int) SELECT a + 1");
    exec_raw(&s, "DROP FUNCTION IF EXISTS it.meta_f");
    exec_raw(
        &s,
        "CREATE FUNCTION it.meta_f(a int) RETURNS int DETERMINISTIC RETURN a + 1",
    );
    s.invalidate(None);
    assert!(find(&s, "meta", MetadataNodeKind::Table, &opener).is_some());
    assert!(find(&s, "meta_v", MetadataNodeKind::View, &opener).is_some());
    let p = find(&s, "meta_p", MetadataNodeKind::Procedure, &opener).expect("procedure");
    assert!(find(&s, "meta_f", MetadataNodeKind::Function, &opener).is_some());
    assert!(s.routine_definition(&p).unwrap().is_some());
    let t = node(&s, "meta");
    let def = s.table_definition(&t).unwrap().unwrap();
    assert_eq!(def.columns.len(), 4);
    assert!(def.columns[0].is_primary_key);
    let script = s
        .script(&t, gogosql_abstractions::ScriptKind::Create)
        .unwrap()
        .unwrap_or_default();
    assert!(script.to_lowercase().contains("create table"), "{script}");
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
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
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn table_designer_constraints() {
    let s = session();
    table(&s, "design");
    designer(&s, &node(&s, "design"), "design_", UNIQUE_AS_INDEX);
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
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
    failures.assert_none("MySQL admin");
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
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
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn emulated_debugger_session() {
    use gogosql_data::debugger::DebugReadiness;
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS it.dbg_src");
    exec_raw(&s, "CREATE TABLE it.dbg_src (id int PRIMARY KEY)");
    exec_raw(&s, "INSERT INTO it.dbg_src VALUES (1), (2)");
    exec_raw(&s, "DROP PROCEDURE IF EXISTS it.ggs_dbg");
    let source = "CREATE PROCEDURE it.ggs_dbg(IN n INT, OUT total INT)
BEGIN
  DECLARE i INT DEFAULT 1;
  DECLARE done INT DEFAULT 0;
  DECLARE v INT;
  DECLARE c CURSOR FOR SELECT id FROM dbg_src ORDER BY id;
  DECLARE CONTINUE HANDLER FOR NOT FOUND SET done = 1;
  SET total = 0;
  WHILE i <= n DO
    SET total = total + i;
    SET i = i + 1;
  END WHILE;
  OPEN c;
  read_loop: LOOP
    FETCH c INTO v;
    IF done = 1 THEN
      LEAVE read_loop;
    END IF;
    SET total = total + v * 100;
  END LOOP;
  CLOSE c;
  SELECT total AS final_total;
END";
    exec_raw(&s, source);
    let debugger = provider().debugger().expect("a debugger");
    assert!(debugger.is_emulated() && debugger.self_hosted());
    let id = "it.ggs_dbg";
    assert_eq!(
        s.with_connection(|c| debugger.readiness(c, id)).unwrap(),
        DebugReadiness::Ready
    );
    let line_of = |needle: &str| {
        source
            .lines()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("{needle}")) as i64
            + 1
    };
    let conn = provider()
        .connect(
            s.descriptor(),
            &gogosql_abstractions::CancellationToken::none(),
        )
        .unwrap();
    let mut protocol = debugger
        .prepare(conn, "", id, "CALL `it`.`ggs_dbg`(3, @out);", None)
        .unwrap();
    let first = protocol.wait_for_target().unwrap();
    assert_eq!(first.line, line_of("DECLARE i INT"));
    assert!(
        protocol
            .source(id)
            .unwrap()
            .ends_with(&source[source.find("(IN n").unwrap()..])
    );
    // Step through the declarations into the WHILE.
    let mut at = first;
    while at.line != line_of("WHILE i <= n") {
        at = protocol.step_over().unwrap();
    }
    let vars = protocol.variables().unwrap();
    let value = |vars: &[gogosql_data::debugger::DebugVariable], n: &str| {
        vars.iter()
            .find(|v| v.name == n)
            .unwrap_or_else(|| panic!("{n} in {vars:?}"))
            .value
            .clone()
    };
    assert_eq!(value(&vars, "n").as_deref(), Some("3"));
    assert_eq!(value(&vars, "total").as_deref(), Some("0"));
    assert_eq!(value(&vars, "i").as_deref(), Some("1"));
    let cursor_line = line_of("SET total = total + v * 100");
    protocol.set_breakpoint(id, cursor_line).unwrap();
    assert!(protocol.set_breakpoint(id, line_of("END LOOP")).is_err());
    let at = protocol.resume().unwrap();
    assert_eq!(at.line, cursor_line);
    let vars = protocol.variables().unwrap();
    assert_eq!(value(&vars, "total").as_deref(), Some("6"));
    assert_eq!(value(&vars, "v").as_deref(), Some("1"));
    let total = vars.iter().find(|v| v.name == "total").unwrap().clone();
    assert!(protocol.deposit(&total, "1000").unwrap());
    let at = protocol.resume().unwrap();
    assert_eq!(at.line, cursor_line);
    let vars = protocol.variables().unwrap();
    assert_eq!(value(&vars, "total").as_deref(), Some("1100"));
    assert_eq!(value(&vars, "v").as_deref(), Some("2"));
    protocol.drop_breakpoint(id, cursor_line).unwrap();
    assert!(protocol.resume().is_err(), "the routine ended");
    let outcome = protocol.take_outcome().expect("an outcome");
    assert_eq!(outcome.error, None);
    assert!(
        outcome
            .row_sets
            .iter()
            .any(|(c, r)| c == &["final_total".to_string()] && r == &[vec!["1300".to_string()]]),
        "{outcome:?}"
    );
    assert!(
        outcome
            .row_sets
            .iter()
            .any(|(c, r)| c == &["total".to_string()] && r == &[vec!["1300".to_string()]]),
        "{outcome:?}"
    );

    // A construct outside the subset is refused with its line.
    exec_raw(&s, "DROP PROCEDURE IF EXISTS it.ggs_dbg_bad");
    exec_raw(
        &s,
        "CREATE PROCEDURE it.ggs_dbg_bad()\nBEGIN\n  DECLARE EXIT HANDLER FOR SQLEXCEPTION ROLLBACK;\n  SELECT 1;\nEND",
    );
    match s
        .with_connection(|c| debugger.readiness(c, "it.ggs_dbg_bad"))
        .unwrap()
    {
        DebugReadiness::Missing { reason_key, hint } => {
            assert_eq!(reason_key, "Debugger_EmulatedUnsupported");
            assert!(hint.unwrap_or_default().starts_with("3: "));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn emulated_debugger_function_through_the_controller() {
    use gogosql_data::debugger::{DebugCommand, DebugController, DebugPhase};
    let s = session();
    exec_raw(&s, "DROP FUNCTION IF EXISTS it.ggs_twice");
    exec_raw(
        &s,
        "CREATE FUNCTION it.ggs_twice(a INT) RETURNS INT DETERMINISTIC\nBEGIN\n  DECLARE r INT DEFAULT 0;\n  SET r = a * 2;\n  RETURN r;\nEND",
    );
    let debugger = provider().debugger().unwrap();
    // The server re-formats the header: lines are those of SHOW CREATE.
    let shown = rows(&s, "SHOW CREATE FUNCTION it.ggs_twice")[0][2]
        .clone()
        .unwrap();
    let line_of = |needle: &str| shown.lines().position(|l| l.contains(needle)).unwrap() as i64 + 1;
    let (declare, ret) = (line_of("DECLARE r"), line_of("RETURN r"));
    let descriptor = s.descriptor().clone();
    let controller = DebugController::start(
        debugger,
        Box::new(move || {
            provider().connect(
                &descriptor,
                &gogosql_abstractions::CancellationToken::none(),
            )
        }),
        gogosql_data::debugger::DebugCall {
            routine_id: "it.ggs_twice".into(),
            call_sql: "SELECT `it`.`ggs_twice`(21);".into(),
            breakpoints: vec![("it.ggs_twice".into(), ret)],
            ..Default::default()
        },
        Box::new(|| {}),
    );
    let wait = |pred: &dyn Fn(&DebugPhase) -> bool| {
        for _ in 0..100 {
            let snap = controller.snapshot();
            if pred(&snap.phase) {
                return snap;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("timeout: {:?}", controller.snapshot().phase);
    };
    let snap = wait(&|p| matches!(p, DebugPhase::Paused(_)));
    assert!(
        matches!(&snap.phase, DebugPhase::Paused(l) if l.line == declare),
        "{:?}",
        snap.phase
    );
    let snap = wait(&|_| controller.snapshot().breakpoints_restored);
    assert_eq!(snap.breakpoints, vec![("it.ggs_twice".to_string(), ret)]);
    controller.send(DebugCommand::Continue);
    let snap = wait(&|p| matches!(p, DebugPhase::Paused(l) if l.line == ret));
    assert!(
        snap.variables
            .iter()
            .any(|v| v.name == "r" && v.value.as_deref() == Some("42"))
    );
    controller.send(DebugCommand::Continue);
    let snap = wait(&|p| matches!(p, DebugPhase::Finished));
    let outcome = snap.outcome.expect("outcome");
    assert_eq!(outcome.error, None);
    assert_eq!(outcome.row_sets[0].1, vec![vec!["42".to_string()]]);
}

/// A result read page by page through the cursor stays editable (its table has a key).
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn cursor_paged_result_is_editable() {
    let s = session();
    let t = table(&s, "paged_edit");
    common::scenario_paged_result_is_editable(&s, &t);
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn cursor_load_more() {
    let s = session();
    scenario_cursor_load_more(
        &s,
        "WITH RECURSIVE s (g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM s WHERE g < 100) \
         SELECT g FROM s ORDER BY g",
        100,
        "START TRANSACTION",
        false,
    );
    // A plain read of a table: closing its cursor early stops the query on the server.
    exec_raw(&s, "DROP TABLE IF EXISTS it.cursor_series");
    exec_raw(&s, "CREATE TABLE it.cursor_series (g int PRIMARY KEY)");
    exec_raw(
        &s,
        "INSERT INTO it.cursor_series WITH RECURSIVE s (g) AS \
         (SELECT 1 UNION ALL SELECT g + 1 FROM s WHERE g < 100) SELECT g FROM s",
    );
    scenario_cursor_load_more(
        &s,
        "SELECT g FROM it.cursor_series ORDER BY g",
        100,
        "START TRANSACTION",
        false,
    );
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn cursor_open_contract() {
    use gogosql_abstractions::CancellationToken;
    use gogosql_data::{CommandOptions, DriverResult};
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS it.cursor_runs");
    exec_raw(&s, "CREATE TABLE it.cursor_runs (n int)");
    let options = CommandOptions {
        max_rows: 10,
        ..CommandOptions::default()
    };
    let none = CancellationToken::none();
    // A statement that fails once sent is the statement's error, not "no cursor".
    let failed = s.with_connection(|c| {
        Ok(c.open_row_cursor("SELECT * FROM it.no_such_table", &options, &none))
    });
    let error = failed.unwrap().expect_err("a failed query is an error");
    assert!(error.to_string().contains("no_such_table"), "{error}");
    // A statement that ran without a result set answers Affected, and ran exactly once.
    let ran = s
        .with_connection(|c| {
            c.open_row_cursor("INSERT INTO it.cursor_runs VALUES (1)", &options, &none)
        })
        .unwrap();
    assert!(matches!(ran, Some(DriverResult::Affected(_))), "{ran:?}");
    assert_eq!(
        rows(&s, "SELECT COUNT(*) FROM it.cursor_runs"),
        vec![vec![Some("1".to_string())]]
    );
    // Ruled out before running (several statements): nothing ran.
    let skipped = s
        .with_connection(|c| {
            c.open_row_cursor(
                "INSERT INTO it.cursor_runs VALUES (2); SELECT 1",
                &options,
                &none,
            )
        })
        .unwrap();
    assert!(skipped.is_none());
    assert_eq!(
        rows(&s, "SELECT COUNT(*) FROM it.cursor_runs"),
        vec![vec![Some("1".to_string())]]
    );
    exec_raw(&s, "DROP TABLE it.cursor_runs");
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn job_mysql_events_lifecycle() {
    let s = session();
    exec_raw(&s, "CREATE TABLE IF NOT EXISTS it.job_log (n int)");
    let mut failures = Failures::default();
    job_scenario(
        &s,
        &JobCase {
            flavour: gogosql_data::jobs::JobFlavour::MySqlEvents,
            database: "it",
            body: "INSERT INTO it.job_log VALUES (1)",
            count_sql: "SELECT COUNT(*) FROM it.job_log",
            running_sql: None,
        },
        &mut failures,
    );
    failures.assert_none("MySQL events");
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn admin_monitor_overview() {
    let s = session();
    let mut failures = Failures::default();
    monitor_overview(
        &s,
        "SELECT COUNT(*) FROM information_schema.tables",
        &mut failures,
    );
    failures.assert_none("MySQL monitor");
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn privilege_columns_grant_revoke() {
    let s = session();
    let admin = s.provider().admin();
    let d = s.dialect();
    table(&s, "colpriv");
    try_raw(&s, "DROP USER IF EXISTS 'it_colpriv'@'%'");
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
    try_raw(&s, &admin.drop_user(d.as_ref(), "it_colpriv").unwrap());
    failures.assert_none("MySQL column privileges");
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn admin_server_properties_views() {
    let s = session();
    table(&s, "props");
    let mut failures = Failures::default();
    server_properties(&s, &mut failures);
    failures.assert_none("MySQL server properties");
}

/// `SET autocommit = 0` keeps the user's UPDATE in an implicit transaction: an MCP read, which
/// would begin its own (and so commit the user's work), is refused until the user ends it.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn mcp_read_waits_for_an_implicit_transaction() {
    use gogosql_abstractions::{CancellationToken, McpMode};
    use gogosql_data::mcp_exec::{McpGrant, run_checked};
    let s = session();
    let t = table(&s, "mcp_implicit");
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
    run(
        &s,
        &format!("SET autocommit = 0; UPDATE {t} SET name = 'pending' WHERE id = 1"),
    );
    assert!(s.in_transaction());
    let refused = read(&s).unwrap_err();
    assert!(refused.contains("transaction is open"), "{refused}");
    run(&s, "ROLLBACK");
    run(&s, "SET autocommit = 1");
    assert!(!s.in_transaction());
    read(&s).expect("a read once the transaction is over");
    let names = rows(&s, &format!("SELECT name FROM {t} WHERE id = 1"));
    assert_ne!(names[0][0].as_deref(), Some("pending"));
}

/// Work done with `autocommit = 0` is pending: Commit sends COMMIT, closing rolls it back. The
/// mode is set in a form the statements alone do not show (`:=`), so it is the server's
/// `@@autocommit`, read after the batch, that tells the session.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn grid_edit_implicit_transaction_is_pending() {
    let s = session();
    let t = table(&s, "implicit_pending");
    run(&s, "SET SESSION autocommit := 0");
    assert!(s.in_transaction(), "the server's @@autocommit is read");
    assert!(!s.has_pending_transaction());
    run(&s, &format!("UPDATE {t} SET name = 'kept' WHERE id = 1"));
    assert!(s.has_pending_transaction());
    s.commit().expect("commit");
    assert!(!s.has_pending_transaction());
    run(&s, &format!("UPDATE {t} SET name = 'undone' WHERE id = 2"));
    assert!(s.has_pending_transaction());
    s.rollback().expect("rollback");
    run(&s, "SET autocommit = 1");
    assert!(!s.in_transaction());
    let names = rows(
        &s,
        &format!("SELECT name FROM {t} WHERE id IN (1, 2) ORDER BY id"),
    );
    assert_eq!(names[0][0].as_deref(), Some("kept"));
    assert_eq!(names[1][0].as_deref(), Some("two"));
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn table_designer_column_comment() {
    let s = session();
    table(&s, "commented");
    designer_column_comment(&s, &node(&s, "commented"));
}

/// An AUTO_INCREMENT column reads as an identity; the designer switches it off and on again,
/// and the numbering carries on from where it was.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn table_designer_auto_increment_switch() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS it.numbered");
    exec_raw(
        &s,
        "CREATE TABLE it.numbered (id int NOT NULL AUTO_INCREMENT PRIMARY KEY, name varchar(50))",
    );
    exec_raw(&s, "INSERT INTO it.numbered (name) VALUES ('one'), ('two')");
    let node = node(&s, "numbered");
    let read = || {
        s.invalidate(None);
        s.table_definition(&node)
            .expect("definition")
            .expect("a table")
    };
    let dialect = s.dialect();
    let save = |before: &gogosql_abstractions::TableDefinition,
                after: &gogosql_abstractions::TableDefinition| {
        let script = dialect
            .ddl()
            .generate_alter(dialect.as_ref(), before, after);
        assert!(script.limitations.is_empty(), "{:?}", script.limitations);
        assert!(script.has_statements());
        for statement in &script.statements {
            exec_raw(&s, statement);
        }
    };

    let numbered = read();
    assert!(
        numbered.columns[0].identity.is_some(),
        "{:?}",
        numbered.columns[0]
    );

    let mut plain = numbered.clone();
    plain.columns[0].identity = None;
    save(&numbered, &plain);
    let off = read();
    assert!(off.columns[0].identity.is_none(), "{:?}", off.columns[0]);
    assert!(off.columns[0].is_primary_key);
    exec_raw(&s, "INSERT INTO it.numbered (id, name) VALUES (10, 'ten')");

    let mut again = off.clone();
    again.columns[0].identity = numbered.columns[0].identity.clone();
    save(&off, &again);
    let on = read();
    assert!(on.columns[0].identity.is_some(), "{:?}", on.columns[0]);
    exec_raw(&s, "INSERT INTO it.numbered (name) VALUES ('next')");
    assert_eq!(
        rows(&s, "SELECT id FROM it.numbered WHERE name = 'next'"),
        vec![vec![Some("11".to_string())]]
    );
}

/// Text the server runs as code but a careless lexer reads as a comment or a string: every
/// vector is refused in read-only mode and the table is still there afterwards.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn mcp_lexing_bypasses_are_refused() {
    use gogosql_abstractions::{CancellationToken, McpMode};
    use gogosql_data::mcp_exec::{McpGrant, run_checked};
    let s = session();
    let t = table(&s, "mcp_lexing");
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
        format!("SELECT 5--1; DROP TABLE {t}"),
        format!("SELECT 1 /*!; DROP TABLE {t} */"),
        format!("SELECT 1 /*!50100 ; DROP TABLE {t} */"),
        format!(r#"SELECT "\"", 1; DROP TABLE {t}; SELECT "\"""#),
        "SELECT 1 /*! , LOAD_FILE('/etc/passwd') */".to_string(),
    ] {
        assert!(read_only(&sql).is_err(), "must be refused: {sql}");
        assert_eq!(
            rows(&s, &format!("SELECT COUNT(*) FROM {t}")).len(),
            1,
            "the table survives: {sql}"
        );
    }
    // Ordinary reads with MySQL's own quoting still pass.
    read_only(&format!(r#"SELECT "it's", name FROM {t} -- note"#)).expect("a plain read");
    read_only(&format!("SELECT 5 - -1, name FROM {t}")).expect("a plain read");
}

/// MCP `search_data` (and the data search): number columns are read as text, and the escape of
/// the wildcards survives MySQL's backslash string escapes.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn mcp_search_data_reads_every_column_as_text() {
    use gogosql_data::text_search::{contains_pattern, table_text_filter};
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS it.mcp_search");
    exec_raw(
        &s,
        "CREATE TABLE it.mcp_search (id int PRIMARY KEY, n decimal(10,2), note varchar(50))",
    );
    exec_raw(
        &s,
        "INSERT INTO it.mcp_search VALUES (1, 12.50, '50% off'), (2, 7, 'a\\\\b_c'), (3, 8, '5000')",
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
    assert_eq!(count("12.5"), Some("1".into()), "decimal as text");
    assert_eq!(count("50%"), Some("1".into()), "a % matches itself");
    assert_eq!(count("a\\b_c"), Some("1".into()), "backslash and _ literal");
    exec_raw(&s, "DROP TABLE it.mcp_search");
}

/// Audit cycle 9: lone carriage returns, versioned and MariaDB-only executable comments,
/// multi-byte client character sets and multi-assignment SETs are refused in read-only mode,
/// and the table survives each attempt.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn mcp_cycle_nine_bypasses_are_refused() {
    let s = session();
    let t = table(&s, "mcp_cycle9");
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
        format!("SELECT 1 -- \r'\n; DROP TABLE {t}; -- '"),
        format!("SELECT 1 # \r'\n; DROP TABLE {t}; # '"),
        format!("SELECT 1 /*!99999 '*/; DROP TABLE {t}; /*'*/"),
        format!("SELECT 1 /*M! '*/; DROP TABLE {t}; /*'*/"),
        format!("SET NAMES gbk; SELECT '丁\\' '\\'丁\\'; DROP TABLE {t}; -- '"),
        "SET @a = 1, GLOBAL general_log = 0".to_string(),
        "SET @@SESSION.sql_mode = '', @@GLOBAL.local_infile = 0".to_string(),
        "INSTALL PLUGIN x SONAME 'x.so'".to_string(),
        "RESET MASTER".to_string(),
    ] {
        assert!(read_only(&sql).is_err(), "must be refused: {sql}");
        assert_eq!(
            rows(&s, &format!("SELECT COUNT(*) FROM {t}")).len(),
            1,
            "the table survives: {sql}"
        );
    }
    // The read wrapper pins the character set; an ordinary read still passes.
    read_only(&format!("SELECT name FROM {t} WHERE id = 1")).expect("a plain read");
    read_only("SET @a = 1").expect("a user variable");
}

/// Audit cycle 10: the user's pending work survives an MCP read, and manual-commit mode
/// applies to MCP writes.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn mcp_transactions_follow_the_session() {
    let s = session();
    let t = table(&s, "mcp_tx");
    mcp_transaction_scenario(&s, &t, Some("START TRANSACTION"));
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn data_editor_partial_composite_key_is_not_editable() {
    partial_composite_key_scenario(&session(), "it.ck_part", "DROP TABLE IF EXISTS it.ck_part");
}

/// Audit cycle 13: CREATE TABLE … SELECT without AS is read as a query, ALTER TABLE defaults are
/// classified, and the statement after a routine body is checked. Each attack is refused and
/// the table survives.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn mcp_cycle_thirteen_bypasses_are_refused() {
    use gogosql_abstractions::{McpMode, McpPower};
    let s = session();
    let t = table(&s, "mcp_cycle13");
    try_raw(&s, "DROP TABLE IF EXISTS it.mcp_c13_loot");
    try_raw(&s, "DROP PROCEDURE IF EXISTS it.mcp_c13_p");
    let probe = format!(
        "SELECT COUNT(*), SUM(qty), (SELECT COUNT(*) FROM information_schema.columns \
         WHERE table_schema = 'it' AND table_name = 'mcp_cycle13'), \
         (SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = 'it' \
         AND table_name = 'mcp_c13_loot') FROM {t}"
    );
    let read_only = McpMode::ReadOnly.preset();
    let ddl = read_only
        .with(McpPower::Create)
        .with(McpPower::Alter)
        .with(McpPower::ExecuteFunctions);
    mcp_refuses_all(
        &s,
        ddl,
        &probe,
        &[
            "CREATE TABLE it.mcp_c13_loot SELECT LOAD_FILE('/etc/hostname') AS x".to_string(),
            "CREATE TABLE it.mcp_c13_loot (x text) SELECT LOAD_FILE('/etc/hostname') AS x"
                .to_string(),
            format!("ALTER TABLE {t} ADD COLUMN c13 text DEFAULT (LOAD_FILE('/etc/hostname'))"),
            format!("CREATE PROCEDURE it.mcp_c13_p() SELECT 1 AS begin; DROP TABLE {t}"),
        ],
    );
    try_raw(&s, "DROP PROCEDURE IF EXISTS it.mcp_c13_p");
    mcp_with(&s, read_only, &format!("SELECT name FROM {t} WHERE id = 1")).expect("a plain read");
}

/// A zoned value outside the TIMESTAMP range is converted with the session zone read when the
/// connection opened, by its own rules at the value's date.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn transfer_zoned_value_before_1970_uses_the_session_zone() {
    let s = session();
    let at = chrono::DateTime::parse_from_rfc3339("1969-07-20T20:17:00+00:00").unwrap();
    let literal = s
        .dialect()
        .format_literal(&gogosql_abstractions::Value::DateTimeTz(at));
    let zone = rows(&s, "SELECT @@session.time_zone, @@system_time_zone");
    let r = rows(&s, &format!("SELECT CAST({literal} AS CHAR)"));
    // The container runs in UTC: the instant reads back unchanged.
    assert_eq!(
        r[0][0].as_deref(),
        Some("1969-07-20 20:17:00.000000"),
        "{zone:?} {literal}"
    );
    assert!(
        literal.starts_with("CAST('1969-07-20 20:17:00'"),
        "{literal}"
    );
}

/// With the session zone unknown to the client (`SYSTEM` named by an abbreviation), a zoned
/// value outside the TIMESTAMP range is converted on the server, with the offset the session
/// zone gives the same day of a calendar-twin year: summer time for a July date in a named zone.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn transfer_zoned_value_before_1970_with_an_unknown_zone_uses_the_server_rules() {
    use gogosql_provider_mysql::dialect::MySqlDialect;
    use gogosql_sql::Dialect;
    let s = session();
    let unbound = MySqlDialect::for_server(false, true);
    let at = chrono::DateTime::parse_from_rfc3339("1969-07-20T20:17:00+00:00").unwrap();
    let literal = unbound.format_literal(&gogosql_abstractions::Value::DateTimeTz(at));
    exec_raw(&s, "SET time_zone = '+03:00'");
    let r = rows(&s, &format!("SELECT CAST({literal} AS CHAR)"));
    assert_eq!(
        r[0][0].as_deref(),
        Some("1969-07-20 23:17:00.000000"),
        "{literal}"
    );
    // A named zone, when the server has the zone tables: Rome was on summer time (+02:00).
    let named = s.with_connection(|c| c.execute("SET time_zone = 'Europe/Rome'", &[]));
    if named.is_ok() {
        let r = rows(&s, &format!("SELECT CAST({literal} AS CHAR)"));
        assert_eq!(
            r[0][0].as_deref(),
            Some("1969-07-20 22:17:00.000000"),
            "{literal}"
        );
    }
    exec_raw(&s, "SET time_zone = SYSTEM");
}

/// The dialect follows the session's variables statement by statement, a change made inside a
/// stored procedure included (session-state tracking): `time_zone` set in a procedure changes
/// how a zoned value is converted, `sql_mode` with NO_BACKSLASH_ESCAPES set in a batch how a
/// backslash is written. (A procedure's own `sql_mode` is put back when it returns, so only
/// its `time_zone` outlives it.)
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn connect_dialect_follows_session_variables_set_in_a_procedure() {
    let s = session();
    let tracked = rows(&s, "SELECT @@SESSION.session_track_system_variables");
    assert!(
        tracked[0][0]
            .as_deref()
            .is_some_and(|t| t.contains("time_zone")),
        "{tracked:?}"
    );
    try_raw(&s, "DROP PROCEDURE IF EXISTS it.c15_zone");
    exec_raw(
        &s,
        "CREATE PROCEDURE it.c15_zone() BEGIN SET SESSION time_zone = '+09:00'; END",
    );
    // The text shows no SET: only the server's report can tell.
    execute(&s, "CALL it.c15_zone()");
    let at = chrono::DateTime::parse_from_rfc3339("1969-07-20T20:17:00+00:00").unwrap();
    let literal = s
        .dialect()
        .format_literal(&gogosql_abstractions::Value::DateTimeTz(at));
    assert!(
        literal.starts_with("CAST('1969-07-21 05:17:00'"),
        "{literal}"
    );
    // A SET in a batch is followed before the next statement.
    let text = gogosql_abstractions::Value::Text("a\\b".into());
    assert_eq!(s.dialect().format_literal(&text), "'a\\\\b'");
    execute(
        &s,
        "SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_BACKSLASH_ESCAPES'); SELECT 1",
    );
    assert_eq!(s.dialect().format_literal(&text), "'a\\b'");
    exec_raw(&s, "SET SESSION sql_mode = DEFAULT");
    exec_raw(&s, "SET SESSION time_zone = '+00:00'");
    try_raw(&s, "DROP PROCEDURE IF EXISTS it.c15_zone");
}

/// FULLTEXT (with its parser), SPATIAL, prefix and functional indexes are read whole and written
/// back by the generator: a table created from the definition has the same indexes, and an
/// unchanged design needs no statement.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn table_designer_index_kinds_round_trip() {
    use gogosql_abstractions::IndexKind;
    let s = session();
    for t in ["ix_kinds", "ix_kinds_copy"] {
        exec_raw(&s, &format!("DROP TABLE IF EXISTS it.{t}"));
    }
    exec_raw(
        &s,
        "CREATE TABLE it.ix_kinds (id int PRIMARY KEY, body text, title varchar(200), \
         g point NOT NULL SRID 0, code varchar(20), \
         FULLTEXT INDEX ft_body (body) WITH PARSER ngram, SPATIAL INDEX sp_g (g), \
         INDEX ix_title (title(10)), INDEX ix_lower ((lower(code)) DESC, id))",
    );
    s.invalidate(None);
    let read = |name: &str| s.table_definition(&node(&s, name)).unwrap().unwrap();
    let def = read("ix_kinds");
    let by = |d: &gogosql_abstractions::TableDefinition, n: &str| {
        d.indexes
            .iter()
            .find(|i| i.name == n)
            .unwrap_or_else(|| panic!("{n} missing: {:?}", d.indexes))
            .clone()
    };
    let ft = by(&def, "ft_body");
    assert_eq!(ft.kind, IndexKind::FullText);
    assert_eq!(ft.parser.as_deref(), Some("ngram"));
    assert_eq!(by(&def, "sp_g").kind, IndexKind::Spatial);
    assert_eq!(by(&def, "ix_title").columns[0].prefix_length, Some(10));
    let lower = by(&def, "ix_lower");
    assert!(lower.columns[0].expression.is_some(), "{lower:?}");
    assert!(lower.columns[0].is_descending);
    // Unchanged: nothing to run.
    let dialect = s.dialect();
    let ddl = dialect.ddl();
    assert!(
        !ddl.generate_alter(dialect.as_ref(), &def, &def)
            .has_statements(),
        "an unchanged design must need no statement"
    );
    // Copied: the generator writes every index back as it was.
    let mut copy = def.clone();
    copy.name = "ix_kinds_copy".into();
    for index in &mut copy.indexes {
        index.name = format!("{}_c", index.name);
        index.original_name = None;
    }
    let script = ddl.generate_create(dialect.as_ref(), &copy);
    assert!(script.limitations.is_empty(), "{:?}", script.limitations);
    for statement in &script.statements {
        exec_raw(&s, statement);
    }
    s.invalidate(None);
    let back = read("ix_kinds_copy");
    for index in &copy.indexes {
        let mut got = by(&back, &index.name);
        got.original_name = None;
        assert_eq!(&got, index);
    }
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn admin_copy_user_grants_the_source_roles() {
    let s = session();
    let admin = s.provider().admin();
    let d = s.dialect();
    let clean = |s: &Session| {
        try_raw(
            s,
            "DROP USER IF EXISTS 'it_copy_src'@'%', 'it_copy_dst'@'%'",
        );
        try_raw(s, "DROP ROLE IF EXISTS 'it_copy_role'@'%'");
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
    failures.assert_none("MySQL copy user");
}

/// A zoned value bound as a parameter is written in the session's time zone, as its literal is,
/// and follows a `SET time_zone` run on the connection.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn transfer_zoned_parameter_uses_the_session_zone() {
    let s = session();
    let at = chrono::DateTime::parse_from_rfc3339("2024-06-01T10:00:00+02:00").unwrap();
    let read = |s: &Session| {
        s.with_connection(|c| {
            c.query(
                "SELECT CAST(CAST(@p0 AS DATETIME) AS CHAR)",
                &[(
                    "p0".to_string(),
                    gogosql_abstractions::Value::DateTimeTz(at),
                )],
            )
        })
        .expect("bound read")
        .1[0][0]
            .to_invariant_string()
    };
    exec_raw(&s, "SET time_zone = '+00:00'");
    assert_eq!(read(&s).as_deref(), Some("2024-06-01 08:00:00"));
    exec_raw(&s, "SET time_zone = '+03:00'");
    assert_eq!(read(&s).as_deref(), Some("2024-06-01 11:00:00"));
    exec_raw(&s, "SET time_zone = SYSTEM");
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn table_designer_column_collation() {
    let s = session();
    table(&s, "collated");
    designer_column_collation(
        &s,
        &node(&s, "collated"),
        "utf8mb4_bin",
        "utf8mb4_unicode_ci",
    );
}

/// The keys pointing at a table, read with one catalogue query (the Properties panel's
/// References tab and the grid's "Rows referencing this one…").
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn metadata_referencing_keys() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS it.refc");
    table(&s, "refp");
    exec_raw(
        &s,
        "CREATE TABLE it.refc (id int PRIMARY KEY, refp_id int, \
         CONSTRAINT refc_fk FOREIGN KEY (refp_id) REFERENCES it.refp(id))",
    );
    s.invalidate(None);
    referencing_keys_scenario(&s, &node(&s, "refp"), "refc");
}
