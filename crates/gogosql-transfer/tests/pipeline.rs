//! The whole transfer pipeline against a real SQLite database.

mod common;

use common::TestDatabase;
use gogosql_abstractions::{
    CancellationToken, ColumnMapping, ExportItemOutcome, ExportLayout, ExportSource, GgsError,
    ImportConflictPolicy, ImportErrorPolicy, InferredColumn, InferredColumnType, MetadataNode,
    MetadataNodeKind, NullTaskContext,
};
use gogosql_transfer::*;
use std::path::PathBuf;
use std::sync::Arc;

fn setup() -> TestDatabase {
    let db = TestDatabase::new();
    db.execute(
        "CREATE TABLE people (id INTEGER, name TEXT, city TEXT);
         INSERT INTO people VALUES (1, 'Ada', 'London'), (2, 'Grace', NULL), (3, 'Alan', 'Cambridge');
         CREATE TABLE pets (id INTEGER, name TEXT);
         INSERT INTO pets VALUES (1, 'Rex'), (2, 'Tom');",
    );
    db
}

struct Temp(PathBuf);
impl Temp {
    fn file(ext: &str) -> Self {
        Self(std::env::temp_dir().join(format!("gogosql-{}{ext}", uuid::Uuid::new_v4().simple())))
    }
    fn folder() -> Self {
        let t = Self::file("");
        std::fs::create_dir_all(&t.0).unwrap();
        t
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn table(name: &str) -> ExportSource {
    ExportSource::Table {
        qualified_name: format!("\"{name}\""),
        display_name: name.into(),
    }
}
fn query(sql: &str) -> ExportSource {
    ExportSource::Query {
        sql: sql.into(),
        display_name: "q".into(),
    }
}
fn csv() -> Arc<dyn DataFormat> {
    Arc::new(CsvDataFormat)
}
fn service() -> TransferService {
    TransferService::default()
}
fn c() -> CancellationToken {
    CancellationToken::new()
}
fn export(
    db: &TestDatabase,
    source: ExportSource,
    path: &PathBuf,
) -> gogosql_abstractions::GgsResult<ExportResult> {
    service().export(
        db,
        &ExportRequest::new(source, csv(), path),
        &NullTaskContext,
        &c(),
    )
}
fn import(
    db: &TestDatabase,
    request: &ImportRequest,
) -> gogosql_abstractions::GgsResult<gogosql_abstractions::ImportResult> {
    service().import(db, request, &NullTaskContext, &c())
}
fn scalar(db: &TestDatabase, sql: &str) -> Option<String> {
    db.query(sql)
        .into_iter()
        .next()
        .and_then(|r| r.into_iter().next())
        .flatten()
}

#[test]
fn a_table_is_exported_with_every_row() {
    let db = setup();
    let path = Temp::file(".csv");
    assert_eq!(export(&db, table("people"), &path.0).unwrap().row_count, 3);
    let text = std::fs::read_to_string(&path.0).unwrap();
    assert!(text.contains("id,name,city") && text.contains("Ada"));
}

#[test]
fn a_query_is_exported_with_only_its_rows_and_the_cap_holds() {
    let db = setup();
    let path = Temp::file(".csv");
    assert_eq!(
        export(
            &db,
            query("SELECT name FROM people WHERE city IS NOT NULL"),
            &path.0
        )
        .unwrap()
        .row_count,
        2
    );
    let mut request = ExportRequest::new(table("people"), csv(), &path.0);
    request.max_rows = 2;
    assert_eq!(
        service()
            .export(&db, &request, &NullTaskContext, &c())
            .unwrap()
            .row_count,
        2
    );
}

#[test]
fn a_failing_export_leaves_no_file_and_an_earlier_file_alone() {
    let db = setup();
    let path = Temp::file(".csv");
    assert!(export(&db, query("SELECT * FROM does_not_exist"), &path.0).is_err());
    assert!(!path.0.exists());
    std::fs::write(&path.0, "earlier export").unwrap();
    assert!(export(&db, query("SELECT * FROM does_not_exist"), &path.0).is_err());
    assert_eq!(std::fs::read_to_string(&path.0).unwrap(), "earlier export");
}

#[test]
fn an_export_replaces_an_earlier_file_and_leaves_no_partial_file() {
    let db = setup();
    let path = Temp::file(".csv");
    std::fs::write(&path.0, "stale").unwrap();
    export(&db, table("people"), &path.0).unwrap();
    assert!(
        std::fs::read_to_string(&path.0)
            .unwrap()
            .starts_with("id,name,city")
    );
    let name = path.0.file_name().unwrap().to_string_lossy().into_owned();
    let leftovers = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(&name) && n.ends_with(".partial")
        })
        .count();
    assert_eq!(leftovers, 0);
}

