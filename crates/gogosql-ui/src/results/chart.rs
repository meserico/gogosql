//! Charts from a result: lines, bars (grouped or
//! stacked), areas, pie and scatter, with the X column and the series chosen by the user, zoom
//! and pan on the X axis, and export to SVG (rendered here) or PNG (a screenshot of the chart's
//! own pixels).
//!
//! **Builder** + **Strategy** (GoF): the chart is first laid out into a [`Scene`] of plain shapes
//! in its own coordinates; one renderer paints the scene with egui, another writes it as SVG, so
//! the file and the screen can never disagree.

use super::aggregates::number;
use super::copy::display;
use super::text_formats::xml_escape;
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::theme::Palette;
use egui::{Color32, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};
use gogosql_abstractions::{ResultColumn, Value};
use gogosql_sql::directives::{ChartDirective, ChartKind};

/// The categorical palette, from the theme (accent blue first).
pub const SERIES: [Color32; 8] = crate::theme::CHART_SERIES;

/// One shape of a laid-out chart, in chart coordinates (origin top-left).
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Line {
        points: Vec<Pos2>,
        color: Color32,
        width: f32,
    },
    Rect {
        rect: Rect,
        color: Color32,
    },
    Polygon {
        points: Vec<Pos2>,
        color: Color32,
    },
    Circle {
        center: Pos2,
        radius: f32,
        color: Color32,
    },
    Text {
        pos: Pos2,
        text: String,
        color: Color32,
        size: f32,
        /// -1 right-aligned, 0 centred, 1 left-aligned.
        align: i8,
    },
}

/// A laid-out chart.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Scene {
    pub size: Vec2,
    pub shapes: Vec<Shape>,
}

/// What a chart shows.
pub struct ChartState {
    pub kind: ChartKind,
    pub x: Option<usize>,
    pub ys: Vec<usize>,
    pub stacked: bool,
    /// The visible part of the X range, as fractions.
    pub zoom: (f64, f64),
    pending_png: Option<crate::file_dialogs::PendingDialog>,
    pending_svg: Option<crate::file_dialogs::PendingDialog>,
    /// The chart's pixels cut from the screenshot, with the path they go to: the screenshot
    /// callback fills it and the next frame hands it to the file facade.
    png_pixels: std::sync::Arc<parking_lot::Mutex<Option<PngCapture>>>,
    last_rect: Option<Rect>,
    pub message: Option<String>,
    /// The rows charted, projected once per version of the data (see [`show_projected`]).
    data: Option<ChartData>,
    /// The last layout and what it was made from: laid out again only when one of them changes.
    scene: Option<(SceneKey, Scene)>,
    /// The last layout turned into egui shapes, with the origin and scale they were made for:
    /// the marks tessellated once into one shared mesh, the text kept as laid out (its galleys
    /// shared). A frame adds the mesh by reference, it never copies or rebuilds the marks.
    painted: Option<(Pos2, f32, Painted)>,
    /// The SVG or PNG export being written, as a background task (see [`super::file_io`]).
    write: Option<crate::tasks::Pending<std::path::PathBuf>>,
}

/// The chart's pixels from a window screenshot, unpremultiplied RGBA, and where they go.
struct PngCapture {
    path: std::path::PathBuf,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

/// Rows projected for the chart, with the version of the data they came from. Only the
/// charted columns are copied: each row holds the cells of `needed`, in that order.
struct ChartData {
    version: u64,
    needed: Vec<usize>,
    columns: Vec<ResultColumn>,
    /// The columns at `needed`, for the legend.
    charted: Vec<ResultColumn>,
    rows: Vec<Vec<Value>>,
}

/// What a layout reads of the chart's choices: column indexes into the rows it is given.
#[derive(Debug, Clone, PartialEq)]
pub struct Axes {
    pub kind: ChartKind,
    pub x: Option<usize>,
    pub ys: Vec<usize>,
    pub stacked: bool,
    pub zoom: (f64, f64),
}

/// The most points, bars or line vertices a cartesian chart draws per pixel of plot width:
/// above that, rows are bucketed (each bucket keeps its lowest and highest value).
const SAMPLES_PER_PIXEL: f32 = 2.0;
/// The most points a scatter draws; more rows are sampled evenly.
const MAX_SCATTER_POINTS: usize = 5_000;
/// The most slices a pie draws; the smallest rows beyond are grouped into one slice.
const MAX_PIE_SLICES: usize = 60;

/// Everything a layout depends on besides the rows.
#[derive(Debug, Clone, PartialEq)]
struct SceneKey {
    kind: ChartKind,
    x: Option<usize>,
    ys: Vec<usize>,
    stacked: bool,
    zoom: (f64, f64),
    size: Vec2,
    colors: [Color32; 3],
    rows: usize,
}

/// How many rows the first guess of a chart's axes reads.
pub const GUESS_ROWS: usize = 20;

impl ChartState {
    /// Writes the current scene as SVG through the file facade (a Task center task).
    fn write_svg(&mut self, app: &AppState, path: std::path::PathBuf, surface: Color32) {
        if let Some((_, scene)) = &self.scene {
            let svg = to_svg(scene, surface);
            self.write = Some(super::file_io::spawn_write_with(app, path, move || {
                Ok(svg.into_bytes())
            }));
        }
    }

    /// Hands captured PNG pixels to the file facade (encoding is the build step), and shows
    /// the outcome of a finished write.
    fn poll_exports(&mut self, app: &AppState) {
        if let Some(c) = self.png_pixels.lock().take() {
            self.write = Some(super::file_io::spawn_write_with(app, c.path, move || {
                super::file_io::encode_png(c.width, c.height, c.rgba)
            }));
        }
        if let Some(written) = crate::tasks::take_finished(&mut self.write) {
            self.message = Some(match written {
                Ok(path) => crate::i18n::tf("Chart_Saved", &[&path.display()]),
                Err(e) => super::file_io::error_text(&e),
            });
        }
    }

