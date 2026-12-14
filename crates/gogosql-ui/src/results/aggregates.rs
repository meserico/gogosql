//! Aggregates of the selected cells: count,
//! distinct, NULLs, and for numbers sum, average, minimum, maximum and median.

use super::copy::display;
use super::grid::{SortKey, compare_values, sort_key};
use gogosql_abstractions::{RowStore, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

/// One value as the distinct count and the grouping tell values apart, borrowed: numbers, dates
/// and times by their sort key, never formatted into a string per cell.
#[derive(Hash, PartialEq, Eq)]
pub(crate) enum Distinct<'a> {
    Null,
    Bytes(&'a [u8]),
    Text(&'a str),
    Other(SortKey<'a>),
}

impl<'a> Distinct<'a> {
    pub(crate) fn of(value: &'a Value) -> Self {
        match value {
            // Borrowed and whole: blobs compared byte by byte, text never copied.
            Value::Null => Distinct::Null,
            Value::Bytes(b) => Distinct::Bytes(b),
            Value::Text(t) => Distinct::Text(t),
            other => Distinct::Other(sort_key(other)),
        }
    }
}

/// Cells read by row id and column, edits included: the grid in the frame, a [`CellSource`] on
/// a background thread. The work over cells is written once against it.
pub trait Cells {
    fn cell(&self, row: usize, col: usize) -> &Value;
}

impl Cells for super::grid::ResultGrid {
    fn cell(&self, row: usize, col: usize) -> &Value {
        self.value(row, col)
    }
}

/// Selections up to this many cells are summed in the frame; larger ones on a background
/// thread, so extending a selection over millions of cells never stalls the window.
pub const INLINE_CELLS: usize = 50_000;

/// The cells a background job reads: the rows shared, the edits of the rows it reads copied
/// (only those), the view rows and columns in order.
pub struct CellSource {
    pub rows: Arc<RowStore>,
    pub changes: HashMap<usize, BTreeMap<usize, Value>>,
    pub view_rows: Vec<usize>,
    pub columns: Vec<usize>,
}

impl Cells for CellSource {
    fn cell(&self, row: usize, col: usize) -> &Value {
        static NULL: Value = Value::Null;
        if let Some(v) = self.changes.get(&row).and_then(|c| c.get(&col)) {
            return v;
        }
        if super::grid::is_new_row(row) {
            return &NULL;
        }
        self.rows
            .rows
            .get(row)
            .and_then(|r| r.get(col))
            .unwrap_or(&NULL)
    }
}

impl CellSource {
    fn values<'a>(&'a self, cancel: &'a AtomicBool) -> impl Iterator<Item = &'a Value> + 'a {
        self.view_rows
            .iter()
            .take_while(move |_| !cancel.load(Ordering::Relaxed))
            .flat_map(move |&r| self.columns.iter().map(move |&c| self.cell(r, c)))
    }
}

/// **Proxy** (GoF): work over a grid's cells running on a background thread (aggregates of a
/// large selection, Find, Replace All, grouping, Top values). Dropping it (what it was for
/// changed) cancels the work through the flag the work reads.
pub struct CellJob<T> {
    rx: Receiver<T>,
    cancel: Arc<AtomicBool>,
}

impl<T: Send + 'static> CellJob<T> {
    /// Starts `work` over `source`; `ctx` repaints when the result lands.
    pub fn spawn(
        source: CellSource,
        ctx: &egui::Context,
        work: impl FnOnce(&CellSource, &AtomicBool) -> T + Send + 'static,
    ) -> Self {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let out = work(&source, &flag);
            if !flag.load(Ordering::Relaxed) {
                let _ = tx.send(out);
                ctx.request_repaint();
            }
        });
        Self { rx, cancel }
    }

    /// The result once computed.
    pub fn poll(&self) -> Option<T> {
        self.rx.try_recv().ok()
    }
}