#[test]
fn an_exported_table_is_imported_back_into_a_new_table_with_its_nulls() {
    let db = setup();
    let path = Temp::file(".csv");
    export(&db, table("people"), &path.0).unwrap();
    let mut request = ImportRequest::new(&path.0, csv(), "\"people_copy\"");
    request.create_target_if_missing = true;
    let result = import(&db, &request).unwrap();
    assert_eq!(result.inserted_rows, 3);
    assert!(result.rejected.is_empty());
    assert_eq!(
        scalar(&db, "SELECT count(*) FROM people_copy").as_deref(),
        Some("3")
    );
    assert_eq!(
        scalar(&db, "SELECT name FROM people_copy WHERE id = '1'").as_deref(),
        Some("Ada")
    );
    assert_eq!(
        scalar(&db, "SELECT count(*) FROM people_copy WHERE city IS NULL").as_deref(),
        Some("1")
    );
}

#[test]
fn replacing_empties_the_target_before_inserting() {
    let db = setup();
    let path = Temp::file(".csv");
    db.execute("CREATE TABLE target (id TEXT, name TEXT, city TEXT); INSERT INTO target VALUES ('99', 'stale', 'nowhere');");
    export(&db, table("people"), &path.0).unwrap();
    let mut request = ImportRequest::new(&path.0, csv(), "\"target\"");
    request.conflict_policy = ImportConflictPolicy::ReplaceAll;
    import(&db, &request).unwrap();
    assert_eq!(
        scalar(&db, "SELECT count(*) FROM target").as_deref(),
        Some("3")
    );
    assert_eq!(
        scalar(&db, "SELECT count(*) FROM target WHERE name = 'stale'").as_deref(),
        Some("0")
    );
}

#[test]
fn a_bad_row_is_recorded_when_skipping_and_stops_the_import_when_aborting() {
    let db = setup();
    let path = Temp::file(".csv");
    std::fs::write(&path.0, "id,name\n1,Ada\n2,Grace\n").unwrap();
    db.execute("CREATE TABLE strict (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO strict VALUES (1, 'existing');");
    let mut request = ImportRequest::new(&path.0, csv(), "\"strict\"");
    request.error_policy = ImportErrorPolicy::SkipRow;
    let result = import(&db, &request).unwrap();
    assert_eq!(result.inserted_rows, 1);
    assert_eq!(result.rejected.len(), 1);
    assert_eq!(result.rejected_count, 1);
    assert_eq!(result.rejected[0].row_number, 1);
    assert!(!result.rejected[0].reason.trim().is_empty());

    request.error_policy = ImportErrorPolicy::Abort;
    request.target_qualified_name = "\"strict\"".into();
    assert!(import(&db, &request).is_err());
    assert_eq!(
        scalar(&db, "SELECT count(*) FROM strict").as_deref(),
        Some("2")
    );
}

#[test]
fn a_replace_that_fails_half_way_keeps_the_rows_it_was_to_replace() {
    let db = setup();
    let path = Temp::file(".csv");
    std::fs::write(&path.0, "id,name\n5,first\n5,duplicate\n").unwrap();
    db.execute("CREATE TABLE guarded (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO guarded VALUES (1, 'precious');");
    let mut request = ImportRequest::new(&path.0, csv(), "\"guarded\"");
    request.conflict_policy = ImportConflictPolicy::ReplaceAll;
    assert!(import(&db, &request).is_err());
    assert_eq!(
        scalar(&db, "SELECT name FROM guarded").as_deref(),
        Some("precious")
    );
    assert_eq!(
        scalar(&db, "SELECT count(*) FROM guarded").as_deref(),
        Some("1")
    );
}

#[test]
fn a_value_that_looks_like_sql_is_bound_rather_than_executed() {
    let db = setup();
    let path = Temp::file(".csv");
    std::fs::write(
        &path.0,
        "id,name,city\n1,\"Robert'); DROP TABLE people;--\",Bristol\n",
    )
    .unwrap();
    let mut request = ImportRequest::new(&path.0, csv(), "\"people_copy\"");
    request.create_target_if_missing = true;
    import(&db, &request).unwrap();
    assert_eq!(
        scalar(&db, "SELECT count(*) FROM people").as_deref(),
        Some("3")
    );
    assert_eq!(
        scalar(&db, "SELECT name FROM people_copy").as_deref(),
        Some("Robert'); DROP TABLE people;--")
    );
}

