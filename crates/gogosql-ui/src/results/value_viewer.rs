//! The value viewer: one cell in full, as text, pretty-printed JSON when it parses as JSON, or a
//! hex dump for binary — what a grid cell cannot show.

use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::theme::Palette;
use crate::widgets::{self, AccentButton};
use egui::{RichText, Ui};
use gogosql_abstractions::Value;

/// **State** (GoF): an image cell decodes on a background thread, then shows as a texture.
enum ImageState {
    Decoding(std::sync::mpsc::Receiver<Option<egui::ColorImage>>),
    Ready(egui::TextureHandle),
    /// Not decodable, or larger than the viewer's limits.
    Failed,
}

impl ImageState {
    /// Starts decoding when the bytes start like an image (only the header is read here).
    fn start(bytes: &[u8]) -> Option<Self> {
        image::guess_format(bytes).ok()?;
        let bytes = bytes.to_vec();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(super::file_io::decode_image(&bytes));
        });
        Some(Self::Decoding(rx))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Text,
    Json,
    Hex,
    Tree,
    Xml,
    Image,
    Geometry,
}

pub struct ValueViewer {
    column: String,
    type_name: String,
    value: Value,
    mode: Mode,
    text: String,
    json: Option<String>,
    hex: Option<String>,
    tree: Option<serde_json::Value>,
    tree_search: String,
    xml: Option<String>,
    image: Option<ImageState>,
    geometry: Option<super::geometry::Geometry>,
}

impl ValueViewer {
    pub fn new(column: String, type_name: String, value: Value) -> Self {
        let text = super::copy::full_text(&value).unwrap_or_default();
        let json = pretty_json(&value);
        let hex = match &value {
            Value::Bytes(b) => Some(hex_dump(b)),
            Value::Text(s) if !s.is_empty() => Some(hex_dump(s.as_bytes())),
            _ => None,
        };
        let tree = match &value {
            Value::Text(s) if json.is_some() => serde_json::from_str(s).ok(),
            _ => None,
        };
        let xml = match &value {
            Value::Text(s) => pretty_xml(s),
            _ => None,
        };
        let image = match &value {
            Value::Bytes(b) => ImageState::start(b),
            _ => None,
        };
        let geometry = super::geometry::decode(&value, &type_name);
        let mode = if image.is_some() {
            Mode::Image
        } else if geometry.is_some() {
            Mode::Geometry
        } else if json.is_some() {
            Mode::Json
        } else if matches!(value, Value::Bytes(_)) {
            Mode::Hex
        } else {
            Mode::Text
        };
        Self {
            column,
            type_name,
            value,
            mode,
            text,
            json,
            hex,
            tree,
            tree_search: String::new(),
            xml,
            image,
            geometry,
        }
    }

    fn current(&self) -> &str {
        match self.mode {
            Mode::Text => &self.text,
            Mode::Json => self.json.as_deref().unwrap_or(&self.text),
            Mode::Hex => self.hex.as_deref().unwrap_or(&self.text),
            Mode::Xml => self.xml.as_deref().unwrap_or(&self.text),
            Mode::Tree | Mode::Image | Mode::Geometry => self.json.as_deref().unwrap_or(&self.text),
        }
    }
}

/// The value pretty-printed when it is a JSON object or array.
pub fn pretty_json(value: &Value) -> Option<String> {
    let Value::Text(s) = value else { return None };
    let trimmed = s.trim_start();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(s).ok()?;
    serde_json::to_string_pretty(&parsed).ok()
}

/// A classic 16-bytes-per-line hex dump with the printable characters beside it.
pub fn hex_dump(bytes: &[u8]) -> String {
    let mut out = String::new();
    // A viewer, not an editor: past 64 KiB the dump stops, the copy keeps the full value.
    for (line, chunk) in bytes.chunks(16).take(4096).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02X}")).collect();
        let ascii: String = chunk
            .iter()
            .map(|b| {
                if b.is_ascii_graphic() || *b == b' ' {
                    *b as char
                } else {
                    '.'
                }
            })
            .collect();
        out.push_str(&format!(
            "{:08X}  {:<47}  {ascii}\n",
            line * 16,
            hex.join(" ")
        ));
    }
    out
}

impl Overlay for ValueViewer {
    fn width(&self) -> f32 {
        720.0
    }

