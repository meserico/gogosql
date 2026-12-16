//! Two results compared: rows are matched by key
//! columns (or by position), cells that differ are marked, numbers can differ within a
//! tolerance, and columns can be left out of the comparison.

use super::copy::{display_prefix, full_text};
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette;
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor, GgsError};
use gogosql_abstractions::{ResultSet, Value};
use std::collections::{HashMap, HashSet, VecDeque};

/// How a row of the comparison came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowDiff {
    Same,
    Changed,
    OnlyLeft,
    OnlyRight,
}

/// One row of the comparison: the left and right rows (indexes) and the differing columns.
#[derive(Debug, Clone, PartialEq)]
pub struct DiffRow {
    pub left: Option<usize>,
    pub right: Option<usize>,
    pub kind: RowDiff,
    pub changed: HashSet<usize>,
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::UInt(u) => Some(*u as f64),
        Value::Float(f) => Some(*f),
        Value::Decimal(d) => d.parse().ok(),
        _ => None,
    }
}

/// An exact number written canonically (`+007.50` → `7.5`, `-0` → `0`): integers and plain
/// decimals, which must compare digit by digit (ids past 2^53, decimals past 15 digits lose
/// precision as `f64`). `None` for floats and for decimals in exponent notation.
fn exact_number(v: &Value) -> Option<String> {
    let text = match v {
        Value::Int(i) => return Some(i.to_string()),
        Value::UInt(u) => return Some(u.to_string()),
        Value::Decimal(d) => d.trim(),
        _ => return None,
    };
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
    if int.is_empty() && frac.is_empty()
        || !int.chars().chain(frac.chars()).all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let int = int.trim_start_matches('0');
    let frac = frac.trim_end_matches('0');
    let mut out = String::new();
    if negative && !(int.is_empty() && frac.is_empty()) {
        out.push('-');
    }
    out.push_str(if int.is_empty() { "0" } else { int });
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    Some(out)
}

/// Whether two cells count as equal. With a tolerance, numbers within it; without one,
/// integers and decimals exactly (never through `f64`), floats by value, anything else by
/// value (blobs byte by byte) or by full text. NaN equals NaN either way.
pub fn equal(a: &Value, b: &Value, tolerance: f64) -> bool {
    if tolerance > 0.0
        && let (Some(x), Some(y)) = (number(a), number(b))
    {
        return x == y || (x - y).abs() <= tolerance || (x.is_nan() && y.is_nan());
    }
    if let (Some(x), Some(y)) = (exact_number(a), exact_number(b)) {
        return x == y;
    }
    match (a, b) {
        (Value::Bytes(x), Value::Bytes(y)) => return x == y,
        (Value::Bytes(_), _) | (_, Value::Bytes(_)) => return false,
        _ => {}
    }
    match (number(a), number(b)) {
        (Some(x), Some(y)) => x == y || (x.is_nan() && y.is_nan()),
        _ => a == b || full_text(a) == full_text(b),
    }
}

/// One column of the comparison: the left column and the right column of the same name. Left
/// columns come first, in order (so a left index is also a pair index), then right-only ones.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnPair {
    pub name: String,
    pub left: Option<usize>,
    pub right: Option<usize>,
}

/// Pairs the columns of two results by name (case-insensitive).
pub fn pair_columns(left: &ResultSet, right: &ResultSet) -> Vec<ColumnPair> {
    let mut pairs: Vec<ColumnPair> = left
        .columns
        .iter()
        .enumerate()
        .map(|(i, c)| ColumnPair {
            name: c.name.clone(),
            left: Some(i),
            right: right
                .columns
                .iter()
                .position(|r| r.name.eq_ignore_ascii_case(&c.name)),
        })
        .collect();
    for (i, c) in right.columns.iter().enumerate() {
        if !pairs.iter().any(|p| p.right == Some(i)) {
            pairs.push(ColumnPair {
                name: c.name.clone(),
                left: None,
                right: Some(i),
            });
        }
    }
    pairs
}

