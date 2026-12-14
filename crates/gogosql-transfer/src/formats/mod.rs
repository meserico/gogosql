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

/// The most rows a worksheet holds, in Excel and in Calc.
pub(crate) const SHEET_MAX_ROWS: usize = 1_048_576;
/// The most columns a worksheet holds, in Excel and in Calc.
pub(crate) const SHEET_MAX_COLUMNS: usize = 16_384;

/// The one check of a worksheet's width, for every sheet writer: a wider table is refused rather
/// than written into a file the spreadsheet opens truncated.
pub(crate) fn check_sheet_columns(count: usize) -> gogosql_abstractions::GgsResult<()> {
    if count > SHEET_MAX_COLUMNS {
        return Err(crate::errors::TransferError::TooManyColumns {
            max: SHEET_MAX_COLUMNS,
            count,
        }
        .into());
    }
    Ok(())
}

/// The one check of a worksheet's height: `row` is the zero-based row about to be written.
pub(crate) fn check_sheet_row(row: usize) -> gogosql_abstractions::GgsResult<()> {
    if row >= SHEET_MAX_ROWS {
        return Err(crate::errors::TransferError::TooManyRows {
            max: SHEET_MAX_ROWS,
        }
        .into());
    }
    Ok(())
}

/// The one rule for the column names a file's header gives: a blank name becomes `columnN` (its
/// position), and names spelled alike ignoring case are made unique by suffixing `_2`, `_3`, ...,
/// since two headers spelled alike would key one column over the other. Every reader (CSV, fixed
/// width, Excel, Calc, JSON, XML, Parquet) and the shape of a query's result go through it.
pub(crate) fn unique_names(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut taken = std::collections::HashSet::new();
    names
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            let name = if name.trim().is_empty() {
                format!("column{}", index + 1)
            } else {
                name
            };
            let mut candidate = name.clone();
            let mut n = 2;
            while !taken.insert(candidate.to_lowercase()) {
                candidate = format!("{name}_{n}");
                n += 1;
            }
            candidate
        })
        .collect()
}

/// Whether a character can separate the fields of a delimited file both ways: one ASCII byte
/// (the reader needs one), and neither the quote nor a line break, which would make a file
/// nothing reads back. The one check the CSV reader and writer share.
pub(crate) fn check_delimiter(delimiter: char) -> gogosql_abstractions::GgsResult<u8> {
    if !delimiter.is_ascii()
        || matches!(delimiter, '"' | '\r' | '\n')
        || delimiter.is_ascii_alphanumeric()
    {
        return Err(crate::errors::TransferError::BadDelimiter(delimiter).into());
    }
    Ok(delimiter as u8)
}
