//! Round trips: writes a data set with every format that can also read one, then reads it back. A format that
//! exports something it cannot re-import is a data loss the user only discovers later.

mod common;

use common::TestDialect;
use gogosql_abstractions::{
    CancellationToken, DataColumn, DataRow, DataSchema, ExportSource, FormatOptions, Value,
    ValueKind,
};
use gogosql_transfer::formats::{csv, excel, fixed_width, json, sql_insert};
use gogosql_transfer::text::format_value;
use gogosql_transfer::*;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn schema() -> DataSchema {
    DataSchema {
        columns: vec![
            DataColumn {
                name: "id".into(),
                kind: ValueKind::Int,
                is_nullable: true,
            },
            DataColumn {
                name: "name".into(),
                kind: ValueKind::Text,
                is_nullable: true,
            },
            DataColumn {
                name: "amount".into(),
                kind: ValueKind::Decimal,
                is_nullable: true,
            },
        ],
    }
}

fn rows() -> Vec<DataRow> {
    vec![
        vec![
            Value::Int(1),
            Value::Text("Ada".into()),
            Value::Decimal("12.5".into()),
        ],
        vec![
            Value::Int(2),
            Value::Text("Grace, with a comma".into()),
            Value::Decimal("0".into()),
        ],
        vec![
            Value::Int(3),
            Value::Text("Quote \" and 'apostrophe'".into()),
            Value::Decimal("-3.25".into()),
        ],
        vec![Value::Int(4), Value::Null, Value::Decimal("1000000".into())],
    ]
}

fn text_schema(names: &[&str]) -> DataSchema {
    DataSchema {
        columns: names
            .iter()
            .map(|n| DataColumn {
                name: n.to_string(),
                kind: ValueKind::Text,
                is_nullable: true,
            })
            .collect(),
    }
}

fn texts(values: &[Option<&str>]) -> DataRow {
    values
        .iter()
        .map(|v| v.map_or(Value::Null, |t| Value::Text(t.into())))
        .collect()
}

fn readable() -> Vec<Arc<dyn DataFormat>> {
    vec![
        Arc::new(CsvDataFormat),
        Arc::new(JsonDataFormat),
        Arc::new(ExcelDataFormat),
        Arc::new(OpenDocumentSpreadsheetFormat),
        Arc::new(XmlDataFormat),
        Arc::new(ParquetDataFormat),
    ]
}

struct TempFile(PathBuf);