    fn ui(&mut self, ui: &mut Ui, _state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        ui.label(
            RichText::new(&self.column)
                .size(18.0)
                .family(crate::theme::semibold_family()),
        );
        let length = match &self.value {
            Value::Bytes(b) => tf("Grid_ValueBytes", &[&b.len()]),
            Value::Null => t("Results_NullValue"),
            _ => tf("Grid_ValueChars", &[&self.text.chars().count()]),
        };
        ui.label(
            RichText::new(format!("{} · {length}", self.type_name))
                .color(p.muted)
                .size(12.0),
        );
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.selectable_value(
                &mut self.mode,
                Mode::Text,
                format!("{}  {}", icons::TEXT, t("Grid_ValueText")),
            );
            if self.json.is_some() {
                ui.selectable_value(
                    &mut self.mode,
                    Mode::Json,
                    format!("{}  JSON", icons::SNIPPET),
                );
            }
            if self.hex.is_some() {
                ui.selectable_value(
                    &mut self.mode,
                    Mode::Hex,
                    format!("{}  {}", icons::BINARY, t("Grid_ValueHex")),
                );
            }
            if self.tree.is_some() {
                ui.selectable_value(
                    &mut self.mode,
                    Mode::Tree,
                    format!(
                        "{}  {}",
                        egui_phosphor::regular::TREE_VIEW,
                        t("Grid_ValueTree")
                    ),
                );
            }
            if self.xml.is_some() {
                ui.selectable_value(
                    &mut self.mode,
                    Mode::Xml,
                    format!("{}  XML", egui_phosphor::regular::CODE),
                );
            }
            if self.image.is_some() {
                ui.selectable_value(
                    &mut self.mode,
                    Mode::Image,
                    format!(
                        "{}  {}",
                        egui_phosphor::regular::IMAGE,
                        t("Grid_ValueImage")
                    ),
                );
            }
            if self.geometry.is_some() {
                ui.selectable_value(
                    &mut self.mode,
                    Mode::Geometry,
                    format!(
                        "{}  {}",
                        egui_phosphor::regular::MAP_TRIFOLD,
                        t("Grid_ValueGeometry")
                    ),
                );
            }
        });
        ui.add_space(6.0);
        if self.mode == Mode::Image
            && let Some(image) = &mut self.image
        {
            if let ImageState::Decoding(rx) = image {
                match rx.try_recv() {
                    Ok(Some(decoded)) => {
                        *image = ImageState::Ready(ui.ctx().load_texture(
                            "value_viewer_image",
                            decoded,
                            Default::default(),
                        ));
                    }
                    Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        *image = ImageState::Failed;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        ui.ctx()
                            .request_repaint_after(std::time::Duration::from_millis(50));
                    }
                }
            }
            match image {
                ImageState::Decoding(_) => {
                    ui.spinner();
                }
                ImageState::Failed => {
                    ui.label(
                        RichText::new(tf(
                            "Grid_ValueImageUnreadable",
                            &[&super::file_io::MAX_IMAGE_SIDE],
                        ))
                        .size(12.0)
                        .color(p.muted),
                    );
                }
                ImageState::Ready(texture) => {
                    let size = texture.resolution_vec2();
                    ui.label(
                        RichText::new(format!("{} × {}", size.x, size.y))
                            .size(12.0)
                            .color(p.muted),
                    );
                    egui::ScrollArea::both().max_height(420.0).show(ui, |ui| {
                        let scale = (680.0 / size.x).min(1.0);
                        ui.image((texture.id(), size * scale));
                    });
                }
            }
        } else if self.mode == Mode::Geometry
            && let Some(geometry) = &self.geometry
        {
            let mut info = geometry.format.label().to_string();
            if let Some(srid) = geometry.srid {
                info.push_str(&format!("  ·  SRID {srid}"));
            }
            ui.label(RichText::new(info).size(12.0).color(p.muted));
            geometry_ui(ui, &geometry.parts, p);
        } else if self.mode == Mode::Tree
            && let Some(tree) = &self.tree
        {
            widgets::search_field(ui, &mut self.tree_search, &t("Grid_ValueTreeSearch"), 240.0);
            let needle = self.tree_search.to_lowercase();
            egui::Frame::new()
                .fill(p.surface_alt)
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    egui::ScrollArea::both()
                        .max_height(420.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            json_node(ui, "$", tree, "$", &needle, p);
                        });
                });
        } else {
            let mut shown: &str = self.current();
            egui::Frame::new()
                .fill(p.surface_alt)
                .stroke(egui::Stroke::new(1.0, p.border))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    egui::ScrollArea::both()
                        .max_height(420.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut shown)
                                    .code_editor()
                                    .desired_width(f32::INFINITY)
                                    .frame(egui::Frame::NONE)
                                    .interactive(true),
                            );
                        });
                });
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if widgets::button(ui, Some(icons::COPY), &t("Menu_Edit_Copy")).clicked() {
                ui.ctx().copy_text(self.current().to_string());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(AccentButton::new(t("Common_Close")).min_width(90.0))
                    .clicked()
                {
                    result = OverlayResult::Close;
                }
            });
        });
        result
    }
}

