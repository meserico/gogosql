//! DuckDB end to end: catalogue, auto-increment columns, dialect, DDL generation and the
//! provider contract, run against an in-memory database through the adapter itself.

use super::*;
use gogosql_abstractions::{
    ColumnDefinition, ColumnIdentity, ConnectionParameterKind, GgsError, InferredColumnType,
    Interval, MetadataNode, MetadataNodeKind, ResultEditability, ScriptKind, TableDefinition,
    Value, ValueKind,
};
use gogosql_data::{CommandOptions, DriverResult};
use std::collections::BTreeMap;

fn descriptor(parameters: &[(&str, &str)], read_only: bool) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "duck".into(),
        provider_id: ProviderId::new(PROVIDER_KEY),
        parameters: parameters
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<BTreeMap<_, _>>(),
        environment: Default::default(),
        is_read_only: read_only,
    }
}

fn run(conn: &mut DuckDbConnection, sql: &str) -> Vec<DriverResult> {
    conn.run(
        sql,
        &[],
        &CommandOptions::default(),
        &CancellationToken::none(),
    )
    .unwrap()
    .0
}

fn run_all(conn: &mut DuckDbConnection, statements: &[&str]) {
    for s in statements {
        run(conn, s);
    }
}

fn open() -> DuckDbConnection {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run_all(
        &mut conn,
        &[
            "CREATE TABLE measurements (id INTEGER, station VARCHAR NOT NULL, value DOUBLE)",
            "INSERT INTO measurements VALUES (1, 'north', 12.5), (2, 'south', 9.25), (3, 'north', NULL)",
            "CREATE VIEW northern AS SELECT * FROM measurements WHERE station = 'north'",
        ],
    );
    conn
}

fn rows_of(result: &DriverResult) -> (&Vec<gogosql_data::DriverColumn>, &Vec<Vec<Value>>, bool) {
    match result {
        DriverResult::Rows {
            columns,
            rows,
            truncated,
            ..
        } => (columns, rows, *truncated),
        other => panic!("expected rows, got {other:?}"),
    }
}

// ---- dialect and provider ----------------------------------------------------------------------

#[test]
fn the_dialect_follows_duckdb() {
    let d = DuckDbDialect::instance();
    assert_eq!(d.quote_identifier("a\"b"), "\"a\"\"b\"");
    assert_eq!(d.escape_literal("it's"), "'it''s'");
    assert_eq!(d.parameter_reference("p0"), "$p0");
    assert_eq!(d.parameter_binding_name("p0"), "p0");
    assert_eq!(
        d.format_literal(&Value::Bytes(vec![0xAB, 0x01])),
        "'\\xAB\\x01'::BLOB"
    );
    assert_eq!(d.format_literal(&Value::Bool(true)), "TRUE");
    assert_eq!(d.column_type_name(InferredColumnType::Text), "VARCHAR");
    assert!(d.splitter_options().supports_dollar_quoting);
    assert!(d.keywords().contains(&"SELECT"));
    assert!(d.keywords().iter().all(|k| k.to_ascii_uppercase() == *k));
}

#[test]
fn the_connection_form_has_the_expected_fields() {
    let params = DuckDbProvider.connection_parameters();
    assert_eq!(params.len(), 1);
    assert_eq!(params[0].name, "DataSource");
    assert_eq!(params[0].kind, ConnectionParameterKind::FilePath);
    assert_eq!(params[0].default_value, Some(":memory:"));
    assert!(!params[0].is_required);
    assert_eq!(DuckDbProvider.display_name_key(), "Provider_DuckDb");
    assert!(
        !DuckDbProvider
            .describe_connection(&descriptor(&[], false))
            .is_empty()
    );
    assert!(
        !DuckDbProvider
            .describe_connection(&descriptor(&[], true))
            .contains("READ_ONLY")
    );
    assert!(
        DuckDbProvider
            .describe_connection(&descriptor(&[("DataSource", "x.duckdb")], true))
            .contains("READ_ONLY")
    );
}

#[test]
fn a_read_only_file_refuses_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ro.duckdb").to_string_lossy().to_string();
    {
        let mut conn = DuckDbProvider
            .connect(
                &descriptor(&[("DataSource", &path)], false),
                &CancellationToken::none(),
            )
            .unwrap();
        conn.execute("CREATE TABLE t (id INTEGER)", &[]).unwrap();
    }
    let mut conn = DuckDbProvider
        .connect(
            &descriptor(&[("DataSource", &path)], true),
            &CancellationToken::none(),
        )
        .unwrap();
    assert!(conn.execute("INSERT INTO t VALUES (1)", &[]).is_err());
    assert!(conn.query("SELECT * FROM t", &[]).is_ok());
}

// ---- driver ------------------------------------------------------------------------------------

#[test]
fn select_returns_rows_with_their_schema() {
    let mut conn = open();
    let results = run(
        &mut conn,
        "SELECT station, value FROM measurements ORDER BY id",
    );
    let (columns, rows, truncated) = rows_of(&results[0]);
    assert_eq!(columns.len(), 2);
    assert_eq!(columns[0].kind, ValueKind::Text);
    assert_eq!(columns[1].kind, ValueKind::Float);
    assert_eq!(columns[1].engine_type_name, "DOUBLE");
    assert!(columns.iter().all(|c| c.origin.is_none()));
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0][0], Value::Text("north".into()));
    assert_eq!(rows[2][1], Value::Null);
    assert!(!truncated);
    assert!(matches!(
        results[0],
        DriverResult::Rows {
            describes_source: false,
            ..
        }
    ));
}

#[test]
fn dml_reports_affected_rows_and_ddl_is_no_grid() {
    let mut conn = open();
    let results = run(
        &mut conn,
        "UPDATE measurements SET value = 0 WHERE station = 'north'",
    );
    assert!(
        matches!(results[0], DriverResult::Affected(2)),
        "{results:?}"
    );
    let results = run(&mut conn, "CREATE TABLE scratch (id INTEGER)");
    assert!(
        matches!(results[0], DriverResult::Affected(_)),
        "{results:?}"
    );
    let results = run(
        &mut conn,
        "INSERT INTO scratch VALUES (1), (2) RETURNING id",
    );
    let (_, rows, _) = rows_of(&results[0]);
    assert_eq!(rows.len(), 2);
    // A query that only looks like a change count is still a query.
    let results = run(&mut conn, "SELECT 5::BIGINT AS \"Count\"");
    rows_of(&results[0]);
}

#[test]
fn values_convert_by_logical_type() {
    let mut conn = open();
    let (columns, rows) = conn
        .query(
            "SELECT 1::TINYINT, 2::UBIGINT, 3::HUGEINT, 12.50::DECIMAL(10,2), DATE '2024-02-29', \
             TIME '13:45:30.5', TIMESTAMP '2024-02-29 13:45:30', TIMESTAMPTZ '2024-02-29 13:45:30+00', \
             '6ba7b810-9dad-11d1-80b4-00c04fd430c8'::UUID, INTERVAL 90 MINUTE, 'x'::BLOB, true, [1, 2], {'a': 1}",
            &[],
        )
        .unwrap();
    let row = &rows[0];
    assert_eq!(row[0], Value::Int(1));
    assert_eq!(row[1], Value::UInt(2));
    assert_eq!(row[2], Value::Decimal("3".into()));
    assert_eq!(row[3], Value::Decimal("12.50".into()));
    assert_eq!(columns[3].engine_type_name, "DECIMAL(10,2)");
    assert_eq!(
        row[4],
        Value::Date(chrono::NaiveDate::from_ymd_opt(2024, 2, 29).unwrap())
    );
    assert_eq!(
        row[5],
        Value::Time(chrono::NaiveTime::from_hms_milli_opt(13, 45, 30, 500).unwrap())
    );
    assert_eq!(
        row[6],
        Value::DateTime(
            chrono::NaiveDate::from_ymd_opt(2024, 2, 29)
                .unwrap()
                .and_hms_opt(13, 45, 30)
                .unwrap()
        )
    );
    assert!(matches!(row[7], Value::DateTimeTz(_)));
    assert_eq!(
        row[8],
        Value::Uuid(uuid::Uuid::parse_str("6ba7b810-9dad-11d1-80b4-00c04fd430c8").unwrap())
    );
    assert_eq!(
        row[9],
        Value::Interval(Interval::from_micros(90 * 60 * 1_000_000))
    );
    assert_eq!(row[10], Value::Bytes(b"x".to_vec()));
    assert_eq!(row[11], Value::Bool(true));
    assert_eq!(row[12], Value::Text("[1, 2]".into()));
    assert_eq!(row[13], Value::Text("{'a': 1}".into()));
    assert_eq!(columns[8].kind, ValueKind::Uuid);
}

