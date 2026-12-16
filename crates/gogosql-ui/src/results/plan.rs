//! The execution plan view: a table of operators with exclusive and inclusive time or cost
//! coloured by weight and estimate errors flagged, the tree,
//! the diagram and the flame graph, the engine's text and native document, and plans pinned to
//! compare with a later one.

use super::plan_graph;
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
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

/// Plans pinned for comparison, shared by every result pane: (pin id, label, plan).
/// Shared, so pinning and reading the list never copy a plan (nor its native document). The pin
/// id is never reused, so caches over a pinned plan key on it, never on its address.
static PINNED: Mutex<Vec<(u64, String, Arc<ExecutionPlan>)>> = Mutex::new(Vec::new());
/// The next pin id.
static NEXT_PIN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub struct PlanView {
    pub plan: Arc<ExecutionPlan>,
    /// The diagram's and the flame graph's layout, made once (the plan never changes) and again
    /// only when the language changes (its subtitles are localized), with that language's
    /// version.
    layout: Option<(u64, plan_graph::PlanLayout)>,
    pub statement: String,
    mode: Mode,
    zoom: f32,
    compare_with: usize,
    /// Outline the heaviest root-to-leaf chain in the diagram.
    heavy: bool,
    /// The "Export SVG…" save dialog, while open.
    svg_dialog: Option<crate::file_dialogs::PendingDialog>,
    /// The SVG export being written, as a background task (see [`super::file_io`]).
    svg_write: Option<crate::tasks::Pending<std::path::PathBuf>>,
    /// The outcome of the last SVG export: the path written, or the error text.
    svg_status: Option<Result<String, String>>,
    /// The table mode's lines, made the first time it is shown.
    table: Option<PlanTable>,
    /// This plan's totals, and the pinned plan's last compared (by pin id), for Compare.
    totals: Option<Totals>,
    other_totals: Option<(u64, Totals)>,
}

/// One operator flattened for the table: its depth and its path of child indexes from the
/// roots (the plan is shared, so the table keeps paths rather than references into it).
struct Line {
    depth: usize,
    path: Box<[usize]>,
}

fn flatten(nodes: &[ExecutionPlanNode], prefix: &mut Vec<usize>, out: &mut Vec<Line>) {
    for (i, n) in nodes.iter().enumerate() {
        prefix.push(i);
        out.push(Line {
            depth: prefix.len() - 1,
            path: prefix.as_slice().into(),
        });
        flatten(&n.children, prefix, out);
        prefix.pop();
    }
}

fn count_nodes(nodes: &[ExecutionPlanNode]) -> usize {
    nodes.iter().map(|n| 1 + count_nodes(&n.children)).sum()
}

