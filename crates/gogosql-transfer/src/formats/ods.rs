//! LibreOffice Calc spreadsheets.
//!
//! An ODS file is a zip archive holding an XML document, simple enough to read and write directly
//! here: the reader keeps to the stored value of each cell (not its locale display) and expands
//! repeated rows and cells.

use crate::encoding::{TextAt, decode};
use crate::format::*;
use crate::formats::sheet_stream::{SheetStream, unique_names};
use crate::formats::xml::resolve_reference;
use crate::text::{
    MAX_EXACT, decimal_fits_double, format_value, unique_sheet_name, xml_escape_attribute,
    xml_escape_text, xml_sanitize,
};
use gogosql_abstractions::{
    CancellationToken, DataRow, DataSchema, FormatId, FormatOptions, FormatSetting, GgsResult,
    Value,
};
use quick_xml::events::{BytesStart, Event};
use std::collections::HashSet;
use std::io::{BufReader, Seek, Write};

pub const SHEET_NAME_SETTING: &str = "SheetName";
pub const HAS_HEADER_SETTING: &str = "HasHeader";

const OFFICE_NAMESPACE: &str = "urn:oasis:names:tc:opendocument:xmlns:office:1.0";
const TABLE_NAMESPACE: &str = "urn:oasis:names:tc:opendocument:xmlns:table:1.0";
const TEXT_NAMESPACE: &str = "urn:oasis:names:tc:opendocument:xmlns:text:1.0";
const SPREADSHEET_MEDIA_TYPE: &str = "application/vnd.oasis.opendocument.spreadsheet";

/// The most rows a sheet holds; padding rows repeated past it are never materialized.
const MAXIMUM_ROWS: usize = super::SHEET_MAX_ROWS;
/// The most columns a sheet holds.
const MAXIMUM_COLUMNS: usize = super::SHEET_MAX_COLUMNS;
/// The most bytes of text expansion may add to one row: a long value repeated across cells is
/// copied for each one, and a `<text:s text:c="n"/>` stands for `n` spaces, so neither the
/// column limit nor the file size bounds the memory. Rows are
/// handed out one at a time, so only a row is ever held: repeated rows need no budget.
const MAXIMUM_ROW_BYTES: usize = 1 << 28;

#[derive(Debug, Default, Clone, Copy)]
pub struct OpenDocumentSpreadsheetFormat;

