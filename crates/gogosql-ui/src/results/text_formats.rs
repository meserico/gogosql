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
        out.push_str("<th>");
        out.push_str(&xml_escape(&c.name));
        out.push_str("</th>");
    }
    out.push_str("</tr>\n  </thead>\n  <tbody>\n");
    for row in rows {
        out.push_str("    <tr>");
        for v in row {
            out.push_str("<td>");
            out.push_str(&xml_escape(&text_of(v, "")));
            out.push_str("</td>");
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
    // The element names, made once rather than for every cell.
    let names: Vec<String> = columns.iter().map(|c| xml_name(&c.name)).collect();
    for row in rows {
        out.push_str("  <row>");
        for (name, v) in names.iter().zip(row) {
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

/// A fixed-width text table. Two passes over the rows (widths, then the lines), each cell's
/// text made again in the second: the table is never held twice in memory.
pub fn fixed_width(columns: &[&ResultColumn], rows: &[Vec<&Value>], null: &str) -> String {
    use std::fmt::Write;
    const MAX_WIDTH: usize = 80;
    let cell = |v: &Value| text_of(v, null).replace(['\n', '\r', '\t'], " ");
    let mut widths: Vec<usize> = columns
        .iter()
        .map(|c| c.name.chars().count().min(MAX_WIDTH))
        .collect();
    for r in rows {
        for (w, v) in widths.iter_mut().zip(r) {
            if *w < MAX_WIDTH {
                *w = (*w).max(cell(v).chars().count().min(MAX_WIDTH));
            }
        }
    }
    let pad = |out: &mut String, s: &str, w: usize| {
        let at = s.char_indices().nth(w).map_or(s.len(), |(i, _)| i);
        let shown = &s[..at];
        let _ = write!(out, "{shown:<w$}");
    };
    let mut out = String::new();
    for (i, (c, w)) in columns.iter().zip(&widths).enumerate() {
        if i > 0 {
            out.push(' ');
        }
        pad(&mut out, &c.name, *w);
    }
    out.push('\n');
    for (i, w) in widths.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.extend(std::iter::repeat_n('-', *w));
    }
    out.push('\n');
    for r in rows {
        let line_start = out.len();
        for (i, (v, w)) in r.iter().zip(&widths).enumerate() {
            if i > 0 {
                out.push(' ');
            }
            pad(&mut out, &cell(v), *w);
        }
        out.truncate(line_start + out[line_start..].trim_end().len());
        out.push('\n');
    }
    out
}

/// Characters the text tab lays out; Copy still takes the whole text.
pub const MAX_SHOWN_TEXT: usize = super::value_viewer::MAX_SHOWN_CHARS;

/// The most rows a hinted text holds: the rows still behind the result's cursor are read up to
/// this many, the rest left out with a note, so a huge result never fills the memory.
pub const MAX_TEXT_ROWS: usize = 1_000_000;

/// Rows read from the cursor per round trip while a hinted text is written.
const DRAIN_CHUNK: usize = 50_000;

/// **State** (GoF): the text of a `/*csv*/`-style hint, written on a background thread from the
/// result (its rows shared, never copied unless the cursor adds more), then shown.
pub enum TextResult {
    Writing(std::sync::mpsc::Receiver<Written>, CancelOnDrop),
    Ready {
        text: String,
        /// Byte length of the part shown (all of it unless the text is longer than the cap).
        shown: usize,
        /// The rows written when the result had more than were read (no cursor left to read
        /// them, or [`MAX_TEXT_ROWS`] reached).
        truncated: Option<usize>,
    },
}

/// What the writer thread hands back.
pub struct Written {
    text: String,
    truncated: Option<usize>,
}

/// Cancels the writer's cursor read when the tab goes: a tab closed while its rows are read
/// stops the read (the writer still closes the cursor).
pub struct CancelOnDrop(gogosql_abstractions::CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl TextResult {
    /// Starts writing `set` as `hint` asked. When the result left a cursor open, the writer is
    /// its one owner: it reads the remaining rows through `session` (up to [`MAX_TEXT_ROWS`])
    /// and closes the cursor in every case, so a hinted result never leaves one open.
    pub fn spawn(
        hint: FormatHint,
        set: &gogosql_abstractions::ResultSet,
        dialect: Option<std::sync::Arc<dyn Dialect>>,
        session: Option<std::sync::Arc<gogosql_data::Session>>,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = gogosql_abstractions::CancellationToken::new();
        let token = cancel.clone();
        let columns = set.columns.clone();
        let rows = set.rows.clone();
        // The INSERT target as the grid's "Copy as" names it: the engine's quoted, qualified
        // name, or the bare table name quoted by the dialect, never a raw name.
        let identity = &set.identity;
        let table = match (&identity.qualified_name, &identity.table_name) {
            (Some(qualified), _) if !qualified.is_empty() => qualified.clone(),
            (_, Some(name)) if !name.is_empty() => match dialect.as_deref() {
                Some(d) => d.quote_identifier(name),
                None => gogosql_sql::dialect::ansi_quote_identifier(name),
            },
            _ => "result".to_string(),
        };
        std::thread::spawn(move || {
            let (all, truncated) = drain(&rows, session.as_deref(), &token);
            let text = by_hint(
                hint,
                &columns,
                all.as_deref().unwrap_or(&rows.rows),
                &table,
                dialect.as_deref(),
            );
            let _ = tx.send(Written { text, truncated });
        });
        Self::Writing(rx, CancelOnDrop(cancel))
    }

    /// A text already written.
    pub fn ready(text: String) -> Self {
        Self::ready_cut(text, None)
    }

    fn ready_cut(text: String, truncated: Option<usize>) -> Self {
        let shown = match text.char_indices().nth(MAX_SHOWN_TEXT) {
            Some((at, _)) => at,
            None => text.len(),
        };
        Self::Ready {
            text,
            shown,
            truncated,
        }
    }

    /// Takes the text once the thread is done (asking for another frame until then).
    pub fn poll(&mut self, ctx: &egui::Context) {
        let Self::Writing(rx, _) = self else { return };
        match rx.try_recv() {
            Ok(w) => *self = Self::ready_cut(w.text, w.truncated),
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(50))
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => *self = Self::ready(String::new()),
        }
    }
}

/// The rows of a hinted result: those read, then the ones still behind its cursor (read through
/// `session`, at most [`MAX_TEXT_ROWS`] in all); `None` when nothing was added. The second value
/// is the row count written when some rows are left out. The cursor is always closed.
pub fn drain(
    rows: &gogosql_abstractions::RowStore,
    session: Option<&gogosql_data::Session>,
    cancel: &gogosql_abstractions::CancellationToken,
) -> (Option<Vec<Vec<Value>>>, Option<usize>) {
    let read = rows.rows.len();
    let (Some(cursor), Some(session)) = (rows.cursor, session) else {
        return (None, rows.is_truncated.then_some(read));
    };
    let mut all: Option<Vec<Vec<Value>>> = None;
    let mut more = true;
    loop {
        let have = all.as_ref().map_or(read, Vec::len);
        if !more || have >= MAX_TEXT_ROWS {
            break;
        }
        let want = DRAIN_CHUNK.min(MAX_TEXT_ROWS - have);
        match session.fetch_cursor(cursor, want, cancel) {
            Ok(Some(batch)) => {
                more = batch.more;
                if !batch.rows.is_empty() {
                    all.get_or_insert_with(|| rows.rows.clone())
                        .extend(batch.rows);
                }
            }
            // Closed meanwhile, cancelled or failed: what was read is written, with the note.
            Ok(None) | Err(_) => break,
        }
    }
    if session.has_cursor(cursor) {
        session.close_cursor(cursor);
    }
    let written = all.as_ref().map_or(read, Vec::len);
    (all, more.then_some(written))
}

/// A result written in the format a `/*hint*/` asked for.
/// Writes `rows` as `hint` asks. The internal columns (a hidden ROWID) are left out by the rule
/// every result view shares (`shown_ordinals`): an INSERT naming them could not run. Only the
/// transfer writers, which take owned rows, get a projected copy, and only when there is
/// something to drop.
fn by_hint(
    hint: FormatHint,
    columns: &[ResultColumn],
    rows: &[Vec<Value>],
    table: &str,
    dialect: Option<&dyn Dialect>,
) -> String {
    let shown = gogosql_abstractions::shown_ordinals(columns);
    let cols: Vec<&ResultColumn> = shown.iter().map(|&c| &columns[c]).collect();
    let refs: Vec<Vec<&Value>> = rows
        .iter()
        .map(|r| shown.iter().filter_map(|&c| r.get(c)).collect())
        .collect();
    let via_transfer = |id: &str| {
        let context = gogosql_transfer::TransferContext {
            dialect: None,
            source_name: (!table.is_empty()).then(|| table.to_string()),
            ..Default::default()
        };
        if shown.len() == columns.len() {
            gogosql_transfer::copy_rows_as(id, columns, rows, &context)
        } else {
            let (columns, rows) = gogosql_abstractions::project_shown(columns, rows);
            gogosql_transfer::copy_rows_as(id, &columns, &rows, &context)
        }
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
            TextResult::Ready { text, shown, .. } => {
                assert_eq!(shown, MAX_SHOWN_TEXT);
                assert_eq!(text.len(), MAX_SHOWN_TEXT + 5);
            }
            TextResult::Writing(..) => unreachable!(),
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
    fn text_results_leave_out_hidden_columns() {
        let mut rowid = col("ROWID");
        rowid.hidden = true;
        let mut name = col("name");
        name.ordinal = 1;
        let rows = vec![vec![Value::Text("AAAx".into()), Value::Text("ann".into())]];
        for hint in [
            FormatHint::Insert,
            FormatHint::Csv,
            FormatHint::Text,
            FormatHint::Json,
        ] {
            let text = by_hint(hint, &[rowid.clone(), name.clone()], &rows, "emp", None);
            assert!(!text.contains("ROWID"), "{text}");
            assert!(!text.contains("AAAx"), "{text}");
            assert!(text.contains("ann"), "{text}");
        }
    }

    #[test]
    fn fixed_width_pads_cuts_and_trims() {
        let (a, b) = (col("id"), col("name"));
        let long = Value::Text("x".repeat(100));
        let rows = [Value::Int(7), Value::Text("a\tb".into())];
        let text = fixed_width(
            &[&a, &b],
            &[
                vec![&rows[0], &rows[1]],
                vec![&rows[0], &Value::Null],
                vec![&rows[0], &long],
            ],
            "NULL",
        );
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], format!("id {:<80}", "name"));
        assert_eq!(lines[1], format!("-- {}", "-".repeat(80)));
        assert_eq!(lines[2], "7  a b");
        assert_eq!(lines[3], "7  NULL");
        assert_eq!(lines[4], format!("7  {}", "x".repeat(80)));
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
