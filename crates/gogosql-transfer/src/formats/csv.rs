//! Delimited text, the format every other tool can read.

use crate::encoding::{ENCODING_CHOICES, Encoding, TextAt, decode};
use crate::format::*;
use crate::text::format_value;
use gogosql_abstractions::{
    CancellationToken, DataColumn, DataRow, DataSchema, FormatId, FormatOptions, FormatSetting,
    GgsResult, Value, ValueKind,
};
use std::io::{BufWriter, Read, Write};

pub const DELIMITER_SETTING: &str = "Delimiter";
pub const HAS_HEADER_SETTING: &str = "HasHeader";
pub const NULL_TEXT_SETTING: &str = "NullText";
pub use crate::encoding::ENCODING_SETTING;
/// Prefixes text starting with `=`, `+`, `-` or `@` with `'` so spreadsheets do not run it.
pub const FORMULA_GUARD_SETTING: &str = "FormulaGuard";

/// The line break written after every record, whatever the platform (RFC 4180).
const RECORD_END: &str = "\r\n";

#[derive(Debug, Default, Clone, Copy)]
pub struct CsvDataFormat;

impl DataFormat for CsvDataFormat {
    fn id(&self) -> FormatId {
        FormatId("csv".into())
    }
    fn display_name_key(&self) -> &'static str {
        "Format_Csv"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &[".csv", ".tsv", ".txt"]
    }
    fn can_read(&self) -> bool {
        true
    }
    fn can_write(&self) -> bool {
        true
    }
    fn create_options(&self) -> FormatOptions {
        options(vec![
            FormatSetting::choice(
                DELIMITER_SETTING,
                "Format_Delimiter",
                ",",
                &[",", ";", "|", "\\t"],
            )
            .hint("Format_Delimiter_Hint"),
            FormatSetting::flag(HAS_HEADER_SETTING, "Format_HasHeader", true),
            FormatSetting::text(NULL_TEXT_SETTING, "Format_NullText", "")
                .hint("Format_NullText_Hint"),
            FormatSetting::choice(
                ENCODING_SETTING,
                "Format_Encoding",
                "utf-8",
                ENCODING_CHOICES,
            ),
            FormatSetting::flag(FORMULA_GUARD_SETTING, "Format_FormulaGuard", false),
        ])
    }
    fn open_source(
        &self,
        input: Input,
        options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSource>> {
        Ok(Box::new(CsvSource::new(input, options)?))
    }
    fn create_sink(
        &self,
        output: Output,
        options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSink>> {
        Ok(Box::new(CsvSink::new(output, options)?))
    }
}

pub(crate) struct CsvSource {
    reader: Option<csv::Reader<Box<dyn Read + Send>>>,
    input: Option<Input>,
    has_header: bool,
    null_text: String,
    delimiter: u8,
    encoding: Encoding,
    schema: Option<DataSchema>,
    /// Without a header the first row is read to count the columns and replayed as data.
    replay: Option<csv::ByteRecord>,
}

impl CsvSource {
    fn new(input: Input, options: &FormatOptions) -> GgsResult<Self> {
        let delimiter = super::check_delimiter(option_character(options, DELIMITER_SETTING, ','))?;
        Ok(Self {
            reader: None,
            input: Some(input),
            has_header: option_flag(options, HAS_HEADER_SETTING, true),
            null_text: options.text(NULL_TEXT_SETTING, ""),
            delimiter,
            encoding: Encoding::of(options),
            schema: None,
            replay: None,
        })
    }

    fn reader(&mut self) -> GgsResult<&mut csv::Reader<Box<dyn Read + Send>>> {
        if self.reader.is_none() {
            let input = self
                .input
                .take()
                .ok_or_else(|| not_supported("The file was already read."))?;
            let stream = self.encoding.reader(input).map_err(io_error)?;
            self.reader = Some(
                csv::ReaderBuilder::new()
                    .delimiter(self.delimiter)
                    .has_headers(false)
                    .flexible(true)
                    .from_reader(stream),
            );
        }
        Ok(self.reader.as_mut().expect("reader was just created"))
    }

    /// Reads one row, deciding what counts as a missing value.
    ///
    /// Delimited text cannot tell an empty string from a null: both are written as nothing at
    /// all. With an explicit placeholder configured, only that placeholder is a null and an empty
    /// field is an empty string. Without one, an empty field is read as null, which is what makes a
    /// file exported from a table import back into it unchanged, and what every other tool does.
    fn to_row(&self, record: &csv::ByteRecord, columns: usize) -> GgsResult<DataRow> {
        let line = record.position().map_or(0, |p| p.line());
        // Without a header the first row sets the columns; a longer row would lose its last
        // fields without a word, so it stops the read naming its line. (With a header, extra
        // fields past the named columns have no name to go under either.)
        if record.len() > columns && record.iter().skip(columns).any(|f| !f.is_empty()) {
            return Err(TransferError::CsvRowTooWide { line, columns }.into());
        }
        (0..columns)
            .map(|i| {
                let Some(raw) = record.get(i) else {
                    return Ok(Value::Null);
                };
                let raw = decode(raw, TextAt::Line(line))?;
                Ok(if !self.null_text.is_empty() {
                    if raw == self.null_text {
                        Value::Null
                    } else {
                        Value::Text(raw.to_owned())
                    }
                } else if raw.is_empty() {
                    Value::Null
                } else {
                    Value::Text(raw.to_owned())
                })
            })
            .collect()
    }
}

impl DataSource for CsvSource {
    fn read_schema(&mut self, _cancel: &CancellationToken) -> GgsResult<DataSchema> {
        if let Some(schema) = &self.schema {
            return Ok(schema.clone());
        }
        let has_header = self.has_header;
        let mut first = csv::ByteRecord::new();
        let read = self
            .reader()?
            .read_byte_record(&mut first)
            .map_err(io_error)?;
        let schema = if !read {
            DataSchema::default()
        } else if has_header {
            let names = first
                .iter()
                .map(|name| decode(name, TextAt::Line(1)).map(str::to_owned))
                .collect::<GgsResult<Vec<_>>>()?;
            DataSchema {
                columns: super::unique_names(names)
                    .into_iter()
                    .map(text_column)
                    .collect(),
            }
        } else {
            // Without a header the columns have no names of their own, so they are numbered.
            let columns = (1..=first.len())
                .map(|i| text_column(format!("column{i}")))
                .collect();
            self.replay = Some(first);
            DataSchema { columns }
        };
        self.schema = Some(schema.clone());
        Ok(schema)
    }

    fn read_batch(
        &mut self,
        batch_size: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<DataRow>>> {
        let columns = self.read_schema(cancel)?.columns.len();
        let mut rows = Vec::new();
        // With no header the row consumed while reading the schema is data and must not be lost.
        if let Some(first) = self.replay.take()
            && columns > 0
        {
            rows.push(self.to_row(&first, columns)?);
        }
        let mut record = csv::ByteRecord::new();
        while rows.len() < batch_size.max(1) {
            check(cancel)?;
            if !self
                .reader()?
                .read_byte_record(&mut record)
                .map_err(io_error)?
            {
                break;
            }
            rows.push(self.to_row(&record, columns)?);
        }
        Ok(if rows.is_empty() { None } else { Some(rows) })
    }
}

fn text_column(name: String) -> DataColumn {
    DataColumn {
        name,
        kind: ValueKind::Text,
        is_nullable: true,
    }
}

pub(crate) struct CsvSink {
    writer: BufWriter<Output>,
    has_header: bool,
    null_text: String,
    delimiter: char,
    encoding: Encoding,
    formula_guard: bool,
    columns: usize,
    started: bool,
    /// One record in the chosen encoding, reused for every record.
    bytes: Vec<u8>,
}

impl CsvSink {
    pub(crate) fn new(output: Output, options: &FormatOptions) -> GgsResult<Self> {
        let delimiter = option_character(options, DELIMITER_SETTING, ',');
        super::check_delimiter(delimiter)?;
        Ok(Self {
            writer: BufWriter::with_capacity(1 << 16, output),
            has_header: option_flag(options, HAS_HEADER_SETTING, true),
            null_text: options.text(NULL_TEXT_SETTING, ""),
            delimiter,
            encoding: Encoding::of(options),
            formula_guard: option_flag(options, FORMULA_GUARD_SETTING, false),
            columns: 0,
            started: false,
            bytes: Vec::new(),
        })
    }

    /// Text as written with the formula guard on: one starting with `=`, `+`, `-`, `@`, a tab
    /// or a carriage return is prefixed with `'`, so a spreadsheet shows it rather than runs it.
    /// The one rule for header names and text values.
    fn guarded<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        if self.formula_guard && text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
            std::borrow::Cow::Owned(format!("'{text}"))
        } else {
            std::borrow::Cow::Borrowed(text)
        }
    }

    fn put(&mut self, text: &str) -> GgsResult<()> {
        self.bytes.clear();
        self.encoding.encode_into(text, &mut self.bytes)?;
        self.writer.write_all(&self.bytes).map_err(io_error)
    }

    fn write_record<'a>(&mut self, fields: impl Iterator<Item = &'a str>) -> GgsResult<()> {
        let mut line = String::new();
        for (i, field) in fields.enumerate() {
            if i > 0 {
                line.push(self.delimiter);
            }
            quote_field(field, self.delimiter, &mut line);
        }
        line.push_str(RECORD_END);
        self.put(&line)
    }

    fn ensure_preamble(&mut self) -> GgsResult<()> {
        if !self.started {
            self.started = true;
            self.writer
                .write_all(self.encoding.preamble())
                .map_err(io_error)?;
        }
        Ok(())
    }
}

