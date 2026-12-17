//! Session tests over the in-memory fake driver.
use gogosql_abstractions::Value;

use super::*;
use crate::testing::{FakeProvider, descriptor, people_rows};
use gogosql_abstractions::{
    ExecutionOptions, MetadataNodeKind, NullTaskContext, ResultEditability,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

fn statement(index: usize, text: &str, kind: StatementKind) -> StatementInfo {
    StatementInfo {
        index,
        text: text.into(),
        start_offset: index * 100,
        length: text.len(),
        start_line: 1,
        kind,
    }
}

fn request(statements: Vec<StatementInfo>) -> ExecutionRequest {
    ExecutionRequest::new(statements, ExecutionOptions::default())
}

fn open(provider: &Arc<FakeProvider>, read_only: bool) -> Session {
    let s = Session::new(provider.clone(), descriptor(read_only));
    s.open(&CancellationToken::none()).unwrap();
    s
}

fn exec(session: &Session, req: &ExecutionRequest) {
    run(session, req).0.unwrap();
}

fn run(session: &Session, req: &ExecutionRequest) -> (GgsResult<()>, Vec<StatementResult>) {
    let mut results = Vec::new();
    let outcome = session.execute(
        req,
        &NullTaskContext,
        &CancellationToken::none(),
        &mut |r| results.push(r),
    );
    (outcome, results)
}

#[test]
fn open_reads_the_server_and_moves_through_the_states() {
    let provider = FakeProvider::new();
    let s = Session::new(provider.clone(), descriptor(false));
    let states = Arc::new(Mutex::new(Vec::new()));
    let seen = states.clone();
    s.subscribe_state(Box::new(move |_, now| seen.lock().push(now)));
    assert_eq!(s.state(), SessionState::Disconnected);
    s.open(&CancellationToken::none()).unwrap();
    assert_eq!(s.server_info().unwrap().product_name, "Fake");
    s.close();
    assert_eq!(
        *states.lock(),
        vec![
            SessionState::Connecting,
            SessionState::Open,
            SessionState::Disconnected
        ]
    );
    // The session stays usable for a later open.
    s.open(&CancellationToken::none()).unwrap();
    assert!(s.is_open());
}

#[test]
fn a_failed_open_leaves_the_session_broken() {
    let provider = FakeProvider::new();
    provider.fail_connect.store(true, Ordering::SeqCst);
    let s = Session::new(provider.clone(), descriptor(false));
    assert!(s.open(&CancellationToken::none()).is_err());
    assert_eq!(s.state(), SessionState::Broken);
    assert!(s.with_connection(|_| Ok(())).is_err());
}

#[test]
fn results_are_mapped_per_statement() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let (outcome, results) = run(
        &s,
        &request(vec![
            statement(0, "SELECT id, name FROM people", StatementKind::Query),
            statement(
                1,
                "UPDATE people SET name = 'x'",
                StatementKind::DataModification,
            ),
            statement(2, "CREATE TABLE t (x INT)", StatementKind::SchemaChange),
        ]),
    );
    outcome.unwrap();
    assert_eq!(results.len(), 3);
    let StatementResult::ResultSet(rs) = &results[0] else {
        panic!("expected rows")
    };
    assert_eq!(rs.columns.len(), 2);
    assert_eq!(rs.rows.rows.len(), 1);
    assert_eq!(rs.identity.reason, ResultEditability::Editable);
    assert!(matches!(
        results[1],
        StatementResult::AffectedRows {
            affected_rows: 1,
            ..
        }
    ));
    assert!(matches!(results[2], StatementResult::SchemaChange { .. }));
}

#[test]
fn messages_follow_the_outcome() {
    let provider = FakeProvider::new();
    provider
        .server
        .respond(|_, _| Ok((vec![DriverResult::Affected(-1)], vec!["hello".into()])));
    let s = open(&provider, false);
    let (_, results) = run(
        &s,
        &request(vec![statement(0, "PRINT 'hello'", StatementKind::Other)]),
    );
    assert!(matches!(
        results[0],
        StatementResult::AffectedRows {
            affected_rows: 0,
            ..
        }
    ));
    let StatementResult::Messages { messages, .. } = &results[1] else {
        panic!("expected messages")
    };
    assert_eq!(messages, &vec!["hello".to_string()]);
}

#[test]
fn a_failure_is_translated_and_stops_the_batch() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let (outcome, results) = run(
        &s,
        &request(vec![
            statement(0, "SELECT 1", StatementKind::Query),
            statement(1, "SELECT FAIL", StatementKind::Query),
            statement(2, "SELECT 3", StatementKind::Query),
        ]),
    );
    outcome.unwrap();
    assert_eq!(results.len(), 2);
    let StatementResult::Error { error, .. } = &results[1] else {
        panic!("expected an error")
    };
    assert_eq!(error.message_key, "Error_DatabaseFailure");
    assert_eq!(error.code.as_deref(), Some("GGS-DB-0001"));
    assert_eq!(error.statement_text.as_deref(), Some("SELECT FAIL"));
    // The engine's position (2) inside the statement, made absolute (statement starts at 100).
    assert_eq!(error.statement_offset, Some(102));
}

#[test]
fn without_stop_on_error_the_batch_goes_on() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let mut req = request(vec![
        statement(0, "SELECT FAIL", StatementKind::Query),
        statement(1, "SELECT 3", StatementKind::Query),
    ]);
    req.options.stop_on_error = false;
    let (_, results) = run(&s, &req);
    assert_eq!(results.len(), 2);
    assert!(results[0].is_error());
    assert!(!results[1].is_error());
}

#[test]
fn a_read_only_connection_refuses_writes_before_the_engine_sees_them() {
    let provider = FakeProvider::new();
    let s = open(&provider, true);
    for sql in [
        "DELETE FROM t",
        "UPDATE t SET v = 'b'",
        "INSERT INTO t VALUES (2, 'b')",
        "DROP TABLE t",
    ] {
        let kind = gogosql_sql::classifier::classify(sql, None);
        let (_, results) = run(&s, &request(vec![statement(0, sql, kind)]));
        let StatementResult::Error { error, elapsed, .. } = &results[0] else {
            panic!("{sql} was not refused")
        };
        assert_eq!(error.message_key, "Error_ReadOnlyConnection");
        assert_eq!(error.code.as_deref(), Some("GGS-RO-0001"));
        assert_eq!(
            error.remediation_keys,
            vec!["Remediation_UseWritableConnection".to_string()]
        );
        assert_eq!(*elapsed, Duration::ZERO);
    }
    assert!(provider.server.log().is_empty());

    let (_, results) = run(
        &s,
        &request(vec![statement(0, "SELECT * FROM t", StatementKind::Query)]),
    );
    let StatementResult::ResultSet(rs) = &results[0] else {
        panic!("a query must run")
    };
    assert_eq!(rs.identity.reason, ResultEditability::ReadOnlyConnection);
}

