//! Fonts embedded in a PDF for text beyond Latin-1 (the ER diagram's print and PDF export).
//!
//! TrueType outlines are embedded as a subset that keeps glyph ids: the glyphs not used are
//! emptied in `glyf` (a component of a composite glyph counts as used), so the PDF maps
//! character ids to glyph ids one to one (`/CIDToGIDMap /Identity`). CFF and CFF2 outlines
//! (`.otf`, and the faces of an OpenType collection such as Noto CJK's `.ttc`, variable or not)
//! become Type 3 fonts: each glyph used is drawn by skrifa at the font's default instance and
//! written as a vector path (a glyph procedure), so only the glyphs used take room and variable
//! fonts print as well as static ones. A Type 3 font holds 256 codes, so a face with more glyphs
//! in use is split into several. A `/ToUnicode` map makes the text searchable and copyable in
//! either case.
//!
//! [`PdfFonts`] picks the faces: one covering the text (the bundled IBM Plex Sans, then known system
//! fonts, then any font installed), its bold sibling when there is one, and a monospaced one for
//! the column types; and it lists the characters none of them has.

use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider, Tag};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// How a font draws its glyphs, which decides how it is embedded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outlines {
    /// `glyf`: subset into a `/FontFile2`.
    TrueType,
    /// `CFF ` or `CFF2` (variable or not): drawn as paths in Type 3 fonts.
    Vector,
}

/// The outlines of a face, `None` when it has none a PDF can take (bitmaps only).
pub fn outlines(data: &[u8], index: u32) -> Option<Outlines> {
    let font = FontRef::from_index(data, index).ok()?;
    if font.table_data(Tag::new(b"glyf")).is_some() {
        return Some(Outlines::TrueType);
    }
    let vector = font.table_data(Tag::new(b"CFF ")).is_some()
        || font.table_data(Tag::new(b"CFF2")).is_some();
    (vector && font.outline_glyphs().get(GlyphId::new(0)).is_some()).then_some(Outlines::Vector)
}

/// Writes a glyph's outline as PDF path operators, scaled to 1000 units per em.
struct PathPen {
    out: String,
    scale: f32,
    /// The current point, for turning quadratic curves into cubic ones.
    at: (f32, f32),
    /// The box of every point written, control points included (scaled).
    bounds: Option<[f32; 4]>,
}

impl PathPen {
    fn point(&mut self, x: f32, y: f32) {
        let (x, y) = (x * self.scale, y * self.scale);
        let b = self.bounds.get_or_insert([x, y, x, y]);
        *b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        let _ = write!(self.out, "{} {} ", num(x), num(y));
    }
}

/// A number as short as PDF takes it (two decimals at most).
fn num(v: f32) -> String {
    let s = format!("{v:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_string() }
}

impl OutlinePen for PathPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.point(x, y);
        self.out.push_str("m\n");
        self.at = (x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.point(x, y);
        self.out.push_str("l\n");
        self.at = (x, y);
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (x0, y0) = self.at;
        self.curve_to(
            x0 + 2.0 / 3.0 * (cx - x0),
            y0 + 2.0 / 3.0 * (cy - y0),
            x + 2.0 / 3.0 * (cx - x),
            y + 2.0 / 3.0 * (cy - y),
            x,
            y,
        );
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.point(cx0, cy0);
        self.point(cx1, cy1);
        self.point(x, y);
        self.out.push_str("c\n");
        self.at = (x, y);
    }
    fn close(&mut self) {
        self.out.push_str("h\n");
    }
}

/// What a font is used for in the PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontRole {
    Regular,
    Bold,
    Mono,
    /// The n-th font standing in for characters the others lack.
    Fallback(u8),
}

impl FontRole {
    fn name(self) -> String {
        match self {
            FontRole::Regular => "GoGoSqlSans".into(),
            FontRole::Bold => "GoGoSqlSans-Bold".into(),
            FontRole::Mono => "GoGoSqlMono".into(),
            FontRole::Fallback(n) => format!("GoGoSqlFallback{n}"),
        }
    }

    fn subset_tag(self) -> String {
        let letter = match self {
            FontRole::Regular => b'A',
            FontRole::Bold => b'B',
            FontRole::Mono => b'C',
            FontRole::Fallback(n) => b'D' + n.min(22),
        };
        format!("GGSQL{}", letter as char)
    }

    /// The font descriptor's flags: nonsymbolic, plus fixed pitch or force bold.
    fn flags(self) -> u32 {
        match self {
            FontRole::Bold => 32 | 1 << 18,
            FontRole::Mono => 33,
            _ => 32,
        }
    }
}

/// A font the PDF text is set in, and the glyphs used so far.
pub struct UnicodeFont {
    /// The font file: borrowed for a bundled font, read once for an installed one.
    data: Cow<'static, [u8]>,
    index: u32,
    outlines: Outlines,
    role: FontRole,
    /// character id → (glyph id, the text it stands for).
    used: BTreeMap<u16, (u16, String)>,
    /// Vector faces: the glyphs drawn, in the order their codes were given (glyph id, drawn
    /// stroked as synthetic bold, the text it stands for); code n is byte n % 256 of the Type 3
    /// font n / 256.
    drawn: Vec<(u16, bool, String)>,
    code_of: std::collections::HashMap<(u16, bool), usize>,
    /// The character map as looked up so far (`None`: the face lacks the character), so the
    /// font is not parsed again for every character of every run.
    charmap: parking_lot::Mutex<std::collections::HashMap<char, Option<u16>>>,
    /// The face's units per em, read once.
    units_per_em: f32,
}

