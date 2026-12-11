//! Graphic plan views: the operator diagram (boxes joined from the
//! root down, the costliest in warmer colours) and the flame graph ("top operations": width is time, or cost when the plan was not run).

use crate::i18n::tf;
use crate::theme::Palette;
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use gogosql_abstractions::{ExecutionPlan, ExecutionPlanNode};

/// The node's own share (exclusive), for colouring.
pub fn own(node: &ExecutionPlanNode) -> f64 {
    node.exclusive_time_ms()
        .or_else(|| node.exclusive_cost())
        .unwrap_or(0.0)
}

/// Green → amber → red by a 0..1 fraction.
pub fn heat(f: f64) -> Color32 {
    let f = f.clamp(0.0, 1.0) as f32;
    let [green, amber, red] = crate::theme::HEAT_SCALE;
    if f < 0.5 {
        crate::theme::lerp_color(green, amber, f * 2.0)
    } else {
        crate::theme::lerp_color(amber, red, (f - 0.5) * 2.0)
    }
}

const BOX: Vec2 = Vec2::new(170.0, 54.0);
const GAP: Vec2 = Vec2::new(24.0, 34.0);

/// One operator laid out, in pre-order (a parent always comes before its children).
pub struct LaidNode {
    /// Child indexes from the roots down to this node.
    pub path: Vec<usize>,
    /// The parent's index in [`PlanLayout::nodes`].
    pub parent: Option<usize>,
    /// The node's box in the diagram (unzoomed, from the top-left corner).
    pub rect: Rect,
    /// Its own (exclusive) share of the plan, for colouring.
    pub share: f64,
    /// Its line under the operator: time or cost, rows, share.
    pub subtitle: String,
    /// On the heaviest root-to-leaf chain.
    pub hot: bool,
    /// Its flame-graph bar: left edge and width as fractions of the graph's width, and level.
    pub flame: (f32, f32, usize),
}

/// Everything the diagram, the flame graph and the SVG export draw that depends only on the
/// plan, computed once in O(nodes × depth): a plan never changes once read, so the views draw
/// from this every frame instead of walking the tree again.
pub struct PlanLayout {
    pub nodes: Vec<LaidNode>,
    /// The diagram's size.
    pub size: Vec2,
    /// The largest row count of any operator, for the edges' thickness.
    pub max_rows: f64,
    /// Levels of the flame graph.
    pub depth: usize,
}

/// What the layout keeps per node while it is built.
#[derive(Default)]
struct Scratch {
    children: Vec<usize>,
    /// The weight of the node (its time, its cost, or 1 + its children's weights).
    weight: f64,
    /// What its children's bars divide: their weights, or the node's own when larger.
    child_sum: f64,
    /// The heaviest chain below: its score (sum of own figures) and the child taken first.
    score: f64,
    best_child: Option<usize>,
}

/// Where a subtree is placed.
#[derive(Clone, Copy)]
struct Place {
    parent: Option<usize>,
    depth: usize,
    left: f32,
}

