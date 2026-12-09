//! Apache Parquet, the columnar format analytics tools expect.
//!
//! A Parquet schema fixes each column's physical type before the first row group, and the right
//! type depends on every value (a decimal's scale, a stray text in an integer column), so rows are
//! spooled to a temporary file as they arrive and written out in row groups of
//! [`ROW_GROUP_ROWS`] at the end: memory holds one row group, never the whole result. Unlike the
//! text formats Parquet keeps real types, which is the reason to use it: a number read back is a
//! number.

use crate::encoding::{TextAt, decode_owned};
use crate::format::*;
use crate::spool::RowSpool;
use crate::text::{decimal_scale, format_value};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Offset, Utc};
use gogosql_abstractions::{
    CancellationToken, DataColumn, DataRow, DataSchema, FormatId, FormatOptions, GgsResult, Value,
    ValueKind,
};
use parquet::basic::{ConvertedType, LogicalType, Repetition, TimeUnit, Type as PhysicalType};
use parquet::column::reader::{ColumnReader, ColumnReaderImpl};
use parquet::column::writer::ColumnWriter;
use parquet::data_type::{ByteArray, DataType, FixedLenByteArray};
use parquet::file::properties::WriterProperties;
use parquet::file::reader::{ChunkReader, FileReader, Length, SerializedFileReader};
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::types::{ColumnDescriptor, Type};
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

/// The decimal places a decimal column gets when none of its values says otherwise.
const DEFAULT_DECIMAL_SCALE: usize = 10;
/// The most decimal places a decimal value keeps (28, a 96-bit decimal's limit).
const MAX_DECIMAL_SCALE: usize = 28;
const DECIMAL_PRECISION: i32 = 38;
/// Rows per row group: large enough for good compression, small enough to hold in memory.
const ROW_GROUP_ROWS: usize = 65_536;
/// How often the planning pass over the spool looks at the cancel token.
const CANCEL_CHECK_ROWS: usize = 4096;

#[derive(Debug, Default, Clone, Copy)]
pub struct ParquetDataFormat;

impl DataFormat for ParquetDataFormat {
    fn id(&self) -> FormatId {
        FormatId("parquet".into())
    }
    fn is_text(&self) -> bool {
        false
    }
    fn display_name_key(&self) -> &'static str {
        "Format_Parquet"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &[".parquet"]
    }
    fn can_read(&self) -> bool {
        true
    }
    fn can_write(&self) -> bool {
        true
    }
    fn create_options(&self) -> FormatOptions {
        FormatOptions::default()
    }
    fn open_source(
        &self,
        input: Input,
        _options: &FormatOptions,
        context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSource>> {
        Ok(Box::new(ParquetSource {
            input: Some(input),
            file: None,
            group: None,
            next_group: 0,
            rows_before: 0,
            rows_left: context.row_limit.unwrap_or(usize::MAX),
            schema: None,
        }))
    }
    fn create_sink(
        &self,
        output: Output,
        _options: &FormatOptions,
        _context: &TransferContext,
    ) -> GgsResult<Box<dyn DataSink>> {
        Ok(Box::new(ParquetSink {
            output: Some(output),
            schema: DataSchema::default(),
            spool: None,
            scales: Vec::new(),
        }))
    }
}

fn parquet_error(error: impl std::fmt::Display) -> gogosql_abstractions::GgsError {
    file_not_valid("Format_Parquet", error)
}

// ---- storage plans -------------------------------------------------------------------------------

/// How one column is stored. Every mapping widens rather than narrows: a float is stored as a
/// double, an unsigned integer as a 64-bit one, because reading a value back has to be lossless
/// and no engine reports its types precisely enough to justify the risk.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Storage {
    Boolean,
    Int64,
    Double,
    /// Money is the usual reason a column is decimal, so precision is preserved instead of being
    /// traded for the convenience of a floating-point type. The scale is the one the data needs.
    Decimal {
        scale: usize,
    },
    /// A calendar date: days since 1970-01-01 (Parquet's DATE), so a date reads back as a date.
    Date,
    /// `utc` marks instants (a zoned source column), written as adjusted to UTC.
    Timestamp {
        utc: bool,
    },
    Binary,
    Text,
}

/// Picks the storage for a column's kind.
fn storage_for(kind: ValueKind, decimal_scale: usize) -> Storage {
    match kind {
        ValueKind::Bool => Storage::Boolean,
        ValueKind::Int | ValueKind::UInt => Storage::Int64,
        ValueKind::Float => Storage::Double,
        ValueKind::Decimal => Storage::Decimal {
            scale: decimal_scale,
        },
        ValueKind::Date => Storage::Date,
        ValueKind::DateTime => Storage::Timestamp { utc: false },
        ValueKind::DateTimeTz => Storage::Timestamp { utc: true },
        ValueKind::Bytes => Storage::Binary,
        ValueKind::Text | ValueKind::Time | ValueKind::Uuid | ValueKind::Interval => Storage::Text,
    }
}

fn to_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::Int(i) => Some(*i != 0),
        Value::UInt(u) => Some(*u != 0),
        Value::Float(f) => Some(*f != 0.0),
        Value::Decimal(_) => match decimal_integer(value)? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
        Value::Text(t) => match t.trim().to_ascii_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn to_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Int(i) => Some(*i),
        Value::UInt(u) => i64::try_from(*u).ok(),
        // A fraction rounds to the nearest even number.
        Value::Float(f) if f.is_finite() && f.abs() < 9.2e18 => Some(f.round_ties_even() as i64),
        // Exactly, never through a double: 9007199254740993 stays itself.
        Value::Decimal(_) => decimal_integer(value),
        Value::Text(t) => crate::text::parse_long(t),
        _ => None,
    }
}

