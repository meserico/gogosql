//! Two results compared: rows are matched by key
//! columns (or by position), cells that differ are marked, numbers can differ within a
//! tolerance, and columns can be left out of the comparison.

use super::copy::display;
use crate::i18n::{t, tf};
use crate::theme::Palette;
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use gogosql_abstractions::{ResultSet, Value};
use std::collections::{HashMap, HashSet};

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
/// value or text.
pub fn equal(a: &Value, b: &Value, tolerance: f64) -> bool {
    if tolerance > 0.0
        && let (Some(x), Some(y)) = (number(a), number(b))
    {
        return (x - y).abs() <= tolerance;
    }
    if let (Some(x), Some(y)) = (exact_number(a), exact_number(b)) {
        return x == y;
    }
    match (number(a), number(b)) {
        (Some(x), Some(y)) => x == y || (x.is_nan() && y.is_nan()),
        _ => a == b || display(a) == display(b),
    }
}

/// Compares two results column by column (matched by name). `keys` are left-column indexes
/// identifying a row; empty compares by position.
pub fn diff(
    left: &ResultSet,
    right: &ResultSet,
    keys: &[usize],
    ignored: &HashSet<usize>,
    tolerance: f64,
) -> Vec<DiffRow> {
    // Left column → right column, by name.
    let map: Vec<Option<usize>> = left
        .columns
        .iter()
        .map(|c| {
            right
                .columns
                .iter()
                .position(|r| r.name.eq_ignore_ascii_case(&c.name))
        })
        .collect();
    let compare_rows = |l: usize, r: usize| -> HashSet<usize> {
        let lrow = &left.rows.rows[l];
        let rrow = &right.rows.rows[r];
        (0..left.columns.len())
            .filter(|c| !ignored.contains(c))
            .filter(|&c| match map[c] {
                Some(rc) => !equal(
                    lrow.get(c).unwrap_or(&Value::Null),
                    rrow.get(rc).unwrap_or(&Value::Null),
                    tolerance,
                ),
                None => true,
            })
            .collect()
    };
    let mut out = Vec::new();
    if keys.is_empty()
        || keys
            .iter()
            .any(|k| map.get(*k).copied().flatten().is_none())
    {
        let n = left.rows.rows.len().max(right.rows.rows.len());
        for i in 0..n {
            let l = (i < left.rows.rows.len()).then_some(i);
            let r = (i < right.rows.rows.len()).then_some(i);
            out.push(match (l, r) {
                (Some(l), Some(r)) => {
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
                }
                (Some(l), None) => DiffRow {
                    left: Some(l),
                    right: None,
                    kind: RowDiff::OnlyLeft,
                    changed: HashSet::new(),
                },
                (None, Some(r)) => DiffRow {
                    left: None,
                    right: Some(r),
                    kind: RowDiff::OnlyRight,
                    changed: HashSet::new(),
                },
                (None, None) => continue,
            });
        }
        return out;
    }
    let key_of = |row: &[Value], cols: &[usize]| -> String {
        cols.iter()
            .map(|c| display(row.get(*c).unwrap_or(&Value::Null)))
            .collect::<Vec<_>>()
            .join("\u{1}")
    };
    let right_keys: Vec<usize> = keys.iter().filter_map(|k| map[*k]).collect();
    let mut right_index: HashMap<String, usize> = HashMap::new();
    for (i, row) in right.rows.rows.iter().enumerate() {
        right_index.entry(key_of(row, &right_keys)).or_insert(i);
    }
    let mut matched = HashSet::new();
    for (l, row) in left.rows.rows.iter().enumerate() {
        match right_index.get(&key_of(row, keys)) {
            Some(&r) => {
                matched.insert(r);
                let changed = compare_rows(l, r);
                out.push(DiffRow {
                    left: Some(l),
                    right: Some(r),
                    kind: if changed.is_empty() {
                        RowDiff::Same
                    } else {
                        RowDiff::Changed
                    },
                    changed,
                });
            }
            None => out.push(DiffRow {
                left: Some(l),
                right: None,
                kind: RowDiff::OnlyLeft,
                changed: HashSet::new(),
            }),
        }
    }
    for r in 0..right.rows.rows.len() {
        if !matched.contains(&r) {
            out.push(DiffRow {
                left: None,
                right: Some(r),
                kind: RowDiff::OnlyRight,
                changed: HashSet::new(),
            });
        }
    }
    out
}

/// The compare tab.
pub struct CompareView {
    left: (String, ResultSet),
    right: (String, ResultSet),
    keys: Vec<usize>,
    ignored: HashSet<usize>,
    tolerance: f64,
    only_differences: bool,
    rows: Vec<DiffRow>,
    dirty: bool,
    /// Rows of each kind (Same, Changed, OnlyLeft, OnlyRight), counted when the diff is made.
    counts: [usize; 4],
    /// Left column → right column, by name.
    right_map: Vec<Option<usize>>,
    /// Indexes into `rows` of the rows shown, and the "only differences" they were taken for.
    shown: (Vec<usize>, bool),
}