impl PlanLayout {
    pub fn new(plan: &ExecutionPlan) -> Self {
        /// Places a subtree; returns its leaf count. Figures are worked out on the way back up,
        /// so each node is visited once.
        fn walk(
            n: &ExecutionPlanNode,
            path: Vec<usize>,
            at: Place,
            out: &mut PlanLayout,
            scratch: &mut Vec<Scratch>,
        ) -> usize {
            out.depth = out.depth.max(at.depth + 1);
            out.max_rows = out
                .max_rows
                .max(n.actual_rows.or(n.estimated_rows).unwrap_or(0.0));
            let me = out.nodes.len();
            out.nodes.push(LaidNode {
                path: path.clone(),
                parent: at.parent,
                rect: Rect::NOTHING,
                share: own(n),
                subtitle: String::new(),
                hot: false,
                flame: (0.0, 0.0, at.depth),
            });
            scratch.push(Scratch::default());
            let mut leaves = 0;
            let mut left = at.left;
            for (i, c) in n.children.iter().enumerate() {
                let mut p = path.clone();
                p.push(i);
                let child = out.nodes.len();
                scratch[me].children.push(child);
                let place = Place {
                    parent: Some(me),
                    depth: at.depth + 1,
                    left,
                };
                let k = walk(c, p, place, out, scratch);
                left += k as f32 * (BOX.x + GAP.x);
                leaves += k;
            }
            let leaves = leaves.max(1);
            let width = leaves as f32 * (BOX.x + GAP.x);
            out.nodes[me].rect = Rect::from_min_size(
                Pos2::new(
                    at.left + width / 2.0 - BOX.x / 2.0,
                    at.depth as f32 * (BOX.y + GAP.y),
                ),
                BOX,
            );
            let children_weight: f64 = scratch[me]
                .children
                .iter()
                .map(|&c| scratch[c].weight)
                .sum();
            let weight = n
                .total_time_ms()
                .or(n.estimated_cost)
                .unwrap_or(1.0 + children_weight);
            let best = scratch[me].children.iter().copied().max_by(|&a, &b| {
                scratch[a]
                    .score
                    .total_cmp(&scratch[b].score)
                    .then(scratch[a].weight.total_cmp(&scratch[b].weight))
            });
            let score = own(n) + best.map_or(0.0, |b| scratch[b].score);
            let s = &mut scratch[me];
            s.weight = weight;
            s.child_sum = children_weight.max(weight).max(f64::EPSILON);
            s.best_child = best;
            s.score = score;
            leaves
        }
        let mut out = PlanLayout {
            nodes: Vec::new(),
            size: Vec2::ZERO,
            max_rows: 1.0,
            depth: 1,
        };
        let mut scratch: Vec<Scratch> = Vec::new();
        let mut left = 0.0;
        let mut roots = Vec::new();
        for (i, r) in plan.roots.iter().enumerate() {
            roots.push(out.nodes.len());
            let place = Place {
                parent: None,
                depth: 0,
                left,
            };
            let k = walk(r, vec![i], place, &mut out, &mut scratch);
            left += k as f32 * (BOX.x + GAP.x);
        }
        let levels = out.nodes.iter().map(|n| n.flame.2 + 1).max().unwrap_or(1);
        out.size = Vec2::new(left, levels as f32 * (BOX.y + GAP.y));
        // Shares and subtitles, now that the plan's own total is known.
        let total = out
            .nodes
            .iter()
            .map(|n| n.share)
            .sum::<f64>()
            .max(f64::EPSILON);
        for laid in &mut out.nodes {
            laid.share /= total;
            if let Some(n) = node_at(&plan.roots, &laid.path) {
                laid.subtitle = subtitle(n, laid.share);
            }
        }
        // The heaviest chain, marked from its root down.
        let mut at = roots.iter().copied().max_by(|&a, &b| {
            scratch[a]
                .score
                .total_cmp(&scratch[b].score)
                .then(scratch[a].weight.total_cmp(&scratch[b].weight))
        });
        while let Some(i) = at {
            out.nodes[i].hot = true;
            at = scratch[i].best_child;
        }
        // Flame bars, top-down (pre-order puts a parent first): each root by its weight, each
        // child by its share of what its parent's bar divides.
        let root_total: f64 = roots
            .iter()
            .map(|&r| scratch[r].weight)
            .sum::<f64>()
            .max(f64::EPSILON);
        let mut x = 0.0f32;
        for &r in &roots {
            let w = (scratch[r].weight / root_total) as f32;
            out.nodes[r].flame.0 = x;
            out.nodes[r].flame.1 = w;
            x += w;
        }
        for j in 0..out.nodes.len() {
            let (mut cx, pw) = (out.nodes[j].flame.0, out.nodes[j].flame.1);
            for &c in &scratch[j].children {
                let w = (scratch[c].weight / scratch[j].child_sum) as f32 * pw;
                out.nodes[c].flame.0 = cx;
                out.nodes[c].flame.1 = w;
                cx += w;
            }
        }
        out
    }

    /// The paths of the heaviest chain, root first.
    pub fn heaviest_path(&self) -> Vec<Vec<usize>> {
        self.nodes
            .iter()
            .filter(|n| n.hot)
            .map(|n| n.path.clone())
            .collect()
    }
}

/// The node at a path of child indexes from the roots.
pub(super) fn node_at<'a>(
    roots: &'a [ExecutionPlanNode],
    path: &[usize],
) -> Option<&'a ExecutionPlanNode> {
    let mut node = roots.get(*path.first()?)?;
    for i in &path[1..] {
        node = node.children.get(*i)?;
    }
    Some(node)
}

