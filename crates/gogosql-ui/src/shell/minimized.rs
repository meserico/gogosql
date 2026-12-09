//! Minimized tool panels: a thin strip of icons on the edge each panel came from (left, right,
//! bottom), and the panel itself sliding over the workspace from that edge when its icon is
//! clicked, sized as it was docked, with no other panel moving.
//!
//! The panels live in the dock's minimized list (see `docking`); this module only draws them.
//! Every action goes out as an [`AppCommand`]: the icon toggles the panel (`PeekTool`), its
//! menu offers Restore and Close, the panel's header docks it back, and a click outside or
//! Escape hides it.

use crate::commands::AppCommand;
use crate::docking::{self, Tab, ToolKind};
use crate::i18n::t;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::tools::Tools;
use crate::widgets::IconButton;
use egui::{Align2, CornerRadius, FontId, Id, Order, Rect, Stroke, Ui, UiBuilder, vec2};
use egui_dock::{DockEdge, DockState};

const EDGES: [DockEdge; 3] = [DockEdge::Left, DockEdge::Right, DockEdge::Bottom];

/// The rects of the strips drawn this frame (`Rect::NOTHING` for an edge with none).
#[derive(Debug, Clone, Copy)]
pub struct Strips {
    rects: [Rect; 3],
}

impl Strips {
    fn contains(&self, pos: egui::Pos2) -> bool {
        self.rects.iter().any(|r| r.contains(pos))
    }
}

fn slot(edge: DockEdge) -> usize {
    match edge {
        DockEdge::Left => 0,
        DockEdge::Right => 1,
        DockEdge::Bottom => 2,
    }
}

/// Draws the strips inside `area` and returns the part of it left for the dock.
pub fn strips(
    ui: &mut Ui,
    area: Rect,
    dock: &DockState<Tab>,
    open: Option<ToolKind>,
    state: &mut AppState,
) -> (Rect, Strips) {
    let mut used = [false; 3];
    for (_, edge, _) in docking::minimized_tools(dock) {
        used[slot(edge)] = true;
    }
    let mut strips = Strips {
        rects: [Rect::NOTHING; 3],
    };
    if !used.contains(&true) {
        return (area, strips);
    }
    let w = theme::MINIMIZED_STRIP;
    let mut rest = area;
    if used[0] {
        strips.rects[0] = Rect::from_min_max(rest.min, egui::pos2(rest.left() + w, rest.bottom()));
        rest.min.x += w;
    }
    if used[1] {
        strips.rects[1] = Rect::from_min_max(egui::pos2(rest.right() - w, rest.top()), rest.max);
        rest.max.x -= w;
    }
    if used[2] {
        strips.rects[2] = Rect::from_min_max(egui::pos2(rest.left(), rest.bottom() - w), rest.max);
        rest.max.y -= w;
    }
    let p = Palette::of(ui.ctx());
    for edge in EDGES {
        let rect = strips.rects[slot(edge)];
        if !used[slot(edge)] {
            continue;
        }
        ui.painter().rect_filled(rect, CornerRadius::ZERO, p.chrome);
        let line = match edge {
            DockEdge::Left => [rect.right_top(), rect.right_bottom()],
            DockEdge::Right => [rect.left_top(), rect.left_bottom()],
            DockEdge::Bottom => [rect.left_top(), rect.right_top()],
        };
        ui.painter().line_segment(line, Stroke::new(1.0, p.border));
        let layout = if edge == DockEdge::Bottom {
            egui::Layout::left_to_right(egui::Align::Center)
        } else {
            egui::Layout::top_down(egui::Align::Center)
        };
        let inner = rect.shrink(2.0);
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(inner)
                .layout(layout)
                .id_salt(("minimized_strip", slot(edge))),
            |ui| {
                ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
                for (kind, e, _) in docking::minimized_tools(dock) {
                    if e != edge {
                        continue;
                    }
                    let shown = open == Some(kind);
                    let response = ui.add(
                        IconButton::new(kind.icon(), t(kind.title_key()))
                            .selected(shown)
                            .size(vec2(w - 4.0, w - 4.0)),
                    );
                    if response.clicked() {
                        state.send(AppCommand::PeekTool((!shown).then_some(kind)));
                    }
                    response.context_menu(|ui| {
                        if ui.button(t("Dock_Restore")).clicked() {
                            state.send(AppCommand::RestoreTool(kind));
                            ui.close();
                        }
                        if ui.button(t("Common_Close")).clicked() {
                            state.send(AppCommand::CloseTool(kind));
                            ui.close();
                        }
                    });
                }
            },
        );
    }
    (rest, strips)
}