/// TrueType and OpenType fonts tried in order, after the bundled IBM Plex Sans. Collections (`.ttc`) are
/// read at their first face.
const SYSTEM_FONTS: &[&str] = &[
    // Linux
    "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/google-droid-sans-fonts/DroidSansFallbackFull.ttf",
    "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    // macOS
    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    "/Library/Fonts/Arial Unicode.ttf",
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    // Windows
    "C:\\Windows\\Fonts\\arial.ttf",
    "C:\\Windows\\Fonts\\msyh.ttc",
    "C:\\Windows\\Fonts\\msgothic.ttc",
    "C:\\Windows\\Fonts\\malgun.ttf",
];

/// Monospaced fonts tried in order, after the bundled monospace font.
const MONO_FONTS: &[&str] = &[
    "/usr/share/fonts/dejavu-sans-mono-fonts/DejaVuSansMono.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/google-noto/NotoSansMono-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
    "/usr/share/fonts/liberation-mono-fonts/LiberationMono-Regular.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
    "/usr/share/fonts/adwaita-mono-fonts/AdwaitaMono-Regular.ttf",
    "/usr/share/fonts/adobe-source-code-pro-fonts/SourceCodePro-Regular.otf",
    "/System/Library/Fonts/Menlo.ttc",
    "C:\\Windows\\Fonts\\consola.ttf",
    "C:\\Windows\\Fonts\\cour.ttf",
];

fn coverage(data: &[u8], index: u32, chars: &[char]) -> usize {
    let Ok(font) = FontRef::from_index(data, index) else {
        return 0;
    };
    let map = font.charmap();
    chars.iter().filter(|c| map.map(**c).is_some()).count()
}

/// Whether the face says it is monospaced (`post.isFixedPitch`).
fn is_fixed_pitch(data: &[u8], index: u32) -> bool {
    FontRef::from_index(data, index)
        .ok()
        .and_then(|f| f.table_data(Tag::new(b"post")))
        .and_then(|post| u32_at(post.as_bytes(), 12))
        .is_some_and(|fixed| fixed != 0)
}

impl UnicodeFont {
    pub fn new(data: impl Into<Cow<'static, [u8]>>, index: u32) -> Option<Self> {
        Self::with_role(data, index, FontRole::Regular)
    }

    pub fn with_role(
        data: impl Into<Cow<'static, [u8]>>,
        index: u32,
        role: FontRole,
    ) -> Option<Self> {
        let data = data.into();
        let outlines = outlines(&data, index)?;
        let units_per_em = FontRef::from_index(&data, index)
            .ok()?
            .metrics(Size::unscaled(), LocationRef::default())
            .units_per_em as f32;
        Some(Self {
            data,
            index,
            outlines,
            role,
            used: BTreeMap::new(),
            drawn: Vec::new(),
            code_of: std::collections::HashMap::new(),
            charmap: Default::default(),
            units_per_em,
        })
    }

    pub fn outlines(&self) -> Outlines {
        self.outlines
    }

