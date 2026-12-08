//! A Markdown table, for pasting results into a document or a pull request.
//!
//! Write-only on purpose. Markdown has no escape that survives a round trip: a value containing a
//! pipe has to be rewritten to keep the table readable, and reading it back would silently hand
//! back something different from what went in. This format exists to be read by people.

use crate::format::*;
use crate::text::{NEW_LINE, NULL_DISPLAY, format_value};
use gogosql_abstractions::{
    CancellationToken, DataRow, DataSchema, FormatId, FormatOptions, GgsResult, Value,
};
use std::io::{BufWriter, Write};

#[derive(Debug, Default, Clone, Copy)]
pub struct MarkdownDataFormat;

impl DataFormat for MarkdownDataFormat {
    fn id(&self) -> FormatId {
        FormatId("markdown".into())
    }
    fn display_name_key(&self) -> &'static str {
        "Format_Markdown"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &[".md"]
    }
    fn can_read(&self) -> bool {
        false
    }
    fn can_write(&self) -> bool {
        true
    }
    fn create_options(&self) -> FormatOptions {
        FormatOptions::default()
    }
    fn open_source(
        &self,
        _input: Input,
        _options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSource>> {
        Err(TransferError::WriteOnlyFormat("Format_Markdown").into())
    }
    fn create_sink(
        &self,
        output: Output,
        _options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSink>> {
        Ok(Box::new(MarkdownSink {
            writer: BufWriter::new(output),
            columns: 0,
        }))
    }
}

struct MarkdownSink {
    writer: BufWriter<Output>,
    columns: usize,
}

/// Makes a value safe to put in a table cell. A pipe would end the cell and a newline would end
/// the row, so both are rewritten rather than left to break the table. Backslashes are escaped
/// first, so a value's own `\|` cannot turn the added escape into a literal backslash.
fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace("\r\n", " ")
        .replace(['\n', '\r'], " ")
}

impl DataSink for MarkdownSink {
    fn start(&mut self, schema: &DataSchema, _cancel: &CancellationToken) -> GgsResult<()> {
        self.columns = schema.columns.len();
        let names: Vec<String> = schema.columns.iter().map(|c| escape(&c.name)).collect();
        // Numeric columns are right-aligned, which is how a reader expects to see them.
        let alignment: Vec<&str> = schema
            .columns
            .iter()
            .map(|c| if c.kind.is_numeric() { "---:" } else { "---" })
            .collect();
        let text = format!(
            "| {} |{NEW_LINE}| {} |{NEW_LINE}",
            names.join(" | "),
            alignment.join(" | ")
        );
        self.writer.write_all(text.as_bytes()).map_err(io_error)
    }

    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        for row in rows {
            check(cancel)?;
            let cells: Vec<String> = (0..self.columns)
                .map(|i| match row.get(i) {
                    None | Some(Value::Null) => NULL_DISPLAY.to_string(),
                    Some(v) => escape(&format_value(v)),
                })
                .collect();
            let line = format!("| {} |{NEW_LINE}", cells.join(" | "));
            self.writer.write_all(line.as_bytes()).map_err(io_error)?;
        }
        Ok(())
    }

    fn complete(&mut self, _cancel: &CancellationToken) -> GgsResult<()> {
        self.writer.flush().map_err(io_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::DataColumn;

    #[test]
    fn a_missing_value_is_shown_as_null_not_as_empty_text() {
        let schema = DataSchema {
            columns: vec![DataColumn {
                name: "a".into(),
                kind: gogosql_abstractions::ValueKind::Text,
                is_nullable: true,
            }],
        };
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        struct Shared(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Shared {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let cancel = CancellationToken::new();
        let mut sink = MarkdownDataFormat
            .create_sink(
                Box::new(Shared(buffer.clone())),
                &FormatOptions::default(),
                &TransferContext::none(),
            )
            .unwrap();
        sink.start(&schema, &cancel).unwrap();
        sink.write(
            &[vec![Value::Null], vec![Value::Text(String::new())]],
            &cancel,
        )
        .unwrap();
        sink.complete(&cancel).unwrap();
        let text = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[2], "| NULL |");
        assert_eq!(lines[3], "|  |");
    }

    #[test]
    fn backslashes_are_escaped_before_pipes() {
        assert_eq!(escape(r"a\|b"), r"a\\\|b");
        assert_eq!(escape("a|b\nc"), r"a\|b c");
    }
}