#[test]
fn the_gate_serialises_commands_from_several_threads() {
    let provider = FakeProvider::new();
    let running = Arc::new(AtomicUsize::new(0));
    let overlap = Arc::new(AtomicUsize::new(0));
    {
        let (running, overlap) = (running.clone(), overlap.clone());
        provider.server.respond(move |_, _| {
            if running.fetch_add(1, Ordering::SeqCst) > 0 {
                overlap.fetch_add(1, Ordering::SeqCst);
            }
            thread::sleep(Duration::from_millis(5));
            running.fetch_sub(1, Ordering::SeqCst);
            Ok((vec![DriverResult::Affected(1)], vec![]))
        });
    }
    let s = Arc::new(open(&provider, false));
    let handles: Vec<_> = (0..4)
        .map(|i| {
            let s = s.clone();
            thread::spawn(move || {
                for _ in 0..5 {
                    if i % 2 == 0 {
                        let (outcome, _) = run(
                            &s,
                            &request(vec![statement(
                                0,
                                "UPDATE x SET y = 1",
                                StatementKind::DataModification,
                            )]),
                        );
                        outcome.unwrap();
                    } else {
                        s.with_connection(|c| c.execute("UPDATE z SET y = 1", &[]))
                            .unwrap();
                    }
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(overlap.load(Ordering::SeqCst), 0);
    assert_eq!(provider.server.log().len(), 20);
}

#[test]
fn cancelling_interrupts_the_driver_and_ends_with_cancelled() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let cancel = CancellationToken::new();
    {
        let cancel = cancel.clone();
        provider.server.respond(move |_, _| {
            // The user presses Stop while the statement runs.
            cancel.cancel();
            Err(GgsError::database(
                "canceling statement due to user request",
            ))
        });
    }
    let mut results = Vec::new();
    let outcome = s.execute(
        &request(vec![statement(
            0,
            "SELECT pg_sleep(10)",
            StatementKind::Query,
        )]),
        &NullTaskContext,
        &cancel,
        &mut |r| results.push(r),
    );
    assert!(outcome.unwrap_err().is_cancelled());
    assert!(results.is_empty());
    assert_eq!(provider.server.cancelled.load(Ordering::SeqCst), 1);
    assert!(s.is_open());
}

#[test]
fn a_dead_connection_breaks_the_session() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    provider.server.alive.store(false, Ordering::SeqCst);
    let (_, results) = run(&s, &{
        let mut r = request(vec![
            statement(0, "SELECT 1", StatementKind::Query),
            statement(1, "SELECT 2", StatementKind::Query),
        ]);
        r.options.stop_on_error = false;
        r
    });
    assert_eq!(results.len(), 1);
    assert!(results[0].is_error());
    assert_eq!(s.state(), SessionState::Broken);
}

#[test]
fn a_lost_connection_is_reopened_on_the_next_use() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    provider.server.alive.store(false, Ordering::SeqCst);
    let _ = run(
        &s,
        &request(vec![statement(0, "SELECT 1", StatementKind::Query)]),
    );
    assert_eq!(s.state(), SessionState::Broken);
    provider.server.alive.store(true, Ordering::SeqCst);
    let connects = provider.server.connects.load(Ordering::SeqCst);
    exec(
        &s,
        &request(vec![statement(0, "SELECT 2", StatementKind::Query)]),
    );
    assert_eq!(s.state(), SessionState::Open);
    assert_eq!(
        provider.server.connects.load(Ordering::SeqCst),
        connects + 1
    );
    assert!(s.take_reconnected());
    assert!(!s.take_reconnected());
}

#[test]
fn an_abandoned_connection_is_dropped_even_when_cancelled_and_reopened() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    provider.server.abandoned.store(true, Ordering::SeqCst);
    let outcome: GgsResult<()> = s.with_connection(|_| Err(GgsError::Cancelled));
    assert!(outcome.unwrap_err().is_cancelled());
    assert_eq!(s.state(), SessionState::Broken);
    provider.server.abandoned.store(false, Ordering::SeqCst);
    let connects = provider.server.connects.load(Ordering::SeqCst);
    s.with_connection(|_| Ok(())).unwrap();
    assert_eq!(s.state(), SessionState::Open);
    assert_eq!(
        provider.server.connects.load(Ordering::SeqCst),
        connects + 1
    );
}

#[test]
fn a_lost_transaction_is_reported_once_before_reopening() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    s.set_auto_commit(false).unwrap();
    exec(
        &s,
        &request(vec![statement(
            0,
            "UPDATE t SET a = 1",
            StatementKind::DataModification,
        )]),
    );
    assert!(s.has_pending_transaction());
    provider.server.alive.store(false, Ordering::SeqCst);
    let _ = run(
        &s,
        &request(vec![statement(0, "SELECT 1", StatementKind::Query)]),
    );
    assert_eq!(s.state(), SessionState::Broken);
    provider.server.alive.store(true, Ordering::SeqCst);
    let (outcome, _) = run(
        &s,
        &request(vec![statement(0, "SELECT 2", StatementKind::Query)]),
    );
    let error = outcome.unwrap_err();
    assert!(error.is_connection_lost(), "{error:?}");
    assert_eq!(s.state(), SessionState::Broken);
    exec(
        &s,
        &request(vec![statement(0, "SELECT 3", StatementKind::Query)]),
    );
    assert_eq!(s.state(), SessionState::Open);
}

#[test]
fn max_rows_and_truncation_reach_the_result() {
    let provider = FakeProvider::new();
    provider.server.respond(|_, _| {
        Ok((
            vec![people_rows(vec![vec![Value::Int(1), Value::Null]], true)],
            vec![],
        ))
    });
    let s = open(&provider, false);
    let mut req = request(vec![statement(
        0,
        "SELECT * FROM people",
        StatementKind::Query,
    )]);
    req.options.max_rows = 1;
    req.options.command_timeout_seconds = 7;
    let (_, results) = run(&s, &req);
    let StatementResult::ResultSet(rs) = &results[0] else {
        panic!()
    };
    assert!(rs.rows.is_truncated);
    let options = provider.server.last_options.lock().clone().unwrap();
    assert_eq!(options.max_rows, 1);
    assert_eq!(options.timeout_seconds, 7);
    assert!(!options.in_transaction);
}

#[test]
fn inside_an_explicit_transaction_the_driver_is_told_so() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let (_, _) = run(
        &s,
        &request(vec![
            statement(0, "BEGIN", StatementKind::TransactionControl),
            statement(1, "SELECT * FROM people", StatementKind::Query),
        ]),
    );
    assert!(
        provider
            .server
            .last_options
            .lock()
            .clone()
            .unwrap()
            .in_transaction
    );
    assert!(s.has_pending_transaction());
    exec(
        &s,
        &request(vec![statement(
            0,
            "COMMIT",
            StatementKind::TransactionControl,
        )]),
    );
    assert!(!s.has_pending_transaction());
}

#[test]
fn manual_commit_begins_before_the_first_write_and_leaves_it_open() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    assert!(s.auto_commit());
    s.set_auto_commit(false).unwrap();
    assert!(!s.auto_commit());

    exec(
        &s,
        &request(vec![statement(0, "SELECT 1", StatementKind::Query)]),
    );
    assert!(!s.has_pending_transaction());

    exec(
        &s,
        &request(vec![
            statement(
                0,
                "UPDATE people SET name = 'a'",
                StatementKind::DataModification,
            ),
            statement(
                1,
                "UPDATE people SET name = 'b'",
                StatementKind::DataModification,
            ),
        ]),
    );
    assert!(s.has_pending_transaction());
    let log = provider.server.log();
    assert_eq!(log.iter().filter(|l| *l == "BEGIN").count(), 1);
    assert_eq!(log[1], "BEGIN");

    s.rollback().unwrap();
    assert!(!s.has_pending_transaction());
    assert_eq!(
        provider.server.log().last().map(String::as_str),
        Some("ROLLBACK")
    );

    exec(
        &s,
        &request(vec![statement(
            0,
            "DELETE FROM people",
            StatementKind::DataModification,
        )]),
    );
    s.set_auto_commit(true).unwrap();
    // Turning auto-commit back on commits what was pending.
    assert_eq!(
        provider.server.log().last().map(String::as_str),
        Some("COMMIT")
    );
    assert!(!s.has_pending_transaction());
}

#[test]
fn closing_with_a_pending_transaction_rolls_it_back() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    s.set_auto_commit(false).unwrap();
    exec(
        &s,
        &request(vec![statement(
            0,
            "DELETE FROM people",
            StatementKind::DataModification,
        )]),
    );
    s.close();
    assert_eq!(
        provider.server.log().last().map(String::as_str),
        Some("ROLLBACK")
    );
}

#[test]
fn manual_commit_is_refused_without_transactions() {
    let provider = Arc::new(FakeProvider {
        server: crate::testing::FakeServer::new(),
        catalog: FakeProvider::new().catalog.clone(),
        capabilities: ProviderCapabilities::empty(),
        fail_connect: Default::default(),
        explains: Default::default(),
        per_connection: Default::default(),
        lists_databases: Default::default(),
        id: "fake",
    });
    let s = open(&provider, false);
    assert!(s.set_auto_commit(false).is_err());
}

#[test]
fn metadata_is_cached_and_invalidated_by_subtree() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let loads = || provider.catalog.loads.load(Ordering::SeqCst);

    let roots = s.roots().unwrap();
    let schema = &roots[0];
    let folders = s.children(schema).unwrap();
    let tables = s.children(&folders[0]).unwrap();
    assert_eq!(tables.len(), 2);
    assert_eq!(loads(), 3);

    s.roots().unwrap();
    s.children(schema).unwrap();
    s.children(&folders[0]).unwrap();
    assert_eq!(loads(), 3);

    // Invalidating the schema drops the schema's children and every descendant's.
    s.invalidate(Some(schema));
    s.roots().unwrap();
    assert_eq!(loads(), 3);
    s.children(&folders[0]).unwrap();
    assert_eq!(loads(), 4);
    s.children(schema).unwrap();
    assert_eq!(loads(), 5);

    // A sibling whose id merely starts with the same text is not a descendant.
    let mut sibling = schema.clone();
    sibling.id = "schema:mai".into();
    s.invalidate(Some(&sibling));
    s.children(schema).unwrap();
    assert_eq!(loads(), 5);

    s.invalidate(None);
    s.roots().unwrap();
    assert_eq!(loads(), 6);
}