    fn font(&self) -> FontRef<'_> {
        FontRef::from_index(&self.data, self.index).expect("checked in new")
    }

    fn units_per_em(&self) -> f32 {
        self.units_per_em
    }

    /// The glyph of a character, `None` when the face lacks it; cached per character.
    fn lookup(&self, c: char) -> Option<u16> {
        *self
            .charmap
            .lock()
            .entry(c)
            .or_insert_with(|| self.font().charmap().map(c).map(|g| g.to_u32() as u16))
    }

    /// Whether the font has a glyph for the character.
    pub fn covers(&self, c: char) -> bool {
        c.is_whitespace() || self.lookup(c).is_some()
    }

    /// The glyph of a character (0, the missing glyph, when the font lacks it).
    fn glyph(&self, c: char) -> u16 {
        self.lookup(c).unwrap_or(0)
    }

    /// The text as a PDF hex string of character ids, recording the glyphs used.
    pub fn encode(&mut self, text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let glyphs: Vec<u16> = chars.iter().map(|c| self.glyph(*c)).collect();
        let mut out = String::from("<");
        for (c, gid) in chars.iter().zip(glyphs) {
            let code = gid;
            self.used
                .entry(code)
                .or_insert_with(|| (gid, c.to_string()));
            let _ = write!(out, "{code:04X}");
        }
        out.push('>');
        out
    }

    /// The width of the text at `size` points.
    pub fn width(&self, text: &str, size: f32) -> f32 {
        let font = self.font();
        let metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
        let units: f32 = text
            .chars()
            .map(|c| {
                metrics
                    .advance_width(GlyphId::new(u32::from(self.glyph(c))))
                    .unwrap_or(0.0)
            })
            .sum();
        units / self.units_per_em() * size
    }

    fn role(&self) -> FontRole {
        self.role
    }

    /// The operators setting `text` in this face, whose resource name is `resource`; `stroked`
    /// draws it filled and stroked (bold in a face that is not).
    pub fn show(
        &mut self,
        resource: &str,
        text: &str,
        size: f32,
        stroked: bool,
        color: &str,
    ) -> String {
        if self.outlines == Outlines::TrueType {
            let mode = if stroked {
                format!("2 Tr {:.2} w {color} RG", size * 0.03)
            } else {
                "0 Tr".to_string()
            };
            let encoded = self.encode(text);
            return format!("/{resource} {size} Tf {mode} {encoded} Tj ");
        }
        // Type 3 glyphs paint themselves: the stroke is in the glyph procedure, in the current
        // stroking colour.
        let mut out = if stroked {
            format!("0 Tr {color} RG ")
        } else {
            "0 Tr ".to_string()
        };
        let mut current: Option<usize> = None;
        for c in text.chars() {
            let gid = self.glyph(c);
            let next = self.drawn.len();
            let code = *self.code_of.entry((gid, stroked)).or_insert(next);
            if code == next {
                self.drawn.push((gid, stroked, c.to_string()));
            }
            let sub = code / 256;
            if current != Some(sub) {
                if current.is_some() {
                    out.push_str("> Tj ");
                }
                let _ = write!(out, "/{} {size} Tf <", sub_resource(resource, sub));
                current = Some(sub);
            }
            let _ = write!(out, "{:02X}", code % 256);
        }
        if current.is_some() {
            out.push_str("> Tj ");
        }
        out
    }

    /// The PDF objects of the font, numbered from `first`, and the resources they define (name,
    /// object number).
    pub fn pdf_objects(
        &self,
        resource: &str,
        first: usize,
    ) -> (Vec<(String, usize)>, Vec<Vec<u8>>) {
        if self.outlines == Outlines::Vector {
            return self.type3_objects(resource, first);
        }
        (
            vec![(resource.to_string(), first)],
            self.type0_objects(first),
        )
    }

    /// The Type 3 fonts of a vector face: per 256 codes a font, its `/ToUnicode` map and the
    /// procedures of its glyphs.
    fn type3_objects(&self, resource: &str, first: usize) -> (Vec<(String, usize)>, Vec<Vec<u8>>) {
        let font = self.font();
        let scale = 1000.0 / self.units_per_em();
        let outlines = font.outline_glyphs();
        let glyph_metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
        let mut resources = Vec::new();
        let mut objects = Vec::new();
        let mut next = first;
        for (k, chunk) in self.drawn.chunks(256).enumerate() {
            let (font_obj, cmap_obj) = (next, next + 1);
            let procs_first = next + 2;
            next += 2 + chunk.len();
            resources.push((sub_resource(resource, k), font_obj));
            let mut procs = Vec::new();
            let mut widths = Vec::new();
            let mut bbox = [0f32, 0.0, 0.0, 0.0];
            for (gid, stroked, _) in chunk {
                let glyph = GlyphId::new(*gid as u32);
                let advance = glyph_metrics.advance_width(glyph).unwrap_or(0.0) * scale;
                let mut pen = PathPen {
                    out: String::new(),
                    scale,
                    at: (0.0, 0.0),
                    bounds: None,
                };
                if let Some(outline) = outlines.get(glyph) {
                    let _ = outline.draw(
                        DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
                        &mut pen,
                    );
                }
                let line = if *stroked { 30.0 } else { 0.0 };
                let [x0, y0, x1, y1] = pen.bounds.unwrap_or([0.0; 4]);
                let b = [x0 - line, y0 - line, x1 + line, y1 + line];
                for i in 0..2 {
                    bbox[i] = bbox[i].min(b[i]);
                    bbox[i + 2] = bbox[i + 2].max(b[i + 2]);
                }
                let paint = if pen.out.is_empty() {
                    ""
                } else if *stroked {
                    "B"
                } else {
                    "f"
                };
                let width = if *stroked { "30 w 1 j\n" } else { "" };
                let body = format!(
                    "{} 0 {} {} {} {} d1\n{width}{}{paint}",
                    num(advance),
                    num(b[0]),
                    num(b[1]),
                    num(b[2]),
                    num(b[3]),
                    pen.out
                );
                procs.push(stream_object("", body.as_bytes()));
                widths.push(num(advance));
            }
            let names: String = (0..chunk.len()).map(|i| format!("/g{i}")).collect();
            let char_procs: String = (0..chunk.len())
                .map(|i| format!("/g{i} {} 0 R ", procs_first + i))
                .collect();
            objects.push(
                format!(
                    "<< /Type /Font /Subtype /Type3 /Name /{} /FontBBox [{} {} {} {}] \
                     /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << {char_procs}>> \
                     /Encoding << /Type /Encoding /Differences [0 {names}] >> \
                     /FirstChar 0 /LastChar {} /Widths [{}] /Resources << >> \
                     /ToUnicode {cmap_obj} 0 R >>",
                    sub_resource(resource, k),
                    num(bbox[0]),
                    num(bbox[1]),
                    num(bbox[2]),
                    num(bbox[3]),
                    chunk.len() - 1,
                    widths.join(" "),
                )
                .into_bytes(),
            );
            let texts: Vec<(u16, &str)> = chunk
                .iter()
                .enumerate()
                .map(|(i, (_, _, text))| (i as u16, text.as_str()))
                .collect();
            let cmap = unicode_cmap(&texts, 1);
            objects.push(stream_object("", cmap.as_bytes()));
            objects.extend(procs);
        }
        (resources, objects)
    }

    /// The Type 0 font of a TrueType face and its descendant, descriptor, file and map.
    fn type0_objects(&self, first: usize) -> Vec<Vec<u8>> {
        let font = self.font();
        let upem = self.units_per_em();
        let scale = 1000.0 / upem;
        let metrics = font.metrics(Size::unscaled(), LocationRef::default());
        let glyph_metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
        let mut used: Vec<(u16, u16)> = self.used.iter().map(|(c, (g, _))| (*c, *g)).collect();
        if !used.iter().any(|(c, _)| *c == 0) {
            used.insert(0, (0, 0));
        }
        let widths: String = used
            .iter()
            .map(|(code, g)| {
                let w = glyph_metrics
                    .advance_width(GlyphId::new(*g as u32))
                    .unwrap_or(0.0);
                format!("{code} [{:.0}]", w * scale)
            })
            .collect::<Vec<_>>()
            .join(" ");
        let bbox = metrics
            .bounds
            .map(|b| {
                format!(
                    "[{:.0} {:.0} {:.0} {:.0}]",
                    b.x_min * scale,
                    b.y_min * scale,
                    b.x_max * scale,
                    b.y_max * scale
                )
            })
            .unwrap_or_else(|| "[0 -250 1000 900]".into());
        let (cid, descriptor, file_obj, to_unicode) = (first + 1, first + 2, first + 3, first + 4);
        let glyphs: Vec<u16> = used.iter().map(|(_, g)| *g).collect();
        let file = subset(&self.data, self.index, &glyphs).unwrap_or_default();
        let base = format!("{}+{}", self.role.subset_tag(), self.role.name());
        let (subtype, extra, file_key) = ("CIDFontType2", " /CIDToGIDMap /Identity", "FontFile2");
        let weight = if self.role == FontRole::Bold {
            " /FontWeight 700"
        } else {
            ""
        };
        let mut objects = vec![
            format!(
                "<< /Type /Font /Subtype /Type0 /BaseFont /{base} /Encoding /Identity-H \
                 /DescendantFonts [{cid} 0 R] /ToUnicode {to_unicode} 0 R >>"
            )
            .into_bytes(),
            format!(
                "<< /Type /Font /Subtype /{subtype} /BaseFont /{base} \
                 /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
                 /FontDescriptor {descriptor} 0 R /DW 1000 /W [{widths}]{extra} >>"
            )
            .into_bytes(),
            format!(
                "<< /Type /FontDescriptor /FontName /{base} /Flags {} /FontBBox {bbox} \
                 /ItalicAngle 0 /Ascent {:.0} /Descent {:.0} /CapHeight {:.0} /StemV {}{weight} \
                 /{file_key} {file_obj} 0 R >>",
                self.role.flags(),
                metrics.ascent * scale,
                metrics.descent * scale,
                metrics.cap_height.unwrap_or(metrics.ascent) * scale,
                if self.role == FontRole::Bold { 140 } else { 80 },
            )
            .into_bytes(),
        ];
        objects.push(stream_object(&format!("/Length1 {}", file.len()), &file));
        let texts: BTreeMap<u16, String> = self
            .used
            .iter()
            .map(|(code, (_, text))| (*code, text.clone()))
            .collect();
        let cmap = to_unicode_cmap(&texts);
        objects.push(stream_object("", cmap.as_bytes()));
        objects
    }
}