impl TempFile {
    fn new(format: &dyn DataFormat) -> Self {
        Self(std::env::temp_dir().join(format!(
            "gogosql-{}{}",
            uuid::Uuid::new_v4().simple(),
            format.extensions()[0]
        )))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn context() -> TransferContext {
    TransferContext::with_dialect(Arc::new(TestDialect))
}

fn write_with(
    format: &dyn DataFormat,
    path: &Path,
    options: &FormatOptions,
    schema: &DataSchema,
    rows: &[DataRow],
) {
    let cancel = CancellationToken::new();
    let file = File::create(path).unwrap();
    let mut sink = format
        .create_sink(Box::new(file), options, &context())
        .unwrap();
    sink.start(schema, &cancel).unwrap();
    sink.write(rows, &cancel).unwrap();
    sink.complete(&cancel).unwrap();
}

fn write(format: &dyn DataFormat, path: &Path, options: Option<&FormatOptions>) {
    let defaults = format.create_options();
    write_with(
        format,
        path,
        options.unwrap_or(&defaults),
        &schema(),
        &rows(),
    );
}

fn read(
    format: &dyn DataFormat,
    path: &Path,
    options: Option<&FormatOptions>,
) -> gogosql_abstractions::GgsResult<(DataSchema, Vec<DataRow>)> {
    let cancel = CancellationToken::new();
    let defaults = format.create_options();
    let file = File::open(path).unwrap();
    let mut source = format.open_source(
        Box::new(file),
        options.unwrap_or(&defaults),
        &TransferContext::none(),
    )?;
    let schema = source.read_schema(&cancel)?;
    let mut rows = Vec::new();
    for batch in Batches::of(source.as_mut(), 2, &cancel) {
        rows.extend(batch?);
    }
    Ok((schema, rows))
}

fn round_trip(
    format: &dyn DataFormat,
    options: Option<&FormatOptions>,
    schema: &DataSchema,
    rows: &[DataRow],
) -> Vec<DataRow> {
    let file = TempFile::new(format);
    let defaults = format.create_options();
    write_with(format, &file.0, options.unwrap_or(&defaults), schema, rows);
    read(format, &file.0, options).unwrap().1
}

fn shown(value: &Value) -> String {
    format_value(value)
}

#[test]
fn a_data_set_survives_a_write_and_a_read_back() {
    for format in readable() {
        let file = TempFile::new(format.as_ref());
        write(format.as_ref(), &file.0, None);
        let (schema, rows) = read(format.as_ref(), &file.0, None).unwrap();
        let id = format.id().0;
        assert_eq!(schema.names(), ["id", "name", "amount"], "{id}");
        assert_eq!(rows.len(), 4, "{id}");
        assert_eq!(shown(&rows[0][1]), "Ada", "{id}");
        assert_eq!(shown(&rows[1][1]), "Grace, with a comma", "{id}");
        assert_eq!(shown(&rows[2][1]), "Quote \" and 'apostrophe'", "{id}");
        assert!(rows[3][1].is_null(), "{id}: a null survives as a null");
    }
}

#[test]
fn every_writable_format_produces_a_non_empty_file() {
    for format in default_formats() {
        let file = TempFile::new(format.as_ref());
        write(format.as_ref(), &file.0, None);
        assert!(
            std::fs::metadata(&file.0).unwrap().len() > 0,
            "{}",
            format.id().0
        );
    }
}

#[test]
fn csv_honours_its_delimiter_and_null_placeholder() {
    let format = CsvDataFormat;
    let mut options = format.create_options();
    options.set(csv::DELIMITER_SETTING, ";");
    options.set(csv::NULL_TEXT_SETTING, "\\N");
    let file = TempFile::new(&format);
    write(&format, &file.0, Some(&options));
    let text = std::fs::read_to_string(&file.0).unwrap();
    assert!(text.contains("id;name;amount"));
    assert!(text.contains("\\N"));
    let (_, rows) = read(&format, &file.0, Some(&options)).unwrap();
    assert!(rows[3][1].is_null());
}

#[test]
fn csv_quotes_what_needs_quoting_and_ends_records_with_crlf() {
    let format = CsvDataFormat;
    let file = TempFile::new(&format);
    write(&format, &file.0, None);
    let text = std::fs::read_to_string(&file.0).unwrap();
    assert!(text.starts_with("id,name,amount\r\n1,Ada,12.5\r\n"));
    assert!(text.contains("\"Grace, with a comma\""));
    assert!(text.contains("\"Quote \"\" and 'apostrophe'\""));
}

#[test]
fn json_can_be_written_one_object_per_line() {
    let format = JsonDataFormat;
    let mut options = format.create_options();
    options.set(json::LAYOUT_SETTING, json::LINES_LAYOUT);
    let file = TempFile::new(&format);
    write(&format, &file.0, Some(&options));
    let text = std::fs::read_to_string(&file.0).unwrap();
    assert_eq!(text.lines().filter(|l| !l.trim().is_empty()).count(), 4);
    // The layout is detected on read.
    let (_, rows) = read(&format, &file.0, None).unwrap();
    assert_eq!(rows.len(), 4);
}

#[test]
fn json_keeps_numbers_as_numbers() {
    let format = JsonDataFormat;
    let file = TempFile::new(&format);
    write(&format, &file.0, None);
    let text = std::fs::read_to_string(&file.0).unwrap();
    assert!(text.contains("\"amount\": 12.5"));
    assert!(!text.contains("\"amount\": \"12.5\""));
}

#[test]
fn a_single_indented_json_object_is_one_record() {
    let format = JsonDataFormat;
    let file = TempFile::new(&format);
    std::fs::write(&file.0, "{\n  \"id\": 1,\n  \"amount\": 0.1\n}\n").unwrap();
    let (schema, rows) = read(&format, &file.0, None).unwrap();
    assert_eq!(schema.names(), ["id", "amount"]);
    assert_eq!(rows.len(), 1);
    // Read as a decimal, 0.1 is exactly the amount in the file; as a double it is not.
    assert_eq!(rows[0][1], Value::Decimal("0.1".into()));
}

#[test]
fn json_writes_a_number_that_is_not_finite_instead_of_failing() {
    let format = JsonDataFormat;
    let file = TempFile::new(&format);
    let schema = DataSchema {
        columns: vec![DataColumn {
            name: "x".into(),
            kind: ValueKind::Float,
            is_nullable: true,
        }],
    };
    write_with(
        &format,
        &file.0,
        &format.create_options(),
        &schema,
        &[
            vec![Value::Float(f64::NAN)],
            vec![Value::Float(f64::INFINITY)],
        ],
    );
    let text = std::fs::read_to_string(&file.0).unwrap();
    assert!(text.contains("\"NaN\""));
    assert!(text.contains("\"Infinity\""));
}

#[test]
fn the_sql_script_quotes_identifiers_and_escapes_literals_for_its_engine() {
    let format = SqlInsertDataFormat;
    let mut options = format.create_options();
    options.set(sql_insert::TABLE_NAME_SETTING, "people");
    let file = TempFile::new(&format);
    write(&format, &file.0, Some(&options));
    let text = std::fs::read_to_string(&file.0).unwrap();
    assert!(
        text.contains("INSERT INTO \"people\" (\"id\", \"name\", \"amount\") VALUES"),
        "{text}"
    );
    // The apostrophe in the data must be doubled, or the generated script would not parse.
    assert!(text.contains("''apostrophe''"));
    assert!(text.contains("NULL"));
}

#[test]
fn the_sql_script_keeps_a_dotted_source_name_whole_and_splits_a_quoted_one() {
    let format = SqlInsertDataFormat;
    let cancel = CancellationToken::new();
    let script = |context: &TransferContext| {
        let file = TempFile::new(&format);
        let mut sink = format
            .create_sink(
                Box::new(File::create(&file.0).unwrap()),
                &format.create_options(),
                context,
            )
            .unwrap();
        sink.start(&schema(), &cancel).unwrap();
        sink.write(&rows(), &cancel).unwrap();
        sink.complete(&cancel).unwrap();
        std::fs::read_to_string(&file.0).unwrap()
    };
    let display = TransferContext {
        source_name: Some("sales.2024".into()),
        ..context()
    };
    assert!(script(&display).contains("INSERT INTO \"sales.2024\" ("));
    let quoted = TransferContext {
        source_name: Some("dbo.orders".into()),
        source_qualified_name: Some("\"dbo\".\"orders\"".into()),
        ..context()
    };
    assert!(script(&quoted).contains("INSERT INTO \"dbo\".\"orders\" ("));
}

#[test]
fn the_sql_script_refuses_to_generate_without_a_known_engine() {
    let format = SqlInsertDataFormat;
    let result = format.create_sink(
        Box::new(Vec::<u8>::new()),
        &format.create_options(),
        &TransferContext::none(),
    );
    assert!(result.is_err());
}

#[test]
fn the_sql_script_and_markdown_cannot_be_read_back() {
    for format in [&SqlInsertDataFormat as &dyn DataFormat, &MarkdownDataFormat] {
        assert!(!format.can_read());
        let input = Box::new(std::io::Cursor::new(Vec::<u8>::new()));
        assert!(
            format
                .open_source(input, &format.create_options(), &TransferContext::none())
                .is_err()
        );
    }
}

#[test]
fn fixed_width_sizes_its_columns_from_the_data_when_no_widths_are_declared() {
    let format = FixedWidthDataFormat;
    let file = TempFile::new(&format);
    write(&format, &file.0, None);
    let text = std::fs::read_to_string(&file.0).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].contains("id"));
    assert!(lines[1].contains("Ada"));
    assert!(lines[2].contains("Grace, with a comma"));
}

