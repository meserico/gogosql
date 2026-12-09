//! The failures of imports, exports and copies that reach the user: one place owns each one's
//! code (`GGS-TRF-nnnn`) and localization key, so no transfer error is shown as a bare English
//! sentence.
//!
//! **Factory Method** (GoF): every variant builds its own [`GgsError`] through
//! [`From<TransferError>`]; call sites name what went wrong, never how it is rendered.

use gogosql_abstractions::{ErrorDetail, GgsError};

/// What went wrong in a transfer. Arguments that are localization keys (a format's display name)
/// are translated when the message is shown.
#[derive(Debug, Clone)]
pub enum TransferError {
    /// An export was started with no object to export.
    NoExportObjects,
    /// The format (its display-name key) cannot hold several tables in one file.
    OneTablePerFile(&'static str),
    /// A script was started with no object to script.
    NoScriptObjects,
    /// No column of the imported file maps onto the target table.
    NoMappedColumn,
    /// "Replace all rows" with "skip bad rows" on an engine without savepoints.
    ReplaceNeedsSavepoints,
    /// An upsert was asked of an engine that has none, or without mapped key columns.
    NoUpsert,
    /// The rejected-rows file could not be created or written.
    RejectedRowsFile { path: String, detail: String },
    /// Rows were to be copied to the clipboard in a format that has no clipboard form.
    CopyFormatUnknown(String),
    /// Rows copied for the clipboard made a text larger than the limit, in bytes.
    CopyTooLarge(u64),
    /// A saved export names a format that is not registered any more.
    SavedFormatMissing(String),
    /// A database copy in upsert mode, into a table without a primary key.
    UpsertNeedsKey(String),
    /// An upsert keyed on a column the target never takes a value for (an Oracle identity
    /// generated ALWAYS, a computed column).
    UpsertKeyNotWritable(String),
    /// The writer of a database copy stopped; its own error is reported with this one.
    TargetStopped,
    /// The rows were copied, but the target's constraint checks could not be switched back on.
    ConstraintsNotRestored { table: String, detail: String },
    /// A worksheet holds at most `max` columns.
    TooManyColumns { max: usize, count: usize },
    /// A worksheet holds at most `max` rows.
    TooManyRows { max: usize },
    /// Repeated cells expand one row of a sheet past the byte budget.
    RowExpandsTooMuch { bytes: usize },
    /// Fixed-width text read without declared widths.
    FixedWidthsMissing,
    /// More fixed widths declared than columns exported.
    FixedWidthsTooMany { declared: usize, columns: usize },
    /// An element name in the XML settings is not a valid name.
    XmlElementName(String),
    /// A delimiter that is not one ASCII character.
    BadDelimiter(char),
    /// A Parquet file must have at least one column.
    ParquetNoColumns,
    /// Parquet list columns have no table form.
    ParquetRepeatedColumns,
    /// A Parquet row group says it has more rows than its columns hold.
    ParquetRowGroupDamaged(usize),
    /// A JSON record (1-based) is not an object, so it has no named columns to map.
    JsonRecordNotObject(u64),
    /// Rows could not be buffered to a temporary file.
    SpoolFailed(String),
    /// The format (its display-name key) is only written, never read.
    WriteOnlyFormat(&'static str),
    /// A SQL script needs a known engine to quote for.
    ScriptNeedsEngine,
    /// The file is not a valid file of the format (its display-name key).
    FileNotValid {
        format: &'static str,
        detail: String,
    },
    /// A value cannot be stored in the Parquet column chosen for it without changing it.
    ParquetValueLossy { column: String, value: String },
    /// A table of a structure script for which the engine gave neither a design nor a CREATE
    /// statement.
    ScriptNoDefinition,
    /// The engine cannot write the definition of an object of this kind (a view or a routine).
    ScriptKindUnsupported,
    /// Objects of this kind (a sequence, a trigger, an index…) are never put in a structure
    /// script.
    ScriptKindNotScripted,
    /// A database copy whose target is its own source table (same connection, schema and
    /// name): preparing the target would empty or drop the rows before they are read.
    CopyIntoSource(String),
    /// The thread reading a workbook stopped without finishing (it failed unexpectedly), so the
    /// rows read are not the whole sheet.
    SheetReaderStopped,
    /// A JSON record (1-based) is longer than the most bytes one record may take.
    JsonRecordTooLarge { record: u64, max: usize },
    /// A Parquet decimal column declares a scale outside what its precision allows.
    ParquetDecimalScale { column: String, scale: i32 },
    /// A row of a delimited file without a header has more fields than the first row.
    CsvRowTooWide { line: u64, columns: usize },
    /// Anything else that stops a transfer: the technical detail is shown as the argument.
    Failed(String),
}

impl From<TransferError> for GgsError {
    fn from(error: TransferError) -> Self {
        use TransferError as E;
        let detail = |code: &str, key: &str| ErrorDetail::new(key).code(code);
        let built = match error {
            E::NoExportObjects => detail("GGS-TRF-0006", "Error_ExportNoObjects"),
            E::OneTablePerFile(format) => {
                detail("GGS-TRF-0007", "Error_FormatOneTablePerFile").arg(format)
            }
            E::NoScriptObjects => detail("GGS-TRF-0008", "Error_ScriptNoObjects"),
            E::NoMappedColumn => detail("GGS-TRF-0009", "Error_ImportNoMappedColumn"),
            E::ReplaceNeedsSavepoints => {
                detail("GGS-TRF-0010", "Error_ImportReplaceNeedsSavepoints")
            }
            E::NoUpsert => detail("GGS-TRF-0011", "Error_ImportNoUpsert"),
            E::RejectedRowsFile { path, detail: d } => {
                detail("GGS-TRF-0012", "Error_RejectedRowsFileFailed")
                    .arg(&path)
                    .technical(format!("{path}: {d}"))
            }
            E::CopyFormatUnknown(id) => detail("GGS-TRF-0013", "Error_CopyFormatUnknown").arg(id),
            E::CopyTooLarge(max) => detail(crate::copy::COPY_TOO_LARGE_CODE, "Error_CopyTooLarge")
                .arg(max / (1024 * 1024)),
            E::SavedFormatMissing(id) => detail("GGS-TRF-0014", "Error_SavedExportFormatMissing")
                .technical(format!(
                    "The format '{id}' of the saved export is not registered."
                )),
            E::UpsertNeedsKey(table) => {
                detail("GGS-TRF-0015", "Error_CopyUpsertNeedsKey").arg(table)
            }
            E::TargetStopped => detail("GGS-TRF-0016", "Error_CopyTargetStopped"),
            E::ConstraintsNotRestored { table, detail: d } => {
                detail("GGS-TRF-0017", "Error_CopyConstraintsNotRestored")
                    .arg(&table)
                    .technical(format!(
                        "Switching the constraint checks of {table} back on failed: {d}"
                    ))
            }
            E::TooManyColumns { max, count } => detail("GGS-TRF-0018", "Error_SheetTooManyColumns")
                .arg(max)
                .arg(count),
            E::TooManyRows { max } => detail("GGS-TRF-0019", "Error_SheetTooManyRows").arg(max),
            E::RowExpandsTooMuch { bytes } => {
                detail("GGS-TRF-0020", "Error_SheetRowExpandsTooMuch").arg(bytes)
            }
            E::FixedWidthsMissing => detail("GGS-TRF-0021", "Error_FixedWidthsMissing"),
            E::FixedWidthsTooMany { declared, columns } => {
                detail("GGS-TRF-0022", "Error_FixedWidthsTooMany")
                    .arg(declared)
                    .arg(columns)
            }
            E::XmlElementName(name) => {
                detail("GGS-TRF-0023", "Error_XmlElementNameInvalid").arg(name)
            }
            E::BadDelimiter(c) => detail("GGS-TRF-0024", "Error_BadDelimiter").arg(c),
            E::ParquetNoColumns => detail("GGS-TRF-0025", "Error_ParquetNoColumns"),
            E::ParquetRepeatedColumns => detail("GGS-TRF-0026", "Error_ParquetRepeatedColumns"),
            E::ParquetRowGroupDamaged(group) => {
                detail("GGS-TRF-0027", "Error_ParquetRowGroupDamaged").arg(group)
            }
            E::JsonRecordNotObject(record) => {
                detail("GGS-TRF-0034", "Error_JsonRecordNotObject").arg(record)
            }
            E::SpoolFailed(d) => detail("GGS-TRF-0028", "Error_TransferSpoolFailed").technical(d),
            E::WriteOnlyFormat(format) => {
                detail("GGS-TRF-0029", "Error_FormatWriteOnly").arg(format)
            }
            E::ScriptNeedsEngine => detail("GGS-TRF-0030", "Error_SqlScriptNeedsEngine"),
            E::FileNotValid { format, detail: d } => detail("GGS-TRF-0031", "Error_FileNotValid")
                .arg(format)
                .arg(&d)
                .technical(d),
            E::ParquetValueLossy { column, value } => {
                detail("GGS-TRF-0032", "Error_ParquetValueLossy")
                    .arg(column)
                    .arg(value)
            }
            E::UpsertKeyNotWritable(column) => {
                detail("GGS-TRF-0033", "Error_UpsertKeyNotWritable").arg(column)
            }
            E::ScriptNoDefinition => detail("GGS-TRF-0035", "Error_ScriptNoDefinition")
                .technical("The engine gave no definition for it."),
            E::ScriptKindUnsupported => detail("GGS-TRF-0036", "Error_ScriptKindUnsupported")
                .technical("This engine does not script objects of this kind."),
            E::ScriptKindNotScripted => detail("GGS-TRF-0037", "Error_ScriptKindNotScripted")
                .technical("Objects of this kind are not scripted."),
            E::CopyIntoSource(table) => detail("GGS-TRF-0038", "Error_CopyIntoSource")
                .arg(&table)
                .technical(format!(
                    "{table} is both the source and the target of the copy."
                )),
            E::SheetReaderStopped => detail("GGS-TRF-0039", "Error_SheetReaderStopped")
                .technical("The workbook reader stopped before the end of the sheet."),
            E::JsonRecordTooLarge { record, max } => {
                detail("GGS-TRF-0040", "Error_JsonRecordTooLarge")
                    .arg(record)
                    .arg(max)
            }
            E::ParquetDecimalScale { column, scale } => {
                detail("GGS-TRF-0041", "Error_ParquetDecimalScale")
                    .arg(column)
                    .arg(scale)
            }
            E::CsvRowTooWide { line, columns } => detail("GGS-TRF-0042", "Error_CsvRowTooWide")
                .arg(line)
                .arg(columns),
            E::Failed(d) => detail("GGS-TRF-0100", "Error_TransferFailed")
                .arg(&d)
                .technical(d),
        };
        GgsError::detailed(built)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_has_a_code_and_a_key() {
        let error: GgsError = TransferError::NoMappedColumn.into();
        match error {
            GgsError::Detailed(d) => {
                assert_eq!(d.code.as_deref(), Some("GGS-TRF-0009"));
                assert_eq!(d.message_key, "Error_ImportNoMappedColumn");
            }
            other => panic!("{other:?}"),
        }
    }
}