/// Where a candidate font comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    Bundled(&'static [u8]),
    File(PathBuf),
}

impl Source {
    /// The font file: a bundled one is borrowed, never copied.
    fn load(&self) -> Option<Cow<'static, [u8]>> {
        match self {
            Source::Bundled(data) => Some(Cow::Borrowed(data)),
            Source::File(path) => std::fs::read(path).ok().map(Cow::Owned),
        }
    }
}

/// The first candidate covering every character, else the one covering most; with its data.
/// `accept` filters the faces (by their data) before coverage counts.
fn best_of(
    candidates: impl IntoIterator<Item = Source>,
    chars: &[char],
    accept: &dyn Fn(&[u8]) -> bool,
) -> Option<Cow<'static, [u8]>> {
    let mut best: Option<(usize, Cow<'static, [u8]>)> = None;
    for source in candidates {
        let Some(data) = source.load() else {
            continue;
        };
        if outlines(&data, 0).is_none() || !accept(&data) {
            continue;
        }
        let covered = coverage(&data, 0, chars);
        if covered == chars.len() {
            return Some(data);
        }
        if best.as_ref().is_none_or(|(n, _)| covered > *n) {
            best = Some((covered, data));
        }
    }
    best.map(|(_, data)| data)
}

/// A font that may set the text, and which of the text's characters it has (parallel to
/// [`FontIndex::chars`]). Its data is not kept: only the font finally chosen is read again.
struct Candidate {
    source: Source,
    covers: Vec<bool>,
}

/// The fonts a PDF may draw from, each file read once: the known ones up front, every
/// installed one only the first time the known ones fall short. Choosing the regular face and
/// then each fallback compares the coverage recorded here, without reading files again.
struct FontIndex {
    chars: Vec<char>,
    known: Vec<Candidate>,
    installed: Option<Vec<Candidate>>,
}

impl FontIndex {
    fn new(chars: Vec<char>, known: impl IntoIterator<Item = Source>) -> Self {
        let mut index = Self {
            chars,
            known: Vec::new(),
            installed: None,
        };
        index.known = known
            .into_iter()
            .filter_map(|s| index.candidate(s))
            .collect();
        index
    }

    fn candidate(&self, source: Source) -> Option<Candidate> {
        let data = source.load()?;
        let font = FontRef::from_index(&data, 0).ok()?;
        outlines(&data, 0)?;
        let map = font.charmap();
        let covers = self.chars.iter().map(|c| map.map(*c).is_some()).collect();
        Some(Candidate { source, covers })
    }