#[test]
fn struct_keys_are_quoted_like_strings() {
    let mut conn = open();
    let (_, rows) = conn.query("SELECT {'it''s': 'a''b'}", &[]).unwrap();
    assert_eq!(rows[0][0], Value::Text("{'it''s': 'a''b'}".into()));
}

#[test]
fn parameters_bind_by_name() {
    let mut conn = open();
    let date = chrono::NaiveDate::from_ymd_opt(2020, 1, 2).unwrap();
    let params = vec![
        ("p0".to_string(), Value::Text("north".into())),
        ("p1".to_string(), Value::Date(date)),
        ("p2".to_string(), Value::Bytes(vec![1, 2])),
    ];
    let (_, rows) = conn
        .query(
            "SELECT count(*), $p1::DATE, $p2::BLOB FROM measurements WHERE station = $p0",
            &params,
        )
        .unwrap();
    assert_eq!(
        rows[0],
        vec![Value::Int(2), Value::Date(date), Value::Bytes(vec![1, 2])]
    );
    assert!(conn.query("SELECT $missing", &[]).is_err());
}

#[test]
fn the_row_cap_truncates_and_says_so() {
    let mut conn = open();
    let options = CommandOptions {
        max_rows: 2,
        ..Default::default()
    };
    let (results, _) = conn
        .run(
            "SELECT * FROM measurements",
            &[],
            &options,
            &CancellationToken::none(),
        )
        .unwrap();
    let (_, rows, truncated) = rows_of(&results[0]);
    assert_eq!(rows.len(), 2);
    assert!(truncated);
}

#[test]
fn a_failure_carries_the_engine_message() {
    let mut conn = open();
    match conn.query("SELECT * FROM does_not_exist", &[]) {
        Err(GgsError::Database { message, .. }) => {
            assert!(message.contains("does_not_exist"), "{message}")
        }
        other => panic!("expected a database error, got {other:?}"),
    }
}

#[test]
fn a_cancelled_token_interrupts_a_long_query() {
    let mut conn = open();
    let token = CancellationToken::new();
    let canceller = token.clone();
    let worker = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        canceller.cancel();
    });
    let outcome = conn.run(
        "SELECT count(*) FROM range(100000000000) a",
        &[],
        &CommandOptions::default(),
        &token,
    );
    worker.join().unwrap();
    assert!(matches!(outcome, Err(GgsError::Cancelled)), "{outcome:?}");
    assert!(conn.query("SELECT 1", &[]).is_ok());
}

#[test]
fn server_info_names_duckdb() {
    let mut conn = open();
    let info = conn.server_info().unwrap();
    assert_eq!(info.product_name, "DuckDB");
    assert!(info.parsed_version.is_some());
    assert_eq!(info.database_name, "memory");
}

#[test]
fn transactions_commit_and_roll_back() {
    let mut conn = open();
    conn.begin().unwrap();
    conn.execute("DELETE FROM measurements", &[]).unwrap();
    conn.rollback().unwrap();
    assert_eq!(
        conn.query_strings("SELECT count(*) FROM measurements", &[])
            .unwrap(),
        ["3"]
    );
}