impl DataFormat for OpenDocumentSpreadsheetFormat {
    fn id(&self) -> FormatId {
        FormatId("ods".into())
    }
    fn is_text(&self) -> bool {
        false
    }
    fn display_name_key(&self) -> &'static str {
        "Format_Ods"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &[".ods"]
    }
    fn can_read(&self) -> bool {
        true
    }
    fn can_write(&self) -> bool {
        true
    }
    /// A spreadsheet holds several tables as a sheet each.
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
        let read = OdsRead {
            sheet_name: options.text(SHEET_NAME_SETTING, ""),
            has_header,
            // The header row comes on top of the rows asked for.
            max_rows: context
                .row_limit
                .map_or(MAXIMUM_ROWS, |n| n.saturating_add(usize::from(has_header))),
        };
        Ok(Box::new(OdsSource {
            stream: SheetStream::spawn(move |out| read.run(input, out)),
        }))
    }
    fn create_sink(
        &self,
        output: Output,
        options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSink>> {
        Ok(Box::new(OdsSink::new(output, options)))
    }
    fn create_multi_table_sink(
        &self,
        output: Output,
        options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn MultiTableDataSink>> {
        Ok(Box::new(OdsSink::new(output, options)))
    }
}

// ---- reading -------------------------------------------------------------------------------------

/// Reads the chosen sheet as a stream of rows: see [`SheetStream`].
struct OdsSource {
    stream: SheetStream,
}

fn ods_error(error: impl std::fmt::Display) -> gogosql_abstractions::GgsError {
    file_not_valid("Format_Ods", error)
}

/// An attribute's value, decoded by the importers' strict UTF-8 rule; `at` is the byte offset
/// named when it is not UTF-8.
fn attribute(start: &BytesStart<'_>, local: &str, at: u64) -> GgsResult<Option<String>> {
    for a in start.attributes() {
        let a = a.map_err(ods_error)?;
        if a.key.local_name().as_ref() == local.as_bytes() {
            let raw = decode(&a.value, TextAt::Byte(at))?;
            return Ok(Some(
                quick_xml::escape::unescape(raw)
                    .map_err(ods_error)?
                    .into_owned(),
            ));
        }
    }
    Ok(None)
}

fn repeat_count(value: Option<String>, maximum: usize) -> usize {
    match value.and_then(|v| v.trim().parse::<i64>().ok()) {
        Some(n) if n > 0 => (n as usize).min(maximum),
        _ => 1,
    }
}

/// Reads what a cell holds, rather than how it happens to be displayed.
///
/// The paragraph text of a numeric or date cell is its formatted display — `1.234,50` or
/// `02/01/2024` depending on the author's locale — while the value itself is kept in an
/// attribute. Importing the display would import a different number.
fn typed_value(start: &BytesStart<'_>, at: u64) -> GgsResult<Option<String>> {
    let kind = attribute(start, "value-type", at)?;
    Ok(match kind.as_deref() {
        Some("float" | "percentage" | "currency") => attribute(start, "value", at)?,
        Some("date") => attribute(start, "date-value", at)?,
        Some("time") => attribute(start, "time-value", at)?.map(time_of_duration),
        Some("boolean") => attribute(start, "boolean-value", at)?,
        _ => None,
    })
}

/// What [`OdsReader`] hands out, in document order.
#[derive(Debug, PartialEq)]
enum OdsEvent {
    /// A sheet starts, with its name.
    Sheet(String),
    /// A row of the current sheet, trailing empty cells left out.
    Row(Vec<String>),
    /// The current sheet ends.
    SheetEnd,
}

/// A pull parser over `content.xml`: one row at a time, repeated rows and cells expanded as they
/// are handed out, so a sheet is never held in memory.
///
/// **Iterator** (GoF): [`OdsReader::next_event`] is the cursor; [`OdsReader::skip_sheet`] lets
/// the caller pass over a sheet it does not want without building its rows.
struct OdsReader<R: std::io::BufRead> {
    reader: quick_xml::Reader<R>,
    buf: Vec<u8>,
    /// At most this many rows per sheet are handed out; the rest are padding or not wanted.
    max_rows: usize,
    in_sheet: bool,
    /// The depth of nested tables inside a sheet being skipped (or inside a cell).
    skip_depth: usize,
    row: Option<(Vec<String>, usize)>,
    // The cell being read: its typed value, repeat count, paragraphs, and the paragraph depth.
    cell: Option<(Option<String>, usize, Vec<String>)>,
    paragraph_depth: usize,
    cell_depth: usize,
    /// Empty rows held back: they are rows of data only when a row of values follows.
    pending_empty: usize,
    /// Empty rows to hand out before `queued`.
    queued_empty: usize,
    /// A row to hand out `n` more times.
    queued: Option<(Vec<String>, usize)>,
    /// Rows handed out in the current sheet.
    rows_out: usize,
    budget: ExpansionBudget,
}

impl<R: std::io::BufRead> OdsReader<R> {
    fn new(xml: R, max_rows: usize) -> Self {
        Self {
            reader: quick_xml::Reader::from_reader(xml),
            buf: Vec::new(),
            max_rows: max_rows.min(MAXIMUM_ROWS),
            in_sheet: false,
            skip_depth: 0,
            row: None,
            cell: None,
            paragraph_depth: 0,
            cell_depth: 0,
            pending_empty: 0,
            queued_empty: 0,
            queued: None,
            rows_out: 0,
            budget: ExpansionBudget::default(),
        }
    }

    /// Passes over the rest of the sheet just started; its end is still reported.
    fn skip_sheet(&mut self) {
        if self.in_sheet {
            self.in_sheet = false;
            self.skip_depth = 1;
        }
    }

    /// The next queued row, if any is due.
    fn queued_row(&mut self) -> Option<Vec<String>> {
        if self.rows_out >= self.max_rows {
            self.queued_empty = 0;
            self.queued = None;
            return None;
        }
        if self.queued_empty > 0 {
            self.queued_empty -= 1;
            self.rows_out += 1;
            return Some(Vec::new());
        }
        let (cells, left) = self.queued.as_mut()?;
        self.rows_out += 1;
        if *left <= 1 {
            return self.queued.take().map(|(cells, _)| cells);
        }
        *left -= 1;
        Some(cells.clone())
    }

    /// Queues the row just closed: held back when empty, otherwise after the empty rows before
    /// it, as many times as it is repeated (within the sheet's row limit).
    fn finish_row(&mut self) -> GgsResult<()> {
        let Some((mut cells, repeated)) = self.row.take() else {
            return Ok(());
        };
        while cells.last().is_some_and(|c| c.is_empty()) {
            cells.pop();
        }
        if cells.is_empty() {
            // Empty rows before the first row of values are a gap above the table, as the Excel
            // reader sees them: the header is the first row holding a value.
            if self.rows_out == 0 {
                return Ok(());
            }
            // Empty rows repeated a million times are how a sheet pads itself to the bottom, so
            // they are held back. Only the ones followed by data are rows of data — a row whose
            // values are all missing — and those are kept.
            self.pending_empty = (self.pending_empty + repeated).min(self.max_rows);
            return Ok(());
        }
        let room = self.max_rows.saturating_sub(self.rows_out);
        let empty = self.pending_empty.min(room);
        self.pending_empty = 0;
        // Identical consecutive rows are stored once with a repeat count, just like cells.
        // Reading only one of them silently drops the rest of an imported table.
        let copies = repeated.min(room - empty);
        self.queued_empty = empty;
        self.queued = (copies > 0).then_some((cells, copies));
        Ok(())
    }

    /// The next event of the document, `None` at its end.
    fn next_event(&mut self) -> GgsResult<Option<OdsEvent>> {
        loop {
            if let Some(row) = self.queued_row() {
                return Ok(Some(OdsEvent::Row(row)));
            }
            let at = self.reader.buffer_position();
            self.buf.clear();
            let event = self
                .reader
                .read_event_into(&mut self.buf)
                .map_err(ods_error)?;
            match event {
                Event::Eof => return Ok(None),
                Event::Start(ref start) | Event::Empty(ref start) => {
                    let empty = matches!(event, Event::Empty(_));
                    let local = start.local_name();
                    let name = local.as_ref();
                    if self.skip_depth > 0 {
                        if name == b"table" && !empty {
                            self.skip_depth += 1;
                        }
                    } else if !self.in_sheet {
                        if name == b"table" && !empty {
                            let sheet = attribute(start, "name", at)?.unwrap_or_default();
                            self.in_sheet = true;
                            self.rows_out = 0;
                            self.pending_empty = 0;
                            return Ok(Some(OdsEvent::Sheet(sheet)));
                        }
                    } else if let Some((_, _, paragraphs)) = self.cell.as_mut() {
                        if !empty {
                            self.cell_depth += 1;
                        }
                        let cell_depth = self.cell_depth;
                        let paragraph_depth = self.paragraph_depth;
                        // Only the cell's own paragraphs, not those of an annotation inside it.
                        let level = if empty { cell_depth + 1 } else { cell_depth };
                        if name == b"p" && paragraph_depth == 0 && level == 1 {
                            paragraphs.push(String::new());
                            if !empty {
                                self.paragraph_depth = cell_depth;
                            }
                        } else if paragraph_depth > 0 {
                            let text = paragraphs.last_mut().expect("a paragraph is open");
                            match name {
                                // Runs of spaces are stored as an element with a count, because
                                // XML collapses whitespace; reading only the text would squeeze
                                // "a   b" into "ab".
                                // Charged like repeated cells: a few bytes of XML stand
                                // for thousands of spaces.
                                b"s" => {
                                    let count = repeat_count(attribute(start, "c", at)?, 10_000);
                                    self.budget.charge(count)?;
                                    text.extend(std::iter::repeat_n(' ', count));
                                }
                                b"tab" => text.push('\t'),
                                b"line-break" => text.push('\n'),
                                _ => {}
                            }
                        }
                    } else if name == b"table-row" {
                        let repeated = repeat_count(
                            attribute(start, "number-rows-repeated", at)?,
                            MAXIMUM_ROWS,
                        );
                        self.row = Some((Vec::new(), repeated));
                        self.budget = ExpansionBudget::default();
                        if empty {
                            self.finish_row()?;
                        }
                    } else if (name == b"table-cell" || name == b"covered-table-cell")
                        && self.row.is_some()
                    {
                        let typed = typed_value(start, at)?;
                        // A run of identical cells is stored once with a repeat count, so it has
                        // to be expanded or every column after a gap would shift left.
                        let count = repeat_count(
                            attribute(start, "number-columns-repeated", at)?,
                            MAXIMUM_COLUMNS,
                        );
                        if empty {
                            push_cells(
                                self.row.as_mut(),
                                typed.unwrap_or_default(),
                                count,
                                &mut self.budget,
                            )?;
                        } else {
                            self.cell = Some((typed, count, Vec::new()));
                            self.cell_depth = 0;
                            self.paragraph_depth = 0;
                        }
                    }
                }
                Event::End(ref end) => {
                    let is_table = end.local_name().as_ref() == b"table";
                    let is_row = end.local_name().as_ref() == b"table-row";
                    if self.skip_depth > 0 {
                        if is_table {
                            self.skip_depth -= 1;
                            if self.skip_depth == 0 {
                                return Ok(Some(OdsEvent::SheetEnd));
                            }
                        }
                    } else if self.in_sheet && self.cell.is_some() {
                        if self.cell_depth == 0 {
                            // The cell itself closes.
                            let (typed, count, paragraphs) =
                                self.cell.take().expect("a cell is open");
                            let value = typed.unwrap_or_else(|| paragraphs.join("\n"));
                            push_cells(self.row.as_mut(), value, count, &mut self.budget)?;
                        } else {
                            if self.cell_depth == self.paragraph_depth {
                                self.paragraph_depth = 0;
                            }
                            self.cell_depth -= 1;
                        }
                    } else if self.in_sheet && is_row {
                        self.finish_row()?;
                    } else if self.in_sheet && is_table {
                        self.in_sheet = false;
                        self.row = None;
                        return Ok(Some(OdsEvent::SheetEnd));
                    }
                }
                Event::Text(ref text) if self.paragraph_depth > 0 => {
                    if let Some((_, _, paragraphs)) = self.cell.as_mut() {
                        let content = text.xml10_content().map_err(ods_error)?;
                        paragraphs
                            .last_mut()
                            .expect("a paragraph is open")
                            .push_str(&content);
                    }
                }
                Event::GeneralRef(ref reference) if self.paragraph_depth > 0 => {
                    if let Some((_, _, paragraphs)) = self.cell.as_mut() {
                        paragraphs
                            .last_mut()
                            .expect("a paragraph is open")
                            .push_str(&resolve_reference(reference)?);
                    }
                }
                Event::CData(ref data) if self.paragraph_depth > 0 => {
                    if let Some((_, _, paragraphs)) = self.cell.as_mut() {
                        paragraphs
                            .last_mut()
                            .expect("a paragraph is open")
                            .push_str(&data.decode().map_err(ods_error)?);
                    }
                }
                _ => {}
            }
        }
    }
}

/// What a first pass learns of a sheet: where it is, how wide it is and its first row.
#[derive(Debug, Default, Clone)]
struct SheetShape {
    /// Its position among the document's sheets.
    index: usize,
    width: usize,
    /// The first column holding a value in any row: columns before it are a gap at the left of
    /// the table, left out as the Excel reader does.
    first_column: usize,
    first_row: Option<Vec<String>>,
}

/// Chooses the sheet in one pass: the one named `wanted` (ignoring case) or else the first, and
/// measures it. Sheets that cannot be chosen are skipped without building their rows, and the
/// pass stops as soon as the choice is certain. `None` when the document has no sheet.
fn choose_sheet(
    reader: &mut OdsReader<impl std::io::BufRead>,
    wanted: &str,
) -> GgsResult<Option<SheetShape>> {
    let wanted = wanted.trim().to_lowercase();
    let mut first: Option<SheetShape> = None;
    let mut index = 0usize;
    while let Some(event) = reader.next_event()? {
        let OdsEvent::Sheet(name) = event else {
            continue;
        };
        let named = !wanted.is_empty() && name.to_lowercase() == wanted;
        if !named && first.is_some() {
            reader.skip_sheet();
            // Its end.
            reader.next_event()?;
            index += 1;
            continue;
        }
        let mut shape = SheetShape {
            index,
            first_column: usize::MAX,
            ..Default::default()
        };
        loop {
            match reader.next_event()? {
                Some(OdsEvent::Row(cells)) => {
                    shape.width = shape.width.max(cells.len());
                    if let Some(first) = cells.iter().position(|c| !c.is_empty()) {
                        shape.first_column = shape.first_column.min(first);
                    }
                    if shape.first_row.is_none() {
                        shape.first_row = Some(cells);
                    }
                }
                Some(OdsEvent::SheetEnd) | None => break,
                Some(OdsEvent::Sheet(_)) => {}
            }
        }
        shape.first_column = shape.first_column.min(shape.width);
        // The named sheet, or the first when no name was asked for: nothing later changes it.
        if named || wanted.is_empty() {
            return Ok(Some(shape));
        }
        first = Some(shape);
        index += 1;
    }
    Ok(first)
}

/// Hands the rows of the sheet at `index` over, after its header when there is one.
fn send_sheet_rows(
    reader: &mut OdsReader<impl std::io::BufRead>,
    index: usize,
    first_column: usize,
    has_header: bool,
    out: &crate::formats::sheet_stream::RowSender,
) -> GgsResult<()> {
    let mut sheet = 0usize;
    while let Some(event) = reader.next_event()? {
        let OdsEvent::Sheet(_) = event else {
            continue;
        };
        if sheet != index {
            reader.skip_sheet();
            reader.next_event()?;
            sheet += 1;
            continue;
        }
        let mut skip = usize::from(has_header);
        while let Some(OdsEvent::Row(cells)) = reader.next_event()? {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let row = cells
                .into_iter()
                .skip(first_column)
                .map(|cell| {
                    if cell.is_empty() {
                        Value::Null
                    } else {
                        Value::Text(cell)
                    }
                })
                .collect();
            if !out.row(row) {
                return Ok(());
            }
        }
        return Ok(());
    }
    Ok(())
}

/// What the reader thread needs to know.
struct OdsRead {
    sheet_name: String,
    has_header: bool,
    /// The most rows read, header included.
    max_rows: usize,
}

impl OdsRead {
    /// Two passes over `content.xml`: the first chooses and measures the sheet, the second hands
    /// its rows over as they are read.
    fn run(self, input: Input, out: &crate::formats::sheet_stream::RowSender) -> GgsResult<()> {
        let mut archive = zip::ZipArchive::new(input).map_err(ods_error)?;
        let shape = match archive.by_name("content.xml") {
            Ok(entry) => {
                let mut reader = OdsReader::new(BufReader::new(entry), self.max_rows);
                choose_sheet(&mut reader, &self.sheet_name)?
            }
            Err(zip::result::ZipError::FileNotFound) => None,
            Err(e) => return Err(ods_error(e)),
        };
        let Some(shape) = shape else {
            out.columns(Vec::new());
            return Ok(());
        };
        let width = shape.width - shape.first_column;
        let columns: Vec<String> = match (&shape.first_row, self.has_header) {
            (Some(header), true) => (0..width)
                .map(|i| match header.get(shape.first_column + i) {
                    Some(name) if !name.is_empty() => name.clone(),
                    _ => format!("column{}", i + 1),
                })
                .collect(),
            _ => (1..=width).map(|i| format!("column{i}")).collect(),
        };
        if !out.columns(unique_names(columns)) || shape.first_row.is_none() {
            return Ok(());
        }
        let entry = archive.by_name("content.xml").map_err(ods_error)?;
        let mut reader = OdsReader::new(BufReader::new(entry), self.max_rows);
        send_sheet_rows(
            &mut reader,
            shape.index,
            shape.first_column,
            self.has_header,
            out,
        )
    }
}

/// What repeated cells have expanded the row being read by, in bytes of text: a small file can
/// describe one long value copied into thousands of cells; reading stops past the budget.
#[derive(Default)]
struct ExpansionBudget {
    bytes: usize,
}

impl ExpansionBudget {
    fn charge(&mut self, bytes: usize) -> GgsResult<()> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > MAXIMUM_ROW_BYTES {
            return Err(TransferError::RowExpandsTooMuch {
                bytes: MAXIMUM_ROW_BYTES,
            }
            .into());
        }
        Ok(())
    }
}