fn subtitle(n: &ExecutionPlanNode, share: f64) -> String {
    let mut parts = Vec::new();
    if let Some(ms) = n.total_time_ms() {
        parts.push(tf("Plan_TimeValue", &[&format!("{ms:.1}")]));
    } else if let Some(c) = n.estimated_cost {
        parts.push(tf("Plan_CostValue", &[&format!("{c:.1}")]));
    }
    match (n.actual_rows, n.estimated_rows) {
        (Some(a), Some(e)) => parts.push(tf(
            "Plan_RowsVersus",
            &[&format!("{a:.0}"), &format!("{e:.0}")],
        )),
        (Some(a), None) => parts.push(tf("Plan_RowsValue", &[&format!("{a:.0}")])),
        (None, Some(e)) => parts.push(tf("Plan_RowsApprox", &[&format!("{e:.0}")])),
        _ => {}
    }
    parts.push(format!("{:.0}%", share * 100.0));
    parts.join(" · ")
}

fn tooltip(ui: &mut Ui, n: &ExecutionPlanNode) {
    ui.strong(&n.operation);
    if let Some(d) = &n.detail {
        ui.label(d);
    }
    for (k, v) in n.properties.iter().take(30) {
        ui.label(format!("{k}: {v}"));
    }
}

/// The diagram as a standalone SVG document, in the palette given (the one on screen), with the
/// heaviest path outlined when `heavy` is set. **Strategy** (GoF) twin of [`diagram`]: the same
/// layout, written as markup instead of painted.
pub fn to_svg(plan: &ExecutionPlan, layout: &PlanLayout, p: &Palette, heavy: bool) -> String {
    use super::text_formats::xml_escape as esc;
    use crate::theme::css;
    use std::fmt::Write;
    let nodes = &layout.nodes;
    let size = layout.size;
    let (w, h) = (size.x + 24.0, size.y + 24.0);
    let mut out = String::with_capacity(512 + nodes.len() * 600);
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.0}\" height=\"{h:.0}\" viewBox=\"0 0 {w:.0} {h:.0}\" font-family=\"IBM Plex Sans, Segoe UI, Helvetica, Arial, sans-serif\">"
    );
    let _ = writeln!(
        out,
        "<rect width=\"100%\" height=\"100%\" fill=\"{}\"/>",
        css(p.surface)
    );
    let off = 12.0;
    for laid in nodes {
        if let Some(parent) = laid.parent.map(|i| &nodes[i]) {
            let on = heavy && laid.hot && parent.hot;
            let (a, b) = (parent.rect.center_bottom(), laid.rect.center_top());
            let mid = (a.y + b.y) / 2.0;
            let _ = writeln!(
                out,
                "<polyline points=\"{:.1},{:.1} {:.1},{:.1} {:.1},{:.1} {:.1},{:.1}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\"/>",
                a.x + off,
                a.y + off,
                a.x + off,
                mid + off,
                b.x + off,
                mid + off,
                b.x + off,
                b.y + off,
                css(if on { p.danger } else { p.border_strong }),
                if on { 3.5 } else { 1.5 }
            );
        }
    }
    for laid in nodes {
        let Some(n) = node_at(&plan.roots, &laid.path) else {
            continue;
        };
        let (r, share) = (&laid.rect, laid.share);
        let on = heavy && laid.hot;
        let (x, y) = (r.min.x + off, r.min.y + off);
        let _ = writeln!(
            out,
            "<g><title>{}</title><rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{:.0}\" height=\"{:.0}\" rx=\"6\" fill=\"{}\" stroke=\"{}\" stroke-width=\"{}\"/>",
            esc(&format!(
                "{}{}",
                n.operation,
                n.detail
                    .as_ref()
                    .map(|d| format!(" — {d}"))
                    .unwrap_or_default()
            )),
            r.width(),
            r.height(),
            css(p.surface_raised),
            css(if on { p.danger } else { p.border }),
            if on { 2.5 } else { 1.0 }
        );
        let _ = writeln!(
            out,
            "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"5\" height=\"{:.0}\" fill=\"{}\"/>",
            r.height(),
            css(heat(share * 2.0))
        );
        let _ = writeln!(
            out,
            "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"12.5\" fill=\"{}\">{}</text>",
            x + 10.0,
            y + 20.0,
            css(p.ink),
            esc(&truncate(&n.operation, 24))
        );
        if let Some(d) = &n.detail {
            let _ = writeln!(
                out,
                "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"10.5\" fill=\"{}\">{}</text>",
                x + 10.0,
                y + 34.0,
                css(p.ink_muted),
                esc(&truncate(d, 28))
            );
        }
        let _ = writeln!(
            out,
            "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"10.5\" fill=\"{}\">{}</text></g>",
            x + 10.0,
            y + r.height() - 7.0,
            css(p.accent),
            esc(&laid.subtitle)
        );
    }
    out.push_str("</svg>\n");
    out
}