/// A decimal's value as an integer, computed on its digits: `None` when it has a fraction other
/// than zeros (3.0000000000000001 is not 3) or does not fit 64 bits.
fn decimal_integer(value: &Value) -> Option<i64> {
    i64::try_from(to_unscaled(value, 0)?).ok()
}

fn to_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Int(i) => Some(*i as f64),
        Value::UInt(u) => Some(*u as f64),
        Value::Float(f) => Some(*f),
        Value::Decimal(d) => d.parse().ok(),
        Value::Text(t) => t.trim().parse().ok(),
        _ => None,
    }
}

/// The unscaled value of a decimal at `scale`, when it fits 38 digits.
fn to_unscaled(value: &Value, scale: usize) -> Option<i128> {
    let text = match value {
        Value::Bool(b) => i32::from(*b).to_string(),
        Value::Int(i) => i.to_string(),
        Value::UInt(u) => u.to_string(),
        Value::Float(f) if f.is_finite() => crate::text::format_double(*f),
        Value::Decimal(d) => d.clone(),
        Value::Text(t) => t.clone(),
        _ => return None,
    };
    let plain = crate::text::parse_exact_decimal(&text)?;
    let negative = plain.starts_with('-');
    let digits = plain.trim_start_matches('-');
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if fraction.len() > scale {
        // More places than the column keeps would be silently cut.
        if fraction[scale..].bytes().any(|b| b != b'0') {
            return None;
        }
    }
    let mut padded: String = fraction.chars().take(scale).collect();
    while padded.len() < scale {
        padded.push('0');
    }
    let unscaled: i128 = format!("{whole}{padded}").parse().ok()?;
    if unscaled.unsigned_abs() >= 10u128.pow(DECIMAL_PRECISION as u32) {
        return None;
    }
    Some(if negative { -unscaled } else { unscaled })
}

fn to_timestamp(value: &Value) -> Option<NaiveDateTime> {
    match value {
        Value::Date(d) => Some(d.and_time(NaiveTime::MIN)),
        Value::DateTime(dt) => Some(*dt),
        // A file has no zones; the instant is stored in UTC.
        Value::DateTimeTz(dt) => Some(dt.naive_utc()),
        Value::Text(t) => crate::inference::parse_datetime_loose(t),
        _ => None,
    }
}

/// The days since 1970-01-01 of a date, or of a text spelling one.
fn to_date32(value: &Value) -> Option<i32> {
    let date = match value {
        Value::Date(d) => *d,
        Value::Text(t) => NaiveDate::parse_from_str(t.trim(), "%Y-%m-%d").ok()?,
        _ => return None,
    };
    i32::try_from(
        date.signed_duration_since(NaiveDate::from_ymd_opt(1970, 1, 1)?)
            .num_days(),
    )
    .ok()
}

fn accepts(storage: Storage, value: &Value) -> bool {
    match storage {
        // Only values the type holds exactly: 2 is not a boolean, and 1.5 is not an integer,
        // though the conversions would round them.
        Storage::Boolean => match value {
            Value::Int(i) => matches!(i, 0 | 1),
            Value::UInt(u) => matches!(u, 0 | 1),
            Value::Float(f) => *f == 0.0 || *f == 1.0,
            _ => to_bool(value).is_some(),
        },
        Storage::Int64 => match value {
            Value::Float(f) => f.fract() == 0.0 && to_i64(value).is_some(),
            _ => to_i64(value).is_some(),
        },
        Storage::Double => to_f64(value).is_some(),
        Storage::Decimal { scale } => to_unscaled(value, scale).is_some(),
        Storage::Timestamp { .. } => to_timestamp(value).is_some(),
        Storage::Date => to_date32(value).is_some(),
        Storage::Binary => matches!(value, Value::Bytes(_)),
        Storage::Text => true,
    }
}

fn schema_field(name: &str, storage: Storage) -> parquet::errors::Result<Type> {
    let builder = match storage {
        Storage::Boolean => Type::primitive_type_builder(name, PhysicalType::BOOLEAN),
        Storage::Int64 => Type::primitive_type_builder(name, PhysicalType::INT64),
        Storage::Double => Type::primitive_type_builder(name, PhysicalType::DOUBLE),
        Storage::Decimal { scale } => {
            Type::primitive_type_builder(name, PhysicalType::FIXED_LEN_BYTE_ARRAY)
                .with_length(16)
                .with_logical_type(Some(LogicalType::Decimal {
                    scale: scale as i32,
                    precision: DECIMAL_PRECISION,
                }))
                .with_converted_type(ConvertedType::DECIMAL)
                .with_precision(DECIMAL_PRECISION)
                .with_scale(scale as i32)
        }
        Storage::Timestamp { utc } => Type::primitive_type_builder(name, PhysicalType::INT64)
            .with_logical_type(Some(LogicalType::Timestamp {
                is_adjusted_to_u_t_c: utc,
                unit: TimeUnit::MICROS(Default::default()),
            })),
        Storage::Date => Type::primitive_type_builder(name, PhysicalType::INT32)
            .with_logical_type(Some(LogicalType::Date))
            .with_converted_type(ConvertedType::DATE),
        Storage::Binary => Type::primitive_type_builder(name, PhysicalType::BYTE_ARRAY),
        Storage::Text => Type::primitive_type_builder(name, PhysicalType::BYTE_ARRAY)
            .with_logical_type(Some(LogicalType::String))
            .with_converted_type(ConvertedType::UTF8),
    };
    builder.with_repetition(Repetition::OPTIONAL).build()
}

// ---- writing -------------------------------------------------------------------------------------

