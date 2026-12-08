//! A table rebuild that fails part-way, run as the table designer's Apply runs it (through the
//! session, with `rollback_on_error`), against real database files: no transaction is left
//! open, the table is as it was, and SQLite's foreign keys are switched back on.

use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, DdlScript, ExecutionOptions, ExecutionRequest,
    IndexColumn, IndexDefinition, MetadataNode, MetadataNodeKind, NullTaskContext, TableDefinition,
};
use gogosql_data::{DatabaseProvider, Session};
use std::collections::BTreeMap;
use std::sync::Arc;

fn open(provider: Arc<dyn DatabaseProvider>, file: &std::path::Path) -> Arc<Session> {
    let descriptor = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "rebuild".into(),
        provider_id: provider.id(),
        parameters: BTreeMap::from([(
            "DataSource".to_string(),
            file.to_string_lossy().into_owned(),
        )]),
        environment: Default::default(),
        is_read_only: false,
    };
    let session = Arc::new(Session::new(provider, descriptor));
    session.open(&CancellationToken::none()).expect("open");
    session
}

fn run(session: &Session, sql: &str, rollback_on_error: bool) -> bool {
    let request = ExecutionRequest {
        statements: session.dialect().split(sql),
        repeats: Vec::new(),
        options: ExecutionOptions {
            rollback_on_error,
            ..Default::default()
        },
    };
    let mut failed = false;
    session
        .execute(
            &request,
            &NullTaskContext,
            &CancellationToken::none(),
            &mut |r| {
                if matches!(r, gogosql_abstractions::StatementResult::Error { .. }) {
                    failed = true;
                }
            },
        )
        .expect("execute");
    !failed
}

fn strings(session: &Session, sql: &str) -> Vec<String> {
    session
        .with_connection(|c| c.query_strings(sql, &[]))
        .unwrap_or_else(|e| panic!("{sql}\n=> {e}"))
}

fn table(session: &Session, name: &str) -> TableDefinition {
    let mut node = MetadataNode::new(name, name, MetadataNodeKind::Table);
    node.schema_name = Some("main".into());
    session
        .table_definition(&node)
        .expect("read")
        .expect("found")
}

fn apply(session: &Session, script: &DdlScript) -> bool {
    assert!(script.atomic, "a rebuild is atomic");
    run(session, &script.to_script(), script.atomic)
}

#[test]
fn sqlite_rebuild_with_a_failing_unique_index_rolls_back() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(
        gogosql_provider_sqlite::provider(),
        &dir.path().join("t.db"),
    );
    assert!(run(
        &s,
        "PRAGMA foreign_keys = ON;
         CREATE TABLE t (id INTEGER PRIMARY KEY, a INT CONSTRAINT ck_a CHECK (a > 0));
         INSERT INTO t (a) VALUES (1), (1);",
        false
    ));
    let original = table(&s, "t");
    let mut modified = original.clone();
    // A constraint change rebuilds; the new UNIQUE index meets the duplicate and fails.
    modified.constraints[0].expression = "a > -1".into();
    modified.indexes.push(IndexDefinition {
        included_columns: Vec::new(),
        owner: Default::default(),
        name: "ux_a".into(),
        original_name: None,
        is_unique: true,
        columns: vec![IndexColumn {
            name: "a".into(),
            is_descending: false,
            ..Default::default()
        }],
        ..Default::default()
    });
    let dialect = s.dialect();
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    assert!(!apply(&s, &script));
    assert!(!s.in_transaction());
    // A transaction can be opened again: none was left behind.
    assert!(run(&s, "BEGIN; ROLLBACK;", false));
    assert_eq!(strings(&s, "PRAGMA foreign_keys"), ["1"]);
    assert_eq!(strings(&s, "SELECT count(*) FROM t"), ["2"]);
    assert!(
        strings(
            &s,
            "SELECT name FROM sqlite_master WHERE name LIKE '%ggs_rebuild%' OR name = 'ux_a'"
        )
        .is_empty()
    );
}

#[test]
fn duckdb_rebuild_failing_part_way_rolls_back() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(
        gogosql_provider_duckdb::provider(),
        &dir.path().join("t.duckdb"),
    );
    assert!(run(
        &s,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, a INT CONSTRAINT ck_a CHECK (a > 0));
         INSERT INTO t VALUES (1, 1), (2, 5);",
        false
    ));
    let original = table(&s, "t");
    let mut modified = original.clone();
    // DuckDB rebuilds for a constraint change; row 1 breaks the new rule and the copy fails.
    modified.constraints[0].expression = "a > 2".into();
    let dialect = s.dialect();
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    assert!(!apply(&s, &script), "{}", script.to_script());
    assert!(!s.in_transaction());
    assert!(run(&s, "BEGIN; ROLLBACK;", false));
    assert_eq!(strings(&s, "SELECT count(*) FROM t"), ["2"]);
    assert!(
        strings(
            &s,
            "SELECT table_name FROM information_schema.tables WHERE table_name LIKE '%ggs_rebuild%'"
        )
        .is_empty()
    );
}

fn try_apply(session: &Session, script: &DdlScript) -> gogosql_abstractions::GgsResult<()> {
    let request = ExecutionRequest {
        statements: session.dialect().split(&script.to_script()),
        repeats: Vec::new(),
        options: ExecutionOptions {
            rollback_on_error: script.atomic,
            ..Default::default()
        },
    };
    session.execute(
        &request,
        &NullTaskContext,
        &CancellationToken::none(),
        &mut |_| {},
    )
}

/// With the user's own transaction open, a rebuild is refused before anything runs: its
/// rollback would end the user's work too. The user's transaction is untouched.
fn refused_with_a_user_transaction(provider: Arc<dyn DatabaseProvider>, file: &str) {
    let dir = tempfile::tempdir().unwrap();
    let s = open(provider, &dir.path().join(file));
    assert!(run(
        &s,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, a INT CONSTRAINT ck_a CHECK (a > 0));
         INSERT INTO t VALUES (1, 1);",
        false
    ));
    let original = table(&s, "t");
    let mut modified = original.clone();
    modified.constraints[0].expression = "a > -1".into();
    let dialect = s.dialect();
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    assert!(script.atomic);
    assert!(run(
        &s,
        "BEGIN TRANSACTION; INSERT INTO t VALUES (2, 2);",
        false
    ));
    assert!(s.in_transaction(), "the user's transaction is seen");
    let error = try_apply(&s, &script).expect_err("refused");
    let code = match &error {
        gogosql_abstractions::GgsError::Detailed(d) => d.code.clone(),
        _ => None,
    };
    assert_eq!(code.as_deref(), Some("GGS-SES-0010"), "{error}");
    // Still the user's: the pending row is there and their own rollback removes it.
    assert!(s.in_transaction());
    assert_eq!(strings(&s, "SELECT count(*) FROM t"), ["2"]);
    s.rollback().unwrap();
    assert_eq!(strings(&s, "SELECT count(*) FROM t"), ["1"]);
    // With nothing pending, the same script applies.
    try_apply(&s, &script).expect("applied");
}

#[test]
fn sqlite_rebuild_is_refused_inside_a_user_transaction() {
    refused_with_a_user_transaction(gogosql_provider_sqlite::provider(), "t.db");
}

#[test]
fn duckdb_rebuild_is_refused_inside_a_user_transaction() {
    refused_with_a_user_transaction(gogosql_provider_duckdb::provider(), "t.duckdb");
}