#[test]
fn a_created_table_gets_real_column_types_and_stores_numbers() {
    let db = setup();
    let path = Temp::file(".csv");
    std::fs::write(
        &path.0,
        "id,price,active,day,label\n1,2.50,true,2026-01-04,hello\n2,3.75,false,2026-02-11,world\n",
    )
    .unwrap();
    let mut request = ImportRequest::new(&path.0, csv(), "\"typed\"");
    request.create_target_if_missing = true;
    import(&db, &request).unwrap();
    let declaration = scalar(&db, "SELECT sql FROM sqlite_master WHERE name = 'typed'").unwrap();
    assert!(declaration.contains("\"id\" INTEGER"), "{declaration}");
    assert!(declaration.contains("\"price\" REAL"));
    assert!(declaration.contains("\"label\" TEXT"));
    assert_eq!(
        scalar(&db, "SELECT sum(price) FROM typed").as_deref(),
        Some("6.25")
    );
}

#[test]
fn a_column_whose_values_disagree_is_created_as_text() {
    let db = setup();
    let path = Temp::file(".csv");
    std::fs::write(&path.0, "id,mixed\n1,10\n2,not a number\n").unwrap();
    let mut request = ImportRequest::new(&path.0, csv(), "\"mixed_table\"");
    request.create_target_if_missing = true;
    let result = import(&db, &request).unwrap();
    assert_eq!(result.inserted_rows, 2);
    assert!(result.rejected.is_empty());
}

#[test]
fn explicit_target_columns_override_the_inference() {
    let db = setup();
    let path = Temp::file(".csv");
    std::fs::write(&path.0, "id\n1\n2\n").unwrap();
    let mut request = ImportRequest::new(&path.0, csv(), "\"forced\"");
    request.create_target_if_missing = true;
    request.target_columns = vec![InferredColumn {
        name: "id".into(),
        kind: InferredColumnType::Text,
        is_nullable: true,
        type_name: None,
        source_index: Some(0),
    }];
    import(&db, &request).unwrap();
    assert!(
        scalar(&db, "SELECT sql FROM sqlite_master WHERE name = 'forced'")
            .unwrap()
            .contains("\"id\" TEXT")
    );
}

#[test]
fn columns_whose_names_differ_by_case_keep_their_own_types() {
    let db = setup();
    let path = Temp::file(".csv");
    std::fs::write(&path.0, "code,Code\n1,abc\n").unwrap();
    let mut request = ImportRequest::new(&path.0, csv(), "\"cased\"");
    request.create_target_if_missing = true;
    let column = |name: &str, type_name: &str, index: usize| InferredColumn {
        name: name.into(),
        kind: InferredColumnType::Text,
        is_nullable: true,
        type_name: Some(type_name.into()),
        source_index: Some(index),
    };
    request.target_columns = vec![
        column("code", "INTEGER", 0),
        column("Code", "VARCHAR(20)", 1),
    ];
    request.mappings = vec![
        gogosql_abstractions::ColumnMapping {
            source_column: "code".into(),
            target_column: "code_a".into(),
            source_index: 0,
        },
        gogosql_abstractions::ColumnMapping {
            source_column: "Code".into(),
            target_column: "code_b".into(),
            source_index: 1,
        },
    ];
    import(&db, &request).unwrap();
    let sql = scalar(&db, "SELECT sql FROM sqlite_master WHERE name = 'cased'").unwrap();
    assert!(sql.contains("\"code_a\" INTEGER"), "{sql}");
    assert!(sql.contains("\"code_b\" VARCHAR(20)"), "{sql}");
}

#[test]
fn the_shape_of_a_table_is_read_and_a_missing_one_answers_nothing() {
    let db = setup();
    let schema = service()
        .read_target_schema(&db, "\"people\"", &c())
        .unwrap()
        .unwrap();
    assert_eq!(schema.names(), ["id", "name", "city"]);
    assert!(
        service()
            .read_target_schema(&db, "\"no_such_table\"", &c())
            .unwrap()
            .is_none()
    );
}

