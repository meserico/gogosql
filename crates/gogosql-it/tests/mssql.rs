//! SQL Server 2022. `GOGOSQL_IT_MSSQL_HOST`, `_PORT`, `_USER`, `_PASSWORD` (defaults: the
//! container of scripts/integration-tests.py). The tests work in a database `it`, created here.

mod common;
use common::*;
use gogosql_data::admin::AdminView;

const UNIQUE_AS_INDEX: bool = false;
const OPTIONAL_VIEWS: &[AdminView] = &[];
use gogosql_abstractions::{MetadataNode, MetadataNodeKind};
use gogosql_data::{DatabaseProvider, Session};
use std::sync::Arc;

fn parameters(database: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Host", env("GOGOSQL_IT_MSSQL_HOST", "127.0.0.1")),
        ("Port", env("GOGOSQL_IT_MSSQL_PORT", "51433")),
        ("Database", database.to_string()),
        ("Authentication", "SqlPassword".to_string()),
        ("Username", env("GOGOSQL_IT_MSSQL_USER", "sa")),
        (
            "Password",
            env("GOGOSQL_IT_MSSQL_PASSWORD", "GoGoSql_2026!"),
        ),
        ("Encrypt", "True".to_string()),
        ("TrustServerCertificate", "True".to_string()),
    ]
}

fn provider() -> Arc<dyn DatabaseProvider> {
    Arc::new(gogosql_provider_sqlserver::SqlServerProvider)
}

fn session() -> Arc<Session> {
    let master = open(provider(), &parameters("master"));
    exec_raw(&master, "IF DB_ID('it') IS NULL CREATE DATABASE it");
    master.close();
    open(provider(), &parameters("it"))
}

fn table(s: &Session, name: &str) -> String {
    exec_raw(s, &format!("DROP TABLE IF EXISTS dbo.{name}"));
    exec_raw(
        s,
        &format!(
            "CREATE TABLE dbo.{name} (id int PRIMARY KEY, name nvarchar(50) NOT NULL, \
             qty int, code nvarchar(10), \
             CONSTRAINT {name}_ck_qty CHECK (qty >= 0), CONSTRAINT {name}_uq_code UNIQUE (code))"
        ),
    );
    exec_raw(
        s,
        &format!(
            "INSERT INTO dbo.{name} VALUES (1, N'one', 1, N'a'), (2, N'two', 2, N'b'), (3, N'three', 3, N'c')"
        ),
    );
    format!("dbo.{name}")
}

fn opener(n: &MetadataNode) -> bool {
    n.name.eq_ignore_ascii_case("it") || n.name.eq_ignore_ascii_case("dbo")
}

fn node(s: &Session, name: &str) -> MetadataNode {
    s.invalidate(None);
    find(s, name, MetadataNodeKind::Table, &opener)
        .unwrap_or_else(|| panic!("{name} not in the tree"))
}

/// With `IMPLICIT_TRANSACTIONS ON` the server keeps the UPDATE in a transaction: `@@TRANCOUNT`,
/// read after the batch, makes it pending, so Commit and Rollback reach the server.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn grid_edit_implicit_transaction_is_pending() {
    let s = session();
    let t = table(&s, "implicit_pending");
    run(&s, "SET IMPLICIT_TRANSACTIONS ON");
    assert!(s.in_transaction());
    run(&s, &format!("UPDATE {t} SET name = N'kept' WHERE id = 1"));
    assert!(s.has_pending_transaction());
    s.commit().expect("commit");
    assert!(!s.has_pending_transaction());
    run(&s, &format!("UPDATE {t} SET name = N'undone' WHERE id = 2"));
    assert!(s.has_pending_transaction());
    s.rollback().expect("rollback");
    assert!(!s.has_pending_transaction());
    run(&s, "SET IMPLICIT_TRANSACTIONS OFF");
    assert!(!s.in_transaction());
    let names = rows(
        &s,
        &format!("SELECT name FROM {t} WHERE id IN (1, 2) ORDER BY id"),
    );
    assert_eq!(names[0][0].as_deref(), Some("kept"));
    assert_eq!(names[1][0].as_deref(), Some("two"));
}

/// A script reaches the server batch by batch: variables, IF and TRY span its statements, `GO n`
/// repeats, each plain query's grid keeps its own statement (and stays editable), and every
/// error of a batch is told, the first at its own line.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn grid_edit_script_runs_by_batch() {
    use gogosql_abstractions::StatementResult as R;
    let s = session();
    let t = table(&s, "script_batch");
    let sets = |results: &[R]| -> Vec<gogosql_abstractions::ResultSet> {
        results
            .iter()
            .filter_map(|r| match r {
                R::ResultSet(set) => Some(set.clone()),
                _ => None,
            })
            .collect()
    };
    let out = run(
        &s,
        &format!(
            "DECLARE @n int = 2;\nIF @n > 1\nBEGIN\n  SET @n = @n + 1;\nEND;\n\
             BEGIN TRY\n  SELECT name FROM {t} WHERE id = @n;\nEND TRY\nBEGIN CATCH\n  THROW;\nEND CATCH;"
        ),
    );
    let found = sets(&out);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].rows.rows[0][0].to_string(), "three");

    let out = run(
        &s,
        &format!(
            "UPDATE {t} SET qty = qty + 1;\nSELECT * FROM {t};\nSELECT id, name FROM {t};\nGO 2"
        ),
    );
    let found = sets(&out);
    assert_eq!(found.len(), 4);
    assert_eq!(found[1].statement.text, format!("SELECT id, name FROM {t}"));
    assert_eq!(found[1].statement.start_line, 3);
    assert!(found[0].identity.is_editable(), "{:?}", found[0].identity);
    assert!(found[1].identity.is_editable(), "{:?}", found[1].identity);
    let changed: i64 = out
        .iter()
        .map(|r| match r {
            R::AffectedRows { affected_rows, .. } => *affected_rows,
            _ => 0,
        })
        .sum();
    assert_eq!(changed, 6, "three rows, twice");

    let out = execute(
        &s,
        &format!(
            "SELECT 1 AS a;\nUPDATE {t} SET qty = -1;\nINSERT INTO {t} VALUES (1, N'x', 1, N'z');\nSELECT 2 AS b;"
        ),
    );
    assert_eq!(sets(&out).len(), 2, "the batch goes on after an error");
    let line = out.iter().find_map(|r| match r {
        R::Error { statement, .. } => Some(statement.start_line),
        _ => None,
    });
    assert_eq!(line, Some(2));
    let told = out.iter().any(|r| {
        matches!(r, R::Messages { messages, .. } if messages.iter().any(|m| m.starts_with("2627")))
    });
    assert!(told, "the second error is a message: {out:?}");

    // A transaction left open by a batch is pending; a MERGE alone keeps its semicolon.
    run(&s, &format!("BEGIN TRAN;\nDELETE FROM {t} WHERE id = 3;"));
    assert!(s.has_pending_transaction());
    s.rollback().expect("rollback");
    run(
        &s,
        &format!(
            "MERGE {t} AS d USING (SELECT 3 AS id) AS o ON d.id = o.id WHEN MATCHED THEN DELETE;"
        ),
    );
    assert_eq!(rows(&s, &format!("SELECT id FROM {t}")).len(), 2);
}