/// One cell of a row key, borrowed from the row: blobs by their full bytes, exact numbers
/// canonically, anything else by its full text (never the shortened display).
#[derive(Hash, PartialEq, Eq)]
enum KeyPart<'a> {
    Null,
    Bytes(&'a [u8]),
    Text(String),
}

fn key_part(v: &Value) -> KeyPart<'_> {
    match v {
        Value::Null => KeyPart::Null,
        Value::Bytes(b) => KeyPart::Bytes(b),
        v => KeyPart::Text(exact_number(v).or_else(|| full_text(v)).unwrap_or_default()),
    }
}

/// Compares two results column by column (matched by name, see [`pair_columns`]). `keys` are
/// pair indexes of left columns identifying a row; empty compares by position. `ignored` and
/// the returned `changed` sets are pair indexes too. A column on one side only counts as changed
/// on every matched row. Rows sharing a key pair in order: the n-th left row of a key with the
/// n-th right row of it; the rows left over are one-sided.
pub fn diff(
    left: &ResultSet,
    right: &ResultSet,
    keys: &[usize],
    ignored: &HashSet<usize>,
    tolerance: f64,
) -> Vec<DiffRow> {
    diff_until(left, right, keys, ignored, tolerance, &|| false)
        .map(|d| d.rows)
        .unwrap_or_default()
}

/// Rows compared between two looks at `cancelled`.
const CANCEL_CHECK_ROWS: usize = 4096;

/// [`diff`], given up (`None`) as soon as `cancelled` says so; it is asked once per block of
/// rows. The result also counts the right rows whose key another right row has.
fn diff_until(
    left: &ResultSet,
    right: &ResultSet,
    keys: &[usize],
    ignored: &HashSet<usize>,
    tolerance: f64,
    cancelled: &dyn Fn() -> bool,
) -> Option<Diffed> {
    let stop = |i: usize| i.is_multiple_of(CANCEL_CHECK_ROWS) && cancelled();
    let pairs = pair_columns(left, right);
    let compare_rows = |l: usize, r: usize| -> HashSet<usize> {
        let lrow = &left.rows.rows[l];
        let rrow = &right.rows.rows[r];
        pairs
            .iter()
            .enumerate()
            .filter(|(c, _)| !ignored.contains(c))
            .filter(|(_, pair)| match (pair.left, pair.right) {
                (Some(lc), Some(rc)) => !equal(
                    lrow.get(lc).unwrap_or(&Value::Null),
                    rrow.get(rc).unwrap_or(&Value::Null),
                    tolerance,
                ),
                _ => true,
            })
            .map(|(c, _)| c)
            .collect()
    };
    let matched_row = |l: usize, r: usize| {
        let changed = compare_rows(l, r);
        DiffRow {
            left: Some(l),
            right: Some(r),
            kind: if changed.is_empty() {
                RowDiff::Same
            } else {
                RowDiff::Changed
            },
            changed,
        }
    };
    let only = |left: Option<usize>, right: Option<usize>, kind| DiffRow {
        left,
        right,
        kind,
        changed: HashSet::new(),
    };
    let key_columns: Option<Vec<(usize, usize)>> = keys
        .iter()
        .map(|k| pairs.get(*k).and_then(|p| Some((p.left?, p.right?))))
        .collect();
    let mut out = Vec::new();
    // A key column missing on the right cannot match rows: the comparison goes by position and
    // says so (the keys menu offers only matched columns, but the engine's key may not be).
    let keys_unmatched = !keys.is_empty() && key_columns.is_none();
    let key_columns = match key_columns {
        Some(k) if !k.is_empty() => k,
        _ => {
            let n = left.rows.rows.len().max(right.rows.rows.len());
            for i in 0..n {
                if stop(i) {
                    return None;
                }
                let l = (i < left.rows.rows.len()).then_some(i);
                let r = (i < right.rows.rows.len()).then_some(i);
                out.push(match (l, r) {
                    (Some(l), Some(r)) => matched_row(l, r),
                    (l, r) if l.is_some() => only(l, r, RowDiff::OnlyLeft),
                    (l, r) => only(l, r, RowDiff::OnlyRight),
                });
            }
            let mut done = Diffed::new(out, 0, 0);
            done.keys_unmatched = keys_unmatched;
            return Some(done);
        }
    };
    fn key_of<'a>(
        row: &'a [Value],
        columns: &[(usize, usize)],
        right_side: bool,
    ) -> Vec<KeyPart<'a>> {
        columns
            .iter()
            .map(|&(l, r)| {
                key_part(
                    row.get(if right_side { r } else { l })
                        .unwrap_or(&Value::Null),
                )
            })
            .collect()
    }
    // Every right row of a key, in order: a key need not be unique.
    let mut right_index: HashMap<Vec<KeyPart<'_>>, VecDeque<usize>> = HashMap::new();
    for (i, row) in right.rows.rows.iter().enumerate() {
        if stop(i) {
            return None;
        }
        right_index
            .entry(key_of(row, &key_columns, true))
            .or_default()
            .push_back(i);
    }
    let duplicates = right_index.values().map(|rows| rows.len() - 1).sum();
    let mut matched = vec![false; right.rows.rows.len()];
    // Left keys seen, to count the left rows sharing one.
    let mut left_seen: HashSet<Vec<KeyPart<'_>>> = HashSet::new();
    let mut left_duplicates = 0;
    for (l, row) in left.rows.rows.iter().enumerate() {
        if stop(l) {
            return None;
        }
        let key = key_of(row, &key_columns, false);
        let paired = right_index.get_mut(&key).and_then(|rows| rows.pop_front());
        if !left_seen.insert(key) {
            left_duplicates += 1;
        }
        match paired {
            Some(r) => {
                matched[r] = true;
                out.push(matched_row(l, r));
            }
            None => out.push(only(Some(l), None, RowDiff::OnlyLeft)),
        }
    }
    for (r, done) in matched.iter().enumerate() {
        if !done {
            out.push(only(None, Some(r), RowDiff::OnlyRight));
        }
    }
    Some(Diffed::new(out, left_duplicates, duplicates))
}

