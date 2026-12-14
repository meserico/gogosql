//! ODBC through a real driver: `GOGOSQL_IT_ODBC` is a full connection string (for example the
//! PostgreSQL ODBC driver against the container of scripts/integration-tests.py).

mod common;
use common::*;
use gogosql_abstractions::{CancellationToken, McpMode, McpPowers, MetadataNode, MetadataNodeKind};
use gogosql_data::Session;
use gogosql_data::mcp_exec::{McpGrant, odbc_read_only_reports, run_checked};
use std::sync::Arc;

fn connection_string() -> String {
    std::env::var("GOGOSQL_IT_ODBC").expect("GOGOSQL_IT_ODBC")
}

fn session_with(cs: String) -> Arc<Session> {
    open(
        gogosql_provider_odbc::provider(),
        &[(gogosql_provider_odbc::CONNECTION_STRING_PARAMETER, cs)],
    )
}

fn session() -> Arc<Session> {
    session_with(connection_string())
}

/// A fresh `it.<name>` with ids 1..=3, CHECK `<name>_ck_qty`, UNIQUE `<name>_uq_code` (the
/// PostgreSQL behind the driver).
fn table(s: &Session, name: &str) -> String {
    exec_raw(s, "CREATE SCHEMA IF NOT EXISTS it");
    exec_raw(s, &format!("DROP TABLE IF EXISTS it.{name} CASCADE"));
    exec_raw(
        s,
        &format!(
            "CREATE TABLE it.{name} (id integer PRIMARY KEY, name varchar(50) NOT NULL, \
             qty integer, code varchar(10), \
             CONSTRAINT {name}_ck_qty CHECK (qty >= 0), CONSTRAINT {name}_uq_code UNIQUE (code))"
        ),
    );
    exec_raw(
        s,
        &format!(
            "INSERT INTO it.{name} VALUES (1, 'one', 1, 'a'), (2, 'two', 2, 'b'), (3, 'three', 3, 'c')"
        ),
    );
    format!("it.{name}")
}

/// The ODBC tree is flat: Tables and Views folders, each object annotated with its schema.
fn node(s: &Session, name: &str, kind: MetadataNodeKind) -> MetadataNode {
    s.invalidate(None);
    let node = find(s, name, kind, &|_| true).unwrap_or_else(|| panic!("{name} not in the tree"));
    assert_eq!(node.schema_name.as_deref(), Some("it"), "{node:?}");
    node
}

/// MCP reads switch the connection to SQL_MODE_READ_ONLY and back; the driver's answer is
/// recorded; the classifier still refuses writes and procedures first; writes work afterwards.
#[test]
#[ignore = "needs an ODBC driver and server (GOGOSQL_IT_ODBC)"]
fn mcp_reads_use_the_read_only_access_mode() {
    let s = session();
    exec_raw(&s, "DROP TABLE IF EXISTS mcp_odbc");
    exec_raw(&s, "CREATE TABLE mcp_odbc (id integer)");
    let g = |mode: McpMode| McpGrant {
        powers: mode.preset(),
        allow_procedures: false,
    };
    let go = |sql: &str, g: McpGrant| {
        run_checked(&s, sql, g, 100, &CancellationToken::new(), |p| {
            format!("{p:?}")
        })
    };
    assert!(go("SELECT count(*) FROM mcp_odbc", g(McpMode::ReadOnly)).is_ok());
    let reports = odbc_read_only_reports();
    eprintln!("driver answers: {reports:?}");
    assert!(reports.iter().any(|(n, _)| n == "it"));
    assert!(
        go("DELETE FROM mcp_odbc", g(McpMode::ReadOnly))
            .unwrap_err()
            .contains("Refused")
    );
    assert!(
        go(
            "{call p}",
            McpGrant {
                powers: McpPowers::ALL,
                allow_procedures: false
            }
        )
        .unwrap_err()
        .contains("procedures")
    );
    // Back to read-write: a granted write runs.
    go("INSERT INTO mcp_odbc VALUES (1)", g(McpMode::ReadWrite)).unwrap();
    assert_eq!(
        rows(&s, "SELECT count(*) FROM mcp_odbc")[0][0],
        Some("1".into())
    );
    exec_raw(&s, "DROP TABLE mcp_odbc");
}

