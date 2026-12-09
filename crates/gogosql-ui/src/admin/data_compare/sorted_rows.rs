//! The rows of one side of a data compare, sorted by key on disk: an external merge sort that
//! keeps at most one chunk of rows in memory whatever the size of the table.
//!
//! The query asks the engine for `ORDER BY` the key, but engines disagree on where NULLs go and
//! on how text collates, so the engine's order is only a hint: rows are buffered in chunks, each
//! chunk is sorted with [`SortKey`]'s own order and appended to the current run file while it
//! continues that run (the usual case when the engine's order matches), or starts a new run.
//! Runs are then merged, a bounded number at a time, into one stream.
//!
//! **Iterator** (GoF): [`SortedRows`] hands the merged rows out one at a time.

use gogosql_abstractions::Value;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};

/// One key column's value as the comparison orders it: NULL first, then numbers, then any other
/// text by its bytes. A number is held in its canonical decimal spelling ([`canonical`]), so
/// `7`, `7.00`, `7e0` and an integer 7 read on another engine are one key, and `-0` is `0`;
/// numbers order by value, ties (beyond a float's precision) by that spelling.
#[derive(Debug, Clone)]
pub(crate) enum KeyPart {
    Null,
    Number(f64, String),
    Text(String),
}

impl KeyPart {
    pub(crate) fn of(v: &Value) -> Self {
        match v.to_invariant_string() {
            None => Self::Null,
            Some(s) => match numeric(&s) {
                // `+ 0.0` makes -0 the same value as 0 for `total_cmp`.
                Some(n) => Self::Number(n + 0.0, canonical(&s).unwrap_or(s)),
                None => Self::Text(s),
            },
        }
    }

    pub(crate) fn text(&self) -> &str {
        match self {
            Self::Null => "NULL",
            Self::Number(_, s) | Self::Text(s) => s,
        }
    }
}

/// The value of a text that spells a finite number.
fn numeric(s: &str) -> Option<f64> {
    let first = s.as_bytes().first()?;
    if !(first.is_ascii_digit() || matches!(first, b'-' | b'+' | b'.')) {
        return None;
    }
    s.parse::<f64>().ok().filter(|n| n.is_finite())
}

/// A decimal number's one spelling: no sign on zero, no leading or trailing zeros, no
/// exponent unless the number is very large or very small (`7.00` → `7`, `-0.0` → `0`,
/// `1.5E3` → `1500`, `0.0700` → `0.07`). `None` for text that is not a plain decimal.
pub(crate) fn canonical(s: &str) -> Option<String> {
    let s = s.trim();
    let (negative, rest) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let (mantissa, exponent) = match rest.find(['e', 'E']) {
        Some(at) => (&rest[..at], rest[at + 1..].parse::<i64>().ok()?),
        None => (rest, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if int.is_empty() && frac.is_empty()
        || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let digits: String = int.chars().chain(frac.chars()).collect();
    let digits = digits.trim_start_matches('0');
    let trimmed = digits.trim_end_matches('0');
    if trimmed.is_empty() {
        return Some("0".into());
    }
    // Checked throughout: an exponent near `i64::MIN`/`MAX` is data, never a reason to panic.
    let exponent = exponent
        .checked_sub(i64::try_from(frac.len()).ok()?)?
        .checked_add(i64::try_from(digits.len() - trimmed.len()).ok()?)?;
    let sign = if negative { "-" } else { "" };
    let len = i64::try_from(trimmed.len()).ok()?;
    // How many digits the point moves left, when it does.
    let left = exponent.checked_neg().filter(|n| *n > 0);
    Some(if (0..=30).contains(&exponent) {
        format!("{sign}{trimmed}{}", "0".repeat(exponent as usize))
    } else if let Some(left) = left.filter(|l| *l < len) {
        let point = (len - left) as usize;
        format!("{sign}{}.{}", &trimmed[..point], &trimmed[point..])
    } else if let Some(zeros) = left.map(|l| l - len).filter(|z| *z <= 30) {
        format!("{sign}0.{}{trimmed}", "0".repeat(zeros as usize))
    } else {
        format!("{sign}{trimmed}e{exponent}")
    })
}

/// Whether two values are the same for the comparison: by canonical value for numbers
/// (`7` against `7.00` is no change), by invariant text otherwise; NULL is only NULL.
pub(crate) fn same_value(a: &Value, b: &Value) -> bool {
    KeyPart::of(a) == KeyPart::of(b)
}

impl Ord for KeyPart {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Null, Self::Null) => Ordering::Equal,
            (Self::Null, _) => Ordering::Less,
            (_, Self::Null) => Ordering::Greater,
            (Self::Number(a, s), Self::Number(b, t)) => a.total_cmp(b).then_with(|| s.cmp(t)),
            (Self::Number(..), Self::Text(_)) => Ordering::Less,
            (Self::Text(_), Self::Number(..)) => Ordering::Greater,
            (Self::Text(s), Self::Text(t)) => s.cmp(t),
        }
    }
}

