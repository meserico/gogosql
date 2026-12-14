//! Printing the ER diagram. egui cannot print, so the diagram is written as a vector PDF (drawn
//! from the same layout as the SVG export: boxes, columns, keys and relation curves, with the
//! PDF's built-in fonts when the text is Latin-1, else with fonts embedded by `pdf_font`) on the
//! paper chosen, fitted to one page or tiled over several, and the file is handed to the system: `lp`/`lpr` on Linux and macOS
//! (the PDF viewer when neither is there), the shell's "print" verb on Windows.

use super::er_diagram::{ErPicture, ErTable, ErView, HEADER, Mark, ROW, Relation};
use super::pdf_font::{PdfFonts, TextStyle};
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::theme::PRINT as P;
use crate::widgets;
use egui::{Rect, vec2};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ErrorDetail, GgsError, Notification,
    NotificationSeverity,
};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Diagram pixels to PDF points at 100% (96 dpi to 72).
const PX_TO_PT: f32 = 0.75;
const MARGIN_PT: f32 = 28.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paper {
    A4,
    A3,
    Letter,
    Legal,
}

impl Paper {
    pub const ALL: [Paper; 4] = [Paper::A4, Paper::A3, Paper::Letter, Paper::Legal];

    /// Portrait width and height in points.
    pub fn size(self) -> (f32, f32) {
        match self {
            Paper::A4 => (595.28, 841.89),
            Paper::A3 => (841.89, 1190.55),
            Paper::Letter => (612.0, 792.0),
            Paper::Legal => (612.0, 1008.0),
        }
    }

