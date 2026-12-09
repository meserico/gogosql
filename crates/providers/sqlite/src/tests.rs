//! SQLite end to end: catalogue, execution plans, result identity, dialect and the provider
//! contract, run against an in-memory database through the adapter itself.

use super::*;
use gogosql_abstractions::{
    ConnectionParameterKind, MetadataNode, MetadataNodeKind, ResultEditability, ScriptKind, Value,
    ValueKind,
};
use gogosql_data::{CommandOptions, DriverResult};
use std::collections::BTreeMap;

fn descriptor(parameters: &[(&str, &str)], read_only: bool) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "test".into(),
        provider_id: ProviderId::new(PROVIDER_KEY),
        parameters: parameters
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<BTreeMap<_, _>>(),
        environment: Default::default(),
        is_read_only: read_only,
    }
}

fn open() -> SqliteConnection {
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    run(
        &mut conn,
        "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, age INTEGER);
         INSERT INTO people (name, age) VALUES ('Ada', 36), ('Grace', 45), ('Alan', 41);
         CREATE VIEW adults AS SELECT * FROM people WHERE age >= 18;",
    );
    conn
}

fn run(conn: &mut SqliteConnection, sql: &str) -> Vec<DriverResult> {
    conn.run(
        sql,
        &[],
        &CommandOptions::default(),
        &CancellationToken::none(),
    )
    .unwrap()
    .0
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

// ---- dialect -----------------------------------------------------------------------------------

#[test]
fn the_dialect_quotes_and_escapes() {
    let d = SqliteDialect::instance();
    assert_eq!(d.quote_identifier("odd name"), "\"odd name\"");
    assert_eq!(d.quote_identifier("a\"b"), "\"a\"\"b\"");
    assert_eq!(d.escape_literal("it's"), "'it''s'");
    assert_eq!(d.parameter_reference("p0"), "@p0");
    assert!(d.supports_as_for_table_alias());
    assert!(d.keywords().contains(&"SELECT"));
    assert!(d.keywords().iter().all(|k| k.to_ascii_uppercase() == *k));
}

#[test]
fn a_flag_is_written_as_an_integer() {
    let d = SqliteDialect::instance();
    assert_eq!(d.format_literal(&Value::Bool(true)), "1");
    assert_eq!(d.format_literal(&Value::Bool(false)), "0");
    assert_eq!(d.format_literal(&Value::Bytes(vec![0xAB, 0x01])), "X'AB01'");
}

#[test]
fn inferred_types_use_sqlite_affinities() {
    use gogosql_abstractions::InferredColumnType as T;
    let d = SqliteDialect::instance();
    assert_eq!(d.column_type_name(T::WholeNumber), "INTEGER");
    assert_eq!(d.column_type_name(T::Boolean), "INTEGER");
    assert_eq!(d.column_type_name(T::FractionalNumber), "REAL");
    assert_eq!(d.column_type_name(T::Date), "TEXT");
}

#[test]
fn the_row_limited_select_trails_a_limit() {
    let d = SqliteDialect::instance();
    assert_eq!(
        d.build_row_limited_select("\"t\"", 5),
        "SELECT *\nFROM \"t\"\nLIMIT 5;"
    );
}

#[test]
fn sqlite_drops_the_view_before_writing_it_again() {
    let script = SqliteDialect::instance().write_view_replace(
        None,
        "v_orders",
        "CREATE VIEW v_orders AS SELECT 1 AS n",
    );
    assert!(script.starts_with("DROP VIEW IF EXISTS"));
    assert!(script.find("DROP VIEW").unwrap() < script.find("CREATE VIEW").unwrap());
    assert!(script.contains("SELECT 1 AS n"));
}

// ---- provider contract -------------------------------------------------------------------------

#[test]
fn the_connection_form_has_the_expected_fields() {
    let params = SqliteProvider.connection_parameters();
    assert_eq!(params.len(), 2);
    assert_eq!(params[0].name, "DataSource");
    assert_eq!(params[0].kind, ConnectionParameterKind::FilePath);
    assert!(params[0].is_required);
    assert_eq!(params[1].name, "Mode");
    assert_eq!(params[1].kind, ConnectionParameterKind::Choice);
    assert_eq!(params[1].default_value, Some("ReadWriteCreate"));
    assert_eq!(params[1].allowed_values.len(), 4);
    assert!(
        params
            .iter()
            .all(|p| p.display_name_key.starts_with("Connection_"))
    );
    assert!(SqliteProvider.display_name_key().starts_with("Provider_"));
    assert_eq!(SqliteProvider.dialect().provider_id(), SqliteProvider.id());
}

#[test]
fn a_read_only_connection_is_pushed_down_to_the_engine() {
    let text = SqliteProvider.describe_connection(&descriptor(&[("DataSource", "x.db")], true));
    assert!(text.contains("ReadOnly"));
    let text = SqliteProvider.describe_connection(&descriptor(
        &[("DataSource", "x.db"), ("Mode", "Memory")],
        false,
    ));
    assert!(text.contains("Memory"));
}

#[test]
fn a_read_only_file_refuses_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ro.db");
    let path = path.to_string_lossy().to_string();
    {
        let mut conn = SqliteProvider
            .connect(
                &descriptor(&[("DataSource", &path)], false),
                &CancellationToken::none(),
            )
            .unwrap();
        conn.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)", &[])
            .unwrap();
    }
    let mut conn = SqliteProvider
        .connect(
            &descriptor(&[("DataSource", &path)], true),
            &CancellationToken::none(),
        )
        .unwrap();
    SqliteProvider.apply_read_only(conn.as_mut()).unwrap();
    assert!(conn.execute("INSERT INTO t VALUES (1)", &[]).is_err());
    assert!(conn.query("SELECT * FROM t", &[]).is_ok());
}

// ---- driver ------------------------------------------------------------------------------------

#[test]
fn select_produces_columns_and_rows() {
    let mut conn = open();
    let results = run(&mut conn, "SELECT name, age FROM people ORDER BY name");
    let (columns, rows, truncated) = rows_of(&results[0]);
    assert_eq!(columns.len(), 2);
    assert_eq!(columns[0].name, "name");
    assert_eq!(columns[0].kind, ValueKind::Text);
    assert_eq!(columns[1].kind, ValueKind::Int);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0][0], Value::Text("Ada".into()));
    assert!(!truncated);
}

#[test]
fn values_round_trip_by_storage_class() {
    let mut conn = open();
    let params = vec![
        ("@i".to_string(), Value::Int(-7)),
        ("@f".to_string(), Value::Float(2.5)),
        ("@t".to_string(), Value::Text("héllo".into())),
        ("@b".to_string(), Value::Bytes(vec![0, 1, 255])),
        ("@n".to_string(), Value::Null),
        ("@flag".to_string(), Value::Bool(true)),
    ];
    let (_, rows) = conn
        .query("SELECT @i, @f, @t, @b, @n, @flag", &params)
        .unwrap();
    assert_eq!(
        rows[0],
        vec![
            Value::Int(-7),
            Value::Float(2.5),
            Value::Text("héllo".into()),
            Value::Bytes(vec![0, 1, 255]),
            Value::Null,
            Value::Int(1)
        ]
    );
}

#[test]
fn a_missing_parameter_is_refused() {
    let mut conn = open();
    match conn.query("SELECT @nothing", &[]) {
        Err(gogosql_abstractions::GgsError::Detailed(detail)) => {
            assert_eq!(detail.code.as_deref(), Some("GGS-SES-0011"));
            assert_eq!(detail.message_key, "DataError_MissingParameters");
            assert_eq!(detail.message_arguments[0], "@nothing");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_rebuild_keeps_a_trigger_whose_on_clause_spells_the_table_in_another_case() {
    use gogosql_data::DriverConnection;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("case.db");
    let mut conn =
        SqliteConnection::open(path.to_str().unwrap(), OpenMode::ReadWriteCreate).unwrap();
    run(
        &mut conn,
        "CREATE TABLE Orders (id INTEGER PRIMARY KEY, qty INT CONSTRAINT ck CHECK (qty > 0));
         CREATE TABLE audit (n INT);
         CREATE TRIGGER orders_ins AFTER INSERT ON orders BEGIN INSERT INTO audit VALUES (NEW.qty); END;",
    );
    let dialect = SqliteDialect::instance();
    let node = find(&mut conn, "Orders", MetadataNodeKind::Table);
    let original = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &node)
        .unwrap()
        .unwrap();
    assert_eq!(original.triggers.len(), 1);
    let mut modified = original.clone();
    modified.constraints[0].expression = "qty > 1".into();
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    run(&mut conn, "INSERT INTO Orders (qty) VALUES (4)");
    assert_eq!(
        conn.query_strings("SELECT n FROM audit", &[]).unwrap(),
        ["4"]
    );
}

#[test]
fn update_reports_the_rows_it_changed_and_ddl_none() {
    let mut conn = open();
    assert_eq!(
        conn.execute("UPDATE people SET age = age + 1 WHERE age > 40", &[])
            .unwrap(),
        2
    );
    assert_eq!(
        conn.execute("CREATE TABLE scratch (id INTEGER)", &[])
            .unwrap(),
        0
    );
}

#[test]
fn a_batch_returns_every_outcome() {
    let mut conn = open();
    let results = run(
        &mut conn,
        "SELECT 1; UPDATE people SET age = 1 WHERE id = 1; SELECT 2",
    );
    assert_eq!(results.len(), 3);
    assert!(matches!(results[1], DriverResult::Affected(1)));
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
            "SELECT * FROM people",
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
        Err(GgsError::Database {
            message,
            engine_code,
            ..
        }) => {
            assert!(message.contains("does_not_exist"));
            assert_eq!(engine_code.as_deref(), Some("1"));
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
        std::thread::sleep(std::time::Duration::from_millis(150));
        canceller.cancel();
    });
    let outcome = conn.run(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT count(*) FROM n",
        &[],
        &CommandOptions::default(),
        &token,
    );
    worker.join().unwrap();
    assert!(matches!(outcome, Err(GgsError::Cancelled)), "{outcome:?}");
    // The connection stays usable after an interrupt.
    assert!(conn.query("SELECT 1", &[]).is_ok());
}

#[test]
fn the_cancel_handle_interrupts_from_another_thread() {
    let mut conn = open();
    let handle = conn.cancel_handle().unwrap();
    let worker = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        handle();
    });
    let outcome = conn.query(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT count(*) FROM n",
        &[],
    );
    worker.join().unwrap();
    assert!(outcome.is_err());
}