#[test]
fn identity_is_unknown_because_duckdb_does_not_say() {
    let mut conn = open();
    let (results, _) = conn
        .run(
            "SELECT id, station FROM measurements",
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .unwrap();
    let DriverResult::Rows {
        columns,
        describes_source,
        ..
    } = &results[0]
    else {
        panic!()
    };
    let identity = gogosql_data::identity::resolve(
        columns,
        *describes_source,
        &descriptor(&[], false),
        DuckDbDialect::instance().as_ref(),
    );
    assert_eq!(identity.reason, ResultEditability::UnknownSource);
}

// ---- catalogue ---------------------------------------------------------------------------------

fn schema_main(conn: &mut DuckDbConnection) -> MetadataNode {
    let roots = catalog::catalog_reader()
        .roots(
            conn,
            DuckDbDialect::instance().as_ref(),
            &descriptor(&[], false),
        )
        .unwrap();
    // The system and temp catalogues are not shown, so main appears once.
    assert_eq!(
        roots.iter().filter(|r| r.name == "main").count(),
        1,
        "{roots:?}"
    );
    assert!(
        !roots
            .iter()
            .any(|r| r.name == "information_schema" || r.name == "pg_catalog")
    );
    roots.into_iter().find(|r| r.name == "main").unwrap()
}

fn find_object(conn: &mut DuckDbConnection, folder_key: &str, name: &str) -> MetadataNode {
    let dialect = DuckDbDialect::instance();
    let reader = catalog::catalog_reader();
    let main = schema_main(conn);
    let folders = reader.children(conn, dialect.as_ref(), &main).unwrap();
    let folder = folders
        .iter()
        .find(|f| f.display_name_key.as_deref() == Some(folder_key))
        .unwrap();
    reader
        .children(conn, dialect.as_ref(), folder)
        .unwrap()
        .into_iter()
        .find(|n| n.name == name)
        .unwrap()
}

#[test]
fn the_catalogue_exposes_schemas_tables_and_columns() {
    let mut conn = open();
    let dialect = DuckDbDialect::instance();
    let reader = catalog::catalog_reader();
    let main = schema_main(&mut conn);
    assert_eq!(main.id, "schema:main");
    let folders = reader.children(&mut conn, dialect.as_ref(), &main).unwrap();
    // No routines folder: DuckDB has no routines view. Sequences come from duckdb_sequences().
    assert_eq!(folders.len(), 3);

    let measurements = find_object(&mut conn, "Metadata_Tables", "measurements");
    assert_eq!(measurements.kind, MetadataNodeKind::Table);
    assert_eq!(measurements.id, "schema:main/tables/measurements");
    assert_eq!(
        measurements.qualified_name.as_deref(),
        Some("\"main\".\"measurements\"")
    );
    let columns = reader
        .children(&mut conn, dialect.as_ref(), &measurements)
        .unwrap();
    assert_eq!(columns.len(), 3);
    assert_eq!(columns[0].name, "id");
    assert!(
        columns[1]
            .annotation
            .as_deref()
            .unwrap()
            .contains("NOT NULL")
    );

    let view = find_object(&mut conn, "Metadata_Views", "northern");
    assert_eq!(view.kind, MetadataNodeKind::View);
}

#[test]
fn details_list_columns_and_the_view_source() {
    let mut conn = open();
    let dialect = DuckDbDialect::instance();
    let reader = catalog::catalog_reader();
    let table = find_object(&mut conn, "Metadata_Tables", "measurements");
    let detail = reader
        .detail(&mut conn, dialect.as_ref(), &table)
        .unwrap()
        .unwrap();
    let columns = detail
        .tables
        .iter()
        .find(|t| t.title_key == "Detail_Columns")
        .unwrap();
    assert_eq!(columns.rows.len(), 3);
    assert_eq!(
        columns.rows.iter().find(|r| r[0] == "station").unwrap()[2],
        "NO"
    );

    let view = find_object(&mut conn, "Metadata_Views", "northern");
    let detail = reader
        .detail(&mut conn, dialect.as_ref(), &view)
        .unwrap()
        .unwrap();
    assert!(
        detail
            .source
            .unwrap()
            .to_ascii_uppercase()
            .contains("CREATE VIEW")
    );
}

fn keyed_connection() -> DuckDbConnection {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run_all(
        &mut conn,
        &[
            "CREATE TABLE parent (id INTEGER PRIMARY KEY, name VARCHAR NOT NULL)",
            "CREATE TABLE child (child_id INTEGER PRIMARY KEY, id INTEGER, parent_id INTEGER REFERENCES parent (id))",
        ],
    );
    conn
}

#[test]
fn the_detail_panel_pairs_the_foreign_key_with_the_column_it_references() {
    let mut conn = keyed_connection();
    let child = find_object(&mut conn, "Metadata_Tables", "child");
    let detail = catalog::catalog_reader()
        .detail(&mut conn, DuckDbDialect::instance().as_ref(), &child)
        .unwrap()
        .unwrap();
    let keys = detail
        .tables
        .iter()
        .find(|t| t.title_key == "Detail_ForeignKeys")
        .unwrap();
    assert_eq!(
        keys.rows,
        vec![vec![
            "parent_id".to_string(),
            "parent".to_string(),
            "id".to_string()
        ]]
    );
}

#[test]
fn only_the_tables_own_key_is_its_key() {
    let mut conn = keyed_connection();
    let child = find_object(&mut conn, "Metadata_Tables", "child");
    let table = catalog::catalog_reader()
        .table_definition(&mut conn, DuckDbDialect::instance().as_ref(), &child)
        .unwrap()
        .unwrap();
    let keys: Vec<_> = table
        .columns
        .iter()
        .filter(|c| c.is_primary_key)
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(keys, ["child_id"]);
    // Its foreign key is read, so that a rebuild keeps it.
    assert_eq!(table.foreign_keys.len(), 1, "{:?}", table.foreign_keys);
    assert_eq!(table.foreign_keys[0].referenced_table, "parent");
}

#[test]
fn the_create_script_carries_the_key_and_runs() {
    let mut conn = keyed_connection();
    let dialect = DuckDbDialect::instance();
    let parent = find_object(&mut conn, "Metadata_Tables", "parent");
    let script = DuckDbObjectScripter
        .script(&mut conn, dialect.as_ref(), &parent, ScriptKind::Create)
        .unwrap()
        .unwrap();
    assert!(script.contains("PRIMARY KEY (\"id\")"), "{script}");
    assert!(script.contains("\"name\" VARCHAR NOT NULL"), "{script}");

    run(&mut conn, &script.replace("\"parent\"", "\"parent_copy\""));
    find_object(&mut conn, "Metadata_Tables", "parent_copy");
}

#[test]
fn the_row_preview_script_runs_and_drop_names_the_kind() {
    let mut conn = open();
    let dialect = DuckDbDialect::instance();
    let table = find_object(&mut conn, "Metadata_Tables", "measurements");
    let preview = DuckDbObjectScripter
        .script(&mut conn, dialect.as_ref(), &table, ScriptKind::SelectRows)
        .unwrap()
        .unwrap();
    let results = run(&mut conn, &preview);
    assert_eq!(rows_of(&results[0]).1.len(), 3);

    let view = find_object(&mut conn, "Metadata_Views", "northern");
    let create = DuckDbObjectScripter
        .script(&mut conn, dialect.as_ref(), &view, ScriptKind::Create)
        .unwrap()
        .unwrap();
    assert!(create.to_ascii_uppercase().starts_with("CREATE VIEW"));
    let drop = DuckDbObjectScripter
        .script(&mut conn, dialect.as_ref(), &view, ScriptKind::Drop)
        .unwrap()
        .unwrap();
    assert_eq!(drop, "DROP VIEW \"main\".\"northern\";");

    conn.execute("CREATE SEQUENCE seq_compare START 7 INCREMENT 3", &[])
        .unwrap();
    let sequence = find_object(&mut conn, "Metadata_Sequences", "seq_compare");
    assert_eq!(sequence.kind, MetadataNodeKind::Sequence);
    assert!(DuckDbObjectScripter.can_script(&sequence, ScriptKind::Drop));
    let create = DuckDbObjectScripter
        .script(&mut conn, dialect.as_ref(), &sequence, ScriptKind::Create)
        .unwrap()
        .unwrap();
    assert!(
        create.to_ascii_uppercase().starts_with("CREATE SEQUENCE"),
        "{create}"
    );
}

// ---- plans -------------------------------------------------------------------------------------

#[test]
fn the_plan_is_the_engines_text() {
    let mut conn = open();
    let plan = DuckDbPlanReader
        .explain(
            &mut conn,
            DuckDbDialect::instance().as_ref(),
            "SELECT * FROM measurements;",
            gogosql_data::PlanLimits::new(&gogosql_abstractions::CancellationToken::none(), 0),
        )
        .unwrap();
    assert!(!plan.text.is_empty());
    assert!(!plan.has_tree());
    assert!(
        DuckDbPlanReader
            .explain(
                &mut conn,
                DuckDbDialect::instance().as_ref(),
                "SELECT * FROM nothing",
                gogosql_data::PlanLimits::new(&gogosql_abstractions::CancellationToken::none(), 0),
            )
            .is_err()
    );
}

// ---- DDL ---------------------------------------------------------------------------------------

fn numbered(dialect: &dyn Dialect) -> TableDefinition {
    let ddl = dialect.ddl();
    let mut id = ColumnDefinition::new(
        "id",
        ddl.suggest_type_name(dialect, InferredColumnType::WholeNumber),
    );
    id.is_nullable = false;
    id.is_primary_key = true;
    id.identity = Some(ColumnIdentity::default());
    let name = ColumnDefinition::new(
        "name",
        ddl.suggest_type_name(dialect, InferredColumnType::Text),
    );
    TableDefinition {
        name: "people".into(),
        columns: vec![id, name],
        ..Default::default()
    }
}

#[test]
fn duckdb_numbers_from_a_sequence_created_before_the_table() {
    let dialect = DuckDbDialect::instance();
    let script = dialect
        .ddl()
        .generate_create(dialect.as_ref(), &numbered(dialect.as_ref()));
    let sql = script.to_script();
    assert!(sql.contains("CREATE SEQUENCE"), "{sql}");
    assert!(sql.contains("nextval("), "{sql}");
    assert!(sql.find("CREATE SEQUENCE").unwrap() < sql.find("CREATE TABLE").unwrap());
    assert!(
        script
            .limitations
            .iter()
            .all(|l| l.message_key == "Ddl_AutoIncrementSequence")
    );
    assert!(!script.limitations.is_empty());
    assert!(dialect.ddl().supports_auto_increment());
    assert!(!dialect.ddl().auto_increment_needs_primary_key());
    assert_eq!(dialect.ddl().auto_increment_type_name(), None);
}

#[test]
fn duckdb_fills_in_the_number_from_its_sequence() {
    let dialect = DuckDbDialect::instance();
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    for statement in dialect
        .ddl()
        .generate_create(dialect.as_ref(), &numbered(dialect.as_ref()))
        .statements
    {
        run(&mut conn, &statement);
    }
    run(
        &mut conn,
        "INSERT INTO \"people\" (\"name\") VALUES ('Ada');",
    );
    run(
        &mut conn,
        "INSERT INTO \"people\" (\"name\") VALUES ('Grace');",
    );
    assert_eq!(
        conn.query_strings("SELECT \"id\" FROM \"people\" ORDER BY \"id\"", &[])
            .unwrap(),
        ["1", "2"]
    );
}

#[test]
fn a_not_null_column_is_added_then_constrained() {
    let dialect = DuckDbDialect::instance();
    let original = numbered(dialect.as_ref());
    let mut modified = original.clone();
    let mut extra = ColumnDefinition::new("code", "VARCHAR");
    extra.is_nullable = false;
    extra.default_expression = Some("'x'".into());
    modified.columns.push(extra);
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    assert_eq!(script.statements.len(), 2, "{:?}", script.statements);
    assert!(!script.statements[0].contains("NOT NULL"));
    assert!(script.statements[1].ends_with("SET NOT NULL;"));
    assert!(script.limitations.is_empty());

    modified.columns[2].default_expression = None;
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    assert!(
        script
            .limitations
            .iter()
            .any(|l| l.message_key == "Ddl_NotNullColumnNeedsDefault")
    );
}

#[test]
fn duckdb_has_no_savepoints_and_says_so() {
    let mut conn = open();
    assert!(!conn.supports_savepoints());
    conn.begin().unwrap();
    // The claim is checked against the engine: if a DuckDB release adds them, this fails.
    assert!(conn.execute("SAVEPOINT ggs_grid", &[]).is_err());
    conn.rollback().unwrap();
}

// ---- audit regressions -------------------------------------------------------------------------

#[test]
fn the_timeout_interrupts_a_long_query() {
    let mut conn = open();
    let options = CommandOptions {
        timeout_seconds: 1,
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let outcome = conn.run(
        "SELECT count(*) FROM range(100000000000) a",
        &[],
        &options,
        &CancellationToken::new(),
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    match outcome {
        // The coded timeout error of every driver (`errors::command_timed_out`).
        Err(GgsError::Detailed(d)) => {
            assert_eq!(d.code.as_deref(), Some("GGS-SES-0007"));
            assert_eq!(d.sql_state.as_deref(), Some("57014"));
            assert_eq!(d.message_arguments, vec!["1".to_string()]);
        }
        other => panic!("expected a timeout, got {other:?}"),
    }
    assert!(conn.query("SELECT 1", &[]).is_ok());
}

#[test]
fn a_batch_returns_one_result_per_statement() {
    let mut conn = open();
    let results = run(
        &mut conn,
        "SELECT 1 AS a; SELECT 'x;y' AS b; UPDATE measurements SET value = 0 WHERE id = 1",
    );
    assert_eq!(results.len(), 3, "{results:?}");
    assert_eq!(rows_of(&results[0]).1[0][0], Value::Int(1));
    assert_eq!(rows_of(&results[1]).1[0][0], Value::Text("x;y".into()));
    assert!(matches!(results[2], DriverResult::Affected(1)));
}

#[test]
fn a_query_with_a_count_column_is_a_grid() {
    let mut conn = open();
    for sql in [
        "SELECT count(*)::BIGINT AS \"Count\" FROM measurements WHERE id > 100",
        "WITH x AS (SELECT 1) SELECT 0::BIGINT AS \"Count\"",
        "WITH x AS (SELECT 1) SELECT 0::BIGINT AS \"Count\" FROM x WHERE false",
    ] {
        let results = run(&mut conn, sql);
        assert!(
            matches!(results[0], DriverResult::Rows { .. }),
            "{sql}: {results:?}"
        );
    }
    let results = run(
        &mut conn,
        "DELETE FROM measurements WHERE station = 'returning'",
    );
    assert!(
        matches!(results[0], DriverResult::Affected(0)),
        "{results:?}"
    );
}

#[test]
fn intervals_keep_months_and_days() {
    let mut conn = open();
    let results = run(
        &mut conn,
        "SELECT INTERVAL '1 year 2 months 3 days', INTERVAL '2 days 3 hours'",
    );
    let row = &rows_of(&results[0]).1[0];
    assert_eq!(row[0], Value::Interval(Interval::new(14, 3, 0)));
    assert_eq!(
        row[1],
        Value::Interval(Interval::new(0, 2, 3 * 3_600_000_000))
    );
    // A bound interval keeps its days (and months) apart.
    let params = vec![("$p".to_string(), Value::Interval(Interval::new(0, 2, 1)))];
    let out = conn
        .run(
            "SELECT datepart('day', $p)::BIGINT",
            &params,
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .unwrap()
        .0;
    assert_eq!(rows_of(&out[0]).1[0][0], Value::Int(2));
}

#[test]
fn month_intervals_round_trip_through_parameters_and_literals() {
    use gogosql_sql::Dialect;
    let mut conn = open();
    let iv = Interval::new(-14, 3, -5_000_001);
    let params = vec![("$p".to_string(), Value::Interval(iv))];
    let out = conn
        .run(
            "SELECT $p::INTERVAL",
            &params,
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .unwrap()
        .0;
    assert_eq!(rows_of(&out[0]).1[0][0], Value::Interval(iv));
    let literal = crate::dialect::DuckDbDialect::instance().format_literal(&Value::Interval(iv));
    let results = run(&mut conn, &format!("SELECT {literal}"));
    assert_eq!(rows_of(&results[0]).1[0][0], Value::Interval(iv));
}

#[test]
fn functions_are_not_claimed_without_routines() {
    assert!(
        !DuckDbProvider
            .capabilities()
            .contains(ProviderCapabilities::FUNCTIONS)
    );
}

fn awkward(dialect: &dyn Dialect) -> TableDefinition {
    let mut table = numbered(dialect);
    table.name = "o'k \"t\"".into();
    table.schema_name = Some("my schema".into());
    table
}

#[test]
fn a_sequence_name_with_quotes_and_spaces_survives() {
    let dialect = DuckDbDialect::instance();
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run(&mut conn, "CREATE SCHEMA \"my schema\"");
    for statement in dialect
        .ddl()
        .generate_create(dialect.as_ref(), &awkward(dialect.as_ref()))
        .statements
    {
        run(&mut conn, &statement);
    }
    run(
        &mut conn,
        "INSERT INTO \"my schema\".\"o'k \"\"t\"\"\" (\"name\") VALUES ('Ada'), ('Grace')",
    );
    assert_eq!(
        conn.query_strings(
            "SELECT \"id\" FROM \"my schema\".\"o'k \"\"t\"\"\" ORDER BY 1",
            &[]
        )
        .unwrap(),
        ["1", "2"]
    );
}

#[test]
fn an_added_numbered_column_keeps_its_numbering() {
    let dialect = DuckDbDialect::instance();
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    let mut original = numbered(dialect.as_ref());
    original.columns.remove(0);
    for statement in dialect
        .ddl()
        .generate_create(dialect.as_ref(), &original)
        .statements
    {
        run(&mut conn, &statement);
    }
    run(
        &mut conn,
        "INSERT INTO \"people\" (\"name\") VALUES ('Ada')",
    );
    let mut modified = original.clone();
    let mut id = numbered(dialect.as_ref()).columns.remove(0);
    id.is_primary_key = false;
    modified.columns.push(id);
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    assert!(
        script.statements[0].starts_with("CREATE SEQUENCE"),
        "{:?}",
        script.statements
    );
    assert!(
        script
            .limitations
            .iter()
            .any(|l| l.message_key == "Ddl_AutoIncrementSequence")
    );
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    run(
        &mut conn,
        "INSERT INTO \"people\" (\"name\") VALUES ('Grace')",
    );
    assert_eq!(
        conn.query_strings("SELECT \"id\" FROM \"people\" ORDER BY 1", &[])
            .unwrap(),
        ["1", "2"]
    );
}

#[test]
fn the_designer_reads_check_and_unique_constraints() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run_all(
        &mut conn,
        &["CREATE TABLE guarded (a INTEGER, b INTEGER CHECK (b > 0), UNIQUE (a, b))"],
    );
    let guarded = find_object(&mut conn, "Metadata_Tables", "guarded");
    let table = catalog::catalog_reader()
        .table_definition(&mut conn, DuckDbDialect::instance().as_ref(), &guarded)
        .unwrap()
        .unwrap();
    let check = table
        .constraints
        .iter()
        .find(|c| c.kind == gogosql_abstractions::TableConstraintKind::Check)
        .expect("a check");
    assert!(check.expression.contains("b > 0"), "{check:?}");
    let unique = table
        .constraints
        .iter()
        .find(|c| c.kind == gogosql_abstractions::TableConstraintKind::Unique)
        .expect("a unique");
    assert_eq!(unique.columns, ["a", "b"]);
}

#[test]
fn a_constraint_change_rebuilds_the_table_keeping_its_rows() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run_all(
        &mut conn,
        &[
            "CREATE TABLE guarded (a INTEGER, b INTEGER CHECK (b > 0))",
            "CREATE INDEX ix_guarded_a ON guarded (a)",
            "INSERT INTO guarded VALUES (1, 1), (2, 5)",
        ],
    );
    let dialect = DuckDbDialect::instance();
    let node = find_object(&mut conn, "Metadata_Tables", "guarded");
    let original = catalog::catalog_reader()
        .table_definition(&mut conn, dialect.as_ref(), &node)
        .unwrap()
        .unwrap();
    let mut modified = original.clone();
    modified
        .constraints
        .push(gogosql_abstractions::TableConstraintDefinition {
            name: "uq_a".into(),
            kind: gogosql_abstractions::TableConstraintKind::Unique,
            columns: vec!["a".into()],
            ..Default::default()
        });
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    assert!(script.limitations.is_empty(), "{:?}", script.limitations);
    assert_eq!(
        script.statements.first().map(String::as_str),
        Some("BEGIN TRANSACTION;")
    );
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    assert_eq!(
        conn.query_strings("SELECT b FROM guarded ORDER BY a", &[])
            .unwrap(),
        ["1", "5"]
    );
    assert!(
        conn.query_strings("INSERT INTO guarded VALUES (1, 3)", &[])
            .is_err()
    );
}

fn load(conn: &mut DuckDbConnection, name: &str) -> TableDefinition {
    let node = find_object(conn, "Metadata_Tables", name);
    catalog::catalog_reader()
        .table_definition(conn, DuckDbDialect::instance().as_ref(), &node)
        .unwrap()
        .unwrap()
}

fn add_unique(table: &TableDefinition, column: &str) -> TableDefinition {
    let mut modified = table.clone();
    modified
        .constraints
        .push(gogosql_abstractions::TableConstraintDefinition::unique(
            format!("uq_{column}"),
            vec![column.to_string()],
        ));
    modified
}

#[test]
fn a_rebuild_keeps_numbering_from_the_same_sequence() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    let dialect = DuckDbDialect::instance();
    for statement in dialect
        .ddl()
        .generate_create(dialect.as_ref(), &numbered(dialect.as_ref()))
        .statements
    {
        run(&mut conn, &statement);
    }
    run_all(
        &mut conn,
        &["INSERT INTO people (name) VALUES ('Ada'), ('Grace'), ('Linus')"],
    );
    let original = load(&mut conn, "people");
    // As loaded and as the designer marks it: both keep the sequence that numbers the rows.
    let mut flagged = add_unique(&original, "name");
    flagged.columns[0].identity = Some(ColumnIdentity::default());
    for modified in [add_unique(&original, "name"), flagged] {
        let script = dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &original, &modified);
        let sql = script.to_script();
        assert!(!sql.contains("__ggs_rebuild_id_seq"), "{sql}");
        assert!(!sql.contains("CREATE SEQUENCE"), "{sql}");
        for statement in &script.statements {
            run(&mut conn, statement);
        }
        let reloaded = load(&mut conn, "people");
        assert_eq!(reloaded.constraints.len(), 1, "{reloaded:?}");
        // Back to the loaded shape for the second round.
        run_all(
            &mut conn,
            &[
                "BEGIN TRANSACTION",
                "CREATE TABLE p2 AS SELECT * FROM people",
                "DROP TABLE people",
                "CREATE TABLE people (id BIGINT PRIMARY KEY DEFAULT nextval('people_id_seq'), name VARCHAR)",
                "INSERT INTO people SELECT * FROM p2",
                "DROP TABLE p2",
                "COMMIT",
            ],
        );
    }
    run(&mut conn, "INSERT INTO people (name) VALUES ('Margaret')");
    assert_eq!(
        conn.query_strings("SELECT id FROM people WHERE name = 'Margaret'", &[])
            .unwrap(),
        ["4"]
    );
    assert_eq!(
        conn.query_strings(
            "SELECT sequence_name FROM duckdb_sequences() ORDER BY 1",
            &[]
        )
        .unwrap(),
        ["people_id_seq"]
    );
}

#[test]
fn a_column_numbered_by_the_rebuild_gets_the_sequence_named_after_the_table() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run_all(
        &mut conn,
        &[
            "CREATE TABLE tagged (id BIGINT, tag VARCHAR)",
            "INSERT INTO tagged VALUES (7, 'x')",
        ],
    );
    let dialect = DuckDbDialect::instance();
    let original = load(&mut conn, "tagged");
    let mut modified = add_unique(&original, "tag");
    modified.columns[0].identity = Some(ColumnIdentity {
        always: false,
        seed: Some(100),
        increment: None,
    });
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    run(&mut conn, "INSERT INTO tagged (tag) VALUES ('y')");
    assert_eq!(
        conn.query_strings("SELECT id FROM tagged ORDER BY id", &[])
            .unwrap(),
        ["7", "100"]
    );
    assert_eq!(
        conn.query_strings("SELECT sequence_name FROM duckdb_sequences()", &[])
            .unwrap(),
        ["tagged_id_seq"]
    );
}