#[test]
fn scripts_follow_the_dialect() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let mut node = MetadataNode::new(
        "schema:main/tables/people",
        "people",
        MetadataNodeKind::Table,
    );
    node.qualified_name = Some("\"main\".\"people\"".into());
    assert_eq!(
        s.script(&node, ScriptKind::Drop).unwrap().unwrap(),
        "DROP TABLE \"main\".\"people\";"
    );
    assert_eq!(
        s.script(&node, ScriptKind::SelectRows).unwrap().unwrap(),
        "SELECT *\nFROM \"main\".\"people\"\nLIMIT 200;"
    );
    assert!(
        s.script(&node, ScriptKind::Create)
            .unwrap()
            .unwrap()
            .starts_with("CREATE TABLE")
    );
    let column = MetadataNode::new("x/col:a", "a", MetadataNodeKind::Column);
    assert!(!s.can_script(&column, ScriptKind::Drop));
    assert_eq!(s.script(&column, ScriptKind::Drop).unwrap(), None);
    assert!(!s.can_explain());
    assert!(
        s.explain("SELECT 1", &CancellationToken::none(), 0)
            .is_err()
    );
}

#[test]
fn activity_and_kill() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let (columns, rows) = s.activity().unwrap().unwrap();
    assert_eq!(columns.len(), 2);
    assert_eq!(rows.len(), 1);
    s.kill_session("42").unwrap();
    assert_eq!(
        provider.server.log().last().map(String::as_str),
        Some("KILL 42")
    );

    let read_only = open(&provider, true);
    assert!(read_only.kill_session("42").is_err());
}

#[test]
fn a_private_connection_is_a_new_connection() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let _private = s
        .open_private_connection(&CancellationToken::none())
        .unwrap();
    assert_eq!(provider.server.connects.load(Ordering::SeqCst), 2);
}

#[test]
fn result_sets_read_before_a_failure_are_kept() {
    let provider = FakeProvider::new();
    provider
        .server
        .partial_then_fail
        .store(true, Ordering::SeqCst);
    let s = open(&provider, false);
    let (outcome, results) = run(
        &s,
        &request(vec![statement(
            0,
            "SELECT 1; SELECT 1/0",
            StatementKind::Query,
        )]),
    );
    outcome.unwrap();
    assert_eq!(results.len(), 3);
    assert!(matches!(results[0], StatementResult::ResultSet(_)));
    assert!(
        matches!(&results[1], StatementResult::Messages { messages, .. } if messages == &vec!["partial".to_string()])
    );
    let StatementResult::Error { error, .. } = &results[2] else {
        panic!("the error comes last")
    };
    assert_eq!(
        error.message_arguments,
        vec!["division by zero".to_string()]
    );
}

#[test]
fn transaction_effects_follow_the_statement() {
    use super::{TxEffect, transaction_effect as fx};
    assert_eq!(
        fx("SET", "", "", "SET\tautocommit\n=\t0"),
        Some(TxEffect::Implicit(true))
    );
    assert_eq!(
        fx("SET", "", "", "SET IMPLICIT_TRANSACTIONS\nON"),
        Some(TxEffect::Implicit(true))
    );
    assert_eq!(fx("ABORT", "", "", "ABORT"), Some(TxEffect::End));
    assert_eq!(fx("ROLLBACK", "TO", "SAVEPOINT", ""), None);
    assert_eq!(fx("ROLLBACK", "TRAN", "SP1", ""), None);
    assert_eq!(fx("ROLLBACK", "WORK", "TO", ""), None);
    assert_eq!(fx("ROLLBACK", "WORK", "AND", ""), Some(TxEffect::End));
    assert_eq!(fx("ROLLBACK", "", "", ""), Some(TxEffect::End));
    assert_eq!(fx("BEGIN", "DEFERRED", "", ""), Some(TxEffect::Begin));
    assert_eq!(fx("BEGIN", "TRY", "", ""), None);
    assert_eq!(fx("BEGIN", "NULL", "END", ""), None);
}

#[test]
fn a_listener_may_subscribe_from_its_callback() {
    let provider = FakeProvider::new();
    let session = Arc::new(Session::new(provider, descriptor(false)));
    let inner = Arc::downgrade(&session);
    session.subscribe_state(Box::new(move |_, _| {
        if let Some(s) = inner.upgrade() {
            s.subscribe_state(Box::new(|_, _| {}));
        }
    }));
    session.open(&CancellationToken::none()).unwrap();
}

#[test]
fn reopening_rolls_back_the_old_connection() {
    let provider = FakeProvider::new();
    let session = open(&provider, false);
    exec(
        &session,
        &request(vec![statement(
            0,
            "BEGIN",
            StatementKind::TransactionControl,
        )]),
    );
    assert!(session.has_pending_transaction());
    session.set_state(SessionState::Broken);
    session.open(&CancellationToken::none()).unwrap();
    assert!(!session.has_pending_transaction());
}

#[test]
fn found_objects_are_located_in_the_tree_with_their_ancestors() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let found = s.find_objects("et", 50).expect("find").expect("supported");
    assert_eq!(
        found.len(),
        1,
        "an object in a schema the tree hides is left out"
    );
    let (node, path) = &found[0];
    assert_eq!(node.id, "schema:main/tables/pets");
    assert_eq!(
        path,
        &vec!["schema:main".to_string(), "schema:main/tables".to_string()]
    );
    assert!(
        s.find_objects("zzz", 50)
            .expect("find")
            .expect("supported")
            .is_empty()
    );
}

#[test]
fn only_plain_queries_are_read_through_a_cursor() {
    let dialect = crate::testing::TestDialect;
    let q = |text: &str| statement(0, text, StatementKind::Query);
    assert!(cursor_eligible(&q("SELECT * FROM t"), &dialect));
    assert!(cursor_eligible(
        &q("with x as (select 1) select * from x"),
        &dialect
    ));
    assert!(cursor_eligible(&q("SELECT 'insert into' AS s"), &dialect));
    assert!(!cursor_eligible(&q("SELECT * INTO t2 FROM t"), &dialect));
    assert!(!cursor_eligible(
        &q("WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d"),
        &dialect
    ));
    assert!(!cursor_eligible(&q("SHOW search_path"), &dialect));
    assert!(!cursor_eligible(
        &statement(0, "SELECT 1", StatementKind::Other),
        &dialect
    ));
}

