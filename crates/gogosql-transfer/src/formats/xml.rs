//! XML, one element per row and one child element per column.
//!
//! A column name is not always a legal XML element name — `order total` and `2024` both are not —
//! so the element name is sanitized and the original is kept in a `name` attribute whenever the
//! two differ. Reading restores the original, so a file survives the round trip with its column
//! names intact instead of silently acquiring underscores.

use crate::format::*;
use crate::text::{
    format_value, to_element_name, xml_escape_attribute, xml_escape_text, xml_sanitize,
};
use gogosql_abstractions::{
    CancellationToken, DataColumn, DataRow, DataSchema, FormatId, FormatOptions, FormatSetting,
    GgsResult, Value, ValueKind,
};
use quick_xml::events::Event;
use std::io::{BufReader, BufWriter, Write};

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
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSource>> {
        Ok(Box::new(XmlSource {
            input: Some(input),
            records: None,
            schema: None,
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
                return Err(invalid_operation(format!(
                    "'{name}' is not a valid XML element name."
                )));
            }
        }
        Ok(Box::new(XmlSink {
            writer: BufWriter::with_capacity(1 << 16, output),
            indent: option_flag(options, INDENT_SETTING, true),
            root,
            row,
            names: Vec::new(),
            element_names: Vec::new(),
            rows_written: 0,
        }))
    }
}

type Record = Vec<(String, Option<String>)>;

struct XmlSource {
    input: Option<Input>,
    records: Option<std::vec::IntoIter<Record>>,
    schema: Option<DataSchema>,
}

fn xml_error(error: impl std::fmt::Display) -> gogosql_abstractions::GgsError {
    invalid_operation(format!("The XML is not valid: {error}"))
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
    fn load(&mut self) -> GgsResult<()> {
        if self.records.is_some() {
            return Ok(());
        }
        let input = self
            .input
            .take()
            .ok_or_else(|| invalid_operation("The file was already read."))?;
        let mut reader = quick_xml::Reader::from_reader(BufReader::new(input));
        let mut buf = Vec::new();
        let mut records: Vec<Record> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();

        // Depth 1 is the root, 2 a row, 3 a cell; text below a cell is its value. Whitespace is
        // kept: a value of spaces or a lone line break is a value. The indentation between
        // elements is not, and is never read.
        let mut depth = 0usize;
        let mut cell: Option<(String, String)> = None;
        loop {
            let event = reader.read_event_into(&mut buf).map_err(xml_error)?;
            match event {
                Event::Start(start) => {
                    depth += 1;
                    match depth {
                        2 => records.push(Vec::new()),
                        3 => {
                            let name = cell_name(&start)?;
                            cell = Some((name, String::new()));
                        }
                        _ => {}
                    }
                }
                Event::Empty(start) => match depth + 1 {
                    2 => records.push(Vec::new()),
                    // A self-closed cell is a missing value.
                    3 => {
                        let name = cell_name(&start)?;
                        add_cell(records.last_mut(), &mut names, &mut seen, name, None);
                    }
                    _ => {}
                },
                Event::End(_) => {
                    if depth == 3
                        && let Some((name, value)) = cell.take()
                    {
                        add_cell(records.last_mut(), &mut names, &mut seen, name, Some(value));
                    }
                    depth = depth.saturating_sub(1);
                }
                Event::Text(text) if depth >= 3 => {
                    if let Some((_, value)) = cell.as_mut() {
                        value.push_str(&text.xml10_content().map_err(xml_error)?);
                    }
                }
                Event::CData(data) if depth >= 3 => {
                    if let Some((_, value)) = cell.as_mut() {
                        value.push_str(&data.decode().map_err(xml_error)?);
                    }
                }
                Event::GeneralRef(reference) if depth >= 3 => {
                    if let Some((_, value)) = cell.as_mut() {
                        value.push_str(&resolve_reference(&reference)?);
                    }
                }
                Event::Eof => break,
                _ => {}
            }
            buf.clear();
        }

        self.schema = Some(DataSchema {
            columns: names
                .into_iter()
                .map(|name| DataColumn {
                    name,
                    kind: ValueKind::Text,
                    is_nullable: true,
                })
                .collect(),
        });
        self.records = Some(records.into_iter());
        Ok(())
    }
}

/// The attribute carries the original name when sanitizing changed it.
fn cell_name(start: &quick_xml::events::BytesStart<'_>) -> GgsResult<String> {
    for attribute in start.attributes() {
        let attribute = attribute.map_err(xml_error)?;
        if attribute.key.as_ref() == ORIGINAL_NAME_ATTRIBUTE.as_bytes() {
            return Ok(
                quick_xml::escape::unescape(&String::from_utf8_lossy(&attribute.value))
                    .map_err(xml_error)?
                    .into_owned(),
            );
        }
    }
    Ok(String::from_utf8_lossy(start.local_name().as_ref()).into_owned())
}

fn add_cell(
    record: Option<&mut Record>,
    names: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
    name: String,
    value: Option<String>,
) {
    let Some(record) = record else {
        return;
    };
    if seen.insert(name.clone()) {
        names.push(name.clone());
    }
    if let Some(slot) = record.iter_mut().find(|(n, _)| *n == name) {
        slot.1 = value;
    } else {
        record.push((name, value));
    }
}

impl DataSource for XmlSource {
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
        let schema = self.schema.clone().unwrap_or_default();
        let records = self.records.as_mut().expect("loaded");
        let mut rows = Vec::new();
        for record in records.by_ref() {
            check(cancel)?;
            rows.push(
                schema
                    .columns
                    .iter()
                    .map(|c| {
                        record
                            .iter()
                            .find(|(n, _)| *n == c.name)
                            .and_then(|(_, v)| v.clone())
                            .map(Value::Text)
                            .unwrap_or(Value::Null)
                    })
                    .collect(),
            );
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
    rows_written: usize,
}

impl XmlSink {
    fn break_line(&self, out: &mut String, level: usize) {
        if self.indent {
            out.push_str(XML_NEW_LINE);
            out.push_str(&"  ".repeat(level));
        }
    }
}

impl DataSink for XmlSink {
    fn start(&mut self, schema: &DataSchema, _cancel: &CancellationToken) -> GgsResult<()> {
        self.names = schema.names();
        self.element_names = self.names.iter().map(|n| to_element_name(n)).collect();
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
                if *element != self.names[i] {
                    out.push(' ');
                    out.push_str(ORIGINAL_NAME_ATTRIBUTE);
                    out.push_str("=\"");
                    xml_escape_attribute(&xml_sanitize(&self.names[i]), &mut out);
                    out.push('"');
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
