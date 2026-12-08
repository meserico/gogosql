//! The two ODBC calls `odbc-api` does not wrap: `SQLStatistics` (a table's indexes) and the
//! string fields of `SQLColAttribute` (where a result column comes from), and the reading of
//! every catalogue result set in the system's wide encoding.
//!
//! **Adapter** (GoF): both are exposed as safe functions over the handles `odbc-api` already
//! owns. The text encoding matches the one `odbc-api` is built with ([`text`], and the `wide`
//! and `iodbc` features in Cargo.toml): UTF-16 entry points with unixODBC and Windows, narrow
//! (UTF-8) ones with macOS's iODBC, whose wide characters are 32-bit.

use crate::driver::map_error;
use gogosql_abstractions::{GgsError, GgsResult};
use odbc_api::handles::{Record, Statement, StatementImpl};
use odbc_api::sys::{Desc, HStmt, Len, Pointer, SqlReturn};
use odbc_api::{Connection, Cursor, CursorImpl};

/// The one place that knows how ODBC text is encoded on this system: the character unit, the
/// matching entry points and the conversions.
pub(crate) mod text {
    use odbc_api::sys::{Desc, HStmt, Len, Pointer, SqlReturn};

    #[cfg(not(target_os = "macos"))]
    pub type Unit = u16;
    #[cfg(target_os = "macos")]
    pub type Unit = u8;

    // The symbols come from the driver manager `odbc-sys` already links (odbc32, odbc, iodbc).
    unsafe extern "system" {
        #[cfg_attr(not(target_os = "macos"), link_name = "SQLStatisticsW")]
        #[cfg_attr(target_os = "macos", link_name = "SQLStatistics")]
        pub fn sql_statistics(
            statement: HStmt,
            catalog: *const Unit,
            catalog_length: i16,
            schema: *const Unit,
            schema_length: i16,
            table: *const Unit,
            table_length: i16,
            unique: u16,
            reserved: u16,
        ) -> SqlReturn;
    }

    /// `SQLColAttribute` in this system's encoding.
    ///
    /// # Safety
    /// As the ODBC function: a statement with an open result set and a buffer of `length` bytes.
    pub unsafe fn col_attribute(
        statement: HStmt,
        column: u16,
        field: Desc,
        buffer: Pointer,
        length: i16,
        written: *mut i16,
        numeric: *mut Len,
    ) -> SqlReturn {
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        unsafe {
            #[cfg(not(target_os = "macos"))]
            {
                odbc_api::sys::SQLColAttributeW(
                    statement, column, field, buffer, length, written, numeric,
                )
            }
            #[cfg(target_os = "macos")]
            {
                odbc_api::sys::SQLColAttribute(
                    statement, column, field, buffer, length, written, numeric,
                )
            }
        }
    }

    /// `SQLGetInfo` for a `SQLUSMALLINT` item; `None` when the driver does not answer.
    pub fn info_u16(connection: odbc_api::sys::HDbc, item: odbc_api::sys::InfoType) -> Option<u16> {
        let mut value: u16 = 0;
        // SAFETY: a valid connection handle and a buffer of the item's documented size.
        let ret = unsafe {
            #[cfg(not(target_os = "macos"))]
            {
                odbc_api::sys::SQLGetInfoW(
                    connection,
                    item,
                    (&mut value as *mut u16).cast(),
                    2,
                    std::ptr::null_mut(),
                )
            }
            #[cfg(target_os = "macos")]
            {
                odbc_api::sys::SQLGetInfo(
                    connection,
                    item,
                    (&mut value as *mut u16).cast(),
                    2,
                    std::ptr::null_mut(),
                )
            }
        };
        matches!(ret, SqlReturn::SUCCESS | SqlReturn::SUCCESS_WITH_INFO).then_some(value)
    }

    /// `SQLGetInfo` for a text item, in this system's encoding; `None` when the driver does not
    /// answer.
    pub fn info_text(
        connection: odbc_api::sys::HDbc,
        item: odbc_api::sys::InfoType,
    ) -> Option<String> {
        let mut buffer: Vec<Unit> = vec![0; 128];
        loop {
            let mut written: i16 = 0;
            let capacity = i16::try_from(buffer.len() * UNIT_BYTES).unwrap_or(i16::MAX);
            // SAFETY: a live connection handle and a buffer of `capacity` bytes.
            let ret = unsafe {
                #[cfg(not(target_os = "macos"))]
                {
                    odbc_api::sys::SQLGetInfoW(
                        connection,
                        item,
                        buffer.as_mut_ptr().cast(),
                        capacity,
                        &mut written,
                    )
                }
                #[cfg(target_os = "macos")]
                {
                    odbc_api::sys::SQLGetInfo(
                        connection,
                        item,
                        buffer.as_mut_ptr().cast(),
                        capacity,
                        &mut written,
                    )
                }
            };
            if ret != SqlReturn::SUCCESS && ret != SqlReturn::SUCCESS_WITH_INFO {
                return None;
            }
            let units = usize::try_from(written).unwrap_or(0) / UNIT_BYTES;
            // Truncated: room for the whole text and its terminator, once.
            if units >= buffer.len() && buffer.len() < 4096 {
                buffer = vec![0; units + 1];
                continue;
            }
            return Some(decode(&buffer[..units.min(buffer.len())]));
        }
    }