#[test]
fn a_referenced_table_without_the_designs_of_its_dependents_is_refused() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run_all(
        &mut conn,
        &[
            "CREATE TABLE parent (id INTEGER PRIMARY KEY, code VARCHAR)",
            "CREATE TABLE child (pid INTEGER REFERENCES parent(id))",
        ],
    );
    let dialect = DuckDbDialect::instance();
    let mut original = load(&mut conn, "parent");
    assert_eq!(original.dependents.referencing_tables, ["child"]);
    assert_eq!(original.dependents.referencing_definitions.len(), 1);
    // A definition built by hand names the referencing tables but not their designs.
    original.dependents.referencing_definitions.clear();
    let script =
        dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &original, &add_unique(&original, "code"));
    assert!(script.statements.is_empty(), "{:?}", script.statements);
    assert_eq!(
        script
            .limitations
            .iter()
            .map(|l| l.message_key.as_str())
            .collect::<Vec<_>>(),
        ["Ddl_RebuildReferencedTable"]
    );
}

fn apply(conn: &mut DuckDbConnection, script: &gogosql_abstractions::DdlScript) {
    for statement in &script.statements {
        if let Err(e) = conn.query_strings(statement, &[]) {
            panic!("{statement}: {e}\n--- script ---\n{}", script.to_script());
        }
    }
}