fn push_cells(
    row: Option<&mut (Vec<String>, usize)>,
    value: String,
    count: usize,
    budget: &mut ExpansionBudget,
) -> GgsResult<()> {
    if let Some((cells, _)) = row {
        // A sheet has at most 16,384 columns; repeated cells past that are padding. That bound
        // is the only one on the count: a smaller one shifted every later value left.
        let count = count.min(MAXIMUM_COLUMNS.saturating_sub(cells.len()));
        if count > 1 && !value.is_empty() {
            // The copies beyond the first.
            budget.charge(value.len().saturating_mul(count - 1))?;
        }
        for _ in 0..count {
            cells.push(value.clone());
        }
    }
    Ok(())
}

impl DataSource for OdsSource {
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

/// Writes rows into an ODS file: one sheet for a plain export, one per table when several tables
/// go into the same file. `content.xml` is streamed into the archive as rows arrive; the archive
/// itself is built in a temporary file (a zip needs to seek back to its entry headers) and copied
/// to the output at the end, so no table is ever held in memory.
struct OdsSink {
    output: Option<Output>,
    default_sheet: String,
    has_header: bool,
    archive: Option<zip::ZipWriter<std::fs::File>>,
    /// Whether the current sheet's start tag is still open (`<table:table ...` without `>`): a
    /// sheet without rows is closed as an empty element.
    sheet: SheetState,
    taken: HashSet<String>,
    columns: usize,
    /// Rows written to the current sheet, header included, checked against the sheet's limit.
    rows: usize,
    /// Reused for each row, so the row's markup is not allocated anew.
    buffer: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SheetState {
    None,
    Empty,
    HasRows,
}

impl OdsSink {
    fn new(output: Output, options: &FormatOptions) -> Self {
        Self {
            output: Some(output),
            default_sheet: options.text(SHEET_NAME_SETTING, "Data"),
            has_header: option_flag(options, HAS_HEADER_SETTING, true),
            archive: None,
            sheet: SheetState::None,
            taken: HashSet::new(),
            columns: 0,
            rows: 0,
            buffer: String::new(),
        }
    }