/// "Load more" keeps the ODBC statement's cursor open; the driver may allow one active statement
/// only, so a catalogue read closes it. The series query is PostgreSQL's (the driver suggested
/// above).
#[test]
#[ignore = "needs an ODBC driver and server (GOGOSQL_IT_ODBC)"]
fn cursor_load_more() {
    let s = session();
    scenario_cursor_load_more(
        &s,
        "SELECT g FROM generate_series(1, 100) AS g ORDER BY g",
        100,
        "",
        false,
    );
}

#[test]
#[ignore = "needs an ODBC driver and server (GOGOSQL_IT_ODBC)"]
fn connect_and_query() {
    let s = session();
    let info = s.server_info().expect("server info");
    assert!(
        info.product_name.to_lowercase().contains("postgres"),
        "{info:?}"
    );
    let t = table(&s, "q");
    let r = rows(&s, &format!("SELECT id, name, qty FROM {t} ORDER BY id"));
    assert_eq!(r.len(), 3);
    assert_eq!(r[1][1].as_deref(), Some("two"));
    let rs = result_set(&s, &format!("SELECT id, name FROM {t} WHERE id = 3"));
    assert_eq!(rs.rows.rows.len(), 1);
}

/// Credentials the server refuses fail the connection with the provider's code and a remedy.
/// (The container trusts local connections, so the password alone is not checked: the user is
/// one the server does not know.)
#[test]
#[ignore = "needs an ODBC driver and server (GOGOSQL_IT_ODBC)"]
fn connect_bad_credentials_carry_the_odbc_code() {
    let cs = connection_string();
    let bad = gogosql_provider_odbc::OdbcConnectionString::parse(&cs)
        .map(|mut c| {
            c.set("Uid", "ggs_no_such_role");
            c.set("Pwd", "wrong-password");
            c.render()
        })
        .expect("connection string");
    let provider = gogosql_provider_odbc::provider();
    let descriptor = gogosql_abstractions::ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "it".into(),
        provider_id: provider.id(),
        parameters: [(
            gogosql_provider_odbc::CONNECTION_STRING_PARAMETER.to_string(),
            bad,
        )]
        .into_iter()
        .collect(),
        environment: Default::default(),
        is_read_only: false,
    };
    let session = Session::new(provider, descriptor);
    let error = session
        .open(&CancellationToken::none())
        .expect_err("an unknown user connects");
    let detail = session
        .translators()
        .try_translate(&error, gogosql_abstractions::CorrelationId::new())
        .unwrap_or_else(|| panic!("untranslated: {error:?}"));
    assert_eq!(
        detail.code.as_deref(),
        Some(gogosql_provider_odbc::errors::ERROR_CODE),
        "{detail:?}"
    );
    assert!(!detail.remediation_keys.is_empty(), "{detail:?}");
}

#[test]
#[ignore = "needs an ODBC driver and server (GOGOSQL_IT_ODBC)"]
fn metadata_tree() {
    let s = session();
    table(&s, "meta_parent");
    exec_raw(&s, "DROP TABLE IF EXISTS it.meta_child");
    exec_raw(
        &s,
        "CREATE TABLE it.meta_child (id integer PRIMARY KEY, parent_id integer NOT NULL \
         CONSTRAINT meta_child_fk REFERENCES it.meta_parent (id) ON DELETE CASCADE, \
         amount numeric(10, 2) DEFAULT 0, label varchar(20))",
    );
    exec_raw(
        &s,
        "CREATE INDEX meta_child_ix ON it.meta_child (label, amount DESC)",
    );
    exec_raw(
        &s,
        "CREATE OR REPLACE VIEW it.meta_v AS SELECT id FROM it.meta_parent",
    );
    let child = node(&s, "meta_child", MetadataNodeKind::Table);
    let view = node(&s, "meta_v", MetadataNodeKind::View);
    let columns: Vec<String> = s
        .children(&child)
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(columns, ["id", "parent_id", "amount", "label"]);
    assert_eq!(s.children(&view).unwrap().len(), 1);

    let def = s.table_definition(&child).unwrap().expect("a definition");
    let column = |n: &str| def.columns.iter().find(|c| c.name == n).unwrap();
    assert!(column("id").is_primary_key && !column("id").is_nullable);
    assert!(!column("parent_id").is_nullable);
    assert_eq!(column("amount").type_name, "numeric(10, 2)");
    assert_eq!(column("label").type_name, "varchar(20)");
    assert!(column("amount").default_expression.is_some(), "{def:#?}");
    assert_eq!(def.foreign_keys.len(), 1, "{def:#?}");
    let fk = &def.foreign_keys[0];
    assert_eq!(fk.name, "meta_child_fk");
    assert_eq!(fk.columns, ["parent_id"]);
    assert_eq!(fk.referenced_table, "meta_parent");
    assert_eq!(fk.referenced_columns, ["id"]);
    assert_eq!(
        fk.on_delete,
        gogosql_abstractions::ForeignKeyAction::Cascade
    );
    // The key's own index is kept apart; the others are listed in key order.
    assert_eq!(def.indexes.len(), 1, "{:#?}", def.indexes);
    let ix = &def.indexes[0];
    assert_eq!(ix.name, "meta_child_ix");
    assert!(!ix.is_unique);
    let ix_columns: Vec<_> = ix
        .columns
        .iter()
        .map(|c| (c.name.as_str(), c.is_descending))
        .collect();
    assert_eq!(ix_columns[0], ("label", false));
    assert_eq!(ix_columns[1].0, "amount");

    // UNIQUE constraints are read as unique indexes; CHECK ones cannot be read at all.
    let parent = node(&s, "meta_parent", MetadataNodeKind::Table);
    let def = s.table_definition(&parent).unwrap().unwrap();
    assert!(
        def.indexes
            .iter()
            .any(|i| i.is_unique && i.name == "meta_parent_uq_code"),
        "{:#?}",
        def.indexes
    );
    assert!(def.constraints.is_empty());
    assert!(s.table_definition(&view).unwrap().is_none());
    let detail = s.detail(&child).unwrap().expect("detail");
    assert_eq!(detail.tables[0].rows.len(), 4);
    exec_raw(&s, "DROP TABLE it.meta_child");
}