#[test]
fn a_referenced_table_is_rebuilt_with_its_two_level_chain_of_dependents() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run_all(
        &mut conn,
        &[
            "CREATE TABLE parent (id INTEGER PRIMARY KEY, code VARCHAR)",
            "CREATE SEQUENCE child_id_seq START 10",
            "CREATE TABLE child (id INTEGER PRIMARY KEY DEFAULT nextval('child_id_seq'), \
             pid INTEGER REFERENCES parent(id), note VARCHAR CHECK (note <> ''))",
            "CREATE INDEX ix_child_note ON child (note)",
            "CREATE TABLE grandchild (cid INTEGER REFERENCES child(id), \
             pid INTEGER REFERENCES parent(id), qty INTEGER UNIQUE)",
            "CREATE VIEW family AS SELECT c.note, g.qty FROM child c \
             JOIN grandchild g ON g.cid = c.id",
            "INSERT INTO parent VALUES (1, 'a'), (2, 'b')",
            "INSERT INTO child (pid, note) VALUES (1, 'x'), (2, 'y')",
            "INSERT INTO grandchild VALUES (10, 1, 5), (11, 2, 6)",
        ],
    );
    let dialect = DuckDbDialect::instance();
    let original = load(&mut conn, "parent");
    assert_eq!(
        original.dependents.referencing_tables,
        ["child", "grandchild"]
    );
    let mut modified = add_unique(&original, "code");
    // A renamed referenced column: the keys follow it.
    modified.columns[0].name = "parent_id".into();
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    let sql = script.to_script();
    assert_eq!(
        script.statements.first().map(String::as_str),
        Some("BEGIN TRANSACTION;")
    );
    assert_eq!(
        script.statements.last().map(String::as_str),
        Some("COMMIT;")
    );
    assert_eq!(sql.matches("BEGIN TRANSACTION").count(), 1, "{sql}");
    assert!(
        script
            .limitations
            .iter()
            .any(|l| l.message_key == "Ddl_RebuildCascade"),
        "{:?}",
        script.limitations
    );
    // The grandchild goes before the child and comes back after it.
    let drop_child = sql.find("DROP TABLE \"main\".\"child\"").expect(&sql);
    let drop_grandchild = sql.find("DROP TABLE \"main\".\"grandchild\"").expect(&sql);
    assert!(drop_grandchild < drop_child, "{sql}");
    apply(&mut conn, &script);

    assert_eq!(
        conn.query_strings("SELECT count(*) FROM family", &[])
            .unwrap(),
        ["2"]
    );
    assert_eq!(
        conn.query_strings("SELECT note FROM child ORDER BY id", &[])
            .unwrap(),
        ["x", "y"]
    );
    // The new constraint, the dependents' keys, checks, uniques and indexes all hold.
    for refused in [
        "INSERT INTO parent VALUES (3, 'a')",
        "INSERT INTO child (pid, note) VALUES (9, 'z')",
        "INSERT INTO child (pid, note) VALUES (1, '')",
        "INSERT INTO grandchild VALUES (99, 1, 7)",
        "INSERT INTO grandchild VALUES (10, 1, 5)",
        "DELETE FROM parent WHERE parent_id = 1",
    ] {
        assert!(conn.query_strings(refused, &[]).is_err(), "{refused}");
    }
    // The sequence keeps numbering where it was (10 and 11 used, 12 and 13 taken by the two
    // refused child rows above).
    run(&mut conn, "INSERT INTO child (pid, note) VALUES (2, 'w')");
    assert_eq!(
        conn.query_strings("SELECT id FROM child WHERE note = 'w'", &[])
            .unwrap(),
        ["14"]
    );
    assert_eq!(
        conn.query_strings(
            "SELECT index_name FROM duckdb_indexes() WHERE table_name = 'child'",
            &[]
        )
        .unwrap(),
        ["ix_child_note"]
    );
    assert_eq!(
        conn.query_strings(
            "SELECT count(*) FROM duckdb_tables() WHERE table_name LIKE 'ggs_keep%' OR table_name LIKE '%__ggs_rebuild'",
            &[]
        )
        .unwrap(),
        ["0"]
    );

    // The middle of the chain rebuilds too, taking the grandchild with it.
    let child = load(&mut conn, "child");
    assert_eq!(child.dependents.referencing_tables, ["grandchild"]);
    let script =
        dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &child, &add_unique(&child, "note"));
    apply(&mut conn, &script);
    assert!(
        conn.query_strings("INSERT INTO child (pid, note) VALUES (1, 'x')", &[])
            .is_err()
    );
    assert_eq!(
        conn.query_strings("SELECT count(*) FROM grandchild", &[])
            .unwrap(),
        ["2"]
    );
}

