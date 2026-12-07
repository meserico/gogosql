//! LibreOffice Calc spreadsheets.
//!
//! An ODS file is a zip archive holding an XML document, simple enough to read and write directly
//! here: the reader keeps to the stored value of each cell (not its locale display) and expands
//! repeated rows and cells.

use crate::format::*;
use crate::formats::xml::resolve_reference;
use crate::text::{
    MAX_EXACT, decimal_fits_double, format_value, unique_sheet_name, xml_escape_attribute,
    xml_escape_text, xml_sanitize,
};
use gogosql_abstractions::{
    CancellationToken, DataColumn, DataRow, DataSchema, FormatId, FormatOptions, FormatSetting,
    GgsResult, Value, ValueKind,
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
const MAXIMUM_ROWS: usize = 1_048_576;
/// The most columns a sheet holds.
const MAXIMUM_COLUMNS: usize = 16_384;
/// The most cells repeat counts may expand a sheet to before reading is refused.
const MAXIMUM_CELLS: usize = 50_000_000;
/// The most bytes of text repeat counts may expand a sheet to: a long value repeated across
/// cells is copied for each one, so the cell count alone does not bound the memory.
const MAXIMUM_TEXT_BYTES: usize = 1 << 30;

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
        Ok(Box::new(OdsSource {
            input: Some(input),
            row_limit: context.row_limit,
            has_header: option_flag(options, HAS_HEADER_SETTING, true),
            sheet_name: options.text(SHEET_NAME_SETTING, ""),
            rows: None,
            schema: None,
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

/// Makes header names unique, case-insensitively, by suffixing `_2`, `_3`, ...
fn unique_names(names: Vec<String>) -> Vec<String> {
    let mut taken = std::collections::HashSet::new();
    names
        .into_iter()
        .map(|name| {
            let mut candidate = name.clone();
            let mut n = 2;
            while !taken.insert(candidate.to_lowercase()) {
                candidate = format!("{name}_{n}");
                n += 1;
            }
            candidate
        })
        .collect()
}

// ---- reading -------------------------------------------------------------------------------------

struct OdsSource {
    input: Option<Input>,
    /// At most this many data rows are wanted (a preview); `None` reads the whole sheet.
    row_limit: Option<usize>,
    has_header: bool,
    sheet_name: String,
    rows: Option<std::vec::IntoIter<Vec<String>>>,
    schema: Option<DataSchema>,
}

fn ods_error(error: impl std::fmt::Display) -> gogosql_abstractions::GgsError {
    invalid_operation(format!("The spreadsheet is not valid: {error}"))
}

fn attribute(start: &BytesStart<'_>, local: &str) -> GgsResult<Option<String>> {
    for a in start.attributes() {
        let a = a.map_err(ods_error)?;
        if a.key.local_name().as_ref() == local.as_bytes() {
            return Ok(Some(
                quick_xml::escape::unescape(&String::from_utf8_lossy(&a.value))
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
fn typed_value(start: &BytesStart<'_>) -> GgsResult<Option<String>> {
    let kind = attribute(start, "value-type")?;
    Ok(match kind.as_deref() {
        Some("float" | "percentage" | "currency") => attribute(start, "value")?,
        Some("date") => attribute(start, "date-value")?,
        Some("time") => attribute(start, "time-value")?.map(time_of_duration),
        Some("boolean") => attribute(start, "boolean-value")?,
        _ => None,
    })
}

/// Reads the rows of the sheet named `sheet`, or of the first sheet when `sheet` is `None`,
/// stopping after `max_rows` rows (the rest of the file is not parsed). Returns `None` when no
/// sheet has that name.
fn read_rows(
    xml: impl std::io::BufRead,
    sheet: Option<&str>,
    max_rows: usize,
) -> GgsResult<Option<Vec<Vec<String>>>> {
    let max_rows = max_rows.min(MAXIMUM_ROWS);
    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut result: Vec<Vec<String>> = Vec::new();

    let mut in_table = false;
    let mut row: Option<(Vec<String>, usize)> = None;
    // The cell being read: its typed value, repeat count, paragraphs, and the paragraph depth.
    let mut cell: Option<(Option<String>, usize, Vec<String>)> = None;
    let mut paragraph_depth = 0usize;
    let mut cell_depth = 0usize;
    let mut pending_empty = 0usize;
    let mut budget = ExpansionBudget::default();
    // The depth of nested tables inside a sheet that is not the one asked for.
    let mut skip_depth = 0usize;

    loop {
        let event = reader.read_event_into(&mut buf).map_err(ods_error)?;
        match event {
            Event::Eof => break,
            Event::Start(ref start) | Event::Empty(ref start) => {
                let empty = matches!(event, Event::Empty(_));
                let local = start.local_name();
                let name = local.as_ref();
                if skip_depth > 0 {
                    if name == b"table" && !empty {
                        skip_depth += 1;
                    }
                } else if !in_table {
                    if name == b"table" && !empty {
                        let wanted = match sheet {
                            None => true,
                            Some(want) => attribute(start, "name")?.as_deref() == Some(want),
                        };
                        if wanted {
                            in_table = true;
                        } else {
                            skip_depth = 1;
                        }
                    }
                } else if cell.is_some() {
                    if !empty {
                        cell_depth += 1;
                    }
                    if let Some((_, _, paragraphs)) = cell.as_mut() {
                        // Only the cell's own paragraphs, not those of an annotation inside it.
                        let level = if empty { cell_depth + 1 } else { cell_depth };
                        if name == b"p" && paragraph_depth == 0 && level == 1 {
                            paragraphs.push(String::new());
                            if !empty {
                                paragraph_depth = cell_depth;
                            }
                        } else if paragraph_depth > 0 {
                            let text = paragraphs.last_mut().expect("a paragraph is open");
                            match name {
                                // Runs of spaces are stored as an element with a count, because
                                // XML collapses whitespace; reading only the text would squeeze
                                // "a   b" into "ab".
                                b"s" => text.extend(std::iter::repeat_n(
                                    ' ',
                                    repeat_count(attribute(start, "c")?, 10_000),
                                )),
                                b"tab" => text.push('\t'),
                                b"line-break" => text.push('\n'),
                                _ => {}
                            }
                        }
                    }
                } else if name == b"table-row" {
                    let repeated =
                        repeat_count(attribute(start, "number-rows-repeated")?, MAXIMUM_ROWS);
                    row = Some((Vec::new(), repeated));
                    if empty {
                        finish_row(
                            row.take(),
                            &mut result,
                            &mut pending_empty,
                            &mut budget,
                            max_rows,
                        )?;
                        if result.len() >= max_rows {
                            return Ok(Some(result));
                        }
                    }
                } else if (name == b"table-cell" || name == b"covered-table-cell") && row.is_some()
                {
                    let typed = typed_value(start)?;
                    // A run of identical cells is stored once with a repeat count, so it has to be
                    // expanded or every column after a gap would shift left.
                    let count = repeat_count(
                        attribute(start, "number-columns-repeated")?,
                        MAXIMUM_COLUMNS,
                    );
                    if empty {
                        push_cells(row.as_mut(), typed.unwrap_or_default(), count, &mut budget)?;
                    } else {
                        cell = Some((typed, count, Vec::new()));
                        cell_depth = 0;
                        paragraph_depth = 0;
                    }
                }
            }
            Event::End(ref end) => {
                let local = end.local_name();
                let name = local.as_ref();
                if skip_depth > 0 {
                    if name == b"table" {
                        skip_depth -= 1;
                    }
                    buf.clear();
                    continue;
                }
                if !in_table {
                    buf.clear();
                    continue;
                }
                if cell.is_some() {
                    if cell_depth == 0 {
                        // The cell itself closes.
                        let (typed, count, paragraphs) = cell.take().expect("a cell is open");
                        let value = typed.unwrap_or_else(|| paragraphs.join("\n"));
                        push_cells(row.as_mut(), value, count, &mut budget)?;
                    } else {
                        if cell_depth == paragraph_depth {
                            paragraph_depth = 0;
                        }
                        cell_depth -= 1;
                    }
                } else if name == b"table-row" {
                    finish_row(
                        row.take(),
                        &mut result,
                        &mut pending_empty,
                        &mut budget,
                        max_rows,
                    )?;
                    if result.len() >= max_rows {
                        return Ok(Some(result));
                    }
                } else if name == b"table" {
                    // Only one sheet is read: nothing after it matters.
                    break;
                }
            }
            Event::Text(ref text) if paragraph_depth > 0 => {
                if let Some((_, _, paragraphs)) = cell.as_mut() {
                    let content = text.xml10_content().map_err(ods_error)?;
                    paragraphs
                        .last_mut()
                        .expect("a paragraph is open")
                        .push_str(&content);
                }
            }
            Event::GeneralRef(ref reference) if paragraph_depth > 0 => {
                if let Some((_, _, paragraphs)) = cell.as_mut() {
                    paragraphs
                        .last_mut()
                        .expect("a paragraph is open")
                        .push_str(&resolve_reference(reference)?);
                }
            }
            Event::CData(ref data) if paragraph_depth > 0 => {
                if let Some((_, _, paragraphs)) = cell.as_mut() {
                    paragraphs
                        .last_mut()
                        .expect("a paragraph is open")
                        .push_str(&data.decode().map_err(ods_error)?);
                }
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(if in_table {
        Some(result)
    } else if sheet.is_none() {
        Some(Vec::new())
    } else {
        None
    })
}

/// What repeat counts have expanded the sheet to so far, in cells and in bytes of text. Repeat
/// counts multiply: a small file can describe billions of cells, or one long value copied into
/// thousands of them; reading stops past either budget.
#[derive(Default)]
struct ExpansionBudget {
    cells: usize,
    bytes: usize,
}

impl ExpansionBudget {
    fn charge(&mut self, cells: usize, bytes: usize) -> GgsResult<()> {
        self.cells = self.cells.saturating_add(cells);
        self.bytes = self.bytes.saturating_add(bytes);
        if self.cells > MAXIMUM_CELLS || self.bytes > MAXIMUM_TEXT_BYTES {
            return Err(invalid_operation(format!(
                "The sheet expands to more than {MAXIMUM_CELLS} cells or {MAXIMUM_TEXT_BYTES} bytes through repeated rows and cells; it is not read."
            )));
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
            // The copies beyond the first; the row's own cells are charged when it ends.
            budget.charge(0, value.len().saturating_mul(count - 1))?;
        }
        for _ in 0..count {
            cells.push(value.clone());
        }
    }
    Ok(())
}

fn finish_row(
    row: Option<(Vec<String>, usize)>,
    result: &mut Vec<Vec<String>>,
    pending_empty: &mut usize,
    budget: &mut ExpansionBudget,
    max_rows: usize,
) -> GgsResult<()> {
    let Some((mut cells, repeated)) = row else {
        return Ok(());
    };
    while cells.last().is_some_and(|c| c.is_empty()) {
        cells.pop();
    }
    if cells.is_empty() {
        // Empty rows repeated a million times are how a sheet pads itself to the bottom, so they
        // are held back. Only the ones followed by data are rows of data — a row whose values are
        // all missing — and those are kept.
        *pending_empty = (*pending_empty + repeated).min(max_rows);
        return Ok(());
    }
    let copies = repeated.min(max_rows.saturating_sub(result.len()));
    let row_bytes: usize = cells.iter().map(String::len).sum();
    budget.charge(
        cells.len().saturating_mul(copies),
        row_bytes.saturating_mul(copies.saturating_sub(1)),
    )?;
    while *pending_empty > 0 && result.len() < max_rows {
        result.push(Vec::new());
        *pending_empty -= 1;
    }
    *pending_empty = 0;
    // Identical consecutive rows are stored once with a repeat count, just like cells. Reading
    // only one of them silently drops the rest of an imported table.
    for _ in 0..repeated {
        if result.len() >= max_rows {
            break;
        }
        result.push(cells.clone());
    }
    Ok(())
}

impl OdsSource {
    fn load(&mut self) -> GgsResult<()> {
        if self.rows.is_some() {
            return Ok(());
        }
        let input = self
            .input
            .take()
            .ok_or_else(|| invalid_operation("The file was already read."))?;
        let mut archive = zip::ZipArchive::new(input).map_err(ods_error)?;
        // The header row comes on top of the rows asked for.
        let max_rows = self.row_limit.map_or(MAXIMUM_ROWS, |n| {
            n.saturating_add(usize::from(self.has_header))
        });
        let mut read = |sheet: Option<&str>| -> GgsResult<Option<Vec<Vec<String>>>> {
            match archive.by_name("content.xml") {
                Ok(entry) => read_rows(BufReader::new(entry), sheet, max_rows),
                Err(zip::result::ZipError::FileNotFound) => Ok(Some(Vec::new())),
                Err(e) => Err(ods_error(e)),
            }
        };
        // The named sheet when there is one; otherwise the first, as before.
        let wanted = self.sheet_name.trim().to_string();
        let named = if wanted.is_empty() {
            None
        } else {
            read(Some(&wanted))?
        };
        let rows = match named {
            Some(rows) => rows,
            None => read(None)?.unwrap_or_default(),
        };
        let width = rows.iter().map(Vec::len).max().unwrap_or(0);
        let columns = if !rows.is_empty() && self.has_header {
            let header = &rows[0];
            let columns = (0..width)
                .map(|i| match header.get(i) {
                    Some(name) if !name.is_empty() => name.clone(),
                    _ => format!("column{}", i + 1),
                })
                .collect::<Vec<_>>();
            unique_names(columns)
        } else {
            (1..=width).map(|i| format!("column{i}")).collect()
        };
        self.schema = Some(DataSchema {
            columns: columns
                .into_iter()
                .map(|name| DataColumn {
                    name,
                    kind: ValueKind::Text,
                    is_nullable: true,
                })
                .collect(),
        });
        let skip = usize::from(self.has_header && !rows.is_empty());
        let mut rows = rows;
        rows.drain(..skip);
        self.rows = Some(rows.into_iter());
        Ok(())
    }
}

impl DataSource for OdsSource {
    fn read_schema(&mut self, _cancel: &CancellationToken) -> GgsResult<DataSchema> {
        self.load()?;
        Ok(self.schema.clone().unwrap_or_default())
    }

    fn read_batch(
        &mut self,
        batch_size: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<DataRow>>> {
        self.load()?;
        let width = self.schema.as_ref().map(|s| s.columns.len()).unwrap_or(0);
        let rows = self.rows.as_mut().expect("loaded");
        let mut batch = Vec::new();
        for source in rows.by_ref() {
            check(cancel)?;
            let mut cells = source.into_iter();
            batch.push(
                (0..width)
                    .map(|_| match cells.next() {
                        Some(cell) if !cell.is_empty() => Value::Text(cell),
                        _ => Value::Null,
                    })
                    .collect(),
            );
            if batch.len() >= batch_size.max(1) {
                break;
            }
        }
        Ok(if batch.is_empty() { None } else { Some(batch) })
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
    /// Reused for each row, so writing allocates per row rather than per cell.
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
        self.columns = schema.columns.len();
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
            return Err(invalid_operation(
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
            .ok_or_else(|| invalid_operation("The file was already completed."))?;
        let mut file = archive.finish().map_err(io_error)?;
        let mut output = self
            .output
            .take()
            .ok_or_else(|| invalid_operation("The file was already completed."))?;
        file.seek(std::io::SeekFrom::Start(0)).map_err(io_error)?;
        std::io::copy(&mut file, &mut output).map_err(io_error)?;
        output.flush().map_err(io_error)
    }
}

/// Writes one line of a cell as an ODF paragraph.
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

fn paragraph(line: &str, out: &mut String) {
    let chars: Vec<char> = line.chars().collect();
    let mut literal = String::new();
    let mut inner = String::new();
    let flush = |literal: &mut String, inner: &mut String| {
        if !literal.is_empty() {
            xml_escape_text(literal, inner);
            literal.clear();
        }
    };
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '\t' {
            flush(&mut literal, &mut inner);
            inner.push_str("<text:tab />");
            index += 1;
            continue;
        }
        if c != ' ' {
            literal.push(c);
            index += 1;
            continue;
        }
        let mut end = index;
        while end < chars.len() && chars[end] == ' ' {
            end += 1;
        }
        let count = end - index;
        let interior =
            index > 0 && end < chars.len() && chars[index - 1] != '\t' && chars[end] != '\t';
        // A single space between two words survives as it is; any other run — several spaces, or
        // one at either end of the line or beside a tab — would be collapsed.
        if count == 1 && interior {
            literal.push(' ');
        } else {
            flush(&mut literal, &mut inner);
            inner.push_str(&format!("<text:s text:c=\"{count}\" />"));
        }
        index = end;
    }
    flush(&mut literal, &mut inner);
    if inner.is_empty() {
        out.push_str("<text:p />");
    } else {
        out.push_str("<text:p>");
        out.push_str(&inner);
        out.push_str("</text:p>");
    }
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
    fn repeat_inflation_is_refused() {
        let doc = r#"<r xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><table:table table:name="S"><table:table-row table:number-rows-repeated="1000000"><table:table-cell table:number-columns-repeated="1000"><text:p>x</text:p></table:table-cell></table:table-row></table:table></r>"#;
        assert!(read_rows(doc.as_bytes(), None, MAXIMUM_ROWS).is_err());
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
    fn headers_are_made_unique() {
        let names = unique_names(vec!["Id".into(), "id".into(), "Id".into()]);
        assert_eq!(names, vec!["Id", "id_2", "Id_3"]);
    }
}
