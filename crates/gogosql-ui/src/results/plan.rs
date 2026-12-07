//! The execution plan view: a table of operators with exclusive and inclusive time or cost
//! coloured by weight and estimate errors flagged, the tree,
//! the diagram and the flame graph, the engine's text and native document, and plans pinned to
//! compare with a later one.

use super::plan_graph;
use crate::i18n::{t, tf};
use crate::icons;
use crate::theme::Palette;
use crate::widgets::IconButton;
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use gogosql_abstractions::{ExecutionPlan, ExecutionPlanNode};
use parking_lot::Mutex;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Table,
    Tree,
    Diagram,
    Flame,
    Text,
    Compare,
}

/// Plans pinned for comparison, shared by every result pane: (label, plan).
/// Shared, so pinning and reading the list never copy a plan (nor its native document).
static PINNED: Mutex<Vec<(String, Arc<ExecutionPlan>)>> = Mutex::new(Vec::new());

pub struct PlanView {
    pub plan: Arc<ExecutionPlan>,
    /// The diagram's and the flame graph's layout, made once: the plan never changes.
    layout: Option<plan_graph::PlanLayout>,
    pub statement: String,
    mode: Mode,
    zoom: f32,
    compare_with: usize,
    /// Outline the heaviest root-to-leaf chain in the diagram.
    heavy: bool,
    /// The "Export SVG…" save dialog, while open.
    svg_dialog: Option<crate::file_dialogs::PendingDialog>,
    /// The outcome of the last SVG export, written on a background thread.
    svg_result: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    svg_status: Option<Result<String, String>>,
}

/// One operator flattened for the table.
struct Line<'a> {
    depth: usize,
    node: &'a ExecutionPlanNode,
}

fn flatten<'a>(nodes: &'a [ExecutionPlanNode], depth: usize, out: &mut Vec<Line<'a>>) {
    for n in nodes {
        out.push(Line { depth, node: n });
        flatten(&n.children, depth + 1, out);
    }
}

/// Totals of a plan for comparisons.
fn totals(plan: &ExecutionPlan) -> (usize, f64, Option<f64>, Option<f64>) {
    let mut lines = Vec::new();
    flatten(&plan.roots, 0, &mut lines);
    let cost = plan.roots.iter().filter_map(|r| r.estimated_cost).sum();
    let time = plan
        .roots
        .iter()
        .filter_map(|r| r.total_time_ms())
        .reduce(|a, b| a + b);
    (lines.len(), cost, time, plan.execution_ms)
}

impl PlanView {
    pub fn new(plan: ExecutionPlan, statement: String) -> Self {
        let mode = if plan.has_tree() {
            Mode::Table
        } else {
            Mode::Text
        };
        Self {
            plan: Arc::new(plan),
            layout: None,
            statement,
            mode,
            zoom: 1.0,
            compare_with: 0,
            heavy: true,
            svg_dialog: None,
            svg_result: None,
            svg_status: None,
        }
    }

