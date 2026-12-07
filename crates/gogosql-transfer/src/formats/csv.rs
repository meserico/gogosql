//! Delimited text, the format every other tool can read.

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
pub const ENCODING_SETTING: &str = "Encoding";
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
                &["utf-8", "utf-8-bom", "latin1"],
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
        Ok(Box::new(CsvSink::new(output, options)))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Utf8,
    Utf8Bom,
    Latin1,
}

fn resolve_encoding(options: &FormatOptions) -> Encoding {
    match options.text(ENCODING_SETTING, "utf-8").as_str() {
        "utf-8-bom" => Encoding::Utf8Bom,
        "latin1" => Encoding::Latin1,
        _ => Encoding::Utf8,
    }
}

/// Turns Latin-1 bytes into UTF-8 as they are read, so the CSV parser only ever sees UTF-8.
struct Latin1Reader<R> {
    inner: R,
    pending: Option<u8>,
    /// The raw bytes of one read, kept between reads so none allocates.
    raw: Vec<u8>,
}

impl<R> Latin1Reader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            pending: None,
            raw: Vec::new(),
        }
    }
}

impl<R: Read> Read for Latin1Reader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut written = 0;
        if let Some(b) = self.pending.take() {
            buf[0] = b;
            written = 1;
        }
        // Each input byte becomes at most two output bytes.
        let room = (buf.len() - written) / 2;
        if room == 0 {
            if written > 0 {
                return Ok(written);
            }
            // A one-byte buffer: read a single byte and keep the second half of its encoding.
            let mut one = [0u8; 1];
            if self.inner.read(&mut one)? == 0 {
                return Ok(0);
            }
            let b = one[0];
            if b < 0x80 {
                buf[0] = b;
            } else {
                buf[0] = 0xC0 | (b >> 6);
                self.pending = Some(0x80 | (b & 0x3F));
            }
            return Ok(1);
        }
        if self.raw.len() < room {
            self.raw.resize(room, 0);
        }
        let n = self.inner.read(&mut self.raw[..room])?;
        for &b in &self.raw[..n] {
            if b < 0x80 {
                buf[written] = b;
                written += 1;
            } else {
                buf[written] = 0xC0 | (b >> 6);
                buf[written + 1] = 0x80 | (b & 0x3F);
                written += 2;
            }
        }
        Ok(written)
    }
}

/// Skips a UTF-8 byte order mark.
fn skip_bom(mut input: Input) -> std::io::Result<Box<dyn Read + Send>> {
    let mut head = [0u8; 3];
    let mut got = 0;
    while got < 3 {
        let n = input.read(&mut head[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    let prefix = if got == 3 && head == [0xEF, 0xBB, 0xBF] {
        Vec::new()
    } else {
        head[..got].to_vec()
    };
    Ok(Box::new(std::io::Cursor::new(prefix).chain(input)))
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
        let delimiter = option_character(options, DELIMITER_SETTING, ',');
        if !delimiter.is_ascii() {
            return Err(invalid_operation(format!(
                "The delimiter '{delimiter}' is not an ASCII character; reading needs a one-byte delimiter."
            )));
        }
        Ok(Self {
            reader: None,
            input: Some(input),
            has_header: option_flag(options, HAS_HEADER_SETTING, true),
            null_text: options.text(NULL_TEXT_SETTING, ""),
            delimiter: delimiter as u8,
            encoding: resolve_encoding(options),
            schema: None,
            replay: None,
        })
    }

    fn reader(&mut self) -> GgsResult<&mut csv::Reader<Box<dyn Read + Send>>> {
        if self.reader.is_none() {
            let input = self
                .input
                .take()
                .ok_or_else(|| invalid_operation("The file was already read."))?;
            let stream: Box<dyn Read + Send> = match self.encoding {
                // A byte order mark announces UTF-8 whatever encoding was chosen.
                Encoding::Latin1 => {
                    let mut input = input;
                    let mut head = [0u8; 3];
                    let mut got = 0;
                    while got < 3 {
                        let n = input.read(&mut head[got..]).map_err(io_error)?;
                        if n == 0 {
                            break;
                        }
                        got += n;
                    }
                    if got == 3 && head == [0xEF, 0xBB, 0xBF] {
                        Box::new(input)
                    } else {
                        let rest = std::io::Cursor::new(head[..got].to_vec()).chain(input);
                        Box::new(Latin1Reader::new(rest))
                    }
                }
                _ => skip_bom(input).map_err(io_error)?,
            };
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
    fn to_row(&self, record: &csv::ByteRecord, columns: usize) -> DataRow {
        (0..columns)
            .map(|i| {
                let raw = record
                    .get(i)
                    .map(|b| String::from_utf8_lossy(b).into_owned());
                match raw {
                    None => Value::Null,
                    Some(raw) if !self.null_text.is_empty() => {
                        if raw == self.null_text {
                            Value::Null
                        } else {
                            Value::Text(raw)
                        }
                    }
                    Some(raw) if raw.is_empty() => Value::Null,
                    Some(raw) => Value::Text(raw),
                }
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
            DataSchema {
                columns: first
                    .iter()
                    .map(|name| text_column(String::from_utf8_lossy(name).into_owned()))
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
            rows.push(self.to_row(&first, columns));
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
            rows.push(self.to_row(&record, columns));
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
}

impl CsvSink {
    pub(crate) fn new(output: Output, options: &FormatOptions) -> Self {
        Self {
            writer: BufWriter::with_capacity(1 << 16, output),
            has_header: option_flag(options, HAS_HEADER_SETTING, true),
            null_text: options.text(NULL_TEXT_SETTING, ""),
            delimiter: option_character(options, DELIMITER_SETTING, ','),
            encoding: resolve_encoding(options),
            formula_guard: option_flag(options, FORMULA_GUARD_SETTING, false),
            columns: 0,
            started: false,
        }
    }

    fn put(&mut self, text: &str) -> GgsResult<()> {
        match self.encoding {
            Encoding::Latin1 => {
                // What Latin-1 cannot represent is written as '?'.
                let bytes: Vec<u8> = text
                    .chars()
                    .map(|c| {
                        if (c as u32) < 256 {
                            c as u32 as u8
                        } else {
                            b'?'
                        }
                    })
                    .collect();
                self.writer.write_all(&bytes).map_err(io_error)
            }
            _ => self.writer.write_all(text.as_bytes()).map_err(io_error),
        }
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
            if self.encoding == Encoding::Utf8Bom {
                self.writer
                    .write_all(&[0xEF, 0xBB, 0xBF])
                    .map_err(io_error)?;
            }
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
        let names: Vec<&str> = schema.columns.iter().map(|c| c.name.as_str()).collect();
        self.write_record(names.into_iter())
    }

    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        self.ensure_preamble()?;
        for row in rows {
            check(cancel)?;
            let cells: Vec<String> = (0..self.columns)
                .map(|i| match row.get(i) {
                    None | Some(Value::Null) => self.null_text.clone(),
                    Some(Value::Text(t))
                        if self.formula_guard
                            && t.starts_with(['=', '+', '-', '@', '\t', '\r']) =>
                    {
                        format!("'{t}")
                    }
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

    #[test]
    fn latin1_reader_works_with_one_byte_buffers() {
        let mut reader = Latin1Reader::new(&b"a\xE9b"[..]);
        let mut out = Vec::new();
        let mut buf = [0u8; 1];
        loop {
            let n = reader.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(String::from_utf8(out).unwrap(), "aéb");
    }
}
