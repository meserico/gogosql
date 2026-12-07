//! An optional slippy-map background for the geometry viewer (OpenStreetMap-style XYZ tiles).
//!
//! Off by default: nothing goes on the network until the user turns it on in the viewer's map
//! settings (kept in `workbench.json`). Tiles are fetched on short-lived threads, decoded with
//! the PNG/JPEG decoders the image crate is built with, and cached for the process; the
//! attribution the tile server asks for is always drawn over the map.

use egui::{Pos2, Rect, TextureHandle, Ui};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

pub const DEFAULT_TILE_URL: &str = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";
pub const DEFAULT_ATTRIBUTION: &str = "© OpenStreetMap contributors";
const TILE: f64 = 256.0;
const MAX_IN_FLIGHT: usize = 6;

enum Slot {
    Loading,
    Decoded(egui::ColorImage),
    Ready(TextureHandle),
    Failed,
}

fn cache() -> &'static Mutex<HashMap<String, Slot>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Slot>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether every coordinate can be longitude / latitude (WGS 84) within Web Mercator's range.
pub fn looks_geographic(parts: &[Vec<(f64, f64)>]) -> bool {
    parts
        .iter()
        .flatten()
        .all(|(x, y)| (-180.0..=180.0).contains(x) && (-85.05..=85.05).contains(y))
}

/// Longitude / latitude as Web Mercator in 0..1 (x east, y south).
pub fn mercator((lon, lat): (f64, f64)) -> (f64, f64) {
    let x = (lon + 180.0) / 360.0;
    let r = lat.to_radians();
    let y = (1.0 - (r.tan() + 1.0 / r.cos()).ln() / std::f64::consts::PI) / 2.0;
    (x, y)
}

/// The URL of one tile from a `{z}/{x}/{y}` template.
pub fn tile_url(template: &str, z: u32, x: u32, y: u32) -> String {
    template
        .replace("{z}", &z.to_string())
        .replace("{x}", &x.to_string())
        .replace("{y}", &y.to_string())
        .replace("{s}", ["a", "b", "c"][((x + y) % 3) as usize])
}

/// The projection of a map view: normalized Mercator to screen.
pub struct MapView {
    pub zoom: u32,
    center: (f64, f64),
    rect: Rect,
}

impl MapView {
    /// The view that fits the coordinates (already in Mercator 0..1) in `rect`.
    pub fn fit(points: &[(f64, f64)], rect: Rect) -> Self {
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (x, y) in points {
            x0 = x0.min(*x);
            y0 = y0.min(*y);
            x1 = x1.max(*x);
            y1 = y1.max(*y);
        }
        let span = (x1 - x0).max(y1 - y0).max(1e-9);
        let room = (rect.width().min(rect.height()) as f64 - 40.0).max(32.0);
        let zoom = (room / (TILE * span)).log2().floor().clamp(0.0, 18.0) as u32;
        Self {
            zoom,
            center: ((x0 + x1) / 2.0, (y0 + y1) / 2.0),
            rect,
        }
    }

    fn scale(&self) -> f64 {
        TILE * f64::from(1u32 << self.zoom)
    }

    pub fn to_screen(&self, (x, y): (f64, f64)) -> Pos2 {
        let c = self.rect.center();
        egui::pos2(
            c.x + ((x - self.center.0) * self.scale()) as f32,
            c.y + ((y - self.center.1) * self.scale()) as f32,
        )
    }

    /// Paints the tiles under the view (those not yet fetched are requested).
    pub fn paint_tiles(&self, ui: &Ui, template: &str) {
        let painter = ui.painter_at(self.rect);
        let n = 1i64 << self.zoom;
        let s = self.scale();
        let left = self.center.0 * s - f64::from(self.rect.width()) / 2.0;
        let top = self.center.1 * s - f64::from(self.rect.height()) / 2.0;
        let (tx0, ty0) = ((left / TILE).floor() as i64, (top / TILE).floor() as i64);
        let tx1 = ((left + f64::from(self.rect.width())) / TILE).floor() as i64;
        let ty1 = ((top + f64::from(self.rect.height())) / TILE).floor() as i64;
        for ty in ty0.max(0)..=ty1.min(n - 1) {
            for tx in tx0..=tx1 {
                let wx = tx.rem_euclid(n) as u32;
                let min = self.to_screen((tx as f64 / n as f64, ty as f64 / n as f64));
                let rect = Rect::from_min_size(min, egui::vec2(TILE as f32, TILE as f32));
                if let Some(texture) = tile(ui.ctx(), &tile_url(template, self.zoom, wx, ty as u32))
                {
                    painter.image(
                        texture.id(),
                        rect,
                        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        crate::theme::TEXTURE_TINT,
                    );
                }
            }
        }
    }
}

/// The tile's texture once fetched; starts the fetch the first time.
fn tile(ctx: &egui::Context, url: &str) -> Option<TextureHandle> {
    let mut map = cache().lock();
    match map.get_mut(url) {
        Some(Slot::Ready(t)) => return Some(t.clone()),
        Some(slot @ Slot::Decoded(_)) => {
            let Slot::Decoded(image) = std::mem::replace(slot, Slot::Failed) else {
                unreachable!()
            };
            let texture = ctx.load_texture(format!("map_tile:{url}"), image, Default::default());
            *slot = Slot::Ready(texture.clone());
            return Some(texture);
        }
        Some(_) => return None,
        None => {}
    }
    if map.values().filter(|s| matches!(s, Slot::Loading)).count() >= MAX_IN_FLIGHT {
        ctx.request_repaint_after(Duration::from_millis(200));
        return None;
    }
    map.insert(url.to_string(), Slot::Loading);
    let url = url.to_string();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let slot = fetch(&url).map(Slot::Decoded).unwrap_or(Slot::Failed);
        cache().lock().insert(url, slot);
        ctx.request_repaint();
    });
    None
}

fn fetch(url: &str) -> Option<egui::ColorImage> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into();
    let mut response = agent
        .get(url)
        .header("User-Agent", concat!("GoGoSql/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| tracing::debug!("map tile {url}: {e}"))
        .ok()?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_vec()
        .ok()?;
    let img = image::load_from_memory(&bytes).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mercator_and_urls() {
        let (x, y) = mercator((0.0, 0.0));
        assert!((x - 0.5).abs() < 1e-9 && (y - 0.5).abs() < 1e-9);
        assert_eq!(
            tile_url(DEFAULT_TILE_URL, 3, 4, 5),
            "https://tile.openstreetmap.org/3/4/5.png"
        );
        assert!(looks_geographic(&[vec![(12.5, 41.9)]]));
        assert!(!looks_geographic(&[vec![(500000.0, 4600000.0)]]));
    }
}
