//! Fixed-width text, the shape mainframe and banking exports still arrive in. Columns are padded to a declared width and no separator is written.

use crate::encoding::{ENCODING_CHOICES, ENCODING_SETTING, Encoding, decode};
use crate::format::*;
use crate::text::{NEW_LINE, format_value};
use gogosql_abstractions::{
    CancellationToken, DataColumn, DataRow, DataSchema, ErrorDetail, FormatId, FormatOptions,
    FormatSetting, GgsError, GgsResult, Value, ValueKind,
};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};

pub const WIDTHS_SETTING: &str = "Widths";
pub const HAS_HEADER_SETTING: &str = "HasHeader";
const MINIMUM_WIDTH: usize = 1;
/// The widest a column may be: a typed width of a billion would pad every line with a gigabyte
/// of spaces.
pub const MAXIMUM_WIDTH: usize = 65_535;

#[derive(Debug, Default, Clone, Copy)]
pub struct FixedWidthDataFormat;

impl DataFormat for FixedWidthDataFormat {
    fn id(&self) -> FormatId {
        FormatId("fixed".into())
    }
    fn display_name_key(&self) -> &'static str {
        "Format_FixedWidth"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &[".fixed", ".dat"]
    }
    fn can_read(&self) -> bool {
        true
    }
    fn can_write(&self) -> bool {
        true
    }
    fn create_options(&self) -> FormatOptions {
        options(vec![
            FormatSetting::text(WIDTHS_SETTING, "Format_ColumnWidths", "")
                .hint("Format_ColumnWidths_Hint"),
            FormatSetting::flag(HAS_HEADER_SETTING, "Format_HasHeader", true),
            FormatSetting::choice(
                ENCODING_SETTING,
                "Format_Encoding",
                "utf-8",
                ENCODING_CHOICES,
            ),
        ])
    }
    fn open_source(
        &self,
        input: Input,
        options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSource>> {
        Ok(Box::new(FixedWidthSource {
            input: Some(input),
            reader: None,
            encoding: Encoding::of(options),
            line: 0,
            widths: parse_widths(options)?,
            has_header: option_flag(options, HAS_HEADER_SETTING, true),
            schema: None,
        }))
    }
    fn create_sink(
        &self,
        output: Output,
        options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSink>> {
        Ok(Box::new(FixedWidthSink {
            output: Some(output),
            streaming: None,
            widths: Vec::new(),
            declared: parse_widths(options)?,
            encoding: Encoding::of(options),
            bytes: Vec::new(),
            has_header: option_flag(options, HAS_HEADER_SETTING, true),
            names: Vec::new(),
            measured: Vec::new(),
            spool: None,
        }))
    }
}

/// Parses the declared, comma-separated widths; empty when none were declared. A width that is
/// not a whole number is refused, named: read as some default it would shift every later column.
pub fn parse_widths(options: &FormatOptions) -> GgsResult<Vec<usize>> {
    let text = options.text(WIDTHS_SETTING, "");
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    text.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.parse::<i64>()
                .map(|w| w.clamp(MINIMUM_WIDTH as i64, MAXIMUM_WIDTH as i64) as usize)
                .map_err(|_| {
                    GgsError::detailed(
                        ErrorDetail::new("Error_FixedWidthNotNumber")
                            .code("GGS-TRF-0005")
                            .arg(p)
                            .technical(format!("The column width '{p}' is not a whole number.")),
                    )
                })
        })
        .collect()
}

struct FixedWidthSource {
    input: Option<Input>,
    reader: Option<BufReader<Box<dyn Read + Send>>>,
    encoding: Encoding,
    /// The 1-based number of the last line read, for the error of a line that does not decode.
    line: u64,
    widths: Vec<usize>,
    has_header: bool,
    schema: Option<DataSchema>,
}