#[test]
fn an_explicit_mapping_sends_each_column_where_it_names_and_can_skip_one() {
    let db = setup();
    let path = Temp::file(".csv");
    std::fs::write(&path.0, "a,b\nAda,London\n").unwrap();
    db.execute("CREATE TABLE mapped (name TEXT, city TEXT); CREATE TABLE partial (name TEXT);");
    let mapping = |s: &str, t: &str, i| ColumnMapping {
        source_column: s.into(),
        target_column: t.into(),
        source_index: i,
    };
    let mut request = ImportRequest::new(&path.0, csv(), "\"mapped\"");
    request.mappings = vec![mapping("a", "name", 0), mapping("b", "city", 1)];
    import(&db, &request).unwrap();
    assert_eq!(
        scalar(&db, "SELECT city FROM mapped").as_deref(),
        Some("London")
    );
    request.target_qualified_name = "\"partial\"".into();
    request.mappings = vec![mapping("a", "name", 0)];
    assert_eq!(import(&db, &request).unwrap().inserted_rows, 1);
    assert_eq!(
        scalar(&db, "SELECT name FROM partial").as_deref(),
        Some("Ada")
    );
}

#[test]
fn an_imported_text_value_is_bound_as_the_type_of_its_column() {
    let db = setup();
    let path = Temp::file(".csv");
    std::fs::write(&path.0, "n\n42\n").unwrap();
    db.execute("CREATE TABLE numbers (n INTEGER);");
    import(&db, &ImportRequest::new(&path.0, csv(), "\"numbers\"")).unwrap();
    assert_eq!(
        scalar(&db, "SELECT typeof(n) FROM numbers").as_deref(),
        Some("integer")
    );
}

