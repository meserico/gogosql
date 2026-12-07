//! Rows written as text beyond the transfer formats: advanced delimited copy (separator, quotes,
//! header, NULL text), HTML, XML, an `IN (…)` list, a fixed-width
//! text table, and the result-as-text of a `/*csv*/`-style hint.

use super::copy::full_text;
use gogosql_abstractions::{ResultColumn, Value};
use gogosql_sql::Dialect;
use gogosql_sql::directives::FormatHint;

/// When a delimited field is quoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuoteMode {
    /// Only when the field holds the separator, a quote or a line break.
    #[default]
    Needed,
    Always,
    /// Text values only.
    Strings,
    Never,
}

/// The options of the advanced copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelimitedOptions {
    pub separator: String,
    pub quote: char,
    pub quote_mode: QuoteMode,
    pub header: bool,
    pub null_text: String,
    pub row_numbers: bool,
}

impl Default for DelimitedOptions {
    fn default() -> Self {
        Self {
            separator: "\t".into(),
            quote: '"',
            quote_mode: QuoteMode::Needed,
            header: true,
            null_text: String::new(),
            row_numbers: false,
        }
    }
}

/// Whether a delimited field must be quoted: it holds the separator (none when empty), the
/// quote or a line break.
fn needs_quotes(s: &str, separator: &str, quote: char) -> bool {
    (!separator.is_empty() && s.contains(separator))
        || s.contains(quote)
        || s.contains('\n')
        || s.contains('\r')
}

fn text_of(value: &Value, null: &str) -> String {
    full_text(value).unwrap_or_else(|| null.to_string())
}

/// Delimited text with the user's separator, quoting, header and NULL text.
pub fn delimited(columns: &[&ResultColumn], rows: &[Vec<&Value>], o: &DelimitedOptions) -> String {
    let quote = |s: &str, is_text: bool| -> String {
        let needs = needs_quotes(s, &o.separator, o.quote);
        let wrap = match o.quote_mode {
            QuoteMode::Always => true,
            QuoteMode::Never => false,
            QuoteMode::Strings => is_text,
            QuoteMode::Needed => needs,
        };
        if wrap {
            let doubled = format!("{0}{0}", o.quote);
            format!("{q}{}{q}", s.replace(o.quote, &doubled), q = o.quote)
        } else {
            s.to_string()
        }
    };
    let mut out = String::new();
    if o.header {
        let mut names: Vec<String> = columns.iter().map(|c| quote(&c.name, true)).collect();
        if o.row_numbers {
            names.insert(0, "#".into());
        }
        out.push_str(&names.join(&o.separator));
        out.push('\n');
    }
    for (i, row) in rows.iter().enumerate() {
        let mut cells: Vec<String> = row
            .iter()
            .map(|v| {
                let is_text = matches!(v, Value::Text(_));
                if v.is_null() {
                    o.null_text.clone()
                } else {
                    quote(&text_of(v, ""), is_text)
                }
            })
            .collect();
        if o.row_numbers {
            cells.insert(0, (i + 1).to_string());
        }
        out.push_str(&cells.join(&o.separator));
        out.push('\n');
    }
    out
}

/// Text escaped for HTML, XML and SVG content and attributes, in one pass. A character XML 1.0
/// forbids even escaped becomes U+FFFD, so the document always opens.
pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if xml_forbidden(c) => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
    out
}

/// An HTML table.
pub fn html(columns: &[&ResultColumn], rows: &[Vec<&Value>]) -> String {
    let mut out = String::from("<table>\n  <thead>\n    <tr>");
    for c in columns {
        out.push_str(&format!("<th>{}</th>", xml_escape(&c.name)));
    }
    out.push_str("</tr>\n  </thead>\n  <tbody>\n");
    for row in rows {
        out.push_str("    <tr>");
        for v in row {
            out.push_str(&format!("<td>{}</td>", xml_escape(&text_of(v, ""))));
        }
        out.push_str("</tr>\n");
    }
    out.push_str("  </tbody>\n</table>\n");
    out
}

fn xml_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() || s.starts_with(|c: char| c.is_ascii_digit() || c == '-') {
        s.insert(0, '_');
    }
    s
}

/// A character XML 1.0 does not allow in a document: the C0 controls but tab, LF and CR, and the
/// non-characters U+FFFE and U+FFFF.
fn xml_forbidden(c: char) -> bool {
    (c < ' ' && !matches!(c, '\t' | '\n' | '\r')) || matches!(c, '\u{FFFE}' | '\u{FFFF}')
}