/// The diagram; `heavy` outlines the heaviest path.
pub fn diagram(
    ui: &mut Ui,
    plan: &ExecutionPlan,
    layout: &PlanLayout,
    zoom: &mut f32,
    heavy: bool,
) {
    let p = Palette::of(ui.ctx());
    let (nodes, size, max_rows) = (&layout.nodes, layout.size, layout.max_rows);
    egui::ScrollArea::both()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let z = *zoom;
            let (rect, response) =
                ui.allocate_exact_size(size * z + Vec2::splat(24.0), Sense::hover());
            if response.hovered() {
                let (scroll, ctrl) = ui.input(|i| (i.smooth_scroll_delta.y, i.modifiers.command));
                if ctrl && scroll != 0.0 {
                    *zoom = (z * if scroll > 0.0 { 1.1 } else { 1.0 / 1.1 }).clamp(0.3, 2.5);
                }
            }
            let origin = rect.min + Vec2::splat(12.0);
            let painter = ui.painter_at(rect);
            let to = |r: Rect| Rect::from_min_size(origin + r.min.to_vec2() * z, r.size() * z);
            // Edges first, thicker for more rows.
            // Only what is on screen is painted and made hoverable: a plan with thousands of
            // operators costs no more per frame than the part in view.
            let clip = ui.clip_rect();
            for laid in nodes {
                if let Some(parent) = laid.parent.map(|i| &nodes[i])
                    && clip.intersects(to(parent.rect).union(to(laid.rect)))
                    && let Some(n) = node_at(&plan.roots, &laid.path)
                {
                    let rows = n.actual_rows.or(n.estimated_rows).unwrap_or(1.0);
                    let w = (1.0 + (rows.max(1.0).ln() / max_rows.max(2.0).ln()) as f32 * 5.0) * z;
                    let on = heavy && laid.hot && parent.hot;
                    let a = to(parent.rect).center_bottom();
                    let b = to(laid.rect).center_top();
                    let mid = (a.y + b.y) / 2.0;
                    painter.add(egui::Shape::line(
                        vec![a, Pos2::new(a.x, mid), Pos2::new(b.x, mid), b],
                        if on {
                            Stroke::new(w.max(3.0 * z), p.danger)
                        } else {
                            Stroke::new(w, p.border_strong)
                        },
                    ));
                }
            }
            for laid in nodes {
                let rect = to(laid.rect);
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                let Some(n) = node_at(&plan.roots, &laid.path) else {
                    continue;
                };
                let share = laid.share;
                painter.rect_filled(rect, 6.0 * z, p.surface_raised);
                painter.rect_filled(
                    Rect::from_min_size(rect.min, Vec2::new(5.0 * z, rect.height())),
                    2.0,
                    heat(share * 2.0),
                );
                painter.rect_stroke(
                    rect,
                    6.0 * z,
                    if heavy && laid.hot {
                        Stroke::new(2.5, p.danger)
                    } else {
                        Stroke::new(1.0, p.border)
                    },
                    egui::StrokeKind::Inside,
                );
                let warn = n.estimate_error().is_some_and(|e| e >= 10.0);
                let title = format!("{}{}", if warn { "⚠ " } else { "" }, n.operation);
                painter.text(
                    rect.left_top() + Vec2::new(10.0, 8.0) * z,
                    Align2::LEFT_TOP,
                    truncate(&title, 24),
                    FontId::proportional(12.5 * z),
                    p.ink,
                );
                if let Some(d) = &n.detail {
                    painter.text(
                        rect.left_top() + Vec2::new(10.0, 24.0) * z,
                        Align2::LEFT_TOP,
                        truncate(d, 28),
                        FontId::proportional(10.5 * z),
                        p.ink_muted,
                    );
                }
                painter.text(
                    rect.left_bottom() + Vec2::new(10.0, -6.0) * z,
                    Align2::LEFT_BOTTOM,
                    laid.subtitle.as_str(),
                    FontId::proportional(10.5 * z),
                    p.accent,
                );
                let hover = ui.interact(
                    rect,
                    ui.scope_id().with(("plannode", &laid.path)),
                    Sense::hover(),
                );
                hover.on_hover_ui(|ui| tooltip(ui, n));
            }
        });
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        s.chars().take(n - 1).collect::<String>() + "…"
    } else {
        s.to_string()
    }
}