#[test]
fn a_json_or_xml_preview_scans_only_the_rows_it_shows() {
    let path = Temp::file(".json");
    std::fs::write(&path.0, r#"[{"a":1},{"a":2},{"a":3,"late":true}]"#).unwrap();
    let (schema, rows) = service()
        .preview(
            &path.0,
            &JsonDataFormat,
            &JsonDataFormat.create_options(),
            2,
            &c(),
        )
        .unwrap();
    assert_eq!(schema.names(), ["a"]);
    assert_eq!(rows.len(), 2);
    let (schema, _) = service()
        .preview(
            &path.0,
            &JsonDataFormat,
            &JsonDataFormat.create_options(),
            3,
            &c(),
        )
        .unwrap();
    assert_eq!(schema.names(), ["a", "late"]);
}

#[test]
fn a_failed_import_drops_the_table_it_created() {
    let db = setup();
    let path = Temp::file(".csv");
    std::fs::write(&path.0, "id,name\n1,Ada\n").unwrap();
    let mut request = ImportRequest::new(&path.0, csv(), "\"fresh\"");
    request.create_target_if_missing = true;
    // The edited CREATE TABLE refuses the file's second column: the insert fails.
    request.create_statement = Some("CREATE TABLE fresh (id INTEGER)".into());
    assert!(import(&db, &request).is_err());
    assert!(
        service()
            .read_target_schema(&db, "\"fresh\"", &c())
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_rejected_rows_file_never_overwrites_an_existing_file() {
    let db = setup();
    let path = Temp::file(".csv");
    std::fs::write(&path.0, "id,name\n1,Ada\n2,Grace\n").unwrap();
    db.execute("CREATE TABLE strict2 (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO strict2 VALUES (1, 'existing');");
    let notes = Temp::file(".csv");
    std::fs::write(&notes.0, "keep me").unwrap();
    let mut request = ImportRequest::new(&path.0, csv(), "\"strict2\"");
    request.error_policy = ImportErrorPolicy::SkipRow;
    request.rejected_rows_file = Some(notes.0.clone());
    assert!(import(&db, &request).is_err());
    assert_eq!(std::fs::read_to_string(&notes.0).unwrap(), "keep me");
    // The source file itself is refused even when replacing was confirmed.
    request.rejected_rows_file = Some(path.0.clone());
    request.overwrite_rejected_rows_file = true;
    assert!(import(&db, &request).is_err());
    assert_eq!(
        std::fs::read_to_string(&path.0).unwrap(),
        "id,name\n1,Ada\n2,Grace\n"
    );
    // Nothing was inserted by the refused imports.
    assert_eq!(
        scalar(&db, "SELECT count(*) FROM strict2").as_deref(),
        Some("1")
    );
}

#[test]
fn an_import_is_refused_on_a_connection_tagged_read_only() {
    let db = setup();
    let mut read_only = TestDatabase::with_read_only(true);
    read_only.path = db.path.clone();
    let path = Temp::file(".csv");
    std::fs::write(&path.0, "id\n1\n").unwrap();
    let error = import(
        &read_only,
        &ImportRequest::new(&path.0, csv(), "\"people\""),
    )
    .unwrap_err();
    std::mem::forget(read_only); // shares the file with `db`, which removes it
    match error {
        GgsError::Detailed(d) => assert_eq!(d.code.as_deref(), Some("GGS-RO-0002")),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        scalar(&db, "SELECT count(*) FROM people").as_deref(),
        Some("3")
    );
}

#[test]
fn the_preview_reads_the_shape_and_the_first_rows_through_every_readable_format() {
    let db = setup();
    let path = Temp::file(".csv");
    export(&db, table("people"), &path.0).unwrap();
    let (schema, rows) = service()
        .preview(
            &path.0,
            &CsvDataFormat,
            &CsvDataFormat.create_options(),
            2,
            &c(),
        )
        .unwrap();
    assert_eq!(schema.names(), ["id", "name", "city"]);
    assert_eq!(rows.len(), 2);
    let formats: Vec<Arc<dyn DataFormat>> = vec![
        Arc::new(JsonDataFormat),
        Arc::new(ExcelDataFormat),
        Arc::new(OpenDocumentSpreadsheetFormat),
        Arc::new(XmlDataFormat),
        Arc::new(ParquetDataFormat),
    ];
    for format in formats {
        let path = Temp::file(format.extensions()[0]);
        service()
            .export(
                &db,
                &ExportRequest::new(table("people"), format.clone(), &path.0),
                &NullTaskContext,
                &c(),
            )
            .unwrap();
        let (_, rows) = service()
            .preview(&path.0, format.as_ref(), &format.create_options(), 10, &c())
            .unwrap();
        assert_eq!(rows.len(), 3, "{}", format.id().0);
    }
}

#[test]
fn columns_sharing_a_name_are_all_exported() {
    let db = setup();
    let path = Temp::file(".json");
    let request = ExportRequest::new(
        query("SELECT id, name AS id FROM people"),
        Arc::new(JsonDataFormat),
        &path.0,
    );
    service()
        .export(&db, &request, &NullTaskContext, &c())
        .unwrap();
    let text = std::fs::read_to_string(&path.0).unwrap();
    assert!(text.contains("\"id\"") && text.contains("\"id_2\"") && text.contains("Ada"));
}

fn batch(
    layout: ExportLayout,
    path: &PathBuf,
    format: Arc<dyn DataFormat>,
    sources: Vec<ExportSource>,
) -> ExportBatchRequest {
    let mut request = ExportBatchRequest::new(sources, format, path);
    request.layout = layout;
    request
}

#[test]
fn several_objects_go_to_a_folder_as_a_file_each() {
    let db = setup();
    let folder = Temp::folder();
    let result = service()
        .export_many(
            &db,
            &batch(
                ExportLayout::FilePerObjectInFolder,
                &folder.0,
                csv(),
                vec![table("people"), table("pets")],
            ),
            &NullTaskContext,
            &c(),
        )
        .unwrap();
    assert!(
        result
            .items
            .iter()
            .all(|i| i.outcome == ExportItemOutcome::Exported)
    );
    assert_eq!(result.row_count(), 5);
    assert!(
        std::fs::read_to_string(folder.0.join("pets.csv"))
            .unwrap()
            .contains("Rex")
    );
}

#[test]
fn a_file_already_in_the_folder_is_left_alone_when_asked() {
    let db = setup();
    let folder = Temp::folder();
    std::fs::write(folder.0.join("people.csv"), "kept").unwrap();
    let mut request = batch(
        ExportLayout::FilePerObjectInFolder,
        &folder.0,
        csv(),
        vec![table("people"), table("pets")],
    );
    request.existing_files = ExportExistingFilePolicy::Skip;
    let result = service()
        .export_many(&db, &request, &NullTaskContext, &c())
        .unwrap();
    let outcomes: Vec<_> = result.items.iter().map(|i| i.outcome).collect();
    assert_eq!(
        outcomes,
        [ExportItemOutcome::Skipped, ExportItemOutcome::Exported]
    );
    assert_eq!(
        std::fs::read_to_string(folder.0.join("people.csv")).unwrap(),
        "kept"
    );
}

#[test]
fn failures_continue_or_stop_as_asked() {
    let db = setup();
    let folder = Temp::folder();
    let sources = vec![table("people"), table("missing"), table("pets")];
    let mut request = batch(
        ExportLayout::FilePerObjectInFolder,
        &folder.0,
        csv(),
        sources,
    );
    request.error_policy = ExportErrorPolicy::Continue;
    let result = service()
        .export_many(&db, &request, &NullTaskContext, &c())
        .unwrap();
    let outcomes: Vec<_> = result.items.iter().map(|i| i.outcome).collect();
    assert_eq!(
        outcomes,
        [
            ExportItemOutcome::Exported,
            ExportItemOutcome::Failed,
            ExportItemOutcome::Exported
        ]
    );
    assert!(result.items[1].error.is_some());
    assert!(!folder.0.join("missing.csv").exists());

    let other = Temp::folder();
    request.destination_path = other.0.clone();
    request.error_policy = ExportErrorPolicy::Stop;
    let result = service()
        .export_many(&db, &request, &NullTaskContext, &c())
        .unwrap();
    let outcomes: Vec<_> = result.items.iter().map(|i| i.outcome).collect();
    assert_eq!(
        outcomes,
        [
            ExportItemOutcome::Exported,
            ExportItemOutcome::Failed,
            ExportItemOutcome::NotRun
        ]
    );
    assert!(!other.0.join("pets.csv").exists());
}

#[test]
fn several_objects_go_into_a_zip_archive_as_a_file_each() {
    let db = setup();
    let path = Temp::file(".zip");
    let mut request = batch(
        ExportLayout::FilePerObjectInZip,
        &path.0,
        csv(),
        vec![table("people"), table("missing"), table("pets")],
    );
    request.error_policy = ExportErrorPolicy::Continue;
    let result = service()
        .export_many(&db, &request, &NullTaskContext, &c())
        .unwrap();
    assert_eq!(result.exported_count(), 2);
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&path.0).unwrap()).unwrap();
    let mut names: Vec<String> = archive.file_names().map(str::to_string).collect();
    names.sort();
    assert_eq!(names, ["people.csv", "pets.csv"]);
    let mut text = String::new();
    std::io::Read::read_to_string(&mut archive.by_name("pets.csv").unwrap(), &mut text).unwrap();
    assert!(text.contains("Rex"));
}

#[test]
fn single_files_hold_a_table_per_object() {
    let db = setup();
    let xlsx = Temp::file(".xlsx");
    service()
        .export_many(
            &db,
            &batch(
                ExportLayout::SingleFile,
                &xlsx.0,
                Arc::new(ExcelDataFormat),
                vec![table("people"), table("pets")],
            ),
            &NullTaskContext,
            &c(),
        )
        .unwrap();
    use calamine::Reader;
    let workbook: calamine::Xlsx<_> = calamine::open_workbook(&xlsx.0).unwrap();
    assert_eq!(workbook.sheet_names(), ["people", "pets"]);

    let ods = Temp::file(".ods");
    service()
        .export_many(
            &db,
            &batch(
                ExportLayout::SingleFile,
                &ods.0,
                Arc::new(OpenDocumentSpreadsheetFormat),
                vec![table("people"), table("pets")],
            ),
            &NullTaskContext,
            &c(),
        )
        .unwrap();
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&ods.0).unwrap()).unwrap();
    let mut content = String::new();
    std::io::Read::read_to_string(&mut archive.by_name("content.xml").unwrap(), &mut content)
        .unwrap();
    assert!(
        content.find("table:name=\"people\"").unwrap()
            < content.find("table:name=\"pets\"").unwrap()
    );

    let sql = Temp::file(".sql");
    service()
        .export_many(
            &db,
            &batch(
                ExportLayout::SingleFile,
                &sql.0,
                Arc::new(SqlInsertDataFormat),
                vec![table("people"), table("pets")],
            ),
            &NullTaskContext,
            &c(),
        )
        .unwrap();
    let script = std::fs::read_to_string(&sql.0).unwrap();
    assert!(script.contains("INSERT INTO \"people\"") && script.contains("INSERT INTO \"pets\""));

    let refused = Temp::file(".csv");
    assert!(
        service()
            .export_many(
                &db,
                &batch(
                    ExportLayout::SingleFile,
                    &refused.0,
                    csv(),
                    vec![table("people"), table("pets")]
                ),
                &NullTaskContext,
                &c()
            )
            .is_err()
    );
}

