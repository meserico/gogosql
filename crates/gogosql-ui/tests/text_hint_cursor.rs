//! A hinted (`/*csv*/`) result read through a cursor: the writer reads the rows still behind
//! the cursor, closes it, and notes when rows are left out.

use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ExecutionOptions, ExecutionRequest, NullTaskContext,
    RowStore, StatementResult,
};
use gogosql_data::Session;
use gogosql_ui::results::text_formats::drain;
use std::collections::BTreeMap;
use std::sync::Arc;

fn open(file: &std::path::Path) -> Arc<Session> {
    let provider = gogosql_provider_sqlite::provider();
    let descriptor = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "hint".into(),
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

fn run(session: &Session, sql: &str, max_rows: usize) -> Vec<StatementResult> {
    let request = ExecutionRequest {
        statements: session.dialect().split(sql),
        repeats: Vec::new(),
        options: ExecutionOptions {
            max_rows,
            keep_cursor: true,
            ..Default::default()
        },
    };
    let mut out = Vec::new();
    session
        .execute(
            &request,
            &NullTaskContext,
            &CancellationToken::none(),
            &mut |r| out.push(r),
        )
        .expect("run");
    out
}

#[test]
fn the_rows_behind_the_cursor_are_written_and_the_cursor_closed() {
    let dir = tempfile::tempdir().unwrap();
    let session = open(&dir.path().join("h.db"));
    run(
        &session,
        "CREATE TABLE t(n INTEGER); WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c WHERE x < 30) INSERT INTO t SELECT x FROM c;",
        0,
    );
    let set = run(&session, "SELECT n FROM t ORDER BY n", 10)
        .into_iter()
        .find_map(|r| match r {
            StatementResult::ResultSet(s) => Some(s),
            _ => None,
        })
        .expect("rows");
    assert_eq!(set.rows.rows.len(), 10);
    assert!(set.rows.is_truncated);
    let (all, truncated) = drain(&set.rows, Some(&session), &CancellationToken::none());
    match set.rows.cursor {
        Some(cursor) => {
            assert_eq!(all.expect("rows added").len(), 30);
            assert_eq!(truncated, None);
            assert!(!session.has_cursor(cursor), "the cursor is closed");
        }
        // No cursor: nothing can be read, and the text says the rows are cut.
        None => assert_eq!((all.is_none(), truncated), (true, Some(10))),
    }
}

#[test]
fn a_cut_result_without_a_cursor_is_noted() {
    let store = RowStore {
        rows: vec![vec![gogosql_abstractions::Value::Int(1)]],
        is_truncated: true,
        cursor: None,
    };
    let (all, truncated) = drain(&store, None, &CancellationToken::none());
    assert!(all.is_none());
    assert_eq!(truncated, Some(1));
}