#[test]
fn server_info_names_sqlite() {
    let mut conn = open();
    let info = conn.server_info().unwrap();
    assert_eq!(info.product_name, "SQLite");
    assert!(info.parsed_version.is_some());
    assert_eq!(info.database_name, "main");
}

#[test]
fn transactions_commit_and_roll_back() {
    let mut conn = open();
    conn.begin().unwrap();
    conn.execute("DELETE FROM people", &[]).unwrap();
    conn.rollback().unwrap();
    assert_eq!(
        conn.query_strings("SELECT count(*) FROM people", &[])
            .unwrap(),
        vec!["3"]
    );
    conn.begin().unwrap();
    conn.execute("DELETE FROM people WHERE id = 1", &[])
        .unwrap();
    conn.commit().unwrap();
    assert_eq!(
        conn.query_strings("SELECT count(*) FROM people", &[])
            .unwrap(),
        vec!["2"]
    );
}

// ---- result origin (what the identity resolver reads) -----------------------------------------

fn origin_test_connection() -> SqliteConnection {
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    run(
        &mut conn,
        "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
         CREATE TABLE pets (id INTEGER PRIMARY KEY AUTOINCREMENT, owner_id INTEGER, name TEXT);
         CREATE TABLE no_key (a TEXT, b TEXT);
         INSERT INTO people VALUES (1, 'Ada'), (2, 'Grace');
         INSERT INTO pets (owner_id, name) VALUES (1, 'Byron');
         INSERT INTO no_key VALUES ('x', 'y');",
    );
    conn
}

fn columns_of(conn: &mut SqliteConnection, sql: &str) -> Vec<gogosql_data::DriverColumn> {
    conn.query(sql, &[]).unwrap().0
}

#[test]
fn a_table_column_reports_its_origin_and_key() {
    let mut conn = origin_test_connection();
    let columns = columns_of(&mut conn, "SELECT id, name AS label FROM people");
    let id = columns[0].origin.as_ref().unwrap();
    assert_eq!(
        (id.catalog.as_deref(), id.table.as_str(), id.column.as_str()),
        (Some("main"), "people", "id")
    );
    assert!(id.is_key);
    let name = columns[1].origin.as_ref().unwrap();
    assert_eq!(name.column, "name");
    assert_eq!(columns[1].name, "label");
    assert!(!name.is_key);
}

#[test]
fn autoincrement_is_reported_by_the_engine() {
    let mut conn = origin_test_connection();
    let columns = columns_of(&mut conn, "SELECT id FROM pets");
    assert!(columns[0].origin.as_ref().unwrap().is_auto_increment);
}

#[test]
fn an_expression_has_no_origin() {
    let mut conn = origin_test_connection();
    let columns = columns_of(&mut conn, "SELECT 1 + 1 AS total, count(*) FROM people");
    assert!(columns.iter().all(|c| c.origin.is_none()));
}

fn identity_of(
    conn: &mut SqliteConnection,
    sql: &str,
    read_only: bool,
) -> gogosql_abstractions::ResultIdentity {
    let (results, _) = conn
        .run(
            sql,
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
        panic!("no rows")
    };
    gogosql_data::identity::resolve(
        columns,
        *describes_source,
        &descriptor(&[("DataSource", ":memory:")], read_only),
        SqliteDialect::instance().as_ref(),
    )
}

#[test]
fn identity_of_sqlite_results() {
    let mut conn = origin_test_connection();

    let editable = identity_of(&mut conn, "SELECT id, name FROM people", false);
    assert!(editable.is_editable());
    assert_eq!(
        editable.qualified_name.as_deref(),
        Some("\"main\".\"people\"")
    );
    assert!(editable.key_ordinals.contains(&0));
    assert!(editable.writable_ordinals.contains(&1));

    assert_eq!(
        identity_of(&mut conn, "SELECT a, b FROM no_key", false).reason,
        ResultEditability::NoKey
    );
    assert_eq!(
        identity_of(
            &mut conn,
            "SELECT people.id, pets.name FROM people JOIN pets ON pets.owner_id = people.id",
            false
        )
        .reason,
        ResultEditability::MultipleTables
    );
    assert!(!identity_of(&mut conn, "SELECT 1 + 1 AS total", false).is_editable());
    assert!(
        !identity_of(&mut conn, "SELECT count(*) AS how_many FROM people", false).is_editable()
    );
    assert_eq!(
        identity_of(&mut conn, "SELECT name FROM people", false).reason,
        ResultEditability::NoKey
    );
    assert_eq!(
        identity_of(&mut conn, "SELECT id, name FROM people", true).reason,
        ResultEditability::ReadOnlyConnection
    );
}

// ---- catalogue ---------------------------------------------------------------------------------

fn catalogue_connection() -> SqliteConnection {
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    run(
        &mut conn,
        "CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
         CREATE TABLE books (
             id INTEGER PRIMARY KEY,
             author_id INTEGER NOT NULL REFERENCES authors(id) ON DELETE CASCADE,
             title TEXT NOT NULL,
             published INTEGER DEFAULT 0
         );
         CREATE UNIQUE INDEX ix_books_title ON books (title);
         CREATE VIEW recent_books AS SELECT * FROM books WHERE published = 1;
         CREATE TRIGGER books AFTER INSERT ON books BEGIN SELECT 1; END;",
    );
    conn
}

fn find(conn: &mut SqliteConnection, name: &str, kind: MetadataNodeKind) -> MetadataNode {
    let dialect = SqliteDialect::instance();
    let reader = SqliteCatalogReader;
    let roots = reader
        .roots(conn, dialect.as_ref(), &descriptor(&[], false))
        .unwrap();
    for root in roots {
        let children = reader.children(conn, dialect.as_ref(), &root).unwrap();
        if let Some(found) = children
            .into_iter()
            .find(|c| c.name == name && c.kind == kind)
        {
            return found;
        }
    }
    panic!("no catalogue object named {name}");
}

#[test]
fn the_tree_has_the_four_folders_and_their_objects() {
    let mut conn = catalogue_connection();
    let dialect = SqliteDialect::instance();
    let roots = SqliteCatalogReader
        .roots(&mut conn, dialect.as_ref(), &descriptor(&[], false))
        .unwrap();
    let ids: Vec<_> = roots.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "folder:tables",
            "folder:views",
            "folder:indexes",
            "folder:triggers"
        ]
    );
    assert_eq!(
        roots[0].display_name_key.as_deref(),
        Some("Metadata_Tables")
    );

    let books = find(&mut conn, "books", MetadataNodeKind::Table);
    assert_eq!(books.id, "folder:tables/books");
    assert_eq!(books.qualified_name.as_deref(), Some("\"books\""));
    assert!(books.has_children);

    let columns = SqliteCatalogReader
        .children(&mut conn, dialect.as_ref(), &books)
        .unwrap();
    assert_eq!(columns.len(), 4);
    assert_eq!(columns[0].id, "folder:tables/books/col:id");
    assert_eq!(columns[0].annotation.as_deref(), Some("INTEGER PK"));
    assert_eq!(columns[2].annotation.as_deref(), Some("TEXT NOT NULL"));

    let index = find(&mut conn, "ix_books_title", MetadataNodeKind::Index);
    assert!(!index.has_children);
    find(&mut conn, "recent_books", MetadataNodeKind::View);
}