#[test]
fn a_script_of_one_table_inserts_into_that_table() {
    let db = setup();
    let path = Temp::file(".sql");
    service()
        .export(
            &db,
            &ExportRequest::new(table("people"), Arc::new(SqlInsertDataFormat), &path.0),
            &NullTaskContext,
            &c(),
        )
        .unwrap();
    assert!(
        std::fs::read_to_string(&path.0)
            .unwrap()
            .contains("INSERT INTO \"people\"")
    );
}

fn node(name: &str, kind: MetadataNodeKind) -> MetadataNode {
    let mut n = MetadataNode::new(name, name, kind);
    n.qualified_name = Some(format!("\"{name}\""));
    n
}

#[test]
fn a_structure_script_recreates_the_objects_on_an_empty_database() {
    let db = setup();
    db.execute(
        "CREATE TABLE owners (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
         CREATE TABLE dogs (id INTEGER PRIMARY KEY, owner_id INTEGER REFERENCES owners (id));
         INSERT INTO owners VALUES (1, 'Ada');
         INSERT INTO dogs VALUES (1, 1);
         CREATE VIEW dog_owners AS SELECT dogs.id, owners.name FROM dogs JOIN owners ON owners.id = dogs.owner_id;",
    );
    let objects = vec![
        node("dog_owners", MetadataNodeKind::View),
        node("dogs", MetadataNodeKind::Table),
        node("owners", MetadataNodeKind::Table),
    ];
    let path = Temp::file(".sql");
    let mut request = ExportScriptRequest::new(objects, &path.0);
    request.include_data = true;
    let result = service()
        .export_script(&db, &request, &NullTaskContext, &c())
        .unwrap();
    assert_eq!(result.scripted_count(), 3);
    assert_eq!(result.row_count(), 2);
    let script = std::fs::read_to_string(&path.0).unwrap();
    let copy = TestDatabase::new();
    // The fake endpoint gives no table designs, so tables keep the requested order (dogs before
    // owners); the engine-designed ordering is covered by the unit tests of the planner.
    copy.execute(&format!(
        "PRAGMA foreign_keys = OFF;
{script}"
    ));
    assert_eq!(
        scalar(&copy, "SELECT name FROM dog_owners").as_deref(),
        Some("Ada")
    );
}