#[test]
fn an_engine_without_cursors_reads_the_plain_way() {
    // The fake dialect has no cursor: a capped run keeps no cursor and the rows come as before.
    let provider = FakeProvider::new();
    provider.server.respond(|_, _| {
        Ok((
            vec![people_rows(vec![vec![Value::Int(1), Value::Null]], true)],
            vec![],
        ))
    });
    let session = open(&provider, false);
    let mut req = request(vec![statement(
        0,
        "SELECT * FROM people",
        StatementKind::Query,
    )]);
    req.options.keep_cursor = true;
    req.options.max_rows = 1;
    let (outcome, results) = run(&session, &req);
    outcome.unwrap();
    let set = results
        .iter()
        .find_map(|r| match r {
            StatementResult::ResultSet(rs) => Some(rs),
            _ => None,
        })
        .unwrap();
    assert!(set.rows.cursor.is_none());
    assert!(!session.has_cursor(1));
    assert!(
        session
            .fetch_cursor(1, 10, &CancellationToken::none())
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_job_node_carries_its_job_back() {
    let folder = MetadataNode::folder(
        crate::jobs::JOBS_FOLDER_ID,
        crate::jobs::JOBS_FOLDER_KEY,
        None,
    );
    let job = crate::jobs::Job {
        name: "nightly".into(),
        enabled: true,
        schedule: "*/5 * * * *".into(),
        description: String::new(),
        body: "SELECT 1".into(),
        database: "shop".into(),
        id: "7".into(),
    };
    let node = super::job_node(&folder, crate::jobs::JobFlavour::PgCron, job.clone());
    assert_eq!(node.kind, MetadataNodeKind::Job);
    assert_eq!(node.annotation.as_deref(), Some("*/5 * * * *"));
    assert_eq!(
        super::job_of(&node),
        Some((crate::jobs::JobFlavour::PgCron, job))
    );
}

#[test]
fn engines_without_a_scheduler_have_no_jobs_folder() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    assert!(s.job_flavours().is_empty());
    assert!(
        !s.roots()
            .unwrap()
            .iter()
            .any(|n| n.id == crate::jobs::JOBS_FOLDER_ID)
    );
}

#[test]
fn explain_analyze_on_a_read_only_connection_refuses_writes() {
    let provider = FakeProvider::new();
    provider.explains.store(true, Ordering::SeqCst);
    let s = open(&provider, true);
    let analyze = gogosql_abstractions::PlanOptions {
        analyze: true,
        ..Default::default()
    };
    let error = s
        .explain_with("DELETE FROM orders", analyze, &CancellationToken::none(), 0)
        .unwrap_err();
    assert!(matches!(&error, GgsError::Detailed(d) if d.code.as_deref() == Some("GGS-RO-0001")));
    assert!(!provider.server.log().iter().any(|l| l.contains("DELETE")));
    // A query may still be analyzed.
    assert!(
        s.explain_with("SELECT 1", analyze, &CancellationToken::none(), 0)
            .is_ok()
    );
}

#[test]
fn an_implicit_transaction_counts_as_open_for_work_that_brackets_itself() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    exec(
        &s,
        &request(vec![
            // Classified as the classifier does (SET is a schema change), on an engine without
            // transactional DDL, as MySQL is.
            statement(0, "SET autocommit = 0", StatementKind::SchemaChange),
            statement(
                1,
                "UPDATE people SET name = 'x'",
                StatementKind::DataModification,
            ),
        ]),
    );
    // The engine holds the UPDATE in a transaction: it is pending for Commit, the quit warning
    // and idle disconnect, and an MCP read must not begin (and so commit) another one.
    assert!(s.has_pending_transaction());
    assert!(s.in_transaction());
    s.commit().unwrap();
    assert_eq!(
        provider.server.log().last().map(String::as_str),
        Some("COMMIT")
    );
    assert!(!s.has_pending_transaction());
    // Still in implicit mode: the next change is pending again; a query alone is not.
    exec(
        &s,
        &request(vec![statement(0, "SELECT 1", StatementKind::Query)]),
    );
    assert!(!s.has_pending_transaction());
    exec(
        &s,
        &request(vec![statement(
            0,
            "DELETE FROM people",
            StatementKind::DataModification,
        )]),
    );
    assert!(s.has_pending_transaction());
    s.close();
    assert_eq!(
        provider.server.log().last().map(String::as_str),
        Some("ROLLBACK")
    );
    assert!(!s.in_transaction());
}

#[test]
fn the_server_reported_transaction_state_wins() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    // The mode was set where the statements do not show it (an init command, a procedure).
    *provider.server.transaction_status.lock() = Some(crate::driver::ServerTransaction {
        implicit_mode: true,
        open: Some(true),
    });
    exec(
        &s,
        &request(vec![statement(0, "EXEC p", StatementKind::Query)]),
    );
    assert!(s.in_transaction());
    assert!(s.has_pending_transaction());
    // A COMMIT run inside a procedure: the server says nothing is open any more.
    *provider.server.transaction_status.lock() = Some(crate::driver::ServerTransaction {
        implicit_mode: true,
        open: Some(false),
    });
    exec(
        &s,
        &request(vec![statement(0, "EXEC q", StatementKind::Query)]),
    );
    assert!(!s.has_pending_transaction());
    assert!(s.in_transaction());
}

#[test]
fn a_close_while_opening_wins_and_nothing_stays_open() {
    let provider = FakeProvider::new();
    let s = Arc::new(Session::new(provider.clone(), descriptor(false)));
    let weak = Arc::downgrade(&s);
    *provider.server.during_connect.lock() = Some(Box::new(move || {
        if let Some(s) = weak.upgrade() {
            s.close();
        }
    }));
    let outcome = s.open(&CancellationToken::none());
    assert!(outcome.unwrap_err().is_cancelled());
    assert_eq!(s.state(), SessionState::Disconnected);
    assert!(s.connection.lock().is_none());
    // A later open is a new lifetime and succeeds.
    *provider.server.during_connect.lock() = None;
    s.open(&CancellationToken::none()).unwrap();
    assert_eq!(s.state(), SessionState::Open);
}

#[test]
fn concurrent_opens_connect_once() {
    let provider = FakeProvider::new();
    let s = Arc::new(Session::new(provider.clone(), descriptor(false)));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let s = s.clone();
            thread::spawn(move || s.open(&CancellationToken::none()))
        })
        .collect();
    for h in handles {
        h.join().unwrap().unwrap();
    }
    assert_eq!(provider.server.connects.load(Ordering::SeqCst), 1);
}

#[test]
fn cursors_of_a_dropped_connection_are_forgotten() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let keep_one = |s: &Session| {
        s.cursors.lock().push(OpenCursor {
            id: 7,
            handle: "c7".into(),
            native: false,
            ahead: Vec::new(),
        });
        s.cursor_transaction.store(true, Ordering::SeqCst);
    };
    keep_one(&s);
    assert!(s.has_cursor(7));
    s.close();
    assert!(!s.has_cursor(7));
    assert!(!s.cursor_transaction.load(Ordering::SeqCst));
    // Reopening over a live connection forgets them too, and nothing is sent to close them.
    s.open(&CancellationToken::none()).unwrap();
    keep_one(&s);
    s.set_state(SessionState::Broken);
    s.open(&CancellationToken::none()).unwrap();
    assert!(!s.has_cursor(7));
    assert!(!provider.server.log().iter().any(|l| l.contains("CLOSE")));
}

#[test]
fn the_connected_descriptor_is_the_one_the_driver_used() {
    let provider = FakeProvider::new();
    let s = Session::new(provider.clone(), descriptor(false));
    assert_eq!(
        s.connected_descriptor().display_name,
        s.descriptor().display_name
    );
    s.open(&CancellationToken::none()).unwrap();
    assert_eq!(*s.connected_descriptor(), s.effective_descriptor().unwrap());
    s.close();
}

fn repeated(
    statements: Vec<StatementInfo>,
    first: usize,
    count: usize,
    times: usize,
) -> ExecutionRequest {
    let mut req = request(statements);
    req.repeats.push(gogosql_abstractions::StatementRepeat {
        first,
        count,
        times,
    });
    req
}

#[test]
fn a_repeated_batch_runs_n_times_without_copies() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let req = repeated(
        vec![
            statement(
                0,
                "INSERT INTO t VALUES (1)",
                StatementKind::DataModification,
            ),
            statement(1, "UPDATE t SET v = 2", StatementKind::DataModification),
            statement(2, "SELECT 9", StatementKind::Query),
        ],
        0,
        2,
        3,
    );
    assert_eq!(req.statements.len(), 3);
    assert_eq!(req.run_count(), 7);
    provider.server.log.lock().clear();
    let (outcome, results) = run(&s, &req);
    outcome.unwrap();
    // One outcome per execution, each pass in order, then the statement after the batch.
    assert_eq!(results.len(), 7);
    let log = provider.server.log.lock().clone();
    let ran: Vec<&str> = log
        .iter()
        .map(String::as_str)
        .filter(|l| !matches!(*l, "BEGIN" | "COMMIT" | "ROLLBACK"))
        .collect();
    assert_eq!(ran.iter().filter(|l| l.starts_with("INSERT")).count(), 3);
    assert_eq!(ran.iter().filter(|l| l.starts_with("UPDATE")).count(), 3);
    assert_eq!(ran.last().copied(), Some("SELECT 9"));
    assert_eq!(results[0].statement().index, 0);
    assert_eq!(results[2].statement().index, 0);
}

#[test]
fn a_failing_pass_stops_the_repetitions() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let req = repeated(
        vec![
            statement(0, "SELECT FAIL", StatementKind::Query),
            statement(1, "SELECT 3", StatementKind::Query),
        ],
        0,
        1,
        5,
    );
    let (_, results) = run(&s, &req);
    assert_eq!(results.len(), 1);
    assert!(results[0].is_error());

    let mut req = req;
    req.options.stop_on_error = false;
    let (_, results) = run(&s, &req);
    assert_eq!(results.len(), 6);
    assert_eq!(results.iter().filter(|r| r.is_error()).count(), 5);
}