struct ParquetSink {
    output: Option<Output>,
    schema: DataSchema,
    /// The rows so far, on disk.
    spool: Option<RowSpool>,
    /// The most decimal places each column's decimal values have had so far.
    scales: Vec<Option<usize>>,
}

fn spool_error(error: std::io::Error) -> gogosql_abstractions::GgsError {
    TransferError::SpoolFailed(error.to_string()).into()
}

impl ParquetSink {
    /// Chooses each column's storage once every row is known, which the file format needs anyway:
    /// a decimal column gets the scale its values have, and a column holding a value its type
    /// cannot take — text in an INTEGER column, as SQLite allows — is stored as text rather than
    /// having that value silently written as missing.
    fn plan(&mut self, cancel: &CancellationToken) -> GgsResult<Vec<Storage>> {
        let mut plan: Vec<Storage> = self
            .schema
            .columns
            .iter()
            .zip(&self.scales)
            .map(|(column, scale)| {
                let scale = scale
                    .unwrap_or(DEFAULT_DECIMAL_SCALE)
                    .min(MAX_DECIMAL_SCALE);
                storage_for(column.kind, scale)
            })
            .collect();
        let Some(spool) = self.spool.as_mut() else {
            return Ok(plan);
        };
        for (index, row) in spool.read().map_err(spool_error)?.enumerate() {
            if index % CANCEL_CHECK_ROWS == 0 {
                check(cancel)?;
            }
            let row = row.map_err(spool_error)?;
            for (storage, value) in plan.iter_mut().zip(&row) {
                if !value.is_null() && !accepts(*storage, value) {
                    *storage = Storage::Text;
                }
            }
        }
        Ok(plan)
    }

    fn write_file(
        &mut self,
        plan: &[Storage],
        output: &mut Output,
        cancel: &CancellationToken,
    ) -> GgsResult<()> {
        let fields = self
            .schema
            .columns
            .iter()
            .zip(plan)
            .map(|(c, s)| schema_field(&c.name, *s).map(Arc::new))
            .collect::<parquet::errors::Result<Vec<_>>>()
            .map_err(parquet_error)?;
        let schema = Arc::new(
            Type::group_type_builder("schema")
                .with_fields(fields)
                .build()
                .map_err(parquet_error)?,
        );
        let properties = Arc::new(
            WriterProperties::builder()
                .set_compression(parquet::basic::Compression::SNAPPY)
                .build(),
        );
        let mut writer =
            SerializedFileWriter::new(output, schema, properties).map_err(parquet_error)?;
        let mut rows = match self.spool.as_mut() {
            Some(spool) => Some(spool.read().map_err(spool_error)?),
            None => None,
        };
        let mut group_rows: Vec<DataRow> = Vec::with_capacity(ROW_GROUP_ROWS.min(1024));
        let mut wrote_group = false;
        let names: Vec<&str> = self
            .schema
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        loop {
            check(cancel)?;
            group_rows.clear();
            if let Some(rows) = rows.as_mut() {
                for row in rows.by_ref().take(ROW_GROUP_ROWS) {
                    group_rows.push(row.map_err(spool_error)?);
                }
            }
            // An empty result still gets its one (empty) row group, as before.
            if group_rows.is_empty() && wrote_group {
                break;
            }
            write_row_group(&mut writer, plan, &names, &group_rows)?;
            wrote_group = true;
            if group_rows.len() < ROW_GROUP_ROWS {
                break;
            }
        }
        writer.close().map_err(parquet_error)?;
        Ok(())
    }
}

/// Writes one row group, column by column as Parquet requires.
fn write_row_group<W: Write + Send>(
    writer: &mut SerializedFileWriter<W>,
    plan: &[Storage],
    names: &[&str],
    rows: &[DataRow],
) -> GgsResult<()> {
    let mut group = writer.next_row_group().map_err(parquet_error)?;
    let mut index = 0;
    // Parquet requires the columns of a row group in schema order.
    while let Some(mut column) = group.next_column().map_err(parquet_error)? {
        let storage = plan[index];
        let values: Vec<Option<&Value>> = rows
            .iter()
            .map(|r| r.get(index).filter(|v| !v.is_null()))
            .collect();
        let defs: Vec<i16> = values.iter().map(|v| i16::from(v.is_some())).collect();
        let name = names.get(index).copied().unwrap_or_default();
        match (column.untyped(), storage) {
            (ColumnWriter::BoolColumnWriter(w), Storage::Boolean) => {
                let data: Vec<bool> = exact(&values, name, to_bool)?;
                w.write_batch(&data, Some(&defs), None)
                    .map_err(parquet_error)?;
            }
            (ColumnWriter::Int64ColumnWriter(w), Storage::Int64) => {
                let data: Vec<i64> = exact(&values, name, to_i64)?;
                w.write_batch(&data, Some(&defs), None)
                    .map_err(parquet_error)?;
            }
            (ColumnWriter::Int64ColumnWriter(w), Storage::Timestamp { .. }) => {
                let data: Vec<i64> = exact(&values, name, |v| {
                    to_timestamp(v).map(|t| t.and_utc().timestamp_micros())
                })?;
                w.write_batch(&data, Some(&defs), None)
                    .map_err(parquet_error)?;
            }
            (ColumnWriter::Int32ColumnWriter(w), Storage::Date) => {
                let data: Vec<i32> = exact(&values, name, to_date32)?;
                w.write_batch(&data, Some(&defs), None)
                    .map_err(parquet_error)?;
            }
            (ColumnWriter::DoubleColumnWriter(w), Storage::Double) => {
                let data: Vec<f64> = exact(&values, name, to_f64)?;
                w.write_batch(&data, Some(&defs), None)
                    .map_err(parquet_error)?;
            }
            (ColumnWriter::FixedLenByteArrayColumnWriter(w), Storage::Decimal { scale }) => {
                let data: Vec<FixedLenByteArray> = exact(&values, name, |v| {
                    to_unscaled(v, scale).map(|u| FixedLenByteArray::from(u.to_be_bytes().to_vec()))
                })?;
                w.write_batch(&data, Some(&defs), None)
                    .map_err(parquet_error)?;
            }
            (ColumnWriter::ByteArrayColumnWriter(w), Storage::Binary) => {
                let data: Vec<ByteArray> = exact(&values, name, |v| match v {
                    Value::Bytes(b) => Some(ByteArray::from(b.clone())),
                    _ => None,
                })?;
                w.write_batch(&data, Some(&defs), None)
                    .map_err(parquet_error)?;
            }
            (ColumnWriter::ByteArrayColumnWriter(w), Storage::Text) => {
                let data: Vec<ByteArray> = values
                    .iter()
                    .flatten()
                    .map(|v| ByteArray::from(format_value(v).into_bytes()))
                    .collect();
                w.write_batch(&data, Some(&defs), None)
                    .map_err(parquet_error)?;
            }
            _ => {
                return Err(not_supported("The column plan does not match its writer."));
            }
        }
        column.close().map_err(parquet_error)?;
        index += 1;
    }
    group.close().map_err(parquet_error)?;
    Ok(())
}

