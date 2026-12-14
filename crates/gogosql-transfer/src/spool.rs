//! A temporary file of rows, for writers whose file layout depends on every value before the first
//! one can be written (Parquet fixes each column's physical type in its schema up front). Rows go
//! to disk as they arrive and are read back one at a time, so an export holds no full copy of the
//! result in memory.

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use gogosql_abstractions::{DataRow, Interval, Value};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};

/// Rows written to a temporary file, deleted when it is dropped. The writer and every reader open
/// the file on their own, so each keeps its own position: reading never moves where the next row
/// is written, and two readers never disturb each other.
pub struct RowSpool {
    file: tempfile::NamedTempFile,
    writer: BufWriter<File>,
    rows: usize,
}

impl RowSpool {
    pub fn new() -> io::Result<Self> {
        let file = tempfile::NamedTempFile::new()?;
        let writer = BufWriter::new(file.reopen()?);
        Ok(Self {
            file,
            writer,
            rows: 0,
        })
    }

    pub fn push(&mut self, row: &[Value]) -> io::Result<()> {
        write_u64(&mut self.writer, row.len() as u64)?;
        for value in row {
            write_value(&mut self.writer, value)?;
        }
        self.rows += 1;
        Ok(())
    }

    /// Reads every row back from the start; may be called more than once.
    pub fn read(&mut self) -> io::Result<SpoolReader> {
        self.writer.flush()?;
        Ok(SpoolReader {
            reader: BufReader::new(self.file.reopen()?),
            remaining: self.rows,
        })
    }
}

/// The rows of a [`RowSpool`], in the order they were written.
pub struct SpoolReader {
    reader: BufReader<File>,
    remaining: usize,
}

impl Iterator for SpoolReader {
    type Item = io::Result<DataRow>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        Some(read_row(&mut self.reader))
    }
}

fn read_row(r: &mut impl Read) -> io::Result<DataRow> {
    let len = read_u64(r)? as usize;
    (0..len).map(|_| read_value(r)).collect()
}

fn write_u64(w: &mut impl Write, n: u64) -> io::Result<()> {
    w.write_all(&n.to_le_bytes())
}

fn write_i64(w: &mut impl Write, n: i64) -> io::Result<()> {
    w.write_all(&n.to_le_bytes())
}

fn write_i32(w: &mut impl Write, n: i32) -> io::Result<()> {
    w.write_all(&n.to_le_bytes())
}

fn write_bytes(w: &mut impl Write, b: &[u8]) -> io::Result<()> {
    write_u64(w, b.len() as u64)?;
    w.write_all(b)
}