    pub fn encode(text: &str) -> Vec<Unit> {
        #[cfg(not(target_os = "macos"))]
        {
            text.encode_utf16().collect()
        }
        #[cfg(target_os = "macos")]
        {
            text.as_bytes().to_vec()
        }
    }

    pub fn decode(units: &[Unit]) -> String {
        #[cfg(not(target_os = "macos"))]
        {
            String::from_utf16_lossy(units)
        }
        #[cfg(target_os = "macos")]
        {
            String::from_utf8_lossy(units).into_owned()
        }
    }

    /// Reads a text field in this system's encoding into `buffer`; `false` for NULL.
    pub fn fetch(
        row: &mut odbc_api::CursorRow<'_>,
        column: u16,
        buffer: &mut Vec<Unit>,
    ) -> Result<bool, odbc_api::Error> {
        #[cfg(not(target_os = "macos"))]
        {
            row.get_wide_text(column, buffer)
        }
        #[cfg(target_os = "macos")]
        {
            row.get_text(column, buffer)
        }
    }

    /// Bytes in one character unit.
    pub const UNIT_BYTES: usize = std::mem::size_of::<Unit>();
}

/// `SQL_INDEX_ALL`: unique and non-unique indexes.
const SQL_INDEX_ALL: u16 = 1;
/// `SQL_QUICK`: cardinality and pages only if readily available; they are not used.
const SQL_QUICK: u16 = 0;
/// `SQL_TABLE_STAT` in the TYPE column: the row describes the table, not an index.
const SQL_TABLE_STAT: i16 = 0;

/// One column of one index, as `SQLStatistics` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatisticsRow {
    pub index_name: String,
    pub is_unique: bool,
    pub ordinal: i16,
    pub column: String,
    pub is_descending: bool,
    /// The index's filter condition (`WHERE …`), where the driver reports one.
    pub filter: Option<String>,
}

fn succeeded(ret: SqlReturn) -> bool {
    ret == SqlReturn::SUCCESS || ret == SqlReturn::SUCCESS_WITH_INFO
}

/// The driver's first diagnostic on `statement`, as the application's database error.
fn statement_error(statement: &StatementImpl<'_>, function: &'static str) -> GgsError {
    let mut record = Record::with_capacity(512);
    if record.fill_from(statement, 1) {
        return map_error(odbc_api::Error::Diagnostics { record, function });
    }
    GgsError::database(format!("{function} failed without a diagnostic."))
}

fn length(text: &[text::Unit]) -> i16 {
    i16::try_from(text.len()).unwrap_or(i16::MAX)
}

/// The index columns of `table` (catalogue and schema as the driver names them; empty for
/// none), in index and key order, without table statistics rows ([`index_rows`]).
pub fn statistics(
    connection: &Connection<'_>,
    catalog: &str,
    schema: &str,
    table: &str,
) -> GgsResult<Vec<StatisticsRow>> {
    let statement = connection.preallocate().map_err(map_error)?.into_handle();
    let (catalog, schema, table) = (
        text::encode(catalog),
        text::encode(schema),
        text::encode(table),
    );
    // SAFETY: the handle is a freshly allocated statement owned by `statement`; the buffers
    // outlive the call and their lengths are given in characters, as SQLStatistics expects.
    let ret = unsafe {
        text::sql_statistics(
            statement.as_sys(),
            catalog.as_ptr(),
            length(&catalog),
            schema.as_ptr(),
            length(&schema),
            table.as_ptr(),
            length(&table),
            SQL_INDEX_ALL,
            SQL_QUICK,
        )
    };
    if !succeeded(ret) {
        return Err(statement_error(&statement, "SQLStatistics"));
    }
    // SAFETY: the statement now has an open result set, which is what a cursor wraps.
    let cursor = unsafe { CursorImpl::new(statement) };
    // NON_UNIQUE, INDEX_NAME, TYPE, ORDINAL_POSITION, COLUMN_NAME, ASC_OR_DESC.
    let rows = catalogue_rows(cursor, &[4, 6, 7, 8, 9, 10, 13])?;
    Ok(index_rows(rows))
}