    /// The archive, opened with its fixed parts and the start of `content.xml` on first use.
    fn archive(&mut self) -> GgsResult<&mut zip::ZipWriter<std::fs::File>> {
        use zip::write::SimpleFileOptions;
        if self.archive.is_none() {
            let mut archive = zip::ZipWriter::new(tempfile::tempfile().map_err(io_error)?);
            // The mimetype entry has to be first and stored uncompressed for readers to
            // recognize the file without unpacking it.
            let stored =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            let deflated = SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .large_file(true);
            archive.start_file("mimetype", stored).map_err(io_error)?;
            archive
                .write_all(SPREADSHEET_MEDIA_TYPE.as_bytes())
                .map_err(io_error)?;
            archive
                .start_file("META-INF/manifest.xml", deflated)
                .map_err(io_error)?;
            archive
                .write_all(Self::manifest().as_bytes())
                .map_err(io_error)?;
            archive
                .start_file("content.xml", deflated)
                .map_err(io_error)?;
            archive
                .write_all(
                    format!(
                        "<?xml version=\"1.0\" encoding=\"utf-8\"?><office:document-content xmlns:office=\"{OFFICE_NAMESPACE}\" \
                         xmlns:table=\"{TABLE_NAMESPACE}\" xmlns:text=\"{TEXT_NAMESPACE}\" office:version=\"1.2\"><office:body><office:spreadsheet>"
                    )
                    .as_bytes(),
                )
                .map_err(io_error)?;
            self.archive = Some(archive);
        }
        Ok(self.archive.as_mut().expect("opened above"))
    }