    /// The first candidate having every wanted character, else the one having most; with how
    /// many it has.
    fn best<'a>(candidates: &'a [Candidate], wanted: &[bool]) -> Option<(&'a Candidate, usize)> {
        let need = wanted.iter().filter(|w| **w).count();
        let mut best: Option<(&Candidate, usize)> = None;
        for candidate in candidates {
            let covered = candidate
                .covers
                .iter()
                .zip(wanted)
                .filter(|(c, w)| **c && **w)
                .count();
            if covered == need {
                return Some((candidate, covered));
            }
            if best.is_none_or(|(_, n)| covered > n) {
                best = Some((candidate, covered));
            }
        }
        best
    }

    /// The best known font for the `wanted` characters, else, when it falls short, the best
    /// installed one; `None` when no font has any of them.
    fn choose(&mut self, wanted: &[bool]) -> Option<&Candidate> {
        let need = wanted.iter().filter(|w| **w).count();
        let known = Self::best(&self.known, wanted).map(|(_, n)| n).unwrap_or(0);
        if known < need {
            if self.installed.is_none() {
                let scanned = installed_fonts()
                    .into_iter()
                    .filter_map(|p| self.candidate(Source::File(p)))
                    .collect();
                self.installed = Some(scanned);
            }
            let installed = self.installed.as_deref().unwrap_or_default();
            if let Some((c, n)) = Self::best(installed, wanted)
                && n > known
            {
                return Some(c);
            }
        }
        Self::best(&self.known, wanted)
            .filter(|(_, n)| *n > 0 || need == 0)
            .map(|(c, _)| c)
    }
}

/// How a piece of text is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextStyle {
    Regular,
    Bold,
    /// The column types: monospaced where a monospaced font has the characters.
    Mono,
}

/// The fonts of a PDF: the text's, its bold, the column types' monospaced one, the fonts
/// standing in for characters those lack, and what none of them can draw.
pub struct PdfFonts {
    /// The regular face first, then the bold and monospaced ones when found, then fallbacks.
    faces: Vec<UnicodeFont>,
    /// The characters that will print as blanks (sorted, once each).
    pub missing: Vec<char>,
}

fn distinct_chars<'a>(texts: impl IntoIterator<Item = &'a str>) -> Vec<char> {
    let mut chars: Vec<char> = texts
        .into_iter()
        .flat_map(str::chars)
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .collect();
    chars.sort_unstable();
    chars.dedup();
    chars
}

/// At most this many fonts stand in for the characters the regular face lacks.
const MAX_FALLBACKS: u8 = 4;

impl PdfFonts {
    /// Fonts for `texts` (set in the regular and bold faces) and `mono_texts` (the column types).
    pub fn for_texts(texts: &[String], mono_texts: &[String]) -> Option<Self> {
        let chars = distinct_chars(texts.iter().chain(mono_texts).map(String::as_str));
        let mut known = vec![Source::Bundled(crate::fonts::PLEX_REGULAR)];
        known.extend(SYSTEM_FONTS.iter().map(|p| Source::File(p.into())));
        let mut index = FontIndex::new(chars, known);
        let everything = vec![true; index.chars.len()];
        let (source, regular_covers) = index
            .choose(&everything)
            .map(|c| (c.source.clone(), c.covers.clone()))
            .or_else(|| {
                // No character wanted: the bundled face still sets the text.
                index
                    .known
                    .first()
                    .map(|c| (c.source.clone(), c.covers.clone()))
            })?;
        let regular = UnicodeFont::with_role(source.load()?, 0, FontRole::Regular)?;
        let has: Vec<char> = index
            .chars
            .iter()
            .zip(&regular_covers)
            .filter(|(_, c)| **c)
            .map(|(ch, _)| *ch)
            .collect();

        let bold_sources = match &source {
            Source::Bundled(_) => vec![Source::Bundled(crate::fonts::PLEX_SEMIBOLD)],
            Source::File(path) => bold_siblings(path).into_iter().map(Source::File).collect(),
        };
        let bold = bold_sources.into_iter().find_map(|s| {
            let data = s.load()?;
            (coverage(&data, 0, &has) == has.len())
                .then(|| UnicodeFont::with_role(data, 0, FontRole::Bold))
                .flatten()
        });

        let mono_chars = distinct_chars(mono_texts.iter().map(String::as_str));
        let mut mono_known = vec![Source::Bundled(crate::fonts::MONO_REGULAR)];
        mono_known.extend(MONO_FONTS.iter().map(|p| Source::File(p.into())));
        let mono = best_of(mono_known, &mono_chars, &|d| is_fixed_pitch(d, 0))
            .and_then(|data| UnicodeFont::with_role(data, 0, FontRole::Mono));

        let mut faces = vec![regular];
        faces.extend(bold);
        faces.extend(mono);
        // Whatever the regular face lacks is drawn from the fonts that have it: the known ones
        // first, then any installed. Coverage comes from the index; only the chosen file is
        // read again.
        let mut lacking: Vec<bool> = regular_covers.iter().map(|c| !c).collect();
        let mut n = 0;
        while lacking.iter().any(|l| *l) && n < MAX_FALLBACKS {
            let Some(candidate) = index.choose(&lacking) else {
                break;
            };
            let covers = candidate.covers.clone();
            let Some(face) = candidate
                .source
                .load()
                .and_then(|data| UnicodeFont::with_role(data, 0, FontRole::Fallback(n)))
            else {
                break;
            };
            for (l, c) in lacking.iter_mut().zip(&covers) {
                *l &= !c;
            }
            faces.push(face);
            n += 1;
        }
        let chars = index.chars;
        let mut fonts = Self {
            faces,
            missing: Vec::new(),
        };
        fonts.missing = chars
            .into_iter()
            .filter(|c| fonts.face_for(*c, TextStyle::Regular).is_none())
            .collect();
        Some(fonts)
    }