    /// The paper's name, in the interface language.
    pub fn label(self) -> &'static str {
        crate::i18n::t(match self {
            Paper::A4 => "Er_PrintPaperA4",
            Paper::A3 => "Er_PrintPaperA3",
            Paper::Letter => "Er_PrintPaperLetter",
            Paper::Legal => "Er_PrintPaperLegal",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    /// Landscape when the diagram is wider than tall.
    Auto,
    Portrait,
    Landscape,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PageFit {
    /// The whole diagram on one page, shrunk when needed (never enlarged).
    FitToPage,
    /// At this zoom (percent), over as many pages as it takes.
    Tile { percent: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrintSettings {
    pub paper: Paper,
    pub orientation: Orientation,
    pub fit: PageFit,
}

impl Default for PrintSettings {
    fn default() -> Self {
        Self {
            paper: Paper::A4,
            orientation: Orientation::Auto,
            fit: PageFit::FitToPage,
        }
    }
}

/// How the diagram goes onto paper.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PagePlan {
    pub page_width: f32,
    pub page_height: f32,
    /// Points per diagram pixel.
    pub scale: f32,
    pub columns: usize,
    pub rows: usize,
}

impl PagePlan {
    pub fn pages(&self) -> usize {
        self.columns * self.rows
    }

    fn printable(&self) -> (f32, f32) {
        (
            self.page_width - 2.0 * MARGIN_PT,
            self.page_height - 2.0 * MARGIN_PT,
        )
    }

    /// The diagram offset (in diagram pixels) shown at the top-left of each page, row by row.
    pub fn tiles(&self) -> Vec<(f32, f32)> {
        let (pw, ph) = self.printable();
        let (tw, th) = (pw / self.scale, ph / self.scale);
        (0..self.rows)
            .flat_map(|r| (0..self.columns).map(move |c| (c as f32 * tw, r as f32 * th)))
            .collect()
    }
}

/// Lays a diagram of `width` × `height` pixels onto pages.
pub fn plan_pages(width: f32, height: f32, settings: &PrintSettings) -> PagePlan {
    let (w, h) = (width.max(1.0), height.max(1.0));
    let (short, long) = settings.paper.size();
    let landscape = match settings.orientation {
        Orientation::Auto => w > h,
        Orientation::Portrait => false,
        Orientation::Landscape => true,
    };
    let (page_width, page_height) = if landscape {
        (long, short)
    } else {
        (short, long)
    };
    let (pw, ph) = (page_width - 2.0 * MARGIN_PT, page_height - 2.0 * MARGIN_PT);
    match settings.fit {
        PageFit::FitToPage => PagePlan {
            page_width,
            page_height,
            scale: (pw / w).min(ph / h).min(PX_TO_PT),
            columns: 1,
            rows: 1,
        },
        PageFit::Tile { percent } => {
            let scale = PX_TO_PT * percent.clamp(10, 400) as f32 / 100.0;
            // A sliver under a thousandth of a page is rounding, not a page.
            let count = |content: f32, page: f32| ((content * scale / page) - 1e-3).ceil().max(1.0);
            PagePlan {
                page_width,
                page_height,
                scale,
                columns: count(w, pw) as usize,
                rows: count(h, ph) as usize,
            }
        }
    }
}

// ---- drawing ------------------------------------------------------------------------------

fn rgb(c: egui::Color32) -> String {
    crate::theme::pdf(c)
}

/// Text as a PDF string in WinAnsi: Latin-1 passes, anything else becomes `?`.
fn pdf_string(text: &str) -> String {
    let mut out = String::from("(");
    for c in text.chars() {
        match c {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            ' '..='~' => out.push(c),
            '\u{a0}'..='\u{ff}' => {
                let _ = write!(out, "\\{:03o}", c as u32);
            }
            _ => out.push('?'),
        }
    }
    out.push(')');
    out
}

fn rounded_rect(out: &mut String, r: Rect, radius: f32) {
    let k = radius * 0.5523;
    let (x0, y0, x1, y1) = (r.left(), r.top(), r.right(), r.bottom());
    let _ = write!(
        out,
        "{:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c \
         {:.2} {:.2} l {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c \
         {:.2} {:.2} l {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c \
         {:.2} {:.2} l {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c h ",
        x0 + radius,
        y0,
        x1 - radius,
        y0,
        x1 - radius + k,
        y0,
        x1,
        y0 + radius - k,
        x1,
        y0 + radius,
        x1,
        y1 - radius,
        x1,
        y1 - radius + k,
        x1 - radius + k,
        y1,
        x1 - radius,
        y1,
        x0 + radius,
        y1,
        x0 + radius - k,
        y1,
        x0,
        y1 - radius + k,
        x0,
        y1 - radius,
        x0,
        y0 + radius,
        x0,
        y0 + radius - k,
        x0 + radius - k,
        y0,
        x0 + radius,
        y0
    );
}

/// Text whose vertical middle is at `y` (the y axis points down; the text matrix flips the
/// glyphs back upright). `font`: F1 Helvetica, F2 Helvetica-Bold, F3 Courier. With embedded
/// fonts (text beyond Latin-1), every text is set in them, in the matching style.
#[allow(clippy::too_many_arguments)]
fn text_at(
    out: &mut String,
    unicode: &mut Option<PdfFonts>,
    x: f32,
    y: f32,
    font: &str,
    size: f32,
    color: egui::Color32,
    text: &str,
) {
    if let Some(fonts) = unicode.as_mut() {
        let style = match font {
            "F2" => TextStyle::Bold,
            "F3" => TextStyle::Mono,
            _ => TextStyle::Regular,
        };
        let _ = writeln!(
            out,
            "BT {} rg 1 0 0 -1 {x:.2} {:.2} Tm {}ET",
            rgb(color),
            y + size * 0.35,
            fonts.show(text, size, style, &rgb(color))
        );
        return;
    }
    let _ = writeln!(
        out,
        "BT /{font} {size} Tf {} rg 1 0 0 -1 {x:.2} {:.2} Tm {} Tj ET",
        rgb(color),
        y + size * 0.35,
        pdf_string(text)
    );
}

/// A table's title, with its schema when asked.
fn table_title(table: &ErTable, show_schema: bool) -> String {
    match &table.definition.schema_name {
        Some(schema) if show_schema => format!("{schema}.{}", table.definition.name),
        _ => table.definition.name.clone(),
    }
}

fn type_text(column: &gogosql_abstractions::ColumnDefinition) -> String {
    if column.is_nullable {
        column.type_name.to_lowercase()
    } else {
        format!("{} *", column.type_name.to_lowercase())
    }
}

/// Whether some text of the diagram is beyond Latin-1 (WinAnsi), needing an embedded font.
fn needs_unicode_font(picture: &ErPicture<'_>) -> bool {
    let wide = |s: &str| s.chars().any(|c| c as u32 > 0xff);
    picture.texts().any(wide)
        || picture.tables.iter().any(|t| {
            wide(&table_title(t, picture.show_schema))
                || t.definition
                    .columns
                    .iter()
                    .any(|c| wide(&c.name) || wide(&c.type_name))
        })
}

/// The fonts for a diagram with text beyond Latin-1; `None` when the PDF's own fonts do.
pub fn diagram_fonts(picture: &ErPicture<'_>) -> Option<PdfFonts> {
    if !needs_unicode_font(picture) {
        return None;
    }
    let mut texts = vec!["PKFK".to_string()];
    texts.extend(picture.texts().map(str::to_string));
    let mut types = Vec::new();
    for t in picture.tables {
        texts.push(table_title(t, picture.show_schema));
        for c in &t.definition.columns {
            texts.push(c.name.clone());
            types.push(type_text(c));
        }
    }
    PdfFonts::for_texts(&texts, &types)
}

/// The drawing operators of the whole diagram, in diagram pixels (y down).
fn diagram_ops(picture: &ErPicture<'_>, unicode: &mut Option<PdfFonts>) -> String {
    let mut out = String::new();
    let accent = rgb(P.accent);
    let _ = writeln!(out, "{accent} RG {accent} rg 1.4 w");
    picture.curves(|[a, b, c, d], ends| {
        let _ = writeln!(
            out,
            "{:.2} {:.2} m {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c S",
            a.x, a.y, b.x, b.y, c.x, c.y, d.x, d.y
        );
        if let Some((ends, optional)) = ends {
            super::er_diagram::notation_marks(
                picture.view.notation,
                ends,
                optional,
                10.0,
                |mark| mark_ops(&mut out, mark),
            );
        }
    });
    let show_schema = picture.show_schema;
    for table in picture.tables {
        let r = table.rect();
        // The width is set with each box: a bold title drawn with a stroked face changes the
        // line width (graphics state outlives the text object), and the next border must not
        // inherit it.
        let _ = write!(out, "0.8 w {} rg {} RG ", rgb(P.card), rgb(P.border));
        rounded_rect(&mut out, r, 6.0);
        let _ = writeln!(out, "B");
        let _ = writeln!(
            out,
            "{} rg {:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c {:.2} {:.2} l \
             {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c h f",
            rgb(picture.header_color(table)),
            r.left(),
            r.top() + HEADER,
            r.left(),
            r.top() + 6.0,
            r.left(),
            r.top() + 2.7,
            r.left() + 2.7,
            r.top(),
            r.left() + 6.0,
            r.top(),
            r.right() - 6.0,
            r.top(),
            r.right() - 2.7,
            r.top(),
            r.right(),
            r.top() + 2.7,
            r.right(),
            r.top() + 6.0,
        );
        let _ = writeln!(
            out,
            "{:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} l h f",
            r.right(),
            r.top() + 6.0,
            r.right(),
            r.top() + HEADER,
            r.left(),
            r.top() + HEADER
        );
        let title = table_title(table, show_schema);
        text_at(
            &mut out,
            unicode,
            r.left() + 10.0,
            r.top() + HEADER / 2.0,
            "F2",
            13.0,
            P.text,
            &title,
        );
        for (i, column) in table.definition.columns.iter().enumerate() {
            let y = r.top() + HEADER + (i as f32 + 0.5) * ROW;
            let is_fk = table.is_fk_column(&column.name);
            if column.is_primary_key {
                text_at(
                    &mut out,
                    unicode,
                    r.left() + 4.0,
                    y,
                    "F2",
                    8.0,
                    P.primary_key,
                    "PK",
                );
            } else if is_fk {
                text_at(
                    &mut out,
                    unicode,
                    r.left() + 4.0,
                    y,
                    "F2",
                    8.0,
                    P.foreign_key,
                    "FK",
                );
            }
            let (font, color) = (
                if column.is_primary_key { "F2" } else { "F1" },
                if column.is_nullable { P.muted } else { P.text },
            );
            text_at(
                &mut out,
                unicode,
                r.left() + 22.0,
                y,
                font,
                12.0,
                color,
                &column.name,
            );
            let type_text = type_text(column);
            // Courier is 0.6 em a glyph, so the right edge is exact.
            let width = match unicode.as_ref() {
                Some(f) => f.width(&type_text, 10.0, TextStyle::Mono),
                None => type_text.chars().count() as f32 * 10.0 * 0.6,
            };
            text_at(
                &mut out,
                unicode,
                r.right() - 8.0 - width,
                y,
                "F3",
                10.0,
                P.muted,
                &type_text,
            );
        }
    }
    // Notes: cards over the boxes, their text cut at the card's edge as on screen.
    for note in &picture.view.notes {
        let r = super::er_diagram::note_rect(note);
        let _ = write!(
            out,
            "0.8 w {} rg {} RG ",
            rgb(P.note_fill),
            rgb(P.note_stroke)
        );
        rounded_rect(&mut out, r, 4.0);
        let _ = writeln!(out, "B");
        let _ = writeln!(
            out,
            "q {:.2} {:.2} {:.2} {:.2} re W n",
            r.left(),
            r.top(),
            r.width(),
            r.height()
        );
        text_at(
            &mut out,
            unicode,
            r.left() + 6.0,
            r.top() + 6.0 + 6.0,
            "F1",
            12.0,
            P.note_text,
            &note.text,
        );
        let _ = writeln!(out, "Q");
    }
    out
}

/// One notation mark as PDF operators (stroke and fill colours already set to the accent).
fn mark_ops(out: &mut String, mark: Mark) {
    match mark {
        Mark::Line(a, b) => {
            let _ = writeln!(out, "{:.2} {:.2} m {:.2} {:.2} l S", a.x, a.y, b.x, b.y);
        }
        Mark::Circle {
            center,
            radius,
            filled,
        } => {
            // Four Bézier quarters.
            let k = radius * 0.5523;
            let (x, y, r) = (center.x, center.y, radius);
            let _ = writeln!(
                out,
                "{:.2} {y:.2} m {:.2} {:.2} {:.2} {:.2} {x:.2} {:.2} c \
                 {:.2} {:.2} {:.2} {:.2} {:.2} {y:.2} c \
                 {:.2} {:.2} {:.2} {:.2} {x:.2} {:.2} c \
                 {:.2} {:.2} {:.2} {:.2} {:.2} {y:.2} c h {}",
                x + r,
                x + r,
                y + k,
                x + k,
                y + r,
                y + r,
                x - k,
                y + r,
                x - r,
                y + k,
                x - r,
                x - r,
                y - k,
                x - k,
                y - r,
                y - r,
                x + k,
                y - r,
                x + r,
                y - k,
                x + r,
                if filled { "f" } else { "S" }
            );
        }
        Mark::Diamond(p) => {
            let _ = writeln!(
                out,
                "{:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} l {:.2} {:.2} l h S",
                p[0].x, p[0].y, p[1].x, p[1].y, p[2].x, p[2].y, p[3].x, p[3].y
            );
        }
    }
}

/// Drawing written once in a PDF and placed by every page (`/D Do`): a Form XObject, so a
/// diagram tiled over many pages is not copied into each of them.
pub struct PdfForm<'a> {
    /// The drawing's operators.
    pub content: &'a str,
    /// Its bounding box, in its own coordinates.
    pub bbox: [f32; 4],
}

/// A PDF of the pages' content streams, all of one size, with the three base fonts and, when
/// given, the embedded ones (F4 on) and a drawing the pages share (see [`PdfForm`]).
pub fn pdf_document(
    pages: &[String],
    form: Option<PdfForm<'_>>,
    width: f32,
    height: f32,
    unicode: Option<&PdfFonts>,
) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = Vec::new();
    let first_page = 6;
    let form_number = first_page + 2 * pages.len();
    let first_font = form_number + usize::from(form.is_some());
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", first_page + 2 * i))
        .collect();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.push(
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        )
        .into_bytes(),
    );
    for font in ["Helvetica", "Helvetica-Bold", "Courier"] {
        objects.push(
            format!(
                "<< /Type /Font /Subtype /Type1 /BaseFont /{font} /Encoding /WinAnsiEncoding >>"
            )
            .into_bytes(),
        );
    }
    let embedded = unicode.map(PdfFonts::embedded).unwrap_or_default();
    let mut font_objects = Vec::new();
    let mut resources = String::new();
    for (name, font) in &embedded {
        let (names, objs) = font.pdf_objects(name, first_font + font_objects.len());
        for (name, number) in names {
            let _ = write!(resources, " /{name} {number} 0 R");
        }
        font_objects.extend(objs);
    }
    let fonts = format!("/Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R{resources} >>");
    let xobject = if form.is_some() {
        format!(" /XObject << /D {form_number} 0 R >>")
    } else {
        String::new()
    };
    for (i, content) in pages.iter().enumerate() {
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width:.2} {height:.2}] \
                 /Resources << {fonts}{xobject} >> /Contents {} 0 R >>",
                first_page + 2 * i + 1
            )
            .into_bytes(),
        );
        objects.push(super::pdf_font::stream_object("", content.as_bytes()));
    }
    if let Some(form) = form {
        let [x0, y0, x1, y1] = form.bbox;
        objects.push(super::pdf_font::stream_object(
            &format!(
                "/Type /XObject /Subtype /Form /BBox [{x0:.2} {y0:.2} {x1:.2} {y1:.2}] \
                 /Resources << {fonts} >>"
            ),
            form.content.as_bytes(),
        ));
    }
    objects.extend(font_objects);
    let mut out = b"%PDF-1.4\n".to_vec();
    out.extend_from_slice(b"%\xe2\xe3\xcf\xd3\n");
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(object);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let mut tail = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for offset in offsets {
        let _ = writeln!(tail, "{offset:010} 00000 n ");
    }
    let _ = write!(
        tail,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    );
    out.extend_from_slice(tail.as_bytes());
    out
}