    /// A first guess from the columns: X is the first non-numeric column, the series every
    /// numeric one.
    pub fn guess(columns: &[ResultColumn], rows: &[Vec<Value>]) -> Self {
        let numeric = |c: usize| {
            columns[c].kind.is_numeric()
                || rows
                    .iter()
                    .take(GUESS_ROWS)
                    .filter_map(|r| r.get(c))
                    .filter(|v| !v.is_null())
                    .all(|v| number(v).is_some())
                    && rows
                        .iter()
                        .take(GUESS_ROWS)
                        .any(|r| r.get(c).is_some_and(|v| !v.is_null()))
        };
        let x = (0..columns.len()).find(|c| !numeric(*c)).or(Some(0));
        let ys: Vec<usize> = (0..columns.len())
            .filter(|c| Some(*c) != x && numeric(*c))
            .take(4)
            .collect();
        Self {
            kind: ChartKind::Bar,
            x,
            ys,
            stacked: false,
            zoom: (0.0, 1.0),
            pending_png: None,
            pending_svg: None,
            png_pixels: Default::default(),
            last_rect: None,
            message: None,
            data: None,
            scene: None,
            painted: None,
            write: None,
        }
    }

    /// From a `-- chart:` directive, columns matched by name.
    pub fn from_directive(
        directive: &ChartDirective,
        columns: &[ResultColumn],
        rows: &[Vec<Value>],
    ) -> Self {
        let mut state = Self::guess(columns, rows);
        let find = |name: &str| {
            columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(name))
        };
        state.kind = directive.kind;
        state.stacked = directive.stacked;
        if let Some(x) = directive.x.as_deref().and_then(find) {
            state.x = Some(x);
        }
        let ys: Vec<usize> = directive.y.iter().filter_map(|y| find(y)).collect();
        if !ys.is_empty() {
            state.ys = ys;
        }
        state
    }

    /// The rows changed: the next frame lays the chart out again.
    pub fn invalidate(&mut self) {
        self.scene = None;
        self.painted = None;
    }

    /// The choices a layout reads, as indexes into the result's columns.
    pub fn axes(&self) -> Axes {
        Axes {
            kind: self.kind,
            x: self.x,
            ys: self.ys.clone(),
            stacked: self.stacked,
            zoom: self.zoom,
        }
    }

    /// The columns a chart of `columns` reads: X first, then the series.
    fn needed(&self, columns: usize) -> Vec<usize> {
        self.x
            .into_iter()
            .chain(self.ys.iter().copied())
            .filter(|c| *c < columns)
            .collect()
    }

    /// The axes over rows projected to `needed` (X at 0 when there is one, then the series).
    fn narrow_axes(&self, needed: &[usize]) -> Axes {
        let at = |c: usize| needed.iter().position(|n| *n == c);
        Axes {
            kind: self.kind,
            x: self.x.and_then(at),
            ys: self.ys.iter().filter_map(|y| at(*y)).collect(),
            stacked: self.stacked,
            zoom: self.zoom,
        }
    }

    /// The chart laid out for `size` over full rows (indexed by column ordinal), from the
    /// cache when nothing it depends on changed.
    pub fn scene(
        &mut self,
        columns: &[ResultColumn],
        rows: &[Vec<Value>],
        size: Vec2,
        colors: [Color32; 3],
    ) -> &Scene {
        let axes = self.axes();
        self.scene_for(&axes, columns, rows, size, colors)
    }

    fn scene_for(
        &mut self,
        axes: &Axes,
        columns: &[ResultColumn],
        rows: &[Vec<Value>],
        size: Vec2,
        colors: [Color32; 3],
    ) -> &Scene {
        let key = SceneKey {
            kind: self.kind,
            x: self.x,
            ys: self.ys.clone(),
            stacked: self.stacked,
            zoom: self.zoom,
            size,
            colors,
            rows: rows.len(),
        };
        if self.scene.as_ref().is_none_or(|(k, _)| *k != key) {
            let scene = layout(axes, columns, rows, size, colors[0], colors[1], colors[2]);
            self.scene = Some((key, scene));
            self.painted = None;
        }
        static EMPTY: Scene = Scene {
            size: Vec2::ZERO,
            shapes: Vec::new(),
        };
        self.scene.as_ref().map_or(&EMPTY, |(_, scene)| scene)
    }

    pub fn directive(&self, columns: &[ResultColumn]) -> ChartDirective {
        ChartDirective {
            kind: self.kind,
            x: self.x.and_then(|x| columns.get(x)).map(|c| c.name.clone()),
            y: self
                .ys
                .iter()
                .filter_map(|y| columns.get(*y))
                .map(|c| c.name.clone())
                .collect(),
            stacked: self.stacked,
        }
    }
}

/// The most Y-axis gridlines a chart draws.
const MAX_TICKS: usize = 50;

fn nice_step(range: f64, ticks: usize) -> f64 {
    let raw = range / ticks.max(1) as f64;
    if raw <= 0.0 || !raw.is_finite() {
        return 1.0;
    }
    let magnitude = 10f64.powf(raw.log10().floor());
    let residual = raw / magnitude;
    let nice = if residual > 5.0 {
        10.0
    } else if residual > 2.0 {
        5.0
    } else if residual > 1.0 {
        2.0
    } else {
        1.0
    };
    nice * magnitude
}

fn short_number(v: f64) -> String {
    let a = v.abs();
    if a >= 1e9 {
        format!("{:.1}G", v / 1e9)
    } else if a >= 1e6 {
        format!("{:.1}M", v / 1e6)
    } else if a >= 1e4 {
        format!("{:.1}k", v / 1e3)
    } else if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.2}")
    }
}