#[test]
fn a_cancelled_run_ends_between_passes() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let req = repeated(
        vec![statement(0, "SELECT 1", StatementKind::Query)],
        0,
        1,
        10_000,
    );
    let cancel = CancellationToken::new();
    let mut seen = 0;
    let outcome = s.execute(&req, &NullTaskContext, &cancel, &mut |_| {
        seen += 1;
        if seen == 3 {
            cancel.cancel();
        }
    });
    assert!(outcome.unwrap_err().is_cancelled());
    assert_eq!(seen, 3);
}

#[test]
fn the_run_plan_repeats_only_its_range() {
    let req = repeated(
        vec![
            statement(0, "A", StatementKind::Other),
            statement(1, "B", StatementKind::Other),
            statement(2, "C", StatementKind::Other),
        ],
        1,
        1,
        3,
    );
    let order: Vec<(&str, usize)> = req
        .runs()
        .map(|r| (r.statement.text.as_str(), r.pass))
        .collect();
    assert_eq!(order, [("A", 1), ("B", 1), ("B", 2), ("B", 3), ("C", 1)]);
    assert_eq!(req.run_count(), order.len());
}

#[test]
fn the_last_activity_moves_when_a_statement_releases_the_connection() {
    let provider = FakeProvider::new();
    let session = open(&provider, false);
    let before = session.last_activity();
    thread::sleep(std::time::Duration::from_millis(15));
    assert!(!session.is_busy());
    session
        .with_connection(|c| c.execute("select 1", &[]))
        .unwrap();
    assert!(
        session.last_activity() > before,
        "running a statement did not count as activity"
    );
    assert!(session.last_activity().elapsed() < std::time::Duration::from_secs(5));
}

fn with_parameters(provider: &Arc<FakeProvider>, parameters: &[(&str, &str)]) -> Arc<Session> {
    let mut d = descriptor(false);
    for (k, v) in parameters {
        d.parameters.insert((*k).to_string(), (*v).to_string());
    }
    let s = Arc::new(Session::new(provider.clone(), d));
    s.open(&CancellationToken::none()).unwrap();
    s
}

fn pending_update(s: &Session) {
    s.set_auto_commit(false).unwrap();
    exec(
        s,
        &request(vec![statement(
            0,
            "UPDATE people SET name = 'x'",
            StatementKind::DataModification,
        )]),
    );
    assert!(s.has_pending_transaction());
}

fn error_code(error: &GgsError) -> Option<String> {
    match error {
        GgsError::Detailed(d) => d.code.clone(),
        _ => None,
    }
}

#[test]
fn side_work_runs_on_a_private_connection_and_leaves_the_users_transaction_alone() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    pending_update(&s);
    let side = s.open_side_connection(&CancellationToken::none()).unwrap();
    assert!(side.is_private());
    assert_eq!(provider.server.connects.load(Ordering::SeqCst), 2);
    side.run(&CancellationToken::none(), |c| {
        c.begin()?;
        c.execute("INSERT INTO t VALUES (1)", &[])?;
        c.commit()
    })
    .unwrap();
    // The user's transaction is still pending, untouched by the side work's COMMIT.
    assert!(s.has_pending_transaction());
    assert!(!s.is_busy());
}

#[test]
fn side_work_on_a_per_connection_database_waits_for_the_users_transaction() {
    let provider = FakeProvider::new();
    provider.per_connection.store(true, Ordering::SeqCst);
    let s = open(&provider, false);
    let side = s.open_side_connection(&CancellationToken::none()).unwrap();
    assert!(!side.is_private());
    assert_eq!(provider.server.connects.load(Ordering::SeqCst), 1);
    drop(side);
    pending_update(&s);
    let refused = s
        .open_side_connection(&CancellationToken::none())
        .err()
        .unwrap();
    assert_eq!(error_code(&refused).as_deref(), Some("GGS-SES-0009"));
}

fn keep_cursor(s: &Session, native: bool) {
    s.cursors.lock().push(OpenCursor {
        id: 9,
        handle: "c9".into(),
        native,
        ahead: Vec::new(),
    });
}

#[test]
fn a_change_reported_while_a_cursor_was_open_is_followed_when_it_closes() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let reads = || provider.server.dialect_reads.load(Ordering::SeqCst);
    let before = reads();
    // Reported by the result's final packet, which only comes as the cursor is read to its end.
    keep_cursor(&s, true);
    provider
        .server
        .session_variables_changed
        .store(true, Ordering::SeqCst);
    s.close_cursor(9);
    assert_eq!(reads(), before + 1, "closing the cursor follows the change");
    // Read before the next run's first statement, not after it.
    keep_cursor(&s, true);
    provider
        .server
        .session_variables_changed
        .store(true, Ordering::SeqCst);
    let (outcome, _) = run(
        &s,
        &request(vec![statement(0, "SELECT 1", StatementKind::Query)]),
    );
    outcome.unwrap();
    assert_eq!(reads(), before + 2);
    assert!(
        !provider
            .server
            .session_variables_changed
            .load(Ordering::SeqCst)
    );
}

#[test]
fn reads_close_the_cursors_a_driver_cannot_keep() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    keep_cursor(&s, true);
    // A driver that keeps them: a catalogue read leaves the cursor open.
    s.roots().unwrap();
    assert!(s.has_cursor(9));
    // One that drops them on any other command: the session forgets it first, so "Load more"
    // re-runs the statement instead of reading from a cursor that is gone.
    provider.server.keeps_cursors.store(false, Ordering::SeqCst);
    s.invalidate(None);
    s.roots().unwrap();
    assert!(!s.has_cursor(9));
    keep_cursor(&s, true);
    s.with_read_connection(&CancellationToken::none(), |_| Ok(()))
        .unwrap();
    assert!(!s.has_cursor(9));
}

fn pings(provider: &FakeProvider) -> usize {
    provider
        .server
        .log()
        .iter()
        .filter(|l| l.as_str() == "SELECT 1")
        .count()
}

fn ping_due(s: &Session) {
    *s.last_ping.lock() = Instant::now() - Duration::from_secs(60);
}

#[test]
fn keep_alive_skips_a_connection_with_open_cursors() {
    let provider = FakeProvider::new();
    let s = with_parameters(
        &provider,
        &[(
            gogosql_abstractions::connection_options::KEEP_ALIVE_SECONDS,
            "1",
        )],
    );
    keep_cursor(&s, true);
    ping_due(&s);
    s.keep_alive_tick();
    assert_eq!(pings(&provider), 0);
    assert!(s.has_cursor(9));
    s.cursors.lock().clear();
    ping_due(&s);
    s.keep_alive_tick();
    assert_eq!(pings(&provider), 1);
}

#[test]
fn keep_alive_reconnects_a_dead_connection_in_the_background() {
    let provider = FakeProvider::new();
    let s = with_parameters(
        &provider,
        &[(
            gogosql_abstractions::connection_options::KEEP_ALIVE_SECONDS,
            "1",
        )],
    );
    provider.server.alive.store(false, Ordering::SeqCst);
    // Holding the single-flight lock keeps the reconnect thread waiting, so the tick itself
    // never blocks on it.
    let flight = s.opening.lock();
    ping_due(&s);
    s.keep_alive_tick();
    assert_eq!(s.state(), SessionState::Broken);
    provider.server.alive.store(true, Ordering::SeqCst);
    drop(flight);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !s.take_reconnected() {
        assert!(Instant::now() < deadline, "the session did not reconnect");
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(s.state(), SessionState::Open);
}

#[test]
fn keep_alive_never_reconnects_over_a_lost_transaction() {
    let provider = FakeProvider::new();
    let s = with_parameters(
        &provider,
        &[(
            gogosql_abstractions::connection_options::KEEP_ALIVE_SECONDS,
            "1",
        )],
    );
    pending_update(&s);
    let connects = provider.server.connects.load(Ordering::SeqCst);
    provider.server.alive.store(false, Ordering::SeqCst);
    ping_due(&s);
    s.keep_alive_tick();
    assert_eq!(s.state(), SessionState::Broken);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(provider.server.connects.load(Ordering::SeqCst), connects);
    // The next use reports the loss.
    provider.server.alive.store(true, Ordering::SeqCst);
    let error = s.with_connection(|_| Ok(())).unwrap_err();
    assert_eq!(error_code(&error).as_deref(), Some("GGS-TX-0002"));
}

#[test]
fn commit_every_commits_the_batch_in_parts() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    s.set_auto_commit(false).unwrap();
    let mut req = request(vec![
        statement(0, "UPDATE a SET x = 1", StatementKind::DataModification),
        statement(1, "UPDATE b SET x = 1", StatementKind::DataModification),
        statement(2, "UPDATE c SET x = 1", StatementKind::DataModification),
    ]);
    req.options.commit_every = 2;
    exec(&s, &req);
    let log = provider.server.log();
    assert_eq!(log.iter().filter(|l| l.as_str() == "COMMIT").count(), 1);
    // The third statement is pending after the commit of the first two.
    assert!(s.has_pending_transaction());
}