#[test]
#[ignore = "needs an ODBC driver and server (GOGOSQL_IT_ODBC)"]
fn data_editor_apply() {
    let s = session();
    let t = table(&s, "edit");
    let rs = result_set(&s, &format!("SELECT id, name, qty FROM {t} ORDER BY id"));
    assert!(rs.identity.is_editable(), "{:?}", rs.identity);
    // A computed column has no origin; a result over no table is of unknown source.
    let computed = result_set(&s, &format!("SELECT id, qty + 1 AS q FROM {t}"));
    assert!(computed.identity.is_editable(), "{:?}", computed.identity);
    let none = result_set(&s, "SELECT 1 AS one");
    assert!(!none.identity.is_editable(), "{:?}", none.identity);
    data_editor(
        &s,
        &format!("SELECT id, name, qty FROM {t} ORDER BY id"),
        &t,
        10,
    );
}

#[test]
#[ignore = "needs an ODBC driver and server (GOGOSQL_IT_ODBC)"]
fn concurrent_change_is_a_conflict() {
    use gogosql_abstractions::{GgsError, RowChange, RowChangeKind, Value};
    use gogosql_data::writer::WriteOptions;
    use std::collections::BTreeMap;

    let s = session();
    let other = session();
    let t = table(&s, "occ");
    let detect = WriteOptions {
        detect_concurrent_changes: true,
    };
    let rs = result_set(&s, &format!("SELECT id, name, qty FROM {t} ORDER BY id"));
    assert!(rs.identity.is_editable(), "{:?}", rs.identity);
    let update = |row: usize, name: &str| RowChange {
        kind: RowChangeKind::Update,
        original_values: Some(rs.rows.rows[row].clone()),
        changed_values: BTreeMap::from([(1, Value::Text(name.into()))]),
        original_is_complete: true,
    };
    let applied = apply_with(&s, &rs, &[update(0, "uno")], detect).expect("unchanged row");
    assert_eq!(applied.affected_rows, 1);
    exec_raw(&other, &format!("UPDATE {t} SET qty = 20 WHERE id = 2"));
    match apply_with(&s, &rs, &[update(1, "due")], detect).unwrap_err() {
        GgsError::Detailed(d) => assert_eq!(d.message_key, "Grid_ConcurrentChange"),
        other => panic!("not a conflict: {other:?}"),
    }
    assert_eq!(
        rows(&s, &format!("SELECT name FROM {t} WHERE id = 2")),
        vec![vec![Some("two".to_string())]]
    );
    let applied = apply_grid(&s, &rs, &[update(1, "due")]).expect("by key");
    assert_eq!(applied.affected_rows, 1);
}