/// Lays a chart out in a `size` box.
///
/// Bounded whatever the rows: a cartesian chart keeps at most about two samples per pixel of
/// the zoomed window (each bucket's lowest and highest row of the first series), a scatter
/// [`MAX_SCATTER_POINTS`], a pie [`MAX_PIE_SLICES`]; the chart then says how many rows it shows.
pub fn layout(
    state: &Axes,
    columns: &[ResultColumn],
    rows: &[Vec<Value>],
    size: Vec2,
    foreground: Color32,
    muted: Color32,
    grid: Color32,
) -> Scene {
    let mut scene = Scene {
        size,
        shapes: Vec::new(),
    };
    let label_of = |r: &Vec<Value>| match state.x.and_then(|x| r.get(x)) {
        Some(Value::Null) | None => "NULL".to_string(),
        Some(v) => display(v),
    };
    let n = rows.len();
    if n == 0 || state.ys.is_empty() {
        scene.shapes.push(Shape::Text {
            pos: Pos2::new(size.x / 2.0, size.y / 2.0),
            text: t("Chart_NoData").to_string(),
            color: muted,
            size: 13.0,
            align: 0,
        });
        return scene;
    }
    let first = ((state.zoom.0 * n as f64).floor() as usize).min(n - 1);
    let last = ((state.zoom.1 * n as f64).ceil() as usize).clamp(first + 1, n);
    let rows = &rows[first..last];
    // Only finite numbers are charted: an infinity (PostgreSQL 'Infinity', a decimal past the
    // f64 range) or NaN would make the axis range infinite; such a cell counts as empty.
    let value = |r: &Vec<Value>, c: usize| {
        r.get(c)
            .and_then(number)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
    };

    // Legend on top.
    let legend_h = 22.0;
    let mut lx = 8.0;
    for (i, y) in state.ys.iter().enumerate() {
        let color = SERIES[i % SERIES.len()];
        scene.shapes.push(Shape::Rect {
            rect: Rect::from_min_size(Pos2::new(lx, 6.0), Vec2::splat(10.0)),
            color,
        });
        let name = columns.get(*y).map(|c| c.name.clone()).unwrap_or_default();
        scene.shapes.push(Shape::Text {
            pos: Pos2::new(lx + 14.0, 11.0),
            text: name.clone(),
            color: foreground,
            size: 12.0,
            align: 1,
        });
        lx += 28.0 + name.chars().count() as f32 * 7.0;
    }

    if state.kind == ChartKind::Pie {
        let y = state.ys[0];
        let total: f64 = rows.iter().map(|r| value(r, y).max(0.0)).sum();
        let center = Pos2::new(size.x * 0.4, legend_h + (size.y - legend_h) / 2.0);
        let radius = ((size.y - legend_h) / 2.0 - 16.0)
            .min(size.x * 0.3)
            .max(10.0);
        // The largest slices are drawn; the rest are grouped into one "Other" slice.
        let mut kept: Vec<usize> = (0..rows.len()).collect();
        let mut other = 0.0;
        if rows.len() > MAX_PIE_SLICES {
            kept.select_nth_unstable_by(MAX_PIE_SLICES - 2, |a, b| {
                value(&rows[*b], y).total_cmp(&value(&rows[*a], y))
            });
            other = kept[MAX_PIE_SLICES - 1..]
                .iter()
                .map(|i| value(&rows[*i], y).max(0.0))
                .sum();
            kept.truncate(MAX_PIE_SLICES - 1);
            kept.sort_unstable();
        }
        let grouped = rows.len() - kept.len();
        let other_label = t("Chart_Other");
        let slices = kept
            .iter()
            .map(|i| (label_of(&rows[*i]), value(&rows[*i], y).max(0.0)))
            .chain((grouped > 0).then(|| (other_label.to_string(), other)));
        let mut angle = -std::f64::consts::FRAC_PI_2;
        for (i, (label, v)) in slices.enumerate() {
            if total <= 0.0 || v <= 0.0 {
                continue;
            }
            let sweep = v / total * std::f64::consts::TAU;
            let steps = ((sweep * 30.0) as usize).max(2);
            let mut points = vec![center];
            for s in 0..=steps {
                let a = angle + sweep * s as f64 / steps as f64;
                points.push(center + Vec2::new(a.cos() as f32, a.sin() as f32) * radius);
            }
            let color = SERIES[i % SERIES.len()];
            scene.shapes.push(Shape::Polygon { points, color });
            // Slice labels in a list on the right.
            let ly = legend_h + 8.0 + i as f32 * 16.0;
            if ly < size.y - 8.0 {
                scene.shapes.push(Shape::Rect {
                    rect: Rect::from_min_size(
                        Pos2::new(size.x * 0.75, ly - 5.0),
                        Vec2::splat(10.0),
                    ),
                    color,
                });
                scene.shapes.push(Shape::Text {
                    pos: Pos2::new(size.x * 0.75 + 14.0, ly),
                    text: format!("{label}  {:.1}%", v / total * 100.0),
                    color: foreground,
                    size: 11.5,
                    align: 1,
                });
            }
            angle += sweep;
        }
        if grouped > 0 {
            notice(&mut scene, tf("Chart_PieGrouped", &[&grouped]), muted);
        }
        return scene;
    }

    // Cartesian charts.
    let plot = Rect::from_min_max(
        Pos2::new(56.0, legend_h + 10.0),
        Pos2::new(size.x - 12.0, size.y - 40.0),
    );
    if plot.width() < 20.0 || plot.height() < 20.0 {
        return scene;
    }
    let scatter = state.kind == ChartKind::Scatter;
    let numeric_x: Option<Vec<f64>> = state.x.and_then(|x| {
        let xs: Option<Vec<f64>> = rows
            .iter()
            .map(|r| r.get(x).and_then(number).filter(|v| v.is_finite()))
            .collect();
        xs.filter(|_| scatter || matches!(state.kind, ChartKind::Line | ChartKind::Area))
    });
    let stacked = state.stacked && matches!(state.kind, ChartKind::Bar | ChartKind::Area);
    let (mut lo, mut hi) = (0.0f64, 0.0f64);
    for r in rows {
        let mut acc_pos = 0.0;
        let mut acc_neg = 0.0;
        for y in &state.ys {
            let v = value(r, *y);
            if stacked {
                if v >= 0.0 {
                    acc_pos += v;
                } else {
                    acc_neg += v;
                }
                hi = hi.max(acc_pos);
                lo = lo.min(acc_neg);
            } else {
                hi = hi.max(v);
                lo = lo.min(v);
            }
        }
    }
    if scatter {
        // A scatter needs no zero baseline.
        let vals: Vec<f64> = rows
            .iter()
            .flat_map(|r| state.ys.iter().map(|y| value(r, *y)))
            .collect();
        lo = vals.iter().cloned().fold(f64::INFINITY, f64::min);
        hi = vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    }
    if (hi - lo).abs() < f64::EPSILON {
        hi += 1.0;
        lo -= if lo == 0.0 { 0.0 } else { 1.0 };
    }
    let step = nice_step(hi - lo, 5);
    let lo = (lo / step).floor() * step;
    let hi = (hi / step).ceil() * step;
    let to_y = |v: f64| plot.bottom() - ((v - lo) / (hi - lo)) as f32 * plot.height();
    // Gridlines and Y labels, generated by index: adding `step` again and again stops moving
    // the value once the step is below its precision (values near 1e18), and the count is
    // bounded whatever the range.
    let ticks = ((hi - lo) / step).round();
    let ticks = if ticks.is_finite() {
        (ticks as usize).min(MAX_TICKS)
    } else {
        MAX_TICKS
    };
    for i in 0..=ticks {
        let tick = lo + i as f64 * step;
        let y = to_y(tick);
        scene.shapes.push(Shape::Line {
            points: vec![Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
            color: grid,
            width: 1.0,
        });
        scene.shapes.push(Shape::Text {
            pos: Pos2::new(plot.left() - 6.0, y),
            text: short_number(tick),
            color: muted,
            size: 11.0,
            align: -1,
        });
    }
    let (x_lo, x_hi) = match &numeric_x {
        Some(xs) => {
            let a = xs.iter().cloned().fold(f64::INFINITY, f64::min);
            let b = xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
            if (b - a).abs() < f64::EPSILON {
                (a - 1.0, b + 1.0)
            } else {
                (a, b)
            }
        }
        None => (0.0, rows.len() as f64),
    };
    let slot = plot.width() / rows.len() as f32;
    let to_x = |i: usize| -> f32 {
        match &numeric_x {
            Some(xs) => plot.left() + ((xs[i] - x_lo) / (x_hi - x_lo)) as f32 * plot.width(),
            None => plot.left() + slot * (i as f32 + 0.5),
        }
    };
    // X labels, thinned to fit.
    let every = ((rows.len() as f32 * 70.0 / plot.width()).ceil() as usize).max(1);
    for i in (0..rows.len()).step_by(every) {
        let r = &rows[i];
        let mut text = match &numeric_x {
            Some(xs) => short_number(xs[i]),
            None => label_of(r),
        };
        if text.chars().count() > 14 {
            text = text.chars().take(13).collect::<String>() + "…";
        }
        scene.shapes.push(Shape::Text {
            pos: Pos2::new(to_x(i), plot.bottom() + 12.0),
            text,
            color: muted,
            size: 11.0,
            align: 0,
        });
    }
    scene.shapes.push(Shape::Line {
        points: vec![
            Pos2::new(plot.left(), to_y(0.0f64.clamp(lo, hi))),
            Pos2::new(plot.right(), to_y(0.0f64.clamp(lo, hi))),
        ],
        color: muted,
        width: 1.0,
    });
    // The rows drawn: every row while they fit, else a bounded sample (see `layout`).
    let mut picks = if scatter {
        even_sample(rows.len(), MAX_SCATTER_POINTS)
    } else {
        let buckets = ((plot.width() * SAMPLES_PER_PIXEL / 2.0) as usize).max(8);
        min_max_buckets(rows.len(), buckets, |i| value(&rows[i], state.ys[0]))
    };
    // A line over a numeric X joins its points from left to right, whatever the rows' order.
    if !scatter && let Some(xs) = &numeric_x {
        picks.sort_by(|a, b| xs[*a].total_cmp(&xs[*b]));
    }
    if picks.len() < rows.len() {
        notice(
            &mut scene,
            tf("Chart_Sampled", &[&picks.len(), &rows.len()]),
            muted,
        );
    }
    match state.kind {
        ChartKind::Bar => {
            let groups = if stacked { 1 } else { state.ys.len() };
            let bar_w = (slot * 0.8 / groups as f32).max(1.0);
            for &i in &picks {
                let r = &rows[i];
                let mut base_pos = 0.0;
                let mut base_neg = 0.0;
                for (s, y) in state.ys.iter().enumerate() {
                    let v = value(r, *y);
                    let color = SERIES[s % SERIES.len()];
                    let (from, to) = if stacked {
                        if v >= 0.0 {
                            let f = base_pos;
                            base_pos += v;
                            (f, base_pos)
                        } else {
                            let f = base_neg;
                            base_neg += v;
                            (f, base_neg)
                        }
                    } else {
                        (0.0, v)
                    };
                    let left = to_x(i) - slot * 0.4 + if stacked { 0.0 } else { bar_w * s as f32 };
                    let width = if stacked { slot * 0.8 } else { bar_w };
                    let (a, b) = (to_y(from), to_y(to));
                    scene.shapes.push(Shape::Rect {
                        rect: Rect::from_min_max(
                            Pos2::new(left, a.min(b)),
                            Pos2::new(left + width.max(1.0), a.max(b)),
                        ),
                        color,
                    });
                }
            }
        }
        ChartKind::Line | ChartKind::Area => {
            // Indexed by position in `picks`.
            let mut baseline: Vec<f64> = vec![0.0; picks.len()];
            for (s, y) in state.ys.iter().enumerate() {
                let color = SERIES[s % SERIES.len()];
                let tops: Vec<f64> = picks
                    .iter()
                    .enumerate()
                    .map(|(k, &i)| value(&rows[i], *y) + if stacked { baseline[k] } else { 0.0 })
                    .collect();
                let points: Vec<Pos2> = tops
                    .iter()
                    .zip(&picks)
                    .map(|(v, &i)| Pos2::new(to_x(i), to_y(*v)))
                    .collect();
                if state.kind == ChartKind::Area {
                    let mut poly = points.clone();
                    for (k, &i) in picks.iter().enumerate().rev() {
                        let b = if stacked {
                            baseline[k]
                        } else {
                            0.0f64.clamp(lo, hi)
                        };
                        poly.push(Pos2::new(to_x(i), to_y(b)));
                    }
                    scene.shapes.push(Shape::Polygon {
                        points: poly,
                        color: color.gamma_multiply(0.35),
                    });
                }
                scene.shapes.push(Shape::Line {
                    points,
                    color,
                    width: 2.0,
                });
                if stacked {
                    baseline = tops;
                }
            }
        }
        ChartKind::Scatter => {
            for (s, y) in state.ys.iter().enumerate() {
                let color = SERIES[s % SERIES.len()];
                for &i in &picks {
                    scene.shapes.push(Shape::Circle {
                        center: Pos2::new(to_x(i), to_y(value(&rows[i], *y))),
                        radius: 3.0,
                        color,
                    });
                }
            }
        }
        ChartKind::Pie => {}
    }
    scene
}

/// Says in the chart's bottom-right corner that not every row is drawn.
fn notice(scene: &mut Scene, text: String, color: Color32) {
    scene.shapes.push(Shape::Text {
        pos: Pos2::new(scene.size.x - 12.0, scene.size.y - 10.0),
        text,
        color,
        size: 11.0,
        align: -1,
    });
}

/// At most `max` indexes of `0..n`, evenly spread (every index when they fit).
fn even_sample(n: usize, max: usize) -> Vec<usize> {
    if n <= max {
        return (0..n).collect();
    }
    (0..max).map(|k| k * n / max).collect()
}

/// The indexes of `0..n` to draw when at most `buckets` buckets fit: every index when they fit,
/// else each bucket's lowest and highest `value`, in order, so peaks and dips stay visible.
fn min_max_buckets(n: usize, buckets: usize, value: impl Fn(usize) -> f64) -> Vec<usize> {
    if n <= buckets * 2 {
        return (0..n).collect();
    }
    let mut out = Vec::with_capacity(buckets * 2);
    for b in 0..buckets {
        let (start, end) = (
            b * n / buckets,
            ((b + 1) * n / buckets).max(b * n / buckets + 1),
        );
        let (mut lo, mut hi) = (start, start);
        for i in start..end.min(n) {
            let v = value(i);
            if v < value(lo) {
                lo = i;
            }
            if v > value(hi) {
                hi = i;
            }
        }
        out.push(lo.min(hi));
        if lo != hi {
            out.push(lo.max(hi));
        }
    }
    out
}

/// Paints a scene at `origin`.
pub fn paint(painter: &egui::Painter, origin: Pos2, scene: &Scene) {
    painter.extend(egui_shapes(painter, origin, scene));
}

/// A scene as egui shapes at `origin`, text laid out: built once per layout by the chart view.
/// A scene ready to paint: the marks as one mesh, the text shapes apart.
struct Painted {
    mesh: std::sync::Arc<egui::Mesh>,
    text: Vec<egui::Shape>,
}

impl Painted {
    fn new(shapes: Vec<egui::Shape>, ppp: f32, options: egui::epaint::TessellationOptions) -> Self {
        let mut tessellator = egui::epaint::Tessellator::new(ppp, options, [1, 1], Vec::new());
        let mut mesh = egui::Mesh::default();
        let mut text = Vec::new();
        for shape in shapes {
            if matches!(shape, egui::Shape::Text(_)) {
                text.push(shape);
            } else {
                tessellator.tessellate_shape(shape, &mut mesh);
            }
        }
        Self {
            mesh: std::sync::Arc::new(mesh),
            text,
        }
    }
}

fn egui_shapes(painter: &egui::Painter, origin: Pos2, scene: &Scene) -> Vec<egui::Shape> {
    let at = |p: Pos2| origin + p.to_vec2();
    let mut out = Vec::with_capacity(scene.shapes.len());
    for shape in &scene.shapes {
        match shape {
            Shape::Line {
                points,
                color,
                width,
            } => {
                out.push(egui::Shape::line(
                    points.iter().map(|p| at(*p)).collect(),
                    Stroke::new(*width, *color),
                ));
            }
            Shape::Rect { rect, color } => {
                out.push(egui::Shape::rect_filled(
                    rect.translate(origin.to_vec2()),
                    1.0,
                    *color,
                ));
            }
            Shape::Polygon { points, color } => {
                // Areas are not convex: drawn as thin vertical strips would be heavy, so the
                // polygon goes to egui's path tessellator, which fills non-convex shapes well
                // enough for monotonic X.
                let pts: Vec<Pos2> = points.iter().map(|p| at(*p)).collect();
                out.push(egui::Shape::Path(egui::epaint::PathShape {
                    points: pts,
                    closed: true,
                    fill: *color,
                    stroke: egui::epaint::PathStroke::NONE,
                }));
            }
            Shape::Circle {
                center,
                radius,
                color,
            } => {
                out.push(egui::Shape::circle_filled(at(*center), *radius, *color));
            }
            Shape::Text {
                pos,
                text,
                color,
                size,
                align,
            } => {
                let anchor = match align {
                    -1 => egui::Align2::RIGHT_CENTER,
                    0 => egui::Align2::CENTER_CENTER,
                    _ => egui::Align2::LEFT_CENTER,
                };
                let galley =
                    painter.layout_no_wrap(text.clone(), egui::FontId::proportional(*size), *color);
                let rect = anchor.anchor_size(at(*pos), galley.size());
                out.push(egui::Shape::galley(rect.min, galley, *color));
            }
        }
    }
    out
}

fn svg_color(c: Color32) -> String {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("rgba({r},{g},{b},{:.3})", a as f32 / 255.0)
    }
}

