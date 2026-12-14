//! XML, one element per row and one child element per column.
//!
//! A column name is not always a legal XML element name — `order total` and `2024` both are not —
//! so the element name is sanitized and the original is kept in a `name` attribute whenever the
//! two differ. Reading restores the original, so a file survives the round trip with its column
//! names intact instead of silently acquiring underscores.

use crate::encoding::{TextAt, decode, decode_owned};
use crate::format::*;
use crate::text::{
    format_value, to_element_name, xml_escape_attribute, xml_escape_text, xml_sanitize,
};
use gogosql_abstractions::{
    CancellationToken, DataColumn, DataRow, DataSchema, FormatId, FormatOptions, FormatSetting,
    GgsResult, Value, ValueKind,
};
use quick_xml::events::Event;
use std::collections::HashMap;
use std::io::{BufReader, BufWriter, Seek, SeekFrom, Write};

pub const ROOT_ELEMENT_SETTING: &str = "RootElement";
pub const ROW_ELEMENT_SETTING: &str = "RowElement";
pub const INDENT_SETTING: &str = "Indent";
const ORIGINAL_NAME_ATTRIBUTE: &str = "name";

/// The line break between indented elements, the same on every platform.
const XML_NEW_LINE: &str = "\r\n";

#[derive(Debug, Default, Clone, Copy)]
pub struct XmlDataFormat;