/// Every present value of a column converted to its storage, exactly: a value the conversion
/// cannot carry over unchanged fails the export with a coded error, never dropped or rounded.
fn exact<T>(
    values: &[Option<&Value>],
    column: &str,
    convert: impl Fn(&Value) -> Option<T>,
) -> GgsResult<Vec<T>> {
    values
        .iter()
        .flatten()
        .map(|v| {
            convert(v).ok_or_else(|| {
                TransferError::ParquetValueLossy {
                    column: column.to_string(),
                    value: format_value(v),
                }
                .into()
            })
        })
        .collect()
}

impl DataSink for ParquetSink {
    fn start(&mut self, schema: &DataSchema, _cancel: &CancellationToken) -> GgsResult<()> {
        self.schema = schema.clone();
        self.scales = vec![None; schema.columns.len()];
        Ok(())
    }

    fn write(&mut self, rows: &[DataRow], cancel: &CancellationToken) -> GgsResult<()> {
        check(cancel)?;
        if self.spool.is_none() {
            self.spool = Some(RowSpool::new().map_err(spool_error)?);
        }
        let spool = self.spool.as_mut().expect("created above");
        for row in rows {
            for (scale, value) in self.scales.iter_mut().zip(row) {
                if let Value::Decimal(d) = value {
                    let s = decimal_scale(d);
                    *scale = Some(scale.map_or(s, |m| m.max(s)));
                }
            }
            spool.push(row).map_err(spool_error)?;
        }
        Ok(())
    }

    fn complete(&mut self, cancel: &CancellationToken) -> GgsResult<()> {
        check(cancel)?;
        if self.schema.columns.is_empty() {
            // Written as nothing, the export reported success over an empty file no tool can
            // open; a Parquet file has to have at least one column.
            return Err(TransferError::ParquetNoColumns.into());
        }
        let plan = self.plan(cancel)?;
        let mut output = self
            .output
            .take()
            .ok_or_else(|| not_supported("The file was already completed."))?;
        self.write_file(&plan, &mut output, cancel)?;
        self.spool = None;
        output.flush().map_err(io_error)
    }
}

// ---- reading -------------------------------------------------------------------------------------

/// The input as the Parquet reader wants it: pieces read on demand at any offset, so only the
/// footer and the row group being read are ever in memory. **Adapter** (GoF) from a seekable
/// stream to `ChunkReader`.
struct SeekableChunks {
    input: Arc<Mutex<Input>>,
    length: u64,
}

impl SeekableChunks {
    fn new(mut input: Input) -> std::io::Result<Self> {
        let length = input.seek(SeekFrom::End(0))?;
        Ok(Self {
            input: Arc::new(Mutex::new(input)),
            length,
        })
    }
}

impl Length for SeekableChunks {
    fn len(&self) -> u64 {
        self.length
    }
}

/// A reader from an offset of [`SeekableChunks`], seeking before each read since the readers
/// share one stream.
struct ChunkRead {
    input: Arc<Mutex<Input>>,
    position: u64,
}

impl Read for ChunkRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
        input.seek(SeekFrom::Start(self.position))?;
        let n = input.read(buf)?;
        self.position += n as u64;
        Ok(n)
    }
}

impl ChunkReader for SeekableChunks {
    type T = ChunkRead;

    fn get_read(&self, start: u64) -> parquet::errors::Result<ChunkRead> {
        Ok(ChunkRead {
            input: self.input.clone(),
            position: start,
        })
    }

    fn get_bytes(&self, start: u64, length: usize) -> parquet::errors::Result<bytes::Bytes> {
        let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
        input
            .seek(SeekFrom::Start(start))
            .map_err(|e| parquet::errors::ParquetError::External(Box::new(e)))?;
        // The length comes from the file: a damaged or crafted one must not make the reader
        // allocate more than the file holds.
        if start
            .checked_add(length as u64)
            .is_none_or(|end| end > self.length)
        {
            return Err(parquet::errors::ParquetError::EOF(format!(
                "{length} bytes at {start} go past the end of the file ({} bytes)",
                self.length
            )));
        }
        let mut buffer = vec![0u8; length];
        input
            .read_exact(&mut buffer)
            .map_err(|e| parquet::errors::ParquetError::External(Box::new(e)))?;
        Ok(buffer.into())
    }
}

