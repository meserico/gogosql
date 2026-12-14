//! The view editor against a real PostgreSQL server (the container of
//! scripts/integration-tests.py, the `GOGOSQL_IT_*` variables of crates/gogosql-it): a view
//! renamed only in case is a rename there (PostgreSQL keeps quoted names exactly), so the script
//! the editor writes creates the new view and drops the old one, and the catalogue then holds
//! the new name only.

use gogosql_abstractions::{CancellationToken, ConnectionDescriptor};
use gogosql_data::{DatabaseProvider, Session};
use gogosql_sql::view_statement;
use gogosql_ui::documents::object_editor::view_save_script;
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

/// The names of the views of `schema`, as the catalogue stores them.
fn views(session: &Session, schema: &str) -> Vec<String> {
    let sql = format!(
        "SELECT table_name FROM information_schema.views WHERE table_schema = '{schema}' ORDER BY 1"
    );
    session
        .with_connection(|c| c.query_strings(&sql, &[]))
        .unwrap_or_else(|e| panic!("{sql}\n=> {e}"))
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn postgres_view_editor_case_only_rename() {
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
    exec(&s, "DROP SCHEMA IF EXISTS view_case CASCADE");
    exec(&s, "CREATE SCHEMA view_case");
    exec(&s, "CREATE VIEW view_case.orders AS SELECT 1 AS n");
    let dialect = s.dialect();
    let parts =
        view_statement::try_parse("CREATE VIEW orders AS SELECT 1 AS n", None).expect("parsed");
    let script = view_save_script(
        dialect.as_ref(),
        Some(&parts),
        Some("view_case"),
        "orders",
        "Orders",
        "SELECT 2 AS n",
    );
    eprintln!("script: {script}");
    for statement in dialect.split(&script) {
        exec(&s, &statement.text);
    }
    assert_eq!(views(&s, "view_case"), ["Orders"]);
    exec(&s, "SELECT n FROM view_case.\"Orders\"");
    exec(&s, "DROP SCHEMA view_case CASCADE");
}

fn query(session: &Session, sql: &str) -> Vec<String> {
    session
        .with_connection(|c| c.query_strings(sql, &[]))
        .unwrap_or_else(|e| panic!("{sql}\n=> {e}"))
}

fn run_script(session: &Session, script: &str) {
    for statement in session.dialect().split(script) {
        exec(session, &statement.text);
    }
}

/// SQL Server keeps a view's text as written: a header comment above it and `WITH
/// SCHEMABINDING` between the name and AS. The editor reads both, saves in place (CREATE OR
/// ALTER) keeping them, and renames.
#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn sqlserver_view_editor_schemabinding_and_leading_comment() {
    let s = open(
        Arc::new(gogosql_provider_sqlserver::SqlServerProvider),
        &[
            ("Host", env("GOGOSQL_IT_MSSQL_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_MSSQL_PORT", "51433")),
            ("Database", "master".to_string()),
            ("Authentication", "SqlPassword".to_string()),
            ("Username", env("GOGOSQL_IT_MSSQL_USER", "sa")),
            (
                "Password",
                env("GOGOSQL_IT_MSSQL_PASSWORD", "GoGoSql_2026!"),
            ),
            ("Encrypt", "True".to_string()),
            ("TrustServerCertificate", "True".to_string()),
        ],
    );
    let cleanup = |s: &Session| {
        for sql in [
            "DROP VIEW IF EXISTS ggs_view_it.v",
            "DROP VIEW IF EXISTS ggs_view_it.v2",
            "DROP TABLE IF EXISTS ggs_view_it.t",
            "DROP SCHEMA IF EXISTS ggs_view_it",
        ] {
            exec(s, sql);
        }
    };
    cleanup(&s);
    exec(&s, "CREATE SCHEMA ggs_view_it");
    exec(&s, "CREATE TABLE ggs_view_it.t (a int)");
    exec(
        &s,
        "-- =====\n-- Author: it\n-- CREATE VIEW old AS x\nCREATE VIEW ggs_view_it.v WITH SCHEMABINDING AS SELECT a FROM ggs_view_it.t",
    );
    let definition = query(&s, "SELECT OBJECT_DEFINITION(OBJECT_ID('ggs_view_it.v'))").remove(0);
    let dialect = s.dialect();
    let parts = view_statement::try_parse(&definition, Some(dialect.splitter_options()))
        .expect("a stored view with a comment and options is read");
    assert_eq!(parts.options.as_deref(), Some("WITH SCHEMABINDING"));

    // Saved in place: the view keeps its binding and its comment.
    let script = view_save_script(
        dialect.as_ref(),
        Some(&parts),
        Some("ggs_view_it"),
        "v",
        "v",
        "SELECT a FROM ggs_view_it.t WHERE a > 0",
    );
    eprintln!("script: {script}");
    run_script(&s, &script);
    let stored = query(&s, "SELECT OBJECT_DEFINITION(OBJECT_ID('ggs_view_it.v'))").remove(0);
    assert!(stored.contains("SCHEMABINDING"), "{stored}");
    assert!(stored.contains("-- Author: it"), "{stored}");
    assert!(stored.contains("a > 0"), "{stored}");

    // Renamed: the new view is created, the old one dropped.
    let script = view_save_script(
        dialect.as_ref(),
        Some(&parts),
        Some("ggs_view_it"),
        "v",
        "v2",
        "SELECT a FROM ggs_view_it.t",
    );
    run_script(&s, &script);
    assert_eq!(
        query(
            &s,
            "SELECT name FROM sys.views WHERE schema_id = SCHEMA_ID('ggs_view_it') ORDER BY name"
        ),
        ["v2"]
    );
    cleanup(&s);
}

