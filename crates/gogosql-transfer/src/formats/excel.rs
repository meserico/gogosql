//! Excel workbooks: read with calamine, written with rust_xlsxwriter.

use crate::format::*;
use crate::formats::sheet_stream::{SheetStream, unique_names};
use crate::text::{
    MAX_EXACT, decimal_fits_double, format_interval_text, format_value, unique_sheet_name,
};
use calamine::{Data, DataRef, Reader};
use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use gogosql_abstractions::{
    CancellationToken, DataRow, DataSchema, FormatId, FormatOptions, FormatSetting, GgsResult,
    Interval, Value, base64_lite,
};
use rust_xlsxwriter::{Format, Workbook};
use std::collections::HashSet;
use std::io::{Seek, SeekFrom, Write};

pub const SHEET_NAME_SETTING: &str = "SheetName";
pub const HAS_HEADER_SETTING: &str = "HasHeader";

/// The longest sheet name Excel opens a workbook with.
const MAX_SHEET_NAME_LENGTH: usize = 31;
/// The longest text a cell holds.
const MAX_CELL_TEXT: usize = 32_767;
/// The number format dates and times are shown with: ISO date, then the time to the second.
const DATE_TIME_FORMAT: &str = "yyyy-mm-dd hh:mm:ss";
/// The number format times of day are shown with.
const TIME_FORMAT: &str = "hh:mm:ss";

#[derive(Debug, Default, Clone, Copy)]
pub struct ExcelDataFormat;