struct ParquetSource {
    input: Option<Input>,
    file: Option<(
        SerializedFileReader<SeekableChunks>,
        Vec<Arc<ColumnDescriptor>>,
    )>,
    /// The row group being read: its column readers, read in lockstep a step of rows at a time,
    /// so a group of a million rows is never decoded whole.
    group: Option<GroupCursor>,
    next_group: usize,
    /// The rows read before the next one, to number rows in errors.
    rows_before: u64,
    /// The rows still wanted (a preview asks for a few); reading stops there.
    rows_left: usize,
    schema: Option<DataSchema>,
}

/// The column readers of one row group and the rows it still holds.
struct GroupCursor {
    readers: Vec<ColumnReader>,
    left: usize,
}

/// What a column of a file holds, from its physical and logical types.
fn kind_of(column: &ColumnDescriptor) -> ValueKind {
    let logical = column.logical_type();
    let converted = column.converted_type();
    if converted == ConvertedType::DECIMAL || matches!(logical, Some(LogicalType::Decimal { .. })) {
        return ValueKind::Decimal;
    }
    match column.physical_type() {
        PhysicalType::BOOLEAN => ValueKind::Bool,
        PhysicalType::INT32 => match (converted, &logical) {
            (ConvertedType::DATE, _) | (_, Some(LogicalType::Date)) => ValueKind::Date,
            (ConvertedType::TIME_MILLIS, _) | (_, Some(LogicalType::Time { .. })) => {
                ValueKind::Time
            }
            _ => ValueKind::Int,
        },
        PhysicalType::INT64 => match (converted, &logical) {
            // A timestamp adjusted to UTC is an instant: read back as one, so a zoned column
            // keeps its meaning whatever the session time zone of the database it goes into.
            (
                _,
                Some(LogicalType::Timestamp {
                    is_adjusted_to_u_t_c: true,
                    ..
                }),
            ) => ValueKind::DateTimeTz,
            (ConvertedType::TIMESTAMP_MILLIS | ConvertedType::TIMESTAMP_MICROS, _)
            | (_, Some(LogicalType::Timestamp { .. })) => ValueKind::DateTime,
            (ConvertedType::TIME_MICROS, _) | (_, Some(LogicalType::Time { .. })) => {
                ValueKind::Time
            }
            (ConvertedType::UINT_64, _)
            | (
                _,
                Some(LogicalType::Integer {
                    is_signed: false,
                    bit_width: 64,
                }),
            ) => ValueKind::UInt,
            _ => ValueKind::Int,
        },
        PhysicalType::INT96 => ValueKind::DateTime,
        PhysicalType::FLOAT | PhysicalType::DOUBLE => ValueKind::Float,
        PhysicalType::BYTE_ARRAY => match (converted, &logical) {
            (ConvertedType::UTF8 | ConvertedType::ENUM | ConvertedType::JSON, _)
            | (_, Some(LogicalType::String | LogicalType::Enum | LogicalType::Json)) => {
                ValueKind::Text
            }
            _ => ValueKind::Bytes,
        },
        PhysicalType::FIXED_LEN_BYTE_ARRAY => match &logical {
            Some(LogicalType::Uuid) if column.type_length() == 16 => ValueKind::Uuid,
            Some(LogicalType::Float16) => ValueKind::Float,
            _ => ValueKind::Bytes,
        },
    }
}

/// The most decimal places a column read from a file may declare. The scale comes from the
/// file: parquet-rs refuses a negative one or one above the precision, but a BYTE_ARRAY decimal
/// has no bound on its precision, and every value is padded to the scale, so a crafted footer
/// could make each value gigabytes long.
const MAX_READ_DECIMAL_SCALE: i32 = 76;

/// Refuses a decimal column whose scale is negative, above its precision or above
/// [`MAX_READ_DECIMAL_SCALE`], whatever the library let through.
fn check_decimal_scale(column: &ColumnDescriptor) -> GgsResult<()> {
    if kind_of(column) != ValueKind::Decimal {
        return Ok(());
    }
    let scale = column.type_scale();
    if !(0..=MAX_READ_DECIMAL_SCALE).contains(&scale) || scale > column.type_precision() {
        return Err(TransferError::ParquetDecimalScale {
            column: column.path().string(),
            scale,
        }
        .into());
    }
    Ok(())
}

/// An unscaled big-endian two's complement integer, written with its decimal point.
fn decimal_text(bytes: &[u8], scale: usize) -> Option<String> {
    if bytes.is_empty() || bytes.len() > 16 {
        return None;
    }
    let fill = if bytes[0] & 0x80 != 0 { 0xFF } else { 0x00 };
    let mut wide = [fill; 16];
    wide[16 - bytes.len()..].copy_from_slice(bytes);
    let value = i128::from_be_bytes(wide);
    Some(scaled_text(value, scale))
}

/// `value` with `scale` decimal places; the scale was checked by [`check_decimal_scale`].
fn scaled_text(value: i128, scale: usize) -> String {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let text = if scale == 0 {
        digits
    } else {
        let padded = format!("{digits:0>width$}", width = scale + 1);
        let (whole, fraction) = padded.split_at(padded.len() - scale);
        format!("{whole}.{fraction}")
    };
    if negative { format!("-{text}") } else { text }
}

fn time_unit_divisor(column: &ColumnDescriptor, default_micros: bool) -> i64 {
    match column.logical_type() {
        Some(LogicalType::Timestamp { unit, .. } | LogicalType::Time { unit, .. }) => match unit {
            TimeUnit::MILLIS(_) => 1_000,
            TimeUnit::MICROS(_) => 1,
            TimeUnit::NANOS(_) => -1_000,
        },
        _ => {
            if default_micros {
                1
            } else {
                1_000
            }
        }
    }
}