/// The diagram as a PDF laid out by `settings`.
pub fn to_pdf(picture: &ErPicture<'_>, settings: &PrintSettings) -> Vec<u8> {
    to_pdf_with_fonts(picture, settings, diagram_fonts(picture))
}

/// [`to_pdf`] with the fonts already chosen by [`diagram_fonts`] (the print dialog works them
/// out in the background when it opens, and the job reuses them).
pub fn to_pdf_with_fonts(
    picture: &ErPicture<'_>,
    settings: &PrintSettings,
    fonts: Option<PdfFonts>,
) -> Vec<u8> {
    let bounds = picture.bounds();
    let plan = plan_pages(bounds.width(), bounds.height(), settings);
    let mut unicode = fonts;
    let ops = diagram_ops(picture, &mut unicode);
    let (pw, ph) = plan.printable();
    // The diagram is written once; each page clips and moves it into place.
    let form = PdfForm {
        content: &ops,
        bbox: [
            bounds.min.x - 1.0,
            bounds.min.y - 1.0,
            bounds.max.x + 1.0,
            bounds.max.y + 1.0,
        ],
    };
    let pages: Vec<String> = plan
        .tiles()
        .into_iter()
        .map(|(ox, oy)| {
            let s = plan.scale;
            let (tx, ty) = (bounds.min.x + ox, bounds.min.y + oy);
            format!(
                "q {MARGIN_PT:.2} {MARGIN_PT:.2} {pw:.2} {ph:.2} re W n\n\
                 {s:.5} 0 0 {:.5} {:.3} {:.3} cm\n/D Do\nQ",
                -s,
                MARGIN_PT - tx * s,
                plan.page_height - MARGIN_PT + ty * s
            )
        })
        .collect();
    pdf_document(
        &pages,
        Some(form),
        plan.page_width,
        plan.page_height,
        unicode.as_ref(),
    )
}

// ---- printing -----------------------------------------------------------------------------

/// What happened to a print request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintRoute {
    /// Queued on the default printer through this command.
    Spooled(&'static str),
    /// No spooler: the PDF was opened in the viewer, to print from there.
    Opened,
    /// Handed to the PDF application's own "print" verb (Windows without SumatraPDF), which
    /// prints one copy: `copies_ignored` when more were asked for.
    Shell { copies_ignored: bool },
}

/// A helper program run in the background: on Windows it opens no console window over the
/// application.
fn quiet_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// What the "print" verb route did with `copies` (it always prints one).
pub fn shell_route(copies: u32) -> PrintRoute {
    PrintRoute::Shell {
        copies_ignored: copies > 1,
    }
}