/// A handler under which `UPDATE die` kills the connection once; connecting revives it.
fn dies_once(provider: &Arc<FakeProvider>) {
    let server = provider.server.clone();
    let died = Arc::new(std::sync::atomic::AtomicBool::new(false));
    provider.server.respond(move |sql, params| {
        if sql.contains("die") && !died.swap(true, Ordering::SeqCst) {
            server.alive.store(false, Ordering::SeqCst);
            return Err(GgsError::database("connection reset"));
        }
        crate::testing::default_handler(sql, params)
    });
    let server = provider.server.clone();
    *provider.server.during_connect.lock() = Some(Box::new(move || {
        server.alive.store(true, Ordering::SeqCst);
    }));
}

fn retrying(provider: &Arc<FakeProvider>) -> Arc<Session> {
    with_parameters(
        provider,
        &[(
            gogosql_abstractions::connection_options::RECONNECT_POLICY,
            "ReconnectAndRetry",
        )],
    )
}

#[test]
fn reconnect_and_retry_runs_a_batch_that_did_nothing_again() {
    let provider = FakeProvider::new();
    let s = retrying(&provider);
    dies_once(&provider);
    let (outcome, results) = run(
        &s,
        &request(vec![statement(
            0,
            "UPDATE die SET x = 1",
            StatementKind::DataModification,
        )]),
    );
    outcome.unwrap();
    // The failure met before anything ran is held back; only the successful run is shown.
    assert_eq!(results.len(), 1);
    assert!(!results[0].is_error());
    assert_eq!(s.state(), SessionState::Open);
}

#[test]
fn reconnect_and_retry_never_repeats_what_already_ran() {
    let provider = FakeProvider::new();
    let s = retrying(&provider);
    dies_once(&provider);
    let mut req = request(vec![
        statement(0, "UPDATE ok SET x = 1", StatementKind::DataModification),
        statement(1, "UPDATE die SET x = 1", StatementKind::DataModification),
    ]);
    req.options.stop_on_error = false;
    let (_, results) = run(&s, &req);
    assert_eq!(results.len(), 2);
    assert!(results[1].is_error());
    let log = provider.server.log();
    assert_eq!(log.iter().filter(|l| l.contains("UPDATE ok")).count(), 1);
}

#[test]
fn reconnect_and_retry_never_repeats_over_a_lost_transaction() {
    let provider = FakeProvider::new();
    let s = retrying(&provider);
    pending_update(&s);
    dies_once(&provider);
    let (_, results) = run(
        &s,
        &request(vec![statement(
            0,
            "UPDATE die SET x = 1",
            StatementKind::DataModification,
        )]),
    );
    assert_eq!(results.len(), 1);
    assert!(results[0].is_error());
    let log = provider.server.log();
    assert_eq!(log.iter().filter(|l| l.contains("UPDATE die")).count(), 1);
}

#[test]
fn a_failed_cursor_fetch_closes_the_cursor_and_breaks_a_dead_session() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    keep_cursor(&s, true);
    provider.server.alive.store(false, Ordering::SeqCst);
    let batch = s.fetch_cursor(9, 10, &CancellationToken::none()).unwrap();
    assert!(batch.is_none());
    assert!(!s.has_cursor(9));
    assert_eq!(s.state(), SessionState::Broken);
}

#[test]
fn a_write_in_an_implicit_mode_with_nothing_pending_uses_no_savepoint() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    exec(
        &s,
        &request(vec![statement(
            0,
            "SET autocommit = 0",
            StatementKind::SchemaChange,
        )]),
    );
    assert!(s.in_transaction());
    assert!(!s.has_pending_transaction());
    s.run_in_transaction(&CancellationToken::none(), |c| {
        c.execute("UPDATE people SET name = 'y'", &[])
    })
    .unwrap();
    let log = provider.server.log();
    assert!(!log.iter().any(|l| l.contains("SAVEPOINT")));
    assert!(!log.iter().any(|l| l == "COMMIT"));
    // The engine holds the write in its implicit transaction, pending until the user commits.
    assert!(s.has_pending_transaction());
    // Once pending, the next write joins it through a savepoint.
    s.run_in_transaction(&CancellationToken::none(), |c| {
        c.execute("UPDATE people SET name = 'z'", &[])
    })
    .unwrap();
    assert!(
        provider
            .server
            .log()
            .iter()
            .any(|l| l == "SAVEPOINT ggs_write")
    );
}

#[test]
fn only_the_leading_words_are_read_even_behind_a_long_comment() {
    let dialect = crate::testing::TestDialect;
    let comment = format!("/* {} */ ", "x".repeat(1000));
    let long = format!("{comment}BEGIN TRANSACTION ISOLATION LEVEL SERIALIZABLE");
    assert_eq!(
        leading_words(&long, &dialect, 4),
        ["BEGIN", "TRANSACTION", "ISOLATION", "LEVEL"]
    );
    let insert = format!("INSERT INTO t VALUES {}", "(1),".repeat(100_000));
    assert_eq!(
        leading_words(&insert, &dialect, 4),
        ["INSERT", "INTO", "T", "VALUES"]
    );
    // A word the prefix would cut is read whole.
    let cut = format!("{}COMMIT", " ".repeat(253));
    assert_eq!(leading_words(&cut, &dialect, 4), ["COMMIT"]);
}

/// Audit cycle 16: an atomic script whose last statement (its COMMIT) fails is rolled back too.
#[test]
fn an_atomic_script_failing_on_its_last_statement_is_rolled_back() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    provider.server.log.lock().clear();
    let mut req = request(vec![
        statement(0, "BEGIN", StatementKind::TransactionControl),
        statement(1, "UPDATE t SET a = 1", StatementKind::DataModification),
        statement(2, "COMMIT FAIL", StatementKind::TransactionControl),
    ]);
    req.options.rollback_on_error = true;
    let (outcome, _) = run(&s, &req);
    outcome.unwrap();
    assert_eq!(
        provider.server.log().last().map(String::as_str),
        Some("ROLLBACK"),
        "{:?}",
        provider.server.log()
    );
    assert!(!s.has_pending_transaction());
}

/// Audit cycle 16: work that brackets itself in its own transaction (an Agent job change) is
/// refused while the user's transaction is open, before anything runs.
#[test]
fn a_script_with_its_own_transaction_waits_for_the_users() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    pending_update(&s);
    provider.server.log.lock().clear();
    let mut req = request(vec![statement(
        0,
        "BEGIN TRY BEGIN TRANSACTION; COMMIT; END TRY",
        StatementKind::Other,
    )]);
    req.options.own_transaction = true;
    let error = run(&s, &req).0.unwrap_err();
    assert_eq!(error_code(&error).as_deref(), Some("GGS-SES-0010"));
    assert!(provider.server.log().is_empty());
    assert!(s.has_pending_transaction());
    s.rollback().unwrap();
    run(&s, &req)
        .0
        .expect("runs once the user's transaction is over");
}

/// Audit cycle 16: a session-variable change reported during any use of the connection (an MCP
/// statement, a raw use) has the dialect read again when the gate is released.
#[test]
fn every_use_of_the_connection_follows_a_reported_dialect_change() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let reads = || provider.server.dialect_reads.load(Ordering::SeqCst);
    let before = reads();
    s.with_connection(|_| {
        provider
            .server
            .session_variables_changed
            .store(true, Ordering::SeqCst);
        Ok(())
    })
    .unwrap();
    assert_eq!(reads(), before + 1);
    // Nothing reported: nothing read.
    s.with_connection(|_| Ok(())).unwrap();
    assert_eq!(reads(), before + 1);
}

