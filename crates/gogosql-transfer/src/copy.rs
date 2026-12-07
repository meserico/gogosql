//! The grid's "copy as": rows already in memory, written by a format into text for the clipboard.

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

/// Writes rows as text in one of [`COPY_FORMATS`]. The columns keep the names the grid shows,
/// made unique. SQL needs the context's dialect, and takes the context's source name as its table.
pub fn copy_rows_as(
    format_id: &str,
    columns: &[ResultColumn],
    rows: &[Vec<Value>],
    context: &TransferContext,
) -> GgsResult<String> {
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
            return Err(GgsError::other(format!(
                "Rows cannot be copied as '{other}'."
            )));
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
        // The rows go as they are when each has one value per column; only a selection with
        // ragged rows is copied, to pad or cut each to the header's width.
        let batch: std::borrow::Cow<'_, [Vec<Value>]> = if rows.iter().all(|r| r.len() == width) {
            std::borrow::Cow::Borrowed(rows)
        } else {
            std::borrow::Cow::Owned(
                rows.iter()
                    .map(|r| {
                        (0..width)
                            .map(|i| r.get(i).cloned().unwrap_or(Value::Null))
                            .collect()
                    })
                    .collect(),
            )
        };
        sink.write(&batch, &cancel)?;
        sink.complete(&cancel)?;
    }
    let bytes = std::mem::take(&mut *buffer.0.lock().unwrap_or_else(|e| e.into_inner()));
    String::from_utf8(bytes).map_err(|e| GgsError::other(e.to_string()))
}