fn read_array<const N: usize>(r: &mut impl Read) -> io::Result<[u8; N]> {
    let mut buf = [0u8; N];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

fn read_u64(r: &mut impl Read) -> io::Result<u64> {
    Ok(u64::from_le_bytes(read_array(r)?))
}

fn read_i64(r: &mut impl Read) -> io::Result<i64> {
    Ok(i64::from_le_bytes(read_array(r)?))
}

fn read_i32(r: &mut impl Read) -> io::Result<i32> {
    Ok(i32::from_le_bytes(read_array(r)?))
}

fn read_bytes(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let len = read_u64(r)? as usize;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

fn read_string(r: &mut impl Read) -> io::Result<String> {
    String::from_utf8(read_bytes(r)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn corrupt() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "The row spool is corrupt.")
}

/// Seconds and nanoseconds since midnight; a leap second keeps its nanoseconds above 10^9.
fn write_time(w: &mut impl Write, t: &NaiveTime) -> io::Result<()> {
    write_i64(w, i64::from(t.num_seconds_from_midnight()))?;
    write_i64(w, i64::from(t.nanosecond()))
}

fn read_time(r: &mut impl Read) -> io::Result<NaiveTime> {
    let secs = u32::try_from(read_i64(r)?).map_err(|_| corrupt())?;
    let nanos = u32::try_from(read_i64(r)?).map_err(|_| corrupt())?;
    NaiveTime::from_num_seconds_from_midnight_opt(secs, nanos).ok_or_else(corrupt)
}

fn write_datetime(w: &mut impl Write, dt: &NaiveDateTime) -> io::Result<()> {
    write_i32(w, dt.date().num_days_from_ce())?;
    write_time(w, &dt.time())
}

fn read_datetime(r: &mut impl Read) -> io::Result<NaiveDateTime> {
    let date = NaiveDate::from_num_days_from_ce_opt(read_i32(r)?).ok_or_else(corrupt)?;
    Ok(date.and_time(read_time(r)?))
}

fn write_value(w: &mut impl Write, value: &Value) -> io::Result<()> {
    match value {
        Value::Null => w.write_all(&[0]),
        Value::Bool(b) => w.write_all(&[1, u8::from(*b)]),
        Value::Int(i) => {
            w.write_all(&[2])?;
            write_i64(w, *i)
        }
        Value::UInt(u) => {
            w.write_all(&[3])?;
            write_u64(w, *u)
        }
        Value::Float(f) => {
            w.write_all(&[4])?;
            write_u64(w, f.to_bits())
        }
        Value::Decimal(d) => {
            w.write_all(&[5])?;
            write_bytes(w, d.as_bytes())
        }
        Value::Text(t) => {
            w.write_all(&[6])?;
            write_bytes(w, t.as_bytes())
        }
        Value::Bytes(b) => {
            w.write_all(&[7])?;
            write_bytes(w, b)
        }
        Value::Date(d) => {
            w.write_all(&[8])?;
            write_i32(w, d.num_days_from_ce())
        }
        Value::Time(t) => {
            w.write_all(&[9])?;
            write_time(w, t)
        }
        Value::DateTime(dt) => {
            w.write_all(&[10])?;
            write_datetime(w, dt)
        }
        Value::DateTimeTz(dt) => {
            w.write_all(&[11])?;
            write_datetime(w, &dt.naive_local())?;
            write_i32(w, dt.offset().local_minus_utc())
        }
        Value::Uuid(u) => {
            w.write_all(&[12])?;
            w.write_all(u.as_bytes())
        }
        Value::Interval(iv) => {
            w.write_all(&[13])?;
            write_i32(w, iv.months)?;
            write_i32(w, iv.days)?;
            write_i64(w, iv.micros)
        }
    }
}

fn read_value(r: &mut impl Read) -> io::Result<Value> {
    let [tag] = read_array::<1>(r)?;
    Ok(match tag {
        0 => Value::Null,
        1 => Value::Bool(read_array::<1>(r)?[0] != 0),
        2 => Value::Int(read_i64(r)?),
        3 => Value::UInt(read_u64(r)?),
        4 => Value::Float(f64::from_bits(read_u64(r)?)),
        5 => Value::Decimal(read_string(r)?),
        6 => Value::Text(read_string(r)?),
        7 => Value::Bytes(read_bytes(r)?),
        8 => Value::Date(NaiveDate::from_num_days_from_ce_opt(read_i32(r)?).ok_or_else(corrupt)?),
        9 => Value::Time(read_time(r)?),
        10 => Value::DateTime(read_datetime(r)?),
        11 => {
            let local = read_datetime(r)?;
            let offset = FixedOffset::east_opt(read_i32(r)?).ok_or_else(corrupt)?;
            let dt: DateTime<FixedOffset> = local
                .and_local_timezone(offset)
                .single()
                .ok_or_else(corrupt)?;
            Value::DateTimeTz(dt)
        }
        12 => Value::Uuid(uuid::Uuid::from_bytes(read_array(r)?)),
        13 => Value::Interval(Interval::new(read_i32(r)?, read_i32(r)?, read_i64(r)?)),
        _ => return Err(corrupt()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_of_value_comes_back_unchanged() {
        let date = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
        let time = NaiveTime::from_hms_nano_opt(23, 59, 59, 1_500_000_000).unwrap();
        let offset = FixedOffset::east_opt(-(5 * 3600 + 30 * 60)).unwrap();
        let row = vec![
            Value::Null,
            Value::Bool(true),
            Value::Int(i64::MIN),
            Value::UInt(u64::MAX),
            Value::Float(f64::NAN),
            Value::Decimal("-12.50".into()),
            Value::Text("città".into()),
            Value::Bytes(vec![0, 255]),
            Value::Date(date),
            Value::Time(time),
            Value::DateTime(date.and_time(time)),
            Value::DateTimeTz(
                date.and_hms_opt(1, 2, 3)
                    .unwrap()
                    .and_local_timezone(offset)
                    .unwrap(),
            ),
            Value::Uuid(uuid::Uuid::from_u128(42)),
            Value::Interval(Interval::new(-14, 3, 5)),
        ];
        let mut spool = RowSpool::new().unwrap();
        spool.push(&row).unwrap();
        spool.push(&[]).unwrap();
        for _ in 0..2 {
            let back: Vec<DataRow> = spool.read().unwrap().map(Result::unwrap).collect();
            assert_eq!(back.len(), 2);
            assert!(matches!(back[0][4], Value::Float(f) if f.is_nan()));
            assert_eq!(back[0][..4], row[..4]);
            assert_eq!(back[0][5..], row[5..]);
            assert!(back[1].is_empty());
        }
    }

    #[test]
    fn rows_pushed_after_a_read_are_appended_and_readers_are_independent() {
        let mut spool = RowSpool::new().unwrap();
        spool.push(&[Value::Int(1)]).unwrap();
        let mut early = spool.read().unwrap();
        assert_eq!(early.next().unwrap().unwrap(), vec![Value::Int(1)]);
        spool.push(&[Value::Int(2)]).unwrap();
        let all: Vec<DataRow> = spool.read().unwrap().map(Result::unwrap).collect();
        assert_eq!(all, vec![vec![Value::Int(1)], vec![Value::Int(2)]]);
        assert!(early.next().is_none());
    }
}