/// A finished diff, made on a background task.
struct Diffed {
    rows: Vec<DiffRow>,
    /// Rows of each kind (Same, Changed, OnlyLeft, OnlyRight).
    counts: [usize; 4],
    /// Left rows whose key is not unique.
    left_duplicates: usize,
    /// Right rows whose key is not unique (paired in order with the left rows of that key).
    duplicates: usize,
    /// Some key column has no counterpart on the right: rows were compared by position.
    keys_unmatched: bool,
}

impl Diffed {
    fn new(rows: Vec<DiffRow>, left_duplicates: usize, duplicates: usize) -> Self {
        let mut counts = [0; 4];
        for r in &rows {
            counts[match r.kind {
                RowDiff::Same => 0,
                RowDiff::Changed => 1,
                RowDiff::OnlyLeft => 2,
                RowDiff::OnlyRight => 3,
            }] += 1;
        }
        Self {
            rows,
            counts,
            left_duplicates,
            duplicates,
            keys_unmatched: false,
        }
    }
}

/// The compare tab. The diff runs as a background task (the results are shared, not copied),
/// so a large comparison never blocks the window; a new diff cancels the one running.
pub struct CompareView {
    left: (String, ResultSet),
    right: (String, ResultSet),
    columns: Vec<ColumnPair>,
    keys: Vec<usize>,
    ignored: HashSet<usize>,
    tolerance: f64,
    only_differences: bool,
    rows: Vec<DiffRow>,
    dirty: bool,
    counts: [usize; 4],
    /// Left and right rows sharing a key, from the last diff.
    duplicates: (usize, usize),
    /// The last diff went by position because a key column is missing on the right.
    keys_unmatched: bool,
    /// The diff being made, when one is running.
    pending: Option<Pending<Diffed>>,
    /// Indexes into `rows` of the rows shown, and the "only differences" they were taken for;
    /// `None` until taken from the latest diff (an empty list is a valid answer, not a miss).
    shown: Option<(Vec<usize>, bool)>,
}