/// PostgreSQL view options (`WITH (security_barrier)`) and a leading comment survive a save.
#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn postgres_view_editor_keeps_view_options() {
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
    exec(&s, "DROP SCHEMA IF EXISTS view_opts CASCADE");
    exec(&s, "CREATE SCHEMA view_opts");
    exec(&s, "CREATE VIEW view_opts.v AS SELECT 1 AS n");
    let dialect = s.dialect();
    let parts = view_statement::try_parse(
        "-- kept\nCREATE VIEW v WITH (security_barrier = true) AS SELECT 1 AS n",
        Some(dialect.splitter_options()),
    )
    .expect("parsed");
    let script = view_save_script(
        dialect.as_ref(),
        Some(&parts),
        Some("view_opts"),
        "v",
        "v",
        "SELECT 2 AS n",
    );
    eprintln!("script: {script}");
    run_script(&s, &script);
    assert_eq!(
        query(
            &s,
            "SELECT array_to_string(reloptions, ',') FROM pg_class WHERE oid = 'view_opts.v'::regclass"
        ),
        ["security_barrier=true"]
    );
    assert_eq!(query(&s, "SELECT n::text FROM view_opts.v"), ["2"]);
    exec(&s, "DROP SCHEMA view_opts CASCADE");
}

/// A MySQL routine body whose `#` comment holds another header is saved in place: never read
/// as a rename, so nothing is dropped.
#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn mysql_routine_editor_hash_comment_is_not_a_rename() {
    let s = open(
        gogosql_provider_mysql::provider(),
        &[
            ("Host", env("GOGOSQL_IT_MYSQL_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_MYSQL_PORT", "53306")),
            ("Database", "mysql".to_string()),
            ("Username", env("GOGOSQL_IT_MYSQL_USER", "root")),
            ("Password", env("GOGOSQL_IT_MYSQL_PASSWORD", "GoGoSql2026")),
        ],
    );
    exec(&s, "DROP DATABASE IF EXISTS ggs_routine_it");
    exec(&s, "CREATE DATABASE ggs_routine_it");
    exec(&s, "CREATE PROCEDURE ggs_routine_it.p() SELECT 1");
    exec(&s, "CREATE PROCEDURE ggs_routine_it.old_p() SELECT 0");
    let routine = gogosql_abstractions::RoutineDefinition {
        name: "p".into(),
        schema_name: Some("ggs_routine_it".into()),
        is_function: false,
        return_type_name: None,
        parameters: Vec::new(),
    };
    let body = "# was CREATE PROCEDURE old_p\nCREATE PROCEDURE ggs_routine_it.p() SELECT 2";
    let script = s.dialect().write_routine_replace(&routine, body);
    eprintln!("script: {script}");
    assert!(
        !script.contains("DROP PROCEDURE ggs_routine_it.old_p"),
        "{script}"
    );
    run_script(&s, &script);
    assert_eq!(
        query(
            &s,
            "SELECT routine_name FROM information_schema.routines WHERE routine_schema = 'ggs_routine_it' ORDER BY 1"
        ),
        ["old_p", "p"]
    );
    exec(&s, "DROP DATABASE ggs_routine_it");
}