impl<T> Drop for CellJob<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The one owner of a background [`CellJob`] and of what it was started for: the job lives only
/// while the view that shows it asks for it, for the same key.
///
/// [`JobSlot::poll`] with a key that no longer matches (the view, the columns, the find text or
/// options changed) drops the job, and so cancels it. A job that nobody polled during a frame
/// (its find bar, panel or menu closed) is dropped by [`JobSlot::sweep`], which the grid calls
/// once at the end of every frame.
pub struct JobSlot<K, T> {
    running: std::cell::RefCell<Option<(K, CellJob<T>)>>,
    /// Whether the job was started or polled since the last sweep.
    wanted: std::cell::Cell<bool>,
}

impl<K, T> Default for JobSlot<K, T> {
    fn default() -> Self {
        Self {
            running: std::cell::RefCell::new(None),
            wanted: std::cell::Cell::new(false),
        }
    }
}

/// What [`JobSlot::poll`] found.
pub enum JobPoll<T> {
    /// No job runs for this key (none was started, or the one running was for another key and
    /// is now cancelled).
    Idle,
    /// The job for this key is still working.
    Running,
    /// The job for this key finished; the slot is empty again.
    Done(T),
}

impl<K, T: Send + 'static> JobSlot<K, T> {
    /// Starts `job` for `key`, cancelling the one running.
    pub fn start(&self, key: K, job: CellJob<T>) {
        *self.running.borrow_mut() = Some((key, job));
        self.wanted.set(true);
    }

    /// The job's state for what the caller needs now, `same` telling whether the running job's
    /// key still stands for it. A job whose key no longer matches is cancelled.
    pub fn poll(&self, same: impl FnOnce(&K) -> bool) -> JobPoll<T> {
        let mut running = self.running.borrow_mut();
        let Some((key, job)) = running.as_ref() else {
            return JobPoll::Idle;
        };
        if !same(key) {
            *running = None;
            return JobPoll::Idle;
        }
        self.wanted.set(true);
        match job.poll() {
            Some(out) => {
                *running = None;
                JobPoll::Done(out)
            }
            None => JobPoll::Running,
        }
    }

    /// Whether a job is running.
    pub fn is_running(&self) -> bool {
        self.running.borrow().is_some()
    }

    /// Cancels the running job.
    pub fn cancel(&self) {
        *self.running.borrow_mut() = None;
    }

    /// End of frame: a job nobody started or polled since the last sweep is cancelled.
    pub fn sweep(&self) {
        if !self.wanted.replace(false) {
            self.cancel();
        }
    }
}

/// Aggregates of a large selection being computed.
pub type RunningAggregates = CellJob<Aggregates>;

/// Starts the aggregates of `source` on a background thread.
pub fn spawn_aggregates(source: CellSource, ctx: &egui::Context) -> RunningAggregates {
    CellJob::spawn(source, ctx, |s, flag| compute(s.values(flag)))
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Aggregates {
    pub count: usize,
    pub nulls: usize,
    pub distinct: usize,
    pub numbers: usize,
    pub sum: Option<f64>,
    pub avg: Option<f64>,
    pub min: Option<String>,
    pub max: Option<String>,
    pub median: Option<f64>,
}

pub fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::UInt(u) => Some(*u as f64),
        Value::Float(f) => Some(*f),
        Value::Decimal(d) => d.parse().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// The aggregates of `values`, read once as they stream by.
pub fn compute<'a>(values: impl IntoIterator<Item = &'a Value>) -> Aggregates {
    let mut a = Aggregates::default();
    let mut distinct = HashSet::new();
    let mut numbers: Vec<f64> = Vec::new();
    let mut min: Option<&Value> = None;
    let mut max: Option<&Value> = None;
    for v in values {
        a.count += 1;
        if v.is_null() {
            a.nulls += 1;
            continue;
        }
        distinct.insert(Distinct::of(v));
        if let Some(n) = number(v).filter(|_| !matches!(v, Value::Bool(_))) {
            numbers.push(n);
        }
        if min.is_none_or(|m| compare_values(v, m).is_lt()) {
            min = Some(v);
        }
        if max.is_none_or(|m| compare_values(v, m).is_gt()) {
            max = Some(v);
        }
    }
    a.distinct = distinct.len();
    a.numbers = numbers.len();
    a.min = min.map(display);
    a.max = max.map(display);
    if !numbers.is_empty() {
        let sum: f64 = numbers.iter().sum();
        a.sum = Some(sum);
        a.avg = Some(sum / numbers.len() as f64);
        // The median needs only the middle values: a selection, not a full sort, under the
        // same total order as every other sort (NaN has a place).
        let mid = numbers.len() / 2;
        let even = numbers.len().is_multiple_of(2);
        let (lower, upper, _) = numbers.select_nth_unstable_by(mid, f64::total_cmp);
        let upper = *upper;
        a.median = Some(if even {
            let below = lower
                .iter()
                .copied()
                .max_by(f64::total_cmp)
                .unwrap_or(upper);
            (below + upper) / 2.0
        } else {
            upper
        });
    }
    a
}