    fn close_sheet(&mut self) -> GgsResult<()> {
        let end = match self.sheet {
            SheetState::None => return Ok(()),
            SheetState::Empty => " />",
            SheetState::HasRows => "</table:table>",
        };
        self.sheet = SheetState::None;
        self.archive()?.write_all(end.as_bytes()).map_err(io_error)
    }

    fn begin(&mut self, table_name: &str, schema: &DataSchema) -> GgsResult<()> {
        self.close_sheet()?;
        super::check_sheet_columns(schema.columns.len())?;
        self.columns = schema.columns.len();
        self.rows = 0;
        let name = unique_sheet_name(table_name, &mut self.taken, 0);
        let mut start = String::from("<table:table table:name=\"");
        xml_escape_attribute(&xml_sanitize(&name), &mut start);
        start.push('"');
        self.archive()?
            .write_all(start.as_bytes())
            .map_err(io_error)?;
        self.sheet = SheetState::Empty;
        if self.has_header {
            let names = schema.names();
            self.write_row(names.iter().map(|n| (None, n.as_str())))?;
        }
        Ok(())
    }

    /// Writes one row: each cell is its typed value (`None` for text) and its displayed text.
    fn write_row<'a>(
        &mut self,
        cells: impl Iterator<Item = (Option<Typed>, &'a str)>,
    ) -> GgsResult<()> {
        super::check_sheet_row(self.rows)?;
        self.rows += 1;
        let mut out = std::mem::take(&mut self.buffer);
        out.clear();
        if self.sheet == SheetState::Empty {
            out.push('>');
            self.sheet = SheetState::HasRows;
        }
        let start = out.len();
        out.push_str("<table:table-row>");
        let mut any = false;
        for (typed, cell) in cells {
            any = true;
            match typed {
                Some(typed) => {
                    out.push_str("<table:table-cell office:value-type=\"");
                    out.push_str(typed.kind);
                    out.push_str("\" office:");
                    out.push_str(typed.attribute);
                    out.push_str("=\"");
                    xml_escape_attribute(&typed.value, &mut out);
                    out.push_str("\">");
                }
                None => out.push_str("<table:table-cell office:value-type=\"string\">"),
            }
            // A cell holding several lines is several paragraphs; within one, spaces and tabs
            // are written as the elements ODF defines for them, because a raw run of spaces is
            // collapsed to one and a raw tab or newline is ignored by every spreadsheet that
            // opens the file.
            for line in xml_sanitize(cell).split('\n') {
                paragraph(line.trim_end_matches('\r'), &mut out);
            }
            out.push_str("</table:table-cell>");
        }
        if any {
            out.push_str("</table:table-row>");
        } else {
            out.truncate(start);
            out.push_str("<table:table-row />");
        }
        let result = self
            .archive()
            .and_then(|a| a.write_all(out.as_bytes()).map_err(io_error));
        self.buffer = out;
        result
    }

