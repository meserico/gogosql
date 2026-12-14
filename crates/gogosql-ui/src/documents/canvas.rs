//! What the query builder and the ER diagram share: a pannable, zoomable canvas of table boxes,
//! and the walk of the catalogue that finds the tables to put on it.

use egui::{Pos2, Rect, Response, Ui, Vec2, pos2, vec2};
use gogosql_abstractions::{GgsResult, MetadataNode, MetadataNodeKind};
use gogosql_data::Session;

/// The view onto a world of boxes: where its origin sits and how large it is drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Canvas {
    pub offset: Vec2,
    pub zoom: f32,
}

impl Default for Canvas {
    fn default() -> Self {
        Self {
            offset: Vec2::ZERO,
            zoom: 1.0,
        }
    }
}

impl Canvas {
    pub const MIN_ZOOM: f32 = 0.25;
    pub const MAX_ZOOM: f32 = 2.5;

    pub fn to_screen(&self, origin: Pos2, world: Pos2) -> Pos2 {
        origin + self.offset + world.to_vec2() * self.zoom
    }

    pub fn to_world(&self, origin: Pos2, screen: Pos2) -> Pos2 {
        ((screen - origin - self.offset) / self.zoom).to_pos2()
    }

    pub fn rect_to_screen(&self, origin: Pos2, world: Rect) -> Rect {
        Rect::from_min_max(
            self.to_screen(origin, world.min),
            self.to_screen(origin, world.max),
        )
    }

    /// Zooms by `factor` keeping the world point under `anchor` where it is.
    pub fn zoom_at(&mut self, origin: Pos2, anchor: Pos2, factor: f32) {
        let world = self.to_world(origin, anchor);
        self.zoom = (self.zoom * factor).clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        self.offset = anchor - origin - world.to_vec2() * self.zoom;
    }

    /// Shows all of `content` (world units) inside `view` (screen units), with a margin.
    /// Returns whether all of it fits: `false` when even [`Self::MIN_ZOOM`] is too large, and
    /// the edges are cut.
    pub fn fit(&mut self, view: Rect, content: Rect) -> bool {
        if content.width() <= 0.0 || content.height() <= 0.0 {
            *self = Self::default();
            return true;
        }
        let margin = 24.0;
        let zoom = ((view.width() - margin * 2.0) / content.width())
            .min((view.height() - margin * 2.0) / content.height());
        self.zoom = zoom.clamp(Self::MIN_ZOOM, 1.5);
        let drawn = content.size() * self.zoom;
        let start = (view.size() - drawn) / 2.0;
        self.offset = start - content.min.to_vec2() * self.zoom;
        zoom >= Self::MIN_ZOOM
    }

    /// Pans with a drag on the background (or the middle button anywhere) and with the wheel;
    /// zooms with Ctrl + wheel or a pinch, around the pointer.
    pub fn interact(&mut self, ui: &Ui, origin: Pos2, background: &Response) {
        if background.dragged_by(egui::PointerButton::Primary)
            || background.dragged_by(egui::PointerButton::Middle)
        {
            self.offset += background.drag_delta();
        }
        if !background.hovered() {
            return;
        }
        let (scroll, zoom, pointer) =
            ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.pointer.hover_pos()));
        let Some(pointer) = pointer else { return };
        if (zoom - 1.0).abs() > f32::EPSILON {
            self.zoom_at(origin, pointer, zoom);
        } else if scroll != Vec2::ZERO {
            self.offset += scroll;
        }
    }
}

/// Lays boxes out on a grid, row by row: `columns` a row, `step` apart.
pub fn grid_position(index: usize, columns: usize, step: Vec2) -> Pos2 {
    pos2(
        24.0 + (index % columns) as f32 * step.x,
        24.0 + (index / columns) as f32 * step.y,
    )
}

/// The smallest rectangle around every box, in world units.
pub fn bounds(rects: impl IntoIterator<Item = Rect>) -> Rect {
    rects.into_iter().fold(Rect::NOTHING, |acc, r| acc.union(r))
}

/// Draws a curve from one box's side to another's, the way diagram tools link columns.
pub fn link(
    painter: &egui::Painter,
    from: Rect,
    to: Rect,
    y_from: f32,
    y_to: f32,
    stroke: egui::Stroke,
) -> Pos2 {
    // Leave from the side that faces the other box; boxes above one another are joined by a
    // loop on their right sides rather than a line through them.
    let overlap = from.left() < to.right() && to.left() < from.right();
    let (start, start_dir, end, end_dir) = if overlap {
        (pos2(from.right(), y_from), 1.0, pos2(to.right(), y_to), 1.0)
    } else if to.center().x >= from.center().x {
        (pos2(from.right(), y_from), 1.0, pos2(to.left(), y_to), -1.0)
    } else {
        (pos2(from.left(), y_from), -1.0, pos2(to.right(), y_to), 1.0)
    };
    let reach = if overlap {
        36.0 + (y_to - y_from).abs() * 0.08
    } else {
        ((end.x - start.x).abs() * 0.5).max(30.0)
    };
    let shape = egui::epaint::CubicBezierShape::from_points_stroke(
        [
            start,
            start + vec2(reach * start_dir, 0.0),
            end + vec2(reach * end_dir, 0.0),
            end,
        ],
        false,
        egui::Color32::TRANSPARENT,
        stroke,
    );
    let middle = shape.sample(0.5);
    painter.add(shape);
    painter.circle_filled(start, 3.0, stroke.color);
    painter.circle_filled(end, 3.0, stroke.color);
    middle
}