    /// The given faces, the first regular (tests).
    #[cfg(test)]
    pub(crate) fn from_faces(faces: Vec<UnicodeFont>) -> Self {
        Self {
            faces,
            missing: Vec::new(),
        }
    }

    fn index_of(&self, role: FontRole) -> Option<usize> {
        self.faces.iter().position(|f| f.role() == role)
    }

    pub fn has_bold(&self) -> bool {
        self.index_of(FontRole::Bold).is_some()
    }

    pub fn has_mono(&self) -> bool {
        self.index_of(FontRole::Mono).is_some()
    }

    /// The faces tried for a style, in order, each with whether it is the style's own (a face
    /// that is not bold draws bold text stroked).
    fn chain(&self, style: TextStyle) -> Vec<(usize, bool)> {
        let mut out = Vec::new();
        match style {
            TextStyle::Bold => out.extend(self.index_of(FontRole::Bold).map(|i| (i, true))),
            TextStyle::Mono => out.extend(self.index_of(FontRole::Mono).map(|i| (i, true))),
            TextStyle::Regular => {}
        }
        let synthetic = style != TextStyle::Bold;
        out.push((0, synthetic));
        out.extend(
            self.faces
                .iter()
                .enumerate()
                .filter(|(_, f)| matches!(f.role(), FontRole::Fallback(_)))
                .map(|(i, _)| (i, synthetic)),
        );
        out
    }

    /// The face that draws a character in a style, `None` when none has it.
    fn face_for(&self, c: char, style: TextStyle) -> Option<(usize, bool)> {
        self.chain(style)
            .into_iter()
            .find(|(i, _)| self.faces[*i].covers(c))
    }

    /// The resource name of a face.
    fn resource(index: usize) -> String {
        format!("F{}", index + 4)
    }

    /// The runs of the text, each set in one face: (face, own style, text).
    fn runs(&self, text: &str, style: TextStyle) -> Vec<(usize, bool, String)> {
        let mut runs: Vec<(usize, bool, String)> = Vec::new();
        for c in text.chars() {
            // A character no face has goes in the first face, as its missing glyph.
            let (face, own) = self
                .face_for(c, style)
                .unwrap_or_else(|| self.chain(style)[0]);
            match runs.last_mut() {
                Some((f, o, run)) if *f == face && *o == own => run.push(c),
                _ => runs.push((face, own, c.to_string())),
            }
        }
        runs
    }

    /// The width of the text at `size` points.
    pub fn width(&self, text: &str, size: f32, style: TextStyle) -> f32 {
        self.runs(text, style)
            .iter()
            .map(|(face, _, run)| self.faces[*face].width(run, size))
            .sum()
    }

    /// The text-showing operators of the text (inside `BT … ET`, after the text matrix):
    /// each run selects its face; bold text in a face that is not bold is filled and stroked.
    pub fn show(&mut self, text: &str, size: f32, style: TextStyle, color: &str) -> String {
        let mut out = String::new();
        for (face, own, run) in self.runs(text, style) {
            let stroked = style == TextStyle::Bold && !own;
            out.push_str(&self.faces[face].show(&Self::resource(face), &run, size, stroked, color));
        }
        out
    }

    /// The faces in the order the PDF numbers them, with their resource names.
    pub fn embedded(&self) -> Vec<(String, &UnicodeFont)> {
        self.faces
            .iter()
            .enumerate()
            .map(|(i, f)| (Self::resource(i), f))
            .collect()
    }
}

/// The files that may hold the bold face of a regular font, most likely first.
pub fn bold_siblings(path: &Path) -> Vec<PathBuf> {
    let Some(file) = path.file_name().and_then(|f| f.to_str()) else {
        return Vec::new();
    };
    let (stem, ext) = match file.rfind('.') {
        Some(dot) => (&file[..dot], &file[dot..]),
        None => (file, ""),
    };
    let mut names = Vec::new();
    for (from, to) in [
        ("-Regular", "-Bold"),
        ("Regular", "Bold"),
        ("-Light", "-Bold"),
    ] {
        if stem.contains(from) {
            names.push(format!("{}{ext}", stem.replacen(from, to, 1)));
        }
    }
    names.push(format!("{stem}-Bold{ext}"));
    names.push(format!("{stem}bd{ext}"));
    names.push(format!("{stem}b{ext}"));
    names.dedup();
    names
        .into_iter()
        .filter(|n| n != file)
        .map(|n| path.with_file_name(n))
        .filter(|p| p.is_file())
        .collect()
}

/// The directories fonts are installed in on this system.
fn font_directories() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [
        "/usr/share/fonts",
        "/usr/local/share/fonts",
        "/System/Library/Fonts",
        "/Library/Fonts",
        "C:\\Windows\\Fonts",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join(".local/share/fonts"));
        dirs.push(home.join(".fonts"));
        dirs.push(home.join("Library/Fonts"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        dirs.push(local.join("Microsoft\\Windows\\Fonts"));
    }
    dirs
}

/// How far a file name is from an upright regular face (lower is closer).
fn style_penalty(path: &Path) -> u32 {
    let name = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or_default()
        .to_lowercase();
    [
        "bold",
        "italic",
        "oblique",
        "light",
        "thin",
        "black",
        "condensed",
        "heavy",
        "mono",
    ]
    .iter()
    .filter(|w| name.contains(*w))
    .count() as u32
}