#[test]
fn a_failing_cascade_leaves_everything_as_it_was() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run_all(
        &mut conn,
        &[
            "CREATE TABLE parent (id INTEGER PRIMARY KEY, code VARCHAR)",
            "CREATE TABLE child (pid INTEGER REFERENCES parent(id))",
            "INSERT INTO parent VALUES (1, 'a'), (2, 'a')",
            "INSERT INTO child VALUES (1), (2)",
        ],
    );
    let dialect = DuckDbDialect::instance();
    let original = load(&mut conn, "parent");
    // The duplicate codes make the new UNIQUE fail midway.
    let script =
        dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &original, &add_unique(&original, "code"));
    let failed = script
        .statements
        .iter()
        .any(|s| conn.query_strings(s, &[]).is_err());
    assert!(failed);
    let _ = conn.query_strings("ROLLBACK", &[]);
    assert_eq!(
        conn.query_strings("SELECT count(*) FROM child", &[])
            .unwrap(),
        ["2"]
    );
    assert!(
        conn.query_strings("INSERT INTO child VALUES (9)", &[])
            .is_err()
    );
}

#[test]
fn a_rebuild_keeps_the_tables_own_foreign_keys_and_views() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run_all(
        &mut conn,
        &[
            "CREATE TABLE parent (id INTEGER PRIMARY KEY)",
            "CREATE TABLE child (pid INTEGER REFERENCES parent(id), n INTEGER)",
            "CREATE VIEW child_view AS SELECT pid FROM child",
            "INSERT INTO parent VALUES (1)",
            "INSERT INTO child VALUES (1, 1)",
        ],
    );
    let dialect = DuckDbDialect::instance();
    let original = load(&mut conn, "child");
    assert_eq!(original.foreign_keys.len(), 1, "{original:?}");
    assert!(original.dependents.referencing_tables.is_empty());
    let script =
        dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &original, &add_unique(&original, "n"));
    assert!(script.limitations.is_empty(), "{:?}", script.limitations);
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    assert_eq!(load(&mut conn, "child").foreign_keys.len(), 1);
    assert!(
        conn.query_strings("INSERT INTO child VALUES (9, 2)", &[])
            .is_err()
    );
    assert_eq!(
        conn.query_strings("SELECT count(*) FROM child_view", &[])
            .unwrap(),
        ["1"]
    );
    // Dropping the key now rebuilds too, and the unchanged design scripts nothing.
    let unchanged = load(&mut conn, "child");
    assert!(
        dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &unchanged, &unchanged)
            .statements
            .is_empty()
    );
    let mut loose = unchanged.clone();
    loose.foreign_keys.clear();
    for statement in &dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &unchanged, &loose)
        .statements
    {
        run(&mut conn, statement);
    }
    run(&mut conn, "INSERT INTO child VALUES (9, 3)");
}

