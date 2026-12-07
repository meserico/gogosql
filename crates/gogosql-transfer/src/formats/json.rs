//! JSON, written either as one array of objects or as one object per line.
//!
//! Values are streamed by a small writer rather than serialized through a model, because a result
//! set has no compile-time shape to bind to. Reading uses a small parser of its own: it keeps the
//! order of an object's properties and the exact spelling of a number, which a decimal needs.

use crate::format::*;
use crate::text::{NEW_LINE, format_double, format_value, parse_decimal};
use gogosql_abstractions::{
    CancellationToken, DataColumn, DataRow, DataSchema, FormatId, FormatOptions, FormatSetting,
    GgsResult, Value, ValueKind, base64_lite,
};
use std::io::{BufWriter, Read, Write};

pub const LAYOUT_SETTING: &str = "Layout";
pub const INDENT_SETTING: &str = "Indent";
pub const ARRAY_LAYOUT: &str = "array";
pub const LINES_LAYOUT: &str = "lines";

#[derive(Debug, Default, Clone, Copy)]
pub struct JsonDataFormat;

impl DataFormat for JsonDataFormat {
    fn id(&self) -> FormatId {
        FormatId("json".into())
    }
    fn display_name_key(&self) -> &'static str {
        "Format_Json"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &[".json", ".ndjson", ".jsonl"]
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
                LAYOUT_SETTING,
                "Format_JsonLayout",
                ARRAY_LAYOUT,
                &[ARRAY_LAYOUT, LINES_LAYOUT],
            )
            .hint("Format_JsonLayout_Hint"),
            FormatSetting::flag(INDENT_SETTING, "Format_Indent", true),
        ])
    }
    fn open_source(
        &self,
        input: Input,
        _options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSource>> {
        Ok(Box::new(JsonSource {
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
        Ok(Box::new(JsonSink::new(output, options)))
    }
}

// ---- reading -------------------------------------------------------------------------------------

/// A parsed JSON value; numbers keep their spelling.
#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

struct Parser<'a> {
    text: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text: text.as_bytes(),
            pos: 0,
        }
    }

    fn error(&self, what: &str) -> String {
        format!("The JSON is not valid at position {}: {what}.", self.pos)
    }

    fn skip_ws(&mut self) {
        while self.pos < self.text.len()
            && matches!(self.text[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.get(self.pos).copied()
    }

    /// Parses exactly one document, refusing anything after it.
    fn document(mut self) -> Result<Json, String> {
        let value = self.value(0)?;
        self.skip_ws();
        if self.pos != self.text.len() {
            return Err(self.error("unexpected text after the document"));
        }
        Ok(value)
    }

    fn value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > 512 {
            return Err(self.error("too deeply nested"));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => {
                self.pos += 1;
                let mut members = Vec::new();
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(Json::Object(members));
                }
                loop {
                    self.skip_ws();
                    if self.peek() != Some(b'"') {
                        return Err(self.error("a property name was expected"));
                    }
                    let name = self.string()?;
                    self.skip_ws();
                    if self.peek() != Some(b':') {
                        return Err(self.error("':' was expected"));
                    }
                    self.pos += 1;
                    let value = self.value(depth + 1)?;
                    members.push((name, value));
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(Json::Object(members));
                        }
                        _ => return Err(self.error("',' or '}' was expected")),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                let mut items = Vec::new();
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(Json::Array(items));
                        }
                        _ => return Err(self.error("',' or ']' was expected")),
                    }
                }
            }
            Some(b'"') => Ok(Json::String(self.string()?)),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'n') => self.literal("null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(self.error("a value was expected")),
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Result<Json, String> {
        if self.text[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(self.error("a value was expected"))
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits = |p: &mut Self| {
            let s = p.pos;
            while matches!(p.peek(), Some(b'0'..=b'9')) {
                p.pos += 1;
            }
            p.pos > s
        };
        if !digits(self) {
            return Err(self.error("a digit was expected"));
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !digits(self) {
                return Err(self.error("a digit was expected"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !digits(self) {
                return Err(self.error("a digit was expected"));
            }
        }
        Ok(Json::Number(
            String::from_utf8_lossy(&self.text[start..self.pos]).into_owned(),
        ))
    }

    fn string(&mut self) -> Result<String, String> {
        self.pos += 1; // opening quote
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(b) = self.peek() else {
                return Err(self.error("the string is not closed"));
            };
            self.pos += 1;
            match b {
                b'"' => break,
                b'\\' => {
                    let Some(e) = self.peek() else {
                        return Err(self.error("the string is not closed"));
                    };
                    self.pos += 1;
                    match e {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let mut code = self.hex4()?;
                            if (0xD800..0xDC00).contains(&code)
                                && self.text[self.pos..].starts_with(b"\\u")
                            {
                                let before = self.pos;
                                self.pos += 2;
                                let low = self.hex4()?;
                                if (0xDC00..0xE000).contains(&low) {
                                    code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                } else {
                                    // A lone high surrogate: the next escape is its own character.
                                    self.pos = before;
                                }
                            }
                            let c = char::from_u32(code).unwrap_or('\u{FFFD}');
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return Err(self.error("an unknown escape")),
                    }
                }
                b if b < 0x20 => return Err(self.error("a control character inside a string")),
                b => out.push(b),
            }
        }
        String::from_utf8(out).map_err(|_| self.error("the text is not UTF-8"))
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let slice = self
            .text
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| self.error("four hex digits were expected"))?;
        let text =
            std::str::from_utf8(slice).map_err(|_| self.error("four hex digits were expected"))?;
        let value = u32::from_str_radix(text, 16)
            .map_err(|_| self.error("four hex digits were expected"))?;
        self.pos += 4;
        Ok(value)
    }
}

type Record = Vec<(String, Json)>;

fn to_record(value: Json) -> Record {
    match value {
        // A later duplicate property wins, as it does in a dictionary.
        Json::Object(members) => {
            let mut record: Record = Vec::with_capacity(members.len());
            for (k, v) in members {
                if let Some(slot) = record.iter_mut().find(|(name, _)| *name == k) {
                    slot.1 = v;
                } else {
                    record.push((k, v));
                }
            }
            record
        }
        _ => Vec::new(),
    }
}

fn to_value(value: &Json) -> Value {
    match value {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        // A decimal before a double: 0.1 read as a double is 0.1000000000000000055…, which a
        // money column would store as a different amount from the one in the file.
        Json::Number(n) => {
            if let Ok(i) = n.parse::<i64>() {
                Value::Int(i)
            } else if let Some(d) = parse_decimal(n) {
                Value::Decimal(d)
            } else {
                n.parse::<f64>()
                    .map(Value::Float)
                    .unwrap_or_else(|_| Value::Text(n.clone()))
            }
        }
        Json::String(s) => Value::Text(s.clone()),
        other => Value::Text(raw_text(other)),
    }
}

/// The compact text of a nested array or object, kept as text in its cell.
fn raw_text(value: &Json) -> String {
    let mut out = String::new();
    write_raw(value, &mut out);
    out
}

fn write_raw(value: &Json, out: &mut String) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Number(n) => out.push_str(n),
        Json::String(s) => escape_string(s, out),
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_raw(item, out);
            }
            out.push(']');
        }
        Json::Object(members) => {
            out.push('{');
            for (i, (k, v)) in members.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                escape_string(k, out);
                out.push(':');
                write_raw(v, out);
            }
            out.push('}');
        }
    }
}