impl DataFormat for XmlDataFormat {
    fn id(&self) -> FormatId {
        FormatId("xml".into())
    }
    fn display_name_key(&self) -> &'static str {
        "Format_Xml"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &[".xml"]
    }
    fn can_read(&self) -> bool {
        true
    }
    fn can_write(&self) -> bool {
        true
    }
    fn create_options(&self) -> FormatOptions {
        options(vec![
            FormatSetting::text(ROOT_ELEMENT_SETTING, "Format_RootElement", "rows"),
            FormatSetting::text(ROW_ELEMENT_SETTING, "Format_RowElement", "row"),
            FormatSetting::flag(INDENT_SETTING, "Format_Indent", true),
        ])
    }
    fn open_source(
        &self,
        input: Input,
        _options: &FormatOptions,
        context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSource>> {
        Ok(Box::new(XmlSource {
            input: Some(input),
            records: None,
            schema: None,
            index: HashMap::new(),
            row_limit: context.row_limit,
        }))
    }
    fn create_sink(
        &self,
        output: Output,
        options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSink>> {
        let root = options.text(ROOT_ELEMENT_SETTING, "rows");
        let row = options.text(ROW_ELEMENT_SETTING, "row");
        for name in [&root, &row] {
            if to_element_name(name) != *name {
                return Err(TransferError::XmlElementName(name.clone()).into());
            }
        }
        Ok(Box::new(XmlSink {
            writer: BufWriter::with_capacity(1 << 16, output),
            indent: option_flag(options, INDENT_SETTING, true),
            root,
            row,
            names: Vec::new(),
            element_names: Vec::new(),
            name_attributes: Vec::new(),
            rows_written: 0,
        }))
    }
}

struct XmlSource {
    input: Option<Input>,
    records: Option<XmlRecords>,
    schema: Option<DataSchema>,
    /// Each column's position, by the cell's qualified name ([`CellName::key`]).
    index: HashMap<String, usize>,
    /// A preview reads only this many rows, so only they are scanned for column names: the
    /// whole of a multi-gigabyte file is not read to show twenty rows.
    row_limit: Option<usize>,
}

/// A pull reader over the row elements of a file, one at a time. **Iterator** (GoF) over the
/// records, each handed over cell by cell.
struct XmlRecords {
    reader: quick_xml::Reader<BufReader<Input>>,
    buf: Vec<u8>,
    depth: usize,
}

impl XmlRecords {
    fn new(input: BufReader<Input>) -> Self {
        Self {
            reader: quick_xml::Reader::from_reader(input),
            buf: Vec::new(),
            depth: 0,
        }
    }

    /// Reads the next row element, handing each cell (its name and value, `None` when missing)
    /// to `on_cell`; `false` at the end of the file.
    ///
    /// Depth 1 is the root, 2 a row, 3 a cell; text below a cell is its value. Whitespace is
    /// kept: a value of spaces or a lone line break is a value. The indentation between elements
    /// is not, and is never read.
    fn next_record(
        &mut self,
        mut on_cell: impl FnMut(CellName, Option<String>),
    ) -> GgsResult<bool> {
        let mut cell: Option<(CellName, String)> = None;
        let mut in_record = false;
        loop {
            self.buf.clear();
            let event = self
                .reader
                .read_event_into(&mut self.buf)
                .map_err(xml_error)?;
            match event {
                Event::Start(start) => {
                    self.depth += 1;
                    match self.depth {
                        2 => in_record = true,
                        3 if in_record => {
                            let at = self.reader.buffer_position();
                            cell = Some((cell_name(&start, at)?, String::new()))
                        }
                        _ => {}
                    }
                }
                Event::Empty(start) => match self.depth + 1 {
                    2 => return Ok(true),
                    // A self-closed cell is a missing value.
                    3 if in_record => {
                        on_cell(cell_name(&start, self.reader.buffer_position())?, None)
                    }
                    _ => {}
                },
                Event::End(_) => {
                    if self.depth == 3
                        && let Some((name, value)) = cell.take()
                    {
                        on_cell(name, Some(value));
                    }
                    self.depth = self.depth.saturating_sub(1);
                    if self.depth == 1 && in_record {
                        return Ok(true);
                    }
                }
                Event::Text(text) if self.depth >= 3 => {
                    if let Some((_, value)) = cell.as_mut() {
                        value.push_str(&text.xml10_content().map_err(xml_error)?);
                    }
                }
                Event::CData(data) if self.depth >= 3 => {
                    if let Some((_, value)) = cell.as_mut() {
                        value.push_str(&data.decode().map_err(xml_error)?);
                    }
                }
                Event::GeneralRef(reference) if self.depth >= 3 => {
                    if let Some((_, value)) = cell.as_mut() {
                        value.push_str(&resolve_reference(&reference)?);
                    }
                }
                Event::Eof => return Ok(in_record),
                _ => {}
            }
        }
    }
}

fn xml_error(error: impl std::fmt::Display) -> gogosql_abstractions::GgsError {
    file_not_valid("Format_Xml", error)
}

/// Resolves a general reference: a character reference or one of the five predefined entities.
pub(crate) fn resolve_reference(reference: &quick_xml::events::BytesRef<'_>) -> GgsResult<String> {
    if let Some(c) = reference.resolve_char_ref().map_err(xml_error)? {
        return Ok(c.to_string());
    }
    let name = reference.decode().map_err(xml_error)?;
    Ok(match name.as_ref() {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        other => return Err(xml_error(format!("unknown entity '{other}'"))),
    }
    .to_string())
}

impl XmlSource {
    /// Reads the file once for its columns (first appearance across every row), then rewinds it
    /// for the rows: neither pass holds more than one row.
    fn load(&mut self, cancel: &CancellationToken) -> GgsResult<()> {
        if self.records.is_some() {
            return Ok(());
        }
        let input = self
            .input
            .take()
            .ok_or_else(|| not_supported("The file was already read."))?;
        let mut names: Vec<String> = Vec::new();
        let mut records = XmlRecords::new(BufReader::with_capacity(1 << 16, input));
        let index = &mut self.index;
        let mut scanned = 0usize;
        while self.row_limit.is_none_or(|limit| scanned < limit)
            && records.next_record(|cell, _| {
                if let std::collections::hash_map::Entry::Vacant(slot) = index.entry(cell.key) {
                    slot.insert(names.len());
                    names.push(cell.column);
                }
            })?
        {
            check(cancel)?;
            scanned += 1;
        }
        let mut input = records.reader.into_inner();
        input.seek(SeekFrom::Start(0)).map_err(io_error)?;
        self.schema = Some(DataSchema {
            // Keys spelled alike ignoring case, or blank, would collide in the target table: the
            // one naming rule of every reader applies. The index still maps the file's own key.
            columns: super::unique_names(names)
                .into_iter()
                .map(|name| DataColumn {
                    name,
                    kind: ValueKind::Text,
                    is_nullable: true,
                })
                .collect(),
        });
        self.records = Some(XmlRecords::new(input));
        Ok(())
    }
}

/// What names a cell: `key` tells cells apart (the qualified name, so `<a:x>` and `<b:x>` are two
/// columns), `column` is the name its column takes (the local name, made unique with the
/// others when the schema is built).
struct CellName {
    key: String,
    column: String,
}

/// The attribute carries the original name when sanitizing changed it. `at` is the byte the
/// element ends at, named when its bytes are not UTF-8.
fn cell_name(start: &quick_xml::events::BytesStart<'_>, at: u64) -> GgsResult<CellName> {
    for attribute in start.attributes() {
        let attribute = attribute.map_err(xml_error)?;
        if attribute.key.as_ref() == ORIGINAL_NAME_ATTRIBUTE.as_bytes() {
            let raw = decode(&attribute.value, TextAt::Byte(at))?;
            let name = quick_xml::escape::unescape(raw)
                .map_err(xml_error)?
                .into_owned();
            return Ok(CellName {
                key: name.clone(),
                column: name,
            });
        }
    }
    Ok(CellName {
        key: decode_owned(start.name().as_ref(), TextAt::Byte(at))?,
        column: decode_owned(start.local_name().as_ref(), TextAt::Byte(at))?,
    })
}

impl DataSource for XmlSource {
    fn read_schema(&mut self, cancel: &CancellationToken) -> GgsResult<DataSchema> {
        self.load(cancel)?;
        Ok(self.schema.clone().unwrap_or_default())
    }

    fn read_batch(
        &mut self,
        batch_size: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<DataRow>>> {
        self.load(cancel)?;
        let width = self.index.len();
        let index = &self.index;
        let records = self.records.as_mut().expect("loaded");
        let mut rows = Vec::new();
        loop {
            check(cancel)?;
            let mut row = vec![Value::Null; width];
            // A later cell of the same name wins.
            let more = records.next_record(|cell, value| {
                if let Some(&at) = index.get(&cell.key) {
                    row[at] = value.map_or(Value::Null, Value::Text);
                }
            })?;
            if !more {
                break;
            }
            rows.push(row);
            if rows.len() >= batch_size.max(1) {
                break;
            }
        }
        Ok(if rows.is_empty() { None } else { Some(rows) })
    }
}

/// Writes the document: declaration, root, a row element per row, a
/// child per column, two-space indentation, `<name />` for a missing value.
struct XmlSink {
    writer: BufWriter<Output>,
    indent: bool,
    root: String,
    row: String,
    names: Vec<String>,
    element_names: Vec<String>,
    /// Each column's ` name="…"` attribute, escaped once, when its element name differs.
    name_attributes: Vec<Option<String>>,
    rows_written: usize,
}

impl XmlSink {
    fn break_line(&self, out: &mut String, level: usize) {
        if self.indent {
            out.push_str(XML_NEW_LINE);
            for _ in 0..level {
                out.push_str("  ");
            }
        }
    }
}

impl DataSink for XmlSink {
    fn start(&mut self, schema: &DataSchema, _cancel: &CancellationToken) -> GgsResult<()> {
        self.names = schema.names();
        self.element_names = self.names.iter().map(|n| to_element_name(n)).collect();
        self.name_attributes = self
            .names
            .iter()
            .zip(&self.element_names)
            .map(|(name, element)| {
                (element != name).then(|| {
                    let mut attribute = format!(" {ORIGINAL_NAME_ATTRIBUTE}=\"");
                    xml_escape_attribute(&xml_sanitize(name), &mut attribute);
                    attribute.push('"');
                    attribute
                })
            })
            .collect();
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>");
        self.break_line(&mut out, 0);
        out.push('<');
        out.push_str(&self.root);
        self.writer.write_all(out.as_bytes()).map_err(io_error)
    }

    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        let mut out = String::new();
        for row in rows {
            check(cancel)?;
            if self.rows_written == 0 {
                out.push('>');
            }
            self.rows_written += 1;
            self.break_line(&mut out, 1);
            out.push('<');
            out.push_str(&self.row);
            if self.names.is_empty() {
                out.push_str(" />");
                continue;
            }
            out.push('>');
            for (i, element) in self.element_names.iter().enumerate() {
                self.break_line(&mut out, 2);
                out.push('<');
                out.push_str(element);
                if let Some(attribute) = &self.name_attributes[i] {
                    out.push_str(attribute);
                }
                // A missing value is written as an empty element, which reads back as null.
                match row.get(i) {
                    None | Some(Value::Null) => out.push_str(" />"),
                    Some(value) => {
                        out.push('>');
                        xml_escape_text(&xml_sanitize(&format_value(value)), &mut out);
                        out.push_str("</");
                        out.push_str(element);
                        out.push('>');
                    }
                }
            }
            self.break_line(&mut out, 1);
            out.push_str("</");
            out.push_str(&self.row);
            out.push('>');
        }
        self.writer.write_all(out.as_bytes()).map_err(io_error)
    }

    fn complete(&mut self, _cancel: &CancellationToken) -> GgsResult<()> {
        let mut out = String::new();
        if self.rows_written == 0 {
            out.push_str(" />");
        } else {
            self.break_line(&mut out, 0);
            out.push_str("</");
            out.push_str(&self.root);
            out.push('>');
        }
        self.writer.write_all(out.as_bytes()).map_err(io_error)?;
        self.writer.flush().map_err(io_error)
    }
}