/// Audit cycle 18: a dialect re-read stopped by the command's cancel keeps the snapshot and is
/// made at the next use, never replaced by a default.
#[test]
fn a_cancelled_dialect_read_is_retried_at_the_next_use() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let reads = || provider.server.dialect_reads.load(Ordering::SeqCst);
    let before = reads();
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    s.with_connection(|conn| {
        provider
            .server
            .session_variables_changed
            .store(true, Ordering::SeqCst);
        let mut dialect = s.dialect();
        s.follow_dialect(conn, &mut dialect, None, &cancelled);
        Ok(())
    })
    .unwrap();
    // Not read under the cancelled token; read once the gate was released under the lifetime.
    assert_eq!(reads(), before + 1);
    assert!(!s.dialect_stale.load(Ordering::SeqCst));
}

/// Audit cycle 16: Explain analyze of a write in manual-commit mode opens the transaction first
/// and leaves it pending, as running the statement does.
#[test]
fn explain_analyze_follows_manual_commit_mode() {
    let provider = FakeProvider::new();
    provider.explains.store(true, Ordering::SeqCst);
    let s = open(&provider, false);
    s.set_auto_commit(false).unwrap();
    provider.server.log.lock().clear();
    let analyze = gogosql_abstractions::PlanOptions {
        analyze: true,
        ..Default::default()
    };
    s.explain_with("DELETE FROM orders", analyze, &CancellationToken::none(), 0)
        .unwrap();
    assert_eq!(
        provider.server.log(),
        vec!["BEGIN".to_string(), "DELETE FROM orders".to_string()]
    );
    assert!(s.has_pending_transaction());
    // A plain explain runs nothing and begins nothing.
    s.rollback().unwrap();
    provider.server.log.lock().clear();
    s.explain_with(
        "DELETE FROM orders",
        Default::default(),
        &CancellationToken::none(),
        0,
    )
    .unwrap();
    assert!(!provider.server.log().contains(&"BEGIN".to_string()));
}

/// Audit cycle 16: the keep-alive's reopen runs under the lifetime it took before its thread
/// started; a close since then keeps the session closed.
#[test]
fn a_reopen_under_a_closed_lifetime_keeps_the_session_closed() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let lifetime = s.lifetime.lock().clone();
    s.close();
    let connects = provider.server.connects.load(Ordering::SeqCst);
    let outcome = s.open_under(&lifetime, Some(&lifetime));
    assert!(matches!(outcome, Err(GgsError::Cancelled)));
    assert_eq!(s.state(), SessionState::Disconnected);
    assert_eq!(provider.server.connects.load(Ordering::SeqCst), connects);
}

/// Audit cycle 33: a background read that drops its error never takes the lost-transaction
/// report from the user.
#[test]
fn a_background_read_never_swallows_a_lost_transaction() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    pending_update(&s);
    provider.server.alive.store(false, Ordering::SeqCst);
    let _ = run(
        &s,
        &request(vec![statement(0, "SELECT 1", StatementKind::Query)]),
    );
    provider.server.alive.store(true, Ordering::SeqCst);
    // Completion, the explorer and monitors read the catalogue and ignore what fails.
    for _ in 0..3 {
        let _ = s.roots();
        let _ = s.with_connection(|_| Ok(()));
        let _ = s.job_flavours();
    }
    assert!(s.has_lost_transaction());
    assert_eq!(s.state(), SessionState::Broken);
    let (outcome, _) = run(
        &s,
        &request(vec![statement(0, "SELECT 2", StatementKind::Query)]),
    );
    let error = outcome.unwrap_err();
    assert_eq!(error_code(&error).as_deref(), Some("GGS-TX-0002"));
    assert!(!s.has_lost_transaction());
    exec(
        &s,
        &request(vec![statement(0, "SELECT 3", StatementKind::Query)]),
    );
    assert_eq!(s.state(), SessionState::Open);
}

/// Audit cycle 33: a catalogue read, with or without a token, gives up on a busy connection
/// instead of waiting for as long as a query runs.
#[test]
fn catalogue_reads_give_up_on_a_busy_connection() {
    let provider = FakeProvider::new();
    let s = Arc::new(open(&provider, false));
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = {
        let s = s.clone();
        thread::spawn(move || {
            s.with_connection(|_| {
                held_tx.send(()).unwrap();
                let _ = release_rx.recv();
                Ok(())
            })
        })
    };
    held_rx.recv().unwrap();
    let started = Instant::now();
    let error = s.roots().unwrap_err();
    assert_eq!(error_code(&error).as_deref(), Some("GGS-SES-0001"));
    assert!(started.elapsed() >= GATE_WAIT);
    release_tx.send(()).unwrap();
    holder.join().unwrap().unwrap();
}

/// Audit cycle 33: a cancelled object search stops its walk through the tree as well.
#[test]
fn a_cancelled_search_stops_the_walk() {
    let provider = FakeProvider::new();
    let s = open(&provider, false);
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        s.find_objects_cancellable("pets", 10, &cancel)
            .unwrap_err()
            .is_cancelled()
    );
    assert!(
        s.locate(
            &crate::provider::FoundObject {
                schema: Some("main".into()),
                name: "pets".into(),
                kind: gogosql_abstractions::MetadataNodeKind::Table,
            },
            &cancel,
        )
        .unwrap_err()
        .is_cancelled()
    );
}

// ---- databases listed in the explorer --------------------------------------------------------

/// A connection of a fake engine listing its server's databases, with `added` in the tree.
fn listing(added: &[&str]) -> (Arc<FakeProvider>, Arc<Session>) {
    let provider = FakeProvider::new();
    provider.lists_databases.store(true, Ordering::SeqCst);
    let mut d = descriptor(false);
    let added: Vec<String> = added.iter().map(|a| a.to_string()).collect();
    gogosql_abstractions::connection_options::set_explorer_databases(&mut d, &added);
    let s = Arc::new(Session::new(provider.clone(), d));
    s.open(&CancellationToken::none()).unwrap();
    (provider, s)
}

#[test]
fn the_explorer_lists_the_own_database_first_then_the_added_ones() {
    let (provider, s) = listing(&["sales", "MAIN", "sales"]);
    let roots = s.explorer_roots().unwrap();
    let names: Vec<&str> = roots.iter().map(|n| n.name.as_str()).collect();
    // The connection's own database is never listed twice, nor is a repeat.
    assert_eq!(names, ["main", "sales"]);
    assert!(roots[0].is_default_database());
    assert!(!roots[1].is_default_database());
    assert_eq!(roots[1].id, MetadataNode::database_id("sales"));
    // The own database holds the catalogue's roots, under its node.
    let own = s.children(&roots[0]).unwrap();
    assert_eq!(own[0].id, "databases/main/schema:main");
    assert_eq!(own[0].parent_id.as_deref(), Some("databases/main"));
    assert!(own[0].database_name().is_none());
    // Nothing was opened on another database yet.
    assert_eq!(
        *provider.server.connected_databases.lock(),
        vec![String::new()]
    );
}

#[test]
fn an_added_database_is_read_through_a_session_of_its_own() {
    let (provider, s) = listing(&["sales"]);
    let roots = s.explorer_roots().unwrap();
    let before = provider.server.log().len();
    let schemas = s.children(&roots[1]).unwrap();
    assert_eq!(schemas[0].id, "databases/sales/schema:main");
    assert_eq!(schemas[0].database_name(), Some("sales"));
    // A connection positioned on the database read it; the user's session ran nothing.
    assert_eq!(
        *provider.server.connected_databases.lock(),
        vec![String::new(), "sales".to_string()]
    );
    assert_eq!(provider.server.log().len(), before);
    // Everything below keeps the database, and its session.
    let folders = s.children(&schemas[0]).unwrap();
    assert!(folders.iter().all(|f| f.id.starts_with("databases/sales/")));
    assert!(folders.iter().all(|f| f.database_name() == Some("sales")));
    let owner = s.for_node(&folders[0]);
    assert_ne!(owner.id(), s.id());
    assert_eq!(owner.scope_database(), Some("sales"));
    assert_eq!(owner.default_database(), Some("sales"));
    assert!(owner.descriptor().display_name.ends_with("(sales)"));
    assert!(!owner.lists_databases());
    // The own database's nodes stay with the user's session.
    assert_eq!(s.for_node(&roots[0]).id(), s.id());
    assert_eq!(s.database_session("MAIN").unwrap().id(), s.id());
}

