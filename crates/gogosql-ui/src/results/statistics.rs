//! Client statistics per run: when it ran, how long it
//! took, statements, result sets, rows read and changed, round trips, errors — the last runs
//! side by side, with the average, so a change to a query can be compared with the one before.

use crate::i18n::{format_elapsed, t};
use crate::theme::Palette;
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use std::time::Duration;

/// What one run of an editor did, measured on the client.
#[derive(Debug, Clone, PartialEq)]
pub struct RunStatistics {
    pub at: chrono::DateTime<chrono::Local>,
    pub elapsed: Duration,
    /// Time the engine took for the statements (sum of their elapsed times).
    pub server: Duration,
    pub statements: usize,
    pub result_sets: usize,
    pub rows_read: usize,
    pub rows_affected: i64,
    pub errors: usize,
    /// One round trip per statement sent.
    pub round_trips: usize,
    /// Approximate bytes of the rows read.
    pub bytes: usize,
}

impl RunStatistics {
    pub fn new() -> Self {
        Self {
            at: chrono::Local::now(),
            elapsed: Duration::ZERO,
            server: Duration::ZERO,
            statements: 0,
            result_sets: 0,
            rows_read: 0,
            rows_affected: 0,
            errors: 0,
            round_trips: 0,
            bytes: 0,
        }
    }

    /// Counts one statement outcome.
    pub fn add(&mut self, result: &gogosql_abstractions::StatementResult) {
        use gogosql_abstractions::StatementResult as R;
        match result {
            R::ResultSet(set) => {
                self.result_sets += 1;
                self.rows_read += set.rows.rows.len();
                self.bytes += approximate_bytes(&set.rows.rows);
                if set.result_set_index == 0 {
                    self.statements += 1;
                    self.round_trips += 1;
                    self.server += set.elapsed;
                }
            }
            R::AffectedRows {
                affected_rows,
                elapsed,
                ..
            } => {
                self.statements += 1;
                self.round_trips += 1;
                self.rows_affected += (*affected_rows).max(0);
                self.server += *elapsed;
            }
            R::SchemaChange { elapsed, .. } => {
                self.statements += 1;
                self.round_trips += 1;
                self.server += *elapsed;
            }
            R::Error { elapsed, .. } => {
                self.errors += 1;
                self.statements += 1;
                self.round_trips += 1;
                self.server += *elapsed;
            }
            R::Messages { .. } => {}
        }
    }
}

impl Default for RunStatistics {
    fn default() -> Self {
        Self::new()
    }
}

/// Rows measured exactly up to this many; past it, a spread sample of them is scaled up. The
/// result lands on the interface thread, which must not walk millions of cells for a statistic.
const MEASURED_ROWS: usize = 4096;

/// The approximate bytes of `rows`.
fn approximate_bytes(rows: &[Vec<gogosql_abstractions::Value>]) -> usize {
    let row_size = |r: &Vec<gogosql_abstractions::Value>| r.iter().map(value_size).sum::<usize>();
    if rows.len() <= MEASURED_ROWS {
        return rows.iter().map(row_size).sum();
    }
    let step = rows.len() / MEASURED_ROWS;
    let (sum, n) = rows
        .iter()
        .step_by(step)
        .fold((0usize, 0usize), |(s, n), r| (s + row_size(r), n + 1));
    (sum as f64 / n.max(1) as f64 * rows.len() as f64) as usize
}

fn value_size(v: &gogosql_abstractions::Value) -> usize {
    use gogosql_abstractions::Value as V;
    match v {
        V::Null => 0,
        V::Bool(_) => 1,
        V::Int(_) | V::UInt(_) | V::Float(_) => 8,
        V::Decimal(s) | V::Text(s) => s.len(),
        V::Bytes(b) => b.len(),
        V::Uuid(_) => 16,
        _ => 8,
    }
}

/// The statistics tab.
#[derive(Debug, Clone, Default)]
pub struct StatisticsView {
    pub runs: Vec<RunStatistics>,
}

