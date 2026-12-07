//! Graphic plan views: the operator diagram (boxes joined from the
//! root down, the costliest in warmer colours) and the flame graph ("top operations": width is time, or cost when the plan was not run).

use crate::theme::Palette;
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use gogosql_abstractions::{ExecutionPlan, ExecutionPlanNode};

/// The weight of a node: its inclusive time when known, otherwise its cost, otherwise 1.
pub fn weight(node: &ExecutionPlanNode) -> f64 {
    node.total_time_ms()
        .or(node.estimated_cost)
        .unwrap_or_else(|| 1.0 + node.children.iter().map(weight).sum::<f64>())
}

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

fn total_own(plan: &ExecutionPlan) -> f64 {
    fn walk(n: &ExecutionPlanNode) -> f64 {
        own(n) + n.children.iter().map(walk).sum::<f64>()
    }
    plan.roots.iter().map(walk).sum::<f64>().max(f64::EPSILON)
}

const BOX: Vec2 = Vec2::new(170.0, 54.0);
const GAP: Vec2 = Vec2::new(24.0, 34.0);

/// Lays the tree out top-down; returns each node's box keyed by its path and the total size.
fn layout(roots: &[ExecutionPlanNode]) -> (Vec<(Vec<usize>, Rect)>, Vec2) {
    fn leaves(n: &ExecutionPlanNode) -> usize {
        if n.children.is_empty() {
            1
        } else {
            n.children.iter().map(leaves).sum()
        }
    }
    fn place(
        n: &ExecutionPlanNode,
        path: Vec<usize>,
        depth: usize,
        left: f32,
        out: &mut Vec<(Vec<usize>, Rect)>,
        max_depth: &mut usize,
    ) {
        *max_depth = (*max_depth).max(depth);
        let width = leaves(n) as f32 * (BOX.x + GAP.x);
        let x = left + width / 2.0 - BOX.x / 2.0;
        let y = depth as f32 * (BOX.y + GAP.y);
        out.push((path.clone(), Rect::from_min_size(Pos2::new(x, y), BOX)));
        let mut l = left;
        for (i, c) in n.children.iter().enumerate() {
            let mut p = path.clone();
            p.push(i);
            place(c, p, depth + 1, l, out, max_depth);
            l += leaves(c) as f32 * (BOX.x + GAP.x);
        }
    }
    let mut out = Vec::new();
    let mut left = 0.0;
    let mut max_depth = 0;
    for (i, r) in roots.iter().enumerate() {
        place(r, vec![i], 0, left, &mut out, &mut max_depth);
        left += leaves(r) as f32 * (BOX.x + GAP.x);
    }
    (
        out,
        Vec2::new(left, (max_depth + 1) as f32 * (BOX.y + GAP.y)),
    )
}

fn node_at<'a>(roots: &'a [ExecutionPlanNode], path: &[usize]) -> Option<&'a ExecutionPlanNode> {
    let mut node = roots.get(*path.first()?)?;
    for i in &path[1..] {
        node = node.children.get(*i)?;
    }
    Some(node)
}