#[test]
fn fixed_width_reads_back_when_the_widths_are_declared() {
    let format = FixedWidthDataFormat;
    let mut options = format.create_options();
    options.set(fixed_width::WIDTHS_SETTING, "6,24,12");
    let file = TempFile::new(&format);
    write(&format, &file.0, Some(&options));
    let (schema, rows) = read(&format, &file.0, Some(&options)).unwrap();
    assert_eq!(schema.names(), ["id", "name", "amount"]);
    assert_eq!(rows.len(), 4);
    assert_eq!(shown(&rows[0][1]), "Ada");
    assert!(rows[3][1].is_null());
}

#[test]
fn fixed_width_refuses_to_guess_where_a_column_ends() {
    let format = FixedWidthDataFormat;
    let file = TempFile::new(&format);
    write(&format, &file.0, None);
    assert!(read(&format, &file.0, None).is_err());
}

#[test]
fn a_fixed_width_row_of_missing_values_survives_the_round_trip() {
    let format = FixedWidthDataFormat;
    let mut options = format.create_options();
    options.set(fixed_width::WIDTHS_SETTING, "8,8");
    let rows = round_trip(
        &format,
        Some(&options),
        &text_schema(&["a", "b"]),
        &[
            texts(&[Some("x"), Some("y")]),
            texts(&[None, None]),
            texts(&[Some("z"), Some("w")]),
        ],
    );
    assert_eq!(rows.len(), 3);
    assert!(rows[1][0].is_null());
    assert_eq!(shown(&rows[2][0]), "z");
}