/// The index rows of `SQLStatistics` (fields 4, 6, 7, 8, 9, 10 and 13), without the table
/// statistics row and unnamed rows. A part's column may be empty (an expression the driver cannot
/// spell) or an expression's text, and an index may carry a filter: the catalogue decides what
/// each means ([`crate::catalog::group_indexes`]).
pub fn index_rows(rows: Vec<Vec<Option<String>>>) -> Vec<StatisticsRow> {
    rows.into_iter()
        .filter_map(|row| {
            let [non_unique, index_name, kind, ordinal, column, order, filter] =
                <[Option<String>; 7]>::try_from(row).ok()?;
            let index_name = index_name.unwrap_or_default();
            if number(&kind).unwrap_or(-1) == i64::from(SQL_TABLE_STAT) || index_name.is_empty() {
                return None;
            }
            Some(StatisticsRow {
                index_name,
                is_unique: matches!(
                    non_unique.as_deref().map(str::trim),
                    Some("0" | "f" | "false" | "FALSE")
                ),
                ordinal: number(&ordinal)
                    .and_then(|n| i16::try_from(n).ok())
                    .unwrap_or(0),
                column: column.unwrap_or_default(),
                is_descending: order.is_some_and(|o| o.trim().eq_ignore_ascii_case("D")),
                filter: filter.filter(|f| !f.trim().is_empty()),
            })
        })
        .collect()
}

/// A catalogue field holding a number, as text.
pub fn number(field: &Option<String>) -> Option<i64> {
    field.as_deref().and_then(|f| f.trim().parse().ok())
}

/// The given fields (1-based, ascending, as `SQLGetData` wants them on most drivers) of every
/// row of a catalogue result set, read in the system's wide encoding: a name in any code page
/// and of any length comes back whole, where fixed narrow buffers dropped or cut it. `None` is
/// SQL NULL.
pub fn catalogue_rows(
    mut cursor: impl Cursor,
    columns: &[u16],
) -> GgsResult<Vec<Vec<Option<String>>>> {
    let mut rows = Vec::new();
    let mut buffer = Vec::new();
    while let Some(mut row) = cursor.next_row().map_err(map_error)? {
        let mut fields = Vec::with_capacity(columns.len());
        for &column in columns {
            buffer.clear();
            fields.push(
                text::fetch(&mut row, column, &mut buffer)
                    .map_err(map_error)?
                    .then(|| text::decode(&buffer)),
            );
        }
        rows.push(fields);
    }
    Ok(rows)
}

/// Where a result column comes from, as the driver describes it (empty where it does not).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColumnSourceAttributes {
    pub catalog: String,
    pub schema: String,
    pub base_table: String,
    pub base_column: String,
    pub auto_increment: bool,
}

/// One string field of `SQLColAttribute`; empty where the driver has none or fails.
fn string_attribute(statement: HStmt, column: u16, field: Desc) -> String {
    let mut buffer: Vec<text::Unit> = vec![0; 256];
    let mut written: i16 = 0;
    for _ in 0..2 {
        // SAFETY: `statement` has an open result set (the caller's cursor); the buffer length is
        // given in bytes, as SQLColAttribute expects for character attributes.
        let ret = unsafe {
            text::col_attribute(
                statement,
                column,
                field,
                buffer.as_mut_ptr() as Pointer,
                i16::try_from(buffer.len() * text::UNIT_BYTES).unwrap_or(i16::MAX),
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if !succeeded(ret) {
            return String::new();
        }
        let chars = usize::try_from(written).unwrap_or(0) / text::UNIT_BYTES;
        if chars < buffer.len() {
            buffer.truncate(chars);
            return text::decode(&buffer);
        }
        buffer.resize(chars + 1, 0);
    }
    String::new()
}

fn numeric_attribute(statement: HStmt, column: u16, field: Desc) -> Option<Len> {
    let mut out: Len = 0;
    // SAFETY: as in `string_attribute`; numeric fields are written to `out` only.
    let ret = unsafe {
        text::col_attribute(
            statement,
            column,
            field,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut out,
        )
    };
    succeeded(ret).then_some(out)
}

/// The source of each of the `count` columns of the cursor's current result set.
pub fn column_sources(
    result: &mut impl odbc_api::handles::AsStatementRef,
    count: u16,
) -> Vec<ColumnSourceAttributes> {
    let statement = result.as_stmt_ref().as_sys();
    (1..=count)
        .map(|column| ColumnSourceAttributes {
            catalog: string_attribute(statement, column, Desc::CatalogName),
            schema: string_attribute(statement, column, Desc::SchemaName),
            base_table: string_attribute(statement, column, Desc::BaseTableName),
            base_column: string_attribute(statement, column, Desc::BaseColumnName),
            auto_increment: numeric_attribute(statement, column, Desc::AutoUniqueValue)
                .is_some_and(|v| v != 0),
        })
        .collect()
}
