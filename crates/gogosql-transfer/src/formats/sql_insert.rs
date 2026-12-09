//! A script of INSERT statements. Write-only by design: reading one
//! back would mean parsing arbitrary SQL, and the editor already exists for running a script.

use crate::format::*;
use crate::text::NEW_LINE;
use gogosql_abstractions::{
    CancellationToken, DataRow, DataSchema, FormatId, FormatOptions, FormatSetting, GgsResult,
    Value,
};
use gogosql_sql::Dialect;
use std::io::{BufWriter, Write};
use std::sync::Arc;

pub const TABLE_NAME_SETTING: &str = "TableName";
pub const ROWS_PER_STATEMENT_SETTING: &str = "RowsPerStatement";

/// The table the statements insert into when neither the settings nor the rows name one.
const DEFAULT_TABLE_NAME: &str = "imported_data";

#[derive(Debug, Default, Clone, Copy)]
pub struct SqlInsertDataFormat;

impl SqlInsertDataFormat {
    fn dialect(context: &TransferContext) -> GgsResult<Arc<dyn Dialect>> {
        // Without a dialect the script would have to guess how the target engine quotes things, so
        // the transfer refuses rather than emitting a script that only works by luck.
        context
            .dialect
            .clone()
            .ok_or_else(|| TransferError::ScriptNeedsEngine.into())
    }
}