struct JsonSource {
    input: Option<Input>,
    records: Option<std::vec::IntoIter<Record>>,
    schema: Option<DataSchema>,
}

impl JsonSource {
    fn load(&mut self) -> GgsResult<()> {
        if self.records.is_some() {
            return Ok(());
        }
        let mut input = self
            .input
            .take()
            .ok_or_else(|| invalid_operation("The file was already read."))?;
        let mut bytes = Vec::new();
        input.read_to_end(&mut bytes).map_err(io_error)?;
        let text = String::from_utf8_lossy(&bytes);
        let text = text.trim_start_matches('\u{FEFF}').trim();
        let records = parse_records(text).map_err(invalid_operation)?;

        // The column order follows first appearance across every record: a later object may
        // introduce a property the first one omitted, and dropping it would lose data.
        let mut names: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for record in &records {
            for (key, _) in record {
                if seen.insert(key.clone()) {
                    names.push(key.clone());
                }
            }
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

/// Reads every record. The layout is detected rather than asked for: the file already says which
/// it is, and making the user pick correctly would only be a way to get it wrong.
fn parse_records(text: &str) -> Result<Vec<Record>, String> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    if text.starts_with('[') {
        return match Parser::new(text).document()? {
            Json::Array(items) => Ok(items.into_iter().map(to_record).collect()),
            _ => Err("The JSON document is not an array.".into()),
        };
    }
    // A single object spread over several lines is one record, not a file of broken lines. Only
    // when the whole text is not one document is it read one object per line.
    if let Ok(single @ Json::Object(_)) = Parser::new(text).document() {
        return Ok(vec![to_record(single)]);
    }
    let mut records = Vec::new();
    for line in text.split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        records.push(to_record(Parser::new(trimmed).document()?));
    }
    Ok(records)
}

impl DataSource for JsonSource {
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
                            .find(|(k, _)| *k == c.name)
                            .map(|(_, v)| to_value(v))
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

// ---- writing -------------------------------------------------------------------------------------

/// Escapes a JSON string. Only what JSON requires is escaped: the rest of Unicode is written as
/// it is, which every reader accepts and a person can read.
pub(crate) fn escape_string(value: &str, out: &mut String) {
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A value's JSON spelling.
pub(crate) fn json_value(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Int(i) => out.push_str(&i.to_string()),
        Value::UInt(u) => out.push_str(&u.to_string()),
        // JSON has no NaN or infinity; they are written as the text every JSON library uses.
        Value::Float(f) if f.is_finite() => out.push_str(&format_double(*f)),
        Value::Float(f) => escape_string(&format_double(*f), out),
        // The plain spelling: ".5", "5." or "+5" are not JSON numbers.
        Value::Decimal(d) => match parse_decimal(d) {
            Some(plain) => out.push_str(&plain),
            None => escape_string(d, out),
        },
        Value::Bytes(b) => escape_string(&base64_lite::encode(b), out),
        other => escape_string(&format_value(other), out),
    }
}

struct JsonSink {
    writer: BufWriter<Output>,
    as_lines: bool,
    indented: bool,
    columns: Vec<String>,
    rows_written: usize,
}

impl JsonSink {
    fn new(output: Output, options: &FormatOptions) -> Self {
        let as_lines = options.text(LAYOUT_SETTING, ARRAY_LAYOUT) == LINES_LAYOUT;
        Self {
            writer: BufWriter::with_capacity(1 << 16, output),
            as_lines,
            // Indentation makes no sense for one object per line, which exists precisely to be
            // read a line at a time.
            indented: !as_lines && option_flag(options, INDENT_SETTING, true),
            columns: Vec::new(),
            rows_written: 0,
        }
    }

