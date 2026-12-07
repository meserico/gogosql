//! The setup checks of the administration views that depend on the server (pg_stat_statements,
//! pgAgent, the PostgreSQL log, the Oracle alert log and catalogue role), against real servers:
//! what is missing is reported, the one-click fixes work when run by an account allowed to, and
//! the view opens once everything is in place.
//!
//! `scripts/integration-tests.py` runs them on its PostgreSQL and Oracle containers (area
//! `connect`; each test's name starts with `prerequisite_<engine>_`).
//! PostgreSQL: `GOGOSQL_IT_PREREQ_PG_PORT` (default 55432), superuser `postgres` with password
//! `GoGoSql2026`. Oracle: `GOGOSQL_IT_PREREQ_ORACLE_PORT` (default 51521), SYS/SYSTEM password
//! `GoGoSql2026`, service FREEPDB1 (gvenzl/oracle-free).

mod common;
use common::*;
use gogosql_data::admin::AdminView;
use gogosql_data::prerequisites::{RequirementStatus, ready};
use gogosql_data::{DatabaseProvider, Session};
use std::sync::Arc;

fn status(session: &Session, view: AdminView) -> Vec<RequirementStatus> {
    let p = session
        .provider()
        .admin()
        .view_prerequisites(view)
        .unwrap_or_else(|| panic!("{view:?} has prerequisites"));
    session
        .with_connection(|c| p.check(c))
        .unwrap_or_else(|e| panic!("check {view:?}: {e}"))
}

fn find<'a>(s: &'a [RequirementStatus], id: &str) -> &'a RequirementStatus {
    s.iter().find(|r| r.id == id).unwrap()
}

fn first_error(results: &[gogosql_abstractions::StatementResult]) -> Option<String> {
    results.iter().find_map(|r| match r {
        gogosql_abstractions::StatementResult::Error { .. } => Some(format!("{r:?}")),
        _ => None,
    })
}

fn run_fix(session: &Session, sql: &str) {
    let r = execute(session, sql);
    assert!(first_error(&r).is_none(), "{sql}: {:?}", first_error(&r));
}

fn pg(user: &str, password: &str) -> Arc<Session> {
    use gogosql_provider_postgresql as pg;
    let provider: Arc<dyn DatabaseProvider> = Arc::new(pg::PostgreSqlProvider::new());
    open(
        provider,
        &[
            (pg::HOST_PARAMETER, "127.0.0.1".to_string()),
            (
                pg::PORT_PARAMETER,
                env("GOGOSQL_IT_PREREQ_PG_PORT", "55432"),
            ),
            (pg::DATABASE_PARAMETER, "postgres".to_string()),
            (pg::USERNAME_PARAMETER, user.to_string()),
            (pg::PASSWORD_PARAMETER, password.to_string()),
        ],
    )
}

#[test]
#[ignore = "needs PostgreSQL (see the module comment)"]
fn prerequisite_postgresql_reports_and_fixes_its_setup() {
    let admin = pg("postgres", "GoGoSql2026");
    try_raw(&admin, "DROP EXTENSION IF EXISTS pg_stat_statements");
    try_raw(&admin, "DROP ROLE IF EXISTS ggs_low");
    exec_raw(&admin, "CREATE ROLE ggs_low LOGIN PASSWORD 'low'");

    // pg_stat_statements: shipped with the server, not created; the fix creates it.
    let s = status(&admin, AdminView::ExpensiveQueries);
    assert!(find(&s, "available").met, "{s:?}");
    let installed = find(&s, "installed");
    assert!(!installed.met);
    run_fix(&admin, &installed.run_sql);
    let s = status(&admin, AdminView::ExpensiveQueries);
    assert!(find(&s, "installed").met);
    assert!(
        find(&s, "read_all").met,
        "a superuser reads every statement"
    );
    let preload = find(&s, "preloaded");
    let view = admin
        .provider()
        .admin()
        .view_query(AdminView::ExpensiveQueries)
        .unwrap();
    if preload.met {
        // A server started with the library preloaded: the view opens and works.
        assert!(ready(&s));
        assert!(first_error(&execute(&admin, &view)).is_none());
    } else {
        // Without it the view cannot work; the restart is spelt out with the current value.
        assert!(!ready(&s));
        let manual = preload.manual.as_deref().unwrap();
        assert!(manual.contains("shared_preload_libraries = '"), "{manual}");
        assert!(manual.contains("pg_stat_statements"), "{manual}");
        assert!(first_error(&execute(&admin, &view)).is_some());
    }

    // A login without pg_read_all_stats: the grant, run by the superuser, fixes it.
    let low = pg("ggs_low", "low");
    let s = status(&low, AdminView::ExpensiveQueries);
    let read_all = find(&s, "read_all");
    assert!(!read_all.met && read_all.optional);
    assert_eq!(read_all.run_sql, "GRANT pg_read_all_stats TO ggs_low;");
    assert!(
        first_error(&execute(&low, &read_all.run_sql)).is_some(),
        "the login cannot grant itself the role"
    );
    run_fix(&admin, &read_all.run_sql);
    assert!(find(&status(&low, AdminView::ExpensiveQueries), "read_all").met);

    // The server log: the stock image has no logging collector (a restart) and the login no
    // right to read server files (a grant).
    let s = status(&low, AdminView::ServerLog);
    let read_files = find(&s, "read_files");
    assert!(!read_files.met);
    run_fix(&admin, &read_files.run_sql);
    let s = status(&low, AdminView::ServerLog);
    assert!(find(&s, "read_files").met);
    let collector = find(&s, "collector");
    if !collector.met {
        assert!(
            collector
                .manual
                .as_deref()
                .unwrap()
                .contains("logging_collector = on")
        );
    }

    // pgAgent is not in the stock image: what to install is spelt out.
    let s = status(&admin, AdminView::ScheduledJobs);
    let available = find(&s, "available");
    if !available.met {
        assert!(available.manual.as_deref().unwrap().contains("pgagent"));
        assert!(!ready(&s));
    }
    assert!(
        find(&s, "installed")
            .manual
            .as_deref()
            .unwrap()
            .contains("dbname=postgres")
    );

    low.close();
    try_raw(&admin, "DROP OWNED BY ggs_low");
    try_raw(&admin, "DROP ROLE ggs_low");
}