impl CompareView {
    pub fn new(left: (String, ResultSet), right: (String, ResultSet)) -> Self {
        // The engine's key, when the left result has one, is the natural match.
        let keys = left.1.identity.key_ordinals.clone();
        Self {
            left,
            right,
            keys,
            ignored: HashSet::new(),
            tolerance: 0.0,
            only_differences: true,
            rows: Vec::new(),
            dirty: true,
            counts: [0; 4],
            right_map: Vec::new(),
            shown: (Vec::new(), true),
        }
    }

    /// Makes the diff again with the current keys, ignored columns and tolerance, and what the
    /// view derives from it.
    fn refresh(&mut self) {
        self.rows = diff(
            &self.left.1,
            &self.right.1,
            &self.keys,
            &self.ignored,
            self.tolerance,
        );
        self.counts = [0; 4];
        for r in &self.rows {
            self.counts[match r.kind {
                RowDiff::Same => 0,
                RowDiff::Changed => 1,
                RowDiff::OnlyLeft => 2,
                RowDiff::OnlyRight => 3,
            }] += 1;
        }
        self.right_map = self
            .left
            .1
            .columns
            .iter()
            .map(|c| {
                self.right
                    .1
                    .columns
                    .iter()
                    .position(|r| r.name.eq_ignore_ascii_case(&c.name))
            })
            .collect();
        self.shown.0.clear();
        self.dirty = false;
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        if self.dirty {
            self.refresh();
        }
        let counts = self.counts;
        crate::widgets::toolbar(ui, |ui| {
            ui.label(RichText::new(format!("{}  ⇄  {}", self.left.0, self.right.0)).strong());
            crate::widgets::toolbar_separator(ui);
            ui.menu_button(t("Compare_Keys"), |ui| {
                for (i, c) in self.left.1.columns.iter().enumerate() {
                    let mut on = self.keys.contains(&i);
                    if ui.checkbox(&mut on, &c.name).changed() {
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
                for (i, c) in self.left.1.columns.iter().enumerate() {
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
            if crate::widgets::name_field(
                ui.add(
                    egui::DragValue::new(&mut self.tolerance)
                        .speed(0.001)
                        .range(0.0..=f64::MAX),
                ),
                &t("Compare_Tolerance"),
            )
            .changed()
            {
                self.dirty = true;
            }
            ui.checkbox(&mut self.only_differences, t("Compare_OnlyDifferences"));
            crate::widgets::toolbar_separator(ui);
            ui.label(
                RichText::new(tf(
                    "Compare_Summary",
                    &[&counts[0], &counts[1], &counts[2], &counts[3]],
                ))
                .size(12.0)
                .color(p.muted),
            );
        });
        if self.dirty {
            self.refresh();
        }
        if self.shown.1 != self.only_differences
            || (self.shown.0.is_empty() && !self.rows.is_empty())
        {
            let only = self.only_differences;
            self.shown = (
                self.rows
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| !only || r.kind != RowDiff::Same)
                    .map(|(i, _)| i)
                    .collect(),
                only,
            );
        }
        let shown = &self.shown.0;
        let rows = &self.rows;
        let columns = &self.left.1.columns;
        let right_map = &self.right_map;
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
                        h.col(|_| {});
                        for c in columns {
                            h.col(|ui| {
                                ui.label(RichText::new(&c.name).strong());
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(22.0, shown.len(), |mut row| {
                            let d = &rows[shown[row.index()]];
                            let (mark, color) = match d.kind {
                                RowDiff::Same => ("=", p.muted),
                                RowDiff::Changed => ("≠", p.warning),
                                RowDiff::OnlyLeft => ("−", p.danger),
                                RowDiff::OnlyRight => ("+", p.success),
                            };
                            row.col(|ui| {
                                ui.label(RichText::new(mark).color(color).strong());
                            });
                            for (c, rc) in right_map.iter().enumerate() {
                                row.col(|ui| {
                                    let l = d.left.and_then(|i| self.left.1.rows.rows[i].get(c));
                                    let r = d.right.and_then(|i| {
                                        rc.and_then(|rc| self.right.1.rows.rows[i].get(rc))
                                    });
                                    let text = |v: Option<&Value>| match v {
                                        None => String::new(),
                                        Some(Value::Null) => "NULL".to_string(),
                                        Some(v) => display(v),
                                    };
                                    if d.changed.contains(&c) {
                                        ui.painter().rect_filled(
                                            ui.max_rect(),
                                            0.0,
                                            p.warning.gamma_multiply(0.18),
                                        );
                                        ui.label(
                                            RichText::new(format!("{} → {}", text(l), text(r)))
                                                .color(p.foreground),
                                        )
                                        .on_hover_text(format!("{}\n{}", text(l), text(r)));
                                    } else {
                                        let v = if d.left.is_some() { l } else { r };
                                        ui.label(text(v));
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
}