/// Converts a count of `unit` since an origin into microseconds (a negative unit divides).
fn to_micros(value: i64, unit: i64) -> i64 {
    if unit < 0 {
        // Toward the earlier microsecond: a nanosecond before 1970 belongs to the microsecond
        // before it, not the one after.
        value.div_euclid(-unit)
    } else {
        value.saturating_mul(unit)
    }
}

fn time_of_day(micros: i64) -> Value {
    let secs = micros.div_euclid(1_000_000);
    let nanos = (micros.rem_euclid(1_000_000) * 1000) as u32;
    NaiveTime::from_num_seconds_from_midnight_opt(secs as u32, nanos)
        .map(Value::Time)
        .unwrap_or(Value::Int(micros))
}

fn timestamp(micros: i64) -> Value {
    DateTime::from_timestamp_micros(micros)
        .map(|t| Value::DateTime(t.naive_utc()))
        .unwrap_or(Value::Int(micros))
}

fn present<T>(defs: &[i16], max_def: i16, values: Vec<T>, rows: usize) -> Vec<Option<T>> {
    if max_def == 0 {
        return values.into_iter().map(Some).collect();
    }
    let mut values = values.into_iter();
    defs.iter()
        .take(rows)
        .map(|d| if *d == max_def { values.next() } else { None })
        .collect()
}

fn read_typed<T: DataType>(
    reader: &mut ColumnReaderImpl<T>,
    rows: usize,
    max_def: i16,
) -> parquet::errors::Result<Vec<Option<T::T>>> {
    let mut defs: Vec<i16> = Vec::new();
    let mut values: Vec<T::T> = Vec::new();
    let mut total = 0;
    while total < rows {
        // In bounded steps, so memory grows with the values actually decoded, never with the
        // count the file claims.
        let (records, _, _) = reader.read_records(
            (rows - total).min(READ_STEP_ROWS),
            Some(&mut defs),
            None,
            &mut values,
        )?;
        if records == 0 {
            break;
        }
        total += records;
    }
    Ok(present(&defs, max_def, values, total))
}

/// The most records asked of a column reader at once.
const READ_STEP_ROWS: usize = 65_536;

/// Reads `rows` values of one column; `first_row` (1-based) is the file row of the first, named
/// when a text value is not UTF-8.
fn read_column(
    reader: &mut ColumnReader,
    column: &ColumnDescriptor,
    rows: usize,
    first_row: u64,
) -> GgsResult<Vec<Value>> {
    let max_def = column.max_def_level();
    let kind = kind_of(column);
    // Checked when the file was opened: never negative, at most MAX_READ_DECIMAL_SCALE.
    let scale = usize::try_from(column.type_scale()).unwrap_or(0);
    let or_null = |v: Option<Value>| v.unwrap_or(Value::Null);
    Ok(match reader {
        ColumnReader::BoolColumnReader(r) => read_typed(r, rows, max_def)
            .map_err(parquet_error)?
            .into_iter()
            .map(|v| or_null(v.map(Value::Bool)))
            .collect(),
        ColumnReader::Int32ColumnReader(r) => {
            let unsigned = matches!(
                column.converted_type(),
                ConvertedType::UINT_8 | ConvertedType::UINT_16 | ConvertedType::UINT_32
            ) || matches!(
                column.logical_type(),
                Some(LogicalType::Integer {
                    is_signed: false,
                    ..
                })
            );
            read_typed(r, rows, max_def)
                .map_err(parquet_error)?
                .into_iter()
                .map(|v| {
                    or_null(v.map(|n| {
                        match kind {
                            ValueKind::Decimal => Value::Decimal(scaled_text(i128::from(n), scale)),
                            ValueKind::Date => NaiveDate::from_ymd_opt(1970, 1, 1)
                                .and_then(|e| {
                                    e.checked_add_signed(chrono::Duration::days(i64::from(n)))
                                })
                                .map(Value::Date)
                                .unwrap_or(Value::Int(i64::from(n))),
                            ValueKind::Time => time_of_day(to_micros(
                                i64::from(n),
                                time_unit_divisor(column, false),
                            )),
                            _ if unsigned => Value::Int(i64::from(n as u32)),
                            _ => Value::Int(i64::from(n)),
                        }
                    }))
                })
                .collect()
        }
        ColumnReader::Int64ColumnReader(r) => read_typed(r, rows, max_def)
            .map_err(parquet_error)?
            .into_iter()
            .map(|v| {
                or_null(v.map(|n| match kind {
                    ValueKind::Decimal => Value::Decimal(scaled_text(i128::from(n), scale)),
                    ValueKind::DateTime | ValueKind::DateTimeTz => {
                        let unit = if column.converted_type() == ConvertedType::TIMESTAMP_MILLIS {
                            1_000
                        } else {
                            time_unit_divisor(column, true)
                        };
                        let value = timestamp(to_micros(n, unit));
                        match value {
                            Value::DateTime(utc) if kind == ValueKind::DateTimeTz => {
                                Value::DateTimeTz(DateTime::from_naive_utc_and_offset(
                                    utc,
                                    Utc.fix(),
                                ))
                            }
                            other => other,
                        }
                    }
                    ValueKind::Time => time_of_day(to_micros(n, time_unit_divisor(column, true))),
                    ValueKind::UInt => Value::UInt(n as u64),
                    _ => Value::Int(n),
                }))
            })
            .collect(),
        ColumnReader::Int96ColumnReader(r) => read_typed(r, rows, max_def)
            .map_err(parquet_error)?
            .into_iter()
            .map(|v| or_null(v.map(|n| timestamp(n.to_micros()))))
            .collect(),
        ColumnReader::FloatColumnReader(r) => read_typed(r, rows, max_def)
            .map_err(parquet_error)?
            .into_iter()
            // Widened through its shortest spelling, so 0.1f reads back as 0.1 and not
            // 0.10000000149011612.
            .map(|v| {
                or_null(v.map(|f| Value::Float(f.to_string().parse().unwrap_or(f64::from(f)))))
            })
            .collect(),
        ColumnReader::DoubleColumnReader(r) => read_typed(r, rows, max_def)
            .map_err(parquet_error)?
            .into_iter()
            .map(|v| or_null(v.map(Value::Float)))
            .collect(),
        ColumnReader::ByteArrayColumnReader(r) => {
            let mut values = Vec::with_capacity(rows);
            let read = read_typed(r, rows, max_def).map_err(parquet_error)?;
            for (row, v) in (first_row..).zip(read) {
                values.push(match v {
                    None => Value::Null,
                    // Text is UTF-8 by the format's definition: other bytes fail the read with
                    // the importers' coded error rather than turning into U+FFFD.
                    Some(b) if kind == ValueKind::Text => {
                        Value::Text(decode_owned(b.data(), TextAt::Row(row))?)
                    }
                    Some(b) if kind == ValueKind::Decimal => decimal_text(b.data(), scale)
                        .map(Value::Decimal)
                        .unwrap_or(Value::Bytes(b.data().to_vec())),
                    Some(b) => Value::Bytes(b.data().to_vec()),
                });
            }
            values
        }
        ColumnReader::FixedLenByteArrayColumnReader(r) => read_typed(r, rows, max_def)
            .map_err(parquet_error)?
            .into_iter()
            .map(|v| {
                or_null(v.map(|b| {
                    let data = b.data();
                    match kind {
                        ValueKind::Decimal => decimal_text(data, scale)
                            .map(Value::Decimal)
                            .unwrap_or(Value::Bytes(data.to_vec())),
                        ValueKind::Uuid => uuid::Uuid::from_slice(data)
                            .map(Value::Uuid)
                            .unwrap_or(Value::Bytes(data.to_vec())),
                        ValueKind::Float if data.len() == 2 => {
                            Value::Float(half_to_f64(u16::from_le_bytes([data[0], data[1]])))
                        }
                        _ => Value::Bytes(data.to_vec()),
                    }
                }))
            })
            .collect(),
    })
}