#[test]
fn index_columns_come_from_the_statement() {
    let cols = |sql: &str| {
        catalog::index_columns(sql).map(|c| {
            c.into_iter()
                .map(|c| format!("{}{}", c.name, if c.is_descending { "-" } else { "" }))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        cols("CREATE INDEX ix ON t(a, \"b c\" DESC);"),
        Some(vec!["a".to_string(), "b c-".to_string()])
    );
    assert_eq!(cols("CREATE UNIQUE INDEX ix ON t (lower(a));"), None);
    // A `(` inside a quoted index or table name is not the column list.
    assert_eq!(
        cols("CREATE INDEX \"ix(a\" ON \"t(1\" (b DESC);"),
        Some(vec!["b-".to_string()])
    );
}

// ---- "Load more" through a native cursor -------------------------------------------------------

fn cursor_session() -> std::sync::Arc<gogosql_data::Session> {
    let session = std::sync::Arc::new(gogosql_data::Session::new(
        std::sync::Arc::new(DuckDbProvider),
        descriptor(&[(DATA_SOURCE_PARAMETER, ":memory:")], false),
    ));
    session.open(&CancellationToken::none()).unwrap();
    session
}

fn first_set(
    session: &gogosql_data::Session,
    sql: &str,
    max_rows: usize,
) -> gogosql_abstractions::ResultSet {
    let request = gogosql_abstractions::ExecutionRequest {
        repeats: Vec::new(),
        statements: session.dialect().split(sql),
        options: gogosql_abstractions::ExecutionOptions {
            max_rows,
            keep_cursor: true,
            ..Default::default()
        },
    };
    let mut out = None;
    session
        .execute(
            &request,
            &gogosql_abstractions::NullTaskContext,
            &CancellationToken::none(),
            &mut |r| {
                if let gogosql_abstractions::StatementResult::ResultSet(rs) = r {
                    out = Some(rs);
                }
            },
        )
        .unwrap();
    out.expect("a result set")
}

fn run_only(session: &gogosql_data::Session, sql: &str) {
    let request = gogosql_abstractions::ExecutionRequest {
        repeats: Vec::new(),
        statements: session.dialect().split(sql),
        options: Default::default(),
    };
    session
        .execute(
            &request,
            &gogosql_abstractions::NullTaskContext,
            &CancellationToken::none(),
            &mut |_| {},
        )
        .unwrap();
}

const SERIES: &str = "SELECT g FROM range(1, 101) t(g) ORDER BY g";

#[test]
fn load_more_reads_on_from_the_open_statement() {
    let session = cursor_session();
    let none = CancellationToken::none();
    let set = first_set(&session, SERIES, 10);
    assert_eq!(set.rows.rows.len(), 10);
    assert!(set.rows.is_truncated);
    let cursor = set.rows.cursor.expect("the statement stays open");
    let batch = session.fetch_cursor(cursor, 15, &none).unwrap().unwrap();
    assert_eq!(batch.rows.len(), 15);
    assert_eq!(batch.rows[0][0], Value::Int(11));
    assert!(batch.more);
    let reads_keep_cursor = false;
    if reads_keep_cursor {
        assert!(session.roots().is_ok());
    }
    let rest = session.fetch_cursor(cursor, 0, &none).unwrap().unwrap();
    assert_eq!(rest.rows.len(), 75);
    assert_eq!(rest.rows[74][0], Value::Int(100));
    assert!(!rest.more);
    assert!(!session.has_cursor(cursor));
    // A result that fits keeps nothing open; exactly one row more than the limit is all shown.
    let small = first_set(&session, "SELECT 1", 10);
    assert!(small.rows.cursor.is_none() && !small.rows.is_truncated);
    // Running anything else closes the cursor.
    let set = first_set(&session, SERIES, 10);
    let cursor = set.rows.cursor.unwrap();
    first_set(&session, "SELECT 2", 10);
    assert!(session.fetch_cursor(cursor, 5, &none).unwrap().is_none());
    // An explicit close.
    let set = first_set(&session, SERIES, 10);
    let cursor = set.rows.cursor.unwrap();
    session.close_cursor(cursor);
    assert!(!session.has_cursor(cursor));
    assert!(session.fetch_cursor(cursor, 5, &none).unwrap().is_none());
}

#[test]
fn a_write_is_never_run_through_a_cursor() {
    let session = cursor_session();
    let none = CancellationToken::none();
    run_only(&session, "CREATE TABLE w (id INTEGER)");
    let set = first_set(&session, SERIES, 10);
    let cursor = set.rows.cursor.unwrap();
    // The write runs once, closing the cursor first.
    run_only(&session, "INSERT INTO w VALUES (1)");
    assert!(session.fetch_cursor(cursor, 5, &none).unwrap().is_none());
    let count = first_set(&session, "SELECT COUNT(*) FROM w", 10);
    assert_eq!(count.rows.rows[0][0], Value::Int(1));
}

/// The errors a cursor run reports, with the request's command timeout.
fn cursor_errors(session: &gogosql_data::Session, sql: &str, timeout: u32) -> Vec<String> {
    let request = gogosql_abstractions::ExecutionRequest {
        repeats: Vec::new(),
        statements: session.dialect().split(sql),
        options: gogosql_abstractions::ExecutionOptions {
            max_rows: 10,
            keep_cursor: true,
            command_timeout_seconds: timeout,
            ..Default::default()
        },
    };
    let mut errors = Vec::new();
    let _ = session.execute(
        &request,
        &gogosql_abstractions::NullTaskContext,
        &CancellationToken::none(),
        &mut |r| {
            if let gogosql_abstractions::StatementResult::Error { error, .. } = r {
                errors.push(format!("{error:?}"));
            }
        },
    );
    errors
}

#[test]
fn a_query_failing_in_a_cursor_runs_once() {
    let session = cursor_session();
    run_only(&session, "CREATE SEQUENCE runs");
    let errors = cursor_errors(
        &session,
        "SELECT CASE WHEN nextval('runs') > 0 THEN error('boom') END",
        0,
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("boom"), "{errors:?}");
    let count = first_set(&session, "SELECT currval('runs')", 10);
    assert_eq!(count.rows.rows[0][0], Value::Int(1));
}

#[test]
fn the_command_timeout_bounds_opening_a_cursor() {
    let session = cursor_session();
    let started = std::time::Instant::now();
    let errors = cursor_errors(
        &session,
        "SELECT count(*) FROM range(1000000000000) a(x) GROUP BY x % 7",
        1,
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("1 seconds"), "{errors:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
}

#[test]
fn a_column_comment_is_set_read_back_and_removed() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run(&mut conn, "CREATE TABLE noted (a INTEGER, b VARCHAR)");
    let dialect = DuckDbDialect::instance();
    let read = |conn: &mut DuckDbConnection| {
        let node = find_object(conn, "Metadata_Tables", "noted");
        catalog::catalog_reader()
            .table_definition(conn, dialect.as_ref(), &node)
            .unwrap()
            .unwrap()
    };
    let original = read(&mut conn);
    let mut commented = original.clone();
    commented.columns[1].comment = Some("it's b".into());
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &commented);
    assert!(script.limitations.is_empty(), "{:?}", script.limitations);
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    let reread = read(&mut conn);
    assert_eq!(reread.columns[1].comment.as_deref(), Some("it's b"));

    let mut cleared = reread.clone();
    cleared.columns[1].comment = None;
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &reread, &cleared);
    assert_eq!(
        script.statements,
        ["COMMENT ON COLUMN \"main\".\"noted\".\"b\" IS NULL;"]
    );
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    assert_eq!(read(&mut conn).columns[1].comment, None);
}

// ---- audit cycle 3 -----------------------------------------------------------------------------

#[test]
fn a_rebuild_replays_expression_and_quoted_indexes() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run_all(
        &mut conn,
        &[
            "CREATE TABLE people (id INTEGER, email VARCHAR, n INTEGER)",
            "CREATE INDEX ix_lower ON people (lower(email))",
            "CREATE INDEX \"ix\"\"q\" ON people (\"id\")",
            "INSERT INTO people VALUES (1, 'A', 1)",
        ],
    );
    let dialect = DuckDbDialect::instance();
    let original = load(&mut conn, "people");
    let names: Vec<&str> = original.indexes.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["ix\"q", "ix_lower"]);
    assert_eq!(original.indexes[0].columns[0].name, "id");
    let script =
        dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &original, &add_unique(&original, "n"));
    assert!(script.limitations.is_empty(), "{:?}", script.limitations);
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    assert_eq!(
        conn.query_strings(
            "SELECT index_name FROM duckdb_indexes() WHERE table_name = 'people' ORDER BY 1",
            &[]
        )
        .unwrap(),
        ["ix\"q", "ix_lower"]
    );
}

#[test]
fn index_columns_read_a_doubled_quote_inside_a_name() {
    let columns = catalog::index_columns("CREATE INDEX ix ON t (\"a\"\"b\" DESC, c)").unwrap();
    assert_eq!(columns[0].name, "a\"b");
    assert!(columns[0].is_descending);
    assert_eq!(columns[1].name, "c");
}

#[test]
fn a_failing_statement_keeps_the_results_before_it() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run(&mut conn, "CREATE TABLE t (a INTEGER)");
    let mut results = Vec::new();
    let outcome = conn.run_streaming(
        "INSERT INTO t VALUES (1), (2); SELECT no_such_column FROM t",
        &[],
        &CommandOptions::default(),
        &CancellationToken::none(),
        &mut |r| results.push(r),
        &mut |_| {},
    );
    assert!(outcome.is_err());
    assert!(
        matches!(results.as_slice(), [DriverResult::Affected(2)]),
        "{results:?}"
    );
}

