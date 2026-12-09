//! Moving rows between a database and files: the formats (Strategy), their registry, the column
//! type inferrer, the export catalogue and the [`TransferService`] facade that runs exports,
//! scripts, previews and imports on a connection of their own.

pub mod catalogue;
pub mod colors;
pub mod copy;
pub mod db_copy;
pub mod encoding;
pub mod endpoint;
pub mod errors;
pub mod format;
pub mod formats;
pub mod inference;
pub mod insertable;
pub mod registry;
pub mod saved;
pub mod service;
mod spool;
pub mod text;

pub use catalogue::export_catalogue;
pub use colors::ExportColors;
pub use copy::{COPY_FORMATS, COPY_TOO_LARGE_CODE, copy_rows_as, is_copy_too_large};
pub use endpoint::{CatalogueSource, TransferEndpoint};
pub use errors::TransferError;
pub use format::{
    Batches, DataFormat, DataSink, DataSource, Input, MultiTableDataSink, Output, ReadSeek,
    TableName, TransferContext,
};
pub use formats::{
    CsvDataFormat, ExcelDataFormat, FixedWidthDataFormat, HtmlDataFormat, JsonDataFormat,
    MarkdownDataFormat, OpenDocumentSpreadsheetFormat, ParquetDataFormat, SqlInsertDataFormat,
    XmlDataFormat,
};
pub use inference::infer as infer_column_types;
pub use registry::{FormatRegistry, default_formats};
pub use service::{
    ExportBatchRequest, ExportBatchResult, ExportErrorPolicy, ExportExistingFilePolicy,
    ExportRequest, ExportResult, ExportScriptRequest, ExportScriptResult, ImportRequest,
    ScriptedObjectResult, TransferService, export_result_set, file_names_for,
    fresh_rejected_rows_path,
};