impl CompareView {
    pub fn new(left: (String, ResultSet), right: (String, ResultSet)) -> Self {
        // The engine's key, when the left result has one, is the natural match.
        let keys = left.1.identity.key_ordinals.clone();
        let columns = pair_columns(&left.1, &right.1);
        Self {
            left,
            right,
            columns,
            keys,
            ignored: HashSet::new(),
            tolerance: 0.0,
            only_differences: true,
            rows: Vec::new(),
            dirty: true,
            counts: [0; 4],
            duplicates: (0, 0),
            keys_unmatched: false,
            pending: None,
            shown: None,
        }
    }

    /// Starts the diff again with the current keys, ignored columns and tolerance. A diff
    /// already running is cancelled (dropping its `Pending` does it) and stops at its next block
    /// of rows.
    fn refresh(&mut self, state: &AppState) {
        self.pending = None;
        let (left, right) = (self.left.1.clone(), self.right.1.clone());
        let (keys, ignored, tolerance) = (self.keys.clone(), self.ignored.clone(), self.tolerance);
        let descriptor = BackgroundTaskDescriptor::new("Compare_Comparing")
            .category(BackgroundTaskCategory::General);
        self.pending = Some(state.spawn(descriptor, move |_, token| {
            diff_until(&left, &right, &keys, &ignored, tolerance, &|| {
                token.is_cancelled()
            })
            .ok_or(GgsError::Cancelled)
        }));
        self.dirty = false;
    }

    /// Takes the diff once its task is done (a failure was reported by the task service).
    fn poll(&mut self) {
        if let Some(Ok(done)) = crate::tasks::take_finished(&mut self.pending) {
            self.rows = done.rows;
            self.counts = done.counts;
            self.duplicates = (done.left_duplicates, done.duplicates);
            self.keys_unmatched = done.keys_unmatched;
            self.shown = None;
        }
    }