/// The printers `lpstat -a` lists (`<name> accepting requests since …`).
pub fn parse_lpstat(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

/// The printers `Get-Printer | Select-Object -ExpandProperty Name` lists, one a line.
pub fn parse_printer_names(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// The installed printers (empty when they cannot be listed).
pub fn list_printers() -> Vec<String> {
    #[cfg(windows)]
    let output = quiet_command("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "Get-Printer | Select-Object -ExpandProperty Name",
        ])
        .output();
    #[cfg(not(windows))]
    let output = quiet_command("lpstat").arg("-a").output();
    match output {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            if cfg!(windows) {
                parse_printer_names(&text)
            } else {
                parse_lpstat(&text)
            }
        }
        _ => Vec::new(),
    }
}

/// What a spooler that ran and failed leads to: with a printer named, the failure is the
/// answer (`Some`); with none (no default destination, typically) the next spooler and then
/// the viewer are tried, since the viewer can still print (`None`).
pub fn spooler_failure(printer: Option<&str>, spooler: &str, message: &str) -> Option<String> {
    printer.map(|_| format!("{spooler}: {message}"))
}

/// The arguments of `lp` (or `lpr`) for a printer (`None`: the default one) and copies.
pub fn spooler_args(spooler: &str, printer: Option<&str>, copies: u32, path: &Path) -> Vec<String> {
    let mut args = Vec::new();
    let copies = copies.max(1);
    if spooler == "lp" {
        if let Some(p) = printer {
            args.extend(["-d".to_string(), p.to_string()]);
        }
        args.extend(["-n".to_string(), copies.to_string()]);
    } else {
        if let Some(p) = printer {
            args.push(format!("-P{p}"));
        }
        args.push(format!("-#{copies}"));
    }
    args.push(path.display().to_string());
    args
}

/// Temporary PDFs a viewer or the Windows shell still reads; deleted on exit.
static TEMP_FILES: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());

/// SumatraPDF's command line printing `copies` copies of `path` to `printer` (`None`: the
/// default one), silently.
pub fn sumatra_args(printer: Option<&str>, copies: u32, path: &Path) -> Vec<String> {
    let mut args = match printer {
        Some(p) => vec!["-print-to".to_string(), p.to_string()],
        None => vec!["-print-to-default".to_string()],
    };
    args.extend([
        "-print-settings".to_string(),
        format!("{}x", copies.max(1)),
        "-silent".to_string(),
        path.display().to_string(),
    ]);
    args
}

