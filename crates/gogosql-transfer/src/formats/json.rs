//! JSON, written either as one array of objects or as one object per line.
//!
//! Values are streamed by a small writer rather than serialized through a model, because a result
//! set has no compile-time shape to bind to. Reading uses a small parser of its own: it keeps the
//! order of an object's properties and the exact spelling of a number, which a decimal needs.

use crate::encoding::{TextAt, decode};
use crate::format::*;
use crate::text::{NEW_LINE, format_double, format_value, parse_exact_decimal};
use gogosql_abstractions::{
    CancellationToken, DataColumn, DataRow, DataSchema, FormatId, FormatOptions, FormatSetting,
    GgsError, GgsResult, Value, ValueKind, base64_lite,
};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, BufWriter, Seek, SeekFrom, Write};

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
        context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSource>> {
        Ok(Box::new(JsonSource {
            input: Some(input),
            records: None,
            schema: None,
            index: HashMap::new(),
            row_limit: context.row_limit,
            records_read: 0,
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
                                    self.pos = before;
                                }
                            }
                            // A surrogate left alone names no character: refused, as every other
                            // text that is not valid Unicode is, never replaced silently.
                            let Some(c) = char::from_u32(code) else {
                                return Err(self.error(&format!(
                                    "the escape \\u{code:04x} is a lone surrogate"
                                )));
                            };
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

fn to_value(value: &Json) -> Value {
    match value {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        // A decimal before a double: 0.1 read as a double is 0.1000000000000000055…, which a
        // money column would store as a different amount from the one in the file.
        Json::Number(n) => {
            if let Ok(i) = n.parse::<i64>() {
                Value::Int(i)
            } else if let Some(d) = parse_exact_decimal(n) {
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

/// Hands a JSON file over one record at a time, without ever holding the whole file: either the
/// elements of a top-level array, or a sequence of top-level values (one object per line, or a
/// single object spread over several lines). The layout is detected rather than asked for: the
/// file already says which it is. **Iterator** (GoF) over the file's records.
/// The most bytes one record may take: 256 MiB, as one row of a sheet may expand to.
const MAX_RECORD_BYTES: usize = 1 << 28;

struct RecordScanner<R> {
    reader: R,
    /// `None` until the first byte was looked at.
    in_array: Option<bool>,
    /// Whether an array element was read, so the next one must follow a comma.
    after_element: bool,
    done: bool,
    /// Bytes consumed, for error positions.
    offset: u64,
    /// The bytes of the current record, kept between records so none allocates.
    value: Vec<u8>,
    /// Records read so far, to name one that is too large.
    records: u64,
    /// The most bytes one record may take: [`MAX_RECORD_BYTES`].
    limit: usize,
}

impl<R: BufRead> RecordScanner<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            in_array: None,
            after_element: false,
            done: false,
            offset: 0,
            value: Vec::new(),
            records: 0,
            limit: MAX_RECORD_BYTES,
        }
    }

    fn error(&self, what: &str) -> GgsError {
        file_not_valid(
            "Format_Json",
            format!("The JSON is not valid at position {}: {what}.", self.offset),
        )
    }

    /// Appends a byte of the current record, refusing a record past [`MAX_RECORD_BYTES`]: one
    /// record is held whole (its bytes, then its parsed tree), so a file that is one huge object
    /// must stop with an error rather than exhaust the memory.
    fn keep(&mut self, byte: u8) -> GgsResult<()> {
        if self.value.len() >= self.limit {
            return Err(TransferError::JsonRecordTooLarge {
                record: self.records + 1,
                max: self.limit,
            }
            .into());
        }
        self.value.push(byte);
        Ok(())
    }

    fn peek(&mut self) -> GgsResult<Option<u8>> {
        let buffer = self.reader.fill_buf().map_err(io_error)?;
        Ok(buffer.first().copied())
    }

    fn bump(&mut self) {
        self.reader.consume(1);
        self.offset += 1;
    }

    /// The next byte, consumed; an error at the end of the file.
    fn take(&mut self) -> GgsResult<u8> {
        let byte = self
            .peek()?
            .ok_or_else(|| self.error("the text ends too early"))?;
        self.bump();
        Ok(byte)
    }

    fn skip_ws(&mut self) -> GgsResult<Option<u8>> {
        while let Some(b) = self.peek()? {
            if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                return Ok(Some(b));
            }
            self.bump();
        }
        Ok(None)
    }

    /// The next record, `None` at the end of the file. Its bytes are decoded by the importers'
    /// one strict UTF-8 rule: a Latin-1 file fails with a coded error naming the record.
    fn next_record(&mut self) -> GgsResult<Option<Json>> {
        let Some(start) = self.next_value()? else {
            return Ok(None);
        };
        self.records += 1;
        let text = decode(&self.value, TextAt::Byte(start))?;
        Parser::new(text).document().map(Some).map_err(|e| {
            file_not_valid(
                "Format_Json",
                format!("{e} (in the record starting at byte {start})"),
            )
        })
    }

    /// Copies the next record's bytes into `self.value` and returns the byte it starts at;
    /// `None` at the end of the file.
    fn next_value(&mut self) -> GgsResult<Option<u64>> {
        if self.done {
            return Ok(None);
        }
        if self.in_array.is_none() {
            // A byte order mark says UTF-8, which is what is read anyway.
            if self
                .reader
                .fill_buf()
                .map_err(io_error)?
                .starts_with(&[0xEF, 0xBB, 0xBF])
            {
                self.reader.consume(3);
                self.offset += 3;
            }
            let array = self.skip_ws()? == Some(b'[');
            if array {
                self.bump();
            }
            self.in_array = Some(array);
        }
        let next = self.skip_ws()?;
        if self.in_array == Some(true) {
            match next {
                Some(b']') => {
                    self.bump();
                    self.done = true;
                    if self.skip_ws()?.is_some() {
                        return Err(self.error("unexpected text after the document"));
                    }
                    return Ok(None);
                }
                Some(b',') if self.after_element => {
                    self.bump();
                    self.skip_ws()?;
                }
                None => return Err(self.error("the array is not closed")),
                Some(_) if self.after_element => {
                    return Err(self.error("a comma or the end of the array was expected"));
                }
                Some(_) => {}
            }
        } else if next.is_none() {
            self.done = true;
            return Ok(None);
        }
        let start = self.offset;
        self.read_value()?;
        self.after_element = true;
        Ok(Some(start))
    }

    /// Copies the bytes of one value into `self.value`, following strings and nesting only as
    /// far as needed to find where it ends; [`Parser`] then reads it.
    fn read_value(&mut self) -> GgsResult<()> {
        self.value.clear();
        let first = self.take()?;
        self.keep(first)?;
        match first {
            b'{' | b'[' => {
                let mut depth = 1usize;
                let mut in_string = false;
                while depth > 0 {
                    let b = self.take()?;
                    self.keep(b)?;
                    if in_string {
                        match b {
                            b'\\' => {
                                let escaped = self.take()?;
                                self.keep(escaped)?;
                            }
                            b'"' => in_string = false,
                            _ => {}
                        }
                    } else {
                        match b {
                            b'"' => in_string = true,
                            b'{' | b'[' => depth += 1,
                            b'}' | b']' => depth -= 1,
                            _ => {}
                        }
                    }
                }
            }
            b'"' => loop {
                let b = self.take()?;
                self.keep(b)?;
                match b {
                    b'\\' => {
                        let escaped = self.take()?;
                        self.keep(escaped)?;
                    }
                    b'"' => break,
                    _ => {}
                }
            },
            _ => {
                while let Some(b) = self.peek()? {
                    if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b',' | b']' | b'}') {
                        break;
                    }
                    self.keep(b)?;
                    self.bump();
                }
            }
        }
        Ok(())
    }
}

struct JsonSource {
    input: Option<Input>,
    records: Option<RecordScanner<BufReader<Input>>>,
    schema: Option<DataSchema>,
    /// Each column's position, by property name.
    index: HashMap<String, usize>,
    /// A preview reads only this many rows, so only they are scanned for column names: the
    /// whole of a multi-gigabyte file is not read to show twenty rows.
    row_limit: Option<usize>,
    /// Records handed out so far, to name one in an error.
    records_read: u64,
}

/// The members of a record: every record is an object of named values. An array or a lone value
/// has no names to map onto columns, and reading it as an empty row would lose it silently.
fn members_of(record: Json, number: u64) -> GgsResult<Vec<(String, Json)>> {
    match record {
        Json::Object(members) => Ok(members),
        _ => Err(TransferError::JsonRecordNotObject(number).into()),
    }
}

impl JsonSource {
    /// Reads the file once for its columns, then rewinds it for the rows: neither pass holds
    /// more than one record.
    fn load(&mut self, cancel: &CancellationToken) -> GgsResult<()> {
        if self.records.is_some() {
            return Ok(());
        }
        let input = self
            .input
            .take()
            .ok_or_else(|| not_supported("The file was already read."))?;
        let mut reader = BufReader::with_capacity(1 << 16, input);

        // The column order follows first appearance across every record: a later object may
        // introduce a property the first one omitted, and dropping it would lose data.
        let mut names: Vec<String> = Vec::new();
        let mut scanner = RecordScanner::new(&mut reader);
        let mut scanned = 0usize;
        while self.row_limit.is_none_or(|limit| scanned < limit)
            && let Some(record) = scanner.next_record()?
        {
            check(cancel)?;
            scanned += 1;
            for (key, _) in members_of(record, scanned as u64)? {
                if !self.index.contains_key(&key) {
                    self.index.insert(key.clone(), names.len());
                    names.push(key);
                }
            }
        }
        reader.seek(SeekFrom::Start(0)).map_err(io_error)?;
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
        self.records = Some(RecordScanner::new(reader));
        Ok(())
    }
}

impl DataSource for JsonSource {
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
        let records = self.records.as_mut().expect("loaded");
        let mut rows = Vec::new();
        while let Some(record) = records.next_record()? {
            check(cancel)?;
            self.records_read += 1;
            let mut row = vec![Value::Null; width];
            // A later duplicate property wins, as it does in a dictionary.
            for (key, value) in &members_of(record, self.records_read)? {
                if let Some(&at) = self.index.get(key) {
                    row[at] = to_value(value);
                }
            }
            rows.push(row);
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
        Value::Int(i) => {
            use std::fmt::Write as _;
            let _ = write!(out, "{i}");
        }
        Value::UInt(u) => {
            use std::fmt::Write as _;
            let _ = write!(out, "{u}");
        }
        // JSON has no NaN or infinity; they are written as the text every JSON library uses.
        Value::Float(f) if f.is_finite() => out.push_str(&format_double(*f)),
        Value::Float(f) => escape_string(&format_double(*f), out),
        // The plain spelling: ".5", "5." or "+5" are not JSON numbers.
        Value::Decimal(d) => match parse_exact_decimal(d) {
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
    buffer: String,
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
            buffer: String::new(),
        }
    }

    /// Appends one row's object to `out`.
    fn object(&self, row: &DataRow, out: &mut String) {
        if self.indented {
            out.push_str(NEW_LINE);
            out.push_str("  ");
        }
        out.push('{');
        for (i, name) in self.columns.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            if self.indented {
                out.push_str(NEW_LINE);
                out.push_str("    ");
            }
            escape_string(name, out);
            out.push(':');
            if self.indented {
                out.push(' ');
            }
            json_value(row.get(i).unwrap_or(&Value::Null), out);
        }
        if self.indented && !self.columns.is_empty() {
            out.push_str(NEW_LINE);
            out.push_str("  ");
        }
        out.push('}');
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
        // One buffer for the batch, reused row after row.
        let mut text = std::mem::take(&mut self.buffer);
        for row in rows {
            check(cancel)?;
            text.clear();
            if !self.as_lines && self.rows_written > 0 {
                text.push(',');
            }
            self.object(row, &mut text);
            if self.as_lines {
                text.push('\n');
            }
            self.writer.write_all(text.as_bytes()).map_err(io_error)?;
            self.rows_written += 1;
        }
        self.buffer = text;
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

    /// Every record of `text`, each as its properties.
    fn parse_records(text: &str) -> Result<Vec<Vec<(String, Json)>>, String> {
        let mut scanner = RecordScanner::new(text.as_bytes());
        let mut out = Vec::new();
        while let Some(record) = scanner.next_record().map_err(|e| e.to_string())? {
            out.push(match record {
                Json::Object(members) => members,
                _ => Vec::new(),
            });
        }
        Ok(out)
    }

    #[test]
    fn a_record_that_is_not_an_object_is_refused_by_number() {
        for text in [r#"[[1, "a"], [2, "b"]]"#, r#"[{"a": 1}, 5]"#] {
            let mut source = JsonDataFormat
                .open_source(
                    Box::new(std::io::Cursor::new(text.as_bytes().to_vec())),
                    &JsonDataFormat.create_options(),
                    &TransferContext::none(),
                )
                .unwrap();
            let error = source.read_schema(&CancellationToken::new()).unwrap_err();
            match error {
                gogosql_abstractions::GgsError::Detailed(d) => {
                    assert_eq!(d.code.as_deref(), Some("GGS-TRF-0034"));
                    assert_eq!(d.message_key, "Error_JsonRecordNotObject");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn latin1_text_is_refused_with_a_code() {
        let mut scanner = RecordScanner::new(&b"[{\"a\": 1}, {\"city\": \"citt\xe0\"}]"[..]);
        assert!(scanner.next_record().unwrap().is_some());
        let error = scanner.next_record().unwrap_err();
        assert!(
            matches!(&error, gogosql_abstractions::GgsError::Detailed(d) if d.code.as_deref() == Some("GGS-TRF-0003"))
        );
    }

    #[test]
    fn records_are_read_one_at_a_time_whatever_the_layout() {
        assert_eq!(parse_records("\u{FEFF} [ ] ").unwrap().len(), 0);
        assert_eq!(parse_records("").unwrap().len(), 0);
        assert_eq!(
            parse_records("[{\"a\":\"x]}\\\"\"}, {\"b\":[1,{\"c\":2}]}]")
                .unwrap()
                .len(),
            2
        );
        assert!(parse_records("[{\"a\":1} {\"a\":2}]").is_err());
        assert!(parse_records("[{\"a\":1}").is_err());
        assert!(parse_records("[{\"a\":1}] x").is_err());
    }

    #[test]
    fn columns_follow_first_appearance_and_later_duplicates_win() {
        let text = "{\"a\":1,\"a\":2}\n{\"b\":3}\n";
        let mut source = JsonDataFormat
            .open_source(
                Box::new(std::io::Cursor::new(text.as_bytes().to_vec())),
                &JsonDataFormat.create_options(),
                &TransferContext::none(),
            )
            .unwrap();
        let cancel = CancellationToken::new();
        assert_eq!(source.read_schema(&cancel).unwrap().names(), ["a", "b"]);
        let rows = source.read_batch(10, &cancel).unwrap().unwrap();
        assert_eq!(
            rows,
            vec![
                vec![Value::Int(2), Value::Null],
                vec![Value::Null, Value::Int(3)]
            ]
        );
        assert!(source.read_batch(10, &cancel).unwrap().is_none());
    }

    #[test]
    fn numbers_keep_their_spelling() {
        let records =
            parse_records("[{\"a\": 0.1, \"b\": 12, \"c\": 1e400, \"d\": [1,2]}]").unwrap();
        let values: Vec<Value> = records[0].iter().map(|(_, v)| to_value(v)).collect();
        assert_eq!(values[0], Value::Decimal("0.1".into()));
        assert_eq!(values[1], Value::Int(12));
        // Exact, never through a double (which made it infinity).
        assert_eq!(values[2], Value::Decimal(format!("1{}", "0".repeat(400))));
        assert_eq!(values[3], Value::Text("[1,2]".into()));
    }

    #[test]
    fn lines_and_single_objects_are_detected() {
        assert_eq!(parse_records("{\"a\":1}\n{\"a\":2}\n").unwrap().len(), 2);
        assert_eq!(parse_records("{\n  \"a\": 1\n}").unwrap().len(), 1);
        assert!(parse_records("{\"a\":").is_err());
    }

    #[test]
    fn lone_surrogates_are_refused() {
        let error = parse_records("[{\"s\": \"\\ud83d\\u0041\"}]").unwrap_err();
        assert!(error.contains("\\ud83d"), "{error}");
        assert!(parse_records("[{\"s\": \"\\udc00\"}]").is_err());
        let pair = parse_records("[{\"s\": \"\\ud83d\\ude00\"}]").unwrap();
        assert_eq!(to_value(&pair[0][0].1), Value::Text("\u{1F600}".into()));
    }

    #[test]
    fn numbers_past_29_digits_stay_exact() {
        let records = parse_records("[{\"n\": 12345678901234567890123456789012345678}]").unwrap();
        assert_eq!(
            to_value(&records[0][0].1),
            Value::Decimal("12345678901234567890123456789012345678".into())
        );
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

    #[test]
    fn a_record_past_the_size_limit_is_refused() {
        let text = br#"[{"a":1},{"a":"a long value"}]"#;
        let mut scanner = RecordScanner::new(&text[..]);
        scanner.limit = 12;
        assert!(scanner.next_record().unwrap().is_some());
        let error = scanner.next_record().unwrap_err();
        assert!(format!("{error:?}").contains("GGS-TRF-0040"), "{error:?}");
    }

    #[test]
    fn keys_spelled_alike_become_distinct_columns() {
        let json = r#"[{"Id":1,"id":2,"":3}]"#;
        let mut source = JsonSource {
            input: Some(Box::new(std::io::Cursor::new(json.as_bytes().to_vec()))),
            records: None,
            schema: None,
            index: HashMap::new(),
            row_limit: None,
            records_read: 0,
        };
        let cancel = CancellationToken::new();
        assert_eq!(
            source.read_schema(&cancel).unwrap().names(),
            ["Id", "id_2", "column3"]
        );
        let rows = source.read_batch(10, &cancel).unwrap().unwrap();
        assert_eq!(rows[0], [Value::Int(1), Value::Int(2), Value::Int(3)]);
    }
}