    pub fn show(&mut self, ui: &mut Ui, state: &AppState) {
        let p = Palette::of(ui.ctx());
        if self.dirty {
            self.refresh(state);
        }
        self.poll();
        let counts = self.counts;
        crate::widgets::toolbar(ui, |ui| {
            ui.label(
                RichText::new(format!(
                    "{}  {}  {}",
                    self.left.0,
                    egui_phosphor::regular::ARROWS_LEFT_RIGHT,
                    self.right.0
                ))
                .strong(),
            );
            crate::widgets::toolbar_separator(ui);
            ui.menu_button(t("Compare_Keys"), |ui| {
                for (i, c) in self.left.1.columns.iter().enumerate() {
                    let mut on = self.keys.contains(&i);
                    // A column with no counterpart on the right cannot match rows.
                    let matched = self.columns.get(i).is_some_and(|p| p.right.is_some());
                    let reason = tf("Compare_KeyNotOnRight", &[&c.name]);
                    if ui
                        .add_enabled(matched || on, egui::Checkbox::new(&mut on, &c.name))
                        .on_disabled_hover_text(reason)
                        .changed()
                    {
                        if on {
                            self.keys.push(i);
                        } else {
                            self.keys.retain(|k| *k != i);
                        }
                        self.dirty = true;
                    }
                }
            });
            ui.menu_button(t("Compare_Ignore"), |ui| {
                for (i, c) in self.columns.iter().enumerate() {
                    let mut on = self.ignored.contains(&i);
                    if ui.checkbox(&mut on, &c.name).changed() {
                        if on {
                            self.ignored.insert(i);
                        } else {
                            self.ignored.remove(&i);
                        }
                        self.dirty = true;
                    }
                }
            });
            ui.label(t("Compare_Tolerance"));
            let r = crate::widgets::name_field(
                ui.add(
                    egui::DragValue::new(&mut self.tolerance)
                        .speed(0.001)
                        .range(0.0..=f64::MAX),
                ),
                t("Compare_Tolerance"),
            );
            // A drag reports a change on every frame: the diff is made once it ends.
            if r.drag_stopped() || (r.changed() && !r.dragged()) {
                self.dirty = true;
            }
            ui.checkbox(&mut self.only_differences, t("Compare_OnlyDifferences"));
            crate::widgets::toolbar_separator(ui);
            if self.pending.is_some() {
                ui.add(egui::Spinner::new());
            }
            ui.label(
                RichText::new(tf(
                    "Compare_Summary",
                    &[&counts[0], &counts[1], &counts[2], &counts[3]],
                ))
                .size(12.0)
                .color(p.ink_muted),
            );
            if self.duplicates.0 > 0 {
                ui.label(
                    RichText::new(tf("Compare_DuplicateLeftKeys", &[&self.duplicates.0]))
                        .size(12.0)
                        .color(p.warning),
                );
            }
            if self.duplicates.1 > 0 {
                ui.label(
                    RichText::new(tf("Compare_DuplicateKeys", &[&self.duplicates.1]))
                        .size(12.0)
                        .color(p.warning),
                );
            }
            if self.keys_unmatched {
                ui.label(
                    RichText::new(t("Compare_KeysUnmatched"))
                        .size(12.0)
                        .color(p.warning),
                );
            }
        });
        if self.dirty {
            self.refresh(state);
        }
        if self.pending.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        if self
            .shown
            .as_ref()
            .is_none_or(|(_, only)| *only != self.only_differences)
        {
            let only = self.only_differences;
            self.shown = Some((
                self.rows
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| !only || r.kind != RowDiff::Same)
                    .map(|(i, _)| i)
                    .collect(),
                only,
            ));
        }
        let shown = self.shown.as_ref().map_or(&[][..], |(s, _)| s.as_slice());
        let rows = &self.rows;
        let columns = &self.columns;
        let (left_rows, right_rows) = (&self.left.1.rows.rows, &self.right.1.rows.rows);
        egui::ScrollArea::horizontal()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                TableBuilder::new(ui)
                    .striped(true)
                    .column(Column::exact(28.0))
                    .columns(
                        Column::initial(140.0)
                            .at_least(40.0)
                            .clip(true)
                            .resizable(true),
                        columns.len(),
                    )
                    .header(24.0, |mut h| {
                        h.col(|ui| crate::widgets::header_band(ui));
                        for c in columns {
                            h.col(|ui| {
                                crate::widgets::header_band(ui);
                                ui.label(RichText::new(&c.name).strong());
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(22.0, shown.len(), |mut row| {
                            let d = &rows[shown[row.index()]];
                            let (mark, color) = match d.kind {
                                RowDiff::Same => ("=", p.ink_muted),
                                RowDiff::Changed => ("≠", p.warning),
                                RowDiff::OnlyLeft => ("−", p.danger),
                                RowDiff::OnlyRight => ("+", p.success),
                            };
                            row.col(|ui| {
                                ui.label(RichText::new(mark).color(color).strong());
                            });
                            for (c, pair) in columns.iter().enumerate() {
                                row.col(|ui| {
                                    let l = d
                                        .left
                                        .zip(pair.left)
                                        .and_then(|(i, lc)| left_rows[i].get(lc));
                                    let r = d
                                        .right
                                        .zip(pair.right)
                                        .and_then(|(i, rc)| right_rows[i].get(rc));
                                    // Cut as the grid cuts a cell, borrowed where it can be:
                                    // visible cells are drawn every frame.
                                    fn text(v: Option<&Value>) -> std::borrow::Cow<'_, str> {
                                        match v {
                                            None => "".into(),
                                            Some(Value::Null) => "NULL".into(),
                                            Some(v) => {
                                                display_prefix(v, super::grid_tools::CELL_CHARS)
                                            }
                                        }
                                    }
                                    if d.changed.contains(&c) {
                                        ui.painter().rect_filled(
                                            ui.max_rect(),
                                            0.0,
                                            p.warning_soft,
                                        );
                                        ui.label(
                                            RichText::new(format!("{} → {}", text(l), text(r)))
                                                .color(p.ink),
                                        )
                                        // Built only while hovered.
                                        .on_hover_ui(
                                            |ui| {
                                                ui.label(text(l).as_ref());
                                                ui.label(text(r).as_ref());
                                            },
                                        );
                                    } else {
                                        let v = if d.left.is_some() { l } else { r };
                                        ui.label(text(v).as_ref());
                                    }
                                });
                            }
                        });
                    });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{ResultColumn, RowStore, StatementInfo, ValueKind};
    use std::sync::Arc;

    fn set(rows: Vec<Vec<Value>>) -> ResultSet {
        ResultSet {
            statement: StatementInfo {
                index: 0,
                text: String::new(),
                start_offset: 0,
                length: 0,
                start_line: 1,
                kind: Default::default(),
            },
            elapsed: Default::default(),
            result_set_index: 0,
            columns: vec![
                ResultColumn {
                    ordinal: 0,
                    name: "id".into(),
                    engine_type_name: "int".into(),
                    kind: ValueKind::Int,
                    hidden: false,
                },
                ResultColumn {
                    ordinal: 1,
                    name: "v".into(),
                    engine_type_name: "float".into(),
                    kind: ValueKind::Float,
                    hidden: false,
                },
            ],
            rows: Arc::new(RowStore {
                rows,
                is_truncated: false,
                cursor: None,
            }),
            identity: Default::default(),
        }
    }

    #[test]
    fn matches_by_key_with_tolerance() {
        let a = set(vec![
            vec![Value::Int(1), Value::Float(1.0)],
            vec![Value::Int(2), Value::Float(2.0)],
        ]);
        let b = set(vec![
            vec![Value::Int(2), Value::Float(2.05)],
            vec![Value::Int(3), Value::Float(3.0)],
        ]);
        let d = diff(&a, &b, &[0], &HashSet::new(), 0.1);
        let kinds: Vec<_> = d.iter().map(|r| r.kind).collect();
        assert_eq!(
            kinds,
            vec![RowDiff::OnlyLeft, RowDiff::Same, RowDiff::OnlyRight]
        );
        let d = diff(&a, &b, &[0], &HashSet::new(), 0.0);
        assert_eq!(d[1].kind, RowDiff::Changed);
    }

    #[test]
    fn duplicate_keys_pair_in_order() {
        let rows = || {
            set(vec![
                vec![Value::Int(1), Value::Float(1.0)],
                vec![Value::Int(1), Value::Float(2.0)],
                vec![Value::Int(1), Value::Float(3.0)],
            ])
        };
        let d = diff(&rows(), &rows(), &[0], &HashSet::new(), 0.0);
        assert!(d.iter().all(|r| r.kind == RowDiff::Same), "{d:?}");
        assert_eq!(d.len(), 3);
        // One right row fewer: the last left row of the key is left over.
        let mut right = rows();
        Arc::make_mut(&mut right.rows).rows.pop();
        let done = diff_until(&rows(), &right, &[0], &HashSet::new(), 0.0, &|| false).unwrap();
        let kinds: Vec<_> = done.rows.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, vec![RowDiff::Same, RowDiff::Same, RowDiff::OnlyLeft]);
        assert_eq!(done.duplicates, 1);
        assert_eq!(done.left_duplicates, 2);
        assert_eq!(done.counts, [2, 0, 1, 0]);
    }

    #[test]
    fn a_key_missing_on_the_right_is_said() {
        let a = set(vec![vec![Value::Int(1), Value::Float(1.0)]]);
        let mut b = a.clone();
        b.columns[0].name = "other".into();
        let done = diff_until(&a, &b, &[0], &HashSet::new(), 0.0, &|| false).unwrap();
        assert!(done.keys_unmatched);
        let done = diff_until(&a, &a, &[0], &HashSet::new(), 0.0, &|| false).unwrap();
        assert!(!done.keys_unmatched);
    }

    #[test]
    fn a_cancelled_diff_stops() {
        let a = set(vec![vec![Value::Int(1), Value::Float(1.0)]]);
        assert!(diff_until(&a, &a, &[0], &HashSet::new(), 0.0, &|| true).is_none());
    }

    #[test]
    fn equal_infinities_are_equal_with_a_tolerance() {
        let inf = Value::Float(f64::INFINITY);
        assert!(equal(&inf, &inf, 0.5));
        assert!(!equal(&inf, &Value::Float(f64::NEG_INFINITY), 0.5));
    }

    #[test]
    fn large_integers_and_long_decimals_compare_exactly() {
        assert!(!equal(
            &Value::Int(9_007_199_254_740_993),
            &Value::Int(9_007_199_254_740_992),
            0.0
        ));
        assert!(!equal(
            &Value::UInt(1_800_000_000_000_000_001),
            &Value::Int(1_800_000_000_000_000_000),
            0.0
        ));
        assert!(!equal(
            &Value::Decimal("0.12345678901234567890".into()),
            &Value::Decimal("0.12345678901234567891".into()),
            0.0
        ));
        assert!(equal(
            &Value::Decimal("+007.50".into()),
            &Value::Decimal("7.5".into()),
            0.0
        ));
        assert!(equal(&Value::Int(7), &Value::Decimal("7.000".into()), 0.0));
        assert!(equal(&Value::Decimal("-0.0".into()), &Value::Int(0), 0.0));
        // With a tolerance, numbers are compared as numbers.
        assert!(equal(
            &Value::Int(10),
            &Value::Decimal("10.04".into()),
            0.05
        ));
    }

    #[test]
    fn blobs_compare_in_full_and_key_by_full_value() {
        let mut x = vec![7u8; 100];
        let mut y = x.clone();
        y[99] = 8;
        assert!(!equal(
            &Value::Bytes(x.clone()),
            &Value::Bytes(y.clone()),
            0.0
        ));
        assert!(equal(
            &Value::Bytes(x.clone()),
            &Value::Bytes(x.clone()),
            0.0
        ));
        let a = set(vec![vec![Value::Int(1), Value::Bytes(x.clone())]]);
        let b = set(vec![vec![Value::Int(1), Value::Bytes(y.clone())]]);
        assert_eq!(
            diff(&a, &b, &[0], &HashSet::new(), 0.0)[0].kind,
            RowDiff::Changed
        );
        // Keyed on a long binary column: rows sharing only a prefix never pair up.
        x[0] = 1;
        let a = set(vec![vec![Value::Bytes(x.clone()), Value::Float(1.0)]]);
        let b = set(vec![vec![Value::Bytes(y), Value::Float(1.0)]]);
        let kinds: Vec<_> = diff(&a, &b, &[0], &HashSet::new(), 0.0)
            .iter()
            .map(|r| r.kind)
            .collect();
        assert_eq!(kinds, vec![RowDiff::OnlyLeft, RowDiff::OnlyRight]);
        let c = set(vec![vec![Value::Bytes(x), Value::Float(1.0)]]);
        assert_eq!(
            diff(&a, &c, &[0], &HashSet::new(), 0.0)[0].kind,
            RowDiff::Same
        );
    }

    #[test]
    fn nan_is_equal_with_or_without_tolerance() {
        assert!(equal(&Value::Float(f64::NAN), &Value::Float(f64::NAN), 0.0));
        assert!(equal(&Value::Float(f64::NAN), &Value::Float(f64::NAN), 0.5));
    }

    #[test]
    fn right_only_columns_are_shown_and_counted() {
        let a = set(vec![vec![Value::Int(1), Value::Float(1.0)]]);
        let mut b = set(vec![vec![Value::Int(1), Value::Float(1.0), Value::Int(9)]]);
        let mut extra = b.columns[0].clone();
        extra.name = "extra".into();
        extra.ordinal = 2;
        b.columns.push(extra);
        let pairs = pair_columns(&a, &b);
        assert_eq!(pairs.len(), 3);
        assert_eq!((pairs[2].left, pairs[2].right), (None, Some(2)));
        let d = diff(&a, &b, &[0], &HashSet::new(), 0.0);
        assert_eq!(d[0].kind, RowDiff::Changed);
        assert!(d[0].changed.contains(&2));
        let ignored: HashSet<usize> = [2].into();
        assert_eq!(diff(&a, &b, &[0], &ignored, 0.0)[0].kind, RowDiff::Same);
    }
}