impl DataFormat for SqlInsertDataFormat {
    fn id(&self) -> FormatId {
        FormatId("sql".into())
    }
    fn display_name_key(&self) -> &'static str {
        "Format_SqlInsert"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &[".sql"]
    }
    fn can_read(&self) -> bool {
        false
    }
    fn can_write(&self) -> bool {
        true
    }
    /// A script holds several tables as a block of statements each.
    fn can_write_several_tables(&self) -> bool {
        true
    }
    fn create_options(&self) -> FormatOptions {
        options(vec![
            FormatSetting::text(TABLE_NAME_SETTING, "Format_TargetTable", "")
                .hint("Format_TargetTable_Hint"),
            FormatSetting::choice(
                ROWS_PER_STATEMENT_SETTING,
                "Format_RowsPerStatement",
                "100",
                &["1", "10", "100", "500"],
            ),
        ])
    }
    fn open_source(
        &self,
        _input: Input,
        _options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSource>> {
        Err(TransferError::WriteOnlyFormat("Format_SqlInsert").into())
    }
    fn create_sink(
        &self,
        output: Output,
        options: &FormatOptions,
        context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSink>> {
        let dialect = Self::dialect(context)?;
        Ok(Box::new(SqlInsertSink::new(
            output,
            options,
            dialect,
            SourceTable::of(context),
            false,
        )))
    }
    fn create_multi_table_sink(
        &self,
        output: Output,
        options: &FormatOptions,
        context: &TransferContext,
    ) -> GgsResult<Box<dyn MultiTableDataSink>> {
        let dialect = Self::dialect(context)?;
        Ok(Box::new(SqlInsertSink::new(
            output, options, dialect, None, true,
        )))
    }
}

/// The table the rows came from, as the transfer context names it.
pub(crate) enum SourceTable {
    /// Quoted by its engine, schema included: split on the dots outside quotes.
    Quoted(String),
    /// A display name, taken as one identifier: its dots may be part of the name.
    Display(String),
}

impl SourceTable {
    fn of(context: &TransferContext) -> Option<Self> {
        let usable = |n: &&String| !n.trim().is_empty();
        context
            .source_qualified_name
            .as_ref()
            .filter(usable)
            .map(|n| Self::Quoted(n.clone()))
            .or_else(|| {
                context
                    .source_name
                    .as_ref()
                    .filter(usable)
                    .map(|n| Self::Display(n.clone()))
            })
    }
}

/// Writes rows as INSERT statements: into one table for a plain export, into each table in turn
/// when several go into the same script.
pub(crate) struct SqlInsertSink {
    writer: BufWriter<Output>,
    dialect: Arc<dyn Dialect>,
    table_setting: String,
    source: Option<SourceTable>,
    several_tables: bool,
    rows_per_statement: usize,
    pending: Vec<String>,
    columns: usize,
    prefix: String,
    terminator: &'static str,
    /// The clause written between the column list and `VALUES` for the next table (PostgreSQL's
    /// `OVERRIDING SYSTEM VALUE` for an "always" identity).
    overriding: Option<&'static str>,
}

impl SqlInsertSink {
    pub(crate) fn new(
        output: Output,
        options: &FormatOptions,
        dialect: Arc<dyn Dialect>,
        source: Option<SourceTable>,
        several_tables: bool,
    ) -> Self {
        let mut rows_per_statement = options
            .text(ROWS_PER_STATEMENT_SETTING, "100")
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or(100) as usize;
        // An engine that refuses a VALUES list of several rows gets a statement per row.
        if !dialect.multi_row_values() {
            rows_per_statement = 1;
        }
        // The script runs statement by statement; an engine whose plain queries reject a
        // terminator still needs one between statements in a script file.
        let terminator = match dialect.statement_terminator() {
            "" => ";",
            t => t,
        };
        Self {
            writer: BufWriter::with_capacity(1 << 16, output),
            dialect,
            table_setting: options.text(TABLE_NAME_SETTING, ""),
            source,
            several_tables,
            rows_per_statement,
            pending: Vec::new(),
            columns: 0,
            prefix: String::new(),
            terminator,
            overriding: None,
        }
    }

    fn put(&mut self, text: &str) -> GgsResult<()> {
        self.writer.write_all(text.as_bytes()).map_err(io_error)
    }

    fn flush_statement(&mut self) -> GgsResult<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let statement = self.dialect.finish_literal_statement(
            format!(
                "{}{NEW_LINE}    {}",
                self.prefix,
                self.pending.join(&format!(",{NEW_LINE}    ")),
            ),
            gogosql_sql::StatementEnd::Script(self.terminator),
        );
        let text = format!("{statement}{NEW_LINE}{NEW_LINE}");
        self.pending.clear();
        self.put(&text)
    }

    /// Sets the clause the next table's INSERTs carry between their column list and `VALUES`.
    pub(crate) fn set_overriding(&mut self, clause: Option<&'static str>) {
        self.overriding = clause;
    }

    /// Writes one statement of the caller's between the blocks of rows, terminated as they are.
    pub(crate) fn statement(&mut self, sql: &str) -> GgsResult<()> {
        self.flush_statement()?;
        let text = format!("{sql}{}{NEW_LINE}{NEW_LINE}", self.terminator);
        self.put(&text)
    }

    /// Opens a block of statements into `table_name`. A `qualified` name is split on the dots
    /// outside quotes (what the user typed, or a name already quoted part by part); otherwise it
    /// is one identifier, dots and all, as a table's display name is.
    fn begin(&mut self, table_name: &str, qualified: bool, schema: &DataSchema) -> GgsResult<()> {
        self.flush_statement()?;
        self.columns = schema.columns.len();
        let columns: Vec<String> = schema
            .columns
            .iter()
            .map(|c| self.dialect.quote_identifier(&c.name))
            .collect();
        // "dbo.orders" means a table in a schema; quoted whole it named a table with a dot in it.
        // A part already quoted ("a.b", [a.b] or `a.b`) is kept whole, dots and all.
        let target = if qualified {
            split_qualified(table_name)
                .into_iter()
                .map(|p| {
                    if is_quoted(p) {
                        p.to_string()
                    } else {
                        self.dialect.quote_identifier(p)
                    }
                })
                .collect::<Vec<_>>()
                .join(".")
        } else {
            self.dialect.quote_identifier(table_name.trim())
        };
        self.prefix = match self.overriding {
            Some(clause) => format!(
                "INSERT INTO {target} ({}) {clause} VALUES",
                columns.join(", ")
            ),
            None => format!("INSERT INTO {target} ({}) VALUES", columns.join(", ")),
        };
        if self.several_tables {
            // Each table's statements open with its name, so the script reads as the list of
            // tables it fills.
            let title = crate::text::comment_text(table_name);
            self.put(&format!("-- {title}{NEW_LINE}"))?;
        }
        Ok(())
    }

    fn write_rows(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        for row in rows {
            check(cancel)?;
            // The engine's own spelling of each value: 1 is not a boolean on PostgreSQL, base64
            // text is not bytes anywhere, and a timestamp with seven fractional digits is refused by
            // datetime.
            let values: Vec<String> = (0..self.columns)
                .map(|i| {
                    self.dialect
                        .format_literal(row.get(i).unwrap_or(&Value::Null))
                })
                .collect();
            self.pending.push(format!("({})", values.join(", ")));
            if self.pending.len() >= self.rows_per_statement {
                self.flush_statement()?;
            }
        }
        Ok(())
    }
}