/// A result read page by page through the cursor stays editable (its table has a key).
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn cursor_paged_result_is_editable() {
    let s = session();
    let t = table(&s, "paged_edit");
    common::scenario_paged_result_is_editable(&s, &t);
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn cursor_load_more() {
    let s = session();
    scenario_cursor_load_more(
        &s,
        "SELECT TOP 100 ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS g FROM sys.all_objects ORDER BY g",
        100,
        "BEGIN TRANSACTION",
        true,
    );
}

/// A timed-out command drops the wire; the reconnect lands in the database chosen with USE, not
/// the login's, and the next command says the session settings were reset.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn cursor_reconnect_keeps_database() {
    session().close();
    let s = open(provider(), &parameters("master"));
    let none = gogosql_abstractions::CancellationToken::none();
    let quick = gogosql_data::CommandOptions::default();
    let result = s.with_connection(|c| {
        c.run("USE it", &[], &quick, &none)?;
        let slow = gogosql_data::CommandOptions {
            timeout_seconds: 1,
            ..Default::default()
        };
        let timed_out = c.run("WAITFOR DELAY '00:00:10'", &[], &slow, &none);
        assert!(timed_out.is_err(), "the timeout did not fire");
        c.run("SELECT DB_NAME()", &[], &quick, &none)
    });
    let (results, messages) = result.expect("query after the timeout");
    let Some(gogosql_data::DriverResult::Rows { rows, .. }) = results.first() else {
        panic!("no rows: {results:?}");
    };
    assert_eq!(rows[0][0].to_invariant_string().as_deref(), Some("it"));
    assert!(
        messages
            .iter()
            .any(|m| *m == gogosql_localization::tr("Messages_MssqlSessionReset")),
        "{messages:?}"
    );
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn explain_plan_within_stop() {
    scenario_explain(&session(), "SELECT 1");
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn connect_and_query() {
    let s = session();
    let info = s.server_info().expect("server info");
    assert!(
        info.product_name.to_lowercase().contains("sql server"),
        "{info:?}"
    );
    let t = table(&s, "q");
    let r = rows(&s, &format!("SELECT id, name, qty FROM {t} ORDER BY id"));
    assert_eq!(r.len(), 3);
    assert_eq!(r[1][1].as_deref(), Some("two"));
    // GO batches split by the dialect.
    run(&s, "SELECT 1 AS a\nGO\nSELECT 2 AS b");
    // A sql_variant column made tiberius panic (`todo!`), taking the caller down: now an error,
    // and the connection works again afterwards.
    let r = s.with_connection(|c| c.query("SELECT value FROM sys.configurations", &[]));
    assert!(r.is_err(), "sql_variant read?");
    assert_eq!(rows(&s, "SELECT 42")[0][0].as_deref(), Some("42"));
    // money beyond 2^53 units keeps every digit (the vendored tiberius decodes it exactly).
    let r = rows(
        &s,
        "SELECT CAST(123456789012345.6789 AS money), CAST(-214748.3648 AS smallmoney)",
    );
    assert_eq!(r[0][0].as_deref(), Some("123456789012345.6789"));
    assert_eq!(r[0][1].as_deref(), Some("-214748.3648"));
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn metadata_tree() {
    let s = session();
    table(&s, "meta");
    exec_raw(
        &s,
        "CREATE OR ALTER VIEW dbo.meta_v AS SELECT id FROM dbo.meta",
    );
    exec_raw(
        &s,
        "CREATE OR ALTER PROCEDURE dbo.meta_p @a int AS SELECT @a + 1",
    );
    exec_raw(
        &s,
        "CREATE OR ALTER FUNCTION dbo.meta_f(@a int) RETURNS int AS BEGIN RETURN @a + 1 END",
    );
    s.invalidate(None);
    assert!(find(&s, "meta", MetadataNodeKind::Table, &opener).is_some());
    assert!(find(&s, "meta_v", MetadataNodeKind::View, &opener).is_some());
    let p = find(&s, "meta_p", MetadataNodeKind::Procedure, &opener).expect("procedure");
    let f = find(&s, "meta_f", MetadataNodeKind::Function, &opener).expect("function");
    assert!(s.routine_definition(&p).unwrap().is_some());
    // The function's result (position 0, reported with mode OUT) is its return value, not an
    // extra OUT parameter.
    let routine = s
        .routine_definition(&f)
        .unwrap()
        .expect("function definition");
    let directions: Vec<_> = routine.parameters.iter().map(|p| p.direction).collect();
    assert_eq!(
        directions,
        vec![
            gogosql_abstractions::RoutineParameterDirection::Return,
            gogosql_abstractions::RoutineParameterDirection::In
        ],
        "{routine:?}"
    );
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

/// Databases added to the explorer: listed after the connection's own, read through a session
/// positioned on each, while the user's session stays in its database; one that does not exist
/// fails on its own.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn metadata_explorer_databases() {
    let setup = session();
    exec_raw(
        &setup,
        "IF DB_ID('it_other') IS NULL CREATE DATABASE it_other",
    );
    exec_raw(&setup, "DROP TABLE IF EXISTS it_other.dbo.only_there");
    exec_raw(
        &setup,
        "CREATE TABLE it_other.dbo.only_there (id int PRIMARY KEY, name nvarchar(20))",
    );
    setup.close();
    let mut params = parameters("it");
    params.push((
        gogosql_abstractions::connection_options::EXPLORER_DATABASES,
        r#"["it_other","gogosql_no_such_db"]"#.to_string(),
    ));
    let s = open(provider(), &params);
    let roots = s.explorer_roots().unwrap();
    let names: Vec<&str> = roots
        .iter()
        .filter(|n| n.kind == MetadataNodeKind::Database)
        .map(|n| n.name.as_str())
        .collect();
    assert_eq!(names, ["it", "it_other", "gogosql_no_such_db"]);
    assert!(roots[0].is_default_database());
    // The databases dialog offers every one the login can open; the missing one is not there.
    let all = s
        .server_databases(&gogosql_abstractions::CancellationToken::none())
        .unwrap()
        .unwrap();
    assert!(all.iter().any(|d| d == "master"), "{all:?}");
    assert!(all.iter().any(|d| d == "it_other"), "{all:?}");
    assert!(!all.iter().any(|d| d == "gogosql_no_such_db"));
    // "Show all databases" lists them all after the connection's own.
    s.set_show_all_databases(true);
    let shown: Vec<String> = s
        .explorer_roots()
        .unwrap()
        .into_iter()
        .filter(|n| n.kind == MetadataNodeKind::Database)
        .map(|n| n.name)
        .collect();
    assert_eq!(shown[0], "it");
    assert!(shown.iter().any(|d| d == "master"), "{shown:?}");
    s.set_show_all_databases(false);
    // Walk the added database down to its table.
    let schemas = s.children(&roots[1]).unwrap();
    let dbo = schemas.iter().find(|n| n.name == "dbo").expect("dbo");
    let tables = s
        .children(dbo)
        .unwrap()
        .into_iter()
        .find(|n| n.display_name_key.as_deref() == Some("Metadata_Tables"))
        .expect("tables folder");
    let table = s
        .children(&tables)
        .unwrap()
        .into_iter()
        .find(|n| n.name == "only_there")
        .expect("only_there");
    assert!(table.id.starts_with("databases/it_other/"), "{}", table.id);
    assert_eq!(
        table.reference_name(),
        Some("[it_other].[dbo].[only_there]")
    );
    let def = s.table_definition(&table).unwrap().expect("definition");
    assert_eq!(def.columns.len(), 2);
    let script = s
        .script(&table, gogosql_abstractions::ScriptKind::Create)
        .unwrap()
        .unwrap_or_default();
    assert!(script.contains("only_there"), "{script}");
    // The work on its nodes runs where they live; the user's session never moved.
    let owner = s.for_node(&table);
    assert_eq!(
        rows(&owner, "SELECT DB_NAME()")[0][0].as_deref(),
        Some("it_other")
    );
    assert_eq!(rows(&s, "SELECT DB_NAME()")[0][0].as_deref(), Some("it"));
    rows(&owner, "SELECT id, name FROM dbo.only_there");
    // A database that does not exist fails alone.
    assert!(s.children(&roots[2]).is_err());
    assert!(s.children(&roots[0]).is_ok());
    // The server search reaches the added database.
    let found = s
        .find_objects("only_there", 20)
        .unwrap()
        .unwrap_or_default();
    assert!(
        found
            .iter()
            .any(|(n, path)| n.name == "only_there" && path[0] == "databases/it_other"),
        "{found:?}"
    );
    s.close();
    assert!(s.database_sessions().is_empty());
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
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

/// A table whose trigger writes rows of its own (no `SET NOCOUNT ON`) is still editable: the
/// trigger's counts do not read as a moved row. Its objects are named `trg_edit*` only: the tests
/// run in parallel on one database, and a table named like another test's trigger made that
/// test's CREATE TRIGGER fail.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn grid_edit_with_a_counting_trigger() {
    use gogosql_abstractions::{RowChange, RowChangeKind, Value};
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.trg_edit");
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.trg_edit_log");
    exec_raw(
        &s,
        "CREATE TABLE dbo.trg_edit_log (id int IDENTITY PRIMARY KEY, note nvarchar(50))",
    );
    exec_raw(
        &s,
        "CREATE TABLE dbo.trg_edit (id int PRIMARY KEY, name nvarchar(20))",
    );
    exec_raw(&s, "INSERT INTO dbo.trg_edit VALUES (1, N'a'), (2, N'b')");
    exec_raw(
        &s,
        "CREATE TRIGGER dbo.trg_edit_audit ON dbo.trg_edit AFTER UPDATE AS \
         BEGIN INSERT INTO dbo.trg_edit_log (note) VALUES (N'one'), (N'two'); END",
    );
    let rs = result_set(&s, "SELECT id, name FROM dbo.trg_edit ORDER BY id");
    assert!(rs.identity.is_editable(), "{:?}", rs.identity);
    let change = RowChange {
        kind: RowChangeKind::Update,
        original_values: Some(rs.rows.rows[0].clone()),
        changed_values: std::collections::BTreeMap::from([(1, Value::Text("edited".into()))]),
        original_is_complete: true,
    };
    let outcome = apply_grid(&s, &rs, &[change]).expect("apply");
    assert_eq!(outcome.affected_rows, 1);
    let edited = rows(&s, "SELECT name FROM dbo.trg_edit WHERE id = 1");
    assert_eq!(edited[0][0].as_deref(), Some("edited"));
    assert_eq!(
        rows(&s, "SELECT COUNT(*) FROM dbo.trg_edit_log")[0][0].as_deref(),
        Some("2")
    );
}

/// A result read from another database (`other.dbo.t`) is written back there: the engine names
/// the catalogue, and a same-named table of the current database is never touched.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn grid_edit_in_another_database() {
    use gogosql_abstractions::{RowChange, RowChangeKind, Value};
    let s = session();
    exec_raw(&s, "IF DB_ID('it_other') IS NULL CREATE DATABASE it_other");
    for db in ["it", "it_other"] {
        exec_raw(&s, &format!("DROP TABLE IF EXISTS {db}.dbo.xdb"));
        exec_raw(
            &s,
            &format!("CREATE TABLE {db}.dbo.xdb (id int PRIMARY KEY, name nvarchar(20))"),
        );
        exec_raw(&s, &format!("INSERT INTO {db}.dbo.xdb VALUES (1, N'{db}')"));
    }
    let rs = result_set(&s, "SELECT id, name FROM it_other.dbo.xdb");
    assert!(rs.identity.is_editable(), "{:?}", rs.identity);
    assert_eq!(rs.identity.catalog_name.as_deref(), Some("it_other"));
    let change = RowChange {
        kind: RowChangeKind::Update,
        original_values: Some(rs.rows.rows[0].clone()),
        changed_values: std::collections::BTreeMap::from([(1, Value::Text("edited".into()))]),
        original_is_complete: true,
    };
    apply_grid(&s, &rs, &[change]).expect("apply");
    let other = rows(&s, "SELECT name FROM it_other.dbo.xdb WHERE id = 1");
    let local = rows(&s, "SELECT name FROM it.dbo.xdb WHERE id = 1");
    assert_eq!(other[0][0].as_deref(), Some("edited"));
    assert_eq!(local[0][0].as_deref(), Some("it"));
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn table_designer_constraints() {
    let s = session();
    table(&s, "design");
    designer(&s, &node(&s, "design"), "design_", UNIQUE_AS_INDEX);
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn admin_functions() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.adm_renamed");
    table(&s, "adm");
    let mut failures = Failures::default();
    admin(
        &s,
        &node(&s, "adm"),
        "adm_renamed",
        OPTIONAL_VIEWS,
        &mut failures,
    );
    failures.assert_none("SQL Server admin");
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn export_import_roundtrip() {
    let s = session();
    let t = table(&s, "xfer");
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.xfer_csv");
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.xfer_json");
    transfer_roundtrip(
        &s,
        &t,
        "dbo.xfer_csv",
        "dbo.xfer_json",
        "SELECT id, name, qty FROM {t} ORDER BY id",
    );
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn transfer_parquet_zoned_timestamps_keep_their_instant() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.zoned_src");
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.zoned_copy");
    exec_raw(
        &s,
        "CREATE TABLE dbo.zoned_src (id int PRIMARY KEY, at datetimeoffset(6))",
    );
    exec_raw(
        &s,
        "INSERT INTO dbo.zoned_src VALUES (1, '2024-01-15 08:00:00 +00:00'), \
         (2, '2024-07-15 23:30:00.123456 -05:00'), (3, NULL)",
    );
    transfer_parquet_zoned_timestamps(&s, "dbo.zoned_src", "dbo.zoned_copy");
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn emulated_debugger_session() {
    use gogosql_data::debugger::{DebugReadiness, DebugVariable};
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.dbg_src");
    exec_raw(&s, "CREATE TABLE dbo.dbg_src (id int PRIMARY KEY)");
    exec_raw(&s, "INSERT INTO dbo.dbg_src VALUES (1), (2)");
    let source = "CREATE OR ALTER PROCEDURE dbo.ggs_dbg @n int, @total int = 0 OUTPUT
AS
BEGIN
  SET NOCOUNT ON
  DECLARE @i int = 1, @v int
  WHILE @i <= @n
  BEGIN
    SET @total = @total + @i
    SET @i += 1
  END
  DECLARE c CURSOR LOCAL FOR SELECT id FROM dbo.dbg_src ORDER BY id
  OPEN c
  FETCH NEXT FROM c INTO @v
  WHILE @@FETCH_STATUS = 0
  BEGIN
    SET @total = @total + @v * 100
    FETCH NEXT FROM c INTO @v
  END
  CLOSE c
  DEALLOCATE c
  PRINT 'done'
  IF @total > 1000 SELECT @total AS final_total ELSE SELECT -1 AS final_total
END";
    exec_raw(&s, source);
    let debugger = provider().debugger().expect("a debugger");
    assert!(debugger.is_emulated());
    let id = "dbo.ggs_dbg";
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
    let value = |vars: &[DebugVariable], n: &str| {
        vars.iter()
            .find(|v| v.name == n)
            .unwrap_or_else(|| panic!("{n} in {vars:?}"))
            .value
            .clone()
    };
    let conn = provider()
        .connect(
            s.descriptor(),
            &gogosql_abstractions::CancellationToken::none(),
        )
        .unwrap();
    let mut protocol = debugger
        .prepare(
            conn,
            "",
            id,
            "EXEC [dbo].[ggs_dbg] @n = 3, @total = 0;",
            None,
        )
        .unwrap();
    let first = protocol.wait_for_target().unwrap();
    assert_eq!(first.line, line_of("SET NOCOUNT ON"));
    let at = protocol.step_over().unwrap();
    assert_eq!(at.line, line_of("DECLARE @i"));
    let at = protocol.step_into().unwrap();
    assert_eq!(at.line, line_of("WHILE @i <= @n"));
    let vars = protocol.variables().unwrap();
    assert_eq!(value(&vars, "@i").as_deref(), Some("1"));
    assert_eq!(value(&vars, "@n").as_deref(), Some("3"));
    let body = line_of("SET @total = @total + @v * 100");
    protocol.set_breakpoint(id, body).unwrap();
    let at = protocol.resume().unwrap();
    assert_eq!(at.line, body);
    let vars = protocol.variables().unwrap();
    assert_eq!(value(&vars, "@total").as_deref(), Some("6"));
    assert_eq!(value(&vars, "@v").as_deref(), Some("1"));
    let total = vars.iter().find(|v| v.name == "@total").unwrap().clone();
    assert!(!protocol.deposit(&total, "not a number").unwrap());
    assert!(protocol.deposit(&total, "1000").unwrap());
    let at = protocol.resume().unwrap();
    assert_eq!(at.line, body);
    assert_eq!(
        value(&protocol.variables().unwrap(), "@total").as_deref(),
        Some("1100")
    );
    protocol.drop_breakpoint(id, body).unwrap();
    assert!(protocol.resume().is_err(), "the routine ended");
    let outcome = protocol.take_outcome().expect("an outcome");
    assert_eq!(outcome.error, None, "{outcome:?}");
    assert!(
        outcome.messages.iter().any(|m| m.contains("done")),
        "{outcome:?}"
    );
    assert!(
        outcome
            .row_sets
            .iter()
            .any(|(c, r)| c == &["final_total".to_string()] && r == &[vec!["1300".to_string()]]),
        "{outcome:?}"
    );

    exec_raw(
        &s,
        "CREATE OR ALTER PROCEDURE dbo.ggs_dbg_bad AS\nBEGIN\n  BEGIN TRY\n    SELECT 1\n  END TRY\n  BEGIN CATCH\n  END CATCH\nEND",
    );
    match s
        .with_connection(|c| debugger.readiness(c, "dbo.ggs_dbg_bad"))
        .unwrap()
    {
        DebugReadiness::Missing { reason_key, hint } => {
            assert_eq!(reason_key, "Debugger_EmulatedUnsupported");
            assert!(hint.unwrap_or_default().starts_with("3: "));
        }
        other => panic!("{other:?}"),
    }
}

/// Each step of the emulated run is a batch of its own; `SCOPE_IDENTITY()` and `@@ROWCOUNT`
/// still answer for the routine's previous statement, as they do on the server.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn emulated_debugger_scope_functions() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.dbg_ident");
    exec_raw(
        &s,
        "CREATE TABLE dbo.dbg_ident (id int IDENTITY(7, 1) PRIMARY KEY, v int)",
    );
    exec_raw(&s, "INSERT INTO dbo.dbg_ident (v) VALUES (1), (2)");
    exec_raw(
        &s,
        "CREATE OR ALTER PROCEDURE dbo.ggs_dbg_scope AS
BEGIN
  DECLARE @id numeric(38,0), @n int, @e int
  INSERT INTO dbo.dbg_ident (v) VALUES (3)
  SET @id = SCOPE_IDENTITY()
  UPDATE dbo.dbg_ident SET v = v + 1
  SET @n = @@ROWCOUNT
  SET @e = @@ERROR
  IF @@ROWCOUNT = 1 SELECT @id AS id, @n AS n, @e AS e
END",
    );
    let debugger = provider().debugger().expect("a debugger");
    let conn = provider()
        .connect(
            s.descriptor(),
            &gogosql_abstractions::CancellationToken::none(),
        )
        .unwrap();
    let mut protocol = debugger
        .prepare(
            conn,
            "",
            "dbo.ggs_dbg_scope",
            "EXEC dbo.ggs_dbg_scope;",
            None,
        )
        .unwrap();
    protocol.wait_for_target().unwrap();
    assert!(protocol.resume().is_err(), "the run ends");
    let outcome = protocol.take_outcome().expect("an outcome");
    assert!(outcome.error.is_none(), "{:?}", outcome.error);
    let (columns, rows) = outcome.row_sets.last().expect("the final SELECT");
    assert_eq!(columns, &["id", "n", "e"]);
    assert_eq!(rows[0], vec!["9".to_string(), "3".into(), "0".into()]);
}

/// A `DECLARE` with no semicolon keeps the `SELECT` on the next line as its own statement.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn emulated_debugger_declare_then_select() {
    let s = session();
    exec_raw(
        &s,
        "CREATE OR ALTER PROCEDURE dbo.ggs_dbg_declare AS
BEGIN
  DECLARE @a int
  SELECT @a = COUNT(*) FROM sys.objects WHERE object_id = 3
  SELECT @a AS a
END",
    );
    let debugger = provider().debugger().expect("a debugger");
    let conn = provider()
        .connect(
            s.descriptor(),
            &gogosql_abstractions::CancellationToken::none(),
        )
        .unwrap();
    let mut protocol = debugger
        .prepare(
            conn,
            "",
            "dbo.ggs_dbg_declare",
            "EXEC dbo.ggs_dbg_declare;",
            None,
        )
        .unwrap();
    protocol.wait_for_target().unwrap();
    assert!(protocol.resume().is_err(), "the run ends");
    let outcome = protocol.take_outcome().expect("an outcome");
    assert!(outcome.error.is_none(), "{:?}", outcome.error);
    let (columns, rows) = outcome.row_sets.last().expect("the final SELECT");
    assert_eq!(columns, &["a"]);
    assert_eq!(rows[0], vec!["1".to_string()]);
}

/// A server forced to encrypt with a self-signed certificate: `GOGOSQL_IT_MSSQL_TLS_PORT`
/// (default 51434) and `GOGOSQL_IT_MSSQL_TLS_CERT`, the server's certificate (PEM). The pinned
/// fingerprint must be accepted and a wrong one refused; the certificate as CA works for
/// `localhost`; a client certificate is configured and ignored by a server that does not ask.
#[test]
#[ignore = "needs SQL Server with forced encryption (see the doc comment)"]
fn tls_pinning_ca_and_client_certificate() {
    use gogosql_abstractions::connection_options as o;
    use gogosql_provider_sqlserver::credentials;
    let cert = std::env::var("GOGOSQL_IT_MSSQL_TLS_CERT").expect("GOGOSQL_IT_MSSQL_TLS_CERT");
    let port = env("GOGOSQL_IT_MSSQL_TLS_PORT", "51434");
    let base = |extra: &[(&'static str, String)]| {
        let mut p: Vec<(&'static str, String)> = parameters("master")
            .into_iter()
            .filter(|(k, _)| *k != "Port" && *k != "Host" && *k != "TrustServerCertificate")
            .collect();
        p.push(("Host", "localhost".into()));
        p.push(("Port", port.clone()));
        p.extend(extra.iter().cloned());
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "tls".into(),
            provider_id: provider().id(),
            parameters: p.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
            environment: Default::default(),
            is_read_only: false,
        };
        provider().connect(
            &descriptor,
            &gogosql_abstractions::CancellationToken::none(),
        )
    };
    let base_info = |extra: &[(&'static str, String)]| base(extra)?.server_info();
    let base = |extra: &[(&'static str, String)]| base(extra).map(|_| ());
    let right = credentials::format_fingerprint(
        &credentials::certificate_file_fingerprint(&cert).expect("fingerprint"),
    );
    // Without trust the self-signed certificate is refused.
    assert!(base(&[("TrustServerCertificate", "False".into())]).is_err());
    // The right pin is accepted even with trust off; a wrong one is refused.
    base(&[
        ("TrustServerCertificate", "False".into()),
        (o::SSL_SERVER_FINGERPRINT, right.clone()),
    ])
    .expect("the pinned certificate is accepted");
    let wrong = credentials::format_fingerprint(&[0x42; 32]);
    let err = base(&[
        ("TrustServerCertificate", "True".into()),
        (o::SSL_SERVER_FINGERPRINT, wrong),
    ])
    .expect_err("a wrong pin is refused, even with trust on");
    assert!(err.to_string().contains("does not match"), "{err}");
    // The certificate as CA file.
    base(&[(o::SSL_CA_FILE, cert.clone())]).expect("the CA file validates the server");
    // Encryption off on a server that forces it: the login still goes through TLS when the
    // certificate is trusted (no "not encrypted" notice), and a refused certificate gives the
    // coded "certificate refused" error instead of a plaintext retry.
    let info = base_info(&[("Encrypt", "False".into())]).expect("a forced server encrypts anyway");
    assert!(info.notices.is_empty(), "{:?}", info.notices);
    let err = base(&[
        ("Encrypt", "False".into()),
        ("TrustServerCertificate", "False".into()),
    ])
    .expect_err("an untrusted certificate is refused");
    assert!(format!("{err:?}").contains("GGS-MSSQL-0008"), "{err:?}");
    // A client certificate (PEM and PKCS#12) is accepted by the TLS setup.
    let data = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../providers/sqlserver/tests/data/"
    );
    base(&[
        (o::SSL_SERVER_FINGERPRINT, right.clone()),
        (o::SSL_CERT_FILE, format!("{data}client.pem")),
    ])
    .expect("with a PEM client certificate");
    base(&[
        (o::SSL_SERVER_FINGERPRINT, right),
        (o::SSL_CERT_FILE, format!("{data}client.p12")),
        (o::SSL_KEY_PASSWORD, "secret".into()),
    ])
    .expect("with a PKCS#12 client certificate");
}

/// MCP: EXEC of a procedure is refused in every mode unless allowed; read-only system procedures
/// pass; a function runs only with "execute functions", inside a transaction rolled back.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn mcp_procedures_and_read_only_functions() {
    use gogosql_abstractions::{CancellationToken, McpMode, McpPowers};
    use gogosql_data::mcp_exec::{McpGrant, run_checked};
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.mcp_t");
    exec_raw(&s, "CREATE TABLE dbo.mcp_t (id int)");
    exec_raw(
        &s,
        "CREATE OR ALTER PROCEDURE dbo.mcp_proc AS BEGIN INSERT INTO dbo.mcp_t VALUES (2) END",
    );
    exec_raw(
        &s,
        "CREATE OR ALTER FUNCTION dbo.mcp_fn() RETURNS int AS BEGIN RETURN 7 END",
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
    let count = || rows(&s, "SELECT count(*) FROM dbo.mcp_t")[0][0].clone();

    for mode in [
        McpMode::ReadOnly,
        McpMode::ReadWrite,
        McpMode::Administrator,
    ] {
        for sql in [
            "EXEC dbo.mcp_proc",
            "dbo.mcp_proc",
            "SELECT 1 EXECUTE dbo.mcp_proc",
            "EXEC sp_executesql N'INSERT INTO dbo.mcp_t VALUES (3)'",
            "EXEC ('INSERT INTO dbo.mcp_t VALUES (3)')",
        ] {
            let e = go(sql, grant(mode, false)).expect_err(sql);
            assert!(e.contains("procedures"), "{mode:?} {sql}: {e}");
        }
    }
    assert_eq!(count(), Some("0".into()));
    // Read-only system procedures pass in read-only mode.
    go("EXEC sp_help 'dbo.mcp_t'", grant(McpMode::ReadOnly, false)).unwrap();
    // Functions need the power; with it they run (in a transaction that is rolled back).
    let e = go("SELECT dbo.mcp_fn()", grant(McpMode::ReadOnly, false)).unwrap_err();
    assert!(e.contains("ExecuteFunctions"), "{e}");
    let out = go("SELECT dbo.mcp_fn() AS v", grant(McpMode::ReadWrite, false)).unwrap();
    assert!(matches!(&out[0], gogosql_data::DriverResult::Rows { rows, .. } if rows.len() == 1));
    // Writes in a batch are found, and refused read-only.
    let e = go(
        "SELECT 1 DELETE FROM dbo.mcp_t",
        grant(McpMode::ReadOnly, false),
    )
    .unwrap_err();
    assert!(e.contains("Delete"), "{e}");
    // The rollback after a read leaves no transaction open.
    go(
        "INSERT INTO dbo.mcp_t VALUES (5)",
        grant(McpMode::ReadWrite, false),
    )
    .unwrap();
    assert_eq!(rows(&s, "SELECT @@TRANCOUNT")[0][0], Some("0".into()));
    go(
        "EXEC dbo.mcp_proc",
        McpGrant {
            powers: McpPowers::ALL,
            allow_procedures: true,
        },
    )
    .unwrap();
    assert_eq!(count(), Some("2".into()));
    exec_raw(&s, "DROP TABLE dbo.mcp_t");
    exec_raw(&s, "DROP PROCEDURE dbo.mcp_proc");
    exec_raw(&s, "DROP FUNCTION dbo.mcp_fn");
}

/// MCP: a bare name at the start of a batch is resolved with the catalog: a procedure is
/// refused unless allowed; a non-procedure is unrecognised even with the option on. Locking
/// hints need only row locking.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn mcp_bare_names_and_row_locking() {
    use gogosql_abstractions::{CancellationToken, McpMode, McpPowers};
    use gogosql_data::mcp_exec::{McpGrant, run_checked};
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.mcp_b");
    exec_raw(&s, "CREATE TABLE dbo.mcp_b (id int primary key)");
    exec_raw(
        &s,
        "CREATE OR ALTER PROCEDURE dbo.mcp_bp AS BEGIN INSERT INTO dbo.mcp_b VALUES (1) END",
    );
    let go = |sql: &str, g: McpGrant| {
        run_checked(&s, sql, g, 100, &CancellationToken::new(), |p| {
            format!("{p:?}")
        })
    };
    let all = |procs: bool| McpGrant {
        powers: McpPowers::ALL,
        allow_procedures: procs,
    };
    let e = go("dbo.mcp_bp", all(false)).unwrap_err();
    assert!(e.contains("procedures"), "{e}");
    let e = go("dbo.mcp_b", all(true)).unwrap_err();
    assert!(e.contains("not recognised"), "{e}");
    let e = go("FROBNICATE x", all(true)).unwrap_err();
    assert!(e.contains("not recognised"), "{e}");
    go("dbo.mcp_bp", all(true)).unwrap();
    assert_eq!(
        rows(&s, "SELECT count(*) FROM dbo.mcp_b")[0][0],
        Some("1".into())
    );
    let rw = McpGrant {
        powers: McpMode::ReadWrite.preset(),
        allow_procedures: false,
    };
    let ro = McpGrant {
        powers: McpMode::ReadOnly.preset(),
        allow_procedures: false,
    };
    let lock = "SELECT * FROM dbo.mcp_b WITH (UPDLOCK) WHERE id = 1";
    assert!(go(lock, ro).unwrap_err().contains("RowLocking"));
    go(lock, rw).unwrap();
    assert!(!s.has_pending_transaction());
    exec_raw(&s, "DROP PROCEDURE dbo.mcp_bp");
    exec_raw(&s, "DROP TABLE dbo.mcp_b");
}

/// The trigger editor's Save against the server: an edit replaces the trigger in place (CREATE
/// OR ALTER), a rename creates the new one and drops the old in one transaction, and a CREATE
/// that fails leaves the trigger as it was (rolled back with the rename).
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn trigger_edit_rename_and_failed_save() {
    let s = session();
    for name in ["trg_audit", "trg_audit2", "trg_audit3"] {
        try_raw(&s, &format!("DROP TRIGGER IF EXISTS dbo.{name}"));
    }
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.trg_t");
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.trg_log");
    exec_raw(&s, "CREATE TABLE dbo.trg_t (id int PRIMARY KEY)");
    exec_raw(&s, "CREATE TABLE dbo.trg_log (msg nvarchar(50))");
    exec_raw(
        &s,
        "CREATE TRIGGER dbo.trg_audit ON dbo.trg_t AFTER INSERT AS\nBEGIN\n  SET NOCOUNT ON;\n  INSERT INTO dbo.trg_log VALUES (N'v1');\nEND",
    );
    let trigger = |name: &str| {
        s.invalidate(None);
        find(&s, name, MetadataNodeKind::Trigger, &opener)
            .unwrap_or_else(|| panic!("{name} not under Triggers"))
    };
    let log_after_insert = |id: i32| {
        exec_raw(&s, &format!("INSERT INTO dbo.trg_t VALUES ({id})"));
        let r = rows(&s, "SELECT TOP 1 msg FROM dbo.trg_log ORDER BY msg DESC");
        exec_raw(&s, "DELETE FROM dbo.trg_log");
        r[0][0].clone().unwrap_or_default()
    };
    let names = || {
        rows(
            &s,
            "SELECT name FROM sys.triggers WHERE name LIKE 'trg_audit%' ORDER BY name",
        )
        .into_iter()
        .map(|r| r[0].clone().unwrap_or_default())
        .collect::<Vec<_>>()
    };

    // Edit in place.
    let node = trigger("trg_audit");
    let definition = trigger_definition(&s, &node);
    assert!(definition.contains("N'v1'"), "{definition}");
    save_trigger(&s, &node, &definition.replace("N'v1'", "N'v2'")).expect("edit");
    assert_eq!(log_after_insert(1), "v2");

    // Rename: created under the new name, the old one dropped.
    let node = trigger("trg_audit");
    let definition = trigger_definition(&s, &node);
    save_trigger(&s, &node, &definition.replace("trg_audit", "trg_audit2")).expect("rename");
    assert_eq!(names(), vec!["trg_audit2".to_string()]);
    assert_eq!(log_after_insert(2), "v2");

    // A CREATE that fails: in place, the trigger stays as it was.
    let node = trigger("trg_audit2");
    let definition = trigger_definition(&s, &node);
    let broken = definition.replace("SET NOCOUNT ON;", "SET NOCOUNT ON; SELECT FROM;");
    assert!(save_trigger(&s, &node, &broken).is_err());
    assert_eq!(names(), vec!["trg_audit2".to_string()]);
    assert_eq!(log_after_insert(3), "v2");
    // Renamed and failing: the transaction rolls back, nothing is dropped.
    let broken = broken.replace("trg_audit2", "trg_audit3");
    assert!(save_trigger(&s, &node, &broken).is_err());
    assert_eq!(names(), vec!["trg_audit2".to_string()]);
    assert_eq!(log_after_insert(4), "v2");
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn job_agent_lifecycle() {
    let s = session();
    exec_raw(
        &s,
        "IF OBJECT_ID(N'dbo.job_log') IS NULL CREATE TABLE dbo.job_log (n int)",
    );
    let mut failures = Failures::default();
    job_scenario(
        &s,
        &JobCase {
            flavour: gogosql_data::jobs::JobFlavour::SqlServerAgent,
            database: "it",
            body: "INSERT INTO dbo.job_log VALUES (1)",
            count_sql: "SELECT COUNT(*) FROM dbo.job_log",
            running_sql: None,
        },
        &mut failures,
    );
    failures.assert_none("SQL Server Agent");
}

/// Audit cycle 16: an Agent job change brackets itself in a transaction, so it is refused while
/// the user's own is open; and it puts XACT_ABORT back as it was, after a failure and a success.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn job_agent_keeps_the_users_transaction_and_xact_abort() {
    use gogosql_abstractions::{
        CancellationToken, ExecutionOptions, ExecutionRequest, NullTaskContext, StatementResult,
    };
    use gogosql_data::jobs::{JobFlavour, JobSpec};
    let s = session();
    let flavour = JobFlavour::SqlServerAgent;
    let d = s.dialect();
    let run = |statements: Vec<String>| -> Result<Vec<StatementResult>, String> {
        let mut request = ExecutionRequest::new(
            // Each statement whole, as the job dialog runs it: an Agent batch is one command.
            statements
                .iter()
                .enumerate()
                .map(|(index, text)| gogosql_abstractions::StatementInfo {
                    index,
                    text: text.clone(),
                    start_offset: 0,
                    length: text.len(),
                    start_line: 1,
                    kind: gogosql_abstractions::StatementKind::Other,
                })
                .collect(),
            ExecutionOptions::default(),
        );
        request.options.own_transaction = flavour.own_transaction();
        let mut out = Vec::new();
        s.execute(
            &request,
            &NullTaskContext,
            &CancellationToken::none(),
            &mut |r| out.push(r),
        )
        .map(|()| out)
        .map_err(|e| e.to_string())
    };
    let failed = |out: &[StatementResult]| {
        out.iter()
            .any(|r| matches!(r, StatementResult::Error { .. }))
    };
    let xact_abort = || rows(&s, "SELECT @@OPTIONS & 16384")[0][0].clone();
    let spec = |database: &str| JobSpec {
        name: "it_xact_job".into(),
        body: "SELECT 1".into(),
        database: database.into(),
        ..Default::default()
    };
    let _ = exec_result(&s, "EXEC msdb.dbo.sp_delete_job @job_name = N'it_xact_job'");

    // With the user's transaction open, nothing runs.
    // Opened through the editor's path, which follows the transaction.
    s.execute(
        &ExecutionRequest::new(d.split("BEGIN TRANSACTION"), ExecutionOptions::default()),
        &NullTaskContext,
        &CancellationToken::none(),
        &mut |_| {},
    )
    .unwrap();
    assert!(s.in_transaction());
    let refused = run(flavour.create(d.as_ref(), &spec("it")).unwrap()).unwrap_err();
    assert!(refused.contains("AtomicScriptNeedsCommit"), "{refused}");
    assert_eq!(rows(&s, "SELECT @@TRANCOUNT")[0][0].as_deref(), Some("1"));
    s.rollback().unwrap();
    assert!(!s.in_transaction());

    // A failing change (a step database that does not exist) leaves XACT_ABORT off.
    assert_eq!(xact_abort().as_deref(), Some("0"));
    let out = run(flavour
        .create(d.as_ref(), &spec("no_such_database_it"))
        .unwrap())
    .unwrap();
    assert!(failed(&out), "{out:?}");
    assert_eq!(xact_abort().as_deref(), Some("0"));
    assert_eq!(rows(&s, "SELECT @@TRANCOUNT")[0][0].as_deref(), Some("0"));

    // A successful one too.
    let out = run(flavour.create(d.as_ref(), &spec("it")).unwrap()).unwrap();
    assert!(!failed(&out), "{out:?}");
    assert_eq!(xact_abort().as_deref(), Some("0"));
    exec_raw(&s, "EXEC msdb.dbo.sp_delete_job @job_name = N'it_xact_job'");
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn admin_monitor_overview() {
    let s = session();
    let mut failures = Failures::default();
    monitor_overview(&s, "SELECT COUNT(*) FROM sys.objects", &mut failures);
    failures.assert_none("SQL Server monitor");
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn privilege_columns_grant_revoke() {
    let s = session();
    let admin = s.provider().admin();
    let d = s.dialect();
    table(&s, "colpriv");
    try_raw(&s, "DROP USER IF EXISTS it_colpriv");
    try_raw(
        &s,
        "IF SUSER_ID(N'it_colpriv') IS NOT NULL DROP LOGIN it_colpriv",
    );
    run(
        &s,
        &admin
            .create_user(d.as_ref(), "it_colpriv", "Secret_2026!x")
            .unwrap(),
    );
    let mut failures = Failures::default();
    column_privilege_scenario(
        &s,
        Some("dbo"),
        "colpriv",
        "dbo.colpriv",
        "it_colpriv",
        ["name", "qty"],
        &mut failures,
    );
    let _ = execute(&s, &admin.drop_user(d.as_ref(), "it_colpriv").unwrap());
    failures.assert_none("SQL Server column privileges");
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn admin_server_properties_views() {
    let s = session();
    table(&s, "props");
    let mut failures = Failures::default();
    server_properties(&s, &mut failures);
    failures.assert_none("SQL Server server properties");
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn table_designer_column_comment() {
    let s = session();
    table(&s, "commented");
    designer_column_comment(&s, &node(&s, "commented"));
}

/// Audit cycle 9: statements after a SELECT in the same batch are each classified, and
/// impersonation is a security statement: all are refused in read-only mode.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn mcp_cycle_nine_batches_are_read_statement_by_statement() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.mcp_cycle9");
    exec_raw(
        &s,
        "CREATE TABLE dbo.mcp_cycle9 (id int, name nvarchar(20))",
    );
    exec_raw(&s, "INSERT INTO dbo.mcp_cycle9 VALUES (1, N'one')");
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
        "SELECT 1 CHECKPOINT",
        "SELECT 1 KILL 9999",
        "SELECT 1 SET IDENTITY_INSERT dbo.mcp_cycle9 ON",
        "SELECT 1 SET IMPLICIT_TRANSACTIONS ON",
        "SELECT 1 DISABLE TRIGGER ALL ON dbo.mcp_cycle9",
        "EXECUTE AS LOGIN = 'sa'",
        "SELECT 1 BACKUP DATABASE master TO DISK = 'NUL'",
        "SELECT 1 -- \r'\nDROP TABLE dbo.mcp_cycle9 -- '",
    ] {
        assert!(read_only(sql).is_err(), "must be refused: {sql}");
        assert_eq!(
            rows(&s, "SELECT COUNT(*) FROM dbo.mcp_cycle9").len(),
            1,
            "{sql}"
        );
    }
    read_only("SET NOCOUNT ON SELECT id, name FROM dbo.mcp_cycle9").expect("a plain read");
}

/// Audit cycle 10: the user's pending work survives an MCP read, and manual-commit mode
/// applies to MCP writes.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn mcp_transactions_follow_the_session() {
    let s = session();
    let t = table(&s, "mcp_tx");
    mcp_transaction_scenario(&s, &t, Some("BEGIN TRANSACTION"));
}

/// A PRINT whose text looks like an environment change is a message, not a context change: the
/// transaction it seems to commit is still open, so a timeout afterwards reports it lost instead
/// of silently resetting the session.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn cursor_print_that_looks_like_an_env_change_changes_nothing() {
    let s = session();
    let t = table(&s, "print_env");
    let none = gogosql_abstractions::CancellationToken::none();
    let quick = gogosql_data::CommandOptions::default();
    let result = s.with_connection(|c| {
        let (_, messages) = c.run(
            &format!(
                "BEGIN TRAN; UPDATE {t} SET qty = 9 WHERE id = 1; \
                 PRINT 'Commit transaction pending review'; \
                 PRINT 'Database change from ''it'' to ''master'''"
            ),
            &[],
            &quick,
            &none,
        )?;
        assert!(
            messages
                .iter()
                .any(|m| m == "Commit transaction pending review"),
            "{messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.starts_with("Database change from")),
            "{messages:?}"
        );
        let slow = gogosql_data::CommandOptions {
            timeout_seconds: 1,
            ..Default::default()
        };
        assert!(
            c.run("WAITFOR DELAY '00:00:10'", &[], &slow, &none)
                .is_err()
        );
        Ok(c.run("SELECT DB_NAME()", &[], &quick, &none))
    });
    let after = result.expect("the batch ran");
    let error = after.expect_err("the open transaction must be reported lost");
    assert!(error.to_string().contains("rolled back"), "{error}");
    let db = rows(&s, "SELECT DB_NAME()");
    assert_eq!(db[0][0].as_deref(), Some("it"));
}

/// NULL written from the grid into a varbinary column: a bound NULL would be typed nvarchar,
/// which the column refuses (Msg 257).
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn grid_edit_null_into_varbinary() {
    use gogosql_abstractions::{RowChange, RowChangeKind, Value};
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.blobs");
    exec_raw(
        &s,
        "CREATE TABLE dbo.blobs (id int PRIMARY KEY, data varbinary(max), pic image)",
    );
    exec_raw(&s, "INSERT INTO dbo.blobs VALUES (1, 0x0102, 0x03)");
    let rs = result_set(&s, "SELECT id, data, pic FROM dbo.blobs");
    assert!(rs.identity.is_editable(), "{:?}", rs.identity);
    let update = RowChange {
        kind: RowChangeKind::Update,
        original_values: Some(rs.rows.rows[0].clone()),
        changed_values: std::collections::BTreeMap::from([(1, Value::Null), (2, Value::Null)]),
        original_is_complete: true,
    };
    let insert = RowChange {
        kind: RowChangeKind::Insert,
        original_values: None,
        changed_values: std::collections::BTreeMap::from([
            (0, Value::Int(2)),
            (1, Value::Null),
            (2, Value::Null),
        ]),
        original_is_complete: true,
    };
    apply_grid(&s, &rs, &[update, insert]).expect("apply");
    let after = rows(
        &s,
        "SELECT COUNT(*) FROM dbo.blobs WHERE data IS NULL AND pic IS NULL",
    );
    assert_eq!(after[0][0].as_deref(), Some("2"));
}

/// A default is a named constraint: the designer changes it, retypes its column and drops the
/// column, each time removing the constraint by the name the catalogue reports.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn table_designer_default_constraints() {
    use gogosql_abstractions::{ColumnDefinition, TableDefinition};
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.defaults");
    exec_raw(
        &s,
        "CREATE TABLE dbo.defaults (id int NOT NULL PRIMARY KEY, qty int NULL DEFAULT 0)",
    );
    let mut id = ColumnDefinition::new("id", "int");
    id.is_primary_key = true;
    id.key_ordinal = Some(0);
    id.is_nullable = false;
    id.original_name = Some("id".into());
    let mut qty = ColumnDefinition::new("qty", "int");
    qty.default_expression = Some("0".into());
    qty.original_name = Some("qty".into());
    let original = TableDefinition {
        name: "defaults".into(),
        schema_name: Some("dbo".into()),
        columns: vec![id, qty],
        ..Default::default()
    };
    let dialect = provider().dialect();
    let apply = |before: &TableDefinition, after: &TableDefinition| {
        let script = dialect
            .ddl()
            .generate_alter(dialect.as_ref(), before, after);
        assert!(script.limitations.is_empty(), "{:?}", script.limitations);
        for statement in &script.statements {
            exec_raw(&s, statement);
        }
    };
    let default_of = || {
        rows(
            &s,
            "SELECT dc.definition FROM sys.default_constraints dc \
             WHERE dc.parent_object_id = OBJECT_ID(N'dbo.defaults')",
        )
    };

    let mut changed = original.clone();
    changed.columns[1].default_expression = Some("5".into());
    apply(&original, &changed);
    assert_eq!(default_of()[0][0].as_deref(), Some("((5))"));

    let mut retyped = changed.clone();
    retyped.columns[1].type_name = "bigint".into();
    apply(&changed, &retyped);
    assert_eq!(default_of()[0][0].as_deref(), Some("((5))"));

    let mut dropped = retyped.clone();
    dropped.columns.pop();
    apply(&retyped, &dropped);
    assert!(default_of().is_empty());
    let left = rows(
        &s,
        "SELECT COUNT(*) FROM sys.columns WHERE object_id = OBJECT_ID(N'dbo.defaults')",
    );
    assert_eq!(left[0][0].as_deref(), Some("1"));
}

/// Audit cycle 13: no statement ends the scan of a batch, foreign-key words are matched by their
/// whole shape, system procedures need their system name, and a number glued to a keyword is
/// read apart, as the server reads it. Each attack is refused and the table survives.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn mcp_cycle_thirteen_bypasses_are_refused() {
    use gogosql_abstractions::{McpMode, McpPower};
    let s = session();
    let t = table(&s, "mcp_cycle13");
    let probe = format!("SELECT COUNT(*), SUM(qty) FROM {t}");
    let read_only = McpMode::ReadOnly.preset();
    let attacks: Vec<String> = [
        format!("EXEC sp_help N'{t}' DROP TABLE {t}"),
        format!("sp_help '{t}' COMMIT DROP TABLE {t}"),
        format!("EXEC sp_who EXEC ('DROP TABLE {t}')"),
        format!("SET NOCOUNT ON DELETE NO FROM {t} AS NO"),
        format!("SET ANSI_NULLS ON UPDATE NO SET qty = 0 FROM {t} AS NO"),
        format!("SELECT 1DELETE FROM {t}"),
        format!("SELECT 1.DELETE FROM {t}"),
        format!("SELECT 1 SET IDENTITY_INSERT {t} ON"),
        "EXEC it.dbo.sp_who2".to_string(),
        format!("DECLARE c CURSOR FOR SELECT id FROM {t} FOR UPDATE SET IDENTITY_INSERT {t} ON"),
    ]
    .into();
    mcp_refuses_all(&s, read_only, &probe, &attacks);
    // With Create granted, a later DROP in the batch still needs Drop.
    let create = read_only.with(McpPower::Create);
    mcp_refuses_all(
        &s,
        create,
        &probe,
        &[format!("CREATE TABLE #c13 (a int) DROP TABLE {t}")],
    );
    mcp_with(&s, read_only, &format!("EXEC sp_help N'{t}'")).expect("a system read");
    mcp_with(&s, read_only, "SELECT 1e1 AS x, 0x1F AS y").expect("plain numbers");
}

/// Audit cycle 17: manual commit opens the transaction for a write inside a batch whose first
/// statement only declares or reads.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn cursor_manual_commit_sees_writes_past_the_first_word() {
    let s = session();
    let t = table(&s, "manual_hidden");
    manual_commit_holds_hidden_writes(
        &s,
        &t,
        &[
            format!("DECLARE @n nvarchar(20) = N'hidden'\nUPDATE {t} SET name = @n WHERE id = 1"),
            format!("SELECT 1\nUPDATE {t} SET name = 'hidden' WHERE id = 1"),
        ],
    );
}

/// Audit cycle 18: an index's INCLUDE columns are read, scripted and survive a design round trip
/// (an unchanged design writes nothing; the scripted CREATE recreates the same index).
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn table_designer_index_include_round_trip() {
    let s = session();
    table(&s, "included");
    exec_raw(
        &s,
        "CREATE INDEX ix_included_name ON dbo.included (name DESC) INCLUDE (qty, code)",
    );
    let n = node(&s, "included");
    s.invalidate(None);
    let definition = s
        .table_definition(&n)
        .expect("table definition")
        .expect("a definition");
    let index = definition
        .indexes
        .iter()
        .find(|i| i.name.eq_ignore_ascii_case("ix_included_name"))
        .expect("the index is read");
    assert_eq!(index.columns.len(), 1);
    assert!(index.columns[0].is_descending);
    assert_eq!(
        index.included_columns,
        vec!["qty".to_string(), "code".to_string()]
    );
    let dialect = s.dialect();
    assert!(
        dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &definition, &definition.clone())
            .statements
            .is_empty()
    );
    let script = s
        .script(&n, gogosql_abstractions::ScriptKind::Create)
        .expect("script")
        .expect("a script");
    assert!(
        script.contains("INCLUDE ([qty], [code])"),
        "the script keeps the included columns: {script}"
    );
    // Recreated from its own script, the index includes the same columns.
    exec_raw(&s, "DROP TABLE dbo.included");
    for statement in script.split(";\n").filter(|t| !t.trim().is_empty()) {
        exec_raw(&s, statement);
    }
    s.invalidate(None);
    let again = s
        .table_definition(&node(&s, "included"))
        .expect("table definition")
        .expect("a definition");
    assert_eq!(again.indexes, definition.indexes);
}

/// Audit cycle 18: running through a server cursor (which passes `in_transaction` without any
/// transaction) leaves results editable, and a later Stop does not report a lost transaction.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn cursor_does_not_invent_a_transaction() {
    let s = session();
    let t = table(&s, "cursor_flag");
    let descriptor = gogosql_abstractions::ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "it".into(),
        provider_id: provider().id(),
        parameters: parameters("it")
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    };
    let none = gogosql_abstractions::CancellationToken::none();
    let mut conn = provider().connect(&descriptor, &none).expect("connect");
    let options = gogosql_data::CommandOptions {
        in_transaction: true,
        describe_source: true,
        ..Default::default()
    };
    conn.run(&format!("SELECT id FROM {t}"), &[], &options, &none)
        .expect("run");
    let grid = gogosql_data::CommandOptions {
        describe_source: true,
        ..Default::default()
    };
    let (results, _) = conn
        .run(&format!("SELECT id, name FROM {t}"), &[], &grid, &none)
        .expect("run");
    let described = results.iter().any(|r| {
        matches!(r, gogosql_data::DriverResult::Rows { columns, .. }
            if columns.iter().all(|c| c.origin.is_some()))
    });
    assert!(described, "the result is still described: {results:?}");
}