/// What the table mode shows, worked out once per plan (it never changes).
struct PlanTable {
    lines: Vec<Line>,
    analyzed: bool,
    /// The sum of the operators' own shares, the base of each one's percentage.
    total: f64,
    /// The columns' localization keys (empty for none), read in the current language on draw.
    headers: [&'static str; 6],
}

impl PlanTable {
    fn new(plan: &ExecutionPlan) -> Self {
        let mut lines = Vec::new();
        flatten(&plan.roots, &mut Vec::new(), &mut lines);
        let nodes = || {
            lines
                .iter()
                .filter_map(|l| plan_graph::node_at(&plan.roots, &l.path))
        };
        let analyzed = nodes().any(|n| n.actual_time_ms.is_some());
        let total: f64 = nodes().map(plan_graph::own).sum::<f64>().max(f64::EPSILON);
        let headers = if analyzed {
            [
                "Plan_Exclusive",
                "Plan_Inclusive",
                "Plan_RowsActual",
                "Plan_RowsEstimated",
                "Plan_Loops",
                "Plan_Operation",
            ]
        } else {
            [
                "Plan_ExclusiveCost",
                "Plan_CostHeader",
                "Plan_RowsEstimated",
                "",
                "",
                "Plan_Operation",
            ]
        };
        Self {
            lines,
            analyzed,
            total,
            headers,
        }
    }
}

/// Totals of a plan for comparisons: operators, cost, time, execution time.
type Totals = (usize, f64, Option<f64>, Option<f64>);

/// Totals of a plan for comparisons.
fn totals(plan: &ExecutionPlan) -> Totals {
    let cost = plan.roots.iter().filter_map(|r| r.estimated_cost).sum();
    let time = plan
        .roots
        .iter()
        .filter_map(|r| r.total_time_ms())
        .reduce(|a, b| a + b);
    (count_nodes(&plan.roots), cost, time, plan.execution_ms)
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
            svg_write: None,
            svg_status: None,
            table: None,
            totals: None,
            other_totals: None,
        }
    }

    /// Draws the view; returns SQL to open in an editor (the native plan or the statement).
    pub fn show(&mut self, ui: &mut Ui, app: &AppState) -> Option<String> {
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
            crate::widgets::toolbar_end(ui, |ui| {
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
                    // The first 60 chars of the statement with its spaces collapsed, read only as
                    // far as needed (a statement can be megabytes long).
                    let mut label = String::new();
                    for word in self.statement.split_whitespace() {
                        if !label.is_empty() {
                            label.push(' ');
                        }
                        label.push_str(word);
                        if label.chars().count() >= 60 {
                            break;
                        }
                    }
                    let label: String = label.chars().take(60).collect();
                    let mut pinned = PINNED.lock();
                    let id = NEXT_PIN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    pinned.push((id, label, Arc::clone(&self.plan)));
                    if pinned.len() > 10 {
                        pinned.remove(0);
                    }
                }
            });
        });
        let mut info = Vec::new();
        if self.plan.is_estimated {
            info.push(t("Plan_Estimated").to_string());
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
                            .color(p.ink_muted),
                    );
                });
        }
        match self.mode {
            Mode::Table => self.table(ui),
            Mode::Diagram => {
                self.diagram_bar(ui, app, p);
                let layout = Self::layout(&mut self.layout, &self.plan);
                plan_graph::diagram(ui, &self.plan, layout, &mut self.zoom, self.heavy);
            }
            Mode::Flame => {
                let layout = Self::layout(&mut self.layout, &self.plan);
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
                                        node_ui(ui, node, i, p);
                                    }
                                }
                            });
                    });
            }
        }
        open
    }

    /// The plan's layout in the current language, made when missing or stale.
    fn layout<'a>(
        slot: &'a mut Option<(u64, plan_graph::PlanLayout)>,
        plan: &ExecutionPlan,
    ) -> &'a plan_graph::PlanLayout {
        let culture = gogosql_localization::version();
        if slot.as_ref().is_some_and(|(v, _)| *v != culture) {
            *slot = None;
        }
        &slot
            .get_or_insert_with(|| (culture, plan_graph::PlanLayout::new(plan)))
            .1
    }

    /// Renders the diagram as SVG and writes it through the file facade (a Task center task).
    fn export_svg(&mut self, app: &AppState, path: std::path::PathBuf, p: &Palette) {
        let layout = Self::layout(&mut self.layout, &self.plan);
        let svg = plan_graph::to_svg(&self.plan, layout, p, self.heavy);
        self.svg_write = Some(super::file_io::spawn_write_with(app, path, move || {
            Ok(svg.into_bytes())
        }));
    }

    /// Shows the outcome of a finished SVG write.
    fn poll_svg_write(&mut self) {
        if let Some(written) = crate::tasks::take_finished(&mut self.svg_write) {
            self.svg_status = Some(
                written
                    .map(|path| path.display().to_string())
                    .map_err(|e| super::file_io::error_text(&e)),
            );
        }
    }

    /// Above the diagram: the heaviest-path toggle and the SVG export (written through the file
    /// facade, as a Task center task).
    fn diagram_bar(&mut self, ui: &mut Ui, app: &AppState, p: &Palette) {
        use crate::file_dialogs::{self, DialogPurpose};
        if let Some(answer) = self.svg_dialog.as_ref().and_then(|d| d.poll()) {
            self.svg_dialog = None;
            if let Some(path) = answer {
                self.export_svg(app, path, p);
            }
        }
        self.poll_svg_write();
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.checkbox(&mut self.heavy, t("Plan_HeaviestPath"))
                .on_hover_text(t("Plan_HeaviestPathHint"));
            if ui
                .add_enabled(
                    self.svg_dialog.is_none() && self.svg_write.is_none(),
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
                    t("Plan_ExportSvg").to_string(),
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
        let plan = &self.plan;
        let table = self.table.get_or_insert_with(|| PlanTable::new(plan));
        let (lines, analyzed, total, headers) =
            (&table.lines, table.analyzed, table.total, &table.headers);
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .auto_shrink([false, false])
            // One line per operator: the tree depth indents the operation sideways (a top-down
            // cell turned it into vertical space and pushed the name out of its row).
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .columns(Column::initial(90.0), 5)
            .column(Column::remainder().clip(true))
            .header(22.0, |mut h| {
                for key in headers {
                    h.col(|ui| {
                        crate::widgets::header_band(ui);
                        if !key.is_empty() {
                            ui.strong(t(key));
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, lines.len(), |mut row| {
                    let line = &lines[row.index()];
                    let Some(n) = plan_graph::node_at(&plan.roots, &line.path) else {
                        return;
                    };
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
                            ui.add(
                                egui::Label::new(RichText::new(d).size(11.5).color(p.ink_muted))
                                    .truncate(),
                            );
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
        // Only the plan compared with is taken from the shared list (its Arc, not a copy), so the
        // lock is not held while drawing; the labels are read when the list is opened.
        let (key, selected, other) = {
            let pinned = PINNED.lock();
            if pinned.is_empty() {
                // Cleared from another pane: nothing left to compare with.
                self.mode = Mode::Table;
                return;
            }
            self.compare_with = self.compare_with.min(pinned.len() - 1);
            let (id, label, plan) = &pinned[self.compare_with];
            (*id, label.clone(), Arc::clone(plan))
        };
        ui.horizontal(|ui| {
            ui.label(t("Plan_CompareWith"));
            let named = egui::ComboBox::from_id_salt("plan_compare")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    let pinned = PINNED.lock().clone();
                    for (i, (_, label, _)) in pinned.iter().enumerate() {
                        ui.selectable_value(&mut self.compare_with, i, label);
                    }
                });
            crate::widgets::name_combo(&named.response, t("Plan_CompareWith"));
            if ui.button(t("Plan_ClearPinned")).clicked() {
                PINNED.lock().clear();
                self.mode = Mode::Table;
            }
        });
        let (n_a, cost_a, time_a, exec_a) = match self.other_totals {
            Some((k, t)) if k == key => t,
            _ => {
                let t = totals(&other);
                self.other_totals = Some((key, t));
                t
            }
        };
        let plan = &self.plan;
        let (n_b, cost_b, time_b, exec_b) = *self.totals.get_or_insert_with(|| totals(plan));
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

/// One operator of the tree view. Its id comes from the parent's and its index among the
/// siblings, so no path text is written per node per frame.
fn node_ui(ui: &mut Ui, node: &ExecutionPlanNode, index: usize, p: &Palette) {
    let header = RichText::new(&node.operation).family(crate::theme::semibold_family());
    let estimated = estimate(node);
    let leaf = node.children.is_empty() && node.detail.is_none() && estimated.is_none();
    let body = |ui: &mut Ui| {
        if let Some(detail) = &node.detail {
            ui.label(RichText::new(detail).size(12.0).color(p.ink_muted));
        }
        if let Some(e) = estimated {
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
            node_ui(ui, child, i, p);
        }
    };
    if leaf {
        ui.label(format!("{}  {}", icons::CARET_RIGHT, node.operation));
    } else {
        egui::CollapsingHeader::new(header)
            .id_salt(("plan", index))
            .default_open(true)
            .show(ui, body);
    }
}