impl DataSink for SqlInsertSink {
    fn start(&mut self, schema: &DataSchema, _cancel: &CancellationToken) -> GgsResult<()> {
        // The table the settings name, or else the one the rows came from: a script of a table
        // called orders that inserted into imported_data had to be edited before it was any use.
        // A display name is never split on its dots: a source table literally called
        // `sales.2024` stays one name.
        let (table, qualified) = if !self.table_setting.trim().is_empty() {
            (self.table_setting.clone(), true)
        } else {
            match &self.source {
                Some(SourceTable::Quoted(name)) => (name.clone(), true),
                Some(SourceTable::Display(name)) => (name.clone(), false),
                None => (DEFAULT_TABLE_NAME.to_string(), false),
            }
        };
        self.begin(&table, qualified, schema)
    }

    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        self.write_rows(rows, cancel)
    }

    fn complete(&mut self, _cancel: &CancellationToken) -> GgsResult<()> {
        self.flush_statement()?;
        self.writer.flush().map_err(io_error)
    }
}

impl MultiTableDataSink for SqlInsertSink {
    fn begin_table(
        &mut self,
        table: TableName<'_>,
        schema: &DataSchema,
        _cancel: &CancellationToken,
    ) -> GgsResult<()> {
        match table.quoted {
            Some(quoted) => self.begin(quoted, true, schema),
            None => self.begin(table.display, false, schema),
        }
    }

    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        self.write_rows(rows, cancel)
    }

    fn end_table(&mut self, _cancel: &CancellationToken) -> GgsResult<()> {
        self.flush_statement()
    }

    fn complete(&mut self, _cancel: &CancellationToken) -> GgsResult<()> {
        self.flush_statement()?;
        self.writer.flush().map_err(io_error)
    }
}

/// Splits a qualified name on the dots outside quotes.
fn split_qualified(name: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut close: Option<char> = None;
    for (i, c) in name.char_indices() {
        match close {
            Some(end) if c == end => close = None,
            Some(_) => {}
            None => match c {
                '"' => close = Some('"'),
                '`' => close = Some('`'),
                '[' => close = Some(']'),
                '.' => {
                    parts.push(name[start..i].trim());
                    start = i + 1;
                }
                _ => {}
            },
        }
    }
    parts.push(name[start..].trim());
    parts
}

/// Whether `part` is one identifier already quoted, and quoted well: wrapped in `"…"`, `` `…` ``
/// or `[…]`, with every closing quote inside doubled. A part that only starts and ends with a
/// quote (`"t"; DROP TABLE x; --"`) is not one, and is quoted whole like any other name.
fn is_quoted(part: &str) -> bool {
    let (open, close) = match part.chars().next() {
        Some('"') => ('"', '"'),
        Some('`') => ('`', '`'),
        Some('[') => ('[', ']'),
        _ => return false,
    };
    let Some(inner) = part
        .strip_prefix(open)
        .and_then(|rest| rest.strip_suffix(close))
    else {
        return false;
    };
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == close && chars.next() != Some(close) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_parts_keep_their_dots() {
        assert_eq!(split_qualified("dbo.orders"), vec!["dbo", "orders"]);
        assert_eq!(
            split_qualified("\"s.x\".\"a.b\""),
            vec!["\"s.x\"", "\"a.b\""]
        );
        assert_eq!(split_qualified("[a.b]"), vec!["[a.b]"]);
        assert!(is_quoted("\"a.b\"") && !is_quoted("ab"));
        // Quotes inside are doubled, or the part is not one quoted identifier.
        assert!(is_quoted("\"a\"\"b\"") && is_quoted("[a]]b]") && is_quoted("`a``b`"));
        assert!(!is_quoted("\"t\"; DROP TABLE x; --\""));
        assert!(!is_quoted("[a]; DROP TABLE x; --]"));
        assert!(!is_quoted("\""));
    }
}