    fn object(&self, row: &DataRow) -> String {
        let mut out = String::new();
        let (open_indent, member_indent) = if self.indented {
            (NEW_LINE.to_string() + "  ", "    ")
        } else {
            (String::new(), "")
        };
        if self.indented {
            out.push_str(&open_indent);
        }
        out.push('{');
        for (i, name) in self.columns.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            if self.indented {
                out.push_str(NEW_LINE);
                out.push_str(member_indent);
            }
            escape_string(name, &mut out);
            out.push(':');
            if self.indented {
                out.push(' ');
            }
            json_value(row.get(i).unwrap_or(&Value::Null), &mut out);
        }
        if self.indented && !self.columns.is_empty() {
            out.push_str(NEW_LINE);
            out.push_str("  ");
        }
        out.push('}');
        out
    }
}

impl DataSink for JsonSink {
    fn start(&mut self, schema: &DataSchema, _cancel: &CancellationToken) -> GgsResult<()> {
        self.columns = schema.names();
        if !self.as_lines {
            self.writer.write_all(b"[").map_err(io_error)?;
        }
        Ok(())
    }

    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        for row in rows {
            check(cancel)?;
            let mut text = String::new();
            if !self.as_lines && self.rows_written > 0 {
                text.push(',');
            }
            text.push_str(&self.object(row));
            if self.as_lines {
                text.push('\n');
            }
            self.writer.write_all(text.as_bytes()).map_err(io_error)?;
            self.rows_written += 1;
        }
        Ok(())
    }

    fn complete(&mut self, _cancel: &CancellationToken) -> GgsResult<()> {
        if !self.as_lines {
            if self.indented && self.rows_written > 0 {
                self.writer
                    .write_all(NEW_LINE.as_bytes())
                    .map_err(io_error)?;
            }
            self.writer.write_all(b"]").map_err(io_error)?;
        }
        self.writer.flush().map_err(io_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_keep_their_spelling() {
        let records =
            parse_records("[{\"a\": 0.1, \"b\": 12, \"c\": 1e400, \"d\": [1,2]}]").unwrap();
        let values: Vec<Value> = records[0].iter().map(|(_, v)| to_value(v)).collect();
        assert_eq!(values[0], Value::Decimal("0.1".into()));
        assert_eq!(values[1], Value::Int(12));
        assert_eq!(values[2], Value::Float(f64::INFINITY));
        assert_eq!(values[3], Value::Text("[1,2]".into()));
    }

    #[test]
    fn lines_and_single_objects_are_detected() {
        assert_eq!(parse_records("{\"a\":1}\n{\"a\":2}\n").unwrap().len(), 2);
        assert_eq!(parse_records("{\n  \"a\": 1\n}").unwrap().len(), 1);
        assert!(parse_records("{\"a\":").is_err());
    }

    #[test]
    fn lone_high_surrogate_keeps_the_next_escape() {
        let records = parse_records("[{\"s\": \"\\ud83d\\u0041\"}]").unwrap();
        assert_eq!(to_value(&records[0][0].1), Value::Text("\u{FFFD}A".into()));
    }

    #[test]
    fn decimals_are_written_as_json_numbers() {
        for (d, want) in [(".5", "0.5"), ("5.", "5"), ("+5", "5")] {
            let mut out = String::new();
            json_value(&Value::Decimal(d.into()), &mut out);
            assert_eq!(out, want);
        }
    }

    #[test]
    fn strings_unescape() {
        let records = parse_records("[{\"s\": \"a\\\"b\\u00e9\\ud83d\\ude00\\n\"}]").unwrap();
        assert_eq!(
            to_value(&records[0][0].1),
            Value::Text("a\"b\u{e9}\u{1F600}\n".into())
        );
    }
}