/// A number written compactly for the status line.
pub fn short(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{n:.0}")
    } else {
        let s = format!("{n:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_the_usual_aggregates() {
        let vals = [
            Value::Int(1),
            Value::Int(3),
            Value::Null,
            Value::Int(3),
            Value::Int(5),
        ];
        let refs: Vec<&Value> = vals.iter().collect();
        let a = compute(refs.iter().copied());
        assert_eq!(a.count, 5);
        assert_eq!(a.nulls, 1);
        assert_eq!(a.distinct, 3);
        assert_eq!(a.sum, Some(12.0));
        assert_eq!(a.median, Some(3.0));
        assert_eq!(a.min.as_deref(), Some("1"));
        assert_eq!(a.max.as_deref(), Some("5"));
    }

    #[test]
    fn a_background_job_sums_the_selected_cells() {
        let rows = Arc::new(RowStore {
            rows: (0..10)
                .map(|i| vec![Value::Int(i), Value::Int(1)])
                .collect(),
            is_truncated: false,
            cursor: None,
        });
        let mut changes = HashMap::new();
        changes.insert(0usize, BTreeMap::from([(0usize, Value::Int(100))]));
        let source = CellSource {
            rows,
            changes,
            view_rows: (0..10).collect(),
            columns: vec![0],
        };
        let job = spawn_aggregates(source, &egui::Context::default());
        let a = loop {
            if let Some(a) = job.poll() {
                break a;
            }
            std::thread::yield_now();
        };
        assert_eq!(a.count, 10);
        assert_eq!(a.sum, Some(145.0));
    }

    #[test]
    fn distinct_blobs_count_apart_past_their_prefix() {
        let a = vec![1u8; 100];
        let mut b = a.clone();
        b[99] = 2;
        let vals = [Value::Bytes(a.clone()), Value::Bytes(b), Value::Bytes(a)];
        let refs: Vec<&Value> = vals.iter().collect();
        assert_eq!(compute(refs.iter().copied()).distinct, 2);
    }

    #[test]
    fn median_is_total_with_nan_and_even_counts() {
        let vals = [Value::Int(4), Value::Int(1), Value::Int(3), Value::Int(2)];
        let refs: Vec<&Value> = vals.iter().collect();
        assert_eq!(compute(refs.iter().copied()).median, Some(2.5));
        let vals = [
            Value::Float(f64::NAN),
            Value::Int(1),
            Value::Text("9".into()),
        ];
        let refs: Vec<&Value> = vals.iter().collect();
        let a = compute(refs.iter().copied());
        assert_eq!(a.numbers, 2);
        assert!(a.median.is_some_and(f64::is_nan));
    }
}