#[test]
fn a_structure_script_drops_what_depends_on_others_first() {
    let db = setup();
    db.execute("CREATE TABLE makers (id INTEGER PRIMARY KEY); CREATE VIEW maker_ids AS SELECT id FROM makers;");
    let path = Temp::file(".sql");
    let mut request = ExportScriptRequest::new(
        vec![
            node("makers", MetadataNodeKind::Table),
            node("maker_ids", MetadataNodeKind::View),
        ],
        &path.0,
    );
    request.include_drop = true;
    service()
        .export_script(&db, &request, &NullTaskContext, &c())
        .unwrap();
    let script = std::fs::read_to_string(&path.0).unwrap();
    let drop_view = script.find("DROP VIEW").unwrap();
    let drop_table = script.find("DROP TABLE").unwrap();
    let create_table = script.find("CREATE TABLE").unwrap();
    assert!(drop_view < drop_table && drop_table < create_table);
}

#[test]
fn an_import_leaves_out_the_columns_the_engine_computes() {
    let db = setup();
    let path = Temp::file(".csv");
    // Exported from the same table: the generated column is in the file too.
    std::fs::write(&path.0, "a,b,total\n2,3,5\n").unwrap();
    db.execute(
        "CREATE TABLE sums (a INTEGER, b INTEGER, total INTEGER GENERATED ALWAYS AS (a + b));",
    );
    assert_eq!(
        import(&db, &ImportRequest::new(&path.0, csv(), "\"sums\""))
            .unwrap()
            .inserted_rows,
        1
    );
    assert_eq!(scalar(&db, "SELECT total FROM sums").as_deref(), Some("5"));
    let schema = service()
        .read_target_schema(&db, "\"sums\"", &c())
        .unwrap()
        .unwrap();
    assert_eq!(schema.names(), vec!["a", "b"]);
}