impl PartialOrd for KeyPart {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for KeyPart {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for KeyPart {}

/// A row's key, one part per key column.
pub(crate) type SortKey = Vec<KeyPart>;

pub(crate) fn key_of(key: &[usize], row: &[Value]) -> SortKey {
    key.iter()
        .map(|i| row.get(*i).map_or(KeyPart::Null, KeyPart::of))
        .collect()
}

/// A row with its key.
pub(crate) type Keyed = (SortKey, Vec<Value>);

/// How much is held in memory and how many runs are merged at once.
#[derive(Clone, Copy)]
pub(crate) struct SortLimits {
    pub(crate) chunk_rows: usize,
    pub(crate) chunk_bytes: usize,
    pub(crate) fan_in: usize,
}

impl Default for SortLimits {
    fn default() -> Self {
        Self {
            chunk_rows: 50_000,
            chunk_bytes: 64 * 1024 * 1024,
            fan_in: 64,
        }
    }
}

/// **Builder** (GoF): collects the rows of one side into sorted runs on disk.
pub(crate) struct RunBuilder {
    key: Vec<usize>,
    limits: SortLimits,
    chunk: Vec<Keyed>,
    chunk_bytes: usize,
    runs: Vec<File>,
    current: Option<BufWriter<File>>,
    tail: Option<SortKey>,
}

impl RunBuilder {
    pub(crate) fn new(key: Vec<usize>, limits: SortLimits) -> Self {
        Self {
            key,
            limits,
            chunk: Vec::new(),
            chunk_bytes: 0,
            runs: Vec::new(),
            current: None,
            tail: None,
        }
    }

    pub(crate) fn push(&mut self, row: Vec<Value>) -> io::Result<()> {
        self.chunk_bytes += row.iter().map(approx_size).sum::<usize>();
        self.chunk.push((key_of(&self.key, &row), row));
        if self.chunk.len() >= self.limits.chunk_rows || self.chunk_bytes >= self.limits.chunk_bytes
        {
            self.flush()?;
        }
        Ok(())
    }

    /// Sorts the chunk (linear when the engine sent it in order) and writes it to the current
    /// run when it continues it, to a new run otherwise.
    fn flush(&mut self) -> io::Result<()> {
        if self.chunk.is_empty() {
            return Ok(());
        }
        self.chunk.sort_by(|a, b| a.0.cmp(&b.0));
        let continues = matches!(&self.tail, Some(t) if *t <= self.chunk[0].0);
        if !continues {
            self.close_run()?;
            self.current = Some(BufWriter::new(tempfile::tempfile()?));
        }
        let w = self.current.as_mut().expect("a run is open");
        for (_, row) in &self.chunk {
            write_row(w, row)?;
        }
        self.tail = self.chunk.pop().map(|(k, _)| k);
        self.chunk.clear();
        self.chunk_bytes = 0;
        Ok(())
    }

    fn close_run(&mut self) -> io::Result<()> {
        if let Some(w) = self.current.take() {
            self.runs.push(w.into_inner().map_err(|e| e.into_error())?);
        }
        Ok(())
    }

    /// The rows in key order; runs beyond the fan-in are merged into fewer runs first.
    pub(crate) fn finish(mut self) -> io::Result<SortedRows> {
        self.flush()?;
        self.close_run()?;
        let mut runs = self.runs;
        while runs.len() > self.limits.fan_in {
            let mut merged = Vec::with_capacity(runs.len().div_ceil(self.limits.fan_in));
            let mut rest = runs.into_iter();
            loop {
                let group: Vec<File> = rest.by_ref().take(self.limits.fan_in).collect();
                if group.is_empty() {
                    break;
                }
                let mut w = BufWriter::new(tempfile::tempfile()?);
                for row in SortedRows::merge(&self.key, group)? {
                    write_row(&mut w, &row?.1)?;
                }
                merged.push(w.into_inner().map_err(|e| e.into_error())?);
            }
            runs = merged;
        }
        SortedRows::merge(&self.key, runs)
    }

