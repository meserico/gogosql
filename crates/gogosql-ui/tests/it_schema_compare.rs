//! Schema compare against real servers (the containers of scripts/integration-tests.py, the
//! `GOGOSQL_IT_*` variables of crates/gogosql-it): two schemas holding a table, a view and
//! routines are compared, the migration script is applied statement by statement, and a second
//! comparison finds everything identical. The schemas also hold a view whose table alias is
//! named like the schema (only the schema qualifier may be rewritten), sequences, and on
//! PostgreSQL overloaded routines and one whose signature changed.

use gogosql_abstractions::{CancellationToken, ConnectionDescriptor};
use gogosql_data::{DatabaseProvider, Session};
use gogosql_ui::admin::schema_compare::{
    CompareOptions, Row, Status, apply_statements, compare_live_with, find_container,
    sync_statements,
};
use std::collections::BTreeMap;
use std::sync::Arc;

fn env(name: &str, fallback: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| fallback.to_string())
}

fn open(provider: Arc<dyn DatabaseProvider>, parameters: &[(&str, String)]) -> Arc<Session> {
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
    let session = Arc::new(Session::new(provider, descriptor));
    session
        .open(&CancellationToken::none())
        .unwrap_or_else(|e| panic!("connect: {e}"));
    session
}

fn exec(session: &Session, sql: &str) {
    session
        .with_connection(|c| c.execute(sql, &[]))
        .unwrap_or_else(|e| panic!("{sql}\n=> {e}"));
}

fn try_exec(session: &Session, sql: &str) {
    let _ = session.with_connection(|c| c.execute(sql, &[]));
}

/// The status of the compared object called `name`.
fn status_of(rows: &[Row], name: &str) -> Status {
    rows.iter()
        .find(|r| r.name.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("{name} is compared"))
        .status
}