fn subtitle(n: &ExecutionPlanNode, share: f64) -> String {
    let mut parts = Vec::new();
    if let Some(t) = n.total_time_ms() {
        parts.push(format!("{t:.1} ms"));
    } else if let Some(c) = n.estimated_cost {
        parts.push(format!("cost {c:.1}"));
    }
    match (n.actual_rows, n.estimated_rows) {
        (Some(a), Some(e)) => parts.push(format!("{a:.0}/{e:.0} rows")),
        (Some(a), None) => parts.push(format!("{a:.0} rows")),
        (None, Some(e)) => parts.push(format!("~{e:.0} rows")),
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

/// The costliest root-to-leaf chain: the path whose operators' own (exclusive) time or cost sums
/// highest, falling back to inclusive weight when the plan carries no figures. Returns the
/// paths of its nodes, root first.
pub fn heaviest_path(roots: &[ExecutionPlanNode]) -> Vec<Vec<usize>> {
    /// (score, tie-break weight, child indices from this node down).
    fn best(n: &ExecutionPlanNode) -> (f64, f64, Vec<usize>) {
        let here = own(n);
        match n
            .children
            .iter()
            .enumerate()
            .map(|(i, c)| (i, best(c)))
            .max_by(|(_, a), (_, b)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
        {
            Some((i, (score, _, mut tail))) => {
                tail.insert(0, i);
                (here + score, weight(n), tail)
            }
            None => (here, weight(n), Vec::new()),
        }
    }
    let Some((root, (_, _, tail))) = roots
        .iter()
        .enumerate()
        .map(|(i, r)| (i, best(r)))
        .max_by(|(_, a), (_, b)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
    else {
        return Vec::new();
    };
    let mut path = vec![root];
    let mut out = vec![path.clone()];
    for i in tail {
        path.push(i);
        out.push(path.clone());
    }
    out
}

/// The diagram as a standalone SVG document, in the palette given (the one on screen), with the
/// heaviest path outlined when `heavy` is set. **Strategy** (GoF) twin of [`diagram`]: the same
/// layout, written as markup instead of painted.
pub fn to_svg(plan: &ExecutionPlan, p: &Palette, heavy: bool) -> String {
    use crate::theme::css;
    use std::fmt::Write;
    fn esc(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }
    let (boxes, size) = layout(&plan.roots);
    let total = total_own(plan);
    let hot: std::collections::HashSet<Vec<usize>> = if heavy {
        heaviest_path(&plan.roots).into_iter().collect()
    } else {
        Default::default()
    };
    let (w, h) = (size.x + 24.0, size.y + 24.0);
    let mut out = String::with_capacity(512 + boxes.len() * 600);
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.0}\" height=\"{h:.0}\" viewBox=\"0 0 {w:.0} {h:.0}\" font-family=\"Inter, Segoe UI, Helvetica, Arial, sans-serif\">"
    );
    let _ = writeln!(
        out,
        "<rect width=\"100%\" height=\"100%\" fill=\"{}\"/>",
        css(p.surface)
    );
    let off = 12.0;
    for (path, r) in &boxes {
        if path.len() < 2 {
            continue;
        }
        let parent = &path[..path.len() - 1];
        if let Some((_, pr)) = boxes.iter().find(|(pp, _)| pp.as_slice() == parent) {
            let on = hot.contains(path) && hot.contains(parent);
            let (a, b) = (pr.center_bottom(), r.center_top());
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
    for (path, r) in &boxes {
        let Some(n) = node_at(&plan.roots, path) else {
            continue;
        };
        let share = own(n) / total;
        let on = hot.contains(path);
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
            css(p.card),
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
            css(p.foreground),
            esc(&truncate(&n.operation, 24))
        );
        if let Some(d) = &n.detail {
            let _ = writeln!(
                out,
                "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"10.5\" fill=\"{}\">{}</text>",
                x + 10.0,
                y + 34.0,
                css(p.muted),
                esc(&truncate(d, 28))
            );
        }
        let _ = writeln!(
            out,
            "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"10.5\" fill=\"{}\">{}</text></g>",
            x + 10.0,
            y + r.height() - 7.0,
            css(p.accent),
            esc(&subtitle(n, share))
        );
    }
    out.push_str("</svg>\n");
    out
}

/// The diagram; `heavy` outlines the heaviest path.
pub fn diagram(ui: &mut Ui, plan: &ExecutionPlan, zoom: &mut f32, heavy: bool) {
    let p = Palette::of(ui.ctx());
    let (boxes, size) = layout(&plan.roots);
    let hot: std::collections::HashSet<Vec<usize>> = if heavy {
        heaviest_path(&plan.roots).into_iter().collect()
    } else {
        Default::default()
    };
    let total = total_own(plan);
    let max_rows = {
        fn walk(n: &ExecutionPlanNode, m: &mut f64) {
            *m = m.max(n.actual_rows.or(n.estimated_rows).unwrap_or(0.0));
            n.children.iter().for_each(|c| walk(c, m));
        }
        let mut m = 1.0;
        plan.roots.iter().for_each(|r| walk(r, &mut m));
        m
    };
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
            for (path, r) in &boxes {
                if path.len() < 2 {
                    continue;
                }
                let parent = &path[..path.len() - 1];
                if let Some((_, pr)) = boxes.iter().find(|(pp, _)| pp.as_slice() == parent)
                    && let Some(n) = node_at(&plan.roots, path)
                {
                    let rows = n.actual_rows.or(n.estimated_rows).unwrap_or(1.0);
                    let w = (1.0 + (rows.max(1.0).ln() / max_rows.max(2.0).ln()) as f32 * 5.0) * z;
                    let on = hot.contains(path) && hot.contains(parent);
                    let a = to(*pr).center_bottom();
                    let b = to(*r).center_top();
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
            for (path, r) in &boxes {
                let Some(n) = node_at(&plan.roots, path) else {
                    continue;
                };
                let share = own(n) / total;
                let rect = to(*r);
                painter.rect_filled(rect, 6.0 * z, p.card);
                painter.rect_filled(
                    Rect::from_min_size(rect.min, Vec2::new(5.0 * z, rect.height())),
                    2.0,
                    heat(share * 2.0),
                );
                painter.rect_stroke(
                    rect,
                    6.0 * z,
                    if hot.contains(path) {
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
                    p.foreground,
                );
                if let Some(d) = &n.detail {
                    painter.text(
                        rect.left_top() + Vec2::new(10.0, 24.0) * z,
                        Align2::LEFT_TOP,
                        truncate(d, 28),
                        FontId::proportional(10.5 * z),
                        p.muted,
                    );
                }
                painter.text(
                    rect.left_bottom() + Vec2::new(10.0, -6.0) * z,
                    Align2::LEFT_BOTTOM,
                    subtitle(n, share),
                    FontId::proportional(10.5 * z),
                    p.accent,
                );
                let hover = ui.interact(
                    rect,
                    ui.scope_id().with(("plannode", path.clone())),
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
pub fn flame(ui: &mut Ui, plan: &ExecutionPlan) {
    let p = Palette::of(ui.ctx());
    let total = total_own(plan);
    let depth = {
        fn d(n: &ExecutionPlanNode) -> usize {
            1 + n.children.iter().map(d).max().unwrap_or(0)
        }
        plan.roots.iter().map(d).max().unwrap_or(1)
    };
    let row = 22.0;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let width = ui.available_width().max(300.0);
            let (rect, _) = ui.allocate_exact_size(
                Vec2::new(width, depth as f32 * (row + 2.0) + 8.0),
                Sense::hover(),
            );
            let painter = ui.painter_at(rect);
            let root_total: f64 = plan.roots.iter().map(weight).sum::<f64>().max(f64::EPSILON);
            let mut bars: Vec<(Rect, &ExecutionPlanNode, Vec<usize>)> = Vec::new();
            /// The flame graph's row height and the top of its first row.
            #[derive(Clone, Copy)]
            struct Rows {
                row: f32,
                top: f32,
            }
            fn walk<'a>(
                n: &'a ExecutionPlanNode,
                x: f32,
                w: f32,
                level: usize,
                rows: Rows,
                path: Vec<usize>,
                out: &mut Vec<(Rect, &'a ExecutionPlanNode, Vec<usize>)>,
            ) {
                out.push((
                    Rect::from_min_size(
                        Pos2::new(x, rows.top + level as f32 * (rows.row + 2.0)),
                        Vec2::new(w.max(1.0), rows.row),
                    ),
                    n,
                    path.clone(),
                ));
                let sum: f64 = n
                    .children
                    .iter()
                    .map(weight)
                    .sum::<f64>()
                    .max(weight(n))
                    .max(f64::EPSILON);
                let mut cx = x;
                for (i, c) in n.children.iter().enumerate() {
                    let cw = (weight(c) / sum) as f32 * w;
                    let mut p = path.clone();
                    p.push(i);
                    walk(c, cx, cw, level + 1, rows, p, out);
                    cx += cw;
                }
            }
            let mut x = rect.left();
            for (i, r) in plan.roots.iter().enumerate() {
                let w = (weight(r) / root_total) as f32 * rect.width();
                let rows = Rows {
                    row,
                    top: rect.top() + 4.0,
                };
                walk(r, x, w, 0, rows, vec![i], &mut bars);
                x += w;
            }
            for (r, n, path) in bars {
                let share = own(n) / total;
                painter.rect_filled(r.shrink(0.5), 2.0, heat(share * 2.0).gamma_multiply(0.85));
                if r.width() > 40.0 {
                    let chars = (r.width() / 7.0) as usize;
                    painter.text(
                        r.left_center() + Vec2::new(4.0, 0.0),
                        Align2::LEFT_CENTER,
                        truncate(&n.operation, chars.max(2)),
                        FontId::proportional(11.5),
                        Color32::BLACK,
                    );
                }
                let hover = ui.interact(r, ui.scope_id().with(("flame", path)), Sense::hover());
                hover.on_hover_ui(|ui| {
                    tooltip(ui, n);
                    ui.label(subtitle(n, share));
                });
            }
            let _ = p;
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
        let (boxes, size) = layout(&plan);
        assert_eq!(boxes.len(), 3);
        assert!(boxes[1].1.top() > boxes[0].1.bottom());
        assert!(size.x >= 2.0 * BOX.x);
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
        assert_eq!(
            heaviest_path(&plan),
            vec![vec![0], vec![0, 1], vec![0, 1, 1]]
        );
        assert!(heaviest_path(&[]).is_empty());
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
        let svg = to_svg(&plan, &p, true);
        assert!(svg.starts_with("<svg") && svg.trim_end().ends_with("</svg>"));
        assert!(svg.contains("Hash &lt;Join&gt;") && svg.contains("Index &amp; Scan"));
        assert_eq!(svg.matches("<rect x=").count(), 6);
        assert!(svg.contains(&crate::theme::css(p.danger)));
        assert!(!to_svg(&plan, &p, false).contains(&crate::theme::css(p.danger)));
    }
}