/// Draws the minimized panel that is showing (and one still sliding away) over `dock_rect`.
pub fn overlay(
    ctx: &egui::Context,
    dock_rect: Rect,
    strips: &Strips,
    dock: &DockState<Tab>,
    open: Option<ToolKind>,
    tools: &mut Tools,
    state: &mut AppState,
) {
    let p = Palette::of(ctx);
    for (kind, edge, extent) in docking::minimized_tools(dock) {
        let shown = open == Some(kind);
        let t_in = crate::motion::toggle(
            ctx,
            Id::unique(("minimized_slide", kind)),
            shown,
            crate::motion::Speed::Standard,
        );
        if t_in <= 0.0 {
            continue;
        }
        let rect = panel_rect(dock_rect, edge, extent, t_in);
        let area = egui::Area::new(Id::unique(("minimized_panel", kind)))
            .order(Order::Middle)
            .fixed_pos(rect.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(dock_rect);
                let (frame, _) = ui.allocate_exact_size(rect.size(), egui::Sense::hover());
                ui.painter()
                    .rect_filled(frame, CornerRadius::ZERO, p.surface);
                ui.painter().rect_stroke(
                    frame,
                    CornerRadius::ZERO,
                    Stroke::new(1.0, p.border),
                    egui::StrokeKind::Inside,
                );
                let header =
                    Rect::from_min_size(frame.min, vec2(frame.width(), theme::MINIMIZED_STRIP));
                ui.painter()
                    .rect_filled(header, CornerRadius::ZERO, p.chrome);
                ui.painter().text(
                    header.left_center() + vec2(10.0, 0.0),
                    Align2::LEFT_CENTER,
                    format!("{}  {}", kind.icon(), t(kind.title_key())),
                    FontId::proportional(13.0),
                    p.foreground,
                );
                let button = Rect::from_min_size(
                    header.right_top() - vec2(header.height(), 0.0),
                    vec2(header.height(), header.height()),
                );
                let dock_button = ui.put(
                    button.shrink(2.0),
                    IconButton::new(crate::icons::DOCK_PANEL, t("Dock_DockBack"))
                        .size(button.shrink(2.0).size()),
                );
                if dock_button.clicked() {
                    state.send(AppCommand::RestoreTool(kind));
                }
                let body = Rect::from_min_max(header.left_bottom(), frame.max).shrink(1.0);
                ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
                    ui.set_clip_rect(body.intersect(dock_rect));
                    tools.ui(kind, ui, state);
                });
            });
        if !shown {
            continue;
        }
        // Escape or a press on the workspace (not on a popup, a dialog or a strip) hides it.
        let pressed = ctx.input(|i| {
            i.pointer
                .primary_pressed()
                .then(|| i.pointer.interact_pos())
                .flatten()
        });
        let outside = pressed.is_some_and(|pos| {
            !area.response.rect.contains(pos)
                && !strips.contains(pos)
                && ctx
                    .layer_id_at(pos)
                    .is_none_or(|layer| layer.order == Order::Background)
        });
        let escape = ctx.input_mut(|i| i.consume_shortcut(&crate::gestures::HIDE_MINIMIZED_PANEL));
        if outside || escape {
            state.send(AppCommand::PeekTool(None));
        }
    }
}

/// Where a panel sliding from `edge` sits when `t` (0..=1) of it is out.
fn panel_rect(dock_rect: Rect, edge: DockEdge, extent: f32, t: f32) -> Rect {
    match edge {
        DockEdge::Left | DockEdge::Right => {
            let width = extent.clamp(160.0, dock_rect.width() * 0.8);
            let shown = width * t;
            let x = if edge == DockEdge::Left {
                dock_rect.left() - width + shown
            } else {
                dock_rect.right() - shown
            };
            Rect::from_min_size(
                egui::pos2(x, dock_rect.top()),
                vec2(width, dock_rect.height()),
            )
        }
        DockEdge::Bottom => {
            let height = extent.clamp(120.0, dock_rect.height() * 0.8);
            let y = dock_rect.bottom() - height * t;
            Rect::from_min_size(
                egui::pos2(dock_rect.left(), y),
                vec2(dock_rect.width(), height),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panel_slides_in_from_its_edge() {
        let dock = Rect::from_min_size(egui::pos2(100.0, 50.0), vec2(800.0, 600.0));
        let left = panel_rect(dock, DockEdge::Left, 240.0, 1.0);
        assert_eq!((left.left(), left.width()), (100.0, 240.0));
        assert!(panel_rect(dock, DockEdge::Left, 240.0, 0.5).left() < 100.0);
        let right = panel_rect(dock, DockEdge::Right, 240.0, 1.0);
        assert_eq!(right.right(), 900.0);
        let bottom = panel_rect(dock, DockEdge::Bottom, 200.0, 1.0);
        assert_eq!((bottom.bottom(), bottom.height()), (650.0, 200.0));
    }
}