#[test]
fn a_fixed_width_value_with_a_line_break_stays_on_its_row() {
    let format = FixedWidthDataFormat;
    let mut options = format.create_options();
    options.set(fixed_width::WIDTHS_SETTING, "12,8");
    let rows = round_trip(
        &format,
        Some(&options),
        &text_schema(&["a", "b"]),
        &[
            texts(&[Some("one\ntwo"), Some("y")]),
            texts(&[Some("z"), Some("w")]),
        ],
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(shown(&rows[1][0]), "z");
}

/// A writer whose bytes the test can look at while the sink still owns it.
#[derive(Clone, Default)]
struct Shared(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Shared {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_fixed_width_export_with_declared_widths_is_written_as_it_goes() {
    let format = FixedWidthDataFormat;
    let mut options = format.create_options();
    options.set(fixed_width::WIDTHS_SETTING, "8,8");
    let output = Shared::default();
    let cancel = CancellationToken::new();
    let mut sink = format
        .create_sink(Box::new(output.clone()), &options, &TransferContext::none())
        .unwrap();
    sink.start(&text_schema(&["a", "b"]), &cancel).unwrap();
    let batch: Vec<DataRow> = (0..2000)
        .map(|i| vec![Value::Text("x".into()), Value::Text(i.to_string())])
        .collect();
    sink.write(&batch, &cancel).unwrap();
    assert!(!output.0.lock().unwrap().is_empty());
    sink.complete(&cancel).unwrap();
}

#[test]
fn parquet_keeps_numbers_as_numbers_rather_than_text() {
    let format = ParquetDataFormat;
    let file = TempFile::new(&format);
    write(&format, &file.0, None);
    let (schema, rows) = read(&format, &file.0, None).unwrap();
    assert!(schema.columns[0].kind.is_numeric());
    assert_eq!(rows[0][0], Value::Int(1));
    match &rows[0][2] {
        Value::Decimal(d) => assert_eq!(d.parse::<f64>().unwrap(), 12.5),
        other => panic!("expected a decimal, got {other:?}"),
    }
}

#[test]
fn parquet_keeps_every_decimal_place_the_data_has() {
    let format = ParquetDataFormat;
    let schema = DataSchema {
        columns: vec![DataColumn {
            name: "amount".into(),
            kind: ValueKind::Decimal,
            is_nullable: true,
        }],
    };
    let rows = round_trip(
        &format,
        None,
        &schema,
        &[vec![Value::Decimal("1.123456789012345678".into())]],
    );
    assert_eq!(rows[0][0], Value::Decimal("1.123456789012345678".into()));
}

#[test]
fn parquet_keeps_zoned_timestamps_as_instants() {
    use chrono::{DateTime, NaiveDate};
    let format = ParquetDataFormat;
    let schema = DataSchema {
        columns: vec![
            DataColumn {
                name: "at".into(),
                kind: ValueKind::DateTimeTz,
                is_nullable: true,
            },
            DataColumn {
                name: "local".into(),
                kind: ValueKind::DateTime,
                is_nullable: true,
            },
        ],
    };
    let zoned = DateTime::parse_from_rfc3339("2024-03-10T14:30:00.123456+02:00").unwrap();
    let naive = NaiveDate::from_ymd_opt(2024, 3, 10)
        .unwrap()
        .and_hms_opt(14, 30, 0)
        .unwrap();
    let file = TempFile::new(&format);
    write_with(
        &format,
        &file.0,
        &format.create_options(),
        &schema,
        &[vec![Value::DateTimeTz(zoned), Value::DateTime(naive)]],
    );
    let (read_schema, rows) = read(&format, &file.0, None).unwrap();
    assert_eq!(read_schema.columns[0].kind, ValueKind::DateTimeTz);
    assert_eq!(read_schema.columns[1].kind, ValueKind::DateTime);
    match &rows[0][0] {
        // The same instant, given in UTC.
        Value::DateTimeTz(at) => {
            assert_eq!(*at, zoned);
            assert_eq!(at.offset().local_minus_utc(), 0);
        }
        other => panic!("expected a zoned timestamp, got {other:?}"),
    }
    assert_eq!(rows[0][1], Value::DateTime(naive));
}

#[test]
fn parquet_keeps_dates_as_dates() {
    use chrono::NaiveDate;
    let format = ParquetDataFormat;
    let schema = DataSchema {
        columns: vec![DataColumn {
            name: "d".into(),
            kind: ValueKind::Date,
            is_nullable: true,
        }],
    };
    let before = NaiveDate::from_ymd_opt(1960, 2, 29).unwrap();
    let after = NaiveDate::from_ymd_opt(2024, 3, 10).unwrap();
    let file = TempFile::new(&format);
    write_with(
        &format,
        &file.0,
        &format.create_options(),
        &schema,
        &[
            vec![Value::Date(before)],
            vec![Value::Null],
            vec![Value::Date(after)],
        ],
    );
    let (read_schema, rows) = read(&format, &file.0, None).unwrap();
    assert_eq!(read_schema.columns[0].kind, ValueKind::Date);
    assert_eq!(rows[0][0], Value::Date(before));
    assert_eq!(rows[1][0], Value::Null);
    assert_eq!(rows[2][0], Value::Date(after));
}

#[test]
fn excel_keeps_dates_it_cannot_hold_as_text_and_avoids_reserved_sheet_names() {
    use chrono::NaiveDate;
    let format = ExcelDataFormat;
    let schema = DataSchema {
        columns: vec![DataColumn {
            name: "d".into(),
            kind: ValueKind::Date,
            is_nullable: true,
        }],
    };
    let sentinel = NaiveDate::from_ymd_opt(1, 1, 1).unwrap();
    let file = TempFile::new(&format);
    let cancel = CancellationToken::new();
    {
        let mut options = format.create_options();
        options.set(excel::SHEET_NAME_SETTING, "History");
        let mut sink = format
            .create_sink(
                Box::new(File::create(&file.0).unwrap()),
                &options,
                &context(),
            )
            .unwrap();
        sink.start(&schema, &cancel).unwrap();
        sink.write(&[vec![Value::Date(sentinel)]], &cancel).unwrap();
        sink.complete(&cancel).unwrap();
    }
    let (_, rows) = read(&format, &file.0, None).unwrap();
    assert_eq!(shown(&rows[0][0]), "0001-01-01");
    use calamine::Reader;
    let workbook: calamine::Xlsx<_> = calamine::open_workbook(&file.0).unwrap();
    assert_eq!(workbook.sheet_names(), ["History (2)"]);
}

#[test]
fn parquet_stores_a_column_as_text_when_a_value_is_not_of_its_type() {
    let format = ParquetDataFormat;
    let schema = DataSchema {
        columns: vec![DataColumn {
            name: "n".into(),
            kind: ValueKind::Int,
            is_nullable: true,
        }],
    };
    let rows = round_trip(
        &format,
        None,
        &schema,
        &[
            vec![Value::Int(1)],
            vec![Value::Text("not a number".into())],
        ],
    );
    assert_eq!(shown(&rows[0][0]), "1");
    assert_eq!(shown(&rows[1][0]), "not a number");
}

#[test]
fn parquet_refuses_to_write_a_file_with_no_columns() {
    let format = ParquetDataFormat;
    let cancel = CancellationToken::new();
    let mut sink = format
        .create_sink(
            Box::new(Vec::<u8>::new()),
            &format.create_options(),
            &TransferContext::none(),
        )
        .unwrap();
    let started = sink.start(
        &DataSchema {
            columns: Vec::new(),
        },
        &cancel,
    );
    assert!(started.is_err() || sink.complete(&cancel).is_err());
}

#[test]
fn the_markdown_table_escapes_what_would_break_it() {
    let format = MarkdownDataFormat;
    let file = TempFile::new(&format);
    write(&format, &file.0, None);
    let text = std::fs::read_to_string(&file.0).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("| id | name | amount |"));
    assert!(lines[1].contains("---:"));
    assert!(lines[3].contains("Grace, with a comma"));
}

#[test]
fn xml_keeps_a_column_name_that_is_not_a_legal_element_name() {
    let format = XmlDataFormat;
    let rows_in = [texts(&[Some("10"), Some("yes")])];
    let file = TempFile::new(&format);
    write_with(
        &format,
        &file.0,
        &format.create_options(),
        &text_schema(&["order total", "2024"]),
        &rows_in,
    );
    let (schema, rows) = read(&format, &file.0, None).unwrap();
    assert_eq!(schema.names(), ["order total", "2024"]);
    assert_eq!(shown(&rows[0][0]), "10");
}

#[test]
fn xml_drops_the_control_characters_it_cannot_hold() {
    let rows = round_trip(
        &XmlDataFormat,
        None,
        &text_schema(&["x"]),
        &[texts(&[Some("ab\0c")])],
    );
    assert_eq!(shown(&rows[0][0]), "abc");
}

#[test]
fn xml_keeps_whitespace_and_carriage_returns() {
    let rows = round_trip(
        &XmlDataFormat,
        None,
        &text_schema(&["a", "b"]),
        &[texts(&[Some("   "), Some("a\r\nb")])],
    );
    assert_eq!(shown(&rows[0][0]), "   ");
    assert_eq!(shown(&rows[0][1]), "a\r\nb");
}

#[test]
fn an_empty_file_without_a_header_has_no_rows() {
    let format = CsvDataFormat;
    let mut options = format.create_options();
    options.set(csv::HAS_HEADER_SETTING, "False");
    let file = TempFile::new(&format);
    std::fs::write(&file.0, "").unwrap();
    let (schema, rows) = read(&format, &file.0, Some(&options)).unwrap();
    assert!(schema.columns.is_empty());
    assert!(rows.is_empty());
}

#[test]
fn an_open_document_sheet_is_read_for_its_values_and_its_repeated_rows() {
    use std::io::Write;
    let content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content
    xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
    xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
    xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
  <office:body><office:spreadsheet><table:table table:name="Sheet1">
    <table:table-row>
      <table:table-cell office:value-type="string"><text:p>amount</text:p></table:table-cell>
      <table:table-cell office:value-type="string"><text:p>label</text:p></table:table-cell>
    </table:table-row>
    <table:table-row table:number-rows-repeated="3">
      <table:table-cell office:value-type="float" office:value="1234.5"><text:p>1.234,50</text:p></table:table-cell>
      <table:table-cell office:value-type="string"><text:p>a<text:s text:c="3"/>b</text:p></table:table-cell>
    </table:table-row>
    <table:table-row table:number-rows-repeated="1048000"><table:table-cell/></table:table-row>
  </table:table></office:spreadsheet></office:body>
</office:document-content>"#;
    let format = OpenDocumentSpreadsheetFormat;
    let file = TempFile::new(&format);
    {
        let mut zip = zip::ZipWriter::new(File::create(&file.0).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("mimetype", options).unwrap();
        zip.write_all(b"application/vnd.oasis.opendocument.spreadsheet")
            .unwrap();
        zip.start_file("content.xml", options).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
        zip.finish().unwrap();
    }
    let (_, rows) = read(&format, &file.0, None).unwrap();
    // Three identical rows stored once are three rows; the padding rows are none; the number is
    // the stored value, not its locale display; the spaces are all there.
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|r| shown(&r[0]) == "1234.5"));
    assert!(rows.iter().all(|r| shown(&r[1]) == "a   b"));
}

#[test]
fn an_open_document_export_types_numbers_dates_times_and_booleans() {
    use chrono::NaiveDate;
    use std::io::Read;
    let format = OpenDocumentSpreadsheetFormat;
    let column = |name: &str, kind| DataColumn {
        name: name.into(),
        kind,
        is_nullable: true,
    };
    let schema = DataSchema {
        columns: vec![
            column("n", ValueKind::Int),
            column("d", ValueKind::Decimal),
            column("day", ValueKind::Date),
            column("at", ValueKind::DateTime),
            column("t", ValueKind::Time),
            column("b", ValueKind::Bool),
            column("big", ValueKind::Decimal),
        ],
    };
    let day = NaiveDate::from_ymd_opt(2024, 3, 10).unwrap();
    let at = day.and_hms_milli_opt(14, 5, 9, 500).unwrap();
    let row = vec![
        Value::Int(42),
        Value::Decimal("12.50".into()),
        Value::Date(day),
        Value::DateTime(at),
        Value::Time(at.time()),
        Value::Bool(true),
        Value::Decimal("12345678901234567890.5".into()),
    ];
    let file = TempFile::new(&format);
    write_with(&format, &file.0, &format.create_options(), &schema, &[row]);
    let mut content = String::new();
    zip::ZipArchive::new(File::open(&file.0).unwrap())
        .unwrap()
        .by_name("content.xml")
        .unwrap()
        .read_to_string(&mut content)
        .unwrap();
    for expected in [
        r#"office:value-type="float" office:value="42""#,
        r#"office:value-type="float" office:value="12.50""#,
        r#"office:value-type="date" office:date-value="2024-03-10""#,
        r#"office:value-type="date" office:date-value="2024-03-10T14:05:09.500""#,
        r#"office:value-type="time" office:time-value="PT14H05M09.500S""#,
        r#"office:value-type="boolean" office:boolean-value="true""#,
    ] {
        assert!(content.contains(expected), "{expected}\n{content}");
    }
    // Too many digits for a spreadsheet number: kept as text.
    assert!(content.contains(
        r#"<table:table-cell office:value-type="string"><text:p>12345678901234567890.5"#
    ));
    let (_, rows) = read(&format, &file.0, None).unwrap();
    let shown_row: Vec<String> = rows[0].iter().map(shown).collect();
    assert_eq!(shown_row[0], "42");
    assert_eq!(shown_row[2], "2024-03-10");
    assert_eq!(shown_row[4], "14:05:09.5");
    assert_eq!(shown_row[5], "true");
}

#[test]
fn an_open_document_cell_keeps_its_spaces_tabs_and_lines() {
    let rows = round_trip(
        &OpenDocumentSpreadsheetFormat,
        None,
        &text_schema(&["x"]),
        &[
            texts(&[Some(" a   b\tc ")]),
            texts(&[Some("first\nsecond")]),
        ],
    );
    assert_eq!(shown(&rows[0][0]), " a   b\tc ");
    assert_eq!(shown(&rows[1][0]), "first\nsecond");
}

#[test]
fn an_open_document_row_of_missing_values_between_rows_is_kept() {
    let rows = round_trip(
        &OpenDocumentSpreadsheetFormat,
        None,
        &text_schema(&["a", "b"]),
        &[
            texts(&[Some("x"), Some("y")]),
            texts(&[None, None]),
            texts(&[Some("z"), Some("w")]),
        ],
    );
    assert_eq!(rows.len(), 3);
    assert_eq!(shown(&rows[2][0]), "z");
}

#[test]
fn a_workbook_without_the_default_sheet_name_is_read_from_its_first_sheet() {
    let format = ExcelDataFormat;
    let mut options = format.create_options();
    options.set(formats::excel::SHEET_NAME_SETTING, "Foglio1");
    let file = TempFile::new(&format);
    write(&format, &file.0, Some(&options));
    let (_, rows) = read(&format, &file.0, None).unwrap();
    assert_eq!(rows.len(), 4);
}

#[test]
fn sheet_names_are_made_valid_and_unique_in_a_workbook() {
    let format = ExcelDataFormat;
    let file = TempFile::new(&format);
    let cancel = CancellationToken::new();
    {
        let mut sink = format
            .create_multi_table_sink(
                Box::new(File::create(&file.0).unwrap()),
                &format.create_options(),
                &TransferContext::none(),
            )
            .unwrap();
        for name in ["a/b", "A_B", "x".repeat(40).as_str()] {
            sink.begin_table(TableName::display(name), &text_schema(&["c"]), &cancel)
                .unwrap();
            sink.write(&[texts(&[Some("v")])], &cancel).unwrap();
            sink.end_table(&cancel).unwrap();
        }
        sink.complete(&cancel).unwrap();
    }
    use calamine::Reader;
    let workbook: calamine::Xlsx<_> = calamine::open_workbook(&file.0).unwrap();
    let names = workbook.sheet_names();
    assert_eq!(names.len(), 3);
    assert!(
        names
            .iter()
            .all(|n| n.chars().count() <= 31 && !n.contains('/'))
    );
    let lowered: std::collections::HashSet<String> =
        names.iter().map(|n| n.to_lowercase()).collect();
    assert_eq!(lowered.len(), 3);
}

#[test]
fn rows_are_copied_as_text_for_the_clipboard() {
    use gogosql_abstractions::ResultColumn;
    let columns = vec![
        ResultColumn {
            ordinal: 0,
            name: "id".into(),
            engine_type_name: "int".into(),
            kind: ValueKind::Int,
            hidden: false,
        },
        ResultColumn {
            ordinal: 1,
            name: "name".into(),
            engine_type_name: "text".into(),
            kind: ValueKind::Text,
            hidden: false,
        },
    ];
    let rows = vec![
        vec![Value::Int(1), Value::Text("it's".into())],
        vec![Value::Int(2), Value::Null],
    ];
    let tsv = copy_rows_as("tsv", &columns, &rows, &TransferContext::none(), None).unwrap();
    assert!(tsv.starts_with("id\tname\r\n1\tit's\r\n"), "{tsv}");
    let csv = copy_rows_as("csv", &columns, &rows, &TransferContext::none(), None).unwrap();
    assert!(csv.starts_with("id,name\r\n"));
    let json = copy_rows_as("json", &columns, &rows, &TransferContext::none(), None).unwrap();
    assert!(json.contains("\"name\": null"));
    let markdown =
        copy_rows_as("markdown", &columns, &rows, &TransferContext::none(), None).unwrap();
    assert!(markdown.starts_with("| id | name |"));
    let mut context = context();
    context.source_name = Some("people".into());
    let sql = copy_rows_as("sql", &columns, &rows, &context, None).unwrap();
    assert!(sql.contains("INSERT INTO \"people\""), "{sql}");
    assert!(sql.contains("'it''s'"));
    assert!(copy_rows_as("sql", &columns, &rows, &TransferContext::none(), None).is_err());
    assert!(copy_rows_as("pdf", &columns, &rows, &TransferContext::none(), None).is_err());
    // A text past the limit is refused with its own code, ragged rows are padded.
    let ragged = [vec![Value::Int(1)]];
    let padded = copy_rows_as("tsv", &columns, &ragged, &TransferContext::none(), None).unwrap();
    assert!(padded.contains("1\t\r\n"), "{padded:?}");
    let big: Vec<Vec<Value>> = (0..5000)
        .map(|i| vec![Value::Int(i), Value::Text("x".repeat(40))])
        .collect();
    let too_large = copy_rows_as(
        "csv",
        &columns,
        &big,
        &TransferContext::none(),
        Some(10_000),
    )
    .unwrap_err();
    assert!(
        gogosql_transfer::is_copy_too_large(&too_large),
        "{too_large}"
    );
    assert!(
        copy_rows_as(
            "csv",
            &columns,
            &big,
            &TransferContext::none(),
            Some(1 << 20)
        )
        .is_ok()
    );
}

/// A large export arrives in many batches; the streaming sinks (Parquet row groups from a spool,
/// constant-memory worksheets, ODS content streamed into the archive) must still write every row,
/// in order, with the column types decided by the whole data set.
#[test]
fn a_large_export_in_many_batches_stays_correct() {
    let formats: Vec<(Arc<dyn DataFormat>, usize)> = vec![
        // More rows than one Parquet row group holds.
        (Arc::new(ParquetDataFormat), 150_000),
        (Arc::new(ExcelDataFormat), 30_000),
        (Arc::new(OpenDocumentSpreadsheetFormat), 30_000),
    ];
    for (format, count) in formats {
        let id = format.id().0;
        let file = TempFile::new(format.as_ref());
        let cancel = CancellationToken::new();
        let mut sink = format
            .create_sink(
                Box::new(File::create(&file.0).unwrap()),
                &format.create_options(),
                &context(),
            )
            .unwrap();
        sink.start(&schema(), &cancel).unwrap();
        let row = |i: usize| -> DataRow {
            // The last row widens the decimal scale and puts text in the integer column, which
            // only a writer that has seen every row can store without loss.
            if i + 1 == count {
                return vec![
                    Value::Text("last".into()),
                    Value::Text(format!("name {i}")),
                    Value::Decimal("0.125".into()),
                ];
            }
            vec![
                Value::Int(i as i64),
                if i.is_multiple_of(7) {
                    Value::Null
                } else {
                    Value::Text(format!("name {i}"))
                },
                Value::Decimal(format!("{i}.5")),
            ]
        };
        for start in (0..count).step_by(1000) {
            let batch: Vec<DataRow> = (start..(start + 1000).min(count)).map(row).collect();
            sink.write(&batch, &cancel).unwrap();
        }
        sink.complete(&cancel).unwrap();

        let (_, back) = read(format.as_ref(), &file.0, None).unwrap();
        assert_eq!(back.len(), count, "{id}");
        for i in [
            0,
            1,
            7,
            65_535,
            65_536,
            65_537,
            count / 2,
            count - 2,
            count - 1,
        ] {
            if i >= count {
                continue;
            }
            let expected = row(i);
            for c in 0..3 {
                let got = shown(&back[i][c]);
                let want = shown(&expected[c]);
                let numeric_equal = matches!(
                    (got.parse::<f64>(), want.parse::<f64>()),
                    (Ok(a), Ok(b)) if a == b
                );
                assert!(
                    got == want || numeric_equal || (expected[c].is_null() && got.is_empty()),
                    "{id} row {i} col {c}: {got:?} != {want:?}"
                );
            }
        }
    }
}

#[test]
fn a_spreadsheet_read_with_a_row_limit_stops_after_those_rows() {
    let schema = text_schema(&["a"]);
    let many: Vec<DataRow> = (0..300)
        .map(|i| vec![Value::Text(format!("r{i}"))])
        .collect();
    let formats: [Arc<dyn DataFormat>; 2] = [
        Arc::new(ExcelDataFormat),
        Arc::new(OpenDocumentSpreadsheetFormat),
    ];
    for format in formats {
        let file = TempFile::new(format.as_ref());
        let options = format.create_options();
        write_with(format.as_ref(), &file.0, &options, &schema, &many);
        let cancel = CancellationToken::new();
        let limited = TransferContext {
            row_limit: Some(5),
            ..TransferContext::none()
        };
        let mut source = format
            .open_source(Box::new(File::open(&file.0).unwrap()), &options, &limited)
            .unwrap();
        assert_eq!(source.read_schema(&cancel).unwrap().columns[0].name, "a");
        let mut rows = Vec::new();
        for batch in Batches::of(source.as_mut(), 100, &cancel) {
            rows.extend(batch.unwrap());
        }
        assert_eq!(rows.len(), 5, "{}", format.extensions()[0]);
        assert_eq!(shown(&rows[4][0]), "r4");
    }
}

#[test]
fn a_multi_table_script_keeps_dots_inside_each_tables_own_name() {
    let format = SqlInsertDataFormat;
    let cancel = CancellationToken::new();
    let file = TempFile::new(&format);
    {
        let mut sink = format
            .create_multi_table_sink(
                Box::new(File::create(&file.0).unwrap()),
                &format.create_options(),
                &context(),
            )
            .unwrap();
        let sales = ExportSource::Table {
            qualified_name: "\"dbo\".\"sales.2024\"".into(),
            display_name: "dbo.sales.2024".into(),
        };
        let query = ExportSource::Query {
            sql: "SELECT 1".into(),
            display_name: "a.b".into(),
        };
        for source in [&sales, &query] {
            sink.begin_table(TableName::of(source), &text_schema(&["c"]), &cancel)
                .unwrap();
            sink.write(&[texts(&[Some("v")])], &cancel).unwrap();
            sink.end_table(&cancel).unwrap();
        }
        sink.complete(&cancel).unwrap();
    }
    let text = std::fs::read_to_string(&file.0).unwrap();
    assert!(
        text.contains("INSERT INTO \"dbo\".\"sales.2024\" (\"c\")"),
        "{text}"
    );
    assert!(text.contains("INSERT INTO \"a.b\" (\"c\")"), "{text}");
}

#[test]
fn a_workbook_is_streamed_from_where_its_values_are_with_gaps_kept() {
    let format = ExcelDataFormat;
    let file = TempFile::new(&format);
    {
        let mut workbook = rust_xlsxwriter::Workbook::new();
        let sheet = workbook.add_worksheet();
        sheet.set_name("data").unwrap();
        // Header at B2:C2, a row, an empty row, then a row with only its second value.
        sheet.write_string(1, 1, "h1").unwrap();
        sheet.write_string(1, 2, "h2").unwrap();
        sheet.write_number(2, 1, 1.0).unwrap();
        sheet.write_string(4, 2, "x").unwrap();
        workbook.save(&file.0).unwrap();
    }
    // The default "Data" finds "data", ignoring case.
    let (schema, rows) = read(&format, &file.0, None).unwrap();
    let names: Vec<&str> = schema.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["h1", "h2"]);
    assert_eq!(rows.len(), 3);
    assert_eq!(shown(&rows[0][0]), "1");
    assert!(rows[0][1].is_null() && rows[1].iter().all(Value::is_null));
    assert!(rows[2][0].is_null());
    assert_eq!(shown(&rows[2][1]), "x");
}

