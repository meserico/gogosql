//! "Copy as…" for grid rows: TSV (what spreadsheets paste), CSV, JSON, a Markdown table and SQL
//! INSERT statements. "Copy as" goes through the transfer formats first, so the clipboard
//! matches an export; these small formats write plain Ctrl+C (bare cells, which the transfer
//! formats cannot write) and stand in when a transfer format fails.

use gogosql_abstractions::{ResultColumn, Value};
use gogosql_sql::Dialect;

/// The clipboard formats of the grid's context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFormat {
    Tsv,
    Csv,
    Json,
    Markdown,
    SqlInsert,
}

impl CopyFormat {
    pub const ALL: [CopyFormat; 5] = [
        Self::Tsv,
        Self::Csv,
        Self::Json,
        Self::Markdown,
        Self::SqlInsert,
    ];

    /// The id `gogosql_transfer::copy_rows_as` knows the format by.
    pub fn transfer_id(self) -> &'static str {
        match self {
            Self::Tsv => "tsv",
            Self::Csv => "csv",
            Self::Json => "json",
            Self::Markdown => "markdown",
            Self::SqlInsert => "sql",
        }
    }

    /// The localization key of the menu entry.
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Tsv => "Grid_CopyAsTsv",
            Self::Csv => "Format_Csv",
            Self::Json => "Format_Json",
            Self::Markdown => "Format_Markdown",
            Self::SqlInsert => "Format_SqlInsert",
        }
    }
}

/// The columns' names made unique: a repeated name gets `_2`, `_3`… (skipping any taken).
fn unique_names(columns: &[&ResultColumn]) -> Vec<String> {
    let mut seen = std::collections::HashSet::with_capacity(columns.len());
    columns
        .iter()
        .map(|c| {
            let mut name = c.name.clone();
            let mut n = 2;
            while !seen.insert(name.clone()) {
                name = format!("{}_{n}", c.name);
                n += 1;
            }
            name
        })
        .collect()
}

/// How a value reads in a cell and in text formats (NULL is handled by the caller).
pub fn display(value: &Value) -> String {
    match value {
        Value::Bytes(b) => {
            format!(
                "0x{}",
                gogosql_sql::dialect::hex_upper(&b[..b.len().min(64)])
            ) + if b.len() > 64 { "…" } else { "" }
        }
        other => other.to_invariant_string().unwrap_or_default(),
    }
}

/// The start of a value's cell text, at most `max_chars` characters. Text and decimals are
/// borrowed and cut on a character boundary before anything is copied, so drawing a cell that
/// holds megabytes costs no more than a short one; the other kinds are short already.
pub fn display_prefix(value: &Value, max_chars: usize) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    match value {
        Value::Text(s) | Value::Decimal(s) => Cow::Borrowed(
            s.char_indices()
                .nth(max_chars)
                .map_or(s.as_str(), |(end, _)| &s[..end]),
        ),
        other => Cow::Owned(display(other)),
    }
}

/// The full text of a value, for copying and the value viewer (binary in full hex).
pub fn full_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Bytes(b) => Some(format!("0x{}", gogosql_sql::dialect::hex_upper(b))),
        other => other.to_invariant_string(),
    }
}

fn csv_field(text: &str, separator: char) -> String {
    if text.contains(separator) || text.contains('"') || text.contains('\n') || text.contains('\r')
    {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

/// The rows as a JSON array of objects, written straight to the serializer.
struct JsonRows<'a> {
    names: &'a [String],
    rows: &'a [Vec<&'a Value>],
}

impl serde::Serialize for JsonRows<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = s.serialize_seq(Some(self.rows.len()))?;
        for row in self.rows {
            seq.serialize_element(&JsonRow {
                names: self.names,
                row,
            })?;
        }
        seq.end()
    }
}

struct JsonRow<'a> {
    names: &'a [String],
    row: &'a [&'a Value],
}