/// Every table and view of the catalogue, found by walking only the containers and only so deep
/// (a catalogue can hold tens of thousands of objects, and none of the deeper levels holds one).
/// A container the login cannot list is skipped (see [`collect_tables_counted`]).
/// `cancel` stops the walk between containers.
pub fn collect_tables(
    session: &Session,
    schema: Option<&str>,
    cancel: &gogosql_abstractions::CancellationToken,
) -> GgsResult<Vec<MetadataNode>> {
    collect_tables_counted(session, schema, cancel).map(|(found, _)| found)
}

/// [`collect_tables`] with the number of containers that could not be listed. One schema the
/// login cannot read never empties the whole list: it is skipped (and logged), and the tables
/// found elsewhere are returned. Only when nothing was found and something failed is the first
/// failure returned.
pub fn collect_tables_counted(
    session: &Session,
    schema: Option<&str>,
    cancel: &gogosql_abstractions::CancellationToken,
) -> GgsResult<(Vec<MetadataNode>, usize)> {
    struct Walk<'a> {
        session: &'a Session,
        cancel: &'a gogosql_abstractions::CancellationToken,
        /// Only this schema's tables are wanted: other schemas are not listed at all.
        schema: Option<&'a str>,
        rules: gogosql_sql::identifiers::IdentifierRules,
        found: Vec<MetadataNode>,
        skipped: usize,
        first_error: Option<gogosql_abstractions::GgsError>,
    }
    impl Walk<'_> {
        fn visit(&mut self, node: &MetadataNode, depth: usize) {
            match node.kind {
                MetadataNodeKind::Table
                | MetadataNodeKind::View
                | MetadataNodeKind::MaterializedView => self.found.push(node.clone()),
                MetadataNodeKind::Schema
                    if self
                        .schema
                        .is_some_and(|wanted| !self.rules.same(&node.name, wanted)) => {}
                MetadataNodeKind::Folder
                | MetadataNodeKind::Database
                | MetadataNodeKind::Schema
                    if depth < 3 && !self.cancel.is_cancelled() =>
                {
                    match self.session.children(node) {
                        Ok(children) => {
                            for child in &children {
                                self.visit(child, depth + 1);
                            }
                        }
                        Err(error) => {
                            tracing::warn!("catalogue: {} skipped: {error}", node.id);
                            self.skipped += 1;
                            self.first_error.get_or_insert(error);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // Schema names match as the engine matches them ("Sales" and "sales" are two schemas
    // where quoted names are exact).
    let rules = session.dialect().identifier_rules();
    let mut walk = Walk {
        session,
        cancel,
        schema,
        rules,
        found: Vec::new(),
        skipped: 0,
        first_error: None,
    };
    for root in session.roots()? {
        walk.visit(&root, 0);
    }
    cancel.check()?;
    if walk.found.is_empty()
        && let Some(error) = walk.first_error
    {
        return Err(error);
    }
    let mut found = walk.found;
    if let Some(schema) = schema {
        found.retain(|n| {
            n.schema_name
                .as_deref()
                .is_some_and(|s| rules.same(s, schema))
        });
    }
    found.sort_by_cached_key(|n| n.name.to_lowercase());
    Ok((found, walk.skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_and_screen_round_trip_and_zoom_keeps_the_anchor() {
        let origin = pos2(100.0, 50.0);
        let mut canvas = Canvas {
            offset: vec2(10.0, 20.0),
            zoom: 1.5,
        };
        let world = pos2(40.0, 30.0);
        let screen = canvas.to_screen(origin, world);
        assert!((canvas.to_world(origin, screen) - world).length() < 1e-4);
        canvas.zoom_at(origin, screen, 1.3);
        assert!((canvas.to_screen(origin, world) - screen).length() < 1e-3);
    }

    #[test]
    fn fitting_shows_the_whole_content() {
        let mut canvas = Canvas::default();
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let content = Rect::from_min_size(pos2(0.0, 0.0), vec2(1600.0, 600.0));
        assert!(canvas.fit(view, content));
        let drawn = canvas.rect_to_screen(Pos2::ZERO, content);
        assert!(view.expand(0.5).contains_rect(drawn), "{drawn:?}");
    }

    #[test]
    fn content_too_large_for_the_smallest_zoom_is_reported_cut() {
        let mut canvas = Canvas::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0));
        let huge = Rect::from_min_size(Pos2::ZERO, vec2(20_000.0, 300.0));
        assert!(!canvas.fit(view, huge));
        assert_eq!(canvas.zoom, Canvas::MIN_ZOOM);
    }
}