/// SumatraPDF's executable: on the PATH or where its installer puts it.
#[cfg(windows)]
fn sumatra_exe() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join("SumatraPDF.exe"))
                .collect()
        })
        .unwrap_or_default();
    for var in ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = std::env::var_os(var) {
            candidates.push(PathBuf::from(dir).join("SumatraPDF").join("SumatraPDF.exe"));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Deletes the temporary PDFs that could not be deleted when printed (call on exit).
pub fn delete_temp_files() {
    for path in TEMP_FILES.lock().drain(..) {
        let _ = std::fs::remove_file(path);
    }
}

/// Sends a PDF file to the system's printing: to `printer` (`None`: the default), `copies`
/// times. A file the spooler has queued is deleted at once (the spooler keeps its own copy);
/// one handed to a viewer or the shell is deleted on exit.
pub fn print_file(path: &Path, printer: Option<&str>, copies: u32) -> Result<PrintRoute, String> {
    let route = print_file_inner(path, printer, copies);
    match &route {
        Ok(PrintRoute::Spooled(_)) => {
            let _ = std::fs::remove_file(path);
        }
        Err(_) => {
            let _ = std::fs::remove_file(path);
        }
        _ => TEMP_FILES.lock().push(path.to_path_buf()),
    }
    route
}

fn print_file_inner(path: &Path, printer: Option<&str>, copies: u32) -> Result<PrintRoute, String> {
    #[cfg(windows)]
    {
        // SumatraPDF, when installed, prints silently with a real copy count.
        if let Some(sumatra) = sumatra_exe() {
            let status = quiet_command(sumatra)
                .args(sumatra_args(printer, copies, path))
                .status()
                .map_err(|e| e.to_string())?;
            if status.success() {
                return Ok(PrintRoute::Spooled("SumatraPDF"));
            }
        }
        // Otherwise ShellExecute's "print" / "printto" verb, through PowerShell's Start-Process.
        let quoted = path.display().to_string().replace('\'', "''");
        let command = match printer {
            Some(p) => format!(
                "Start-Process -FilePath '{quoted}' -Verb PrintTo -ArgumentList '\"{}\"'",
                p.replace('\'', "''").replace('"', "")
            ),
            None => format!("Start-Process -FilePath '{quoted}' -Verb Print"),
        };
        // The verb prints one copy: run once, and say so when more were asked for.
        let status = quiet_command("powershell")
            .args(["-NoProfile", "-Command", &command])
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("Start-Process -Verb Print: {status}"));
        }
        Ok(shell_route(copies))
    }
    #[cfg(not(windows))]
    {
        for spooler in ["lp", "lpr"] {
            let args = spooler_args(spooler, printer, copies, path);
            match quiet_command(spooler).args(&args).output() {
                Ok(output) if output.status.success() => return Ok(PrintRoute::Spooled(spooler)),
                Ok(output) => {
                    let message = String::from_utf8_lossy(&output.stderr);
                    if let Some(error) = spooler_failure(printer, spooler, message.trim()) {
                        return Err(error);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        std::process::Command::new(opener)
            .arg(path)
            .spawn()
            .map(|_| PrintRoute::Opened)
            .map_err(|e| e.to_string())
    }
}

// ---- the dialog ---------------------------------------------------------------------------

/// Print… (`print`) or Export PDF… (not `print`): the page settings, then the action.
pub struct PrintPanel {
    pub print: bool,
    settings: PrintSettings,
    percent: u32,
    save_dialog: Option<PendingDialog>,
    /// The printers, listed in the background; `None` while listing.
    printers: Option<Vec<String>>,
    printers_rx: Option<std::sync::mpsc::Receiver<Vec<String>>>,
    /// The chosen printer; empty for the default one.
    printer: String,
    copies: u32,
    /// Salts the window's and widgets' ids, so two diagrams' dialogs never share state.
    salt: egui::Id,
    /// The fonts for the diagram's text, chosen in the background when the window opens
    /// (reading font files can take seconds): `None` until they arrive, then handed to the job.
    fonts: Option<Option<PdfFonts>>,
    fonts_rx: Option<std::sync::mpsc::Receiver<Option<PdfFonts>>>,
    /// The diagram version the fonts were chosen for.
    fonts_version: Option<u64>,
    /// The characters no font found can draw, once the fonts are chosen.
    missing: Option<Vec<char>>,
    /// The PDF being built, written and spooled in the background.
    job: Option<crate::tasks::Pending<JobDone>>,
}

/// What a finished print or export job did.
enum JobDone {
    Exported(PathBuf),
    Printed(PrintRoute, PathBuf),
}

/// What a print or export job needs, copied so it can run off the interface thread.
struct JobInput {
    tables: Vec<ErTable>,
    relations: Vec<Relation>,
    view: ErView,
    show_schema: bool,
    settings: PrintSettings,
    /// The fonts the dialog chose; `None` when it has none, and the job chooses them.
    fonts: Option<Option<PdfFonts>>,
}

impl JobInput {
    fn pdf(self) -> Vec<u8> {
        let picture = ErPicture {
            tables: &self.tables,
            relations: &self.relations,
            view: &self.view,
            show_schema: self.show_schema,
        };
        let fonts = self.fonts.unwrap_or_else(|| diagram_fonts(&picture));
        to_pdf_with_fonts(&picture, &self.settings, fonts)
    }
}

impl PrintPanel {
    /// `salt`: the document's id, so each diagram's dialog keeps its own state.
    pub fn new(print: bool, salt: egui::Id) -> Self {
        Self {
            print,
            salt,
            fonts: None,
            fonts_rx: None,
            fonts_version: None,
            settings: PrintSettings::default(),
            percent: 100,
            save_dialog: None,
            printers: None,
            printers_rx: print.then(|| {
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let _ = tx.send(list_printers());
                });
                rx
            }),
            printer: String::new(),
            copies: 1,
            missing: None,
            job: None,
        }
    }

    fn job_input(&mut self, picture: &ErPicture<'_>) -> JobInput {
        JobInput {
            tables: picture.tables.to_vec(),
            relations: picture.relations.to_vec(),
            view: picture.view.clone(),
            show_schema: picture.show_schema,
            settings: self.settings,
            fonts: self.fonts.take(),
        }
    }

    /// Starts choosing the fonts on the first frame, and takes them when they arrive.
    /// The diagram's texts changed since the fonts were chosen (`version` moved on): they are
    /// chosen again.
    fn poll_fonts(&mut self, ctx: &egui::Context, picture: &ErPicture<'_>, version: u64) {
        if self.fonts_version != Some(version) {
            self.fonts_version = Some(version);
            self.fonts = None;
            self.fonts_rx = None;
            self.missing = None;
        }
        if self.missing.is_some() {
            return;
        }
        let rx = self.fonts_rx.get_or_insert_with(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            let tables = picture.tables.to_vec();
            let view = picture.view.clone();
            let show_schema = picture.show_schema;
            std::thread::spawn(move || {
                let _ = tx.send(diagram_fonts(&ErPicture {
                    tables: &tables,
                    relations: &[],
                    view: &view,
                    show_schema,
                }));
            });
            rx
        });
        match rx.try_recv() {
            Ok(fonts) => {
                self.missing = Some(
                    fonts
                        .as_ref()
                        .map(|f| f.missing.clone())
                        .unwrap_or_default(),
                );
                self.fonts = Some(fonts);
                self.fonts_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            // The thread died: the job chooses the fonts itself.
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.missing = Some(Vec::new());
                self.fonts_rx = None;
            }
        }
    }

    /// Draws the window; `false` once it is done (after its print or export job finished).
    /// `version`: bumped by the diagram whenever a text it draws changes, so the fonts follow.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        state: &AppState,
        picture: &ErPicture<'_>,
        version: u64,
        file_stem: &str,
    ) -> bool {
        if let Some(dialog) = &self.save_dialog {
            let Some(answer) = dialog.poll() else {
                ctx.request_repaint_after(Duration::from_millis(100));
                return true;
            };
            self.save_dialog = None;
            let Some(path) = answer else {
                return true;
            };
            let input = self.job_input(picture);
            let descriptor = BackgroundTaskDescriptor::new("Er_ExportPdf")
                .category(BackgroundTaskCategory::Export);
            self.job = Some(state.spawn(descriptor, move |_, _| {
                gogosql_persistence::write_atomic(&path, &input.pdf())?;
                Ok(JobDone::Exported(path))
            }));
            return true;
        }
        if let Some(job) = &self.job {
            let Some(outcome) = job.poll() else {
                ctx.request_repaint_after(Duration::from_millis(100));
                return true;
            };
            self.job = None;
            // A failure was reported, with its code, by the task service.
            match outcome {
                Ok(JobDone::Exported(path)) => state.notify(
                    Notification::new("Er_ExportedTitle", NotificationSeverity::Success)
                        .message("Er_Exported", &[&path.display()])
                        .dismiss_after(Duration::from_secs(5)),
                ),
                Ok(JobDone::Printed(PrintRoute::Spooled(by), _)) => state.notify(
                    Notification::new("Er_PrintedTitle", NotificationSeverity::Success)
                        .message("Er_Printed", &[&by])
                        .dismiss_after(Duration::from_secs(5)),
                ),
                Ok(JobDone::Printed(PrintRoute::Shell { copies_ignored }, _)) => {
                    state.notify(if copies_ignored {
                        Notification::new("Er_PrintedTitle", NotificationSeverity::Warning)
                            .message("Er_PrintCopiesIgnored", &[&self.copies])
                            .dismiss_after(Duration::from_secs(8))
                    } else {
                        Notification::new("Er_PrintedTitle", NotificationSeverity::Success)
                            .message("Er_Printed", &[&"ShellExecute"])
                            .dismiss_after(Duration::from_secs(5))
                    })
                }
                Ok(JobDone::Printed(PrintRoute::Opened, path)) => state.notify(
                    Notification::new("Er_PrintedTitle", NotificationSeverity::Information)
                        .message("Er_PrintOpened", &[&path.display()])
                        .dismiss_after(Duration::from_secs(8)),
                ),
                Err(_) => {}
            }
            return false;
        }
        if let Some(rx) = &self.printers_rx {
            match rx.try_recv() {
                Ok(list) => {
                    self.printers = Some(list);
                    self.printers_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
                Err(_) => self.printers_rx = None,
            }
        }
        self.poll_fonts(ctx, picture, version);
        // Escape closes the window, as its close button does.
        let mut open = !ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut go = false;
        let title = if self.print {
            t("Er_Print")
        } else {
            t("Er_ExportPdf")
        };
        egui::Window::new(title)
            .id(self.salt.with("er_print_panel"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .open(&mut open)
            .show(ctx, |ui| {
                egui::Grid::new(self.salt.with("er_print_grid"))
                    .num_columns(2)
                    .spacing(vec2(12.0, 8.0))
                    .show(ui, |ui| {
                        ui.label(t("Er_PrintPaper"));
                        ui.horizontal(|ui| {
                            for paper in Paper::ALL {
                                ui.radio_value(&mut self.settings.paper, paper, paper.label());
                            }
                        });
                        ui.end_row();
                        ui.label(t("Er_PrintOrientation"));
                        ui.horizontal(|ui| {
                            for (o, key) in [
                                (Orientation::Auto, "Er_PrintAuto"),
                                (Orientation::Portrait, "Er_PrintPortrait"),
                                (Orientation::Landscape, "Er_PrintLandscape"),
                            ] {
                                ui.radio_value(&mut self.settings.orientation, o, t(key));
                            }
                        });
                        ui.end_row();
                        ui.label(t("Er_PrintScale"));
                        ui.vertical(|ui| {
                            let fit = matches!(self.settings.fit, PageFit::FitToPage);
                            if ui.radio(fit, t("Er_PrintFit")).clicked() {
                                self.settings.fit = PageFit::FitToPage;
                            }
                            ui.horizontal(|ui| {
                                let tile = ui.radio(!fit, t("Er_PrintTile"));
                                if tile.clicked() {
                                    self.settings.fit = PageFit::Tile {
                                        percent: self.percent,
                                    };
                                }
                                // Named by the radio for screen readers (they had no name).
                                let slider = ui
                                    .add_enabled(
                                        !fit,
                                        egui::Slider::new(&mut self.percent, 25..=200).suffix(" %"),
                                    )
                                    .labelled_by(tile.id);
                                if slider.changed() {
                                    self.settings.fit = PageFit::Tile {
                                        percent: self.percent,
                                    };
                                }
                            });
                        });
                        ui.end_row();
                        if self.print {
                            ui.label(t("Er_PrintPrinter"));
                            let default = t("Er_PrintDefaultPrinter");
                            let printers =
                                egui::ComboBox::from_id_salt(self.salt.with("er_print_printer"))
                                    .width(240.0)
                                    .selected_text(if self.printer.is_empty() {
                                        default.to_string()
                                    } else {
                                        self.printer.clone()
                                    })
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.printer,
                                            String::new(),
                                            default,
                                        );
                                        for p in self.printers.iter().flatten() {
                                            ui.selectable_value(&mut self.printer, p.clone(), p);
                                        }
                                    });
                            widgets::name_combo(&printers.response, t("Er_PrintPrinter"));
                            ui.end_row();
                            let copies_label = ui.label(t("Er_PrintCopies"));
                            ui.add(egui::DragValue::new(&mut self.copies).range(1..=99))
                                .labelled_by(copies_label.id);
                            ui.end_row();
                        }
                    });
                let bounds = picture.bounds();
                let plan = plan_pages(bounds.width(), bounds.height(), &self.settings);
                widgets::hint(
                    ui,
                    tf(
                        "Er_PrintPages",
                        &[
                            &plan.pages(),
                            &plan.columns,
                            &plan.rows,
                            &((plan.scale / PX_TO_PT * 100.0).round()),
                        ],
                    ),
                );
                let checking = self.missing.is_none();
                if checking {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        widgets::hint(ui, t("Er_PrintCheckingFonts"));
                    });
                }
                let missing = self.missing.as_deref().unwrap_or_default();
                if !missing.is_empty() {
                    let list: String = missing
                        .iter()
                        .take(40)
                        .map(|c| c.to_string())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let more = if missing.len() > 40 { " …" } else { "" };
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(tf(
                                "Er_PrintMissingGlyphs",
                                &[&missing.len(), &format!("{list}{more}")],
                            ))
                            .color(crate::theme::Palette::of(ui.ctx()).warning),
                        )
                        .wrap(),
                    );
                }
                ui.add_space(6.0);
                let label = if self.print {
                    t("Er_PrintGo")
                } else {
                    t("Er_ExportPdf")
                };
                if ui
                    .add_enabled_ui(!checking, |ui| {
                        widgets::button(ui, Some(crate::icons::EXPORT), label)
                    })
                    .inner
                    .clicked()
                {
                    go = true;
                }
            });
        if go {
            if self.print {
                let input = self.job_input(picture);
                let path = print_path(file_stem);
                let printer = Some(self.printer.clone()).filter(|p| !p.is_empty());
                let copies = self.copies;
                let descriptor = BackgroundTaskDescriptor::new("Er_PrintGo")
                    .category(BackgroundTaskCategory::Export);
                self.job = Some(state.spawn(descriptor, move |_, _| {
                    gogosql_persistence::write_atomic(&path, &input.pdf())?;
                    let route = print_file(&path, printer.as_deref(), copies).map_err(|e| {
                        GgsError::detailed(
                            ErrorDetail::new("Er_PrintFailed")
                                .code("GGS-ER-0001")
                                .technical(e),
                        )
                    })?;
                    Ok(JobDone::Printed(route, path))
                }));
                return true;
            }
            self.save_dialog = Some(file_dialogs::save_file(
                ctx,
                DialogPurpose::Other("er-pdf".into()),
                t("Er_ExportPdf").to_string(),
                format!("{file_stem}.pdf"),
                vec![("PDF".into(), vec!["pdf".into()])],
            ));
            return true;
        }
        open
    }
}