/// The code of a failed read, from its debug form.
fn error_code(result: gogosql_abstractions::GgsResult<(DataSchema, Vec<DataRow>)>) -> String {
    format!("{:?}", result.expect_err("the read was expected to fail"))
}

#[test]
fn csv_guards_the_header_as_well_as_the_values() {
    let format = CsvDataFormat;
    let mut options = format.create_options();
    options.set(csv::FORMULA_GUARD_SETTING, "true");
    let file = TempFile::new(&format);
    write_with(
        &format,
        &file.0,
        &options,
        &text_schema(&["=HYPERLINK(1)", "plain"]),
        &[texts(&[Some("@cmd"), Some("ok")])],
    );
    let text = std::fs::read_to_string(&file.0).unwrap();
    assert!(
        text.starts_with("'=HYPERLINK(1),plain\r\n'@cmd,ok\r\n"),
        "{text}"
    );
}

#[test]
fn csv_refuses_a_row_wider_than_its_columns() {
    let format = CsvDataFormat;
    let mut options = format.create_options();
    options.set(csv::HAS_HEADER_SETTING, "false");
    let file = TempFile::new(&format);
    std::fs::write(&file.0, "a,b\nc,d,e\n").unwrap();
    assert!(error_code(read(&format, &file.0, Some(&options))).contains("GGS-TRF-0042"));
    // Empty trailing fields lose nothing and are read.
    std::fs::write(&file.0, "a,b\nc,d,\n").unwrap();
    assert_eq!(read(&format, &file.0, Some(&options)).unwrap().1.len(), 2);
}

