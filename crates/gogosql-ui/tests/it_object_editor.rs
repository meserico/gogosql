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
    let parts = view_statement::try_parse("CREATE VIEW orders AS SELECT 1 AS n").expect("parsed");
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