    /// Draws the view; returns SQL to open in an editor (the native plan or the statement).
    pub fn show(&mut self, ui: &mut Ui) -> Option<String> {
        let p = Palette::of(ui.ctx());
        let mut open = None;
        let tree = self.plan.has_tree();
        crate::widgets::toolbar(ui, |ui| {
            if tree {
                ui.selectable_value(
                    &mut self.mode,
                    Mode::Table,
                    format!("{}  {}", icons::TABLE, t("Plan_TableView")),
                );
                ui.selectable_value(
                    &mut self.mode,
                    Mode::Tree,
                    format!("{}  {}", icons::EXPLAIN, t("Plan_TreeView")),
                );
                ui.selectable_value(
                    &mut self.mode,
                    Mode::Diagram,
                    format!(
                        "{}  {}",
                        egui_phosphor::regular::TREE_STRUCTURE,
                        t("Plan_Diagram")
                    ),
                );
                ui.selectable_value(
                    &mut self.mode,
                    Mode::Flame,
                    format!("{}  {}", egui_phosphor::regular::FIRE, t("Plan_Flame")),
                );
            }
            ui.selectable_value(
                &mut self.mode,
                Mode::Text,
                format!("{}  {}", icons::TEXT, t("Plan_TextView")),
            );
            if !PINNED.lock().is_empty() {
                ui.selectable_value(
                    &mut self.mode,
                    Mode::Compare,
                    format!(
                        "{}  {}",
                        egui_phosphor::regular::GIT_DIFF,
                        t("Plan_Compare")
                    ),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(IconButton::new(icons::COPY, t("Plan_CopyText")))
                    .clicked()
                {
                    ui.ctx().copy_text(self.plan.text.clone());
                }
                if let Some(native) = &self.plan.native {
                    if ui
                        .add(IconButton::new(
                            egui_phosphor::regular::BRACKETS_CURLY,
                            t("Plan_CopyNative"),
                        ))
                        .clicked()
                    {
                        ui.ctx().copy_text(native.clone());
                    }
                    if ui
                        .add(IconButton::new(
                            egui_phosphor::regular::ARROW_SQUARE_OUT,
                            t("Plan_OpenNative"),
                        ))
                        .clicked()
                    {
                        open = Some(native.clone());
                    }
                }
                if ui
                    .add(IconButton::new(
                        egui_phosphor::regular::PUSH_PIN,
                        t("Plan_Pin"),
                    ))
                    .clicked()
                {
                    let label: String = self
                        .statement
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(60)
                        .collect();
                    let mut pinned = PINNED.lock();
                    pinned.push((label, Arc::clone(&self.plan)));
                    if pinned.len() > 10 {
                        pinned.remove(0);
                    }
                }
            });
        });
        let mut info = Vec::new();
        if self.plan.is_estimated {
            info.push(t("Plan_Estimated"));
        }
        if let Some(ms) = self.plan.planning_ms {
            info.push(tf("Plan_PlanningTime", &[&format!("{ms:.2}")]));
        }
        if let Some(ms) = self.plan.execution_ms {
            info.push(tf("Plan_ExecutionTime", &[&format!("{ms:.2}")]));
        }
        if !info.is_empty() {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!("{}  {}", icons::INFO, info.join("  ·  ")))
                            .size(12.0)
                            .color(p.muted),
                    );
                });
        }
        match self.mode {
            Mode::Table => self.table(ui),
            Mode::Diagram => {
                self.diagram_bar(ui, p);
                let layout = self
                    .layout
                    .get_or_insert_with(|| plan_graph::PlanLayout::new(&self.plan));
                plan_graph::diagram(ui, &self.plan, layout, &mut self.zoom, self.heavy);
            }
            Mode::Flame => {
                let layout = self
                    .layout
                    .get_or_insert_with(|| plan_graph::PlanLayout::new(&self.plan));
                plan_graph::flame(ui, &self.plan, layout);
            }
            Mode::Compare => self.compare(ui),
            Mode::Tree | Mode::Text => {
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                if self.mode == Mode::Text {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&self.plan.text).monospace(),
                                        )
                                        .selectable(true),
                                    );
                                } else {
                                    for (i, node) in self.plan.roots.iter().enumerate() {
                                        node_ui(ui, node, &format!("{i}"), p);
                                    }
                                }
                            });
                    });
            }
        }
        open
    }

    /// Above the diagram: the heaviest-path toggle and the SVG export (the file is written on a
    /// background thread).
    fn diagram_bar(&mut self, ui: &mut Ui, p: &Palette) {
        use crate::file_dialogs::{self, DialogPurpose};
        if let Some(answer) = self.svg_dialog.as_ref().and_then(|d| d.poll()) {
            self.svg_dialog = None;
            if let Some(path) = answer {
                let layout = self
                    .layout
                    .get_or_insert_with(|| plan_graph::PlanLayout::new(&self.plan));
                let svg = plan_graph::to_svg(&self.plan, layout, p, self.heavy);
                let (tx, rx) = std::sync::mpsc::channel();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let shown = path.display().to_string();
                    let _ = tx.send(
                        gogosql_persistence::write_atomic(&path, svg.as_bytes())
                            .map(|_| shown)
                            .map_err(super::file_io::io_error_text),
                    );
                    ctx.request_repaint();
                });
                self.svg_result = Some(rx);
            }
        }
        if let Some(outcome) = self.svg_result.as_ref().and_then(|r| r.try_recv().ok()) {
            self.svg_result = None;
            self.svg_status = Some(outcome);
        }
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.checkbox(&mut self.heavy, t("Plan_HeaviestPath"))
                .on_hover_text(t("Plan_HeaviestPathHint"));
            if ui
                .add_enabled(
                    self.svg_dialog.is_none() && self.svg_result.is_none(),
                    egui::Button::new(format!(
                        "{}  {}",
                        egui_phosphor::regular::EXPORT,
                        t("Plan_ExportSvg")
                    )),
                )
                .clicked()
            {
                self.svg_dialog = Some(file_dialogs::save_file(
                    ui.ctx(),
                    DialogPurpose::Other("plan-svg".into()),
                    t("Plan_ExportSvg"),
                    "plan.svg".into(),
                    vec![("SVG".into(), vec!["svg".into()])],
                ));
            }
            match &self.svg_status {
                Some(Ok(path)) => {
                    ui.label(
                        RichText::new(tf("Plan_SvgSaved", &[path]))
                            .size(12.0)
                            .color(p.success),
                    );
                }
                Some(Err(e)) => {
                    ui.label(
                        RichText::new(tf("Plan_SvgFailed", &[e]))
                            .size(12.0)
                            .color(p.danger),
                    );
                }
                None => {}
            }
        });
    }

    fn table(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        let mut lines = Vec::new();
        flatten(&self.plan.roots, 0, &mut lines);
        let analyzed = lines.iter().any(|l| l.node.actual_time_ms.is_some());
        let total: f64 = lines
            .iter()
            .map(|l| plan_graph::own(l.node))
            .sum::<f64>()
            .max(f64::EPSILON);
        let headers: Vec<String> = if analyzed {
            vec![
                t("Plan_Exclusive"),
                t("Plan_Inclusive"),
                t("Plan_RowsActual"),
                t("Plan_RowsEstimated"),
                t("Plan_Loops"),
                t("Plan_Operation"),
            ]
        } else {
            vec![
                t("Plan_ExclusiveCost"),
                t("Plan_CostHeader"),
                t("Plan_RowsEstimated"),
                String::new(),
                String::new(),
                t("Plan_Operation"),
            ]
        };
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .auto_shrink([false, false])
            .columns(Column::initial(90.0), 5)
            .column(Column::remainder().clip(true))
            .header(22.0, |mut h| {
                for title in &headers {
                    h.col(|ui| {
                        ui.strong(title);
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, lines.len(), |mut row| {
                    let line = &lines[row.index()];
                    let n = line.node;
                    let share = plan_graph::own(n) / total;
                    let tint = plan_graph::heat(share * 2.0);
                    let cell = |row: &mut egui_extras::TableRow,
                                text: String,
                                color: Option<egui::Color32>| {
                        row.col(|ui| {
                            if let Some(c) = color {
                                ui.painter()
                                    .rect_filled(ui.max_rect(), 0.0, c.gamma_multiply(0.3));
                            }
                            ui.label(text);
                        });
                    };
                    let f = |v: Option<f64>, d: usize| {
                        v.map(|x| format!("{x:.d$}")).unwrap_or_default()
                    };
                    if analyzed {
                        cell(
                            &mut row,
                            format!("{} ({:.0}%)", f(n.exclusive_time_ms(), 2), share * 100.0),
                            (share > 0.05).then_some(tint),
                        );
                        cell(&mut row, f(n.total_time_ms(), 2), None);
                        cell(&mut row, f(n.actual_rows, 0), None);
                        let err = n.estimate_error();
                        let err_color = err.and_then(|e| {
                            let [severe, high, moderate] = crate::theme::ESTIMATE_ERROR;
                            if e >= 1000.0 {
                                Some(severe)
                            } else if e >= 100.0 {
                                Some(high)
                            } else if e >= 10.0 {
                                Some(moderate)
                            } else {
                                None
                            }
                        });
                        let est = match err {
                            Some(e) if e >= 10.0 => format!("{} (×{e:.0})", f(n.estimated_rows, 0)),
                            _ => f(n.estimated_rows, 0),
                        };
                        cell(&mut row, est, err_color);
                        cell(&mut row, f(n.loops, 0), None);
                    } else {
                        cell(
                            &mut row,
                            format!("{} ({:.0}%)", f(n.exclusive_cost(), 2), share * 100.0),
                            (share > 0.05).then_some(tint),
                        );
                        cell(&mut row, f(n.estimated_cost, 2), None);
                        cell(&mut row, f(n.estimated_rows, 0), None);
                        cell(&mut row, String::new(), None);
                        cell(&mut row, String::new(), None);
                    }
                    row.col(|ui| {
                        ui.add_space(line.depth as f32 * 14.0);
                        let r = ui.label(
                            RichText::new(&n.operation).family(crate::theme::semibold_family()),
                        );
                        if let Some(d) = &n.detail {
                            ui.label(RichText::new(d).size(11.5).color(p.muted));
                        }
                        if !n.properties.is_empty() {
                            r.on_hover_ui(|ui| {
                                for (k, v) in n.properties.iter().take(40) {
                                    ui.label(format!("{k}: {v}"));
                                }
                            });
                        }
                    });
                });
            });
    }

    fn compare(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        // The list of shared plans is copied (cheap) so the lock is not held while drawing.
        let pinned = PINNED.lock().clone();
        if pinned.is_empty() {
            return;
        }
        self.compare_with = self.compare_with.min(pinned.len() - 1);
        ui.horizontal(|ui| {
            ui.label(t("Plan_CompareWith"));
            let named = egui::ComboBox::from_id_salt("plan_compare")
                .selected_text(pinned[self.compare_with].0.clone())
                .show_ui(ui, |ui| {
                    for (i, (label, _)) in pinned.iter().enumerate() {
                        ui.selectable_value(&mut self.compare_with, i, label);
                    }
                });
            crate::widgets::name_combo(&named.response, &t("Plan_CompareWith"));
            if ui.button(t("Plan_ClearPinned")).clicked() {
                PINNED.lock().clear();
                self.mode = Mode::Table;
            }
        });
        let other = &pinned[self.compare_with].1;
        let (n_a, cost_a, time_a, exec_a) = totals(other);
        let (n_b, cost_b, time_b, exec_b) = totals(&self.plan);
        let delta = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (Some(a), Some(b)) if a > 0.0 => {
                let d = (b - a) / a * 100.0;
                RichText::new(format!("{}{d:.1}%", if d > 0.0 { "▲ +" } else { "▼ " }))
                    .color(if d > 0.0 { p.danger } else { p.success })
            }
            _ => RichText::new(""),
        };
        egui::Grid::new("plan_cmp_totals")
            .striped(true)
            .num_columns(4)
            .show(ui, |ui| {
                ui.label("");
                ui.strong(t("Plan_Pinned"));
                ui.strong(t("Plan_Current"));
                ui.label("");
                ui.end_row();
                ui.label(t("Plan_Operators"));
                ui.label(n_a.to_string());
                ui.label(n_b.to_string());
                ui.label("");
                ui.end_row();
                ui.label(t("Plan_CostHeader"));
                ui.label(format!("{cost_a:.2}"));
                ui.label(format!("{cost_b:.2}"));
                ui.label(delta(Some(cost_a), Some(cost_b)));
                ui.end_row();
                ui.label(t("Plan_Inclusive"));
                ui.label(time_a.map(|t| format!("{t:.2} ms")).unwrap_or_default());
                ui.label(time_b.map(|t| format!("{t:.2} ms")).unwrap_or_default());
                ui.label(delta(time_a, time_b));
                ui.end_row();
                ui.label(t("Plan_ExecutionTimeShort"));
                ui.label(exec_a.map(|t| format!("{t:.2} ms")).unwrap_or_default());
                ui.label(exec_b.map(|t| format!("{t:.2} ms")).unwrap_or_default());
                ui.label(delta(exec_a, exec_b));
                ui.end_row();
            });
        ui.separator();
        ui.columns(2, |cols| {
            for (ui, plan) in cols.iter_mut().zip([other.as_ref(), self.plan.as_ref()]) {
                egui::ScrollArea::both()
                    .id_salt(ui.scope_id().with("cmp"))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(&plan.text).monospace().size(11.5))
                                .selectable(true),
                        );
                    });
            }
        });
    }
}