#[test]
fn xml_keeps_cells_of_different_namespaces_apart() {
    let format = XmlDataFormat;
    let file = TempFile::new(&format);
    std::fs::write(
        &file.0,
        r#"<rows xmlns:a="urn:a" xmlns:b="urn:b"><row><a:x>1</a:x><b:x>2</b:x></row></rows>"#,
    )
    .unwrap();
    let (schema, rows) = read(&format, &file.0, None).unwrap();
    assert_eq!(schema.names(), ["x", "x_2"]);
    assert_eq!(rows[0], texts(&[Some("1"), Some("2")]));
}

#[test]
fn xml_names_of_unicode_symbols_still_make_a_valid_document() {
    let format = XmlDataFormat;
    let file = TempFile::new(&format);
    write_with(
        &format,
        &file.0,
        &format.create_options(),
        &text_schema(&["m²"]),
        &[texts(&[Some("4")])],
    );
    // `²` is a digit to Unicode but no XML name character.
    let text = std::fs::read_to_string(&file.0).unwrap();
    assert!(text.contains("<m_ name=\"m²\">4</m_>"), "{text}");
    let (schema, rows) = read(&format, &file.0, None).unwrap();
    assert_eq!(schema.names(), ["m²"]);
    assert_eq!(rows[0], texts(&[Some("4")]));
}