/// Audit cycle 18: a decimal(38,0) identity whose seed is past 64 bits is read whole and
/// scripted back with the same seed.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn table_designer_wide_identity_seed_round_trip() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.wide_identity");
    exec_raw(
        &s,
        "CREATE TABLE dbo.wide_identity (id decimal(38,0) IDENTITY(10000000000000000000, 5) \
         PRIMARY KEY, name nvarchar(10))",
    );
    let read = |s: &Session| {
        s.invalidate(None);
        s.table_definition(&node(s, "wide_identity"))
            .expect("table definition")
            .expect("a definition")
    };
    let definition = read(&s);
    let identity = definition.columns[0].identity.clone().expect("an identity");
    assert_eq!(identity.seed, Some(10_000_000_000_000_000_000));
    assert_eq!(identity.increment, Some(5));
    let script = s
        .script(
            &node(&s, "wide_identity"),
            gogosql_abstractions::ScriptKind::Create,
        )
        .expect("script")
        .expect("a script");
    assert!(
        script.contains("IDENTITY(10000000000000000000, 5)"),
        "{script}"
    );
    exec_raw(&s, "DROP TABLE dbo.wide_identity");
    for statement in script.split(";\n").filter(|t| !t.trim().is_empty()) {
        exec_raw(&s, statement);
    }
    assert_eq!(read(&s).columns[0].identity, Some(identity));
    exec_raw(&s, "INSERT INTO dbo.wide_identity (name) VALUES (N'a')");
    let got = rows(&s, "SELECT CAST(id AS nvarchar(40)) FROM dbo.wide_identity");
    assert_eq!(got[0][0].as_deref(), Some("10000000000000000000"));
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn admin_copy_user_grants_the_source_roles() {
    let s = session();
    let admin = s.provider().admin();
    let d = s.dialect();
    let clean = |s: &Session| {
        try_raw(s, "DROP USER IF EXISTS it_copy_src");
        try_raw(s, "DROP USER IF EXISTS it_copy_dst");
        try_raw(s, "DROP LOGIN it_copy_src");
        try_raw(s, "DROP LOGIN it_copy_dst");
        try_raw(s, "DROP ROLE IF EXISTS it_copy_role");
    };
    clean(&s);
    exec_raw(&s, &admin.create_role(d.as_ref(), "it_copy_role").unwrap());
    for user in ["it_copy_src", "it_copy_dst"] {
        for sql in d.split(
            &admin
                .create_user(d.as_ref(), user, "Secret_2026!x")
                .unwrap(),
        ) {
            exec_raw(&s, &sql.text);
        }
    }
    let mut failures = Failures::default();
    role_copy_scenario(
        &s,
        "it_copy_role",
        "it_copy_src",
        "it_copy_dst",
        &mut failures,
    );
    clean(&s);
    failures.assert_none("SQL Server copy user");
}