/// Quotes a field when it holds the delimiter, a quote or a
/// line break, or starts or ends with a space; quotes inside are doubled.
pub(crate) fn quote_field(field: &str, delimiter: char, out: &mut String) {
    let needs = field.contains(delimiter)
        || field.contains(['"', '\r', '\n'])
        || field.starts_with(' ')
        || field.ends_with(' ');
    if needs {
        out.push('"');
        out.push_str(&field.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(field);
    }
}

impl DataSink for CsvSink {
    fn start(&mut self, schema: &DataSchema, _cancel: &CancellationToken) -> GgsResult<()> {
        self.ensure_preamble()?;
        self.columns = schema.columns.len();
        if !self.has_header {
            return Ok(());
        }
        // A header is opened by the spreadsheet like any other cell: guarded the same way.
        let names: Vec<String> = schema
            .columns
            .iter()
            .map(|c| self.guarded(&c.name).into_owned())
            .collect();
        self.write_record(names.iter().map(String::as_str))
    }

    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        self.ensure_preamble()?;
        for row in rows {
            check(cancel)?;
            let cells: Vec<String> = (0..self.columns)
                .map(|i| match row.get(i) {
                    None | Some(Value::Null) => self.null_text.clone(),
                    Some(Value::Text(t)) => self.guarded(t).into_owned(),
                    Some(v) => format_value(v),
                })
                .collect();
            self.write_record(cells.iter().map(String::as_str))?;
        }
        Ok(())
    }

    fn complete(&mut self, _cancel: &CancellationToken) -> GgsResult<()> {
        self.ensure_preamble()?;
        self.writer.flush().map_err(io_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(bytes: &[u8], encoding: &str) -> GgsResult<Vec<DataRow>> {
        let cancel = CancellationToken::new();
        let mut options = CsvDataFormat.create_options();
        options.set(DELIMITER_SETTING, ";");
        options.set(ENCODING_SETTING, encoding);
        let mut source = CsvDataFormat.open_source(
            Box::new(std::io::Cursor::new(bytes.to_vec())),
            &options,
            &TransferContext::none(),
        )?;
        source.read_schema(&cancel)?;
        Ok(source.read_batch(100, &cancel)?.unwrap_or_default())
    }

    #[test]
    fn latin1_bytes_are_refused_as_utf8_and_read_as_latin1() {
        let file = b"city;sign\nRoma;x\ncitt\xe0;\xa4\n";
        match read_all(file, "utf-8").unwrap_err() {
            gogosql_abstractions::GgsError::Detailed(d) => {
                assert_eq!(d.code.as_deref(), Some("GGS-TRF-0003"));
                assert_eq!(d.message_arguments, ["3"]);
            }
            other => panic!("{other:?}"),
        }
        let rows = read_all(file, "latin1").unwrap();
        assert_eq!(rows[1][0], Value::Text("città".into()));
        assert_eq!(rows[1][1], Value::Text("\u{a4}".into()));
    }

    #[test]
    fn a_latin1_export_refuses_a_character_it_cannot_hold() {
        let cancel = CancellationToken::new();
        let mut options = CsvDataFormat.create_options();
        options.set(ENCODING_SETTING, "latin1");
        let mut sink = CsvDataFormat
            .create_sink(
                Box::new(std::io::sink()),
                &options,
                &TransferContext::none(),
            )
            .unwrap();
        let schema = DataSchema {
            columns: vec![text_column("a".into())],
        };
        sink.start(&schema, &cancel).unwrap();
        sink.write(&[vec![Value::Text("città".into())]], &cancel)
            .unwrap();
        assert!(
            sink.write(&[vec![Value::Text("€".into())]], &cancel)
                .is_err()
        );
    }

    #[test]
    fn the_formula_guard_covers_tab_and_carriage_return_prefixes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.csv");
        let cancel = CancellationToken::new();
        let mut options = CsvDataFormat.create_options();
        options.set(FORMULA_GUARD_SETTING, "true");
        {
            let mut sink = CsvDataFormat
                .create_sink(
                    Box::new(std::fs::File::create(&path).unwrap()),
                    &options,
                    &TransferContext::none(),
                )
                .unwrap();
            let schema = DataSchema {
                columns: vec![gogosql_abstractions::DataColumn {
                    name: "c".into(),
                    kind: gogosql_abstractions::ValueKind::Text,
                    is_nullable: true,
                }],
            };
            sink.start(&schema, &cancel).unwrap();
            let rows: Vec<DataRow> = ["\t=1", "\r=2", "ok"]
                .iter()
                .map(|v| vec![Value::Text((*v).into())])
                .collect();
            sink.write(&rows, &cancel).unwrap();
            sink.complete(&cancel).unwrap();
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("'\t=1"), "{text:?}");
        assert!(text.contains("'\r=2"), "{text:?}");
    }
}