/// Whether a JSON subtree mentions the search text (keys or values).
fn json_mentions(value: &serde_json::Value, needle: &str) -> bool {
    match value {
        serde_json::Value::Object(m) => m
            .iter()
            .any(|(k, v)| k.to_lowercase().contains(needle) || json_mentions(v, needle)),
        serde_json::Value::Array(a) => a.iter().any(|v| json_mentions(v, needle)),
        v => v.to_string().to_lowercase().contains(needle),
    }
}

fn json_node(
    ui: &mut Ui,
    key: &str,
    value: &serde_json::Value,
    path: &str,
    needle: &str,
    p: &Palette,
) {
    if !needle.is_empty() && !key.to_lowercase().contains(needle) && !json_mentions(value, needle) {
        return;
    }
    match value {
        serde_json::Value::Object(map) => {
            egui::CollapsingHeader::new(
                RichText::new(format!("{key}  {{{}}}", map.len())).monospace(),
            )
            .id_salt(("json", path.to_string()))
            .default_open(path.matches('.').count() < 2 || !needle.is_empty())
            .show(ui, |ui| {
                for (k, v) in map {
                    json_node(ui, k, v, &format!("{path}.{k}"), needle, p);
                }
            });
        }
        serde_json::Value::Array(items) => {
            egui::CollapsingHeader::new(
                RichText::new(format!("{key}  [{}]", items.len())).monospace(),
            )
            .id_salt(("json", path.to_string()))
            .default_open(path.matches('.').count() < 2 || !needle.is_empty())
            .show(ui, |ui| {
                for (i, v) in items.iter().enumerate().take(5000) {
                    json_node(ui, &format!("[{i}]"), v, &format!("{path}[{i}]"), needle, p);
                }
            });
        }
        leaf => {
            let color = match leaf {
                serde_json::Value::String(_) => p.syntax_string,
                serde_json::Value::Number(_) => p.accent,
                serde_json::Value::Null => p.null_text,
                _ => p.syntax_keyword,
            };
            let r = ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{key}:")).monospace().color(p.muted));
                ui.add(
                    egui::Label::new(RichText::new(leaf.to_string()).monospace().color(color))
                        .selectable(true),
                );
            });
            r.response.on_hover_text(path);
        }
    }
}

/// XML re-indented, when the text is XML.
pub fn pretty_xml(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if !trimmed.starts_with('<') || !trimmed.ends_with('>') || trimmed.len() < 7 {
        return None;
    }
    let mut out = String::new();
    let mut depth: usize = 0;
    let mut rest = trimmed;
    while !rest.is_empty() {
        if let Some(stripped) = rest.strip_prefix('<') {
            let end = stripped.find('>')? + 2;
            let tag = &rest[..end];
            let closing = tag.starts_with("</");
            let self_closing =
                tag.ends_with("/>") || tag.starts_with("<?") || tag.starts_with("<!");
            if closing {
                depth = depth.saturating_sub(1);
            }
            out.push_str(&"  ".repeat(depth));
            out.push_str(tag);
            out.push('\n');
            if !closing && !self_closing {
                depth += 1;
            }
            rest = rest[end..].trim_start();
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let content = rest[..end].trim();
            if !content.is_empty() {
                out.push_str(&"  ".repeat(depth));
                out.push_str(content);
                out.push('\n');
            }
            rest = &rest[end..];
        }
    }
    Some(out.trim_end().to_string())
}

pub use super::geometry::parse_wkt;