    /// The number of runs written so far (for the tests).
    #[cfg(test)]
    pub(crate) fn run_count(&self) -> usize {
        self.runs.len() + usize::from(self.current.is_some())
    }
}

/// The merged rows of a side, in key order; equal keys keep the order they were read in.
pub(crate) struct SortedRows {
    key: Vec<usize>,
    readers: Vec<BufReader<File>>,
    heap: BinaryHeap<Reverse<Head>>,
}

struct Head {
    key: SortKey,
    run: usize,
    row: Vec<Value>,
}

impl Ord for Head {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key.cmp(&other.key).then(self.run.cmp(&other.run))
    }
}
impl PartialOrd for Head {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Head {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Head {}

impl SortedRows {
    fn merge(key: &[usize], runs: Vec<File>) -> io::Result<Self> {
        let mut this = Self {
            key: key.to_vec(),
            readers: Vec::with_capacity(runs.len()),
            heap: BinaryHeap::with_capacity(runs.len()),
        };
        for mut f in runs {
            f.seek(SeekFrom::Start(0))?;
            this.readers.push(BufReader::with_capacity(64 * 1024, f));
        }
        for run in 0..this.readers.len() {
            this.advance(run)?;
        }
        Ok(this)
    }

    fn advance(&mut self, run: usize) -> io::Result<()> {
        if let Some(row) = read_row(&mut self.readers[run])? {
            self.heap.push(Reverse(Head {
                key: key_of(&self.key, &row),
                run,
                row,
            }));
        }
        Ok(())
    }
}

impl Iterator for SortedRows {
    type Item = io::Result<Keyed>;