impl FixedWidthSource {
    fn read_line(&mut self) -> GgsResult<Option<String>> {
        let reader = self.reader.as_mut().expect("opened");
        let mut bytes = Vec::new();
        if reader.read_until(b'\n', &mut bytes).map_err(io_error)? == 0 {
            return Ok(None);
        }
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
        }
        self.line += 1;
        Ok(Some(decode(&bytes, self.line)?.to_owned()))
    }

    /// Cuts a line into the declared widths, padding a short line rather than failing.
    fn split(&self, line: &str) -> Vec<String> {
        let chars: Vec<char> = line.chars().collect();
        let mut offset = 0;
        self.widths
            .iter()
            .map(|&width| {
                if offset >= chars.len() {
                    return String::new();
                }
                let end = (offset + width).min(chars.len());
                let field: String = chars[offset..end].iter().collect();
                offset += width;
                field.trim().to_string()
            })
            .collect()
    }
}

impl DataSource for FixedWidthSource {
    fn read_schema(&mut self, _cancel: &CancellationToken) -> GgsResult<DataSchema> {
        if let Some(schema) = &self.schema {
            return Ok(schema.clone());
        }
        if self.widths.is_empty() {
            // Nothing in the file says where one column ends and the next begins, so reading it
            // is a guess. Saying so is better than inventing columns.
            return Err(invalid_operation(
                "Fixed-width text can only be read once the column widths are declared.",
            ));
        }
        let input = self
            .input
            .take()
            .ok_or_else(|| invalid_operation("The file was already read."))?;
        self.reader = Some(BufReader::new(
            self.encoding.reader(input).map_err(io_error)?,
        ));
        let header = if self.has_header {
            self.read_line()?
        } else {
            None
        };
        let columns = match header {
            Some(header) => self
                .split(&header)
                .into_iter()
                .enumerate()
                .map(|(i, name)| {
                    column(if name.is_empty() {
                        format!("column{}", i + 1)
                    } else {
                        name
                    })
                })
                .collect(),
            None => (1..=self.widths.len())
                .map(|i| column(format!("column{i}")))
                .collect(),
        };
        let schema = DataSchema { columns };
        self.schema = Some(schema.clone());
        Ok(schema)
    }

    fn read_batch(
        &mut self,
        batch_size: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<DataRow>>> {
        self.read_schema(cancel)?;
        let mut rows = Vec::new();
        while rows.len() < batch_size.max(1) {
            check(cancel)?;
            let Some(line) = self.read_line()? else {
                break;
            };
            if line.is_empty() {
                continue;
            }
            rows.push(
                self.split(&line)
                    .into_iter()
                    .map(|v| {
                        if v.is_empty() {
                            Value::Null
                        } else {
                            Value::Text(v)
                        }
                    })
                    .collect(),
            );
        }
        Ok(if rows.is_empty() { None } else { Some(rows) })
    }
}

fn column(name: String) -> DataColumn {
    DataColumn {
        name,
        kind: ValueKind::Text,
        is_nullable: true,
    }
}

struct FixedWidthSink {
    output: Option<Output>,
    /// Set when the widths are declared: nothing has to be measured, so each row is written as it
    /// arrives instead of the whole export being held in memory until the end.
    streaming: Option<BufWriter<Output>>,
    widths: Vec<usize>,
    declared: Vec<usize>,
    has_header: bool,
    names: Vec<String>,
    /// The widest value seen so far in each column, header included, while rows are spooled.
    measured: Vec<usize>,
    /// The formatted rows, on disk, while some width still has to be measured: the file is
    /// written at the end without holding the export in memory.
    spool: Option<crate::spool::RowSpool>,
    encoding: Encoding,
    /// One line in the chosen encoding, reused for every line.
    bytes: Vec<u8>,
}

impl FixedWidthSink {
    fn header(&self, widths: &[usize]) -> Option<String> {
        self.has_header
            .then(|| compose(&self.names, widths) + NEW_LINE)
    }

    /// The widths the file is written with: the declared ones, then the measured ones for the
    /// columns past them. One trailing space keeps neighbouring measured columns apart. A
    /// measured width is bounded like a declared one: a single 5 MB value would otherwise pad
    /// every line of the file to 5 MB. Longer values are cut, as with a declared width.
    fn effective_widths(&self) -> Vec<usize> {
        self.measured
            .iter()
            .enumerate()
            .map(|(i, w)| {
                self.declared
                    .get(i)
                    .copied()
                    .unwrap_or_else(|| ((*w).max(MINIMUM_WIDTH) + 1).min(MAXIMUM_WIDTH))
            })
            .collect()
    }