    fn add_rows(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        if self.sheet == SheetState::None {
            return Err(not_supported(
                "Rows were written before the table they belong to was started.",
            ));
        }
        let columns = self.columns;
        let mut cells: Vec<(Option<Typed>, String)> = Vec::with_capacity(columns);
        for row in rows {
            check(cancel)?;
            cells.clear();
            cells.extend((0..columns).map(|i| match row.get(i) {
                None | Some(Value::Null) => (None, String::new()),
                Some(v) => (Typed::of(v), format_value(v)),
            }));
            self.write_row(cells.iter_mut().map(|(t, s)| (t.take(), s.as_str())))?;
        }
        Ok(())
    }

    fn manifest() -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\" manifest:version=\"1.2\">\n\
             \x20 <manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"{SPREADSHEET_MEDIA_TYPE}\"/>\n\
             \x20 <manifest:file-entry manifest:full-path=\"content.xml\" manifest:media-type=\"text/xml\"/>\n\
             </manifest:manifest>"
        )
    }

    fn finish(&mut self) -> GgsResult<()> {
        self.close_sheet()?;
        self.archive()?
            .write_all(b"</office:spreadsheet></office:body></office:document-content>")
            .map_err(io_error)?;
        let archive = self
            .archive
            .take()
            .ok_or_else(|| not_supported("The file was already completed."))?;
        let mut file = archive.finish().map_err(io_error)?;
        let mut output = self
            .output
            .take()
            .ok_or_else(|| not_supported("The file was already completed."))?;
        file.seek(std::io::SeekFrom::Start(0)).map_err(io_error)?;
        std::io::copy(&mut file, &mut output).map_err(io_error)?;
        output.flush().map_err(io_error)
    }
}

/// The typed value of a cell: numbers, dates, times and booleans are stored as such, so the
/// spreadsheet sorts, sums and aligns them as it does the Excel export's. A number a double
/// cannot hold exactly stays text, by the same rule as the Excel export.
struct Typed {
    kind: &'static str,
    attribute: &'static str,
    value: String,
}

impl Typed {
    fn of(value: &Value) -> Option<Self> {
        let typed = |kind, attribute, value| {
            Some(Self {
                kind,
                attribute,
                value,
            })
        };
        match value {
            Value::Bool(b) => typed("boolean", "boolean-value", b.to_string()),
            Value::Int(i) if i.unsigned_abs() <= MAX_EXACT => {
                typed("float", "value", i.to_string())
            }
            Value::UInt(u) if *u <= MAX_EXACT => typed("float", "value", u.to_string()),
            Value::Float(f) if f.is_finite() => {
                typed("float", "value", crate::text::format_double(*f))
            }
            Value::Decimal(d) if decimal_fits_double(d) && d.trim().parse::<f64>().is_ok() => {
                typed("float", "value", d.trim().to_string())
            }
            Value::Date(d) => typed("date", "date-value", d.format("%Y-%m-%d").to_string()),
            Value::DateTime(dt) => typed(
                "date",
                "date-value",
                dt.format("%Y-%m-%dT%H:%M:%S%.f").to_string(),
            ),
            // A spreadsheet has no zones; the instant is written in UTC.
            Value::DateTimeTz(dt) => typed(
                "date",
                "date-value",
                dt.naive_utc().format("%Y-%m-%dT%H:%M:%S%.f").to_string(),
            ),
            Value::Time(t) => typed("time", "time-value", t.format("PT%HH%MM%S%.fS").to_string()),
            _ => None,
        }
    }
}