#[test]
fn excel_refuses_a_cell_past_the_last_column() {
    use std::io::{Read, Write};
    let format = ExcelDataFormat;
    let file = TempFile::new(&format);
    write_with(
        &format,
        &file.0,
        &format.create_options(),
        &text_schema(&["a", "b"]),
        &[texts(&[Some("1"), Some("2")])],
    );
    // Move the cell B2 to column XFE, one past the last a worksheet holds.
    let mut archive = zip::ZipArchive::new(File::open(&file.0).unwrap()).unwrap();
    let crafted = TempFile::new(&format);
    let mut out = zip::ZipWriter::new(File::create(&crafted.0).unwrap());
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).unwrap();
        let name = entry.name().to_string();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        if name == "xl/worksheets/sheet1.xml" {
            let text = String::from_utf8(bytes).unwrap();
            assert!(text.contains("r=\"B2\""), "{text}");
            bytes = text.replace("r=\"B2\"", "r=\"XFE2\"").into_bytes();
        }
        out.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        out.write_all(&bytes).unwrap();
    }
    out.finish().unwrap();
    assert!(error_code(read(&format, &crafted.0, None)).contains("GGS-TRF-0018"));
}

#[test]
fn parquet_column_names_spelled_alike_are_made_unique() {
    let format = ParquetDataFormat;
    let file = TempFile::new(&format);
    write_with(
        &format,
        &file.0,
        &format.create_options(),
        &text_schema(&["Id", "id"]),
        &[texts(&[Some("1"), Some("2")])],
    );
    let (schema, rows) = read(&format, &file.0, None).unwrap();
    assert_eq!(schema.names(), ["Id", "id_2"]);
    assert_eq!(rows[0], texts(&[Some("1"), Some("2")]));
}