#[test]
fn an_object_failing_half_way_leaves_no_entry_and_the_archive_reads() {
    let db = setup();
    let path = Temp::file(".zip");
    // The third row overflows at run time, after rows were already streamed into the entry.
    let failing = ExportSource::Query {
        sql: "SELECT id, CASE WHEN id = 3 THEN abs(-9223372036854775807 - 1) ELSE id END AS v \
              FROM people ORDER BY id"
            .into(),
        display_name: "broken".into(),
    };
    let mut request = batch(
        ExportLayout::FilePerObjectInZip,
        &path.0,
        csv(),
        vec![table("people"), failing, table("pets")],
    );
    request.batch_size = 1;
    request.error_policy = ExportErrorPolicy::Continue;
    let result = service()
        .export_many(&db, &request, &NullTaskContext, &c())
        .unwrap();
    let outcomes: Vec<_> = result.items.iter().map(|i| i.outcome).collect();
    assert_eq!(
        outcomes,
        [
            ExportItemOutcome::Exported,
            ExportItemOutcome::Failed,
            ExportItemOutcome::Exported
        ]
    );
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&path.0).unwrap()).unwrap();
    let mut names: Vec<String> = archive.file_names().map(str::to_string).collect();
    names.sort();
    assert_eq!(names, ["people.csv", "pets.csv"]);
    let mut text = String::new();
    std::io::Read::read_to_string(&mut archive.by_name("pets.csv").unwrap(), &mut text).unwrap();
    assert!(text.contains("Rex") && text.contains("Tom"));
}

#[test]
fn script_data_leaves_out_computed_columns_of_a_table_known_by_its_text() {
    let db = setup();
    db.execute(
        "CREATE TABLE sums (a INTEGER, b INTEGER, total INTEGER GENERATED ALWAYS AS (a + b));
         INSERT INTO sums (a, b) VALUES (2, 3);",
    );
    let path = Temp::file(".sql");
    let mut request =
        ExportScriptRequest::new(vec![node("sums", MetadataNodeKind::Table)], &path.0);
    request.include_data = true;
    let result = service()
        .export_script(&db, &request, &NullTaskContext, &c())
        .unwrap();
    assert_eq!(result.row_count(), 1);
    let script = std::fs::read_to_string(&path.0).unwrap();
    let copy = TestDatabase::new();
    copy.execute(&script);
    assert_eq!(
        scalar(&copy, "SELECT total FROM sums").as_deref(),
        Some("5")
    );
}

#[test]
fn a_table_whose_rows_cannot_be_read_is_recorded_and_the_script_goes_on() {
    let db = setup();
    // Its definition reads (by name), its rows do not (the qualified name points nowhere).
    let mut broken = node("people", MetadataNodeKind::Table);
    broken.qualified_name = Some("\"no_such_table\"".into());
    let path = Temp::file(".sql");
    let mut request =
        ExportScriptRequest::new(vec![broken, node("pets", MetadataNodeKind::Table)], &path.0);
    request.include_data = true;
    let result = service()
        .export_script(&db, &request, &NullTaskContext, &c())
        .unwrap();
    assert_eq!(result.items[0].outcome, ExportItemOutcome::Failed);
    assert!(result.items[0].error.is_some());
    assert_eq!(result.items[1].outcome, ExportItemOutcome::Exported);
    assert_eq!(result.items[1].row_count, 2);
    let script = std::fs::read_to_string(&path.0).unwrap();
    assert!(script.contains("-- No data for people"));
    let copy = TestDatabase::new();
    copy.execute(&script);
    assert_eq!(
        scalar(&copy, "SELECT count(*) FROM pets").as_deref(),
        Some("2")
    );
    assert_eq!(
        scalar(&copy, "SELECT count(*) FROM people").as_deref(),
        Some("0")
    );
}

#[test]
fn an_object_of_a_kind_never_scripted_carries_a_coded_reason() {
    let db = setup();
    let path = Temp::file(".sql");
    let request = ExportScriptRequest::new(
        vec![
            node("people", MetadataNodeKind::Table),
            node("people_seq", MetadataNodeKind::Sequence),
        ],
        &path.0,
    );
    let result = service()
        .export_script(&db, &request, &NullTaskContext, &c())
        .unwrap();
    match result.items[1].error.as_ref() {
        Some(GgsError::Detailed(d)) => {
            assert_eq!(d.code.as_deref(), Some("GGS-TRF-0037"));
            assert_eq!(d.message_key, "Error_ScriptKindNotScripted");
        }
        other => panic!("{other:?}"),
    }
}
