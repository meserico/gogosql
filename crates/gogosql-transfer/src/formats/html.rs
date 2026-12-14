//! An HTML table: a self-contained page for reading results in a browser
//! or pasting into a document. Write-only, like Markdown: it is written for people to read.

use crate::colors::ExportColors;
use crate::format::*;
use crate::text::{NEW_LINE, NULL_DISPLAY, format_value};
use gogosql_abstractions::{
    CancellationToken, DataRow, DataSchema, FormatId, FormatOptions, GgsResult, Value,
};
use std::io::{BufWriter, Write};

/// The HTML table format. Its colours always come from the caller (see [`ExportColors`]).
#[derive(Debug, Clone)]
pub struct HtmlDataFormat {
    colors: ExportColors,
}

impl HtmlDataFormat {
    /// The format painting with the given colours.
    pub fn new(colors: ExportColors) -> Self {
        Self { colors }
    }

    /// The `<style>` the page carries, built once per export.
    fn style(&self) -> String {
        let c = &self.colors;
        format!(
            "body{{font-family:system-ui,sans-serif;color:{};background:{}}}table{{border-collapse:collapse}}th,td{{border:1px solid {};padding:4px 8px}}th{{background:{}}}td.n{{text-align:right}}td.null{{color:{};font-style:italic}}",
            c.text, c.page, c.border, c.header, c.muted
        )
    }
}

impl DataFormat for HtmlDataFormat {
    fn id(&self) -> FormatId {
        FormatId("html".into())
    }
    fn display_name_key(&self) -> &'static str {
        "Format_Html"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &[".html", ".htm"]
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
        Err(TransferError::WriteOnlyFormat("Format_Html").into())
    }
    fn create_sink(
        &self,
        output: Output,
        _options: &FormatOptions,
        context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSink>> {
        Ok(Box::new(HtmlSink {
            writer: BufWriter::new(output),
            columns: 0,
            numeric: Vec::new(),
            style: self.style(),
            title: context
                .source_name
                .clone()
                .unwrap_or_else(|| "GoGoSql".into()),
        }))
    }
}

struct HtmlSink {
    writer: BufWriter<Output>,
    columns: usize,
    numeric: Vec<bool>,
    style: String,
    title: String,
}

/// Escapes text for an element body or attribute.
pub fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

impl DataSink for HtmlSink {
    fn start(&mut self, schema: &DataSchema, _cancel: &CancellationToken) -> GgsResult<()> {
        self.columns = schema.columns.len();
        self.numeric = schema.columns.iter().map(|c| c.kind.is_numeric()).collect();
        let mut text = format!(
            "<!DOCTYPE html>{NEW_LINE}<html><head><meta charset=\"utf-8\"><title>{}</title><style>{}</style></head><body>{NEW_LINE}<table>{NEW_LINE}<thead><tr>",
            escape_html(&self.title),
            self.style
        );
        for c in &schema.columns {
            text.push_str(&format!("<th>{}</th>", escape_html(&c.name)));
        }
        text.push_str(&format!("</tr></thead>{NEW_LINE}<tbody>{NEW_LINE}"));
        self.writer.write_all(text.as_bytes()).map_err(io_error)
    }

    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        for row in rows {
            check(cancel)?;
            let mut line = String::from("<tr>");
            for i in 0..self.columns {
                match row.get(i) {
                    None | Some(Value::Null) => {
                        line.push_str("<td class=\"null\">");
                        line.push_str(NULL_DISPLAY);
                        line.push_str("</td>");
                    }
                    Some(v) => {
                        let class = if self.numeric.get(i).copied().unwrap_or(false) {
                            " class=\"n\""
                        } else {
                            ""
                        };
                        line.push_str("<td");
                        line.push_str(class);
                        line.push('>');
                        line.push_str(&escape_html(&format_value(v)));
                        line.push_str("</td>");
                    }
                }
            }
            line.push_str("</tr>");
            line.push_str(NEW_LINE);
            self.writer.write_all(line.as_bytes()).map_err(io_error)?;
        }
        Ok(())
    }

    fn complete(&mut self, _cancel: &CancellationToken) -> GgsResult<()> {
        self.writer
            .write_all(format!("</tbody></table>{NEW_LINE}</body></html>{NEW_LINE}").as_bytes())
            .map_err(io_error)?;
        self.writer.flush().map_err(io_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_paints_with_the_callers_colours() {
        let colors = ExportColors {
            text: "#010203".into(),
            page: "#040506".into(),
            header: "#070809".into(),
            border: "#0a0b0c".into(),
            muted: "#0d0e0f".into(),
        };
        let style = HtmlDataFormat::new(colors).style();
        for c in ["#010203", "#040506", "#070809", "#0a0b0c", "#0d0e0f"] {
            assert!(style.contains(c), "{c} missing from {style}");
        }
    }
}
