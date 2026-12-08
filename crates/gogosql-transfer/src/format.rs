//! The contracts every transfer format implements.
//!
//! Strategy: a [`DataFormat`] is one interchangeable way of turning rows into a file and back.
//! The wizard, the export pipeline and the grid's "copy as" never know which format they hold;
//! they ask it for a [`DataSource`] or a [`DataSink`] and move batches of rows through it.

pub(crate) use crate::errors::TransferError;
use gogosql_abstractions::{
    CancellationToken, DataRow, DataSchema, FormatId, FormatOptions, GgsError, GgsResult,
};
use gogosql_sql::Dialect;
use std::io::{Read, Seek, Write};
use std::sync::Arc;

/// A readable, seekable byte stream a source takes ownership of.
pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

/// The stream a source reads.
pub type Input = Box<dyn ReadSeek>;

/// The stream a sink writes; the sink owns it and drops it once complete.
pub type Output = Box<dyn Write + Send>;

/// What a format may need to know about the database at the other end of the transfer. Most
/// formats ignore it; a generated SQL script cannot, because quoting rules differ enough between
/// engines that one script would be wrong somewhere.
#[derive(Clone, Default)]
pub struct TransferContext {
    /// The dialect of the session being read from or written to.
    pub dialect: Option<Arc<dyn Dialect>>,
    /// The name of the object the rows come from, unquoted, for a format that names it in what it
    /// writes; `None` when the rows come from a query or from a file.
    pub source_name: Option<String>,
    /// The same object's name as its engine quotes it, schema included (`"dbo"."orders"`), for a
    /// format that writes it back as SQL. `None` when only the display name is known: that one is
    /// then taken as a single identifier, since a dot in it may belong to the table's own name.
    pub source_qualified_name: Option<String>,
    /// At most this many rows will be read (the import preview): a reader that would otherwise
    /// load a whole sheet before handing out the first row stops after them. `None` reads all.
    pub row_limit: Option<usize>,
}

impl TransferContext {
    /// A transfer with no database at either end.
    pub fn none() -> Self {
        Self::default()
    }

    pub fn with_dialect(dialect: Arc<dyn Dialect>) -> Self {
        Self {
            dialect: Some(dialect),
            ..Self::default()
        }
    }
}

impl std::fmt::Debug for TransferContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferContext")
            .field("dialect", &self.dialect.as_ref().map(|d| d.provider_id()))
            .field("source_name", &self.source_name)
            .field("source_qualified_name", &self.source_qualified_name)
            .field("row_limit", &self.row_limit)
            .finish()
    }
}

/// Reads rows from a file.
pub trait DataSource: Send {
    /// Reads the shape of the data before any row is produced.
    fn read_schema(&mut self, cancel: &CancellationToken) -> GgsResult<DataSchema>;

    /// Reads the next batch of at most `batch_size` rows; `None` once the file is exhausted.
    fn read_batch(
        &mut self,
        batch_size: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<DataRow>>>;

    /// Iterator: streams the rows in batches.
    fn batches<'a>(&'a mut self, batch_size: usize, cancel: &'a CancellationToken) -> Batches<'a>
    where
        Self: Sized,
    {
        Batches {
            source: self,
            batch_size,
            cancel,
            done: false,
        }
    }
}

/// Iterator over the batches of a [`DataSource`]; stops after the first error.
pub struct Batches<'a> {
    source: &'a mut dyn DataSource,
    batch_size: usize,
    cancel: &'a CancellationToken,
    done: bool,
}

impl<'a> Batches<'a> {
    /// Iterates any source, including a boxed one.
    pub fn of(
        source: &'a mut dyn DataSource,
        batch_size: usize,
        cancel: &'a CancellationToken,
    ) -> Self {
        Self {
            source,
            batch_size,
            cancel,
            done: false,
        }
    }
}

impl Iterator for Batches<'_> {
    type Item = GgsResult<Vec<DataRow>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.source.read_batch(self.batch_size.max(1), self.cancel) {
            Ok(Some(rows)) => Some(Ok(rows)),
            Ok(None) => {
                self.done = true;
                None
            }
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

/// Writes rows to a file.
pub trait DataSink: Send {
    /// Writes the header, if the format has one, before any row.
    fn start(&mut self, schema: &DataSchema, cancel: &CancellationToken) -> GgsResult<()>;
    /// Writes a batch of rows.
    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()>;
    /// Finishes the file, writing any trailer the format requires, and flushes it.
    fn complete(&mut self, cancel: &CancellationToken) -> GgsResult<()>;
}

/// The name of a table a multi-table sink starts: the display name (a sheet's title, a script's
/// comment) and, when known, the engine-quoted qualified name a SQL script inserts into. One type
/// owns the rule, so every caller hands a sink both and no sink has to guess from the display
/// name whether a dot separates a schema or belongs to the table's own name.
#[derive(Debug, Clone, Copy)]
pub struct TableName<'a> {
    pub display: &'a str,
    /// Quoted part by part (`"dbo"."sales.2024"`): split only on the dots outside quotes.
    pub quoted: Option<&'a str>,
}

impl<'a> TableName<'a> {
    /// A name known only for display: a SQL script takes it as one identifier, dots and all.
    pub fn display(display: &'a str) -> Self {
        Self {
            display,
            quoted: None,
        }
    }