/// An XML document, one element per row.
pub fn xml(columns: &[&ResultColumn], rows: &[Vec<&Value>]) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rows>\n");
    for row in rows {
        out.push_str("  <row>");
        for (c, v) in columns.iter().zip(row) {
            let name = xml_name(&c.name);
            if v.is_null() {
                out.push_str(&format!("<{name} null=\"true\"/>"));
            } else {
                let text = text_of(v, "");
                if text.chars().any(xml_forbidden) {
                    // XML 1.0 cannot carry these characters even escaped: the value goes as the
                    // hex of its UTF-8 bytes, marked so a reader can decode it.
                    out.push_str(&format!(
                        "<{name} encoding=\"hex\">{}</{name}>",
                        gogosql_sql::dialect::hex_upper(text.as_bytes())
                    ));
                } else {
                    out.push_str(&format!("<{name}>{}</{name}>", xml_escape(&text)));
                }
            }
        }
        out.push_str("</row>\n");
    }
    out.push_str("</rows>\n");
    out
}

/// `(1, 2, 3)` or `('a', 'b')`: the values of the selection as an IN list.
pub fn in_list(values: &[&Value], dialect: Option<&dyn Dialect>) -> String {
    // Insertion order kept; duplicates found by hash, so a large selection stays linear.
    let mut seen: std::collections::HashSet<String> =
        std::collections::HashSet::with_capacity(values.len());
    let mut out = String::from("(");
    for v in values {
        let literal = match dialect {
            Some(d) => d.format_literal(v),
            None => match v {
                Value::Null => "NULL".into(),
                Value::Int(_) | Value::UInt(_) | Value::Float(_) | Value::Decimal(_) => {
                    text_of(v, "NULL")
                }
                other => format!("'{}'", text_of(other, "").replace('\'', "''")),
            },
        };
        if !seen.contains(&literal) {
            if !seen.is_empty() {
                out.push_str(", ");
            }
            out.push_str(&literal);
            seen.insert(literal);
        }
    }
    out.push(')');
    out
}

/// A fixed-width text table.
pub fn fixed_width(columns: &[&ResultColumn], rows: &[Vec<&Value>], null: &str) -> String {
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            r.iter()
                .map(|v| text_of(v, null).replace(['\n', '\r', '\t'], " "))
                .collect()
        })
        .collect();
    let widths: Vec<usize> = columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            cells
                .iter()
                .map(|r| r.get(i).map(|s| s.chars().count()).unwrap_or(0))
                .chain(std::iter::once(c.name.chars().count()))
                .max()
                .unwrap_or(0)
                .min(80)
        })
        .collect();
    let pad = |s: &str, w: usize| {
        let truncated: String = s.chars().take(w).collect();
        format!("{truncated:<w$}")
    };
    let mut out = String::new();
    out.push_str(
        &columns
            .iter()
            .zip(&widths)
            .map(|(c, w)| pad(&c.name, *w))
            .collect::<Vec<_>>()
            .join(" "),
    );
    out.push('\n');
    out.push_str(
        &widths
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .join(" "),
    );
    out.push('\n');
    for r in &cells {
        out.push_str(
            r.iter()
                .zip(&widths)
                .map(|(s, w)| pad(s, *w))
                .collect::<Vec<_>>()
                .join(" ")
                .trim_end(),
        );
        out.push('\n');
    }
    out
}

/// Characters the text tab lays out; Copy still takes the whole text.
pub const MAX_SHOWN_TEXT: usize = super::value_viewer::MAX_SHOWN_CHARS;

/// **State** (GoF): the text of a `/*csv*/`-style hint, written on a background thread from the
/// result (its rows shared, never copied), then shown.
pub enum TextResult {
    Writing(std::sync::mpsc::Receiver<String>),
    Ready {
        text: String,
        /// Byte length of the part shown (all of it unless the text is longer than the cap).
        shown: usize,
    },
}

impl TextResult {
    /// Starts writing `set` as `hint` asked.
    pub fn spawn(
        hint: FormatHint,
        set: &gogosql_abstractions::ResultSet,
        dialect: Option<std::sync::Arc<dyn Dialect>>,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let columns = set.columns.clone();
        let rows = set.rows.clone();
        let table = set
            .identity
            .table_name
            .clone()
            .unwrap_or_else(|| "result".to_string());
        std::thread::spawn(move || {
            let _ = tx.send(by_hint(
                hint,
                &columns,
                &rows.rows,
                &table,
                dialect.as_deref(),
            ));
        });
        Self::Writing(rx)
    }