#[test]
fn table_details_list_columns_indexes_and_foreign_keys() {
    let mut conn = catalogue_connection();
    let dialect = SqliteDialect::instance();
    let books = find(&mut conn, "books", MetadataNodeKind::Table);
    let detail = SqliteCatalogReader
        .detail(&mut conn, dialect.as_ref(), &books)
        .unwrap()
        .unwrap();

    let columns = detail
        .tables
        .iter()
        .find(|t| t.title_key == "Detail_Columns")
        .unwrap();
    assert_eq!(columns.rows.len(), 4);
    assert_eq!(columns.rows[0][0], "id");
    assert_eq!(columns.rows[0][4], "PK");
    assert_eq!(
        columns.rows.iter().find(|r| r[0] == "title").unwrap()[2],
        "NO"
    );
    assert_eq!(
        columns.rows.iter().find(|r| r[0] == "published").unwrap()[3],
        "0"
    );

    let indexes = detail
        .tables
        .iter()
        .find(|t| t.title_key == "Detail_Indexes")
        .unwrap();
    let index = indexes
        .rows
        .iter()
        .find(|r| r[0] == "ix_books_title")
        .unwrap();
    assert_eq!(index[1], "title");
    assert_eq!(index[2], "UNIQUE");

    let keys = detail
        .tables
        .iter()
        .find(|t| t.title_key == "Detail_ForeignKeys")
        .unwrap();
    assert_eq!(keys.rows.len(), 1);
    assert_eq!(keys.rows[0][0], "author_id");
    assert_eq!(keys.rows[0][1], "authors");
    assert_eq!(keys.rows[0][2], "id");
    assert_eq!(keys.rows[0][4], "CASCADE");

    // The table's own statement, not the trigger that shares its name.
    assert!(detail.source.unwrap().starts_with("CREATE TABLE"));

    let authors = find(&mut conn, "authors", MetadataNodeKind::Table);
    let detail = SqliteCatalogReader
        .detail(&mut conn, dialect.as_ref(), &authors)
        .unwrap()
        .unwrap();
    assert!(
        !detail
            .tables
            .iter()
            .any(|t| t.title_key == "Detail_ForeignKeys")
    );

    let view = find(&mut conn, "recent_books", MetadataNodeKind::View);
    let detail = SqliteCatalogReader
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

#[test]
fn a_folder_has_no_details() {
    let mut conn = catalogue_connection();
    let dialect = SqliteDialect::instance();
    let roots = SqliteCatalogReader
        .roots(&mut conn, dialect.as_ref(), &descriptor(&[], false))
        .unwrap();
    assert!(
        SqliteCatalogReader
            .detail(&mut conn, dialect.as_ref(), &roots[0])
            .unwrap()
            .is_none()
    );
}

#[test]
fn the_table_definition_reads_keys_indexes_foreign_keys_and_autoincrement() {
    let mut conn = catalogue_connection();
    run(
        &mut conn,
        "CREATE TABLE numbered (id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT)",
    );
    let dialect = SqliteDialect::instance();

    let books = find(&mut conn, "books", MetadataNodeKind::Table);
    let table = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &books)
        .unwrap()
        .unwrap();
    assert_eq!(table.columns.len(), 4);
    let id = &table.columns[0];
    assert!(id.is_primary_key && !id.is_nullable);
    assert_eq!(id.key_ordinal, Some(1));
    assert!(id.identity.is_none());
    assert_eq!(table.columns[3].default_expression.as_deref(), Some("0"));
    assert_eq!(table.indexes.len(), 1);
    assert_eq!(table.indexes[0].name, "ix_books_title");
    assert!(table.indexes[0].is_unique);
    assert_eq!(table.foreign_keys.len(), 1);
    let key = &table.foreign_keys[0];
    assert_eq!(key.name, "fk_books_0");
    assert_eq!(key.columns, ["author_id"]);
    assert_eq!(key.referenced_table, "authors");
    assert_eq!(key.referenced_columns, ["id"]);
    assert_eq!(
        key.on_delete,
        gogosql_abstractions::ForeignKeyAction::Cascade
    );

    let numbered = find(&mut conn, "numbered", MetadataNodeKind::Table);
    let table = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &numbered)
        .unwrap()
        .unwrap();
    assert!(table.columns[0].identity.is_some());
    assert!(table.columns[1].identity.is_none());

    let view = find(&mut conn, "recent_books", MetadataNodeKind::View);
    assert!(
        SqliteCatalogReader
            .table_definition(&mut conn, dialect.as_ref(), &view)
            .unwrap()
            .is_none()
    );
}

// ---- scripts -----------------------------------------------------------------------------------

#[test]
fn the_create_script_is_the_statement_the_engine_stored_and_runs_again() {
    let mut conn = catalogue_connection();
    let dialect = SqliteDialect::instance();
    let books = find(&mut conn, "books", MetadataNodeKind::Table);
    let script = SqliteObjectScripter
        .script(&mut conn, dialect.as_ref(), &books, ScriptKind::Create)
        .unwrap()
        .unwrap();
    assert!(script.starts_with("CREATE TABLE"));
    assert!(script.ends_with(';'));

    // The trigger named like the table is scripted as a trigger, not as the table.
    let trigger = find(&mut conn, "books", MetadataNodeKind::Trigger);
    let trigger_script = SqliteObjectScripter
        .script(&mut conn, dialect.as_ref(), &trigger, ScriptKind::Create)
        .unwrap()
        .unwrap();
    assert!(
        trigger_script.starts_with("CREATE TRIGGER"),
        "{trigger_script}"
    );

    run(&mut conn, &format!("DROP TABLE books; {script}"));
    find(&mut conn, "books", MetadataNodeKind::Table);
}

#[test]
fn preview_and_drop_scripts() {
    let mut conn = catalogue_connection();
    let dialect = SqliteDialect::instance();
    let books = find(&mut conn, "books", MetadataNodeKind::Table);
    let preview = SqliteObjectScripter
        .script(&mut conn, dialect.as_ref(), &books, ScriptKind::SelectRows)
        .unwrap()
        .unwrap();
    assert_eq!(preview, "SELECT *\nFROM \"books\"\nLIMIT 200;");

    let view = find(&mut conn, "recent_books", MetadataNodeKind::View);
    let drop = SqliteObjectScripter
        .script(&mut conn, dialect.as_ref(), &view, ScriptKind::Drop)
        .unwrap()
        .unwrap();
    assert_eq!(drop, "DROP VIEW \"recent_books\";");
}

#[test]
fn scripting_is_refused_for_what_the_engine_cannot_describe() {
    let mut conn = catalogue_connection();
    let dialect = SqliteDialect::instance();
    let roots = SqliteCatalogReader
        .roots(&mut conn, dialect.as_ref(), &descriptor(&[], false))
        .unwrap();
    assert!(!SqliteObjectScripter.can_script(&roots[0], ScriptKind::Create));
    assert!(
        SqliteObjectScripter
            .script(&mut conn, dialect.as_ref(), &roots[0], ScriptKind::Create)
            .unwrap()
            .is_none()
    );

    // The index behind a UNIQUE constraint has no stored statement.
    run(&mut conn, "CREATE TABLE u (code TEXT UNIQUE)");
    let mut implicit = MetadataNode::new(
        "folder:indexes/sqlite_autoindex_u_1",
        "sqlite_autoindex_u_1",
        MetadataNodeKind::Index,
    );
    implicit.qualified_name = Some("\"sqlite_autoindex_u_1\"".into());
    assert!(
        SqliteObjectScripter
            .script(&mut conn, dialect.as_ref(), &implicit, ScriptKind::Create)
            .unwrap()
            .is_none()
    );
}

// ---- plans -------------------------------------------------------------------------------------

fn plan_connection() -> SqliteConnection {
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    run(
        &mut conn,
        "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, city TEXT);
         CREATE TABLE pets (id INTEGER PRIMARY KEY, owner_id INTEGER, name TEXT);
         CREATE INDEX pets_owner ON pets (owner_id);
         INSERT INTO people VALUES (1, 'Ada', 'London');
         INSERT INTO pets VALUES (1, 1, 'Byron');",
    );
    conn
}

fn explain(
    conn: &mut SqliteConnection,
    sql: &str,
) -> GgsResult<gogosql_abstractions::ExecutionPlan> {
    gogosql_data::PlanReader::explain(
        &SqlitePlanReader,
        conn,
        SqliteDialect::instance().as_ref(),
        sql,
        gogosql_data::PlanLimits::new(&gogosql_abstractions::CancellationToken::none(), 0),
    )
}

fn count(nodes: &[gogosql_abstractions::ExecutionPlanNode]) -> usize {
    nodes.iter().map(|n| 1 + count(&n.children)).sum()
}

#[test]
fn plans_come_from_the_engine() {
    let mut conn = plan_connection();
    assert!(SqliteProvider.plan_reader().is_some());

    let plan = explain(&mut conn, "SELECT * FROM people;").unwrap();
    assert!(plan.has_tree());
    assert!(plan.text.to_ascii_uppercase().contains("SCAN"));

    let plan = explain(&mut conn, "SELECT * FROM pets WHERE owner_id = 1").unwrap();
    assert!(plan.text.contains("pets_owner"));

    let plan = explain(
        &mut conn,
        "SELECT * FROM people JOIN pets ON pets.owner_id = people.id",
    )
    .unwrap();
    assert!(count(&plan.roots) > 1);

    assert!(explain(&mut conn, "SELECT * FROM nothing_at_all").is_err());
}

