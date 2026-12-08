//! An optional slippy-map background for the geometry viewer (OpenStreetMap-style XYZ tiles).
//!
//! Off by default: nothing goes on the network until the user turns it on in the viewer's map
//! settings (kept in `workbench.json`). Tiles are fetched on short-lived threads through one
//! shared HTTP agent (connections are reused), decoded with the bounded image decoder, and kept
//! in a least-recently-used cache of [`MAX_TILES`] textures; a tile that failed is tried again
//! after [`RETRY_AFTER`]. The attribution the tile server asks for is always drawn over the map.

use egui::{Pos2, Rect, TextureHandle, Ui};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub const DEFAULT_TILE_URL: &str = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";
pub const DEFAULT_ATTRIBUTION: &str = "© OpenStreetMap contributors";
const TILE: f64 = 256.0;
const MAX_IN_FLIGHT: usize = 6;

/// The most tile textures kept (each about 256 KiB of GPU memory).
pub const MAX_TILES: usize = 256;
/// How long a failed tile stays blank before it is fetched again.
pub const RETRY_AFTER: Duration = Duration::from_secs(30);

enum Slot {
    Loading,
    Decoded(egui::ColorImage),
    Ready(TextureHandle),
    Failed(Instant),
}

/// One tile: the hash of the URL template, then zoom, x and y. The URL itself is written only
/// when the tile is fetched, never for every tile on every frame.
type TileKey = (u64, u32, u32, u32);

/// **Proxy** (GoF): a bounded, least-recently-used cache in front of the tile server.
#[derive(Default)]
struct TileCache {
    tiles: HashMap<TileKey, (Slot, u64)>,
    /// Bumped on every use; an entry's stamp says when it was last used.
    clock: u64,
}

impl TileCache {
    fn loading(&self) -> usize {
        self.tiles
            .values()
            .filter(|(s, _)| matches!(s, Slot::Loading))
            .count()
    }

    /// Stores a slot, dropping the least recently used tiles (never one still loading) beyond
    /// [`MAX_TILES`].
    fn put(&mut self, key: TileKey, slot: Slot) {
        self.clock += 1;
        self.tiles.insert(key, (slot, self.clock));
        while self.tiles.len() > MAX_TILES {
            let oldest = self
                .tiles
                .iter()
                .filter(|(_, (s, _))| !matches!(s, Slot::Loading))
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| *key);
            match oldest {
                Some(key) => {
                    self.tiles.remove(&key);
                }
                None => break,
            }
        }
    }
}

fn cache() -> &'static Mutex<TileCache> {
    static CACHE: OnceLock<Mutex<TileCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(TileCache::default()))
}

/// The one HTTP agent every tile fetch shares.
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .into()
    })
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
        let template_id = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            template.hash(&mut h);
            h.finish()
        };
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
                let key = (template_id, self.zoom, wx, ty as u32);
                if let Some(texture) = tile(ui.ctx(), template, key) {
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

/// The tile's texture once fetched; starts the fetch the first time (and again once a failure
/// has expired).
fn tile(ctx: &egui::Context, template: &str, key: TileKey) -> Option<TextureHandle> {
    let mut tiles = cache().lock();
    tiles.clock += 1;
    let now = tiles.clock;
    match tiles.tiles.get_mut(&key) {
        Some((Slot::Ready(t), used)) => {
            *used = now;
            return Some(t.clone());
        }
        Some((slot @ Slot::Decoded(_), used)) => {
            *used = now;
            let Slot::Decoded(image) = std::mem::replace(slot, Slot::Loading) else {
                return None;
            };
            let (_, z, x, y) = key;
            let texture =
                ctx.load_texture(format!("map_tile:{z}/{x}/{y}"), image, Default::default());
            *slot = Slot::Ready(texture.clone());
            return Some(texture);
        }
        Some((Slot::Failed(at), _)) if at.elapsed() >= RETRY_AFTER => {}
        Some(_) => return None,
        None => {}
    }
    if tiles.loading() >= MAX_IN_FLIGHT {
        ctx.request_repaint_after(Duration::from_millis(200));
        return None;
    }
    tiles.put(key, Slot::Loading);
    let url = tile_url(template, key.1, key.2, key.3);
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let slot = fetch(&url)
            .map(Slot::Decoded)
            .unwrap_or_else(|| Slot::Failed(Instant::now()));
        cache().lock().put(key, slot);
        ctx.request_repaint();
    });
    None
}

/// The host of a tile URL, the only part of it written to the log: user templates often carry
/// an API key in the path or the query.
fn tile_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // Credentials written before the host (`user:key@host`) are left out too.
    host.rsplit('@').next().unwrap_or(host)
}

fn fetch(url: &str) -> Option<egui::ColorImage> {
    let mut response = agent()
        .get(url)
        .header("User-Agent", concat!("GoGoSql/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| tracing::debug!("map tile from {}: {e}", tile_host(url)))
        .ok()?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_vec()
        .ok()?;
    super::file_io::decode_image(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_host_of_a_tile_url_is_logged() {
        assert_eq!(
            tile_host("https://k:secret@tiles.example.com/1/2/3.png?apikey=abc"),
            "tiles.example.com"
        );
        assert_eq!(
            tile_host("tiles.example.com/1/2/3.png"),
            "tiles.example.com"
        );
    }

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

    #[test]
    fn cache_is_bounded_and_keeps_recent_and_loading_tiles() {
        let mut cache = TileCache::default();
        let loading = (1, 0, 0, 0);
        cache.put(loading, Slot::Loading);
        let key = |i: usize| (0, 5, i as u32, 0);
        for i in 0..MAX_TILES + 10 {
            cache.put(key(i), Slot::Failed(Instant::now()));
        }
        assert_eq!(cache.tiles.len(), MAX_TILES);
        assert!(cache.tiles.contains_key(&loading));
        assert!(cache.tiles.contains_key(&key(MAX_TILES + 9)));
        assert!(!cache.tiles.contains_key(&key(0)));
    }
}