    /// The name of an export's source: a table has its quoted name, a query only a display name.
    pub fn of(source: &'a gogosql_abstractions::ExportSource) -> Self {
        match source {
            gogosql_abstractions::ExportSource::Table {
                qualified_name,
                display_name,
            } => Self {
                display: display_name,
                quoted: Some(qualified_name)
                    .filter(|q| !q.trim().is_empty())
                    .map(String::as_str),
            },
            gogosql_abstractions::ExportSource::Query { display_name, .. } => {
                Self::display(display_name)
            }
        }
    }
}

/// Writes several tables into one file: a sheet each in a workbook, a block each in a script.
pub trait MultiTableDataSink: Send {
    /// Starts the next table, writing its header if the format has one.
    fn begin_table(
        &mut self,
        table: TableName<'_>,
        schema: &DataSchema,
        cancel: &CancellationToken,
    ) -> GgsResult<()>;
    /// Writes a batch of rows into the current table.
    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()>;
    /// Finishes the current table.
    fn end_table(&mut self, cancel: &CancellationToken) -> GgsResult<()>;
    /// Finishes the file.
    fn complete(&mut self, cancel: &CancellationToken) -> GgsResult<()>;
}

/// One transfer format. Formats are registered explicitly and the wizard is generated from what
/// they declare, so adding a format needs no change to the wizard itself.
pub trait DataFormat: Send + Sync {
    /// The stable, lower-case identifier, for example `csv`.
    fn id(&self) -> FormatId;
    /// The localization key of the format name shown in the wizard.
    fn display_name_key(&self) -> &'static str;
    /// The file extensions this format uses, with their dot, the first being the default.
    fn extensions(&self) -> &'static [&'static str];
    fn can_read(&self) -> bool;
    fn can_write(&self) -> bool;
    /// Whether a file of this format is text, which can be put on the clipboard as it is. A
    /// workbook or a Parquet file is binary: its bytes read as text would be garbage.
    fn is_text(&self) -> bool {
        true
    }
    /// Whether one file of this format can hold several tables. Most hold one: a CSV file has no
    /// place for a second header.
    fn can_write_several_tables(&self) -> bool {
        false
    }
    /// A fresh set of options with the format's defaults.
    fn create_options(&self) -> FormatOptions;
    /// Creates a reader over a stream; the source takes ownership of it.
    fn open_source(
        &self,
        input: Input,
        options: &FormatOptions,
        context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSource>>;
    /// Creates a writer over a stream; the sink takes ownership of it.
    fn create_sink(
        &self,
        output: Output,
        options: &FormatOptions,
        context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSink>>;
    /// Creates a writer putting several tables into one file.
    fn create_multi_table_sink(
        &self,
        _output: Output,
        _options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn MultiTableDataSink>> {
        Err(not_supported(format!(
            "The '{}' format holds one table per file.",
            self.id().0
        )))
    }
    /// The default extension, with its dot.
    fn default_extension(&self) -> &'static str {
        self.extensions().first().copied().unwrap_or("")
    }
}

/// The error a format raises for something it does not do.
pub fn not_supported(message: impl Into<String>) -> GgsError {
    crate::errors::TransferError::Failed(message.into()).into()
}

/// The error raised for an operation in the wrong state or with unusable input.
pub fn invalid_operation(message: impl Into<String>) -> GgsError {
    crate::errors::TransferError::Failed(message.into()).into()
}

/// The error raised when a file is not a valid file of its format (`format` is the format's
/// display-name key), with the parser's own explanation as the detail.
pub(crate) fn file_not_valid(format: &'static str, error: impl std::fmt::Display) -> GgsError {
    crate::errors::TransferError::FileNotValid {
        format,
        detail: error.to_string(),
    }
    .into()
}

/// Maps a format library's error into the application's.
pub(crate) fn io_error(error: impl std::fmt::Display) -> GgsError {
    GgsError::io(error.to_string())
}

/// Reads an option as a single character; a tab cannot be typed into a text box, so it is written
/// as an escape and expanded here.
pub fn option_character(options: &FormatOptions, name: &str, fallback: char) -> char {
    let text = options.text(name, "");
    if text == "\\t" {
        return '\t';
    }
    text.chars().next().unwrap_or(fallback)
}

/// Reads an option as a flag: `true`/`false`, any case,
/// surrounding spaces allowed.
pub fn option_flag(options: &FormatOptions, name: &str, fallback: bool) -> bool {
    match options.get(name).map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if v == "true" => true,
        Some(v) if v == "false" => false,
        _ => fallback,
    }
}

/// Builds the options of a format from its settings.
pub(crate) fn options(settings: Vec<gogosql_abstractions::FormatSetting>) -> FormatOptions {
    FormatOptions { settings }
}

/// Fails when the token is cancelled.
pub(crate) fn check(cancel: &CancellationToken) -> GgsResult<()> {
    cancel.check()
}

/// Takes up to `size` rows out of a fully loaded list, from a cursor.
pub(crate) fn next_slice(
    rows: &mut std::vec::IntoIter<DataRow>,
    size: usize,
    cancel: &CancellationToken,
) -> GgsResult<Option<Vec<DataRow>>> {
    let mut batch = Vec::with_capacity(size.min(4096));
    for row in rows.by_ref() {
        check(cancel)?;
        batch.push(row);
        if batch.len() >= size {
            break;
        }
    }
    Ok(if batch.is_empty() { None } else { Some(batch) })
}