/// The flame graph: the root on top as a full-width bar, children under it sized by weight.
pub fn flame(ui: &mut Ui, plan: &ExecutionPlan, layout: &PlanLayout) {
    let row = 22.0;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let width = ui.available_width().max(300.0);
            let (rect, _) = ui.allocate_exact_size(
                Vec2::new(width, layout.depth as f32 * (row + 2.0) + 8.0),
                Sense::hover(),
            );
            let painter = ui.painter_at(rect);
            let top = rect.top() + 4.0;
            for laid in &layout.nodes {
                let (x, w, level) = laid.flame;
                let r = Rect::from_min_size(
                    Pos2::new(
                        rect.left() + x * rect.width(),
                        top + level as f32 * (row + 2.0),
                    ),
                    Vec2::new((w * rect.width()).max(1.0), row),
                );
                // Bars outside the visible part are not painted nor made interactive.
                if !ui.is_rect_visible(r) {
                    continue;
                }
                let Some(n) = node_at(&plan.roots, &laid.path) else {
                    continue;
                };
                painter.rect_filled(
                    r.shrink(0.5),
                    2.0,
                    heat(laid.share * 2.0).gamma_multiply(0.85),
                );
                if r.width() > 40.0 {
                    let chars = (r.width() / 7.0) as usize;
                    painter.text(
                        r.left_center() + Vec2::new(4.0, 0.0),
                        Align2::LEFT_CENTER,
                        truncate(&n.operation, chars.max(2)),
                        FontId::proportional(11.5),
                        crate::theme::FLAME_LABEL_TEXT,
                    );
                }
                let hover =
                    ui.interact(r, ui.scope_id().with(("flame", &laid.path)), Sense::hover());
                hover.on_hover_ui(|ui| {
                    tooltip(ui, n);
                    ui.label(laid.subtitle.as_str());
                });
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lays_out_children_under_parents() {
        let plan = vec![ExecutionPlanNode {
            operation: "a".into(),
            children: vec![
                ExecutionPlanNode {
                    operation: "b".into(),
                    ..Default::default()
                },
                ExecutionPlanNode {
                    operation: "c".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }];
        let layout = PlanLayout::new(&ExecutionPlan {
            roots: plan,
            ..Default::default()
        });
        let boxes = &layout.nodes;
        assert_eq!(boxes.len(), 3);
        assert!(boxes[1].rect.top() > boxes[0].rect.bottom());
        assert_eq!(boxes[1].parent, Some(0));
        assert!(layout.size.x >= 2.0 * BOX.x);
        // Two children of equal weight split the root's flame bar.
        assert!((boxes[1].flame.1 - boxes[2].flame.1).abs() < 1e-6);
        assert!(boxes[2].flame.0 > boxes[1].flame.0);
    }

    fn node(op: &str, cost: f64, children: Vec<ExecutionPlanNode>) -> ExecutionPlanNode {
        ExecutionPlanNode {
            operation: op.into(),
            estimated_cost: Some(cost),
            children,
            ..Default::default()
        }
    }

    #[test]
    fn heaviest_path_follows_the_costliest_chain() {
        // root(100) -> [cheap(10) -> leaf(5)], [join(80) -> [scanA(20), scanB(50)]]
        let plan = vec![node(
            "root",
            100.0,
            vec![
                node("cheap", 10.0, vec![node("leaf", 5.0, vec![])]),
                node(
                    "join",
                    80.0,
                    vec![node("scanA", 20.0, vec![]), node("scanB", 50.0, vec![])],
                ),
            ],
        )];
        let heaviest = |roots: Vec<ExecutionPlanNode>| {
            PlanLayout::new(&ExecutionPlan {
                roots,
                ..Default::default()
            })
            .heaviest_path()
        };
        assert_eq!(heaviest(plan), vec![vec![0], vec![0, 1], vec![0, 1, 1]]);
        assert!(heaviest(Vec::new()).is_empty());
    }

    #[test]
    fn svg_export_is_well_formed_and_marks_the_path() {
        let plan = ExecutionPlan {
            roots: vec![node(
                "Hash <Join>",
                10.0,
                vec![
                    node("Seq Scan", 4.0, vec![]),
                    node("Index & Scan", 1.0, vec![]),
                ],
            )],
            ..Default::default()
        };
        let p = crate::theme::LIGHT;
        let layout = PlanLayout::new(&plan);
        let svg = to_svg(&plan, &layout, &p, true);
        assert!(svg.starts_with("<svg") && svg.trim_end().ends_with("</svg>"));
        assert!(svg.contains("Hash &lt;Join&gt;") && svg.contains("Index &amp; Scan"));
        assert_eq!(svg.matches("<rect x=").count(), 6);
        assert!(svg.contains(&crate::theme::css(p.danger)));
        assert!(!to_svg(&plan, &layout, &p, false).contains(&crate::theme::css(p.danger)));
    }
}
