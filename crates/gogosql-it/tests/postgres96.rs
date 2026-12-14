//! PostgreSQL 9.6, the older server of scripts/integration-tests.py (`postgres96`): it checks
//! the provider's version-gated catalogue code (no `pg_sequence`, no identity or generated
//! columns). `GOGOSQL_IT_PG96_HOST`, `_PORT`, `_DATABASE`, `_USER`, `_PASSWORD` (defaults: the
//! container of the script).

mod common;
use common::*;
use gogosql_abstractions::{MetadataNode, MetadataNodeKind, ScriptKind};
use gogosql_data::{DatabaseProvider, Session};
use gogosql_provider_postgresql as pg;
use std::sync::Arc;

fn parameters() -> Vec<(&'static str, String)> {
    vec![
        (pg::HOST_PARAMETER, env("GOGOSQL_IT_PG96_HOST", "127.0.0.1")),
        (pg::PORT_PARAMETER, env("GOGOSQL_IT_PG96_PORT", "55496")),
        (
            pg::DATABASE_PARAMETER,
            env("GOGOSQL_IT_PG96_DATABASE", "postgres"),
        ),
        (
            pg::USERNAME_PARAMETER,
            env("GOGOSQL_IT_PG96_USER", "postgres"),
        ),
        (
            pg::PASSWORD_PARAMETER,
            env("GOGOSQL_IT_PG96_PASSWORD", "GoGoSql2026"),
        ),
        (pg::SSL_MODE_PARAMETER, "Disable".to_string()),
    ]
}

fn session() -> Arc<Session> {
    let provider: Arc<dyn DatabaseProvider> = Arc::new(pg::PostgreSqlProvider::new());
    open(provider, &parameters())
}

/// A fresh `it96.<name>` with a serial key and two more columns, rows 1..=3.
fn serial_table(s: &Session, name: &str) {
    exec_raw(s, "CREATE SCHEMA IF NOT EXISTS it96");
    exec_raw(s, &format!("DROP TABLE IF EXISTS it96.{name} CASCADE"));
    exec_raw(
        s,
        &format!(
            "CREATE TABLE it96.{name} (id serial PRIMARY KEY, name varchar(50) NOT NULL, \
             qty integer DEFAULT 0)"
        ),
    );
    exec_raw(
        s,
        &format!("INSERT INTO it96.{name} (name) VALUES ('one'), ('two'), ('three')"),
    );
}

fn open_it96(n: &MetadataNode) -> bool {
    n.name.eq_ignore_ascii_case("it96") || n.kind == MetadataNodeKind::Database
}

fn node(s: &Session, name: &str, kind: MetadataNodeKind) -> MetadataNode {
    s.invalidate(None);
    find(s, name, kind, &open_it96).unwrap_or_else(|| panic!("{name} ({kind:?}) not in the tree"))
}

fn script(s: &Session, n: &MetadataNode) -> String {
    s.script(n, ScriptKind::Create)
        .expect("script")
        .unwrap_or_else(|| panic!("no CREATE script for {}", n.id))
}

#[test]
#[ignore = "needs PostgreSQL 9.6 (scripts/integration-tests.py postgres96)"]
fn connect_and_query() {
    let s = session();
    let info = s.server_info().expect("server info");
    assert!(
        info.product_name.to_lowercase().contains("postgres"),
        "{info:?}"
    );
    assert!(info.server_version.starts_with("9.6"), "{info:?}");
    serial_table(&s, "q");
    let r = rows(&s, "SELECT id, name, qty FROM it96.q ORDER BY id");
    assert_eq!(r.len(), 3);
    assert_eq!(r[1][1].as_deref(), Some("two"));
    let rs = result_set(&s, "SELECT id, name FROM it96.q WHERE id = 3");
    assert_eq!(rs.rows.rows.len(), 1);
}