/// IEEE 754 half precision to double.
fn half_to_f64(bits: u16) -> f64 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((bits >> 10) & 0x1F);
    let fraction = f64::from(bits & 0x3FF);
    sign * match exponent {
        0 => fraction * 2f64.powi(-24),
        31 => {
            if fraction == 0.0 {
                f64::INFINITY
            } else {
                f64::NAN
            }
        }
        e => (1.0 + fraction / 1024.0) * 2f64.powi(e - 15),
    }
}

impl ParquetSource {
    /// Opens the file and reads its footer; the rows are read later, a row group at a time.
    fn load(&mut self) -> GgsResult<()> {
        if self.file.is_some() {
            return Ok(());
        }
        let input = self
            .input
            .take()
            .ok_or_else(|| not_supported("The file was already read."))?;
        let chunks = SeekableChunks::new(input).map_err(io_error)?;
        let reader = SerializedFileReader::new(chunks).map_err(parquet_error)?;
        let descriptor = reader.metadata().file_metadata().schema_descr_ptr();
        let columns: Vec<Arc<ColumnDescriptor>> = descriptor.columns().to_vec();
        if columns.iter().any(|c| c.max_rep_level() > 0) {
            return Err(TransferError::ParquetRepeatedColumns.into());
        }
        for column in &columns {
            check_decimal_scale(column)?;
        }
        // Names spelled alike ignoring case would collide in the target table: the one naming
        // rule of every reader applies.
        let names = super::unique_names(columns.iter().map(|c| c.path().string()));
        self.schema = Some(DataSchema {
            columns: columns
                .iter()
                .zip(names)
                .map(|(c, name)| DataColumn {
                    name,
                    kind: kind_of(c),
                    is_nullable: c.max_def_level() > 0,
                })
                .collect(),
        });
        self.file = Some((reader, columns));
        Ok(())
    }

    /// Opens the next row group's column readers; `false` when there is none left.
    fn next_group(&mut self) -> GgsResult<bool> {
        let (reader, columns) = self.file.as_ref().expect("loaded");
        if self.next_group >= reader.num_row_groups() {
            return Ok(false);
        }
        let group_reader = reader
            .get_row_group(self.next_group)
            .map_err(parquet_error)?;
        self.next_group += 1;
        let metadata = group_reader.metadata();
        let count = usize::try_from(metadata.num_rows()).unwrap_or(0);
        // The count comes from the file: every column chunk must hold at least that many values
        // (a flat column has one per row, a missing one included), or the file is damaged.
        if (0..metadata.num_columns())
            .any(|i| usize::try_from(metadata.column(i).num_values()).unwrap_or(0) < count)
        {
            return Err(TransferError::ParquetRowGroupDamaged(self.next_group).into());
        }
        let readers = (0..columns.len())
            .map(|index| group_reader.get_column_reader(index))
            .collect::<Result<Vec<_>, _>>()
            .map_err(parquet_error)?;
        self.group = Some(GroupCursor {
            readers,
            left: count,
        });
        Ok(true)
    }