/// Draws a geometry on a plain plane (no map tiles: they need a tile server).
fn geometry_ui(ui: &mut Ui, parts: &[Vec<(f64, f64)>], p: &Palette) {
    use super::map_tiles::{self, MapView};
    let prefs = crate::workbench::prefs::snapshot();
    let geographic = map_tiles::looks_geographic(parts);
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 380.0),
        egui::Sense::hover(),
    );
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, p.surface_alt);
    let draw = |to: &dyn Fn((f64, f64)) -> egui::Pos2| {
        for part in parts {
            let pts: Vec<egui::Pos2> = part.iter().map(|c| to(*c)).collect();
            if pts.len() == 1 {
                painter.circle_filled(pts[0], 4.0, p.accent);
            } else {
                painter.add(egui::Shape::line(
                    pts.clone(),
                    egui::Stroke::new(2.0, p.accent),
                ));
                for pt in pts {
                    painter.circle_filled(pt, 2.0, p.accent);
                }
            }
        }
    };
    if prefs.map_tiles && geographic && !prefs.map_tile_url.trim().is_empty() {
        let merc: Vec<(f64, f64)> = parts
            .iter()
            .flatten()
            .map(|c| map_tiles::mercator(*c))
            .collect();
        let view = MapView::fit(&merc, rect);
        view.paint_tiles(ui, prefs.map_tile_url.trim());
        draw(&|c| view.to_screen(map_tiles::mercator(c)));
        let attribution = if prefs.map_attribution.trim().is_empty() {
            map_tiles::DEFAULT_ATTRIBUTION
        } else {
            prefs.map_attribution.trim()
        };
        let galley = painter.layout_no_wrap(
            attribution.to_string(),
            egui::FontId::proportional(11.0),
            crate::theme::MAP_ATTRIBUTION_TEXT,
        );
        let at = rect.right_bottom() - galley.size() - egui::vec2(4.0, 4.0);
        painter.rect_filled(
            egui::Rect::from_min_size(at, galley.size()).expand(2.0),
            2.0,
            crate::theme::MAP_ATTRIBUTION_PLATE,
        );
        painter.galley(at, galley, crate::theme::MAP_ATTRIBUTION_TEXT);
    } else {
        let all: Vec<(f64, f64)> = parts.iter().flatten().copied().collect();
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (x, y) in &all {
            x0 = x0.min(*x);
            y0 = y0.min(*y);
            x1 = x1.max(*x);
            y1 = y1.max(*y);
        }
        let span = (x1 - x0).max(y1 - y0).max(1e-9);
        let inner = rect.shrink(20.0);
        let scale = (inner.width().min(inner.height()) as f64) / span;
        draw(&|(x, y)| {
            egui::pos2(
                inner.left() + ((x - x0) * scale) as f32,
                inner.bottom() - ((y - y0) * scale) as f32,
            )
        });
        painter.text(
            rect.left_bottom() + egui::vec2(6.0, -6.0),
            egui::Align2::LEFT_BOTTOM,
            format!("x {x0:.5} … {x1:.5}   y {y0:.5} … {y1:.5}"),
            egui::FontId::proportional(11.0),
            p.muted,
        );
    }
    map_settings_ui(ui, prefs, geographic, p);
}

/// The map background's settings (Preferences, kept in workbench.json): off by default, so no
/// tile is fetched until the user turns it on.
fn map_settings_ui(
    ui: &mut Ui,
    mut prefs: crate::workbench::prefs::Prefs,
    geographic: bool,
    p: &Palette,
) {
    egui::CollapsingHeader::new(t("Map_Settings"))
        .id_salt("value_viewer_map_settings")
        .show(ui, |ui| {
            let mut save =
                widgets::checkbox(ui, &mut prefs.map_tiles, t("Map_ShowTiles")).changed();
            ui.label(
                RichText::new(t("Map_NetworkHint"))
                    .size(12.0)
                    .color(p.muted),
            );
            if !geographic {
                ui.label(
                    RichText::new(t("Map_NotGeographic"))
                        .size(12.0)
                        .color(p.muted),
                );
            }
            let mut edited = false;
            egui::Grid::new("map_settings_grid")
                .num_columns(2)
                .show(ui, |ui| {
                    for (key, value) in [
                        ("Map_TileUrl", &mut prefs.map_tile_url),
                        ("Map_Attribution", &mut prefs.map_attribution),
                    ] {
                        ui.label(t(key));
                        let r = ui.add(egui::TextEdit::singleline(value).desired_width(420.0));
                        edited |= r.changed();
                        save |= r.lost_focus();
                        ui.end_row();
                    }
                });
            if edited || save {
                // Typing changes the in-memory copy; the file is written once the field is left.
                let mut stored = crate::workbench::prefs::get();
                stored.map_tiles = prefs.map_tiles;
                stored.map_tile_url = prefs.map_tile_url.clone();
                stored.map_attribution = prefs.map_attribution.clone();
            }
            if save {
                crate::workbench::prefs::save();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_pretty_printed_only_for_objects_and_arrays() {
        assert!(pretty_json(&Value::Text("{\"a\":1}".into())).is_some_and(|s| s.contains("\n")));
        assert!(pretty_json(&Value::Text("42".into())).is_none());
        assert!(pretty_json(&Value::Text("{broken".into())).is_none());
    }

    #[test]
    fn reads_xml_and_wkt() {
        assert_eq!(
            pretty_xml("<a><b>x</b></a>").unwrap(),
            "<a>\n  <b>\n    x\n  </b>\n</a>"
        );
        assert_eq!(parse_wkt("POINT (1 2)").unwrap(), vec![vec![(1.0, 2.0)]]);
        assert_eq!(
            parse_wkt("SRID=4326;POLYGON((0 0, 1 0, 1 1, 0 0))").unwrap()[0].len(),
            4
        );
        assert!(parse_wkt("hello").is_none());
    }

    #[test]
    fn hex_dump_shows_offsets_and_text() {
        let dump = hex_dump(b"AB\x00");
        assert!(dump.starts_with("00000000  41 42 00"));
        assert!(dump.trim_end().ends_with("AB."));
    }
}
