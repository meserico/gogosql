//! The grid's "copy as": rows already in memory, written by a format into text for the clipboard.

use crate::errors::TransferError;
use crate::format::{DataFormat, TransferContext};
use crate::formats::{CsvDataFormat, JsonDataFormat, MarkdownDataFormat, SqlInsertDataFormat};
use crate::service::schema_of;
use gogosql_abstractions::{CancellationToken, GgsError, GgsResult, ResultColumn, Value};
use gogosql_data::DriverColumn;
use std::io::Write;
use std::sync::{Arc, Mutex};

/// The formats rows can be copied as: tab-separated text (what spreadsheets paste), CSV, JSON,
/// a Markdown table and SQL INSERT statements.
pub const COPY_FORMATS: &[&str] = &["tsv", "csv", "json", "markdown", "sql"];

/// A writer whose bytes stay readable after the sink that owns it is dropped.
#[derive(Clone, Default)]
struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for SharedBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // A poisoned lock only means another writer panicked mid-write; the bytes are still ours.
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// How many rows are handed to a format at once: only this many are copied into owned values.
const COPY_BATCH: usize = 1024;

/// Writes rows as text in one of [`COPY_FORMATS`]. The columns keep the names the grid shows,
/// made unique. SQL needs the context's dialect, and takes the context's source name as its table.
///
/// The rows are borrowed (each one an iterator over its values, a projection of the caller's
/// rows included) and reach the format in batches of [`COPY_BATCH`], so at most one batch is ever
/// copied; each row is padded or cut to the header's width. With `max_bytes`, a text growing past
/// it stops the copy with [`TransferError::CopyTooLarge`] (see [`is_copy_too_large`]).
pub fn copy_rows_as<'a, R>(
    format_id: &str,
    columns: &[ResultColumn],
    rows: impl IntoIterator<Item = R>,
    context: &TransferContext,
    max_bytes: Option<usize>,
) -> GgsResult<String>
where
    R: IntoIterator<Item = &'a Value>,
{
    let (format, mut options): (&dyn DataFormat, _) = match format_id.to_ascii_lowercase().as_str()
    {
        "tsv" => {
            let mut options = CsvDataFormat.create_options();
            options.set(crate::formats::csv::DELIMITER_SETTING, "\\t");
            (&CsvDataFormat, options)
        }
        "csv" => (&CsvDataFormat, CsvDataFormat.create_options()),
        "json" => (&JsonDataFormat, JsonDataFormat.create_options()),
        "markdown" | "md" => (&MarkdownDataFormat, MarkdownDataFormat.create_options()),
        "sql" => (&SqlInsertDataFormat, SqlInsertDataFormat.create_options()),
        other => {
            return Err(TransferError::CopyFormatUnknown(other.to_string()).into());
        }
    };
    // The clipboard takes text, never a byte order mark.
    if format.id().0 == "csv" {
        options.set(crate::formats::csv::ENCODING_SETTING, "utf-8");
    }
    let driver_columns: Vec<DriverColumn> = columns
        .iter()
        .map(|c| DriverColumn::new(c.name.clone(), c.engine_type_name.clone(), c.kind))
        .collect();
    let schema = schema_of(&driver_columns, true);
    let width = schema.columns.len();
    let buffer = SharedBuffer::default();
    let cancel = CancellationToken::new();
    {
        let mut sink = format.create_sink(Box::new(buffer.clone()), &options, context)?;
        sink.start(&schema, &cancel)?;
        let mut batch: Vec<Vec<Value>> = Vec::with_capacity(COPY_BATCH);
        let mut rows = rows.into_iter().peekable();
        while rows.peek().is_some() {
            batch.clear();
            batch.extend(rows.by_ref().take(COPY_BATCH).map(|row| {
                let mut values: Vec<Value> = row.into_iter().take(width).cloned().collect();
                values.resize(width, Value::Null);
                values
            }));
            sink.write(&batch, &cancel)?;
            if let Some(max) = max_bytes
                && buffer.0.lock().unwrap_or_else(|e| e.into_inner()).len() > max
            {
                return Err(TransferError::CopyTooLarge(max as u64).into());
            }
        }
        sink.complete(&cancel)?;
    }
    let bytes = std::mem::take(&mut *buffer.0.lock().unwrap_or_else(|e| e.into_inner()));
    let text = String::from_utf8(bytes)
        .map_err(|e| GgsError::from(TransferError::Failed(e.to_string())))?;
    match max_bytes {
        Some(max) if text.len() > max => Err(TransferError::CopyTooLarge(max as u64).into()),
        _ => Ok(text),
    }
}

/// The code [`TransferError::CopyTooLarge`] carries.
pub const COPY_TOO_LARGE_CODE: &str = "GGS-TRF-0043";

/// Whether a copy failed only for being larger than its limit (rather than for its format).
pub fn is_copy_too_large(error: &GgsError) -> bool {
    matches!(error, GgsError::Detailed(d) if d.code.as_deref() == Some(COPY_TOO_LARGE_CODE))
}