#[test]
fn explaining_does_not_run_the_statement() {
    let mut conn = plan_connection();
    explain(&mut conn, "DELETE FROM people").unwrap();
    assert_eq!(
        conn.query_strings("SELECT count(*) FROM people", &[])
            .unwrap(),
        vec!["1"]
    );
}

use gogosql_abstractions::GgsError;

// ---- DDL ---------------------------------------------------------------------------------------

mod ddl_tests {
    use super::*;
    use gogosql_abstractions::{
        ColumnDefinition, ColumnIdentity, InferredColumnType, TableDefinition,
    };

    fn sample(dialect: &dyn Dialect) -> TableDefinition {
        let ddl = dialect.ddl();
        let mut id = ColumnDefinition::new(
            "id",
            ddl.suggest_type_name(dialect, InferredColumnType::WholeNumber),
        );
        id.is_nullable = false;
        id.is_primary_key = true;
        let mut name = ColumnDefinition::new(
            "name",
            ddl.suggest_type_name(dialect, InferredColumnType::Text),
        );
        name.is_nullable = false;
        TableDefinition {
            name: "person".into(),
            columns: vec![id, name],
            ..Default::default()
        }
    }

    fn numbered(dialect: &dyn Dialect) -> TableDefinition {
        let ddl = dialect.ddl();
        let mut id = ColumnDefinition::new(
            "id",
            ddl.auto_increment_type_name()
                .map(str::to_string)
                .unwrap_or_else(|| ddl.suggest_type_name(dialect, InferredColumnType::WholeNumber)),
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

    /// Runs a script's statements in order on a fresh in-memory database prepared by `setup`.
    fn apply(setup: &str, script: &gogosql_abstractions::DdlScript) -> SqliteConnection {
        let mut conn = SqliteConnection::open_in_memory().unwrap();
        run(&mut conn, setup);
        for statement in &script.statements {
            run(&mut conn, statement);
        }
        conn
    }

    #[test]
    fn sqlite_rebuilds_the_table_to_change_a_column() {
        let dialect = SqliteDialect::instance();
        let original = sample(dialect.as_ref());
        let mut modified = original.clone();
        modified.columns[1].type_name = "INTEGER".into();
        modified.columns[1].is_nullable = false;
        let script = dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &original, &modified);
        assert!(script.limitations.is_empty(), "{:?}", script.limitations);
        let sql = script.to_script();
        assert!(sql.contains("person__ggs_rebuild"), "{sql}");
        let create = dialect
            .ddl()
            .generate_create(dialect.as_ref(), &original)
            .to_script();
        let mut conn = apply(
            &format!("{create}\nINSERT INTO person VALUES (1, '42');"),
            &script,
        );
        let results = run(&mut conn, "SELECT name, typeof(name) FROM person");
        let (_, rows, _) = rows_of(&results[0]);
        assert_eq!(rows[0][0], Value::Int(42));
        assert_eq!(rows[0][1], Value::Text("integer".into()));
        let results = run(
            &mut conn,
            "SELECT \"notnull\" FROM pragma_table_info('person') WHERE name = 'name'",
        );
        assert_eq!(rows_of(&results[0]).1[0][0], Value::Int(1));
    }

    #[test]
    fn sqlite_adds_and_renames_columns() {
        let dialect = SqliteDialect::instance();
        let original = sample(dialect.as_ref());
        let mut modified = original.clone();
        modified.columns[1].original_name = Some("name".into());
        modified.columns[1].name = "full_name".into();
        modified
            .columns
            .push(ColumnDefinition::new("age", "INTEGER"));
        let script = dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &original, &modified);
        assert!(script.limitations.is_empty(), "{:?}", script.limitations);
        let sql = script.to_script();
        assert!(
            sql.contains("RENAME COLUMN \"name\" TO \"full_name\""),
            "{sql}"
        );
        assert!(sql.contains("ADD COLUMN \"age\" INTEGER"), "{sql}");

        // And the engine takes it.
        let mut conn = SqliteConnection::open_in_memory().unwrap();
        run(
            &mut conn,
            &dialect
                .ddl()
                .generate_create(dialect.as_ref(), &original)
                .to_script(),
        );
        for statement in &script.statements {
            run(&mut conn, statement);
        }
    }

    #[test]
    fn sqlite_rebuilds_the_table_to_add_a_foreign_key() {
        let dialect = SqliteDialect::instance();
        let original = sample(dialect.as_ref());
        let mut modified = original.clone();
        modified
            .foreign_keys
            .push(gogosql_abstractions::ForeignKeyDefinition {
                deferral: Default::default(),
                match_kind: Default::default(),
                name: "fk_person_boss".into(),
                original_name: None,
                columns: vec!["id".into()],
                referenced_schema: None,
                referenced_table: "boss".into(),
                referenced_columns: vec!["id".into()],
                on_delete: Default::default(),
                on_update: Default::default(),
            });
        let script = dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &original, &modified);
        assert!(script.limitations.is_empty(), "{:?}", script.limitations);
        let create = dialect
            .ddl()
            .generate_create(dialect.as_ref(), &original)
            .to_script();
        let mut conn = apply(
            &format!(
                "CREATE TABLE boss (id INTEGER PRIMARY KEY); INSERT INTO boss VALUES (1);\n\
                 {create}\nINSERT INTO person VALUES (1, 'one');"
            ),
            &script,
        );
        let results = run(
            &mut conn,
            "SELECT \"table\" FROM pragma_foreign_key_list('person')",
        );
        assert_eq!(rows_of(&results[0]).1[0][0], Value::Text("boss".into()));
        let results = run(&mut conn, "SELECT name FROM person");
        assert_eq!(rows_of(&results[0]).1[0][0], Value::Text("one".into()));
    }

    #[test]
    fn sqlite_reports_a_column_comment_it_cannot_store() {
        let dialect = SqliteDialect::instance();
        let mut table = sample(dialect.as_ref());
        table.columns[1].comment = Some("the name".into());
        let script = dialect.ddl().generate_create(dialect.as_ref(), &table);
        assert!(script.has_statements());
        assert!(
            script
                .limitations
                .iter()
                .any(|l| l.message_key == "Ddl_CommentUnsupported")
        );
    }

    #[test]
    fn sqlite_numbers_the_row_id_and_declares_the_key_on_the_column() {
        let dialect = SqliteDialect::instance();
        let script = dialect
            .ddl()
            .generate_create(dialect.as_ref(), &numbered(dialect.as_ref()));
        assert!(script.limitations.is_empty(), "{:?}", script.limitations);
        let sql = script.to_script();
        assert!(sql.contains("INTEGER PRIMARY KEY AUTOINCREMENT"), "{sql}");
        // Declared on the column, the key must not be declared again as a constraint.
        assert!(!sql.contains("PRIMARY KEY ("), "{sql}");
    }

    #[test]
    fn numbering_off_the_key_is_reported() {
        let dialect = SqliteDialect::instance();
        let mut table = numbered(dialect.as_ref());
        table.columns[0].identity = None;
        table.columns[1].identity = Some(ColumnIdentity::default());
        let script = dialect.ddl().generate_create(dialect.as_ref(), &table);
        assert!(
            script
                .limitations
                .iter()
                .any(|l| l.message_key == "Ddl_AutoIncrementNeedsKey")
        );
    }

    #[test]
    fn the_designer_asks_what_sqlite_needs_to_number_a_column() {
        let dialect = SqliteDialect::instance();
        let ddl = dialect.ddl();
        assert!(ddl.supports_auto_increment());
        assert!(ddl.auto_increment_needs_primary_key());
        assert_eq!(ddl.auto_increment_type_name(), Some("INTEGER"));
        for kind in [
            InferredColumnType::Text,
            InferredColumnType::WholeNumber,
            InferredColumnType::FractionalNumber,
            InferredColumnType::Boolean,
            InferredColumnType::Date,
            InferredColumnType::DateTime,
        ] {
            assert!(
                !ddl.suggest_type_name(dialect.as_ref(), kind)
                    .trim()
                    .is_empty()
            );
        }
    }

    #[test]
    fn sqlite_fills_in_the_row_id_it_was_not_given() {
        let dialect = SqliteDialect::instance();
        let mut conn = SqliteConnection::open_in_memory().unwrap();
        run(
            &mut conn,
            &dialect
                .ddl()
                .generate_create(dialect.as_ref(), &numbered(dialect.as_ref()))
                .to_script(),
        );
        run(
            &mut conn,
            "INSERT INTO \"people\" (\"name\") VALUES ('Ada');",
        );
        run(
            &mut conn,
            "INSERT INTO \"people\" (\"name\") VALUES ('Grace');",
        );
        let keys = conn
            .query_strings("SELECT \"id\" FROM \"people\" ORDER BY \"id\"", &[])
            .unwrap();
        assert_eq!(keys, ["1", "2"]);
    }

    #[test]
    fn a_table_read_back_generates_no_change() {
        let dialect = SqliteDialect::instance();
        let mut conn = catalogue_connection();
        let books = find(&mut conn, "books", MetadataNodeKind::Table);
        let table = SqliteCatalogReader
            .table_definition(&mut conn, dialect.as_ref(), &books)
            .unwrap()
            .unwrap();
        let script = dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &table, &table);
        assert!(!script.has_statements(), "{:?}", script.statements);
        assert!(script.limitations.is_empty(), "{:?}", script.limitations);
    }
}