impl DataFormat for ExcelDataFormat {
    fn id(&self) -> FormatId {
        FormatId("xlsx".into())
    }
    fn is_text(&self) -> bool {
        false
    }
    fn display_name_key(&self) -> &'static str {
        "Format_Xlsx"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &[".xlsx"]
    }
    fn can_read(&self) -> bool {
        true
    }
    fn can_write(&self) -> bool {
        true
    }
    /// A workbook holds several tables as a worksheet each.
    fn can_write_several_tables(&self) -> bool {
        true
    }
    fn create_options(&self) -> FormatOptions {
        options(vec![
            FormatSetting::text(SHEET_NAME_SETTING, "Format_SheetName", "Data"),
            FormatSetting::flag(HAS_HEADER_SETTING, "Format_HasHeader", true),
        ])
    }
    fn open_source(
        &self,
        input: Input,
        options: &FormatOptions,
        context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSource>> {
        let has_header = option_flag(options, HAS_HEADER_SETTING, true);
        let read = ExcelRead {
            sheet_name: options.text(SHEET_NAME_SETTING, ""),
            has_header,
            // The header row comes on top of the rows asked for.
            max_rows: context
                .row_limit
                .map(|n| n.saturating_add(usize::from(has_header))),
        };
        Ok(Box::new(ExcelSource {
            stream: SheetStream::spawn(move |out| read.run(input, out)),
        }))
    }
    fn create_sink(
        &self,
        output: Output,
        options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSink>> {
        Ok(Box::new(ExcelSink::new(output, options)))
    }
    fn create_multi_table_sink(
        &self,
        output: Output,
        options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn MultiTableDataSink>> {
        Ok(Box::new(ExcelSink::new(output, options)))
    }
}

// ---- reading -------------------------------------------------------------------------------------

/// Reads the chosen sheet as a stream of rows: see [`SheetStream`].
struct ExcelSource {
    stream: SheetStream,
}

fn excel_error(error: impl std::fmt::Display) -> gogosql_abstractions::GgsError {
    file_not_valid("Format_Xlsx", error)
}

/// The column letters of a zero-based column: A, B, ..., Z, AA, ...
fn column_letters(mut index: u32) -> String {
    let mut letters = Vec::new();
    loop {
        letters.push(b'A' + (index % 26) as u8);
        if index < 26 {
            break;
        }
        index = index / 26 - 1;
    }
    letters.reverse();
    String::from_utf8(letters).unwrap_or_default()
}

fn cell_value(data: &Data) -> Value {
    match data {
        Data::Empty => Value::Null,
        Data::Int(i) => Value::Int(*i),
        Data::Float(f) => Value::Float(*f),
        Data::String(s) => Value::Text(s.clone()),
        Data::Bool(b) => Value::Bool(*b),
        Data::DateTime(dt) => {
            if dt.is_duration() {
                dt.as_duration()
                    .and_then(|d| d.num_microseconds())
                    .map(|us| Value::Interval(Interval::from_micros(us)))
                    .unwrap_or_else(|| Value::Float(dt.as_f64()))
            } else {
                dt.as_datetime()
                    .map(Value::DateTime)
                    .unwrap_or_else(|| Value::Float(dt.as_f64()))
            }
        }
        Data::DateTimeIso(s) | Data::DurationIso(s) => Value::Text(s.clone()),
        Data::Error(e) => Value::Text(e.to_string()),
    }
}

/// A cell's position, refused past the most rows and columns a worksheet holds. The reader
/// takes positions from the file as written, unbounded: a cell at row four billion would make
/// every row as wide, or the stream emit billions of empty rows, out of a few bytes.
fn cell_position((row, column): (u32, u32)) -> GgsResult<(u32, u32)> {
    super::check_sheet_row(row as usize)?;
    super::check_sheet_columns(column as usize + 1)?;
    Ok((row, column))
}

/// Where a sheet's values are: the first and last rows and columns holding one.
#[derive(Debug, Clone, Copy)]
struct Bounds {
    first_row: u32,
    last_row: u32,
    first_column: u32,
    last_column: u32,
}

/// What the reader thread needs to know.
struct ExcelRead {
    sheet_name: String,
    has_header: bool,
    /// The most rows read from the sheet's first row on, header included; `None` reads all.
    max_rows: Option<usize>,
}

impl ExcelRead {
    /// Whether `row` is past the rows wanted, counted from the sheet's first row.
    fn past_limit(&self, first_row: u32, row: u32) -> bool {
        self.max_rows
            .is_some_and(|m| (row.saturating_sub(first_row) as usize) >= m)
    }

    /// Reads the workbook in two passes over the chosen sheet's cells, never holding the sheet:
    /// the first finds where the values are and reads the header, the second hands over the
    /// rows as they complete.
    fn run<RS: std::io::Read + std::io::Seek>(
        self,
        input: RS,
        out: &crate::formats::sheet_stream::RowSender,
    ) -> GgsResult<()> {
        // The archive is read in place: its parts are found by seeking, never copied whole.
        let mut workbook = calamine::Xlsx::new(input).map_err(excel_error)?;
        let names = workbook.sheet_names();
        // The sheet name setting defaults to the name this application writes, which a workbook
        // made anywhere else does not have. A name the workbook does not contain means the first
        // sheet, rather than a failure the user can only fix by guessing a name.
        let wanted = self.sheet_name.trim().to_lowercase();
        let chosen = names
            .iter()
            .find(|n| !wanted.is_empty() && n.to_lowercase() == wanted)
            .or_else(|| names.first())
            .cloned();
        let Some(chosen) = chosen else {
            out.columns(Vec::new());
            return Ok(());
        };

        // Pass one: the bounds of the values and the header row's cells.
        let mut bounds: Option<Bounds> = None;
        let mut header: Vec<(u32, Value)> = Vec::new();
        {
            let mut reader = workbook
                .worksheet_cells_reader(&chosen)
                .map_err(excel_error)?;
            while let Some(cell) = reader.next_cell().map_err(excel_error)? {
                if matches!(cell.get_value(), DataRef::Empty) {
                    continue;
                }
                let (row, column) = cell_position(cell.get_position())?;
                let b = bounds.get_or_insert(Bounds {
                    first_row: row,
                    last_row: row,
                    first_column: column,
                    last_column: column,
                });
                if self.past_limit(b.first_row, row) {
                    break;
                }
                b.last_row = b.last_row.max(row);
                b.first_column = b.first_column.min(column);
                b.last_column = b.last_column.max(column);
                if self.has_header && row == b.first_row {
                    header.push((column, cell_value(&Data::from(cell.get_value().clone()))));
                }
            }
        }
        let Some(bounds) = bounds else {
            out.columns(Vec::new());
            return Ok(());
        };
        let width = (bounds.last_column - bounds.first_column) as usize + 1;
        // The header indexed by column, so naming each column is one lookup.
        let mut by_column: Vec<Option<Value>> = vec![None; width];
        for (column, value) in header {
            if let Some(slot) = by_column.get_mut((column - bounds.first_column) as usize) {
                *slot = Some(value);
            }
        }
        let names: Vec<String> = by_column
            .iter()
            .enumerate()
            .map(|(i, value)| {
                value
                    .as_ref()
                    .map(format_value)
                    .filter(|_| self.has_header)
                    .unwrap_or_else(|| column_letters(bounds.first_column + i as u32))
            })
            .collect();
        drop(by_column);
        if !out.columns(unique_names(names)) {
            return Ok(());
        }

        // Pass two: the rows after the header, each sent once its last cell is read. Rows with
        // nothing in them between two rows of values are rows of missing values.
        let mut reader = workbook
            .worksheet_cells_reader(&chosen)
            .map_err(excel_error)?;
        let mut next_row = bounds.first_row + u32::from(self.has_header);
        let mut current: Option<(u32, Vec<Value>)> = None;
        while let Some(cell) = reader.next_cell().map_err(excel_error)? {
            if matches!(cell.get_value(), DataRef::Empty) {
                continue;
            }
            let (row, column) = cell_position(cell.get_position())?;
            if self.past_limit(bounds.first_row, row) || row > bounds.last_row {
                break;
            }
            if row < next_row && current.as_ref().is_none_or(|(r, _)| *r != row) {
                continue;
            }
            if current.as_ref().is_none_or(|(r, _)| *r != row) {
                if let Some((_, cells)) = current.take()
                    && !out.row(cells)
                {
                    return Ok(());
                }
                while next_row < row {
                    if !out.row(Vec::new()) {
                        return Ok(());
                    }
                    next_row += 1;
                }
                current = Some((row, vec![Value::Null; width]));
                next_row = row + 1;
            }
            if let Some((_, cells)) = current.as_mut()
                && let Some(slot) = column
                    .checked_sub(bounds.first_column)
                    .and_then(|i| cells.get_mut(i as usize))
            {
                *slot = cell_value(&Data::from(cell.get_value().clone()));
            }
        }
        if let Some((_, cells)) = current {
            out.row(cells);
        }
        Ok(())
    }
}

impl DataSource for ExcelSource {
    fn read_schema(&mut self, _cancel: &CancellationToken) -> GgsResult<DataSchema> {
        self.stream.schema()
    }

    fn read_batch(
        &mut self,
        batch_size: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<DataRow>>> {
        self.stream.read_batch(batch_size, cancel)
    }
}

// ---- writing -------------------------------------------------------------------------------------

/// Writes rows into a workbook: one worksheet for a plain export, one per table when several
/// tables go into the same file.
///
/// A workbook is a zip archive whose parts reference each other, so it can only be written once
/// the row count is known. The row cap on an export is what keeps that bounded.
struct ExcelSink {
    output: Option<Output>,
    workbook: Workbook,
    default_sheet: String,
    has_header: bool,
    taken: HashSet<String>,
    columns: usize,
    /// The next row of the current sheet, zero-based.
    next_row: u32,
    started: bool,
    date_format: Format,
    /// Built once, like `date_format`, rather than for every time cell.
    time_format: Format,
}

impl ExcelSink {
    fn new(output: Output, options: &FormatOptions) -> Self {
        Self {
            output: Some(output),
            workbook: Workbook::new(),
            default_sheet: options.text(SHEET_NAME_SETTING, "Data"),
            has_header: option_flag(options, HAS_HEADER_SETTING, true),
            // Excel reserves "History" for its own sheet, though the writer does not check it.
            taken: HashSet::from(["history".to_string()]),
            columns: 0,
            next_row: 0,
            started: false,
            date_format: Format::new().set_num_format(DATE_TIME_FORMAT),
            time_format: Format::new().set_num_format(TIME_FORMAT),
        }
    }

    fn begin(&mut self, table_name: &str, schema: &DataSchema) -> GgsResult<()> {
        let name = unique_sheet_name(table_name, &mut self.taken, MAX_SHEET_NAME_LENGTH);
        super::check_sheet_columns(schema.columns.len())?;
        // Constant memory: each row is written to a temporary file as soon as the next one
        // starts, so a large export never holds its cells in memory. Rows arrive in order, which
        // is all the mode asks.
        let sheet = self.workbook.add_worksheet_with_constant_memory();
        sheet.set_name(name).map_err(io_error)?;
        self.columns = schema.columns.len();
        self.next_row = 0;
        self.started = true;
        if self.has_header {
            for (i, column) in schema.columns.iter().enumerate() {
                sheet
                    .write_string(0, i as u16, clip(&column.name))
                    .map_err(io_error)?;
            }
            self.next_row = 1;
        }
        Ok(())
    }

    fn add_rows(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        if !self.started {
            return Err(not_supported(
                "Rows were written before the table they belong to was started.",
            ));
        }
        let count = self.workbook.worksheets().len();
        let date_format = self.date_format.clone();
        let time_format = self.time_format.clone();
        let sheet = self
            .workbook
            .worksheet_from_index(count - 1)
            .map_err(io_error)?;
        for row in rows {
            check(cancel)?;
            let r = self.next_row;
            super::check_sheet_row(r as usize)?;
            for c in 0..self.columns {
                let col = c as u16;
                let result = match row.get(c).unwrap_or(&Value::Null) {
                    Value::Null => Ok(&mut *sheet),
                    Value::Bool(b) => sheet.write_boolean(r, col, *b),
                    Value::Int(i) if i.unsigned_abs() <= MAX_EXACT => {
                        sheet.write_number(r, col, *i as f64)
                    }
                    Value::Int(i) => sheet.write_string(r, col, i.to_string()),
                    Value::UInt(u) if *u <= MAX_EXACT => sheet.write_number(r, col, *u as f64),
                    Value::UInt(u) => sheet.write_string(r, col, u.to_string()),
                    Value::Float(f) if f.is_finite() => sheet.write_number(r, col, *f),
                    Value::Float(f) => sheet.write_string(r, col, crate::text::format_double(*f)),
                    Value::Decimal(d) => match d.trim().parse::<f64>() {
                        Ok(f) if decimal_fits_double(d) => sheet.write_number(r, col, f),
                        _ => sheet.write_string(r, col, clip(d)),
                    },
                    Value::Text(s) => sheet.write_string(r, col, clip(s)),
                    // Bytes have no cell type; they are kept as the base64 every export writes.
                    Value::Bytes(b) => sheet.write_string(r, col, clip(&base64_lite::encode(b))),
                    // A date Excel cannot hold as a serial number (before 1900 or after 9999)
                    // would arrive as a negative number shown as #######: it is kept as text.
                    Value::Date(d) if !excel_holds(d.and_time(NaiveTime::MIN)) => {
                        sheet.write_string(r, col, format_value(&Value::Date(*d)))
                    }
                    Value::Date(d) => sheet.write_datetime_with_format(
                        r,
                        col,
                        d.and_time(NaiveTime::MIN),
                        &date_format,
                    ),
                    Value::Time(t) => sheet.write_datetime_with_format(
                        r,
                        col,
                        NaiveDate::from_ymd_opt(1899, 12, 31)
                            .unwrap_or_default()
                            .and_time(*t),
                        &time_format,
                    ),
                    Value::DateTime(dt) if !excel_holds(*dt) => {
                        sheet.write_string(r, col, format_value(&Value::DateTime(*dt)))
                    }
                    Value::DateTime(dt) => {
                        sheet.write_datetime_with_format(r, col, *dt, &date_format)
                    }
                    Value::DateTimeTz(dt) if !excel_holds(dt.naive_utc()) => {
                        sheet.write_string(r, col, format_value(&Value::DateTimeTz(*dt)))
                    }
                    // A workbook has no zones; the instant is written in UTC.
                    Value::DateTimeTz(dt) => {
                        sheet.write_datetime_with_format(r, col, dt.naive_utc(), &date_format)
                    }
                    Value::Uuid(u) => sheet.write_string(r, col, u.to_string()),
                    Value::Interval(iv) => sheet.write_string(r, col, format_interval_text(iv)),
                };
                result.map_err(io_error)?;
            }
            self.next_row += 1;
        }
        Ok(())
    }

    fn finish(&mut self) -> GgsResult<()> {
        if self.workbook.worksheets().is_empty() {
            // A workbook needs a sheet to open at all.
            let name =
                unique_sheet_name(&self.default_sheet, &mut self.taken, MAX_SHEET_NAME_LENGTH);
            self.workbook
                .add_worksheet()
                .set_name(name)
                .map_err(io_error)?;
        }
        // The zip is assembled in a temporary file (the writer needs to seek), then copied out,
        // rather than built whole in memory.
        let mut file = tempfile::tempfile().map_err(io_error)?;
        self.workbook.save_to_writer(&mut file).map_err(io_error)?;
        let mut output = self
            .output
            .take()
            .ok_or_else(|| not_supported("The file was already completed."))?;
        file.seek(SeekFrom::Start(0)).map_err(io_error)?;
        std::io::copy(&mut file, &mut output).map_err(io_error)?;
        output.flush().map_err(io_error)
    }
}

/// Whether Excel can hold the moment as a date serial number: 1900-01-01 to 9999-12-31.
fn excel_holds(moment: NaiveDateTime) -> bool {
    (1900..=9999).contains(&chrono::Datelike::year(&moment))
}

/// A cell holds at most 32,767 characters; longer text is cut rather than failing the workbook.
fn clip(text: &str) -> std::borrow::Cow<'_, str> {
    // A character takes at least one byte: text no longer in bytes needs no count.
    if text.len() <= MAX_CELL_TEXT {
        return std::borrow::Cow::Borrowed(text);
    }
    match text.char_indices().nth(MAX_CELL_TEXT) {
        Some((end, _)) => std::borrow::Cow::Borrowed(&text[..end]),
        None => std::borrow::Cow::Borrowed(text),
    }
}

impl DataSink for ExcelSink {
    fn start(&mut self, schema: &DataSchema, _cancel: &CancellationToken) -> GgsResult<()> {
        let name = self.default_sheet.clone();
        self.begin(&name, schema)
    }
    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        self.add_rows(rows, cancel)
    }
    fn complete(&mut self, _cancel: &CancellationToken) -> GgsResult<()> {
        self.finish()
    }
}

impl MultiTableDataSink for ExcelSink {
    fn begin_table(
        &mut self,
        table: TableName<'_>,
        schema: &DataSchema,
        _cancel: &CancellationToken,
    ) -> GgsResult<()> {
        self.begin(table.display, schema)
    }
    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        self.add_rows(rows, cancel)
    }
    fn end_table(&mut self, _cancel: &CancellationToken) -> GgsResult<()> {
        Ok(())
    }
    fn complete(&mut self, _cancel: &CancellationToken) -> GgsResult<()> {
        self.finish()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_dates_excel_can_hold_are_written_as_dates() {
        let at = |y| {
            chrono::NaiveDate::from_ymd_opt(y, 1, 1)
                .unwrap()
                .and_time(chrono::NaiveTime::MIN)
        };
        assert!(!super::excel_holds(at(1)));
        assert!(!super::excel_holds(at(1850)));
        assert!(super::excel_holds(at(1900)));
        assert!(super::excel_holds(at(9999)));
    }

    use super::column_letters;
    use crate::text::decimal_fits_double;

    #[test]
    fn columns_are_lettered_like_excel() {
        assert_eq!(column_letters(0), "A");
        assert_eq!(column_letters(25), "Z");
        assert_eq!(column_letters(26), "AA");
        assert_eq!(column_letters(701), "ZZ");
        assert_eq!(column_letters(702), "AAA");
    }

    #[test]
    fn only_exact_decimals_become_numbers() {
        assert!(decimal_fits_double("123.45"));
        assert!(decimal_fits_double("-0.000123"));
        assert!(!decimal_fits_double("1234567890.1234567"));
        assert!(!decimal_fits_double("12345678901234567"));
    }
}