#[test]
#[ignore = "needs PostgreSQL 9.6 (scripts/integration-tests.py postgres96)"]
fn metadata_tree() {
    let s = session();
    serial_table(&s, "meta");
    exec_raw(
        &s,
        "CREATE OR REPLACE VIEW it96.meta_v AS SELECT id FROM it96.meta",
    );
    exec_raw(
        &s,
        "CREATE OR REPLACE FUNCTION it96.meta_f(a integer) RETURNS integer LANGUAGE sql \
         AS 'SELECT a + 1'",
    );
    exec_raw(&s, "CREATE SEQUENCE IF NOT EXISTS it96.meta_s");
    for (name, kind) in [
        ("meta", MetadataNodeKind::Table),
        ("meta_v", MetadataNodeKind::View),
        ("meta_f", MetadataNodeKind::Function),
        ("meta_s", MetadataNodeKind::Sequence),
    ] {
        node(&s, name, kind);
    }
    // The whole tree of the schema reads without an error on the old catalogue.
    assert!(!walk(&s, 4).is_empty());
    let f = node(&s, "meta_f", MetadataNodeKind::Function);
    assert!(s.routine_definition(&f).unwrap().is_some(), "{f:?}");
}

#[test]
#[ignore = "needs PostgreSQL 9.6 (scripts/integration-tests.py postgres96)"]
fn table_designer_reads_serial_column() {
    let s = session();
    serial_table(&s, "designer");
    let t = node(&s, "designer", MetadataNodeKind::Table);
    let def = s.table_definition(&t).unwrap().expect("a definition");
    assert_eq!(def.columns.len(), 3, "{def:?}");
    let id = &def.columns[0];
    assert_eq!(id.type_name, "serial", "{id:?}");
    assert!(id.is_primary_key && !id.is_nullable, "{id:?}");
    assert_eq!(id.default_expression, None, "{id:?}");
    assert_eq!(id.identity, None, "{id:?}");
    assert_eq!(id.computed_expression, None, "{id:?}");
    let qty = &def.columns[2];
    assert_eq!(qty.type_name, "integer", "{qty:?}");
    assert_eq!(qty.default_expression.as_deref(), Some("0"), "{qty:?}");
}

#[test]
#[ignore = "needs PostgreSQL 9.6 (scripts/integration-tests.py postgres96)"]
fn sequence_script_as_create_table_and_sequence() {
    let s = session();
    serial_table(&s, "scripted");
    exec_raw(&s, "DROP SEQUENCE IF EXISTS it96.scripted_s");
    exec_raw(
        &s,
        "CREATE SEQUENCE it96.scripted_s INCREMENT BY 5 MINVALUE 10 MAXVALUE 1000 \
         START WITH 20 CACHE 3 CYCLE",
    );
    // Moved on: the script keeps the declared start, not the value reached.
    exec_raw(
        &s,
        "SELECT nextval('it96.scripted_s'), nextval('it96.scripted_s')",
    );

    let seq = node(&s, "scripted_s", MetadataNodeKind::Sequence);
    let seq_script = script(&s, &seq);
    for part in [
        "INCREMENT BY 5",
        "MINVALUE 10",
        "MAXVALUE 1000",
        "START WITH 20",
        "CACHE 3",
        "CYCLE",
    ] {
        assert!(seq_script.contains(part), "{part} missing: {seq_script}");
    }
    assert!(!seq_script.contains(" AS "), "{seq_script}");

    let table = node(&s, "scripted", MetadataNodeKind::Table);
    let table_script = script(&s, &table);
    let lower = table_script.to_lowercase();
    assert!(lower.contains("create table"), "{table_script}");
    assert!(lower.contains("serial"), "{table_script}");
    assert!(!lower.contains("nextval"), "{table_script}");

    // Both scripts run back on the server they came from.
    exec_raw(&s, "DROP SEQUENCE it96.scripted_s");
    exec_raw(&s, "DROP TABLE it96.scripted CASCADE");
    exec_raw(&s, &seq_script);
    exec_raw(&s, &table_script);
    let r = rows(&s, "SELECT nextval('it96.scripted_s')");
    assert_eq!(r[0][0].as_deref(), Some("20"));
    exec_raw(&s, "INSERT INTO it96.scripted (name) VALUES ('again')");
    let r = rows(&s, "SELECT id FROM it96.scripted");
    assert_eq!(r[0][0].as_deref(), Some("1"));
}