#[test]
fn a_failing_statement_keeps_the_results_streamed_before_it() {
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    let mut seen = Vec::new();
    let outcome = conn.run_streaming(
        "SELECT 1; SELECT * FROM missing_table;",
        &[],
        &CommandOptions::default(),
        &CancellationToken::none(),
        &mut |r| seen.push(r),
        &mut |_| {},
    );
    assert!(outcome.is_err());
    assert_eq!(seen.len(), 1);
}

#[test]
fn savepoints_undo_only_what_followed_them() {
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    conn.execute("CREATE TABLE t (id INTEGER)", &[]).unwrap();
    assert!(conn.supports_savepoints());
    conn.begin().unwrap();
    conn.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    conn.savepoint("ggs_grid").unwrap();
    conn.execute("INSERT INTO t VALUES (2)", &[]).unwrap();
    conn.rollback_to_savepoint("ggs_grid").unwrap();
    conn.release_savepoint("ggs_grid").unwrap();
    conn.commit().unwrap();
    assert_eq!(conn.query_strings("SELECT id FROM t", &[]).unwrap(), ["1"]);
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
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c",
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
fn autoincrement_is_read_as_a_keyword_only() {
    use crate::catalog::declares_autoincrement;
    assert!(declares_autoincrement(
        "CREATE TABLE t (id INTEGER PRIMARY KEY autoincrement)"
    ));
    assert!(!declares_autoincrement(
        "CREATE TABLE t (id INTEGER PRIMARY KEY) -- no AUTOINCREMENT"
    ));
    assert!(!declares_autoincrement(
        "CREATE TABLE t (id INTEGER PRIMARY KEY /* AUTOINCREMENT */)"
    ));
    assert!(!declares_autoincrement(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, n TEXT DEFAULT 'AUTOINCREMENT')"
    ));
    assert!(!declares_autoincrement(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, \"AUTOINCREMENT\" TEXT)"
    ));
    assert!(!declares_autoincrement(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, no_autoincrement TEXT)"
    ));
}

#[test]
fn the_table_definition_reads_check_and_unique_constraints_from_the_ddl() {
    let mut conn = catalogue_connection();
    run(
        &mut conn,
        "CREATE TABLE guarded (a INT UNIQUE, b INT CONSTRAINT ck_b CHECK (b > 0), CHECK (a <> b))",
    );
    let dialect = SqliteDialect::instance();
    let guarded = find(&mut conn, "guarded", MetadataNodeKind::Table);
    let table = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &guarded)
        .unwrap()
        .unwrap();
    let names: Vec<&str> = table.constraints.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["guarded_uq1", "ck_b", "guarded_ck2"]);
    assert_eq!(table.constraints[1].expression, "b > 0");
}

#[test]
fn a_rebuild_whose_copy_refuses_a_row_rolls_back_and_restores_foreign_keys() {
    use gogosql_data::DriverConnection;
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    run(
        &mut conn,
        "PRAGMA foreign_keys = ON;
         CREATE TABLE t (id INTEGER PRIMARY KEY, qty INT CONSTRAINT ck_qty CHECK (qty > 0));
         INSERT INTO t (qty) VALUES (1), (5);",
    );
    let dialect = SqliteDialect::instance();
    let node = find(&mut conn, "t", MetadataNodeKind::Table);
    let original = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &node)
        .unwrap()
        .unwrap();
    let mut modified = original.clone();
    // Row 1 breaks the new rule: the copy fails.
    modified.constraints[0].expression = "qty > 2".into();
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    conn.script_started();
    let mut stopped = false;
    for statement in &script.statements {
        if conn.execute(statement, &[]).is_err() {
            stopped = true;
            break;
        }
    }
    conn.script_finished(stopped);
    assert!(stopped);
    // No transaction left open, foreign keys back on, the table as it was.
    // BEGIN fails inside an open transaction.
    assert!(conn.execute("BEGIN", &[]).is_ok());
    assert!(conn.execute("ROLLBACK", &[]).is_ok());
    assert_eq!(
        conn.query_strings("PRAGMA foreign_keys", &[]).unwrap(),
        ["1"]
    );
    assert_eq!(
        conn.query_strings("SELECT qty FROM t ORDER BY id", &[])
            .unwrap(),
        ["1", "5"]
    );
    assert!(
        conn.query_strings(
            "SELECT name FROM sqlite_master WHERE name LIKE '%ggs_rebuild%'",
            &[]
        )
        .unwrap()
        .is_empty()
    );
}

#[test]
fn a_constraint_change_rebuilds_the_table_keeping_rows_indexes_and_triggers() {
    use gogosql_abstractions::{TableConstraintDefinition, TableConstraintKind};
    use gogosql_data::DriverConnection;
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    run(
        &mut conn,
        "CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE child (id INTEGER PRIMARY KEY AUTOINCREMENT,
             parent_id INTEGER REFERENCES parent(id), qty INT CONSTRAINT ck_qty CHECK (qty > 0));
         CREATE INDEX ix_child_parent ON child (parent_id);
         CREATE TABLE audit (n INT);
         CREATE TRIGGER child_ins AFTER INSERT ON child BEGIN INSERT INTO audit VALUES (NEW.qty); END;
         INSERT INTO parent VALUES (1);
         INSERT INTO child (parent_id, qty) VALUES (1, 5), (1, 7);",
    );
    let dialect = SqliteDialect::instance();
    let node = find(&mut conn, "child", MetadataNodeKind::Table);
    let original = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &node)
        .unwrap()
        .unwrap();
    assert_eq!(original.triggers.len(), 1);
    let mut modified = original.clone();
    modified.constraints[0].expression = "qty > 1".into();
    modified.constraints.push(TableConstraintDefinition {
        name: "uq_parent_qty".into(),
        kind: TableConstraintKind::Unique,
        columns: vec!["parent_id".into(), "qty".into()],
        ..Default::default()
    });
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    assert!(script.limitations.is_empty(), "{:?}", script.limitations);
    let text = script.statements.join("\n");
    assert!(
        text.starts_with("PRAGMA foreign_keys = OFF;\nBEGIN TRANSACTION;"),
        "{text}"
    );
    assert!(
        text.contains("INSERT OR ROLLBACK INTO \"child__ggs_rebuild\""),
        "{text}"
    );
    assert!(
        text.ends_with("COMMIT;\nPRAGMA foreign_keys = ON;"),
        "{text}"
    );
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    assert_eq!(
        conn.query_strings("SELECT qty FROM child ORDER BY id", &[])
            .unwrap(),
        ["5", "7"]
    );
    // The new rules hold, and the index and the trigger are back.
    assert!(
        conn.execute("INSERT INTO child (parent_id, qty) VALUES (1, 1)", &[])
            .is_err()
    );
    assert!(
        conn.execute("INSERT INTO child (parent_id, qty) VALUES (1, 5)", &[])
            .is_err()
    );
    run(
        &mut conn,
        "INSERT INTO child (parent_id, qty) VALUES (1, 9)",
    );
    assert_eq!(
        conn.query_strings("SELECT count(*) FROM audit", &[])
            .unwrap(),
        ["3"]
    );
    assert_eq!(
        conn.query_strings(
            "SELECT name FROM sqlite_master WHERE type IN ('index', 'trigger') AND sql IS NOT NULL ORDER BY name",
            &[]
        )
        .unwrap(),
        ["child_ins", "ix_child_parent"]
    );
}

#[test]
fn a_rebuild_recreates_the_views_and_puts_foreign_keys_back_as_they_were() {
    use gogosql_abstractions::TableConstraintDefinition;
    use gogosql_data::DriverConnection;
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    run(
        &mut conn,
        "CREATE TABLE t (a INT, b INT);
         CREATE VIEW v1 AS SELECT a FROM t;
         CREATE VIEW v2 AS SELECT * FROM v1;
         CREATE VIEW unrelated AS SELECT 1 AS one;
         INSERT INTO t VALUES (1, 2);",
    );
    let dialect = SqliteDialect::instance();
    for enforced in [true, false] {
        run(
            &mut conn,
            if enforced {
                "PRAGMA foreign_keys = ON"
            } else {
                "PRAGMA foreign_keys = OFF"
            },
        );
        let node = find(&mut conn, "t", MetadataNodeKind::Table);
        let original = SqliteCatalogReader
            .table_definition(&mut conn, dialect.as_ref(), &node)
            .unwrap()
            .unwrap();
        assert_eq!(original.dependents.foreign_keys_enforced, Some(enforced));
        let views: Vec<&str> = original
            .dependents
            .views
            .iter()
            .map(|v| v.name.as_str())
            .collect();
        assert_eq!(views, ["v1", "v2"]);
        let mut modified = original.clone();
        modified.constraints.clear();
        if enforced {
            modified
                .constraints
                .push(TableConstraintDefinition::unique("uq_a", vec!["a".into()]));
        }
        let script = dialect
            .ddl()
            .generate_alter(dialect.as_ref(), &original, &modified);
        let text = script.statements.join("\n");
        assert_eq!(text.contains("PRAGMA foreign_keys = O"), enforced, "{text}");
        for statement in &script.statements {
            run(&mut conn, statement);
        }
        assert_eq!(conn.query_strings("SELECT a FROM v2", &[]).unwrap(), ["1"]);
        assert_eq!(
            conn.query_strings("PRAGMA foreign_keys", &[]).unwrap(),
            [if enforced { "1" } else { "0" }]
        );
    }
    assert!(conn.execute("INSERT INTO t VALUES (1, 3)", &[]).is_ok());
}