/// An ODF time value (`PT13H05M09.5S`, a duration since midnight) as `hh:mm:ss[.f]`; other
/// text is returned as it is.
fn time_of_duration(value: String) -> String {
    let parse = || -> Option<String> {
        let rest = value.strip_prefix("PT")?;
        let (hours, rest) = rest.split_once('H')?;
        let (minutes, rest) = rest.split_once('M')?;
        let seconds = rest.strip_suffix('S')?;
        let hours: u32 = hours.parse().ok()?;
        let minutes: u32 = minutes.parse().ok()?;
        let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
        let whole: u32 = whole.parse().ok()?;
        if !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut text = format!("{hours:02}:{minutes:02}:{whole:02}");
        let fraction = fraction.trim_end_matches('0');
        if !fraction.is_empty() {
            text.push('.');
            text.push_str(fraction);
        }
        Some(text)
    };
    parse().unwrap_or(value)
}

/// Writes one line of a cell as an ODF paragraph, straight into `out`.
fn paragraph(line: &str, out: &mut String) {
    if line.is_empty() {
        out.push_str("<text:p />");
        return;
    }
    out.push_str("<text:p>");
    let bytes = line.as_bytes();
    // The start of the text not yet written.
    let mut literal = 0;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\t' => {
                xml_escape_text(&line[literal..index], out);
                out.push_str("<text:tab />");
                index += 1;
                literal = index;
            }
            b' ' => {
                let mut end = index;
                while end < bytes.len() && bytes[end] == b' ' {
                    end += 1;
                }
                let count = end - index;
                let interior = index > 0
                    && end < bytes.len()
                    && bytes[index - 1] != b'\t'
                    && bytes[end] != b'\t';
                // A single space between two words survives as it is; any other run (several
                // spaces, or one at either end of the line or beside a tab) would be collapsed.
                if !(count == 1 && interior) {
                    xml_escape_text(&line[literal..index], out);
                    use std::fmt::Write as _;
                    let _ = write!(out, "<text:s text:c=\"{count}\" />");
                    literal = end;
                }
                index = end;
            }
            _ => index += 1,
        }
    }
    xml_escape_text(&line[literal..], out);
    out.push_str("</text:p>");
}

impl DataSink for OdsSink {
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

impl MultiTableDataSink for OdsSink {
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
    use super::*;

    /// The rows of the sheet `sheet` would choose (all of them, header included); `None` when
    /// a name is asked for and no sheet has it.
    fn read_rows(
        xml: &[u8],
        sheet: Option<&str>,
        max_rows: usize,
    ) -> GgsResult<Option<Vec<Vec<String>>>> {
        let mut reader = OdsReader::new(xml, max_rows);
        let Some(shape) = choose_sheet(&mut reader, sheet.unwrap_or(""))? else {
            return Ok(Some(Vec::new()));
        };
        let mut reader = OdsReader::new(xml, max_rows);
        let mut index = 0;
        let mut rows = Vec::new();
        let mut named = None;
        while let Some(event) = reader.next_event()? {
            match event {
                OdsEvent::Sheet(name) => {
                    if index == shape.index {
                        named = Some(name);
                    } else {
                        reader.skip_sheet();
                    }
                }
                OdsEvent::Row(cells) => rows.push(cells),
                OdsEvent::SheetEnd => index += 1,
            }
        }
        Ok(match (sheet, named) {
            (Some(want), Some(name)) if !name.eq_ignore_ascii_case(want) => None,
            _ => Some(rows),
        })
    }

    const DOC: &str = r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet>
<table:table table:name="First"><table:table-row><table:table-cell><text:p>a</text:p></table:table-cell></table:table-row></table:table>
<table:table table:name="Second"><table:table-row><table:table-cell><text:p>b</text:p></table:table-cell></table:table-row></table:table>
</office:spreadsheet></office:body></office:document-content>"#;