    /// Up to `wanted` rows of the current group: every column read for the same rows, then
    /// turned into rows. `None` once the group is done.
    fn read_step(&mut self, wanted: usize) -> GgsResult<Option<Vec<DataRow>>> {
        let (_, columns) = self.file.as_ref().expect("loaded");
        let Some(group) = self.group.as_mut().filter(|g| g.left > 0) else {
            self.group = None;
            return Ok(None);
        };
        let step = wanted.min(group.left).min(READ_STEP_ROWS);
        let mut read: Vec<std::vec::IntoIter<Value>> = Vec::with_capacity(columns.len());
        for (reader, column) in group.readers.iter_mut().zip(columns) {
            read.push(read_column(reader, column, step, self.rows_before + 1)?.into_iter());
        }
        // Only the rows every column actually returned: never the count the file claims.
        let rows_read = read.iter().map(|c| c.len()).min().unwrap_or(0);
        group.left = if rows_read < step {
            0
        } else {
            group.left - rows_read
        };
        self.rows_before += rows_read as u64;
        Ok(Some(
            (0..rows_read)
                .map(|_| {
                    read.iter_mut()
                        .map(|c| c.next().unwrap_or(Value::Null))
                        .collect()
                })
                .collect(),
        ))
    }
}

impl DataSource for ParquetSource {
    fn read_schema(&mut self, _cancel: &CancellationToken) -> GgsResult<DataSchema> {
        self.load()?;
        Ok(self.schema.clone().unwrap_or_default())
    }

    fn read_batch(
        &mut self,
        batch_size: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<DataRow>>> {
        self.load()?;
        let size = batch_size.max(1).min(self.rows_left);
        let mut batch: Vec<DataRow> = Vec::with_capacity(size.min(4096));
        while batch.len() < size {
            check(cancel)?;
            match self.read_step(size - batch.len())? {
                Some(mut rows) => batch.append(&mut rows),
                None if self.next_group()? => {}
                None => break,
            }
        }
        self.rows_left -= batch.len();
        Ok(if batch.is_empty() { None } else { Some(batch) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nanoseconds_before_1970_round_down() {
        assert_eq!(to_micros(-1, -1000), -1);
        assert_eq!(to_micros(-1500, -1000), -2);
        assert_eq!(to_micros(1500, -1000), 1);
    }

    #[test]
    fn decimals_of_38_digits_are_exact() {
        let big = "1234567890123456789012345678901234.5678";
        assert_eq!(
            to_unscaled(&Value::Decimal(big.into()), 4),
            Some(12345678901234567890123456789012345678)
        );
    }

    #[test]
    fn only_exact_values_keep_an_integer_or_boolean_column() {
        assert!(accepts(Storage::Int64, &Value::Float(2.0)));
        assert!(!accepts(Storage::Int64, &Value::Float(1.5)));
        assert!(!accepts(Storage::Int64, &Value::Decimal("1.5".into())));
        assert!(accepts(Storage::Int64, &Value::Decimal("3.000".into())));
        assert!(accepts(Storage::Boolean, &Value::Int(1)));
        assert!(!accepts(Storage::Boolean, &Value::Int(2)));
        assert!(!accepts(Storage::Boolean, &Value::Float(0.5)));
        // Decided on the digits, never through a double.
        assert_eq!(
            to_i64(&Value::Decimal("9007199254740993".into())),
            Some(9_007_199_254_740_993)
        );
        assert!(!accepts(
            Storage::Int64,
            &Value::Decimal("3.0000000000000001".into())
        ));
        assert!(!accepts(
            Storage::Boolean,
            &Value::Decimal("1.0000000000000001".into())
        ));
        assert!(accepts(Storage::Boolean, &Value::Decimal("1.000".into())));
        assert!(!accepts(
            Storage::Int64,
            &Value::Decimal("99999999999999999999".into())
        ));
        let lossy = exact(&[Some(&Value::Decimal("1.5".into()))], "n", to_i64);
        assert!(matches!(
            lossy,
            Err(gogosql_abstractions::GgsError::Detailed(d)) if d.code.as_deref() == Some("GGS-TRF-0032")
        ));
    }

    #[test]
    fn decimals_scale_and_unscale() {
        assert_eq!(to_unscaled(&Value::Decimal("12.5".into()), 2), Some(1250));
        assert_eq!(to_unscaled(&Value::Decimal("-3.25".into()), 2), Some(-325));
        assert_eq!(to_unscaled(&Value::Decimal("1.234".into()), 2), None);
        assert_eq!(to_unscaled(&Value::Text("abc".into()), 2), None);
        assert_eq!(scaled_text(1250, 2), "12.50");
        assert_eq!(scaled_text(-5, 2), "-0.05");
        assert_eq!(
            decimal_text(&(-325i128).to_be_bytes(), 2).as_deref(),
            Some("-3.25")
        );
    }

    #[test]
    fn a_decimal_scale_from_the_file_is_bounded() {
        use parquet::schema::types::ColumnPath;
        let column = |precision: i32, scale: i32| {
            let field = Type::primitive_type_builder("d", PhysicalType::BYTE_ARRAY)
                .with_logical_type(Some(LogicalType::Decimal { scale, precision }))
                .with_converted_type(ConvertedType::DECIMAL)
                .with_precision(precision)
                .with_scale(scale)
                .build()
                .unwrap();
            ColumnDescriptor::new(Arc::new(field), 1, 0, ColumnPath::from("d"))
        };
        assert!(check_decimal_scale(&column(38, 4)).is_ok());
        // The library accepts any precision for a BYTE_ARRAY decimal, so the scale with it.
        let error = check_decimal_scale(&column(2_000_000_000, 1_000_000_000)).unwrap_err();
        assert!(format!("{error:?}").contains("GGS-TRF-0041"), "{error:?}");
    }
}