#[test]
fn a_rebuild_that_breaks_a_foreign_key_is_rolled_back() {
    use gogosql_abstractions::TableConstraintDefinition;
    use gogosql_data::DriverConnection;
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    // An orphan row slipped in while the keys were off: the rebuild must not commit over it.
    run(
        &mut conn,
        "PRAGMA foreign_keys = OFF;
         CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent(id), qty INT);
         INSERT INTO parent VALUES (1);
         INSERT INTO child VALUES (1, 1, 5), (2, 99, 6);
         PRAGMA foreign_keys = ON;",
    );
    let dialect = SqliteDialect::instance();
    let node = find(&mut conn, "child", MetadataNodeKind::Table);
    let original = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &node)
        .unwrap()
        .unwrap();
    let mut modified = original.clone();
    modified.constraints.push(TableConstraintDefinition::unique(
        "uq_qty",
        vec!["qty".into()],
    ));
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    // The script is run the way the editor runs it: split, statement by statement, stopping at
    // the first failure.
    let mut failure = None;
    for statement in dialect.split(&script.to_script()) {
        if let Err(error) = conn.run(
            &statement.text,
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        ) {
            failure = Some(error);
            break;
        }
    }
    let failure = failure.expect("the rebuild must fail");
    let detail = errors::translator()
        .try_translate(&failure, gogosql_abstractions::CorrelationId::new())
        .expect("the guard's error is translated");
    assert_eq!(detail.code.as_deref(), Some("GGS-SQLITE-0001"));
    assert_eq!(detail.message_arguments[0], "1");
    assert!(
        detail.message_arguments[1].contains("child (rowid 2) -> parent"),
        "{:?}",
        detail.message_arguments
    );
    // Nothing was committed: the old table is there, without the new constraint, and no
    // transaction is left open.
    assert_eq!(
        conn.query_strings(
            "SELECT count(*) FROM sqlite_master WHERE name LIKE '%ggs%'",
            &[]
        )
        .unwrap(),
        ["0"]
    );
    run(&mut conn, "INSERT INTO child VALUES (3, 1, 5)");
    run(&mut conn, "BEGIN; COMMIT;");
}

#[test]
fn a_clean_rebuild_drops_its_guard_and_commits() {
    use gogosql_abstractions::TableConstraintDefinition;
    use gogosql_data::DriverConnection;
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    run(
        &mut conn,
        "PRAGMA foreign_keys = ON;
         CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent(id), qty INT);
         INSERT INTO parent VALUES (1);
         INSERT INTO child VALUES (1, 1, 5);",
    );
    let dialect = SqliteDialect::instance();
    let node = find(&mut conn, "child", MetadataNodeKind::Table);
    let original = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &node)
        .unwrap()
        .unwrap();
    let mut modified = original.clone();
    modified.constraints.push(TableConstraintDefinition::unique(
        "uq_qty",
        vec!["qty".into()],
    ));
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    for statement in dialect.split(&script.to_script()) {
        run(&mut conn, &statement.text);
    }
    assert!(
        conn.execute("INSERT INTO child VALUES (2, 1, 5)", &[])
            .is_err()
    );
    assert_eq!(
        conn.query_strings("SELECT count(*) FROM temp.sqlite_master", &[])
            .unwrap(),
        ["0"]
    );
}

// ---- An interrupted script puts PRAGMA foreign_keys back ----------------------------------------

fn file_session(path: &std::path::Path) -> gogosql_data::Session {
    let session = gogosql_data::Session::new(
        std::sync::Arc::new(SqliteProvider),
        descriptor(&[(DATA_SOURCE_PARAMETER, path.to_str().unwrap())], false),
    );
    session.open(&CancellationToken::none()).unwrap();
    session
}

/// Runs `sql` the way the editor and the designer's Apply do: split, stopping at the first
/// error. Returns how many statements failed.
fn run_script(session: &gogosql_data::Session, sql: &str) -> usize {
    let request = gogosql_abstractions::ExecutionRequest {
        repeats: Vec::new(),
        statements: session.dialect().split(sql),
        options: gogosql_abstractions::ExecutionOptions {
            stop_on_error: true,
            ..Default::default()
        },
    };
    let mut failed = 0;
    let _ = session.execute(
        &request,
        &gogosql_abstractions::NullTaskContext,
        &CancellationToken::none(),
        &mut |r| {
            if matches!(r, gogosql_abstractions::StatementResult::Error { .. }) {
                failed += 1;
            }
        },
    );
    failed
}

fn session_foreign_keys(session: &gogosql_data::Session) -> Vec<String> {
    session
        .with_connection(|conn| conn.query_strings("PRAGMA foreign_keys", &[]))
        .unwrap()
}

#[test]
fn a_failed_rebuild_leaves_foreign_keys_on() {
    use gogosql_abstractions::TableConstraintDefinition;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fk.db");
    let session = file_session(&path);
    run_script(
        &session,
        "PRAGMA foreign_keys = OFF;
         CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent(id), qty INT);
         INSERT INTO parent VALUES (1);
         INSERT INTO child VALUES (1, 1, 5), (2, 99, 6);
         PRAGMA foreign_keys = ON;",
    );
    let dialect = SqliteDialect::instance();
    // The designer reads the table on its own connection.
    let mut reader = crate::driver::SqliteConnection::open(
        path.to_str().unwrap(),
        crate::driver::OpenMode::ReadWrite,
    )
    .unwrap();
    let node = find(&mut reader, "child", MetadataNodeKind::Table);
    let original = SqliteCatalogReader
        .table_definition(&mut reader, dialect.as_ref(), &node)
        .unwrap()
        .unwrap();
    drop(reader);
    let mut modified = original.clone();
    modified.constraints.push(TableConstraintDefinition::unique(
        "uq_qty",
        vec!["qty".into()],
    ));
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified)
        .to_script();
    assert!(script.contains("PRAGMA foreign_keys = OFF"), "{script}");
    assert_eq!(run_script(&session, &script), 1);
    assert_eq!(session_foreign_keys(&session), ["1"]);
}

#[test]
fn a_script_stopped_inside_its_transaction_puts_foreign_keys_back_when_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let session = file_session(&dir.path().join("fk.db"));
    run_script(&session, "CREATE TABLE t (id INTEGER PRIMARY KEY);");
    assert_eq!(
        run_script(
            &session,
            "PRAGMA foreign_keys = OFF; BEGIN; INSERT INTO missing VALUES (1); COMMIT; PRAGMA foreign_keys = ON;"
        ),
        1
    );
    // The transaction is still open, where the pragma does nothing; ending it restores it.
    assert_eq!(session_foreign_keys(&session), ["0"]);
    run_script(&session, "ROLLBACK;");
    assert_eq!(session_foreign_keys(&session), ["1"]);
}

#[test]
fn a_script_that_runs_to_its_end_keeps_the_setting_it_chose() {
    let dir = tempfile::tempdir().unwrap();
    let session = file_session(&dir.path().join("fk.db"));
    assert_eq!(run_script(&session, "PRAGMA foreign_keys = OFF;"), 0);
    assert_eq!(session_foreign_keys(&session), ["0"]);
    // A later failing script started with them off, so off they stay.
    assert_eq!(run_script(&session, "SELECT * FROM missing;"), 1);
    assert_eq!(session_foreign_keys(&session), ["0"]);
}

// ---- "Load more" through a native cursor -------------------------------------------------------