    /// Writes one line in the chosen encoding.
    fn put(
        writer: &mut BufWriter<Output>,
        encoding: Encoding,
        bytes: &mut Vec<u8>,
        line: &str,
    ) -> GgsResult<()> {
        bytes.clear();
        encoding.encode_into(line, bytes)?;
        writer.write_all(bytes).map_err(io_error)
    }
}

fn spool_error(error: std::io::Error) -> gogosql_abstractions::GgsError {
    invalid_operation(format!(
        "The rows could not be buffered to measure the fixed widths: {error}"
    ))
}

/// Keeps a value on its line. A fixed-width file has no quoting, so a line break inside a value
/// split the row in two and shifted everything read after it; it becomes a space.
fn single_line(value: &str) -> String {
    value.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

fn compose(cells: &[String], widths: &[usize]) -> String {
    let mut line = String::new();
    for (i, &width) in widths.iter().enumerate() {
        let cell = cells.get(i).map(String::as_str).unwrap_or("");
        let length = cell.chars().count();
        // A value longer than its column is cut, because letting it push the following columns
        // sideways would corrupt every field after it on that line.
        if length > width {
            line.extend(cell.chars().take(width));
        } else {
            line.push_str(cell);
            line.extend(std::iter::repeat_n(' ', width - length));
        }
    }
    // A row whose values are all missing is still a row: trimmed to nothing it became an empty
    // line, which the reader skips, and the row was gone after a round trip.
    let composed = line.trim_end().to_string();
    if composed.is_empty() && !widths.is_empty() {
        " ".repeat(widths[0])
    } else {
        composed
    }
}

impl DataSink for FixedWidthSink {
    fn start(&mut self, schema: &DataSchema, _cancel: &CancellationToken) -> GgsResult<()> {
        self.names = schema.names();
        // More widths than columns is a mistake in the settings, not something to ignore.
        if self.declared.len() > self.names.len() {
            return Err(invalid_operation(format!(
                "{} widths were declared for {} columns.",
                self.declared.len(),
                self.names.len()
            )));
        }
        self.widths = self.declared.clone();
        self.measured = self.names.iter().map(|n| n.chars().count()).collect();
        if self.widths.len() < self.names.len() {
            // The columns without a declared width are measured: the rows wait on disk.
            self.spool = Some(crate::spool::RowSpool::new().map_err(spool_error)?);
        } else {
            let mut writer = BufWriter::new(
                self.output
                    .take()
                    .ok_or_else(|| invalid_operation("Already started."))?,
            );
            writer
                .write_all(self.encoding.preamble())
                .map_err(io_error)?;
            if let Some(header) = self.header(&self.widths) {
                Self::put(&mut writer, self.encoding, &mut self.bytes, &header)?;
            }
            self.streaming = Some(writer);
        }
        Ok(())
    }

    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        for row in rows {
            check(cancel)?;
            let cells: Vec<String> = (0..self.names.len())
                .map(|i| match row.get(i) {
                    None | Some(Value::Null) => String::new(),
                    Some(v) => single_line(&format_value(v)),
                })
                .collect();
            if let Some(writer) = self.streaming.as_mut() {
                let line = compose(&cells, &self.widths) + NEW_LINE;
                Self::put(writer, self.encoding, &mut self.bytes, &line)?;
            } else if let Some(spool) = self.spool.as_mut() {
                for (width, cell) in self.measured.iter_mut().zip(&cells) {
                    if *width < MAXIMUM_WIDTH {
                        *width = (*width).max(cell.chars().count());
                    }
                }
                let values: Vec<Value> = cells.into_iter().map(Value::Text).collect();
                spool.push(&values).map_err(spool_error)?;
            }
        }
        // Each batch reaches the file as it arrives rather than waiting for the end.
        if let Some(writer) = self.streaming.as_mut() {
            writer.flush().map_err(io_error)?;
        }
        Ok(())
    }

    fn complete(&mut self, cancel: &CancellationToken) -> GgsResult<()> {
        if let Some(writer) = self.streaming.as_mut() {
            return writer.flush().map_err(io_error);
        }
        // A column without a declared width is sized from the data, so the file is wide enough
        // to hold every value in it and reads back with the widths the header line makes
        // obvious. That needs every row first: they were spooled to disk until now.
        let effective = self.effective_widths();
        let output = self
            .output
            .take()
            .ok_or_else(|| invalid_operation("The file was already completed."))?;
        let mut writer = BufWriter::new(output);
        writer
            .write_all(self.encoding.preamble())
            .map_err(io_error)?;
        if let Some(header) = self.header(&effective) {
            Self::put(&mut writer, self.encoding, &mut self.bytes, &header)?;
        }
        if let Some(mut spool) = self.spool.take() {
            let mut cells: Vec<String> = Vec::with_capacity(effective.len());
            for (index, row) in spool.read().map_err(spool_error)?.enumerate() {
                if index % 4096 == 0 {
                    check(cancel)?;
                }
                cells.clear();
                cells.extend(row.map_err(spool_error)?.into_iter().map(|v| match v {
                    Value::Text(t) => t,
                    _ => String::new(),
                }));
                let line = compose(&cells, &effective) + NEW_LINE;
                Self::put(&mut writer, self.encoding, &mut self.bytes, &line)?;
            }
        }
        writer.flush().map_err(io_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_widths_are_kept_within_bounds() {
        let mut options = FixedWidthDataFormat.create_options();
        options.set(WIDTHS_SETTING, "0, 12, 1000000000");
        assert_eq!(
            parse_widths(&options).unwrap(),
            [MINIMUM_WIDTH, 12, MAXIMUM_WIDTH]
        );
        // A typo is named, not read as some width that shifts every later column.
        options.set(WIDTHS_SETTING, "10, 1O, 5");
        match parse_widths(&options).unwrap_err() {
            GgsError::Detailed(d) => {
                assert_eq!(d.code.as_deref(), Some("GGS-TRF-0005"));
                assert_eq!(d.message_arguments, ["1O"]);
            }
            other => panic!("{other:?}"),
        }
    }

    fn export(widths: &str) -> GgsResult<String> {
        let cancel = CancellationToken::new();
        let mut options = FixedWidthDataFormat.create_options();
        options.set(WIDTHS_SETTING, widths);
        let path = std::env::temp_dir().join(format!("ggs-fw-{}.txt", uuid_like()));
        {
            let mut sink = FixedWidthDataFormat.create_sink(
                Box::new(std::fs::File::create(&path).unwrap()),
                &options,
                &TransferContext::none(),
            )?;
            let schema = DataSchema {
                columns: vec![column("a".into()), column("b".into()), column("c".into())],
            };
            sink.start(&schema, &cancel)?;
            sink.write(
                &[vec![
                    Value::Text("1".into()),
                    Value::Text("long value".into()),
                    Value::Null,
                ]],
                &cancel,
            )?;
            sink.complete(&cancel)?;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        Ok(text)
    }

    fn uuid_like() -> String {
        format!(
            "{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )
    }

    #[test]
    fn a_measured_width_is_bounded_like_a_declared_one() {
        let cancel = CancellationToken::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.txt");
        {
            let mut sink = FixedWidthDataFormat
                .create_sink(
                    Box::new(std::fs::File::create(&path).unwrap()),
                    &FixedWidthDataFormat.create_options(),
                    &TransferContext::none(),
                )
                .unwrap();
            let schema = DataSchema {
                columns: vec![column("notes".into()), column("n".into())],
            };
            sink.start(&schema, &cancel).unwrap();
            let huge = "x".repeat(MAXIMUM_WIDTH * 3);
            sink.write(
                &[
                    vec![Value::Text(huge), Value::Text("1".into())],
                    vec![Value::Text("short".into()), Value::Text("2".into())],
                ],
                &cancel,
            )
            .unwrap();
            sink.complete(&cancel).unwrap();
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|l| l.chars().count() <= MAXIMUM_WIDTH + 2));
        assert!(lines[2].starts_with("short ") && lines[2].ends_with('2'));
    }

    #[test]
    fn missing_widths_are_measured_and_extra_ones_refused() {
        // Two declared, the third measured from its header "c".
        let text = export("3, 4").unwrap();
        let first = text.lines().nth(1).unwrap();
        assert!(first.starts_with("1  long"), "{first:?}");
        assert!(export("1, 2, 3, 4").is_err());
    }
}