/// Where the PDF sent to the printer is written (deleted once queued, or on exit).
fn print_path(stem: &str) -> PathBuf {
    let safe: String = stem
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    // Unique per process and per print: two prints in a row, or two instances, never write
    // over (or delete) a file a viewer is still reading.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("gogosql-er-{safe}-{}-{n}.pdf", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture of `tables` alone, with the default view.
    fn pic(tables: &[ErTable]) -> ErPicture<'_> {
        ErPicture {
            tables,
            relations: &[],
            view: Box::leak(Box::default()),
            show_schema: false,
        }
    }
    use egui::pos2;

    fn settings(paper: Paper, orientation: Orientation, fit: PageFit) -> PrintSettings {
        PrintSettings {
            paper,
            orientation,
            fit,
        }
    }

    #[test]
    fn without_a_named_printer_a_spooler_failure_falls_through_to_the_viewer() {
        assert_eq!(
            spooler_failure(None, "lp", "lp: Error - no default destination available."),
            None
        );
        assert_eq!(
            spooler_failure(Some("office"), "lpr", "lpr: unknown printer"),
            Some("lpr: lpr: unknown printer".to_string())
        );
    }

    #[test]
    fn every_print_writes_its_own_file() {
        assert_ne!(print_path("diagram"), print_path("diagram"));
    }

    #[test]
    fn fit_to_page_uses_one_page_and_only_shrinks() {
        let plan = plan_pages(
            4000.0,
            1000.0,
            &settings(Paper::A4, Orientation::Auto, PageFit::FitToPage),
        );
        assert_eq!(plan.pages(), 1);
        assert!(
            plan.page_width > plan.page_height,
            "auto turns a wide diagram landscape"
        );
        assert!((plan.scale - (841.89 - 2.0 * MARGIN_PT) / 4000.0).abs() < 1e-4);
        let small = plan_pages(
            100.0,
            100.0,
            &settings(Paper::A4, Orientation::Auto, PageFit::FitToPage),
        );
        assert_eq!(small.scale, PX_TO_PT);
        assert!(small.page_height > small.page_width);
    }

    #[test]
    fn tiling_counts_the_pages_it_takes() {
        let s = settings(
            Paper::A4,
            Orientation::Portrait,
            PageFit::Tile { percent: 100 },
        );
        let (pw, ph) = (595.28 - 2.0 * MARGIN_PT, 841.89 - 2.0 * MARGIN_PT);
        // Exactly two pages wide at 100%, a bit more than one page tall.
        let plan = plan_pages(2.0 * pw / PX_TO_PT, ph / PX_TO_PT + 10.0, &s);
        assert_eq!((plan.columns, plan.rows), (2, 2));
        let tiles = plan.tiles();
        assert_eq!(tiles.len(), 4);
        assert_eq!(tiles[0], (0.0, 0.0));
        assert!((tiles[1].0 - pw / PX_TO_PT).abs() < 1e-3 && tiles[1].1 == 0.0);
        assert!((tiles[2].1 - ph / PX_TO_PT).abs() < 1e-3 && tiles[2].0 == 0.0);
        let half = plan_pages(
            2.0 * pw / PX_TO_PT,
            ph / PX_TO_PT + 10.0,
            &settings(
                Paper::A4,
                Orientation::Portrait,
                PageFit::Tile { percent: 50 },
            ),
        );
        assert_eq!((half.columns, half.rows), (1, 1));
    }

    /// A diagram tiled over many pages is written once, as a Form XObject each page places.
    #[test]
    fn a_tiled_diagram_is_written_once() {
        let mut table = sample(
            "orders",
            &[("id", "integer", true), ("note", "text", false)],
        );
        table.position = egui::Pos2::new(1500.0, 1500.0);
        let other = sample("customers", &[("id", "integer", true)]);
        let s = settings(
            Paper::A4,
            Orientation::Portrait,
            PageFit::Tile { percent: 400 },
        );
        let pdf = to_pdf(&pic(&[table, other]), &s);
        let text = String::from_utf8_lossy(&pdf);
        let pages = text.matches("/Type /Page ").count();
        assert!(pages > 4, "{pages} pages");
        assert_eq!(text.matches("/Subtype /Form").count(), 1);
        assert_eq!(text.matches("/D Do").count(), pages);
    }

    #[test]
    fn the_pdf_is_well_formed() {
        let pdf = pdf_document(
            &["0 0 m 10 10 l S".into(), "".into()],
            None,
            595.0,
            842.0,
            None,
        );
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.starts_with("%PDF-1.4"));
        assert!(text.contains("/Count 2"));
        assert!(text.trim_end().ends_with("%%EOF"));
        // Every xref offset points at its object.
        let xref = text.find("xref\n").unwrap();
        let start: usize = text[text.find("startxref\n").unwrap() + 10..]
            .lines()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(start, pdf.len() - text[xref..].len());
        for (i, line) in text[xref..].lines().skip(3).take(9).enumerate() {
            let offset: usize = line[..10].parse().unwrap();
            assert!(pdf[offset..].starts_with(format!("{} 0 obj", i + 1).as_bytes()));
        }
    }

    #[test]
    fn printers_are_listed_from_lpstat_and_powershell() {
        let lpstat =
            "HP_LaserJet accepting requests since Mon 01 Jan\nPDF accepting requests since x\n";
        assert_eq!(parse_lpstat(lpstat), ["HP_LaserJet", "PDF"]);
        assert_eq!(
            parse_printer_names("Microsoft Print to PDF\r\n\r\nOneNote\r\n"),
            ["Microsoft Print to PDF", "OneNote"]
        );
    }

    #[test]
    fn spooler_arguments_name_the_printer_and_copies() {
        let p = Path::new("/tmp/x.pdf");
        assert_eq!(
            spooler_args("lp", Some("HP"), 2, p),
            ["-d", "HP", "-n", "2", "/tmp/x.pdf"]
        );
        assert_eq!(spooler_args("lp", None, 0, p), ["-n", "1", "/tmp/x.pdf"]);
        assert_eq!(
            spooler_args("lpr", Some("HP"), 3, p),
            ["-PHP", "-#3", "/tmp/x.pdf"]
        );
    }

    #[test]
    fn sumatra_prints_copies_in_one_job() {
        let p = Path::new("C:/t/x.pdf");
        assert_eq!(
            sumatra_args(Some("HP"), 3, p),
            [
                "-print-to",
                "HP",
                "-print-settings",
                "3x",
                "-silent",
                "C:/t/x.pdf"
            ]
        );
        assert_eq!(
            sumatra_args(None, 0, p)[..3],
            ["-print-to-default", "-print-settings", "1x"]
        );
    }

    #[test]
    fn non_latin_text_embeds_a_font_with_a_to_unicode_map() {
        let table = ErTable {
            definition: gogosql_abstractions::TableDefinition {
                name: "заказы".into(),
                ..Default::default()
            },
            position: pos2(0.0, 0.0),
            rules: gogosql_sql::identifiers::IdentifierRules::CASE_INSENSITIVE,
        };
        let s = settings(Paper::A4, Orientation::Portrait, PageFit::FitToPage);
        let pdf = to_pdf(&pic(&[table]), &s);
        let text = String::from_utf8_lossy(&pdf);
        assert!(
            text.contains("/F4 "),
            "the text is set in the embedded font"
        );
        assert!(text.contains("/FontFile2"));
        assert!(text.contains("/ToUnicode"));
        assert!(text.contains("<0437>"), "з is mapped back to Unicode");
        assert!(!text.contains("(?"));
    }

    #[test]
    fn strings_are_escaped_for_winansi() {
        assert_eq!(pdf_string("a(b)\\"), "(a\\(b\\)\\\\)");
        assert_eq!(pdf_string("è€"), "(\\350?)");
    }

    #[test]
    fn a_diagram_becomes_tiled_pages() {
        let table = ErTable {
            definition: gogosql_abstractions::TableDefinition {
                name: "orders".into(),
                ..Default::default()
            },
            position: pos2(0.0, 0.0),
            rules: gogosql_sql::identifiers::IdentifierRules::CASE_INSENSITIVE,
        };
        let wide = ErTable {
            position: pos2(3000.0, 0.0),
            rules: gogosql_sql::identifiers::IdentifierRules::CASE_INSENSITIVE,
            ..table.clone()
        };
        let s = settings(
            Paper::A4,
            Orientation::Portrait,
            PageFit::Tile { percent: 100 },
        );
        let pdf = to_pdf(&pic(&[table, wide]), &s);
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("(orders) Tj"));
        assert!(!text.contains("/Count 1 "));
    }

    fn sample(name: &str, columns: &[(&str, &str, bool)]) -> ErTable {
        ErTable {
            definition: gogosql_abstractions::TableDefinition {
                name: name.into(),
                columns: columns
                    .iter()
                    .map(|(n, ty, pk)| {
                        let mut c = gogosql_abstractions::ColumnDefinition::new(*n, *ty);
                        c.is_primary_key = *pk;
                        c
                    })
                    .collect(),
                ..Default::default()
            },
            position: pos2(0.0, 0.0),
            rules: gogosql_sql::identifiers::IdentifierRules::CASE_INSENSITIVE,
        }
    }

    /// Latin, Cyrillic and CJK diagrams; with `GGS_PDF_OUT` set, written there to be checked
    /// with pdffonts and pdftotext.
    #[test]
    fn diagrams_in_three_scripts_embed_regular_bold_and_monospaced_fonts() {
        let s = settings(Paper::A4, Orientation::Portrait, PageFit::FitToPage);
        let cases = [
            (
                "latin",
                sample(
                    "Bestellung",
                    &[("id", "integer", true), ("Größe", "varchar(10)", false)],
                ),
            ),
            (
                "cyrillic",
                sample(
                    "заказы",
                    &[("номер", "integer", true), ("имя", "текст", false)],
                ),
            ),
            (
                "cjk",
                sample(
                    "顧客",
                    &[("编号", "integer", true), ("名前", "varchar(20)", false)],
                ),
            ),
        ];
        for (label, table) in cases {
            let pdf = to_pdf(&pic(std::slice::from_ref(&table)), &s);
            if let Some(dir) = std::env::var_os("GGS_PDF_OUT") {
                std::fs::write(PathBuf::from(dir).join(format!("{label}.pdf")), &pdf).unwrap();
            }
            let text = String::from_utf8_lossy(&pdf);
            if label == "latin" {
                // Latin-1 needs no embedded font.
                assert!(!text.contains("/F4 "), "{label}");
                continue;
            }
            let fonts = diagram_fonts(&pic(&[table])).expect("a font");
            assert!(text.contains("/F4 "), "{label}");
            if label == "cyrillic" {
                // The bundled IBM Plex Sans and monospace font cover Cyrillic: nothing is missing, the bold is
                // a real bold face and the types are set in the monospaced one.
                assert!(fonts.has_bold() && fonts.has_mono());
                assert!(text.contains("/F5 ") && text.contains("/F6 "));
                assert!(!text.contains("2 Tr"));
                assert!(fonts.missing.is_empty(), "{:?}", fonts.missing);
            }
        }
    }

    /// A diagram with more distinct CJK characters than one Type 3 font holds stays small and
    /// keeps every character searchable (when the system has a CJK font).
    #[test]
    fn a_large_cjk_diagram_stays_small() {
        let chars: Vec<char> = (0x4E00u32..0x4E00 + 600)
            .filter_map(char::from_u32)
            .collect();
        let columns: Vec<(String, &str, bool)> = chars
            .chunks(20)
            .map(|c| (c.iter().collect::<String>(), "integer", false))
            .collect();
        let columns: Vec<(&str, &str, bool)> = columns
            .iter()
            .map(|(n, t, k)| (n.as_str(), *t, *k))
            .collect();
        let table = sample("顧客", &columns);
        let fonts = diagram_fonts(&pic(std::slice::from_ref(&table))).expect("fonts");
        if !fonts.missing.is_empty() {
            return; // no CJK font installed
        }
        let s = settings(Paper::A4, Orientation::Portrait, PageFit::FitToPage);
        let pdf = to_pdf(&pic(std::slice::from_ref(&table)), &s);
        if let Some(dir) = std::env::var_os("GGS_PDF_OUT") {
            std::fs::write(PathBuf::from(dir).join("cjk-large.pdf"), &pdf).unwrap();
        }
        assert!(pdf.len() < 1_000_000, "{} bytes", pdf.len());
        let text = String::from_utf8_lossy(&pdf);
        if text.contains("/Type3") {
            assert!(
                text.contains("/F4_2 "),
                "600 glyphs take three Type 3 fonts"
            );
        }
    }

    #[test]
    fn characters_no_font_has_are_listed_as_missing() {
        let table = sample("заказы\u{2FFFD}", &[("id", "integer", true)]);
        let fonts = diagram_fonts(&pic(&[table])).expect("fonts");
        assert_eq!(fonts.missing, ['\u{2FFFD}']);
    }

    /// With `GGS_PDF_FONT` naming a font file (a CFF `.otf`, say) and `GGS_PDF_OUT` a directory,
    /// writes `custom.pdf` with every text set in that font, to be checked with pdffonts.
    #[test]
    fn a_chosen_font_file_is_embedded() {
        let (Some(font), Some(dir)) = (
            std::env::var_os("GGS_PDF_FONT"),
            std::env::var_os("GGS_PDF_OUT"),
        ) else {
            return;
        };
        let data = std::fs::read(font).unwrap();
        let face = super::super::pdf_font::UnicodeFont::new(data, 0).expect("a usable font");
        let mut fonts = Some(PdfFonts::from_faces(vec![face]));
        let table = sample(
            "顧客 заказы",
            &[
                ("编号 Größe", "integer", true),
                ("名前", "varchar(20)", false),
            ],
        );
        let ops = diagram_ops(&pic(std::slice::from_ref(&table)), &mut fonts);
        let page = format!("1 0 0 -1 30 800 cm\n{ops}");
        let pdf = pdf_document(&[page], None, 595.0, 842.0, fonts.as_ref());
        std::fs::write(PathBuf::from(dir).join("custom.pdf"), pdf).unwrap();
    }

    #[test]
    fn the_pdf_draws_the_views_colours_notation_and_notes() {
        let mut a = sample("orders", &[("id", "integer", false)]);
        let b = sample("customers", &[("id", "integer", false)]);
        a.position = egui::pos2(400.0, 0.0);
        let tables = vec![a, b];
        let swatch = crate::theme::ER_HEADER_SWATCHES[2];
        let view = ErView {
            notation: super::super::er_diagram::Notation::Idef1x,
            colors: std::collections::HashMap::from([(tables[1].key(), swatch)]),
            notes: vec![crate::admin::er_export::ErNote {
                x: 0.0,
                y: 600.0,
                text: "check (this)".into(),
            }],
        };
        let picture = ErPicture {
            tables: &tables,
            relations: &[],
            view: &view,
            show_schema: false,
        };
        let mut fonts = None;
        let ops = diagram_ops(&picture, &mut fonts);
        assert!(
            ops.contains(&rgb(crate::theme::rgb(swatch))),
            "header colour"
        );
        assert!(ops.contains(&rgb(P.note_fill)), "note card");
        assert!(ops.contains("(check \\(this\\)) Tj"), "note text");
        // A note in a script beyond Latin-1 asks for an embedded font.
        let wide = ErView {
            notes: vec![crate::admin::er_export::ErNote {
                x: 0.0,
                y: 0.0,
                text: "заметка".into(),
            }],
            ..Default::default()
        };
        assert!(needs_unicode_font(&ErPicture {
            view: &wide,
            ..picture
        }));
    }

    #[test]
    fn the_print_verb_prints_one_copy_and_says_so() {
        assert_eq!(
            shell_route(1),
            PrintRoute::Shell {
                copies_ignored: false
            }
        );
        assert_eq!(
            shell_route(3),
            PrintRoute::Shell {
                copies_ignored: true
            }
        );
    }

    #[test]
    fn notation_marks_become_pdf_strokes() {
        let mut out = String::new();
        mark_ops(
            &mut out,
            Mark::Circle {
                center: egui::pos2(10.0, 10.0),
                radius: 2.0,
                filled: true,
            },
        );
        assert!(out.trim_end().ends_with("h f"), "{out}");
        out.clear();
        mark_ops(
            &mut out,
            Mark::Line(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        );
        assert!(out.trim_end().ends_with("l S"), "{out}");
    }
}