/// Writes a scene as an SVG document.
pub fn to_svg(scene: &Scene, background: Color32) -> String {
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\" font-family=\"sans-serif\">\n<rect width=\"100%\" height=\"100%\" fill=\"{bg}\"/>\n",
        w = scene.size.x,
        h = scene.size.y,
        bg = svg_color(background)
    );
    let pts = |points: &[Pos2]| {
        points
            .iter()
            .map(|p| format!("{:.1},{:.1}", p.x, p.y))
            .collect::<Vec<_>>()
            .join(" ")
    };
    for shape in &scene.shapes {
        match shape {
            Shape::Line {
                points,
                color,
                width,
            } => out.push_str(&format!(
                "<polyline points=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{width}\"/>\n",
                pts(points),
                svg_color(*color)
            )),
            Shape::Rect { rect, color } => out.push_str(&format!(
                "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"{}\"/>\n",
                rect.left(),
                rect.top(),
                rect.width(),
                rect.height(),
                svg_color(*color)
            )),
            Shape::Polygon { points, color } => out.push_str(&format!(
                "<polygon points=\"{}\" fill=\"{}\"/>\n",
                pts(points),
                svg_color(*color)
            )),
            Shape::Circle {
                center,
                radius,
                color,
            } => out.push_str(&format!(
                "<circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"{radius}\" fill=\"{}\"/>\n",
                center.x,
                center.y,
                svg_color(*color)
            )),
            Shape::Text {
                pos,
                text,
                color,
                size,
                align,
            } => {
                let anchor = match align {
                    -1 => "end",
                    0 => "middle",
                    _ => "start",
                };
                out.push_str(&format!(
                    "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"{size}\" fill=\"{}\" text-anchor=\"{anchor}\" dominant-baseline=\"middle\">{}</text>\n",
                    pos.x,
                    pos.y,
                    svg_color(*color),
                    xml_escape(text)
                ));
            }
        }
    }
    out.push_str("</svg>\n");
    out
}