    /// A text already written.
    pub fn ready(text: String) -> Self {
        let shown = match text.char_indices().nth(MAX_SHOWN_TEXT) {
            Some((at, _)) => at,
            None => text.len(),
        };
        Self::Ready { text, shown }
    }

    /// Takes the text once the thread is done (asking for another frame until then).
    pub fn poll(&mut self, ctx: &egui::Context) {
        let Self::Writing(rx) = self else { return };
        match rx.try_recv() {
            Ok(text) => *self = Self::ready(text),
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(50))
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => *self = Self::ready(String::new()),
        }
    }
}

/// A result written in the format a `/*hint*/` asked for.
pub fn by_hint(
    hint: FormatHint,
    columns: &[ResultColumn],
    rows: &[Vec<Value>],
    table: &str,
    dialect: Option<&dyn Dialect>,
) -> String {
    let cols: Vec<&ResultColumn> = columns.iter().collect();
    let refs: Vec<Vec<&Value>> = rows.iter().map(|r| r.iter().collect()).collect();
    let via_transfer = |id: &str| {
        let context = gogosql_transfer::TransferContext {
            dialect: None,
            source_name: (!table.is_empty()).then(|| table.to_string()),
            ..Default::default()
        };
        gogosql_transfer::copy_rows_as(id, columns, rows, &context)
    };
    match hint {
        FormatHint::Csv => via_transfer("csv").unwrap_or_else(|_| {
            delimited(
                &cols,
                &refs,
                &DelimitedOptions {
                    separator: ",".into(),
                    ..Default::default()
                },
            )
        }),
        FormatHint::Delimited => delimited(&cols, &refs, &DelimitedOptions::default()),
        // No other writer for JSON: a failure is said, never an empty text.
        FormatHint::Json => via_transfer("json").unwrap_or_else(|error| {
            crate::i18n::tf(
                "Results_TextFormatFailed",
                &[&super::file_io::error_text(&error)],
            )
        }),
        FormatHint::Insert => super::copy::format_rows(
            super::copy::CopyFormat::SqlInsert,
            &cols,
            &refs,
            true,
            if table.is_empty() { "result" } else { table },
            dialect,
        ),
        FormatHint::Html => html(&cols, &refs),
        FormatHint::Xml => xml(&cols, &refs),
        FormatHint::Text => fixed_width(&cols, &refs, "NULL"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::ValueKind;

    #[test]
    fn an_empty_separator_quotes_nothing_extra() {
        assert!(!needs_quotes("abc", "", '"'));
        assert!(needs_quotes("a,b", ",", '"'));
        assert!(needs_quotes("a\"b", "", '"'));
    }

    #[test]
    fn long_text_results_show_a_capped_part() {
        let text = "x".repeat(MAX_SHOWN_TEXT + 5);
        match TextResult::ready(text) {
            TextResult::Ready { text, shown } => {
                assert_eq!(shown, MAX_SHOWN_TEXT);
                assert_eq!(text.len(), MAX_SHOWN_TEXT + 5);
            }
            TextResult::Writing(_) => unreachable!(),
        }
    }

    fn col(name: &str) -> ResultColumn {
        ResultColumn {
            ordinal: 0,
            name: name.into(),
            engine_type_name: "text".into(),
            kind: ValueKind::Text,
            hidden: false,
        }
    }

    #[test]
    fn delimited_quotes_as_asked() {
        let c = col("a");
        let v = Value::Text("x;y".into());
        let rows = vec![vec![&v]];
        let o = DelimitedOptions {
            separator: ";".into(),
            ..Default::default()
        };
        assert_eq!(delimited(&[&c], &rows, &o), "a\n\"x;y\"\n");
    }

    #[test]
    fn in_list_is_distinct() {
        let a = Value::Int(1);
        let b = Value::Int(1);
        let c = Value::Text("o'k".into());
        assert_eq!(in_list(&[&a, &b, &c], None), "(1, 'o''k')");
    }

    #[test]
    fn escape_drops_forbidden_characters() {
        assert_eq!(
            xml_escape("a<b>&\"\u{1}c"),
            "a&lt;b&gt;&amp;&quot;\u{FFFD}c"
        );
    }

    #[test]
    fn xml_never_carries_forbidden_characters() {
        let c = col("a");
        let bad = Value::Text("x\u{1}y".into());
        let ok = Value::Text("t\tn".into());
        let xml = xml(&[&c], &[vec![&bad], vec![&ok]]);
        assert!(!xml.contains('\u{1}'));
        assert!(xml.contains("<a encoding=\"hex\">780179</a>"));
        assert!(xml.contains("<a>t\tn</a>"));
    }
}