#[test]
fn a_database_that_cannot_be_opened_fails_alone() {
    let (_, s) = listing(&["gone", "sales"]);
    let roots = s.explorer_roots().unwrap();
    assert!(s.children(&roots[1]).is_err());
    assert!(s.children(&roots[2]).is_ok());
    assert!(s.children(&roots[0]).is_ok());
}

#[test]
fn removing_a_database_releases_its_session_and_closing_retires_the_rest() {
    let (provider, s) = listing(&["sales", "hr"]);
    let roots = s.explorer_roots().unwrap();
    s.children(&roots[1]).unwrap();
    let hr = s.for_node(&roots[2]);
    s.children(&roots[2]).unwrap();
    assert_eq!(s.database_sessions().len(), 2);
    s.set_explorer_databases(&["hr".to_string()]);
    let names: Vec<String> = s
        .explorer_roots()
        .unwrap()
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert_eq!(names, ["main", "hr"]);
    // `hr` is still held (an editor on it), so it stays; `sales` was released.
    assert_eq!(s.database_sessions().len(), 1);
    s.close();
    assert!(s.database_sessions().is_empty());
    assert_eq!(hr.state(), SessionState::Disconnected);
    // Retired: it never opens again on use.
    let connects = provider.server.connects.load(Ordering::SeqCst);
    assert!(hr.roots().is_err());
    assert_eq!(provider.server.connects.load(Ordering::SeqCst), connects);
}

#[test]
fn refreshing_an_added_database_drops_only_its_reads() {
    let (provider, s) = listing(&["sales"]);
    let roots = s.explorer_roots().unwrap();
    let own = s.children(&roots[0]).unwrap();
    let theirs = s.children(&roots[1]).unwrap();
    s.children(&own[0]).unwrap();
    s.children(&theirs[0]).unwrap();
    let loads = provider.catalog.loads.load(Ordering::SeqCst);
    s.invalidate(Some(&roots[1]));
    s.children(&own[0]).unwrap();
    assert_eq!(provider.catalog.loads.load(Ordering::SeqCst), loads);
    s.children(&theirs[0]).unwrap();
    assert!(provider.catalog.loads.load(Ordering::SeqCst) > loads);
}

#[test]
fn a_server_search_covers_the_added_databases() {
    let (_, s) = listing(&["sales"]);
    let found = s.find_objects("pets", 10).unwrap().unwrap();
    let paths: Vec<&str> = found.iter().map(|(_, path)| path[0].as_str()).collect();
    assert_eq!(paths, ["databases/main", "databases/sales"]);
    assert_eq!(found[1].0.database_name(), Some("sales"));
}

#[test]
fn a_use_during_the_first_open_of_a_database_waits_for_it() {
    let (provider, s) = listing(&["sales"]);
    let sales = s.database_session("sales").expect("a database session");
    // The connection to the database takes a while, as a remote server's does.
    *provider.server.during_connect.lock() = Some(Box::new(|| {
        std::thread::sleep(std::time::Duration::from_millis(300));
    }));
    let first = {
        let sales = sales.clone();
        thread::spawn(move || sales.roots().map(|r| r.len()))
    };
    // A second read arrives while the first one is still connecting.
    while sales.state() != SessionState::Connecting {
        thread::sleep(std::time::Duration::from_millis(5));
    }
    let second = sales.roots();
    *provider.server.during_connect.lock() = None;
    assert!(second.is_ok(), "{second:?}");
    assert!(first.join().unwrap().is_ok());
}

#[test]
fn the_server_databases_are_every_one_the_login_can_open() {
    let (_, s) = listing(&["sales"]);
    let all = s
        .server_databases(&CancellationToken::none())
        .unwrap()
        .unwrap();
    assert_eq!(all, ["hr", "main", "sales"]);
    let (_, plain) = {
        let provider = FakeProvider::new();
        let s = Arc::new(Session::new(provider.clone(), descriptor(false)));
        s.open(&CancellationToken::none()).unwrap();
        (provider, s)
    };
    assert_eq!(
        plain.server_databases(&CancellationToken::none()).unwrap(),
        None
    );
    assert!(!plain.lists_databases());
    // Without the database level the explorer shows the catalogue's roots as before.
    assert_eq!(plain.explorer_roots().unwrap()[0].id, "schema:main");
}

#[test]
fn show_all_databases_lists_every_database_after_the_own_one() {
    let (_, s) = listing(&["sales"]);
    assert!(!s.shows_all_databases());
    s.set_show_all_databases(true);
    let names: Vec<String> = s
        .explorer_roots()
        .unwrap()
        .into_iter()
        .filter(|n| n.kind == MetadataNodeKind::Database)
        .map(|n| n.name)
        .collect();
    assert_eq!(names, ["main", "hr", "sales"]);
    // Off again: the own database and the added ones, as before.
    s.set_show_all_databases(false);
    let names: Vec<String> = s
        .explorer_roots()
        .unwrap()
        .into_iter()
        .filter(|n| n.kind == MetadataNodeKind::Database)
        .map(|n| n.name)
        .collect();
    assert_eq!(names, ["main", "sales"]);
    // The option saved with the connection turns it on when the connection opens.
    let provider = FakeProvider::new();
    provider.lists_databases.store(true, Ordering::SeqCst);
    let mut d = descriptor(false);
    gogosql_abstractions::connection_options::set_show_all_databases(&mut d, true);
    let opened = Arc::new(Session::new(provider, d));
    opened.open(&CancellationToken::none()).unwrap();
    assert!(opened.shows_all_databases());
}

#[test]
fn a_held_database_session_stays_closed_until_the_hold_goes() {
    let (provider, s) = listing(&["sales"]);
    let roots = s.explorer_roots().unwrap();
    s.children(&roots[1]).unwrap();
    let sales = s.for_node(&roots[1]);
    assert_eq!(sales.state(), SessionState::Open);
    let hold = s.hold_database_closed("sales").expect("a database session");
    assert_eq!(hold.session().id(), sales.id());
    assert_eq!(sales.state(), SessionState::Disconnected);
    // A re-read while the drop is pending cannot open it again.
    s.invalidate(Some(&roots[1]));
    let connects = provider.server.connects.load(Ordering::SeqCst);
    assert!(s.children(&roots[1]).is_err());
    assert_eq!(provider.server.connects.load(Ordering::SeqCst), connects);
    drop(hold);
    assert!(s.children(&roots[1]).is_ok());
    assert_eq!(
        provider.server.connects.load(Ordering::SeqCst),
        connects + 1
    );
    // Nothing to hold for the connection's own database.
    assert!(s.hold_database_closed("main").is_none());
}

#[test]
fn a_database_that_failed_to_open_is_tried_again() {
    let (provider, s) = listing(&["sales"]);
    let roots = s.explorer_roots().unwrap();
    provider.fail_connect.store(true, Ordering::SeqCst);
    let error = s.children(&roots[1]).unwrap_err();
    assert!(error.to_string().contains("cannot connect"), "{error}");
    provider.fail_connect.store(false, Ordering::SeqCst);
    // Retry opens it now, rather than reporting a session that is not open.
    assert!(s.children(&roots[1]).is_ok());
}

#[test]
fn an_open_session_follows_the_labels_of_its_saved_connection() {
    use gogosql_abstractions::ConnectionEnvironment as E;
    let (_provider, s) = listing(&["sales"]);
    let sales = s.database_session("sales").unwrap();
    let mut saved = s.descriptor().clone();
    assert!(!s.relabel(&saved), "nothing changed");
    saved.display_name = "Renamed".into();
    saved.environment = E::Production;
    saved.is_read_only = true;
    saved
        .parameters
        .insert("Safety.Confirm".into(), "All".into());
    saved.parameters.insert("Host".into(), "elsewhere".into());
    assert!(s.relabel(&saved));
    assert_eq!(s.descriptor_version(), 1);
    for (session, name) in [(&s, "Renamed"), (&sales, "Renamed (sales)")] {
        let d = session.descriptor();
        assert_eq!(d.display_name, name);
        assert_eq!(d.environment, E::Production);
        assert!(d.is_read_only);
        assert_eq!(d.parameter("Safety.Confirm", ""), "All");
        assert_ne!(d.parameter("Host", ""), "elsewhere", "the server stays");
    }
    saved.is_read_only = false;
    assert!(!s.relabel(&saved), "read-only stays until it reconnects");
}