/// What the chart view asks of the grid.
pub enum ChartEvent {
    SaveToScript(String),
}

/// Draws the chart over rows projected by `project`, called again only when `version` or the
/// charted columns change, so a large result is not copied on every frame. `project` gets the
/// charted column indexes (`needed`, X first) and returns every column the user may pick plus
/// the rows holding just the `needed` cells, in that order (see [`pick`]).
pub fn show_projected(
    ui: &mut Ui,
    app: &AppState,
    state: &mut ChartState,
    version: u64,
    project: impl FnOnce(&dyn Fn(usize) -> Vec<usize>) -> (Vec<ResultColumn>, Vec<Vec<Value>>),
) -> Option<ChartEvent> {
    let data = match state.data.take() {
        Some(data)
            if data.version == version && data.needed == state.needed(data.columns.len()) =>
        {
            data
        }
        _ => {
            let needed = std::cell::Cell::new(Vec::new());
            let (columns, rows) = project(&|columns| {
                let n = state.needed(columns);
                needed.set(n.clone());
                n
            });
            state.invalidate();
            let needed = needed.take();
            let charted = needed.iter().map(|c| columns[*c].clone()).collect();
            ChartData {
                version,
                needed,
                columns,
                charted,
                rows,
            }
        }
    };
    let event = show(ui, app, state, &data);
    state.data = Some(data);
    event
}