impl serde::Serialize for JsonRow<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(self.names.len().min(self.row.len())))?;
        for (name, v) in self.names.iter().zip(self.row) {
            map.serialize_entry(name, &JsonCell(v))?;
        }
        map.end()
    }
}

/// One value as JSON: numbers and booleans as such (a non-finite float as null), the rest as
/// its full text.
struct JsonCell<'a>(&'a Value);

impl serde::Serialize for JsonCell<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Null => s.serialize_none(),
            Value::Bool(b) => s.serialize_bool(*b),
            Value::Int(i) => s.serialize_i64(*i),
            Value::UInt(u) => s.serialize_u64(*u),
            Value::Float(f) if f.is_finite() => s.serialize_f64(*f),
            Value::Float(_) => s.serialize_none(),
            other => s.serialize_str(&full_text(other).unwrap_or_default()),
        }
    }
}

/// A cell as tab-separated text: its tabs and line breaks become spaces, so every row stays
/// one line and every cell one column (the one rule of every TSV copy).
pub fn tsv_field(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

/// Writes `rows` (with `columns`) in `format`. `table` names the INSERT target; `dialect`
/// quotes identifiers and writes literals for the SQL format (ANSI quoting without one).
pub fn format_rows(
    format: CopyFormat,
    columns: &[&ResultColumn],
    rows: &[Vec<&Value>],
    include_header: bool,
    table: &str,
    dialect: Option<&dyn Dialect>,
) -> String {
    let mut out = String::new();
    match format {
        CopyFormat::Tsv | CopyFormat::Csv => {
            let sep = if format == CopyFormat::Tsv { '\t' } else { ',' };
            let field = |s: &str| {
                if format == CopyFormat::Tsv {
                    tsv_field(s)
                } else {
                    csv_field(s, sep)
                }
            };
            if include_header {
                out.push_str(
                    &columns
                        .iter()
                        .map(|c| field(&c.name))
                        .collect::<Vec<_>>()
                        .join(&sep.to_string()),
                );
                out.push('\n');
            }
            for row in rows {
                let line: Vec<String> = row
                    .iter()
                    .map(|v| field(&full_text(v).unwrap_or_default()))
                    .collect();
                out.push_str(&line.join(&sep.to_string()));
                out.push('\n');
            }
            if out.ends_with('\n') && !include_header && rows.len() == 1 && row_is_single_cell(rows)
            {
                out.pop();
            }
        }
        CopyFormat::Json => {
            // Duplicate names (`SELECT a.id, b.id`) get a suffix, so no column is lost. The
            // rows are serialized as they are read: no JSON tree of the whole selection is built.
            let names = unique_names(columns);
            out = serde_json::to_string_pretty(&JsonRows {
                names: &names,
                rows,
            })
            .unwrap_or_default();
        }
        CopyFormat::Markdown => {
            let cell = |s: &str| s.replace('|', "\\|").replace(['\n', '\r'], " ");
            out.push_str(&format!(
                "| {} |\n",
                columns
                    .iter()
                    .map(|c| cell(&c.name))
                    .collect::<Vec<_>>()
                    .join(" | ")
            ));
            out.push_str(&format!(
                "|{}|\n",
                columns
                    .iter()
                    .map(|c| if c.kind.is_numeric() {
                        " ---: "
                    } else {
                        " --- "
                    })
                    .collect::<Vec<_>>()
                    .join("|")
            ));
            for row in rows {
                let cells: Vec<String> = row
                    .iter()
                    .map(|v| cell(&full_text(v).unwrap_or_else(|| "NULL".into())))
                    .collect();
                out.push_str(&format!("| {} |\n", cells.join(" | ")));
            }
        }
        CopyFormat::SqlInsert => {
            let quote = |name: &str| match dialect {
                Some(d) => d.quote_identifier(name),
                None => gogosql_sql::dialect::ansi_quote_identifier(name),
            };
            let target = if table.is_empty() {
                "table_name".to_string()
            } else {
                table.to_string()
            };
            let names = columns
                .iter()
                .map(|c| quote(&c.name))
                .collect::<Vec<_>>()
                .join(", ");
            for row in rows {
                let values: Vec<String> = row
                    .iter()
                    .map(|v| match dialect {
                        Some(d) => d.format_literal(v),
                        None => ansi_literal(v),
                    })
                    .collect();
                let statement = format!(
                    "INSERT INTO {target} ({names}) VALUES ({})",
                    values.join(", ")
                );
                out.push_str(&match dialect {
                    Some(d) => d.finish_literal_statement(
                        statement,
                        gogosql_sql::StatementEnd::Script(";"),
                    ),
                    None => statement + ";",
                });
                out.push('\n');
            }
        }
    }
    out
}

fn row_is_single_cell(rows: &[Vec<&Value>]) -> bool {
    rows.first().is_some_and(|r| r.len() == 1)
}

fn ansi_literal(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Bool(b) => {
            if *b {
                "TRUE".into()
            } else {
                "FALSE".into()
            }
        }
        // NaN and infinities have no numeric literal: written as the quoted words engines accept.
        Value::Float(f) if f.is_nan() => "'NaN'".into(),
        Value::Float(f) if f.is_infinite() => {
            if *f > 0.0 {
                "'Infinity'".into()
            } else {
                "'-Infinity'".into()
            }
        }
        Value::Int(_) | Value::UInt(_) | Value::Float(_) | Value::Decimal(_) => value.to_string(),
        other => format!(
            "'{}'",
            full_text(other).unwrap_or_default().replace('\'', "''")
        ),
    }
}