    #[test]
    fn the_named_sheet_is_read() {
        assert_eq!(
            read_rows(DOC.as_bytes(), Some("Second"), MAXIMUM_ROWS).unwrap(),
            Some(vec![vec!["b".to_string()]])
        );
        assert_eq!(
            read_rows(DOC.as_bytes(), None, MAXIMUM_ROWS).unwrap(),
            Some(vec![vec!["a".to_string()]])
        );
        assert_eq!(
            read_rows(DOC.as_bytes(), Some("Missing"), MAXIMUM_ROWS).unwrap(),
            None
        );
        // Names are matched ignoring case, in the one pass that chooses the sheet.
        let mut reader = OdsReader::new(DOC.as_bytes(), MAXIMUM_ROWS);
        let shape = choose_sheet(&mut reader, "second").unwrap().unwrap();
        assert_eq!(shape.index, 1);
        assert_eq!(shape.first_row, Some(vec!["b".to_string()]));
        let mut reader = OdsReader::new(DOC.as_bytes(), MAXIMUM_ROWS);
        assert_eq!(
            choose_sheet(&mut reader, "missing").unwrap().unwrap().index,
            0
        );
        // A row limit stops the read early.
        let many = DOC.replace(
            "<table:table-row><table:table-cell><text:p>a</text:p></table:table-cell></table:table-row>",
            &"<table:table-row><table:table-cell><text:p>a</text:p></table:table-cell></table:table-row>".repeat(50),
        );
        assert_eq!(
            read_rows(many.as_bytes(), None, 3).unwrap().unwrap().len(),
            3
        );
    }

    #[test]
    fn repeated_rows_stream_without_a_sheet_budget() {
        // A million identical 1000-cell rows are handed out one at a time: nothing refuses them.
        let doc = r#"<r xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><table:table table:name="S"><table:table-row table:number-rows-repeated="1000000"><table:table-cell table:number-columns-repeated="1000"><text:p>x</text:p></table:table-cell></table:table-row></table:table></r>"#;
        let rows = read_rows(doc.as_bytes(), None, 5).unwrap().unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[4].len(), 1000);
    }

    #[test]
    fn leading_empty_rows_and_columns_are_a_gap_not_data() {
        let doc = r#"<r xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><table:table table:name="S"><table:table-row table:number-rows-repeated="2"><table:table-cell/></table:table-row><table:table-row><table:table-cell/><table:table-cell><text:p>id</text:p></table:table-cell><table:table-cell><text:p>name</text:p></table:table-cell></table:table-row><table:table-row><table:table-cell/><table:table-cell><text:p>1</text:p></table:table-cell><table:table-cell><text:p>a</text:p></table:table-cell></table:table-row></table:table></r>"#;
        let mut reader = OdsReader::new(doc.as_bytes(), MAXIMUM_ROWS);
        let shape = choose_sheet(&mut reader, "").unwrap().unwrap();
        assert_eq!(shape.first_column, 1);
        assert_eq!(shape.width, 3);
        assert_eq!(
            shape.first_row.unwrap(),
            vec![String::new(), "id".into(), "name".into()]
        );
        let rows = read_rows(doc.as_bytes(), None, MAXIMUM_ROWS)
            .unwrap()
            .unwrap();
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn a_long_run_of_empty_cells_keeps_later_columns_in_place() {
        let doc = r#"<r xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><table:table table:name="S"><table:table-row><table:table-cell table:number-columns-repeated="2000"/><table:table-cell><text:p>v</text:p></table:table-cell></table:table-row></table:table></r>"#;
        let rows = read_rows(doc.as_bytes(), None, MAXIMUM_ROWS)
            .unwrap()
            .unwrap();
        assert_eq!(rows[0].len(), 2001);
        assert_eq!(rows[0][2000], "v");
    }

    #[test]
    fn a_long_value_repeated_across_cells_is_bounded_by_bytes() {
        let value = "x".repeat(1 << 20);
        let doc = format!(
            r#"<r xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><table:table table:name="S"><table:table-row><table:table-cell table:number-columns-repeated="16000"><text:p>{value}</text:p></table:table-cell></table:table-row></table:table></r>"#
        );
        assert!(read_rows(doc.as_bytes(), None, MAXIMUM_ROWS).is_err());
    }

    #[test]
    fn runs_of_spaces_count_against_the_row_budget() {
        // 30,000 elements of 25 bytes describe 300 MB of spaces: refused, not allocated.
        let spaces = r#"<text:s text:c="10000"/>"#.repeat(30_000);
        let doc = format!(
            r#"<r xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><table:table table:name="S"><table:table-row><table:table-cell><text:p>{spaces}</text:p></table:table-cell></table:table-row></table:table></r>"#
        );
        assert!(read_rows(doc.as_bytes(), None, MAXIMUM_ROWS).is_err());
        // A few runs read as spaces.
        let doc = r#"<r xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><table:table table:name="S"><table:table-row><table:table-cell><text:p>a<text:s text:c="3"/>b</text:p></table:table-cell></table:table-row></table:table></r>"#;
        let rows = read_rows(doc.as_bytes(), None, MAXIMUM_ROWS)
            .unwrap()
            .unwrap();
        assert_eq!(rows[0][0], "a   b");
    }

    #[test]
    fn paragraphs_keep_spaces_and_tabs() {
        let mut out = String::new();
        paragraph(" a  b\tc d<", &mut out);
        assert_eq!(
            out,
            r#"<text:p><text:s text:c="1" />a<text:s text:c="2" />b<text:tab />c d&lt;</text:p>"#
        );
        out.clear();
        paragraph("", &mut out);
        assert_eq!(out, "<text:p />");
    }

    #[test]
    fn headers_are_made_unique() {
        let names = unique_names(vec!["Id".into(), "id".into(), "Id".into()]);
        assert_eq!(names, vec!["Id", "id_2", "Id_3"]);
    }
}