impl StatisticsView {
    pub fn show(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        if self.runs.is_empty() {
            crate::widgets::placeholder(ui, t("Stats_None"));
            return;
        }
        // The last ten runs, newest first, and their average.
        let runs: Vec<&RunStatistics> = self.runs.iter().rev().take(10).collect();
        type Row = (&'static str, fn(&RunStatistics) -> f64, fn(f64) -> String);
        let rows: [Row; 9] = [
            (
                "Stats_Elapsed",
                |r| r.elapsed.as_secs_f64(),
                |v| format_elapsed(Duration::from_secs_f64(v)),
            ),
            (
                "Stats_Server",
                |r| r.server.as_secs_f64(),
                |v| format_elapsed(Duration::from_secs_f64(v)),
            ),
            (
                "Stats_Statements",
                |r| r.statements as f64,
                |v| format!("{v:.0}"),
            ),
            (
                "Stats_RoundTrips",
                |r| r.round_trips as f64,
                |v| format!("{v:.0}"),
            ),
            (
                "Stats_ResultSets",
                |r| r.result_sets as f64,
                |v| format!("{v:.0}"),
            ),
            (
                "Stats_RowsRead",
                |r| r.rows_read as f64,
                |v| format!("{v:.0}"),
            ),
            (
                "Stats_RowsAffected",
                |r| r.rows_affected as f64,
                |v| format!("{v:.0}"),
            ),
            ("Stats_Bytes", |r| r.bytes as f64, |v| format!("{v:.0}")),
            ("Stats_Errors", |r| r.errors as f64, |v| format!("{v:.0}")),
        ];
        egui::ScrollArea::horizontal().show(ui, |ui| {
            TableBuilder::new(ui)
                .striped(true)
                .column(Column::exact(160.0))
                .columns(Column::auto().at_least(90.0), runs.len() + 1)
                .header(24.0, |mut h| {
                    h.col(|ui| {
                        crate::widgets::header_band(ui);
                        ui.label(RichText::new(t("Stats_Measure")).strong());
                    });
                    for (i, r) in runs.iter().enumerate() {
                        h.col(|ui| {
                            crate::widgets::header_band(ui);
                            let label =
                                format!("#{} {}", self.runs.len() - i, r.at.format("%H:%M:%S"));
                            ui.label(RichText::new(label).strong());
                        });
                    }
                    h.col(|ui| {
                        crate::widgets::header_band(ui);
                        ui.label(RichText::new(t("Stats_Average")).strong());
                    });
                })
                .body(|mut body| {
                    for (key, get, show) in rows {
                        body.row(22.0, |mut row| {
                            row.col(|ui| {
                                ui.label(t(key));
                            });
                            let values: Vec<f64> = runs.iter().map(|r| get(r)).collect();
                            for (i, v) in values.iter().enumerate() {
                                row.col(|ui| {
                                    // Arrows against the previous run: what got better or worse.
                                    let previous = values.get(i + 1).copied();
                                    let arrow = match previous {
                                        Some(prev) if *v > prev => (" ▲", p.danger),
                                        Some(prev) if *v < prev => (" ▼", p.success),
                                        _ => ("", p.ink),
                                    };
                                    ui.label(show(*v));
                                    if !arrow.0.is_empty() {
                                        ui.label(RichText::new(arrow.0).color(arrow.1).size(10.0));
                                    }
                                });
                            }
                            row.col(|ui| {
                                let avg = values.iter().sum::<f64>() / values.len().max(1) as f64;
                                ui.label(RichText::new(show(avg)).color(p.ink_muted));
                            });
                        });
                    }
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::Value;

    #[test]
    fn bytes_are_exact_for_small_results_and_scaled_for_large_ones() {
        let row = || vec![Value::Int(1), Value::Text("abcd".into())];
        let small: Vec<_> = (0..10).map(|_| row()).collect();
        assert_eq!(approximate_bytes(&small), 120);
        let large: Vec<_> = (0..MEASURED_ROWS * 3 + 7).map(|_| row()).collect();
        assert_eq!(approximate_bytes(&large), large.len() * 12);
    }
}
