//! The nine transfer formats, each a [`crate::DataFormat`] strategy.

pub mod csv;
pub mod excel;
pub mod fixed_width;
pub mod html;
pub mod json;
pub mod markdown;
pub mod ods;
pub mod parquet;
pub(crate) mod sheet_stream;
pub mod sql_insert;
pub mod xml;

pub use self::csv::CsvDataFormat;
pub use self::excel::ExcelDataFormat;
pub use self::fixed_width::FixedWidthDataFormat;
pub use self::html::HtmlDataFormat;
pub use self::json::JsonDataFormat;
pub use self::markdown::MarkdownDataFormat;
pub use self::ods::OpenDocumentSpreadsheetFormat;
pub use self::parquet::ParquetDataFormat;
pub use self::sql_insert::SqlInsertDataFormat;
pub use self::xml::XmlDataFormat;