/// The designer over ODBC: the design read through the catalogue functions, an ALTER adding a
/// column, a unique index, a CHECK and a foreign key run, and the design read again matches.
/// A changed column type is reported, not written.
#[test]
#[ignore = "needs an ODBC driver and server (GOGOSQL_IT_ODBC)"]
fn table_designer_through_the_catalogue() {
    use gogosql_abstractions::{
        ColumnDefinition, ForeignKeyAction, ForeignKeyDefinition, IndexColumn, IndexDefinition,
        TableConstraintDefinition,
    };
    let s = session();
    table(&s, "design_ref");
    table(&s, "design");
    let n = node(&s, "design", MetadataNodeKind::Table);
    let read = || {
        s.invalidate(None);
        s.table_definition(&n).unwrap().expect("a definition")
    };
    let def = read();
    assert_eq!(def.primary_key_columns().len(), 1);
    let dialect = s.dialect();
    let ddl = dialect.ddl();
    assert_eq!(
        ddl.unread_constraints_reason(),
        Some("Designer_ConstraintsUnread_Odbc")
    );
    // Nothing changed: nothing to run.
    assert!(
        !ddl.generate_alter(dialect.as_ref(), &def, &def)
            .has_statements()
    );

    let mut modified = def.clone();
    modified
        .columns
        .push(ColumnDefinition::new("extra", "VARCHAR(255)"));
    modified.indexes.push(IndexDefinition {
        included_columns: Vec::new(),
        owner: Default::default(),
        name: "design_uq_name".into(),
        original_name: None,
        is_unique: true,
        columns: vec![IndexColumn {
            name: "name".into(),
            is_descending: false,
            ..Default::default()
        }],
        ..Default::default()
    });
    let mut check = TableConstraintDefinition::check("design_ck_name", "name <> 'x'");
    check.original_name = None;
    modified.constraints.push(check);
    modified.foreign_keys.push(ForeignKeyDefinition {
        deferral: Default::default(),
        match_kind: Default::default(),
        name: "design_fk".into(),
        original_name: None,
        columns: vec!["qty".into()],
        referenced_schema: Some("it".into()),
        referenced_table: "design_ref".into(),
        referenced_columns: vec!["id".into()],
        on_delete: ForeignKeyAction::NoAction,
        on_update: ForeignKeyAction::NoAction,
    });
    let script = ddl.generate_alter(dialect.as_ref(), &def, &modified);
    assert!(script.limitations.is_empty(), "{:?}", script.limitations);
    for statement in &script.statements {
        exec_raw(&s, statement);
    }
    let after = read();
    assert!(
        after.columns.iter().any(|c| c.name == "extra"),
        "{after:#?}"
    );
    assert!(
        after
            .indexes
            .iter()
            .any(|i| i.is_unique && i.name == "design_uq_name"),
        "{:#?}\n{:#?}",
        after.indexes,
        script.statements
    );
    assert!(
        after.foreign_keys.iter().any(|f| f.name == "design_fk"),
        "{:#?}",
        after.foreign_keys
    );
    // The CHECK was written: the engine enforces it.
    assert!(exec_result(&s, "UPDATE it.design SET name = 'x' WHERE id = 1").is_err());
    // Dropping the new index goes through the engine too.
    let mut dropped = after.clone();
    dropped.indexes.retain(|i| i.name != "design_uq_name");
    let script = ddl.generate_alter(dialect.as_ref(), &after, &dropped);
    for statement in &script.statements {
        exec_raw(&s, statement);
    }
    assert!(!read().indexes.iter().any(|i| i.name == "design_uq_name"));
    // A column whose type changes is reported rather than guessed at.
    let mut retyped = dropped.clone();
    retyped
        .columns
        .iter_mut()
        .find(|c| c.name == "extra")
        .unwrap()
        .type_name = "INTEGER".into();
    let script = ddl.generate_alter(dialect.as_ref(), &dropped, &retyped);
    assert!(
        script
            .limitations
            .iter()
            .any(|l| l.message_key == "Ddl_UnknownEngineColumnChange"),
        "{script:?}"
    );
    exec_raw(&s, "DROP TABLE it.design");
}

#[test]
#[ignore = "needs an ODBC driver and server (GOGOSQL_IT_ODBC)"]
fn export_import_roundtrip() {
    let s = session();
    let t = table(&s, "xfer");
    exec_raw(&s, "DROP TABLE IF EXISTS it.xfer_csv");
    exec_raw(&s, "DROP TABLE IF EXISTS it.xfer_json");
    transfer_roundtrip(
        &s,
        &t,
        "it.xfer_csv",
        "it.xfer_json",
        "SELECT id, name, qty FROM {t} ORDER BY id",
    );
}

