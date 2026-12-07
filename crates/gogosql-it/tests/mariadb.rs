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