/// The most text a grid copy puts on the clipboard; a larger one is refused with a coded message
/// (exporting to a file has no such limit).
pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024 * 1024;

/// **Command** (GoF): one grid copy (plain Ctrl+C or "Copy as"), self-contained so it runs in
/// the frame for a small selection or on a background thread (over a
/// [`super::aggregates::CellSource`]) for a large one, the same way either time.
pub struct CopyRequest {
    pub format: CopyFormat,
    /// "Copy as" (through the transfer formats, with a header) rather than bare cells.
    pub header: bool,
    /// The selected columns, in the order shown.
    pub columns: Vec<ResultColumn>,
    /// Their ordinals in the rows.
    pub ordinals: Vec<usize>,
    pub table: String,
}

impl CopyRequest {
    /// The text of `rows` (row ids) read from `cells`, or the coded message saying why there is
    /// none. Cells are borrowed throughout; the text stops at [`MAX_CLIPBOARD_BYTES`].
    pub fn render(
        &self,
        cells: &impl super::aggregates::Cells,
        rows: &[usize],
    ) -> Result<String, String> {
        let row = |r: usize| self.ordinals.iter().map(move |&c| cells.cell(r, c));
        // "Copy as" goes through the transfer formats, so the clipboard matches what an export
        // writes. Plain Ctrl+C wants bare cells, which those formats cannot write, and a format
        // failing for another reason than size still leaves something on the clipboard.
        if self.header {
            let context = gogosql_transfer::TransferContext {
                dialect: None,
                source_name: (!self.table.is_empty()).then(|| self.table.clone()),
                ..Default::default()
            };
            match gogosql_transfer::copy_rows_as(
                self.format.transfer_id(),
                &self.columns,
                rows.iter().map(|&r| row(r)),
                &context,
                Some(MAX_CLIPBOARD_BYTES),
            ) {
                Ok(text) => return Ok(text),
                Err(e) if gogosql_transfer::is_copy_too_large(&e) => {
                    return Err(super::file_io::error_text(&e));
                }
                Err(_) => {}
            }
        }
        let cols: Vec<&ResultColumn> = self.columns.iter().collect();
        let refs: Vec<Vec<&Value>> = rows.iter().map(|&r| row(r).collect()).collect();
        let text = format_rows(self.format, &cols, &refs, self.header, &self.table, None);
        if text.len() > MAX_CLIPBOARD_BYTES {
            let e = gogosql_transfer::TransferError::CopyTooLarge(MAX_CLIPBOARD_BYTES as u64);
            return Err(super::file_io::error_text(&e.into()));
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::ValueKind;

    #[test]
    fn non_finite_floats_are_quoted_for_sql() {
        assert_eq!(ansi_literal(&Value::Float(f64::NAN)), "'NaN'");
        assert_eq!(
            ansi_literal(&Value::Float(f64::NEG_INFINITY)),
            "'-Infinity'"
        );
        assert_eq!(ansi_literal(&Value::Float(1.5)), "1.5");
    }

    fn col(name: &str, kind: ValueKind) -> ResultColumn {
        ResultColumn {
            ordinal: 0,
            name: name.into(),
            engine_type_name: String::new(),
            kind,
            hidden: false,
        }
    }

    #[test]
    fn json_keeps_columns_with_the_same_name() {
        let a = col("id", ValueKind::Int);
        let b = col("id", ValueKind::Int);
        let c = col("id_2", ValueKind::Int);
        let cols = vec![&a, &b, &c];
        let (x, y, z) = (Value::Int(1), Value::Int(2), Value::Int(3));
        let rows = vec![vec![&x, &y, &z]];
        let json = format_rows(CopyFormat::Json, &cols, &rows, true, "", None);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed[0]["id"], 1);
        assert_eq!(parsed[0]["id_2"], 2);
        assert_eq!(parsed[0]["id_2_2"], 3);
    }

    #[test]
    fn writes_every_format() {
        let a = col("id", ValueKind::Int);
        let b = col("name", ValueKind::Text);
        let cols = vec![&a, &b];
        let v1 = Value::Int(1);
        let v2 = Value::Text("a,\"b\"".into());
        let null = Value::Null;
        let rows = vec![vec![&v1, &v2], vec![&v1, &null]];
        assert_eq!(
            format_rows(CopyFormat::Tsv, &cols, &rows, true, "", None),
            "id\tname\n1\ta,\"b\"\n1\t\n"
        );
        assert_eq!(
            format_rows(CopyFormat::Csv, &cols, &rows, false, "", None),
            "1,\"a,\"\"b\"\"\"\n1,\n"
        );
        assert!(
            format_rows(CopyFormat::Json, &cols, &rows, true, "", None).contains("\"name\": null")
        );
        assert!(
            format_rows(CopyFormat::Markdown, &cols, &rows, true, "", None)
                .starts_with("| id | name |\n| ---: | --- |")
        );
        assert_eq!(
            format_rows(CopyFormat::SqlInsert, &cols, &rows[..1], true, "t", None),
            "INSERT INTO t (\"id\", \"name\") VALUES (1, 'a,\"b\"');\n"
        );
    }

    #[test]
    fn single_cell_tsv_has_no_trailing_newline() {
        let a = col("id", ValueKind::Int);
        let v = Value::Int(7);
        assert_eq!(
            format_rows(CopyFormat::Tsv, &[&a], &[vec![&v]], false, "", None),
            "7"
        );
    }

    #[test]
    fn binary_is_hex() {
        assert_eq!(
            full_text(&Value::Bytes(vec![0xAB, 0x01])),
            Some("0xAB01".into())
        );
    }
}

#[cfg(test)]
mod display_prefix_tests {
    use super::*;

    #[test]
    fn a_long_text_is_borrowed_and_cut_on_a_char_boundary() {
        let value = Value::Text("é".repeat(10_000));
        let cut = display_prefix(&value, 400);
        assert!(matches!(cut, std::borrow::Cow::Borrowed(_)));
        assert_eq!(cut.chars().count(), 400);
        let short = Value::Text("abc".into());
        assert_eq!(display_prefix(&short, 400), "abc");
        assert_eq!(display_prefix(&Value::Int(12), 1), "12");
        assert_eq!(display_prefix(&Value::Text(String::new()), 0), "");
    }
}
