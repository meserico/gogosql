//! Fixed-width text, the shape mainframe and banking exports still arrive in. Columns are padded to a declared width and no separator is written.

use crate::format::*;
use crate::text::{NEW_LINE, format_value};
use gogosql_abstractions::{
    CancellationToken, DataColumn, DataRow, DataSchema, FormatId, FormatOptions, FormatSetting,
    GgsResult, Value, ValueKind,
};
use std::io::{BufRead, BufReader, BufWriter, Write};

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
            widths: parse_widths(options),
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
            declared: parse_widths(options),
            has_header: option_flag(options, HAS_HEADER_SETTING, true),
            names: Vec::new(),
            rows: Vec::new(),
        }))
    }
}

/// Parses the declared, comma-separated widths; empty when none were declared.
pub fn parse_widths(options: &FormatOptions) -> Vec<usize> {
    let text = options.text(WIDTHS_SETTING, "");
    if text.trim().is_empty() {
        return Vec::new();
    }
    text.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.parse::<i64>()
                .map(|w| w.clamp(MINIMUM_WIDTH as i64, MAXIMUM_WIDTH as i64) as usize)
                .unwrap_or(MINIMUM_WIDTH)
        })
        .collect()
}

struct FixedWidthSource {
    input: Option<Input>,
    reader: Option<BufReader<Input>>,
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
        let mut line = String::from_utf8_lossy(&bytes).into_owned();
        if line.starts_with('\u{FEFF}') {
            line.remove(0);
        }
        Ok(Some(line))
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
        self.reader = Some(BufReader::new(input));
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
    rows: Vec<Vec<String>>,
}

impl FixedWidthSink {
    fn header(&self, widths: &[usize]) -> Option<String> {
        self.has_header
            .then(|| compose(&self.names, widths) + NEW_LINE)
    }

    fn measure_widths(&self) -> Vec<usize> {
        let mut measured: Vec<usize> = self.names.iter().map(|n| n.chars().count()).collect();
        for row in &self.rows {
            for (i, cell) in row.iter().enumerate().take(measured.len()) {
                measured[i] = measured[i].max(cell.chars().count());
            }
        }
        // One trailing space keeps neighbouring columns from running into each other.
        measured
            .into_iter()
            .map(|w| w.max(MINIMUM_WIDTH) + 1)
            .collect()
    }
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
        self.widths = self.declared.clone();
        if self.widths.len() == self.names.len() {
            let mut writer = BufWriter::new(
                self.output
                    .take()
                    .ok_or_else(|| invalid_operation("Already started."))?,
            );
            if let Some(header) = self.header(&self.widths) {
                writer.write_all(header.as_bytes()).map_err(io_error)?;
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
                writer.write_all(line.as_bytes()).map_err(io_error)?;
            } else {
                self.rows.push(cells);
            }
        }
        // Each batch reaches the file as it arrives rather than waiting for the end.
        if let Some(writer) = self.streaming.as_mut() {
            writer.flush().map_err(io_error)?;
        }
        Ok(())
    }

    fn complete(&mut self, _cancel: &CancellationToken) -> GgsResult<()> {
        if let Some(writer) = self.streaming.as_mut() {
            return writer.flush().map_err(io_error);
        }
        // With no declared widths the file is sized from the data, so a written file is always
        // wide enough to hold every value it contains and can be read back with the widths the
        // header line makes obvious. That needs every row first, so they were held until now.
        let effective = self.measure_widths();
        let output = self
            .output
            .take()
            .ok_or_else(|| invalid_operation("The file was already completed."))?;
        let mut writer = BufWriter::new(output);
        if let Some(header) = self.header(&effective) {
            writer.write_all(header.as_bytes()).map_err(io_error)?;
        }
        for row in std::mem::take(&mut self.rows) {
            let line = compose(&row, &effective) + NEW_LINE;
            writer.write_all(line.as_bytes()).map_err(io_error)?;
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
        options.set(WIDTHS_SETTING, "0, 12, 1000000000, x");
        assert_eq!(
            parse_widths(&options),
            [MINIMUM_WIDTH, 12, MAXIMUM_WIDTH, MINIMUM_WIDTH]
        );
    }
}
