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
        messages.iter().any(|m| m.contains("session settings")),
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
            assert!(hint.unwrap_or_default().starts_with("line 3:"));
        }
        other => panic!("{other:?}"),
    }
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
        provider()
            .connect(
                &descriptor,
                &gogosql_abstractions::CancellationToken::none(),
            )
            .map(|_| ())
    };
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
        },
        &mut failures,
    );
    failures.assert_none("SQL Server Agent");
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