fn estimate(node: &ExecutionPlanNode) -> Option<String> {
    match (node.estimated_rows, node.estimated_cost) {
        (Some(rows), Some(cost)) => Some(tf(
            "Plan_Estimate",
            &[&format!("{rows:.0}"), &format!("{cost:.2}")],
        )),
        (Some(rows), None) => Some(tf("Plan_EstimateRows", &[&format!("{rows:.0}")])),
        (None, Some(cost)) => Some(tf("Plan_CostValue", &[&format!("{cost:.2}")])),
        (None, None) => None,
    }
}

fn node_ui(ui: &mut Ui, node: &ExecutionPlanNode, path: &str, p: &Palette) {
    let header = RichText::new(&node.operation).family(crate::theme::semibold_family());
    let body = |ui: &mut Ui| {
        if let Some(detail) = &node.detail {
            ui.label(RichText::new(detail).size(12.0).color(p.muted));
        }
        if let Some(e) = estimate(node) {
            ui.label(RichText::new(e).size(12.0).color(p.accent));
        }
        if let (Some(rows), Some(ms)) = (node.actual_rows, node.total_time_ms()) {
            ui.label(
                RichText::new(tf(
                    "Plan_Actual",
                    &[&format!("{rows:.0}"), &format!("{ms:.2}")],
                ))
                .size(12.0)
                .color(p.success),
            );
        }
        for (i, child) in node.children.iter().enumerate() {
            node_ui(ui, child, &format!("{path}/{i}"), p);
        }
    };
    if node.children.is_empty() && node.detail.is_none() && estimate(node).is_none() {
        ui.label(format!("{}  {}", icons::CARET_RIGHT, node.operation));
    } else {
        egui::CollapsingHeader::new(header)
            .id_salt(("plan", path.to_string()))
            .default_open(true)
            .show(ui, body);
    }
}