/// The cells of `row` at `needed`, in that order (NULL past its end): a projected chart row.
pub fn pick(row: &[Value], needed: &[usize]) -> Vec<Value> {
    needed
        .iter()
        .map(|c| row.get(*c).cloned().unwrap_or(Value::Null))
        .collect()
}

/// Draws the chart view: its bar of choices and the chart.
fn show(
    ui: &mut Ui,
    app: &AppState,
    state: &mut ChartState,
    data: &ChartData,
) -> Option<ChartEvent> {
    let (columns, rows) = (&data.columns[..], &data.rows[..]);
    let p = Palette::of(ui.ctx());
    let mut event = None;
    crate::widgets::toolbar(ui, |ui| {
        for kind in ChartKind::ALL {
            let key = match kind {
                ChartKind::Bar => "Chart_Bar",
                ChartKind::Line => "Chart_Line",
                ChartKind::Area => "Chart_Area",
                ChartKind::Pie => "Chart_Pie",
                ChartKind::Scatter => "Chart_Scatter",
            };
            ui.selectable_value(&mut state.kind, kind, t(key));
        }
        crate::widgets::toolbar_separator(ui);
        let x_name = state
            .x
            .and_then(|x| columns.get(x))
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let named = egui::ComboBox::from_id_salt("chart_x")
            .selected_text(format!("X: {x_name}"))
            .show_ui(ui, |ui| {
                for (i, c) in columns.iter().enumerate() {
                    ui.selectable_value(&mut state.x, Some(i), &c.name);
                }
            });
        crate::widgets::name_combo(&named.response, t("A11y_XAxis"));
        ui.menu_button(format!("Y ({})", state.ys.len()), |ui| {
            for (i, c) in columns.iter().enumerate() {
                let mut on = state.ys.contains(&i);
                if ui.checkbox(&mut on, &c.name).changed() {
                    if on {
                        state.ys.push(i);
                    } else {
                        state.ys.retain(|y| *y != i);
                    }
                }
            }
        });
        if matches!(state.kind, ChartKind::Bar | ChartKind::Area) {
            ui.checkbox(&mut state.stacked, t("Chart_Stacked"));
        }
        crate::widgets::toolbar_separator(ui);
        if ui.button(t("Chart_ResetZoom")).clicked() {
            state.zoom = (0.0, 1.0);
        }
        if ui
            .button("SVG")
            .on_hover_text(t("Chart_ExportSvg"))
            .clicked()
        {
            state.pending_svg = Some(crate::file_dialogs::save_file(
                ui.ctx(),
                crate::file_dialogs::DialogPurpose::Other("chart-svg".into()),
                t("Chart_ExportSvg").to_string(),
                "chart.svg".into(),
                vec![("SVG".into(), vec!["svg".into()])],
            ));
        }
        if ui
            .button("PNG")
            .on_hover_text(t("Chart_ExportPng"))
            .clicked()
        {
            state.pending_png = Some(crate::file_dialogs::save_file(
                ui.ctx(),
                crate::file_dialogs::DialogPurpose::Other("chart-png".into()),
                t("Chart_ExportPng").to_string(),
                "chart.png".into(),
                vec![("PNG".into(), vec!["png".into()])],
            ));
        }
        if ui
            .button(t("Chart_SaveToScript"))
            .on_hover_text(t("Chart_SaveToScriptTip"))
            .clicked()
        {
            event = Some(ChartEvent::SaveToScript(
                state.directive(columns).to_comment(),
            ));
        }
        if let Some(message) = &state.message {
            ui.label(RichText::new(message).size(12.0).color(p.ink_muted));
        }
    });

    let size = ui.available_size().max(Vec2::new(200.0, 160.0));
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    state.last_rect = Some(rect);
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, p.surface);
    // Laid out over the projected rows: the axes point into `needed`, and so do the columns.
    let axes = state.narrow_axes(&data.needed);
    let colors = [p.ink, p.ink_muted, p.border];
    state.scene_for(&axes, &data.charted, rows, rect.size(), colors);
    let ppp = ui.ctx().pixels_per_point();
    if state
        .painted
        .as_ref()
        .is_none_or(|(origin, scale, _)| *origin != rect.min || *scale != ppp)
        && let Some((_, scene)) = &state.scene
    {
        let options = ui.ctx().tessellation_options(|o| *o);
        let shapes = egui_shapes(&painter, rect.min, scene);
        state.painted = Some((rect.min, ppp, Painted::new(shapes, ppp, options)));
    }
    if let Some((_, _, painted)) = &state.painted {
        painter.add(egui::Shape::Mesh(painted.mesh.clone()));
        painter.extend(painted.text.iter().cloned());
    }

    // Zoom with the wheel around the pointer, pan by dragging, reset with a double-click.
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.0
            && let Some(pos) = response.hover_pos()
        {
            let (a, b) = state.zoom;
            let at = a + (b - a) * ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64;
            let factor = if scroll > 0.0 { 0.85 } else { 1.0 / 0.85 };
            let na = (at - (at - a) * factor).max(0.0);
            let nb = (at + (b - at) * factor).min(1.0);
            if nb - na > 1.0 / rows.len().max(1) as f64 {
                state.zoom = (na, nb);
            }
        }
    }
    if response.dragged() {
        let dx = response.drag_delta().x as f64 / rect.width() as f64;
        let (a, b) = state.zoom;
        let w = b - a;
        let na = (a - dx * w).clamp(0.0, 1.0 - w);
        state.zoom = (na, na + w);
    }
    if response.double_clicked() {
        state.zoom = (0.0, 1.0);
    }

    // SVG: written straight from the scene, as a background task.
    if let Some(dialog) = &state.pending_svg
        && let Some(answer) = dialog.poll()
    {
        state.pending_svg = None;
        if let Some(path) = answer {
            state.write_svg(app, path, p.surface);
        }
    }
    // PNG: a screenshot of the window, cut to the chart; encoded and written next frame.
    if let Some(dialog) = &state.pending_png
        && let Some(answer) = dialog.poll()
    {
        state.pending_png = None;
        if let Some(path) = answer {
            let ppp = ui.ctx().pixels_per_point();
            let slot = state.png_pixels.clone();
            let ctx = ui.ctx().clone();
            ui.ctx().request_screenshot(move |image| {
                let crop = image.region(&rect, Some(ppp));
                let [w, h] = crop.resolution();
                let rgba = crop
                    .pixels()
                    .iter()
                    .flat_map(|c| c.to_srgba_unmultiplied())
                    .collect();
                *slot.lock() = Some(PngCapture {
                    path,
                    width: w as u32,
                    height: h as u32,
                    rgba,
                });
                ctx.request_repaint();
            });
        }
    }
    state.poll_exports(app);
    event
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::ValueKind;

    fn cols() -> Vec<ResultColumn> {
        vec![
            ResultColumn {
                ordinal: 0,
                name: "m".into(),
                engine_type_name: "text".into(),
                kind: ValueKind::Text,
                hidden: false,
            },
            ResultColumn {
                ordinal: 1,
                name: "v".into(),
                engine_type_name: "int".into(),
                kind: ValueKind::Int,
                hidden: false,
            },
        ]
    }

    #[test]
    fn guesses_x_and_series_and_reads_a_directive() {
        let rows = vec![vec![Value::Text("a".into()), Value::Int(1)]];
        let s = ChartState::guess(&cols(), &rows);
        assert_eq!(s.x, Some(0));
        assert_eq!(s.ys, vec![1]);
        let d = ChartDirective::parse("line x=m y=v").unwrap();
        let s = ChartState::from_directive(&d, &cols(), &rows);
        assert_eq!(s.kind, ChartKind::Line);
        assert_eq!(s.directive(&cols()).to_comment(), "-- chart: line x=m y=v");
    }

    #[test]
    fn lays_out_bars_and_writes_svg() {
        let rows = vec![
            vec![Value::Text("a".into()), Value::Int(1)],
            vec![Value::Text("b".into()), Value::Int(3)],
        ];
        let s = ChartState::guess(&cols(), &rows);
        let scene = layout(
            &s.axes(),
            &cols(),
            &rows,
            Vec2::new(400.0, 300.0),
            Color32::BLACK,
            Color32::GRAY,
            Color32::LIGHT_GRAY,
        );
        let bars = scene
            .shapes
            .iter()
            .filter(|s| matches!(s, Shape::Rect { .. }))
            .count();
        assert!(bars >= 2);
        let svg = to_svg(&scene, Color32::WHITE);
        assert!(svg.starts_with("<svg"));
        assert!(svg.contains("<rect"));
    }

    #[test]
    fn a_line_over_a_numeric_x_runs_left_to_right() {
        let rows: Vec<Vec<Value>> = [3, 1, 2]
            .iter()
            .map(|x| vec![Value::Int(*x), Value::Int(*x * 10)])
            .collect();
        let axes = Axes {
            kind: ChartKind::Line,
            x: Some(0),
            ys: vec![1],
            stacked: false,
            zoom: (0.0, 1.0),
        };
        let scene = layout(
            &axes,
            &cols(),
            &rows,
            Vec2::new(400.0, 300.0),
            Color32::BLACK,
            Color32::GRAY,
            Color32::LIGHT_GRAY,
        );
        let line = scene
            .shapes
            .iter()
            .find_map(|s| match s {
                Shape::Line { points, width, .. } if *width == 2.0 => Some(points),
                _ => None,
            })
            .expect("the series line");
        assert_eq!(line.len(), 3);
        assert!(line.windows(2).all(|w| w[0].x <= w[1].x), "{line:?}");
    }

    /// Lays out a line chart of `values` and counts its gridlines (it must return at all).
    fn gridlines(values: &[Value]) -> usize {
        let rows: Vec<Vec<Value>> = values
            .iter()
            .enumerate()
            .map(|(i, v)| vec![Value::Text(i.to_string()), v.clone()])
            .collect();
        let mut s = ChartState::guess(&cols(), &rows);
        s.kind = ChartKind::Scatter;
        let scene = layout(
            &s.axes(),
            &cols(),
            &rows,
            Vec2::new(400.0, 300.0),
            Color32::BLACK,
            Color32::GRAY,
            Color32::LIGHT_GRAY,
        );
        scene
            .shapes
            .iter()
            .filter(|s| matches!(s, Shape::Line { points, .. } if points.len() == 2))
            .count()
    }

    fn many_rows(n: usize) -> Vec<Vec<Value>> {
        (0..n)
            .map(|i| vec![Value::Text(i.to_string()), Value::Int((i % 97) as i64)])
            .collect()
    }

    fn count(scene: &Scene, f: impl Fn(&Shape) -> bool) -> usize {
        scene.shapes.iter().filter(|s| f(s)).count()
    }

    #[test]
    fn a_large_result_draws_a_bounded_chart_and_says_so() {
        let rows = many_rows(200_000);
        let size = Vec2::new(400.0, 300.0);
        for kind in [
            ChartKind::Bar,
            ChartKind::Line,
            ChartKind::Area,
            ChartKind::Scatter,
        ] {
            let mut s = ChartState::guess(&cols(), &rows);
            s.kind = kind;
            let scene = layout(
                &s.axes(),
                &cols(),
                &rows,
                size,
                Color32::BLACK,
                Color32::GRAY,
                Color32::LIGHT_GRAY,
            );
            let rects = count(&scene, |s| matches!(s, Shape::Rect { .. }));
            let circles = count(&scene, |s| matches!(s, Shape::Circle { .. }));
            let vertices: usize = scene
                .shapes
                .iter()
                .map(|s| match s {
                    Shape::Line { points, .. } | Shape::Polygon { points, .. } => points.len(),
                    _ => 0,
                })
                .sum();
            assert!(rects <= 2_000, "{kind:?}: {rects} bars");
            assert!(circles <= MAX_SCATTER_POINTS, "{kind:?}: {circles} points");
            assert!(vertices <= 5_000, "{kind:?}: {vertices} vertices");
            assert!(
                scene
                    .shapes
                    .iter()
                    .any(|s| matches!(s, Shape::Text { text, .. } if text.contains("200000"))),
                "{kind:?} says it shows a sample"
            );
        }
        // A small result is drawn whole, with no notice.
        let rows = many_rows(10);
        let s = ChartState::guess(&cols(), &rows);
        let scene = layout(
            &s.axes(),
            &cols(),
            &rows,
            size,
            Color32::BLACK,
            Color32::GRAY,
            Color32::LIGHT_GRAY,
        );
        assert_eq!(count(&scene, |s| matches!(s, Shape::Rect { .. })), 10 + 1);
    }

    #[test]
    fn a_pie_of_many_rows_groups_the_smallest_slices() {
        let rows: Vec<Vec<Value>> = (0..500)
            .map(|i| vec![Value::Text(i.to_string()), Value::Int(i + 1)])
            .collect();
        let mut s = ChartState::guess(&cols(), &rows);
        s.kind = ChartKind::Pie;
        let scene = layout(
            &s.axes(),
            &cols(),
            &rows,
            Vec2::new(600.0, 2000.0),
            Color32::BLACK,
            Color32::GRAY,
            Color32::LIGHT_GRAY,
        );
        assert_eq!(
            count(&scene, |s| matches!(s, Shape::Polygon { .. })),
            MAX_PIE_SLICES
        );
        // The largest row is kept.
        assert!(
            scene
                .shapes
                .iter()
                .any(|s| matches!(s, Shape::Text { text, .. } if text.starts_with("499 ")))
        );
    }

    #[test]
    fn min_max_buckets_keep_peaks_in_order() {
        let values = [0.0, 9.0, 1.0, 1.0, -5.0, 2.0, 3.0, 3.0];
        let picks = min_max_buckets(values.len(), 2, |i| values[i]);
        assert_eq!(picks, vec![0, 1, 4, 6]);
        assert_eq!(min_max_buckets(3, 2, |i| i as f64), vec![0, 1, 2]);
    }

    #[test]
    fn infinite_and_huge_values_keep_the_axis_bounded() {
        assert!(gridlines(&[Value::Float(f64::INFINITY), Value::Int(3)]) <= MAX_TICKS + 5);
        assert!(
            gridlines(&[Value::Float(f64::NAN), Value::Float(f64::NEG_INFINITY)]) <= MAX_TICKS + 5
        );
        assert!(gridlines(&[Value::Float(1e18), Value::Float(1e18 + 64.0)]) <= MAX_TICKS + 5);
        assert!(gridlines(&[Value::Decimal("1e400".into()), Value::Int(1)]) <= MAX_TICKS + 5);
    }

    #[test]
    fn captured_png_pixels_are_encoded_and_written_as_a_task() {
        let dir = tempfile::tempdir().unwrap();
        let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
        let stores = crate::stores::Stores::open(&paths, gogosql_providers::registry());
        let app = AppState::new(egui::Context::default(), paths, stores);
        let mut s = ChartState::guess(&cols(), &[]);
        let path = dir.path().join("chart.png");
        *s.png_pixels.lock() = Some(PngCapture {
            path: path.clone(),
            width: 2,
            height: 1,
            rgba: vec![255; 8],
        });
        s.poll_exports(&app);
        assert!(s.png_pixels.lock().is_none() && s.write.is_some());
        for _ in 0..200 {
            s.poll_exports(&app);
            if s.write.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(s.write.is_none(), "the write finished");
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(b"\x89PNG"), "a PNG was written");
        assert!(
            s.message
                .as_deref()
                .is_some_and(|m| m.contains("chart.png"))
        );
        assert!(
            !app.tasks.completed().is_empty(),
            "it ran as a Task center task"
        );
    }
}