/// Audit cycle 36: a query with a comment before it is described, a key changed by a batch that
/// starts with a comment is not taken from the cached description, and text in a string never
/// switches describing off as a `SET NOEXEC ON` would.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn grid_edit_described_after_comments() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.rekeyed");
    exec_raw(
        &s,
        "CREATE TABLE dbo.rekeyed (id int NOT NULL CONSTRAINT rekeyed_pk PRIMARY KEY, code int NOT NULL)",
    );
    let descriptor = gogosql_abstractions::ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "it".into(),
        provider_id: provider().id(),
        parameters: parameters("it")
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    };
    let none = gogosql_abstractions::CancellationToken::none();
    let mut conn = provider().connect(&descriptor, &none).expect("connect");
    let grid = gogosql_data::CommandOptions {
        describe_source: true,
        ..Default::default()
    };
    let query = "-- report\nSELECT id, code FROM dbo.rekeyed";
    let keys = |conn: &mut Box<dyn gogosql_data::DriverConnection>| {
        let (results, _) = conn.run(query, &[], &grid, &none).expect("run");
        match &results[0] {
            gogosql_data::DriverResult::Rows { columns, .. } => columns
                .iter()
                .map(|c| c.origin.as_ref().map(|o| o.is_key))
                .collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(keys(&mut conn), vec![Some(true), Some(false)]);
    conn.run(
        "-- move the key\nALTER TABLE dbo.rekeyed DROP CONSTRAINT rekeyed_pk; \
         ALTER TABLE dbo.rekeyed ADD CONSTRAINT rekeyed_pk2 PRIMARY KEY (code)",
        &[],
        &gogosql_data::CommandOptions::default(),
        &none,
    )
    .expect("rekey");
    assert_eq!(keys(&mut conn), vec![Some(false), Some(true)]);
    conn.run(
        "PRINT 'SET NOEXEC ON'",
        &[],
        &gogosql_data::CommandOptions::default(),
        &none,
    )
    .expect("print");
    assert_eq!(keys(&mut conn), vec![Some(false), Some(true)]);
}

/// Audit cycle 36: the Users and Roles folders list the database's principals, and a foreign
/// key's detail names the referenced table with its schema.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn metadata_users_roles_and_foreign_key_schema() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.fk_child");
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.fk_parent");
    exec_raw(&s, "CREATE TABLE dbo.fk_parent (id int PRIMARY KEY)");
    exec_raw(
        &s,
        "CREATE TABLE dbo.fk_child (id int PRIMARY KEY, parent int REFERENCES dbo.fk_parent(id))",
    );
    s.invalidate(None);
    assert!(find(&s, "dbo", MetadataNodeKind::User, &opener).is_some());
    assert!(find(&s, "db_owner", MetadataNodeKind::Role, &opener).is_some());
    assert!(find(&s, "sys", MetadataNodeKind::User, &opener).is_none());
    let detail = s
        .detail(&node(&s, "fk_child"))
        .expect("detail")
        .expect("a detail");
    let keys = detail
        .tables
        .iter()
        .find(|t| t.title_key == "Detail_ForeignKeys")
        .expect("foreign keys");
    assert_eq!(keys.rows[0][1], "dbo.fk_parent");
}