fn oracle(user: &str, role: Option<&str>) -> Arc<Session> {
    let provider: Arc<dyn DatabaseProvider> = Arc::new(gogosql_provider_oracle::OracleProvider);
    let mut parameters = vec![
        ("Host", "127.0.0.1".to_string()),
        ("Port", env("GOGOSQL_IT_PREREQ_ORACLE_PORT", "51521")),
        ("ConnectionType", "ServiceName".to_string()),
        ("ServiceName", "FREEPDB1".to_string()),
        ("Username", user.to_string()),
        ("Password", "GoGoSql2026".to_string()),
    ];
    if let Some(role) = role {
        parameters.push(("Role", role.to_string()));
    }
    open(provider, &parameters)
}

#[test]
#[ignore = "needs Oracle (see the module comment)"]
fn prerequisite_oracle_reports_and_fixes_the_catalogue_and_alert_log_grants() {
    let system = oracle("system", None);
    try_raw(&system, "DROP USER ggs_prereq CASCADE");
    exec_raw(
        &system,
        "CREATE USER ggs_prereq IDENTIFIED BY \"GoGoSql2026\"",
    );
    exec_raw(&system, "GRANT CREATE SESSION TO ggs_prereq");

    let user = oracle("ggs_prereq", None);
    let s = status(&user, AdminView::ServerVariables);
    let catalog = find(&s, "catalog");
    assert!(!catalog.met);
    assert_eq!(
        catalog.run_sql,
        "GRANT SELECT_CATALOG_ROLE TO \"GGS_PREREQ\""
    );
    let variables = user
        .provider()
        .admin()
        .view_query(AdminView::ServerVariables)
        .unwrap();
    assert!(first_error(&execute(&user, &variables)).is_some());
    // The fix, run by a DBA; the role is active from the next connection.
    run_fix(&system, &catalog.run_sql);
    user.close();
    let user = oracle("ggs_prereq", None);
    assert!(ready(&status(&user, AdminView::ServerVariables)));
    assert!(first_error(&execute(&user, &variables)).is_none());

    // The alert log needs a grant only SYS can give: SYSTEM is refused, SYSDBA succeeds.
    let s = status(&user, AdminView::ServerLog);
    let alert = find(&s, "alert");
    assert!(!alert.met);
    assert!(alert.manual.as_deref().unwrap().contains("AS SYSDBA"));
    assert!(first_error(&execute(&system, &alert.run_sql)).is_some());
    let sys = oracle("sys", Some("SYSDBA"));
    run_fix(&sys, &alert.run_sql);
    assert!(ready(&status(&user, AdminView::ServerLog)));
    let log = user
        .provider()
        .admin()
        .view_query(AdminView::ServerLog)
        .unwrap();
    assert!(first_error(&execute(&user, &log)).is_none());

    user.close();
    sys.close();
    try_raw(&system, "DROP USER ggs_prereq CASCADE");
}