fn cursor_session() -> std::sync::Arc<gogosql_data::Session> {
    let session = std::sync::Arc::new(gogosql_data::Session::new(
        std::sync::Arc::new(SqliteProvider),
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

const SERIES: &str =
    "WITH RECURSIVE s(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM s WHERE g < 100) SELECT g FROM s";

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
    let reads_keep_cursor = true;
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

/// A result kept for "Load more" holds no read lock: another connection writes the same file
/// at once, and the next page reads on.
#[test]
fn a_kept_result_does_not_block_other_writers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kept.db");
    let reader = file_session(&path);
    run_script(&reader, "CREATE TABLE big (v INTEGER)");
    run_script(
        &reader,
        "WITH RECURSIVE s(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM s WHERE g < 50) \
         INSERT INTO big SELECT g FROM s",
    );
    let none = CancellationToken::none();
    let set = first_set(&reader, "SELECT v FROM big ORDER BY v", 10);
    let cursor = set.rows.cursor.expect("the result is kept");
    let other = SqliteConnection::open(path.to_str().unwrap(), OpenMode::ReadWrite).unwrap();
    other
        .native()
        .busy_timeout(std::time::Duration::from_millis(200))
        .unwrap();
    other
        .native()
        .execute_batch("UPDATE big SET v = v + 1000 WHERE v > 40")
        .expect("no lock is held between pages");
    let batch = reader.fetch_cursor(cursor, 5, &none).unwrap().unwrap();
    assert_eq!(batch.rows[0][0], Value::Int(11));
    assert!(batch.more);
    other
        .native()
        .execute_batch("DELETE FROM big WHERE v < 5")
        .unwrap();
    drop(other);
}

/// SQLCMD `GO n` the editor's way: expanded, split once, repeated by the runner.
#[test]
fn sqlcmd_go_n_repeats_a_batch_on_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let session = file_session(&dir.path().join("go.db"));
    run_script(&session, "CREATE TABLE t (v INT)");
    let script = gogosql_sql::sqlcmd::expand(
        "INSERT INTO t VALUES (1);\nINSERT INTO t VALUES (2)\nGO 4\nSELECT count(*) FROM t",
        None,
        &|_| Ok(String::new()),
    )
    .unwrap();
    let (statements, repeats) = script.statements(session.dialect().as_ref());
    assert_eq!(statements.len(), 3);
    let request = gogosql_abstractions::ExecutionRequest {
        statements,
        repeats,
        options: Default::default(),
    };
    let mut outcomes = 0;
    session
        .execute(
            &request,
            &gogosql_abstractions::NullTaskContext,
            &CancellationToken::none(),
            &mut |r| {
                assert!(!r.is_error());
                outcomes += 1;
            },
        )
        .unwrap();
    assert_eq!(outcomes, 9);
    let count = session
        .with_connection(|conn| conn.query_strings("SELECT count(*) FROM t", &[]))
        .unwrap();
    assert_eq!(count, ["8"]);
}

#[test]
fn a_rebuild_replays_partial_expression_and_collated_indexes() {
    use gogosql_abstractions::TableConstraintDefinition;
    use gogosql_data::DriverConnection;
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    run(
        &mut conn,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, email TEXT, b TEXT, deleted INT);
         CREATE UNIQUE INDEX ux_live ON t (email) WHERE deleted = 0;
         CREATE UNIQUE INDEX ux_expr ON t (id, lower(b));
         CREATE INDEX ix_nocase ON t (b COLLATE NOCASE);
         CREATE INDEX ix_plain ON t (email DESC);
         INSERT INTO t (email, b, deleted) VALUES ('a', 'X', 1), ('a', 'x', 1), ('a', 'y', 0);",
    );
    let dialect = SqliteDialect::instance();
    let node = find(&mut conn, "t", MetadataNodeKind::Table);
    let original = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &node)
        .unwrap()
        .unwrap();
    let exact: Vec<(&str, bool)> = original
        .dependents
        .indexes
        .iter()
        .map(|s| (s.name.as_str(), s.described_exactly))
        .collect();
    assert_eq!(
        exact,
        [
            ("ix_nocase", false),
            ("ix_plain", true),
            ("ux_expr", false),
            ("ux_live", false)
        ]
    );
    let before = conn
        .query_strings(
            "SELECT sql FROM sqlite_master WHERE type = 'index' ORDER BY name",
            &[],
        )
        .unwrap();
    let mut modified = original.clone();
    modified
        .constraints
        .push(TableConstraintDefinition::check("ck_id", "id > 0"));
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    assert!(script.limitations.is_empty(), "{:?}", script.limitations);
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    // Every index is back exactly as it was declared.
    assert_eq!(
        conn.query_strings(
            "SELECT sql FROM sqlite_master WHERE type = 'index' ORDER BY name",
            &[],
        )
        .unwrap(),
        before
    );
    // Deleted rows may still share an email.
    run(
        &mut conn,
        "INSERT INTO t (email, b, deleted) VALUES ('a', 'z', 1)",
    );
}

#[test]
fn an_index_changed_in_the_design_says_its_where_clause_is_lost() {
    use gogosql_abstractions::TableConstraintDefinition;
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    run(
        &mut conn,
        "CREATE TABLE t (a INT, deleted INT);
         CREATE INDEX ix_live ON t (a) WHERE deleted = 0;",
    );
    let dialect = SqliteDialect::instance();
    let node = find(&mut conn, "t", MetadataNodeKind::Table);
    let original = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &node)
        .unwrap()
        .unwrap();
    let mut modified = original.clone();
    modified.indexes[0].is_unique = true;
    modified
        .constraints
        .push(TableConstraintDefinition::check("ck_a", "a > 0"));
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    assert!(
        script
            .limitations
            .iter()
            .any(|l| l.message_key == "Ddl_IndexRewrittenFromDesign"),
        "{:?}",
        script.limitations
    );
}

#[test]
fn a_foreign_key_without_a_column_list_points_at_the_parent_key() {
    use gogosql_abstractions::TableConstraintDefinition;
    use gogosql_data::DriverConnection;
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    run(
        &mut conn,
        "PRAGMA foreign_keys = ON;
         CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE child (n INT, parent_id INTEGER REFERENCES parent);
         INSERT INTO parent VALUES (1);
         INSERT INTO child VALUES (1, 1);",
    );
    let dialect = SqliteDialect::instance();
    let node = find(&mut conn, "child", MetadataNodeKind::Table);
    let original = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &node)
        .unwrap()
        .unwrap();
    assert_eq!(original.foreign_keys[0].referenced_columns, ["id"]);
    let mut modified = original.clone();
    modified
        .constraints
        .push(TableConstraintDefinition::check("ck_n", "n > 0"));
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    run(&mut conn, "INSERT INTO child VALUES (2, 1)");
    assert!(
        conn.execute("INSERT INTO child VALUES (3, 9)", &[])
            .is_err()
    );
}

#[test]
fn a_view_saved_with_an_error_keeps_the_old_view() {
    use gogosql_data::DriverConnection;
    let mut conn = open();
    let dialect = SqliteDialect::instance();
    let script = dialect.write_view_replace(None, "adults", "SELECT no_such_column FROM people");
    let mut failed = false;
    for statement in dialect.split(&script) {
        if conn
            .run(
                &statement.text,
                &[],
                &CommandOptions::default(),
                &CancellationToken::none(),
            )
            .is_err()
        {
            failed = true;
            break;
        }
    }
    assert!(failed);
    assert_eq!(
        conn.query_strings("SELECT count(*) FROM adults", &[])
            .unwrap(),
        ["3"]
    );
    // A good definition replaces it, written as a whole statement or as its query.
    for definition in [
        "SELECT name FROM people WHERE age > 40",
        "CREATE VIEW adults AS SELECT name FROM people WHERE age > 40;",
    ] {
        let script = dialect.write_view_replace(None, "adults", definition);
        for statement in dialect.split(&script) {
            run(&mut conn, &statement.text);
        }
        assert_eq!(
            conn.query_strings("SELECT count(*) FROM adults", &[])
                .unwrap(),
            ["2"]
        );
    }
}