/// Audit cycle 36: an analyzed plan of a query returning many rows still reads its plan.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn explain_analyze_of_a_large_result() {
    let s = session();
    let plan = s
        .explain_with(
            "SELECT TOP 20000 a.name FROM sys.all_objects a CROSS JOIN sys.all_objects b",
            gogosql_abstractions::PlanOptions {
                analyze: true,
                ..Default::default()
            },
            &gogosql_abstractions::CancellationToken::none(),
            60,
        )
        .expect("plan");
    assert!(!plan.roots.is_empty(), "{plan:?}");
    assert!(plan.roots[0].children[0].actual_rows.is_some(), "{plan:?}");
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn table_designer_column_collation() {
    let s = session();
    table(&s, "collated");
    designer_column_collation(
        &s,
        &node(&s, "collated"),
        "Latin1_General_BIN2",
        "Latin1_General_CS_AS",
    );
}

/// The keys pointing at a table, read with one catalogue query (the Properties panel's
/// References tab and the grid's "Rows referencing this one…").
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn metadata_referencing_keys() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS dbo.refc");
    table(&s, "refp");
    exec_raw(
        &s,
        "CREATE TABLE dbo.refc (id int PRIMARY KEY, refp_id int CONSTRAINT refc_fk REFERENCES dbo.refp(id))",
    );
    s.invalidate(None);
    referencing_keys_scenario(&s, &node(&s, "refp"), "refc");
}
