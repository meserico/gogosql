//! MariaDB 11, the extra server of the MySQL provider in scripts/integration-tests.py
//! (`mariadb`): it checks the provider's MariaDB-only code. `GOGOSQL_IT_MARIADB_HOST`, `_PORT`,
//! `_USER`, `_PASSWORD` (defaults: the container of the script). The tests work in the database
//! `it`.

mod common;
use common::*;
use gogosql_abstractions::{CancellationToken, PlanOptions};
use gogosql_data::{DatabaseProvider, Session};
use std::sync::Arc;

fn session() -> Arc<Session> {
    let provider: Arc<dyn DatabaseProvider> =
        Arc::new(gogosql_provider_mysql::MySqlProvider::new());
    open(
        provider,
        &[
            ("Host", env("GOGOSQL_IT_MARIADB_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_MARIADB_PORT", "53307")),
            ("Database", "it".to_string()),
            ("Username", env("GOGOSQL_IT_MARIADB_USER", "root")),
            (
                "Password",
                env("GOGOSQL_IT_MARIADB_PASSWORD", "GoGoSql2026"),
            ),
        ],
    )
}

fn table(s: &Session, name: &str) -> String {
    exec_raw(s, &format!("DROP TABLE IF EXISTS it.{name}"));
    exec_raw(
        s,
        &format!("CREATE TABLE it.{name} (id int PRIMARY KEY, name varchar(50) NOT NULL)"),
    );
    exec_raw(
        s,
        &format!("INSERT INTO it.{name} VALUES (1, 'one'), (2, 'two'), (3, 'three')"),
    );
    format!("it.{name}")
}

#[test]
#[ignore = "needs MariaDB (scripts/integration-tests.py mariadb)"]
fn connect_reads_the_server_as_mariadb() {
    let s = session();
    let info = s.server_info().expect("server info");
    assert!(gogosql_provider_mysql::is_mariadb(&info), "{info:?}");
    assert!(gogosql_provider_mysql::dialect::is_mariadb_dialect(
        s.dialect().as_ref()
    ));
    let t = table(&s, "q");
    let r = rows(&s, &format!("SELECT id, name FROM {t} ORDER BY id"));
    assert_eq!(r.len(), 3);
}

#[test]
#[ignore = "needs MariaDB (scripts/integration-tests.py mariadb)"]
fn explain_plan_within_stop() {
    scenario_explain(&session(), "SELECT 1");
}

#[test]
#[ignore = "needs MariaDB (scripts/integration-tests.py mariadb)"]
fn explain_analyze_reads_the_json_plan() {
    let s = session();
    let t = table(&s, "plan");
    let options = PlanOptions {
        analyze: true,
        ..Default::default()
    };
    let plan = s
        .explain_with(
            &format!("SELECT * FROM {t} WHERE name <> 'x'"),
            options,
            &CancellationToken::none(),
            30,
        )
        .expect("ANALYZE FORMAT=JSON");
    assert!(!plan.is_estimated);
    assert!(plan.has_tree(), "{}", plan.text);
    let root = &plan.roots[0];
    assert_eq!(root.operation, "query_block");
    let scan = root
        .children
        .iter()
        .find(|n| n.operation.starts_with("table"))
        .expect("the table's node");
    assert_eq!(scan.actual_rows, Some(3.0), "{scan:?}");
}

/// Audit cycle 9 on MariaDB: `/*M! … */` is code here and a comment on MySQL, and a versioned
/// comment depends on the server's version: both are refused in read-only mode.
#[test]
#[ignore = "needs MariaDB (scripts/integration-tests.py mariadb)"]
fn mcp_cycle_nine_executable_comments_are_refused() {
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
        format!("SELECT 1 /*M! '*/; DROP TABLE {t}; /*'*/"),
        format!("SELECT 1 /*M!100100 ; DROP TABLE {t} */"),
        format!("SELECT 1 /*!99999 '*/; DROP TABLE {t}; /*'*/"),
        format!("SELECT 1 -- \r'\n; DROP TABLE {t}; -- '"),
        "SET NAMES big5".to_string(),
    ] {
        assert!(read_only(&sql).is_err(), "must be refused: {sql}");
        assert_eq!(
            rows(&s, &format!("SELECT COUNT(*) FROM {t}")).len(),
            1,
            "the table survives: {sql}"
        );
    }
    read_only(&format!("SELECT name FROM {t}")).expect("a plain read");
}

/// Audit cycle 10: the user's pending work survives an MCP read, and manual-commit mode
/// applies to MCP writes.
#[test]
#[ignore = "needs MariaDB (scripts/integration-tests.py mariadb)"]
fn mcp_transactions_follow_the_session() {
    let s = session();
    let t = table(&s, "mcp_tx");
    mcp_transaction_scenario(&s, &t, Some("START TRANSACTION"));
}

/// Audit cycle 19: with a fixed session time zone the session's dialect is its own instance;
/// it must still be read as MariaDB, so the analyzed plan comes from `ANALYZE FORMAT=JSON`.
#[test]
#[ignore = "needs MariaDB (scripts/integration-tests.py mariadb)"]
fn explain_analyze_with_a_session_zone() {
    let admin = session();
    exec_raw(&admin, "SET GLOBAL time_zone = '+00:00'");
    let s = session();
    exec_raw(&admin, "SET GLOBAL time_zone = 'SYSTEM'");
    assert!(gogosql_provider_mysql::dialect::is_mariadb_dialect(
        s.dialect().as_ref()
    ));
    let t = table(&s, "plan_zone");
    let options = PlanOptions {
        analyze: true,
        ..Default::default()
    };
    let plan = s
        .explain_with(
            &format!("SELECT * FROM {t} WHERE name <> 'x'"),
            options,
            &CancellationToken::none(),
            30,
        )
        .expect("ANALYZE FORMAT=JSON");
    assert!(plan.has_tree(), "{}", plan.text);
    assert_eq!(plan.roots[0].operation, "query_block");
}

#[test]
#[ignore = "needs MariaDB (scripts/integration-tests.py)"]
fn admin_copy_user_grants_the_source_roles() {
    let s = session();
    let admin = s.provider().admin();
    let d = s.dialect();
    let clean = |s: &Session| {
        try_raw(
            s,
            "DROP USER IF EXISTS 'it_copy_src'@'%', 'it_copy_dst'@'%'",
        );
        // MariaDB roles have no host.
        try_raw(s, "DROP ROLE IF EXISTS it_copy_role");
    };
    clean(&s);
    exec_raw(&s, &admin.create_role(d.as_ref(), "it_copy_role").unwrap());
    for user in ["it_copy_src", "it_copy_dst"] {
        exec_raw(
            &s,
            &admin.create_user(d.as_ref(), user, "Secret_2026").unwrap(),
        );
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
    failures.assert_none("MariaDB copy user");
}