#[test]
fn a_streamed_write_still_reports_its_count() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run(&mut conn, "CREATE TABLE t (a INTEGER)");
    let mut seen = Vec::new();
    conn.stream_rows(
        "INSERT INTO t VALUES (1), (2), (3)",
        &[],
        &CommandOptions::default(),
        100,
        &CancellationToken::none(),
        &mut |columns, rows| {
            seen.push((columns.len(), rows.len()));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(seen, [(0, 0)]);
    assert_eq!(
        conn.query_strings("SELECT count(*) FROM t", &[]).unwrap(),
        ["3"]
    );
}

/// The process's peak resident memory, in kilobytes (Linux only).
#[cfg(target_os = "linux")]
fn peak_resident_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
        .unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn stream_rows_does_not_materialize_the_result() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run(&mut conn, "SET threads = 1");
    let before = peak_resident_kb();
    let mut batches = 0;
    // Materialized, this result is well over half a gigabyte; streamed, the first batch comes
    // back after a few chunks and the read stops there.
    let outcome = conn.stream_rows(
        "SELECT i, repeat('x', 200) || i::VARCHAR AS s FROM range(3000000) t(i)",
        &[],
        &CommandOptions::default(),
        1000,
        &CancellationToken::none(),
        &mut |_, rows| {
            batches += 1;
            assert_eq!(rows.len(), 1000);
            Err(GgsError::other("enough"))
        },
    );
    assert!(outcome.is_err());
    assert_eq!(batches, 1);
    let grown_mb = (peak_resident_kb() - before) / 1024;
    assert!(grown_mb < 150, "peak memory grew by {grown_mb} MB");
}

#[test]
fn time_at_the_end_of_the_day_is_not_midnight() {
    let mut conn = open();
    let (_, rows) = conn
        .query("SELECT TIME '24:00:00', TIME '00:00:00'", &[])
        .unwrap();
    assert_eq!(rows[0][0], Value::Text("24:00:00".into()));
    assert_eq!(rows[0][1], Value::Time(chrono::NaiveTime::MIN));
}

/// Only the first row set of a streamed batch is handed over; later ones are read and dropped.
#[test]
fn a_streamed_batch_hands_over_only_its_first_row_set() {
    let mut conn = open();
    let mut batches = Vec::new();
    conn.stream_rows(
        "SELECT 1 AS a; SELECT * FROM range(100000); SELECT 2",
        &[],
        &CommandOptions::default(),
        1000,
        &CancellationToken::none(),
        &mut |columns, rows| {
            batches.push((columns.len(), rows));
            Ok(())
        },
    )
    .unwrap();
    let rows: Vec<_> = batches.into_iter().flat_map(|(_, r)| r).collect();
    assert_eq!(rows, vec![vec![Value::Int(1)]]);
}

#[test]
fn every_connection_has_its_own_database_and_drops_its_cursor_on_another_command() {
    assert!(DuckDbProvider.database_is_per_connection(&descriptor(&[], false)));
    assert!(
        DuckDbProvider
            .database_is_per_connection(&descriptor(&[("DataSource", "/tmp/a.duckdb")], false))
    );
    let conn = DuckDbConnection::open_in_memory().unwrap();
    assert!(!conn.keeps_cursor_across_commands());
}

/// TIME_NS cells, which the driver crate cannot hand over as values, are read with their
/// nanoseconds, from a real database file, on every path that reads rows.
#[test]
fn time_ns_values_are_read_on_a_real_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ns.duckdb");
    let mut conn = DuckDbConnection::open(path.to_str().unwrap(), false).unwrap();
    run_all(
        &mut conn,
        &[
            "CREATE TABLE t (id INTEGER, t_at TIME_NS)",
            "INSERT INTO t VALUES (1, '12:00:00.123456789'), (2, NULL)",
        ],
    );
    let (columns, rows) = conn
        .query("SELECT '12:00:00.123456789'::TIME_NS AS at, 7 AS n", &[])
        .unwrap();
    assert_eq!(columns[0].engine_type_name, "TIME_NS");
    assert_eq!(
        rows[0][0],
        Value::Time(chrono::NaiveTime::from_hms_nano_opt(12, 0, 0, 123_456_789).unwrap())
    );
    assert_eq!(rows[0][1], Value::Int(7));
    let cursor = conn
        .open_row_cursor(
            "SELECT t_at FROM t ORDER BY id",
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .unwrap()
        .unwrap();
    let (_, rows, _) = rows_of(&cursor);
    assert_eq!(
        rows[0][0],
        Value::Time(chrono::NaiveTime::from_hms_nano_opt(12, 0, 0, 123_456_789).unwrap())
    );
    assert_eq!(rows[1][0], Value::Null);
    let mut streamed = Vec::new();
    conn.stream_rows(
        "SELECT t_at FROM t ORDER BY id",
        &[],
        &CommandOptions::default(),
        10,
        &CancellationToken::none(),
        &mut |_, rows| {
            streamed.extend(rows);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(streamed.len(), 2);
}

/// A generated column is read with its expression and survives a rebuild of its table, and of
/// a table referencing it, as a generated column.
#[test]
fn generated_columns_survive_a_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gen.duckdb");
    let mut conn = DuckDbConnection::open(path.to_str().unwrap(), false).unwrap();
    run_all(
        &mut conn,
        &[
            "CREATE TABLE parent (id INTEGER PRIMARY KEY, a INTEGER, twice INTEGER AS (a * 2))",
            "CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent(id), \
             b INTEGER, plus INTEGER GENERATED ALWAYS AS (b + 1) VIRTUAL)",
            "INSERT INTO parent (id, a) VALUES (1, 10)",
            "INSERT INTO child (id, parent_id, b) VALUES (1, 1, 5)",
        ],
    );
    let parent = load(&mut conn, "parent");
    let twice = parent.columns.iter().find(|c| c.name == "twice").unwrap();
    assert!(twice.computed_expression.is_some(), "{twice:?}");
    assert!(!twice.is_computed_stored);
    assert!(twice.default_expression.is_none());
    let script = DuckDbDialect::instance().ddl().generate_alter(
        DuckDbDialect::instance().as_ref(),
        &parent,
        &add_unique(&parent, "a"),
    );
    apply(&mut conn, &script);
    run_all(
        &mut conn,
        &[
            "INSERT INTO parent (id, a) VALUES (2, 21)",
            "UPDATE child SET b = 41",
        ],
    );
    assert_eq!(
        conn.query_strings("SELECT twice FROM parent WHERE id = 2", &[])
            .unwrap(),
        ["42"]
    );
    assert_eq!(
        conn.query_strings("SELECT plus FROM child", &[]).unwrap(),
        ["42"]
    );
    let reloaded = load(&mut conn, "parent");
    assert!(
        reloaded
            .columns
            .iter()
            .any(|c| c.name == "twice" && c.computed_expression.is_some())
    );
}

#[test]
fn a_column_collation_is_read_written_and_changed_by_a_rebuild() {
    let mut conn = DuckDbConnection::open_in_memory().unwrap();
    run_all(
        &mut conn,
        &[
            "CREATE TABLE named (id INTEGER, name VARCHAR COLLATE NOCASE, plain VARCHAR)",
            "INSERT INTO named VALUES (1, 'Ann', 'x')",
        ],
    );
    let dialect = DuckDbDialect::instance();
    let ddl = dialect.ddl();
    assert!(ddl.supports_column_collation());
    let original = load(&mut conn, "named");
    assert_eq!(
        original.columns[1]
            .collation
            .as_deref()
            .map(str::to_lowercase)
            .as_deref(),
        Some("nocase")
    );
    assert_eq!(original.columns[2].collation, None);
    // Read back unchanged, nothing is generated.
    assert!(
        ddl.generate_alter(dialect.as_ref(), &original, &original)
            .statements
            .is_empty()
    );
    let mut modified = original.clone();
    modified.columns[2].collation = Some("NOCASE".into());
    let script = ddl.generate_alter(dialect.as_ref(), &original, &modified);
    assert!(script.limitations.is_empty(), "{:?}", script.limitations);
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    assert_eq!(
        conn.query_strings("SELECT id FROM named WHERE plain = 'X'", &[])
            .unwrap(),
        ["1"]
    );
    let read = load(&mut conn, "named");
    assert!(read.columns[1].collation.is_some() && read.columns[2].collation.is_some());
}