    fn next(&mut self) -> Option<Self::Item> {
        let Reverse(head) = self.heap.pop()?;
        if let Err(e) = self.advance(head.run) {
            return Some(Err(e));
        }
        Some(Ok((head.key, head.row)))
    }
}

/// A rough size of a value in memory, to bound a chunk of wide rows.
fn approx_size(v: &Value) -> usize {
    std::mem::size_of::<Value>()
        + match v {
            Value::Text(s) | Value::Decimal(s) => s.len(),
            Value::Bytes(b) => b.len(),
            _ => 0,
        }
}

// The run format: a column count, then per value a tag and its payload. Nulls, integers,
// floats (bit for bit, NaN included) and text have their own tags; other values go as JSON.
const TAG_NULL: u8 = 0;
const TAG_INT: u8 = 1;
const TAG_FLOAT: u8 = 2;
const TAG_TEXT: u8 = 3;
const TAG_JSON: u8 = 4;

fn write_bytes(w: &mut impl Write, tag: u8, b: &[u8]) -> io::Result<()> {
    let len = u32::try_from(b.len()).map_err(|_| io::Error::other("value too large"))?;
    w.write_all(&[tag])?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(b)
}

pub(crate) fn write_row(w: &mut impl Write, row: &[Value]) -> io::Result<()> {
    let n = u32::try_from(row.len()).map_err(|_| io::Error::other("too many columns"))?;
    w.write_all(&n.to_le_bytes())?;
    for v in row {
        match v {
            Value::Null => w.write_all(&[TAG_NULL])?,
            Value::Int(i) => {
                w.write_all(&[TAG_INT])?;
                w.write_all(&i.to_le_bytes())?;
            }
            Value::Float(f) => {
                w.write_all(&[TAG_FLOAT])?;
                w.write_all(&f.to_bits().to_le_bytes())?;
            }
            Value::Text(s) => write_bytes(w, TAG_TEXT, s.as_bytes())?,
            other => write_bytes(w, TAG_JSON, &serde_json::to_vec(other)?)?,
        }
    }
    Ok(())
}

fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64(r: &mut impl Read) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_vec(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut b = vec![0u8; read_u32(r)? as usize];
    r.read_exact(&mut b)?;
    Ok(b)
}

/// The next row, `None` at the end of the run.
pub(crate) fn read_row(r: &mut impl Read) -> io::Result<Option<Vec<Value>>> {
    let n = match read_u32(r) {
        Ok(n) => n as usize,
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut row = Vec::with_capacity(n);
    for _ in 0..n {
        let mut tag = [0u8];
        r.read_exact(&mut tag)?;
        row.push(match tag[0] {
            TAG_NULL => Value::Null,
            TAG_INT => Value::Int(read_u64(r)? as i64),
            TAG_FLOAT => Value::Float(f64::from_bits(read_u64(r)?)),
            TAG_TEXT => Value::Text(String::from_utf8(read_vec(r)?).map_err(io::Error::other)?),
            TAG_JSON => serde_json::from_slice(&read_vec(r)?)?,
            t => return Err(io::Error::other(format!("bad value tag {t}"))),
        });
    }
    Ok(Some(row))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(v: Value) -> KeyPart {
        KeyPart::of(&v)
    }

    #[test]
    fn keys_order_null_first_then_numbers_then_text() {
        let mut keys = [
            part(Value::Text("b".into())),
            part(Value::Int(10)),
            part(Value::Null),
            part(Value::Text("9".into())),
            part(Value::Float(-1.5)),
            part(Value::Text("A".into())),
        ];
        keys.sort();
        let texts: Vec<&str> = keys.iter().map(KeyPart::text).collect();
        assert_eq!(texts, ["NULL", "-1.5", "9", "10", "A", "b"]);
        // An integer and the same number read as text are one key; NULL and '' are two.
        assert_eq!(part(Value::Int(7)), part(Value::Text("7".into())));
        assert_ne!(part(Value::Null), part(Value::Text(String::new())));
        // Spellings of one number are one key, across types.
        assert_eq!(part(Value::Int(7)), part(Value::Decimal("7.00".into())));
        assert_eq!(
            part(Value::Text("1".into())),
            part(Value::Text("1.0".into()))
        );
        assert_eq!(part(Value::Text("-0".into())), part(Value::Int(0)));
        assert_eq!(part(Value::Text("1.5E3".into())), part(Value::Int(1500)));
        assert_ne!(
            part(Value::Text("7".into())),
            part(Value::Text("7.01".into()))
        );
        assert!(same_value(&Value::Int(7), &Value::Decimal("7.00".into())));
    }

    #[test]
    fn canonical_spellings() {
        for (raw, want) in [
            ("7.00", "7"),
            ("-0.0", "0"),
            ("0.0700", "0.07"),
            ("+12", "12"),
            ("1e2", "100"),
            ("-2.5e-3", "-0.0025"),
            (".5", "0.5"),
            ("1e40", "1e40"),
        ] {
            assert_eq!(canonical(raw).as_deref(), Some(want), "{raw}");
        }
        assert_eq!(canonical("abc"), None);
        assert_eq!(canonical("1.2.3"), None);
        // Exponents at the edge of `i64` never panic.
        for raw in [
            "1e-9223372036854775808",
            "1.5e-9223372036854775807",
            "10e9223372036854775807",
        ] {
            let _ = canonical(raw);
            let _ = KeyPart::of(&Value::Text(raw.into()));
        }
        assert_eq!(
            canonical("1e-9223372036854775807").as_deref(),
            Some("1e-9223372036854775807")
        );
    }

    #[test]
    fn values_survive_the_run_format() {
        let row = vec![
            Value::Null,
            Value::Int(-3),
            Value::Float(f64::NAN),
            Value::Text("a\nb".into()),
            Value::Decimal("1.50".into()),
            Value::Bytes(vec![0, 255]),
            Value::Bool(true),
        ];
        let mut buf = Vec::new();
        write_row(&mut buf, &row).unwrap();
        let mut r = buf.as_slice();
        let back = read_row(&mut r).unwrap().unwrap();
        assert!(matches!(back[2], Value::Float(f) if f.is_nan()));
        assert_eq!(back[..2], row[..2]);
        assert_eq!(back[3..], row[3..]);
        assert!(read_row(&mut r).unwrap().is_none());
    }

    #[test]
    fn unordered_input_is_sorted_through_several_merge_passes() {
        let limits = SortLimits {
            chunk_rows: 3,
            chunk_bytes: usize::MAX,
            fan_in: 2,
        };
        let mut b = RunBuilder::new(vec![0], limits);
        let input: Vec<i64> = (0..50).map(|i| (i * 37) % 50).collect();
        for i in &input {
            b.push(vec![Value::Int(*i), Value::Text(format!("r{i}"))])
                .unwrap();
        }
        assert!(b.run_count() > 2);
        let out: Vec<i64> = b
            .finish()
            .unwrap()
            .map(|r| match r.unwrap().1[0] {
                Value::Int(i) => i,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(out, (0..50).collect::<Vec<_>>());
    }

    #[test]
    fn ordered_input_makes_a_single_run() {
        let limits = SortLimits {
            chunk_rows: 4,
            chunk_bytes: usize::MAX,
            fan_in: 2,
        };
        let mut b = RunBuilder::new(vec![0], limits);
        for i in 0..40 {
            b.push(vec![Value::Int(i)]).unwrap();
        }
        assert_eq!(b.run_count(), 1);
        assert_eq!(b.finish().unwrap().count(), 40);
    }
}