#[test]
#[ignore = "needs an ODBC driver and server (GOGOSQL_IT_ODBC)"]
fn data_editor_partial_composite_key_is_not_editable() {
    let s = session();
    exec_raw(&s, "CREATE SCHEMA IF NOT EXISTS it");
    partial_composite_key_scenario(&s, "it.ck_part", "DROP TABLE IF EXISTS it.ck_part");
}

/// Every result of a command is read in order, through `SQLMoreResults`: a row set after a count,
/// a count after a row set, and the error a later statement raises.
#[test]
#[ignore = "needs an ODBC driver and server (GOGOSQL_IT_ODBC)"]
fn connect_every_result_of_a_command_is_read() {
    use gogosql_data::{CommandOptions, DriverResult};
    let s = session();
    let t = table(&s, "multi");
    let run = |sql: &str| {
        s.with_connection(|c| {
            c.run(
                sql,
                &[],
                &CommandOptions::default(),
                &CancellationToken::none(),
            )
        })
    };
    let shape = |results: Vec<DriverResult>| -> Vec<String> {
        results
            .into_iter()
            .map(|r| match r {
                DriverResult::Rows { rows, .. } => format!("rows {}", rows.len()),
                DriverResult::Affected(n) => format!("count {n}"),
            })
            .collect()
    };
    let (results, _) = run(&format!(
        "UPDATE {t} SET qty = qty + 1 WHERE id = 1; SELECT id FROM {t} ORDER BY id"
    ))
    .expect("update then select");
    assert_eq!(shape(results), ["count 1", "rows 3"]);
    let (results, _) = run(&format!(
        "SELECT id FROM {t} ORDER BY id; UPDATE {t} SET qty = qty + 1 WHERE id = 2"
    ))
    .expect("select then update");
    assert_eq!(shape(results), ["rows 3", "count 1"]);
    let failed = run(&format!(
        "UPDATE {t} SET qty = 0 WHERE id = 3; INSERT INTO {t} VALUES (1, 'dup', 1, 'z')"
    ));
    assert!(failed.is_err(), "the duplicate key must be reported");
}

/// A catalogue read blocked on the server (another session holds pg_class exclusively), on a
/// driver that does not pass `SQLCancel` on to its catalogue functions, ends at Stop at once as
/// a cancellation: the connection is abandoned and the session reconnects on the next use.
/// The read runs on a thread with its own limit, so the test itself can never hang.
#[test]
#[ignore = "needs an ODBC driver and server (GOGOSQL_IT_ODBC)"]
fn metadata_catalogue_read_stops() {
    use std::time::Duration;
    let s = session();
    let locker = session();
    let folder = MetadataNode::folder(
        gogosql_provider_odbc::catalog::TABLES_FOLDER_ID,
        "Metadata_Tables",
        None,
    );
    // Both connections are open (and the driver's own start-up reads done) before the lock.
    assert!(s.children(&folder).is_ok());
    exec_raw(&locker, "BEGIN");
    exec_raw(
        &locker,
        "LOCK TABLE pg_catalog.pg_class IN ACCESS EXCLUSIVE MODE",
    );
    s.invalidate(None);
    let cancel = CancellationToken::new();
    let (sender, receiver) = std::sync::mpsc::channel();
    {
        let (s, folder, cancel) = (s.clone(), folder.clone(), cancel.clone());
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let outcome = s.children_cancellable(&folder, &cancel);
            let _ = sender.send((outcome, started.elapsed()));
        });
    }
    std::thread::sleep(Duration::from_secs(1));
    cancel.cancel();
    let answer = receiver.recv_timeout(Duration::from_secs(20));
    // Release the lock whatever happened, so the server (and the abandoned read) can go on.
    exec_raw(&locker, "ROLLBACK");
    let (outcome, elapsed) = answer.expect("the catalogue read did not end at Stop");
    assert!(
        matches!(outcome, Err(ref e) if e.is_cancelled()),
        "{outcome:?}"
    );
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
    // The next use reconnects and reads the catalogue again.
    s.invalidate(None);
    assert!(s.children(&folder).is_ok());
    assert!(s.take_reconnected());
}