/// Compares `cmp_a` with `cmp_b`, checks the first comparison, applies, compares again.
fn compare_apply_recompare(s: &Session, check: impl Fn(&[Row])) {
    s.invalidate(None);
    let source = find_container(s, "cmp_a")
        .unwrap()
        .expect("cmp_a in the tree");
    let rows = compare_live_with(
        s,
        &source,
        s,
        "cmp_b",
        true,
        true,
        &CompareOptions::default(),
        &gogosql_abstractions::CancellationToken::none(),
    )
    .expect("compare");
    let summary: Vec<String> = rows
        .iter()
        .map(|r| format!("{:?} {} {:?}", r.kind, r.name, r.status))
        .collect();
    eprintln!("first comparison: {summary:#?}");
    check(&rows);
    assert!(rows.iter().any(|r| r.status == Status::OnlySource));
    assert!(rows.iter().any(|r| r.status == Status::OnlyTarget));
    let statements = sync_statements(&rows);
    eprintln!("script: {statements:#?}");
    let script = statements.join("\n");
    assert!(
        !script.contains("\"cmp_b\".id") && !script.contains("[cmp_b].id"),
        "the alias named like the schema was rewritten: {script}"
    );
    apply_statements(s, &statements, &CancellationToken::new()).expect("apply");
    s.invalidate(None);
    let again = compare_live_with(
        s,
        &source,
        s,
        "cmp_b",
        true,
        true,
        &CompareOptions::default(),
        &gogosql_abstractions::CancellationToken::none(),
    )
    .expect("compare again");
    let left: Vec<String> = again
        .iter()
        .filter(|r| r.status != Status::Identical)
        .map(|r| {
            format!(
                "{:?} {} {:?}\n{}\n---\n{}",
                r.kind, r.name, r.status, r.source_ddl, r.target_ddl
            )
        })
        .collect();
    assert!(left.is_empty(), "still different after apply: {left:#?}");
    assert!(again.len() >= 4, "{again:?}", again = again.len());
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn postgres_schema_compare_apply_recompare() {
    use gogosql_provider_postgresql as pg;
    let s = open(
        Arc::new(pg::PostgreSqlProvider::new()),
        &[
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
        ],
    );
    for schema in ["cmp_a", "cmp_b"] {
        exec(&s, &format!("DROP SCHEMA IF EXISTS {schema} CASCADE"));
        exec(&s, &format!("CREATE SCHEMA {schema}"));
    }
    exec(
        &s,
        "CREATE TABLE cmp_a.items (id integer PRIMARY KEY, name text NOT NULL, qty integer)",
    );
    exec(
        &s,
        "CREATE VIEW cmp_a.named AS SELECT id, name FROM cmp_a.items",
    );
    exec(
        &s,
        "CREATE FUNCTION cmp_a.calc(x integer) RETURNS integer LANGUAGE plpgsql AS $$\n\
         DECLARE y integer;\nBEGIN\n  y := x * 2;\n  RETURN y + 1;\nEND\n$$",
    );
    exec(
        &s,
        "CREATE PROCEDURE cmp_a.touch() LANGUAGE plpgsql AS $$\nBEGIN\n  \
         UPDATE cmp_a.items SET qty = 0 WHERE qty IS NULL;\n  RAISE NOTICE 'done';\nEND\n$$",
    );
    exec(
        &s,
        "CREATE TABLE cmp_b.items (id integer PRIMARY KEY, name text NOT NULL)",
    );
    exec(
        &s,
        "CREATE FUNCTION cmp_b.calc(x integer) RETURNS integer LANGUAGE plpgsql AS $$\n\
         BEGIN\n  RETURN x;\nEND\n$$",
    );
    // Overloads: calc(x, y) exists only in the source; scale changed its signature.
    exec(
        &s,
        "CREATE FUNCTION cmp_a.calc(x integer, y integer) RETURNS integer LANGUAGE sql \
         AS 'SELECT x + y'",
    );
    exec(
        &s,
        "CREATE FUNCTION cmp_a.scale(x numeric) RETURNS numeric LANGUAGE sql AS 'SELECT x * 2'",
    );
    exec(
        &s,
        "CREATE FUNCTION cmp_b.scale(x integer) RETURNS integer LANGUAGE sql AS 'SELECT x * 2'",
    );
    // Same identity arguments, but a new result type, new OUT parameters or a new kind:
    // CREATE OR REPLACE refuses those, so the target is dropped first.
    exec(
        &s,
        "CREATE FUNCTION cmp_a.ratio(x integer) RETURNS numeric LANGUAGE sql AS 'SELECT x / 2.0'",
    );
    exec(
        &s,
        "CREATE FUNCTION cmp_b.ratio(x integer) RETURNS integer LANGUAGE sql AS 'SELECT x / 2'",
    );
    exec(
        &s,
        "CREATE FUNCTION cmp_a.split(x integer, OUT lo integer, OUT hi integer) LANGUAGE sql \
         AS 'SELECT x - 1, x + 1'",
    );
    exec(
        &s,
        "CREATE FUNCTION cmp_b.split(x integer, OUT lo integer) LANGUAGE sql AS 'SELECT x - 1'",
    );
    exec(
        &s,
        "CREATE PROCEDURE cmp_a.reset(x integer) LANGUAGE sql AS 'SELECT x'",
    );
    exec(
        &s,
        "CREATE FUNCTION cmp_b.reset(x integer) RETURNS integer LANGUAGE sql AS 'SELECT x'",
    );
    // An alias named like the schema.
    exec(
        &s,
        "CREATE VIEW cmp_a.aliased AS SELECT cmp_a.id, cmp_a.name FROM cmp_a.items cmp_a \
         WHERE cmp_a.id > 0",
    );
    exec(&s, "CREATE SEQUENCE cmp_a.counter INCREMENT BY 5");
    exec(&s, "CREATE SEQUENCE cmp_b.counter");
    exec(&s, "CREATE SEQUENCE cmp_b.stale");
    compare_apply_recompare(&s, |rows| {
        assert_eq!(status_of(rows, "calc(x integer)"), Status::Different);
        assert_eq!(
            status_of(rows, "calc(x integer, y integer)"),
            Status::OnlySource
        );
        assert_eq!(status_of(rows, "scale(x numeric)"), Status::Different);
        assert_eq!(status_of(rows, "counter"), Status::Different);
        assert_eq!(status_of(rows, "aliased"), Status::OnlySource);
        let calc = rows.iter().find(|r| r.name == "calc(x integer)").unwrap();
        assert!(
            calc.script.iter().all(|s| !s.starts_with("DROP")),
            "a body change is replaced in place: {:?}",
            calc.script
        );
        let scale = rows.iter().find(|r| r.name == "scale(x numeric)").unwrap();
        assert!(
            scale.script[0].starts_with("DROP FUNCTION \"cmp_b\".\"scale\"(x integer)")
                || scale.script[0].starts_with("DROP FUNCTION cmp_b.scale(x integer)"),
            "the old signature is dropped: {:?}",
            scale.script
        );
        for (name, drop) in [
            ("ratio(x integer)", "FUNCTION"),
            (
                "split(x integer, OUT lo integer, OUT hi integer)",
                "FUNCTION",
            ),
            ("reset(IN x integer)", "FUNCTION"),
        ] {
            assert_eq!(status_of(rows, name), Status::Different, "{name}");
            let row = rows.iter().find(|r| r.name == name).unwrap();
            assert!(
                row.script[0].starts_with(&format!("DROP {drop}")),
                "{name}: a changed result is dropped first: {:?}",
                row.script
            );
        }
    });
    for schema in ["cmp_a", "cmp_b"] {
        try_exec(&s, &format!("DROP SCHEMA IF EXISTS {schema} CASCADE"));
    }
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn sqlserver_schema_compare_apply_recompare() {
    let parameters = |database: &str| {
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
    };
    let provider =
        || -> Arc<dyn DatabaseProvider> { Arc::new(gogosql_provider_sqlserver::SqlServerProvider) };
    let master = open(provider(), &parameters("master"));
    exec(&master, "IF DB_ID('it') IS NULL CREATE DATABASE it");
    master.close();
    let s = open(provider(), &parameters("it"));
    let cleanup = |s: &Session| {
        for schema in ["cmp_a", "cmp_b"] {
            for object in [
                "PROCEDURE touch",
                "FUNCTION calc",
                "VIEW named",
                "TABLE items",
                "VIEW stale",
                "VIEW aliased",
                "SEQUENCE stale",
                "SEQUENCE counter",
                "SEQUENCE ticket",
            ] {
                let (kind, name) = object.split_once(' ').unwrap();
                try_exec(s, &format!("DROP {kind} IF EXISTS {schema}.{name}"));
            }
            try_exec(s, &format!("DROP SCHEMA IF EXISTS {schema}"));
        }
    };
    cleanup(&s);
    exec(&s, "CREATE SCHEMA cmp_a");
    exec(&s, "CREATE SCHEMA cmp_b");
    exec(
        &s,
        "CREATE TABLE cmp_a.items (id int PRIMARY KEY, name nvarchar(50) NOT NULL, qty int)",
    );
    exec(
        &s,
        "CREATE VIEW cmp_a.named AS SELECT id, name FROM cmp_a.items",
    );
    exec(
        &s,
        "CREATE FUNCTION cmp_a.calc(@x int) RETURNS int AS\nBEGIN\n  DECLARE @y int;\n  \
         SET @y = @x * 2;\n  RETURN @y + 1;\nEND",
    );
    exec(
        &s,
        "CREATE PROCEDURE cmp_a.touch AS\nBEGIN\n  SET NOCOUNT ON;\n  \
         UPDATE cmp_a.items SET qty = 0 WHERE qty IS NULL;\n  SELECT COUNT(*) FROM cmp_a.items;\nEND",
    );
    exec(
        &s,
        "CREATE TABLE cmp_b.items (id int PRIMARY KEY, name nvarchar(50) NOT NULL)",
    );
    exec(
        &s,
        "CREATE FUNCTION cmp_b.calc(@x int) RETURNS int AS\nBEGIN\n  RETURN @x;\nEND",
    );
    exec(&s, "CREATE VIEW cmp_b.stale AS SELECT 1 AS one");
    exec(
        &s,
        "CREATE VIEW cmp_a.aliased AS SELECT cmp_a.id, cmp_a.name FROM cmp_a.items cmp_a \
         WHERE cmp_a.id > 0",
    );
    exec(
        &s,
        "CREATE SEQUENCE cmp_a.counter AS int START WITH 10 INCREMENT BY 5",
    );
    exec(
        &s,
        "CREATE SEQUENCE cmp_b.counter AS int START WITH 10 INCREMENT BY 1",
    );
    exec(&s, "CREATE SEQUENCE cmp_a.ticket AS bigint START WITH 1");
    compare_apply_recompare(&s, |rows| {
        assert_eq!(status_of(rows, "calc"), Status::Different);
        assert_eq!(status_of(rows, "counter"), Status::Different);
        assert_eq!(status_of(rows, "ticket"), Status::OnlySource);
        assert_eq!(status_of(rows, "aliased"), Status::OnlySource);
    });
    cleanup(&s);
}