/// A rebuild on a real file keeps generated columns (stored and virtual), collations, WITHOUT
/// ROWID and STRICT, the keys' deferral, and the indexes, views and triggers that use them.
#[test]
fn a_rebuild_keeps_generated_columns_collations_options_and_deferral() {
    use gogosql_abstractions::TableConstraintDefinition;
    use gogosql_data::DriverConnection;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rebuild.db");
    let mut conn = crate::driver::SqliteConnection::open(
        path.to_str().unwrap(),
        crate::driver::OpenMode::ReadWriteCreate,
    )
    .unwrap();
    run(
        &mut conn,
        "CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE t (id INTEGER PRIMARY KEY, email TEXT COLLATE NOCASE UNIQUE, b INT,
             g INT GENERATED ALWAYS AS (b * 2) STORED, v INT AS (b + 1),
             p INTEGER REFERENCES parent (id) DEFERRABLE INITIALLY DEFERRED) WITHOUT ROWID, STRICT;
         CREATE INDEX ix_g ON t (g);
         CREATE VIEW vt AS SELECT id, g, v FROM t;
         CREATE TABLE audit (n INT);
         CREATE TRIGGER t_ins AFTER INSERT ON t BEGIN INSERT INTO audit VALUES (NEW.v); END;
         INSERT INTO parent VALUES (1);
         INSERT INTO t (id, email, b, p) VALUES (1, 'a@x.com', 3, 1);",
    );
    let dialect = SqliteDialect::instance();
    let node = find(&mut conn, "t", MetadataNodeKind::Table);
    let original = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &node)
        .unwrap()
        .unwrap();
    let names: Vec<&str> = original.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "email", "b", "g", "v", "p"]);
    let g = &original.columns[3];
    assert_eq!(g.computed_expression.as_deref(), Some("b * 2"));
    assert!(g.is_computed_stored);
    assert!(!original.columns[4].is_computed_stored);
    assert_eq!(original.columns[1].collation.as_deref(), Some("NOCASE"));
    assert_eq!(original.columns[2].collation, None);
    // Read back unchanged, nothing is generated.
    let same = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &original);
    assert!(same.statements.is_empty(), "{:?}", same.statements);

    let mut modified = original.clone();
    modified
        .constraints
        .push(TableConstraintDefinition::check("ck_b", "b > 0"));
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    assert!(script.limitations.is_empty(), "{:?}", script.limitations);
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    let sql = conn
        .query_strings("SELECT sql FROM sqlite_master WHERE name = 't'", &[])
        .unwrap()
        .join("");
    for part in [
        "COLLATE NOCASE",
        "GENERATED ALWAYS AS (b * 2) STORED",
        "GENERATED ALWAYS AS (b + 1)",
        "DEFERRABLE INITIALLY DEFERRED",
        "WITHOUT ROWID, STRICT",
    ] {
        assert!(sql.contains(part), "{part} lost: {sql}");
    }
    assert_eq!(
        conn.query_strings("SELECT g || ',' || v FROM vt", &[])
            .unwrap(),
        ["6,4"]
    );
    // NOCASE uniqueness still holds; STRICT still rejects a wrong type.
    assert!(
        conn.execute("INSERT INTO t (id, email, b) VALUES (2, 'A@X.COM', 1)", &[])
            .is_err()
    );
    assert!(
        conn.execute("INSERT INTO t (id, email, b) VALUES (3, 'z', 'text')", &[])
            .is_err()
    );
    // The deferred key is checked only at commit.
    run(
        &mut conn,
        "PRAGMA foreign_keys = ON; BEGIN; INSERT INTO t (id, email, b, p) VALUES (4, 'q', 1, 2);
         INSERT INTO parent VALUES (2); COMMIT;",
    );
    assert_eq!(
        conn.query_strings(
            "SELECT name FROM sqlite_master WHERE type IN ('index', 'trigger', 'view') AND sql IS NOT NULL ORDER BY name",
            &[]
        )
        .unwrap(),
        ["ix_g", "t_ins", "vt"]
    );
    // The designer turns STRICT off and makes the key immediate: a rebuild writes just that.
    let node = find(&mut conn, "t", MetadataNodeKind::Table);
    let read = SqliteCatalogReader
        .table_definition(&mut conn, dialect.as_ref(), &node)
        .unwrap()
        .unwrap();
    assert!(read.storage.strict && read.storage.without_rowid);
    assert_eq!(
        read.foreign_keys[0].deferral,
        gogosql_abstractions::ForeignKeyDeferral::InitiallyDeferred
    );
    let mut relaxed = read.clone();
    relaxed.storage.strict = false;
    relaxed.foreign_keys[0].deferral = gogosql_abstractions::ForeignKeyDeferral::NotDeferrable;
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &read, &relaxed);
    assert!(script.limitations.is_empty(), "{:?}", script.limitations);
    for statement in &script.statements {
        run(&mut conn, statement);
    }
    let sql = conn
        .query_strings("SELECT sql FROM sqlite_master WHERE name = 't'", &[])
        .unwrap()
        .join("");
    assert!(
        sql.contains("WITHOUT ROWID") && !sql.contains("STRICT"),
        "{sql}"
    );
    assert!(!sql.contains("DEFERRABLE"), "{sql}");
}

/// Part of a composite key does not identify a row: SQLite reports the key's size, so a result
/// with one of its two columns is not editable and one with both is.
#[test]
fn a_partial_composite_key_is_not_editable() {
    let mut conn = SqliteConnection::open_in_memory().unwrap();
    run(
        &mut conn,
        "CREATE TABLE lines (a INT, b INT, v INT, PRIMARY KEY (a, b));
         INSERT INTO lines VALUES (1, 1, 10), (1, 2, 20);",
    );
    let partial = columns_of(&mut conn, "SELECT a, v FROM lines");
    assert_eq!(partial[0].origin.as_ref().unwrap().key_columns, Some(2));
    assert!(!gogosql_data::identity::incomplete_keys(&partial).is_empty());
    let whole = columns_of(&mut conn, "SELECT a, b, v FROM lines");
    assert!(gogosql_data::identity::incomplete_keys(&whole).is_empty());
}

#[test]
fn only_an_in_memory_database_lives_inside_its_connection() {
    let provider = SqliteProvider;
    assert!(provider.database_is_per_connection(&descriptor(&[("Mode", "Memory")], false)));
    assert!(provider.database_is_per_connection(&descriptor(&[("DataSource", ":memory:")], false)));
    assert!(provider.database_is_per_connection(&descriptor(&[], false)));
    assert!(
        !provider.database_is_per_connection(&descriptor(&[("DataSource", "/tmp/a.db")], false))
    );
}

#[test]
fn a_private_in_memory_uri_lives_inside_its_connection() {
    use crate::is_private_memory_source;
    assert!(is_private_memory_source("file::memory:"));
    assert!(is_private_memory_source("file:data?mode=memory"));
    // SQLite reads only a lowercase scheme: this is a file name.
    assert!(!is_private_memory_source("FILE:data?mode=memory"));
    assert!(is_private_memory_source("file:data?vfs=memdb"));
    assert!(!is_private_memory_source("file:/data?vfs=memdb"));
    assert!(is_private_memory_source(
        "file:data?cache=private&mode=memory"
    ));
    // Shared between the connections of the process, or a real file: not private.
    assert!(!is_private_memory_source("file::memory:?cache=shared"));
    assert!(!is_private_memory_source(
        "file:data?mode=memory&cache=shared"
    ));
    assert!(!is_private_memory_source("file:data.db?mode=ro"));
    assert!(!is_private_memory_source("memory.db"));
    assert!(
        SqliteProvider
            .database_is_per_connection(&descriptor(&[("DataSource", "file::memory:")], false))
    );
}

/// A stream waits for a lock held by another connection no longer than the command timeout,
/// as a command does, instead of the default 30 seconds.
#[test]
fn a_stream_waits_for_a_lock_no_longer_than_the_command_timeout() {
    use gogosql_data::DriverConnection;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock.db");
    let path = path.to_str().unwrap();
    let mut holder = SqliteConnection::open(path, OpenMode::ReadWriteCreate).unwrap();
    run(
        &mut holder,
        "CREATE TABLE t (n INT); INSERT INTO t VALUES (1);",
    );
    run(&mut holder, "BEGIN EXCLUSIVE; INSERT INTO t VALUES (2);");
    let mut reader = SqliteConnection::open(path, OpenMode::ReadWriteCreate).unwrap();
    let options = CommandOptions {
        timeout_seconds: 1,
        ..CommandOptions::default()
    };
    let started = std::time::Instant::now();
    let outcome = reader.stream_rows(
        "SELECT n FROM t",
        &[],
        &options,
        10,
        &CancellationToken::none(),
        &mut |_, _| Ok(()),
    );
    assert!(outcome.is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    holder.rollback().unwrap();
}

#[test]
fn object_search_folds_non_ascii_capitals() {
    use gogosql_data::CatalogReader;
    let mut conn = open();
    conn.execute("CREATE TABLE \"ÜRÜN\" (a INTEGER)", &[])
        .unwrap();
    let dialect = SqliteDialect::instance();
    for text in ["ürün", "ÜRÜN", "Ürü"] {
        let found = SqliteCatalogReader
            .find_objects(&mut conn, dialect.as_ref(), text, 10)
            .unwrap()
            .unwrap();
        assert_eq!(found.len(), 1, "{text}");
    }
}

#[test]
fn kept_cursor_is_refused_for_a_statement_with_parameters() {
    let mut conn = open();
    conn.execute("CREATE TABLE p (a INTEGER)", &[]).unwrap();
    conn.execute("INSERT INTO p VALUES (1)", &[]).unwrap();
    let options = CommandOptions {
        max_rows: 10,
        ..CommandOptions::default()
    };
    let opened = conn
        .open_row_cursor(
            "SELECT a FROM p WHERE a = :x",
            &options,
            &gogosql_abstractions::CancellationToken::none(),
        )
        .unwrap();
    assert!(opened.is_none());
    // The ordinary run reports the missing parameter rather than reading it as NULL.
    assert!(conn.query("SELECT a FROM p WHERE a = :x", &[]).is_err());
}

#[test]
fn a_collation_is_written_and_a_change_rebuilds_the_table() {
    use gogosql_abstractions::{ColumnDefinition, TableDefinition};
    let d = SqliteDialect::instance();
    let mut name = ColumnDefinition::new("name", "TEXT");
    name.original_name = Some("name".into());
    name.collation = Some("NOCASE".into());
    let original = TableDefinition {
        name: "t".into(),
        columns: vec![name],
        ..Default::default()
    };
    let create = d.ddl().generate_create(d.as_ref(), &original);
    assert!(
        create.statements[0].contains("\"name\" TEXT COLLATE NOCASE"),
        "{:?}",
        create.statements
    );
    let mut modified = original.clone();
    modified.columns[0].collation = Some("RTRIM".into());
    let script = d.ddl().generate_alter(d.as_ref(), &original, &modified);
    assert!(script.atomic, "{:?}", script.statements);
    assert!(
        script
            .statements
            .iter()
            .any(|s| s.contains("TEXT COLLATE RTRIM")),
        "{:?}",
        script.statements
    );
}