/// Every TrueType and OpenType file installed, regular faces first.
fn installed_fonts() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, u32)> = font_directories().into_iter().map(|d| (d, 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if depth < 5 {
                    stack.push((path, depth + 1));
                }
            } else if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e.to_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc"))
            {
                out.push(path);
            }
        }
    }
    out.sort_by_cached_key(|p| (style_penalty(p), p.clone()));
    out
}

/// A PDF stream object: `dict` (entries other than `/Length`) and `data`. `/Length` is the
/// data's exact byte count: the end-of-line before `endstream` is not part of the stream
/// (ISO 32000-1, 7.3.8.1). Every stream of the ER diagram's PDF is written here.
pub fn stream_object(dict: &str, data: &[u8]) -> Vec<u8> {
    let space = if dict.is_empty() { "" } else { " " };
    let mut out = format!("<< {dict}{space}/Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

/// The resource name of the k-th Type 3 font of a face.
fn sub_resource(resource: &str, k: usize) -> String {
    if k == 0 {
        resource.to_string()
    } else {
        format!("{resource}_{k}")
    }
}

/// The `/ToUnicode` CMap of the used glyphs.
pub fn to_unicode_cmap(used: &BTreeMap<u16, String>) -> String {
    let entries: Vec<(u16, &str)> = used
        .iter()
        .filter(|(g, _)| **g != 0)
        .map(|(g, t)| (*g, t.as_str()))
        .collect();
    unicode_cmap(&entries, 2)
}

/// A `/ToUnicode` CMap for codes of `bytes` bytes.
fn unicode_cmap(entries: &[(u16, &str)], bytes: usize) -> String {
    let range = if bytes == 1 {
        "<00> <FF>"
    } else {
        "<0000> <FFFF>"
    };
    let mut out = format!(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
         1 begincodespacerange\n{range}\nendcodespacerange\n",
    );
    for chunk in entries.chunks(100) {
        let _ = writeln!(out, "{} beginbfchar", chunk.len());
        for (code, text) in chunk {
            let utf16: String = text.encode_utf16().map(|u| format!("{u:04X}")).collect();
            let _ = writeln!(out, "<{code:0w$X}> <{utf16}>", w = bytes * 2);
        }
        out.push_str("endbfchar\n");
    }
    out.push_str("endcmap\nCMapName currentdict /CIDFont defineresource pop\nend\nend");
    out
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// The glyphs a composite glyph is made of.
fn components(glyph: &[u8]) -> Vec<u16> {
    let mut out = Vec::new();
    if glyph.len() < 10 || (u16_at(glyph, 0).unwrap_or(0) as i16) >= 0 {
        return out;
    }
    let mut at = 10;
    while let (Some(flags), Some(gid)) = (u16_at(glyph, at), u16_at(glyph, at + 2)) {
        out.push(gid);
        at += 4;
        at += if flags & 0x0001 != 0 { 4 } else { 2 };
        if flags & 0x0008 != 0 {
            at += 2;
        } else if flags & 0x0040 != 0 {
            at += 4;
        } else if flags & 0x0080 != 0 {
            at += 8;
        }
        if flags & 0x0020 == 0 {
            break;
        }
    }
    out
}

/// A copy of the font where only `keep` (and the components of composite glyphs among them)
/// have outlines; glyph ids do not change.
pub fn subset(data: &[u8], index: u32, keep: &[u16]) -> Result<Vec<u8>, String> {
    let font = FontRef::from_index(data, index).map_err(|e| e.to_string())?;
    let table = |tag: &[u8; 4]| {
        font.table_data(Tag::new(tag))
            .map(|d| d.as_bytes().to_vec())
    };
    let head = table(b"head").ok_or("no head table")?;
    let maxp = table(b"maxp").ok_or("no maxp table")?;
    let loca = table(b"loca").ok_or("no loca table")?;
    let glyf = table(b"glyf").ok_or("no glyf table")?;
    let long = u16_at(&head, 50).ok_or("short head table")? != 0;
    let count = u16_at(&maxp, 4).ok_or("short maxp table")? as usize;
    let offset = |g: usize| -> Option<usize> {
        if long {
            u32_at(&loca, g * 4).map(|o| o as usize)
        } else {
            u16_at(&loca, g * 2).map(|o| o as usize * 2)
        }
    };
    let glyph = |g: usize| -> &[u8] {
        match (offset(g), offset(g + 1)) {
            (Some(a), Some(b)) if a <= b && b <= glyf.len() => &glyf[a..b],
            _ => &[],
        }
    };
    let mut wanted = vec![false; count];
    let mut stack: Vec<u16> = keep.to_vec();
    while let Some(g) = stack.pop() {
        let g = g as usize;
        if g >= count || wanted[g] {
            continue;
        }
        wanted[g] = true;
        stack.extend(components(glyph(g)));
    }
    let mut new_glyf = Vec::new();
    let mut new_loca = Vec::with_capacity((count + 1) * 4);
    for (g, keep) in wanted.iter().enumerate() {
        new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
        if *keep {
            new_glyf.extend_from_slice(glyph(g));
            while new_glyf.len() % 4 != 0 {
                new_glyf.push(0);
            }
        }
    }
    new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
    let mut new_head = head.clone();
    new_head[50..52].copy_from_slice(&1u16.to_be_bytes());
    if new_head.len() >= 12 {
        new_head[8..12].copy_from_slice(&[0; 4]);
    }
    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"glyf", new_glyf),
        (*b"head", new_head),
        (*b"loca", new_loca),
        (*b"maxp", maxp),
    ];
    for tag in [b"cvt ", b"fpgm", b"hhea", b"hmtx", b"prep"] {
        if let Some(t) = table(tag) {
            tables.push((*tag, t));
        }
    }
    tables.sort_by_key(|t| t.0);
    Ok(sfnt(0x0001_0000, &tables))
}

fn checksum(data: &[u8]) -> u32 {
    data.chunks(4).fold(0u32, |sum, c| {
        let mut word = [0u8; 4];
        word[..c.len()].copy_from_slice(c);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

/// Writes the tables (sorted by tag) as an sfnt file of that version.
fn sfnt(version: u32, tables: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let n = tables.len() as u16;
    let power = 1u16 << (15 - n.max(1).leading_zeros() as u16);
    let mut out = Vec::new();
    out.extend_from_slice(&version.to_be_bytes());
    out.extend_from_slice(&n.to_be_bytes());
    out.extend_from_slice(&(power * 16).to_be_bytes());
    out.extend_from_slice(&(power.trailing_zeros() as u16).to_be_bytes());
    out.extend_from_slice(&(n * 16 - power * 16).to_be_bytes());
    let mut offset = 12 + 16 * tables.len();
    for (tag, data) in tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum(data).to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += data.len().div_ceil(4) * 4;
    }
    for (_, data) in tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_stream_length_is_the_exact_data_length() {
        let object = stream_object("/Length1 3", b"abc");
        assert_eq!(
            object,
            b"<< /Length1 3 /Length 3 >>\nstream\nabc\nendstream".to_vec()
        );
        assert!(stream_object("", b"").starts_with(b"<< /Length 0 >>"));
    }
    use super::*;

    #[test]
    fn the_subset_keeps_only_the_glyphs_used_and_still_parses() {
        let data = crate::fonts::PLEX_REGULAR.to_vec();
        let mut font = UnicodeFont::new(data.clone(), 0).unwrap();
        let hex = font.encode("Ж");
        assert_eq!(hex.len(), 6, "{hex}");
        let gid = font.glyph('Ж');
        assert_ne!(gid, 0);
        let small = subset(&data, 0, &[0, gid]).unwrap();
        assert!(small.len() < data.len());
        let parsed = FontRef::new(&small).unwrap();
        let glyf = parsed.table_data(Tag::new(b"glyf")).unwrap();
        assert!(!glyf.as_bytes().is_empty());
        assert!(font.width("ЖЖ", 10.0) > font.width("Ж", 10.0));
    }

    #[test]
    fn the_to_unicode_map_names_every_glyph_used() {
        let used = BTreeMap::from([(0u16, "?".to_string()), (5, "Ж".into()), (9, "😀".into())]);
        let cmap = to_unicode_cmap(&used);
        assert!(cmap.contains("2 beginbfchar"));
        assert!(cmap.contains("<0005> <0416>"));
        assert!(cmap.contains("<0009> <D83DDE00>"));
    }

    #[test]
    fn a_composite_glyph_lists_its_components() {
        // numberOfContours -1, bbox, then two components (words, no scale; the first has more).
        let mut g = vec![0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0];
        g.extend_from_slice(&[0x00, 0x21, 0x00, 0x07, 0, 0, 0, 0]);
        g.extend_from_slice(&[0x00, 0x01, 0x00, 0x09, 0, 0, 0, 0]);
        assert_eq!(components(&g), [7, 9]);
    }

    #[test]
    fn bold_siblings_are_found_next_to_the_regular_face() {
        let dir = std::env::temp_dir().join(format!("ggs-bold-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in [
            "NotoSans-Regular.ttf",
            "NotoSans-Bold.ttf",
            "arial.ttf",
            "arialbd.ttf",
            "Plain.otf",
        ] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        assert_eq!(
            bold_siblings(&dir.join("NotoSans-Regular.ttf")),
            [dir.join("NotoSans-Bold.ttf")]
        );
        assert_eq!(
            bold_siblings(&dir.join("arial.ttf")),
            [dir.join("arialbd.ttf")]
        );
        assert!(bold_siblings(&dir.join("Plain.otf")).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn text_falls_back_per_character_and_bold_without_a_bold_face_is_stroked() {
        let regular =
            UnicodeFont::with_role(crate::fonts::PLEX_REGULAR.to_vec(), 0, FontRole::Regular)
                .unwrap();
        let fallback = UnicodeFont::with_role(
            crate::fonts::MONO_REGULAR.to_vec(),
            0,
            FontRole::Fallback(0),
        )
        .unwrap();
        // A character only the second face has, if there is one; else the split is not tested.
        let only_second = (0x2500u32..0x2600)
            .filter_map(char::from_u32)
            .find(|c| !regular.covers(*c) && fallback.covers(*c));
        let mut fonts = PdfFonts::from_faces(vec![regular, fallback]);
        let shown = fonts.show("Ab", 10.0, TextStyle::Bold, "0 0 0");
        assert!(shown.starts_with("/F4 10 Tf 2 Tr"), "{shown}");
        if let Some(c) = only_second {
            let text = format!("a{c}b");
            let shown = fonts.show(&text, 10.0, TextStyle::Regular, "0 0 0");
            assert_eq!(shown.matches(" Tf ").count(), 3, "{shown}");
            assert!(shown.contains("/F5 10 Tf"), "{shown}");
        }
        assert!(fonts.width("Ab", 10.0, TextStyle::Regular) > 0.0);
    }
}
