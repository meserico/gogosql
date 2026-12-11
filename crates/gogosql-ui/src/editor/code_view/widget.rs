//! The code view: draws a buffer with its gutter (line numbers and fold arrows), its carets and
//! selections, and turns the keyboard, the pointer and the IME into edits through the pure
//! modules ([`super::edit`], [`super::folding`], [`super::history`]).
//!
//! The text is laid out as one galley of the *shown* text (folded parts replaced by a
//! placeholder); [`DisplayMap`] converts between buffer and shown offsets, so everything outside
//! this file keeps working on buffer offsets.

use super::cursors::{Cursors, Selection};
use super::edit::{self, Buffer, Lines, Unit};
use super::folding::{DisplayMap, Folding, PLACEHOLDER};
use super::history::History;
use crate::gestures;
use crate::theme::Palette;
use egui::text::{CCursor, Galley, LayoutJob, TextFormat};
use egui::{
    Align, Color32, CornerRadius, Event, FontId, Id, ImeEvent, Key, Modifiers, Pos2, Rect,
    Response, Sense, Stroke, Ui, Vec2,
};
use gogosql_abstractions::SplitterOptions;
use std::sync::Arc;

/// Space between the gutter and the text, and above the first line.
const MARGIN: Vec2 = Vec2::new(8.0, 6.0);
/// Width of the fold arrows' column.
const FOLD_COLUMN: f32 = 14.0;

/// What the view needs each frame.
pub struct ViewParams<'a> {
    pub font: FontId,
    pub word_wrap: bool,
    pub show_line_numbers: bool,
    /// A line to mark in the gutter, one-based.
    pub marked_line: Option<usize>,
    pub tab_width: usize,
    pub insert_spaces: bool,
    pub splitter: Option<&'a SplitterOptions>,
    /// Bring the primary caret into view (centred).
    pub scroll_to_caret: bool,
    /// The size the view fills at least.
    pub min_size: Vec2,
    /// What the highlighting depends on besides the text (theme, font, matches, statement):
    /// the layout is rebuilt when it or the text's revision changes.
    pub style_key: u64,
    /// A counter the owner bumps whenever it replaces the text itself; while it stays the
    /// same, the text is known not to have changed from outside (no comparison needed).
    pub outside_edits: u64,
}

/// What a laid-out text was built from: equal keys give the same galley.
#[derive(PartialEq)]
struct LayoutKey {
    revision: u64,
    style: u64,
    wrap: u32,
    pixels_per_point: u32,
    hidden: super::folding::Hidden,
}

/// The galley of the shown text, kept across frames.
///
/// **Proxy** (GoF): stands in for laying the text out again; it is used only while its key
/// matches and egui's text cache still holds `probe` (a cleared cache means the font atlas
/// was rebuilt and the galley's glyphs point into the old one).
struct LaidOut {
    key: LayoutKey,
    probe: Arc<Galley>,
    galley: Arc<Galley>,
    map: DisplayMap,
}

/// Where every row of a galley starts, in display chars, so the per-frame painting (gutter,
/// selected line breaks, screen-reader runs) jumps straight to the visible rows instead of
/// walking all of them. Built once per galley.
#[derive(Clone)]
struct RowIndex {
    galley: Arc<Galley>,
    starts: Arc<[usize]>,
}

impl RowIndex {
    fn of(galley: &Arc<Galley>) -> Self {
        let mut at = 0usize;
        let starts = galley
            .rows
            .iter()
            .map(|row| {
                let start = at;
                at += row.char_count_including_newline().0;
                start
            })
            .collect();
        Self {
            galley: Arc::clone(galley),
            starts,
        }
    }
}

/// The rows of `galley` that cross `top..=bottom` (galley coordinates); rows are sorted by `y`.
fn rows_between(galley: &Galley, top: f32, bottom: f32) -> std::ops::Range<usize> {
    let first = galley
        .rows
        .partition_point(|r| r.pos.y + r.row.size.y < top);
    let last = galley.rows.partition_point(|r| r.pos.y <= bottom);
    first..last.max(first)
}

/// The largest buffer whose whole text the editor's accessibility node carries every frame.
const A11Y_VALUE_LIMIT: usize = 64 * 1024;

/// What the view did this frame.
pub struct ViewOutput {
    pub response: Response,
    /// The shown text, laid out.
    pub galley: Arc<Galley>,
    /// Where the galley is painted.
    pub origin: Pos2,
    pub map: DisplayMap,
    pub changed: bool,
    /// The primary caret on screen.
    pub caret_rect: Rect,
}

/// Lays the text out again after an edit made earlier in the same frame (for the moves that
/// need rows: Up, Down, Page Up, Page Down).
type Relayout<'a> = dyn FnMut(&mut CodeView, &Ui, &str) -> (Arc<Galley>, DisplayMap) + 'a;

enum Drag {
    /// Selecting text: the head of the primary follows the pointer.
    Text,
    /// A column selection from a line, an x (relative to the text origin) and a visual column.
    Box((usize, f32, usize)),
}

/// The state of a code view.
pub struct CodeView {
    id: Id,
    pub cursors: Cursors,
    history: History,
    folding: Folding,
    /// The text as of the end of the last frame: a different text at the start of a frame was
    /// changed from outside (format, replace all, a template) and is recorded for undo.
    last_text: String,
    preferred_x: Option<f32>,
    drag: Option<Drag>,
    /// The IME composition being typed (char ranges, one per caret), not yet part of the
    /// history.
    ime: Vec<(usize, usize)>,
    /// The splitter options the fold regions were read with.
    options: Option<SplitterOptions>,
    /// When the carets last moved or the text changed (the caret blink restarts).
    last_interaction: f64,
    /// Time, place and count of the last press (double and triple clicks).
    clicks: (f64, Pos2, u8),
    /// Bumped on every change of the text, by the view or from outside: the key of every cache
    /// that depends on the text, so nothing hashes or copies the buffer to learn it changed.
    revision: u64,
    /// The owner's outside-edit counter as of the last [`Self::sync`].
    synced_outside: u64,
    /// The revision `last_text` holds.
    last_text_revision: u64,
    /// The lines of the text at a revision.
    lines: (u64, Arc<Lines>),
    laid_out: Option<LaidOut>,
    /// The row starts of the galley last painted.
    rows: Option<RowIndex>,
    /// The revision last announced to screen readers with the whole text.
    announced: std::cell::Cell<u64>,
}

impl CodeView {
    pub fn new(id: Id, text: &str) -> Self {
        let mut folding = Folding::default();
        folding.update(text, None);
        Self {
            id,
            cursors: Cursors::default(),
            history: History::default(),
            folding,
            last_text: text.to_string(),
            preferred_x: None,
            drag: None,
            ime: Vec::new(),
            options: None,
            last_interaction: 0.0,
            clicks: (f64::NEG_INFINITY, Pos2::ZERO, 0),
            revision: 0,
            synced_outside: 0,
            last_text_revision: 0,
            lines: (0, Arc::new(Lines::of(text))),
            laid_out: None,
            rows: None,
            announced: std::cell::Cell::new(u64::MAX),
        }
    }

    /// The revision of the text: it changes whenever the text does.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The galley kept from the last frame (read by the tests that check it is reused).
    /// The row starts of `galley`, built when the galley changed.
    fn row_starts(&mut self, galley: &Arc<Galley>) -> Arc<[usize]> {
        match &self.rows {
            Some(index) if Arc::ptr_eq(&index.galley, galley) => Arc::clone(&index.starts),
            _ => {
                let index = RowIndex::of(galley);
                let starts = Arc::clone(&index.starts);
                self.rows = Some(index);
                starts
            }
        }
    }

    pub fn laid_out_galley(&self) -> Option<Arc<Galley>> {
        self.laid_out.as_ref().map(|l| Arc::clone(&l.galley))
    }

    /// The lines of `text` (the buffer this view shows), computed once per revision.
    pub fn lines(&mut self, text: &str) -> Arc<Lines> {
        if self.lines.0 != self.revision {
            self.lines = (self.revision, Arc::new(Lines::of(text)));
        }
        Arc::clone(&self.lines.1)
    }

    pub fn id(&self) -> Id {
        self.id
    }

    /// Records a change made to the text from outside the view (one undo step), keeping the
    /// folds in step. Called before the outside changes the carets. `outside_edits` is the
    /// owner's counter of its own changes: the text is compared only when it moved.
    pub fn sync(
        &mut self,
        text: &str,
        options: Option<&SplitterOptions>,
        time: f64,
        outside_edits: u64,
    ) {
        if self.options.as_ref() != options {
            // Another dialect: its comments, quotes and blocks fold differently.
            self.options = options.cloned();
            self.folding.update(text, options);
        }
        if outside_edits == self.synced_outside {
            return;
        }
        self.synced_outside = outside_edits;
        if text == self.last_text {
            return;
        }
        let len = text.chars().count();
        let mut after = self.cursors.clone();
        after.clamp(len);
        if let Some(d) = self.history.record(
            &self.last_text,
            text,
            self.cursors.clone(),
            after.clone(),
            false,
            time,
        ) {
            self.folding.on_edit(d.at, &d.removed, &d.inserted);
        }
        self.cursors = after;
        self.ime.clear();
        self.folding.update(text, options);
        self.revision += 1;
        self.last_text.clear();
        self.last_text.push_str(text);
        self.last_text_revision = self.revision;
    }

    /// One caret or selection (anchor, head), replacing every other.
    pub fn set_selection(&mut self, anchor: usize, head: usize) {
        self.cursors = Cursors::single(Selection::new(anchor, head));
        self.preferred_x = None;
    }

    pub fn collapse_cursors(&mut self) -> bool {
        let multi = self.cursors.is_multi();
        self.cursors.collapse_to_primary();
        multi
    }

    pub fn fold_current(&mut self, text: &str) {
        let line = self.lines(text).line_of(self.cursors.primary().head);
        self.folding.fold_at(line);
    }

    pub fn unfold_current(&mut self, text: &str) {
        let line = self.lines(text).line_of(self.cursors.primary().head);
        self.folding.unfold_at(line);
    }

    pub fn fold_all(&mut self) {
        self.folding.fold_all();
    }

    pub fn unfold_all(&mut self) {
        self.folding.unfold_all();
    }

    /// Whether some region is folded now.
    pub fn any_folded(&self) -> bool {
        self.folding.any_folded()
    }

    pub fn has_folds(&self) -> bool {
        !self.folding.regions().is_empty()
    }

    /// Applies an edit made by the view: one undo step (typing merges).
    fn edit(&mut self, text: &mut String, made: (String, Cursors), typing: bool, time: f64) {
        let (new_text, cursors) = made;
        if let Some(d) = self.history.record(
            text,
            &new_text,
            self.cursors.clone(),
            cursors.clone(),
            typing,
            time,
        ) {
            self.folding.on_edit(d.at, &d.removed, &d.inserted);
            self.revision += 1;
        }
        *text = new_text;
        self.cursors = cursors;
        self.preferred_x = None;
    }

    /// Changes the text without an undo step (the IME composition).
    fn edit_unrecorded(&mut self, text: &mut String, made: (String, Cursors)) {
        if let Some(d) = super::history::diff(text, &made.0) {
            self.folding.on_edit(d.at, &d.removed, &d.inserted);
            self.revision += 1;
        }
        *text = made.0;
        self.cursors = made.1;
    }

    fn clear_preedit(&mut self, text: &mut String) {
        if !self.ime.is_empty() {
            let ranges = std::mem::take(&mut self.ime);
            let made = edit::clear_ranges(text, &ranges, self.cursors.primary_index());
            self.edit_unrecorded(text, made);
        }
    }

    /// Draws the view filling the space given and handles its input.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        text: &mut String,
        highlight: &mut dyn FnMut(&Ui, &str) -> LayoutJob,
        params: &ViewParams<'_>,
    ) -> ViewOutput {
        let time = ui.input(|i| i.time);
        self.sync(text, params.splitter, time, params.outside_edits);
        let p = Palette::of(ui.ctx());
        let row_height = ui.fonts_mut(|f| f.row_height(&params.font));
        let char_width = ui.fonts_mut(|f| f.glyph_width(&params.font, ' ')).max(1.0);
        let lines_count = self.lines(text).count();
        let numbers_width = if params.show_line_numbers {
            let digits = lines_count.to_string().len().max(3) as f32;
            digits * params.font.size * 0.62 + 10.0
        } else {
            0.0
        };
        let gutter_width = numbers_width + FOLD_COLUMN;
        let wrap = (params.min_size.x - gutter_width - 2.0 * MARGIN.x).max(50.0);
        let placeholder = TextFormat {
            font_id: params.font.clone(),
            color: p.ink_faint,
            background: p.surface_hover,
            ..Default::default()
        };
        let wrap_width = if params.word_wrap {
            wrap
        } else {
            f32::INFINITY
        };
        let probe_font = params.font.clone();
        // Lays the shown text out, or hands back the galley of the last frame when nothing it
        // depends on changed: no highlighting, copying or hashing of the buffer per frame.
        let mut layout = |view: &mut Self, ui: &Ui, text: &str| {
            let key = LayoutKey {
                revision: view.revision,
                style: params.style_key,
                wrap: wrap_width.to_bits(),
                pixels_per_point: ui.ctx().pixels_per_point().to_bits(),
                hidden: view.folding.hidden().clone(),
            };
            let probe = ui.fonts_mut(|f| {
                f.layout_no_wrap(" ".to_owned(), probe_font.clone(), Color32::PLACEHOLDER)
            });
            if let Some(l) = &view.laid_out
                && l.key == key
                && Arc::ptr_eq(&l.probe, &probe)
            {
                return (Arc::clone(&l.galley), l.map.clone());
            }
            let map = DisplayMap::new(key.hidden.clone());
            let full = highlight(ui, text);
            let mut job = if map.hidden().is_empty() {
                full
            } else {
                fold_job(&full, text, map.hidden(), &placeholder)
            };
            job.wrap.max_width = wrap_width;
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            view.laid_out = Some(LaidOut {
                key,
                probe,
                galley: Arc::clone(&galley),
                map: map.clone(),
            });
            (galley, map)
        };
        let (mut galley, mut map) = layout(self, ui, text);

        let mut output = None;
        egui::ScrollArea::both()
            .id_salt(self.id.with("scroll"))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let text_size = Vec2::new(
                        (galley.size().x + 2.0 * MARGIN.x + char_width * 2.0)
                            .max(params.min_size.x - gutter_width),
                        (galley.size().y + 2.0 * MARGIN.y + row_height * 4.0)
                            .max(params.min_size.y),
                    );
                    let (_, gutter) = ui.allocate_space(Vec2::new(gutter_width, text_size.y));
                    let (_, rect) = ui.allocate_space(text_size);
                    let mut response = ui.interact(rect, self.id, Sense::click_and_drag());
                    let origin = rect.min + MARGIN;
                    let mut changed = false;
                    let mut moved = false;
                    // The revision the fold regions were last read at this frame, so an edit
                    // already re-read for a relayout is not tokenized a second time.
                    let mut regions_at = None;

                    // ---- pointer ----------------------------------------------------------
                    if response.hovered() || self.drag.is_some() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
                    }
                    self.pointer(
                        ui, &response, text, &galley, &map, origin, char_width, params,
                    );
                    if self.drag.is_some() {
                        moved = true;
                    }

                    // ---- keyboard ---------------------------------------------------------
                    if response.has_focus() {
                        // Keep Tab, the arrows and Escape for the editor.
                        ui.memory_mut(|m| {
                            m.set_focus_lock_filter(
                                self.id,
                                egui::EventFilter {
                                    tab: true,
                                    horizontal_arrows: true,
                                    vertical_arrows: true,
                                    escape: true,
                                },
                            )
                        });
                        let before = self.revision;
                        let viewport_rows =
                            ((ui.clip_rect().height() / row_height).floor() as usize).max(1);
                        let mut laid_revision = before;
                        let mut relayout = |view: &mut Self, ui: &Ui, text: &str| {
                            if view.revision != laid_revision {
                                // An edit earlier this frame: regions first, then the layout.
                                view.folding.update(text, params.splitter);
                                let (g, m) = layout(view, ui, text);
                                galley = g;
                                map = m;
                                laid_revision = view.revision;
                            }
                            (galley.clone(), map.clone())
                        };
                        moved |=
                            self.keyboard(ui, text, params, time, viewport_rows, &mut relayout);
                        changed = self.revision != before;
                        if laid_revision != before {
                            regions_at = Some(laid_revision);
                        }
                    }

                    // ---- after the edits --------------------------------------------------
                    if changed && regions_at != Some(self.revision) {
                        self.folding.update(text, params.splitter);
                    }
                    let lines = self.lines(text);
                    self.cursors.clamp(lines.char_count());
                    // A caret never hides inside a fold.
                    let mut revealed = false;
                    for s in self.cursors.all() {
                        revealed |= self.folding.reveal(s.head);
                        revealed |= self.folding.reveal(s.anchor);
                    }
                    // Folding may have changed through the gutter or a shortcut as well: lay out
                    // whenever the shown text is not the one laid out.
                    if changed || revealed || **self.folding.hidden() != *map.hidden() {
                        let (g, m) = layout(self, ui, text);
                        galley = g;
                        map = m;
                    }

                    // ---- painting ---------------------------------------------------------
                    let painter = ui.painter_at(rect);
                    let selection_color = ui.visuals().selection.bg_fill;
                    let focused = response.has_focus();
                    if moved || changed || response.gained_focus() {
                        self.last_interaction = time;
                    }
                    // A subtle band behind the lines holding a caret.
                    if focused {
                        let band = p.syn_current_line;
                        let mut done = Vec::new();
                        for s in self.cursors.all() {
                            let line = lines.line_of(s.head);
                            if done.contains(&line) {
                                continue;
                            }
                            done.push(line);
                            let top = galley
                                .pos_from_cursor(CCursor::new(map.to_display(lines.start(line))));
                            let bottom = galley
                                .pos_from_cursor(CCursor::new(map.to_display(lines.end(line))));
                            painter.rect_filled(
                                Rect::from_x_y_ranges(
                                    rect.x_range(),
                                    (origin.y + top.min.y)..=(origin.y + bottom.max.y),
                                ),
                                CornerRadius::ZERO,
                                band,
                            );
                        }
                    }
                    let row_starts = self.row_starts(&galley);
                    let shown = ui.clip_rect();
                    let shown =
                        rows_between(&galley, shown.top() - origin.y, shown.bottom() - origin.y);
                    for s in self.cursors.all() {
                        if !s.is_empty() {
                            let (a, b) = (map.to_display(s.start()), map.to_display(s.end()));
                            for r in crate::editor::decorations::range_rects(&galley, origin, a, b)
                            {
                                painter.rect_filled(r, CornerRadius::ZERO, selection_color);
                            }
                            // A selected line break shows as a sliver.
                            paint_selected_newlines(
                                &painter,
                                &galley,
                                &row_starts,
                                shown.clone(),
                                origin,
                                (a, b),
                                char_width,
                                selection_color,
                            );
                        }
                    }
                    painter.galley(origin, galley.clone(), p.ink);
                    for (from, _) in map.hidden() {
                        let at = map.to_display(*from);
                        for r in crate::editor::decorations::range_rects(
                            &galley,
                            origin,
                            at + 1,
                            at + PLACEHOLDER.chars().count() - 1,
                        ) {
                            painter.rect_stroke(
                                r.expand(1.0),
                                CornerRadius::same(3),
                                Stroke::new(1.0, p.border),
                                egui::StrokeKind::Outside,
                            );
                        }
                    }
                    let caret_at = |pos: usize| {
                        galley
                            .pos_from_cursor(CCursor::new(map.to_display(pos)))
                            .translate(origin.to_vec2())
                    };
                    let caret_rect = caret_at(self.cursors.primary().head);
                    // Carets only while the window has focus (no blink repaints otherwise).
                    if focused && ui.input(|i| i.focused) {
                        let style = &ui.visuals().text_cursor;
                        let show = caret_visible(
                            style.blink,
                            style.on_duration,
                            style.off_duration,
                            time - self.last_interaction,
                        );
                        if let Some(wake_in) = show.1 {
                            ui.request_repaint_after_secs(wake_in);
                        }
                        if show.0 {
                            let stroke =
                                Stroke::new(style.stroke.width.max(2.0), style.stroke.color);
                            for s in self.cursors.all() {
                                let r = caret_at(s.head);
                                painter.line_segment([r.center_top(), r.center_bottom()], stroke);
                            }
                        }
                    }
                    if focused {
                        for (s, e) in &self.ime {
                            for r in crate::editor::decorations::range_rects(
                                &galley,
                                origin,
                                map.to_display(*s),
                                map.to_display(*e),
                            ) {
                                painter.line_segment(
                                    [r.left_bottom(), r.right_bottom()],
                                    Stroke::new(1.0, p.ink),
                                );
                            }
                        }
                        let to_global = ui
                            .ctx()
                            .layer_transform_to_global(ui.layer_id())
                            .unwrap_or_default();
                        ui.output_mut(|o| {
                            o.ime = Some(egui::output::IMEOutput {
                                purpose: egui::IMEPurpose::Normal,
                                rect: to_global * rect,
                                cursor_rect: to_global * caret_rect,
                                should_interrupt_composition: false,
                            });
                        });
                    }
                    if ui.is_rect_visible(gutter) {
                        self.gutter(
                            ui,
                            gutter,
                            numbers_width,
                            &galley,
                            &map,
                            &lines,
                            origin.y,
                            params,
                            p,
                        );
                    }
                    if params.scroll_to_caret {
                        ui.scroll_to_rect(caret_rect.expand(row_height), Some(Align::Center));
                    } else if moved || changed {
                        ui.scroll_to_rect(
                            caret_rect.expand2(Vec2::new(char_width * 2.0, 2.0)),
                            None,
                        );
                    }
                    if changed {
                        response.mark_changed();
                    }
                    self.accesskit(ui, &response, text, &galley, &map, origin);
                    output = Some(ViewOutput {
                        response,
                        galley: galley.clone(),
                        origin,
                        map: map.clone(),
                        changed,
                        caret_rect,
                    });
                });
            });
        if self.last_text_revision != self.revision {
            self.last_text.clone_from(text);
            self.last_text_revision = self.revision;
        }
        output.expect("the scroll area always runs its contents")
    }

    /// Exposes the text, the caret and the selection to screen readers, as egui's TextEdit.
    fn accesskit(
        &self,
        ui: &mut Ui,
        response: &Response,
        text: &str,
        galley: &Galley,
        map: &DisplayMap,
        origin: Pos2,
    ) {
        let enabled = ui.is_enabled();
        // The previous and current text (two copies inside egui) only when the text changed
        // or the editor is focused anew. Between changes the value is kept only for a buffer
        // up to `A11Y_VALUE_LIMIT` (the tree is rebuilt every frame); a larger one is read
        // from the text runs of the visible rows below.
        let announce = self.announced.get() != self.revision || response.gained_focus();
        if announce {
            self.announced.set(self.revision);
        }
        response.widget_info(|| {
            if announce {
                egui::WidgetInfo::text_edit(enabled, &self.last_text, text, "")
            } else {
                egui::WidgetInfo {
                    enabled,
                    current_text_value: (text.len() <= A11Y_VALUE_LIMIT).then(|| text.to_owned()),
                    ..egui::WidgetInfo::new(egui::Role::TextInput)
                }
            }
        });
        // A screen reader announces the editor by this name (it had none).
        let name = crate::i18n::t("Editor_AccessibleName");
        let builder = ui.ctx().accesskit_node_builder(self.id, |b| {
            b.set_role(egui::accesskit::Role::MultilineTextInput);
            b.set_label(name);
            b.add_action(egui::accesskit::Action::SetValue);
            b.add_action(egui::accesskit::Action::ReplaceSelectedText);
        });
        if builder.is_none() {
            return;
        }
        let primary = self.cursors.primary();
        let range = egui::text::CCursorRange {
            primary: CCursor::new(map.to_display(primary.head)),
            secondary: CCursor::new(map.to_display(primary.anchor)),
            h_pos: None,
        };
        // The visible rows, plus the rows the selection's ends are on.
        let clip = ui.clip_rect();
        let mut rows: Vec<usize> =
            rows_between(galley, clip.top() - origin.y, clip.bottom() - origin.y).collect();
        rows.push(galley.layout_from_cursor(range.primary).row);
        rows.push(galley.layout_from_cursor(range.secondary).row);
        rows.sort_unstable();
        super::a11y::update(
            ui,
            self.id,
            range,
            egui::emath::TSTransform::from_translation(origin.to_vec2()),
            galley,
            &rows,
        );
    }

    /// Clicks, double and triple clicks, Alt+click, Shift+click and the drags.
    #[allow(clippy::too_many_arguments)]
    fn pointer(
        &mut self,
        ui: &Ui,
        response: &Response,
        text: &str,
        galley: &Galley,
        map: &DisplayMap,
        origin: Pos2,
        char_width: f32,
        params: &ViewParams<'_>,
    ) {
        let (pressed, down, pos, modifiers, time) = ui.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.interact_pos(),
                i.modifiers,
                i.time,
            )
        });
        let Some(pos) = pos else {
            return;
        };
        let at = |pos: Pos2| map.to_buffer(galley.cursor_from_pos(pos - origin).index.0);
        // The lines cached for this revision: a hover or a drag frame never scans the text.
        let lines_arc = self.lines(text);
        let buf = Buffer::new(text, &lines_arc);
        let lines = || buf.lines();
        let tab = params.tab_width;
        // The visual column under the pointer on `line`: the column of the char there, plus
        // whole spaces past the end of the line.
        let column_of = |line: usize, pos: Pos2| {
            let lines = buf.lines();
            let end = lines.end(line);
            let end_x = galley
                .pos_from_cursor(CCursor::new(map.to_display(end)))
                .min
                .x
                + origin.x;
            if pos.x > end_x {
                edit::visual_column(buf, end, tab) + ((pos.x - end_x) / char_width).round() as usize
            } else {
                edit::visual_column(buf, at(pos).clamp(lines.start(line), end), tab)
            }
        };
        let make_box = |anchor: (usize, f32, usize), head_line: usize, head_pos: Pos2| {
            let lines = buf.lines();
            if params.word_wrap {
                // Wrapped rows: pick by x on each line's first row.
                let hx = head_pos.x - origin.x;
                edit::box_selection_with(lines, anchor.0, head_line, |line| {
                    (
                        offset_at_x(galley, map, lines, line, anchor.1),
                        offset_at_x(galley, map, lines, line, hx),
                    )
                })
            } else {
                let h_col = column_of(head_line, head_pos);
                edit::box_selection(buf, (anchor.0, anchor.2), (head_line, h_col), tab)
            }
        };
        if pressed && response.hovered() {
            response.request_focus();
            let buffer = at(pos);
            let (last_time, last_pos, count) = self.clicks;
            let count = if time - last_time < 0.4 && last_pos.distance(pos) < 4.0 {
                count % 3 + 1
            } else {
                1
            };
            self.clicks = (time, pos, count);
            self.preferred_x = None;
            if modifiers.alt && modifiers.shift {
                let line = lines().line_of(buffer);
                let anchor = (line, pos.x - origin.x, column_of(line, pos));
                self.cursors = make_box(anchor, line, pos);
                self.drag = Some(Drag::Box(anchor));
            } else if modifiers.alt {
                self.cursors.push(Selection::caret(buffer));
                self.drag = Some(Drag::Text);
            } else if modifiers.shift {
                let anchor = self.cursors.primary().anchor;
                self.cursors = Cursors::single(Selection::new(anchor, buffer));
                self.drag = Some(Drag::Text);
            } else {
                let selection = match count {
                    2 => {
                        let (s, e) = edit::word_at(buf, buffer);
                        Selection::new(s, e)
                    }
                    3 => {
                        let lines = lines();
                        let line = lines.line_of(buffer);
                        let end = if line + 1 < lines.count() {
                            lines.start(line + 1)
                        } else {
                            lines.end(line)
                        };
                        Selection::new(lines.start(line), end)
                    }
                    _ => Selection::caret(buffer),
                };
                self.cursors = Cursors::single(selection);
                self.drag = (count == 1).then_some(Drag::Text);
            }
            if !self.ime.is_empty() {
                ui.memory_mut(|m| m.interrupt_ime());
                self.ime.clear();
            }
        } else if down && response.dragged() {
            match &self.drag {
                Some(Drag::Text) => {
                    let head = at(pos);
                    let primary = self.cursors.primary();
                    let mut list = self.cursors.all().to_vec();
                    let index = self.cursors.primary_index();
                    list[index] = Selection::new(primary.anchor, head);
                    self.cursors = Cursors::from_list(list, index);
                }
                Some(Drag::Box(anchor)) => {
                    let line = lines().line_of(at(pos));
                    self.cursors = make_box(*anchor, line, pos);
                }
                None => {}
            }
        }
        if !down {
            self.drag = None;
        }
    }

    /// The keys and text typed this frame. Returns whether a caret moved.
    fn keyboard(
        &mut self,
        ui: &Ui,
        text: &mut String,
        params: &ViewParams<'_>,
        time: f64,
        viewport_rows: usize,
        relayout: &mut Relayout<'_>,
    ) -> bool {
        let mut moved = false;
        // The rebindable editor gestures first; more specific modifiers before less.
        let shortcuts = [
            (gestures::FOLD_ALL, 0),
            (gestures::UNFOLD_ALL, 1),
            (gestures::FOLD, 2),
            (gestures::UNFOLD, 3),
            (gestures::ADD_CURSOR_ABOVE, 4),
            (gestures::ADD_CURSOR_BELOW, 5),
            (gestures::ADD_NEXT_OCCURRENCE, 6),
        ];
        for (shortcut, action) in shortcuts {
            let shortcut = gestures::effective(&shortcut);
            if !ui.input_mut(|i| i.consume_shortcut(&shortcut)) {
                continue;
            }
            moved = true;
            match action {
                0 => self.fold_all(),
                1 => self.unfold_all(),
                2 => self.fold_current(text),
                3 => self.unfold_current(text),
                4 | 5 => {
                    let lines = self.lines(text);
                    let (galley, map) = relayout(self, ui, text);
                    let visible = |line| !map.is_hidden(lines.start(line));
                    let up = action == 4;
                    self.cursors = if params.word_wrap {
                        // Wrapped rows: the primary caret's x, on the new line's first row.
                        let x = galley
                            .pos_from_cursor(CCursor::new(
                                map.to_display(self.cursors.primary().head),
                            ))
                            .min
                            .x;
                        edit::add_cursor_vertical_with(&lines, &self.cursors, up, visible, |line| {
                            offset_at_x(&galley, &map, &lines, line, x)
                        })
                    } else {
                        edit::add_cursor_vertical(
                            Buffer::new(text, &lines),
                            &self.cursors,
                            up,
                            params.tab_width,
                            visible,
                        )
                    };
                }
                _ => {
                    let lines = self.lines(text);
                    self.cursors =
                        edit::add_next_occurrence(Buffer::new(text, &lines), &self.cursors);
                }
            }
        }

        // A screen reader setting the whole value.
        let set_value = ui.input(|i| {
            i.accesskit_action_requests(self.id, egui::accesskit::Action::SetValue)
                .filter_map(|r| match &r.data {
                    Some(egui::accesskit::ActionData::Value(v)) => Some(v.to_string()),
                    _ => None,
                })
                .last()
        });
        if let Some(value) = set_value {
            let len = text.chars().count();
            let made = edit::type_text(text, &Cursors::single(Selection::new(0, len)), &value);
            self.edit(text, made, false, time);
            moved = true;
        }

        let events = ui.input(|i| i.events.clone());
        for event in events {
            match event {
                Event::Text(typed) => {
                    if !self.ime.is_empty() || typed.is_empty() || typed == "\n" || typed == "\r" {
                        continue;
                    }
                    let typing = typed.chars().count() == 1 && !self.cursors.is_multi();
                    let made = edit::type_text(text, &self.cursors, &typed);
                    self.edit(text, made, typing, time);
                    moved = true;
                }
                Event::Copy => {
                    let lines = self.lines(text);
                    if let Some(copied) =
                        edit::selected_text(Buffer::new(text, &lines), &self.cursors)
                    {
                        ui.ctx().copy_text(copied);
                    }
                }
                Event::Cut => {
                    let lines = self.lines(text);
                    if let Some(copied) =
                        edit::selected_text(Buffer::new(text, &lines), &self.cursors)
                    {
                        ui.ctx().copy_text(copied);
                        let made = edit::type_text(text, &self.cursors, "");
                        self.edit(text, made, false, time);
                        moved = true;
                    }
                }
                Event::Paste(clip) => {
                    if !clip.is_empty() {
                        let made = edit::paste(text, &self.cursors, &clip);
                        self.edit(text, made, false, time);
                        moved = true;
                    }
                }
                Event::Ime(ime) => {
                    moved |= self.ime_event(text, ime, time);
                }
                Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::ReplaceSelectedText,
                    target_node,
                    data: Some(egui::accesskit::ActionData::Value(typed)),
                    ..
                }) if target_node == self.id.accesskit_id() => {
                    let made = edit::type_text(text, &self.cursors, &typed);
                    self.edit(text, made, false, time);
                    moved = true;
                }
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    if !self.ime.is_empty() {
                        continue;
                    }
                    moved |= self.key(
                        ui,
                        text,
                        key,
                        modifiers,
                        params,
                        time,
                        viewport_rows,
                        relayout,
                    );
                }
                _ => {}
            }
        }
        moved
    }

    fn ime_event(&mut self, text: &mut String, ime: ImeEvent, time: f64) -> bool {
        match ime {
            ImeEvent::Preedit { text: preedit, .. } => {
                if (preedit.is_empty() && self.ime.is_empty()) || preedit == "\n" || preedit == "\r"
                {
                    return false;
                }
                self.clear_preedit(text);
                if !preedit.is_empty() {
                    let (new_text, cursors, ranges) =
                        edit::type_preedit(text, &self.cursors, &preedit);
                    self.edit_unrecorded(text, (new_text, cursors));
                    self.ime = ranges;
                }
                true
            }
            ImeEvent::Commit(commit) => {
                if (commit.is_empty() && self.ime.is_empty()) || commit == "\n" || commit == "\r" {
                    return false;
                }
                self.clear_preedit(text);
                if !commit.is_empty() {
                    let made = edit::type_text(text, &self.cursors, &commit);
                    self.edit(text, made, false, time);
                }
                true
            }
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn key(
        &mut self,
        ui: &Ui,
        text: &mut String,
        key: Key,
        m: Modifiers,
        params: &ViewParams<'_>,
        time: f64,
        viewport_rows: usize,
        relayout: &mut Relayout<'_>,
    ) -> bool {
        let command = m.command || m.ctrl;
        let word = command || m.alt;
        match key {
            Key::Z if command => {
                let restored = if m.shift {
                    self.history.redo(text)
                } else {
                    self.history.undo(text)
                };
                self.restore(text, restored)
            }
            Key::Y if command && !m.shift => {
                let restored = self.history.redo(text);
                self.restore(text, restored)
            }
            Key::A if command && !m.shift && !m.alt => {
                let len = text.chars().count();
                self.cursors = Cursors::single(Selection::new(0, len));
                true
            }
            Key::Enter if !command && !m.alt => {
                let lines = self.lines(text);
                let made = edit::newline(Buffer::new(text, &lines), &self.cursors);
                self.edit(text, made, false, time);
                true
            }
            Key::Tab if m.is_none() => {
                let lines = self.lines(text);
                let made = edit::tab(
                    Buffer::new(text, &lines),
                    &self.cursors,
                    params.tab_width,
                    params.insert_spaces,
                );
                self.edit(text, made, false, time);
                true
            }
            Key::Tab if m.shift && !command && !m.alt => {
                let lines = self.lines(text);
                if let Some(made) =
                    edit::outdent(Buffer::new(text, &lines), &self.cursors, params.tab_width)
                {
                    self.edit(text, made, false, time);
                }
                true
            }
            Key::Backspace | Key::Delete if !m.shift || key == Key::Backspace => {
                let unit = if word { Unit::Word } else { Unit::Char };
                let lines = self.lines(text);
                let buf = Buffer::new(text, &lines);
                if let Some(made) = edit::delete(buf, &self.cursors, key == Key::Delete, unit) {
                    self.edit(text, made, false, time);
                }
                true
            }
            Key::ArrowLeft | Key::ArrowRight => {
                let lines = self.lines(text);
                self.cursors = edit::move_horizontal(
                    Buffer::new(text, &lines),
                    &self.cursors,
                    key == Key::ArrowRight,
                    word,
                    m.shift,
                );
                self.preferred_x = None;
                true
            }
            Key::Home | Key::End => {
                let lines = self.lines(text);
                let buf = Buffer::new(text, &lines);
                let len = buf.len();
                self.cursors =
                    edit::move_heads(&self.cursors, m.shift, |head| match (key, command) {
                        (Key::Home, true) => 0,
                        (_, true) => len,
                        (Key::Home, false) => edit::home(buf, head),
                        _ => lines.end(lines.line_of(head)),
                    });
                self.preferred_x = None;
                true
            }
            Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown if !command && !m.alt => {
                let (galley, map) = relayout(self, ui, text);
                let up = matches!(key, Key::ArrowUp | Key::PageUp);
                let rows = if matches!(key, Key::PageUp | Key::PageDown) {
                    viewport_rows
                } else {
                    1
                };
                let single = !self.cursors.is_multi();
                let mut preferred = if single { self.preferred_x } else { None };
                let mut list = self.cursors.all().to_vec();
                for s in &mut list {
                    let mut c = CCursor::new(map.to_display(s.head));
                    let mut x = preferred;
                    for _ in 0..rows {
                        let (next, nx) = if up {
                            galley.cursor_up_one_row(&c, x)
                        } else {
                            galley.cursor_down_one_row(&c, x)
                        };
                        c = next;
                        x = nx;
                    }
                    let head = map.to_buffer(c.index.0);
                    *s = Selection::new(if m.shift { s.anchor } else { head }, head);
                    if single {
                        preferred = x;
                    }
                }
                self.cursors = Cursors::from_list(list, self.cursors.primary_index());
                self.preferred_x = preferred;
                true
            }
            _ => false,
        }
    }

    fn restore(&mut self, text: &str, restored: Option<(Cursors, super::history::Diff)>) -> bool {
        let Some((mut cursors, diff)) = restored else {
            return false;
        };
        self.folding.on_edit(diff.at, &diff.removed, &diff.inserted);
        // Undo and redo change the text in place.
        self.revision += 1;
        cursors.clamp(text.chars().count());
        self.cursors = cursors;
        self.preferred_x = None;
        true
    }

    /// Line numbers, the marked line and the fold arrows (which take clicks).
    #[allow(clippy::too_many_arguments)]
    fn gutter(
        &mut self,
        ui: &mut Ui,
        gutter: Rect,
        numbers_width: f32,
        galley: &Arc<Galley>,
        map: &DisplayMap,
        lines: &Lines,
        text_top: f32,
        params: &ViewParams<'_>,
        p: &Palette,
    ) {
        let painter = ui.painter_at(gutter);
        painter.rect_filled(gutter, CornerRadius::ZERO, p.surface_sunken);
        painter.line_segment(
            [gutter.right_top(), gutter.right_bottom()],
            Stroke::new(1.0, p.border),
        );
        let clip = ui.clip_rect();
        // `code_small` (11 at the default 13) in `ink_faint`; the caret's line in `ink`.
        let number_font = FontId::monospace(params.font.size * 11.0 / 13.0);
        let caret_line = lines.line_of(self.cursors.primary().head);
        let mut toggled = None;
        let row_starts = self.row_starts(galley);
        // Only the visible rows: found by bisection, never by walking the whole galley.
        for i in rows_between(galley, clip.top() - text_top, clip.bottom() - text_top) {
            let placed = &galley.rows[i];
            let row_start = row_starts[i];
            let top = text_top + placed.pos.y;
            let height = placed.row.size.y;
            let line_start = i == 0 || galley.rows[i - 1].ends_with_newline;
            if line_start {
                let line = lines.line_of(map.to_buffer(row_start));
                let number = line + 1;
                let row = Rect::from_min_size(
                    egui::pos2(gutter.left(), top),
                    Vec2::new(gutter.width(), height),
                );
                if params.marked_line == Some(number) {
                    painter.rect_filled(row, CornerRadius::ZERO, p.danger_soft);
                }
                if params.show_line_numbers {
                    let color = if line == caret_line {
                        p.ink
                    } else {
                        p.ink_faint
                    };
                    painter.text(
                        egui::pos2(gutter.left() + numbers_width - 4.0, top + height * 0.5),
                        egui::Align2::RIGHT_CENTER,
                        number.to_string(),
                        number_font.clone(),
                        color,
                    );
                }
                if self.folding.region_at(line).is_some() {
                    let arrow = Rect::from_center_size(
                        egui::pos2(
                            gutter.left() + numbers_width + FOLD_COLUMN * 0.5,
                            top + height * 0.5,
                        ),
                        Vec2::splat(FOLD_COLUMN.min(height)),
                    );
                    let r = ui.interact(arrow, self.id.with(("fold", line)), Sense::click());
                    let folded = self.folding.is_folded(line);
                    // Reachable by screen readers and keyboard-less automation too.
                    r.widget_info(|| {
                        let action = if folded {
                            "Editor_Unfold"
                        } else {
                            "Editor_Fold"
                        };
                        egui::WidgetInfo::labeled(
                            egui::Role::Button,
                            true,
                            format!("{} {}", crate::i18n::t(action), line + 1),
                        )
                    });
                    let color = if r.hovered() || folded {
                        p.ink
                    } else {
                        p.ink_muted
                    };
                    paint_arrow(&painter, arrow.center(), folded, color);
                    if r.clicked() {
                        toggled = Some(line);
                    }
                }
            }
        }
        if let Some(line) = toggled {
            self.folding.toggle(line);
            // The arrow is a widget of its own: clicking it took the keyboard focus away from
            // the text, so typing went nowhere until the text was clicked again.
            ui.memory_mut(|m| m.request_focus(self.id));
            ui.ctx().request_repaint();
        }
    }
}

/// The offset on `line` nearest to `x` (relative to the text origin), on its first row.
fn offset_at_x(galley: &Galley, map: &DisplayMap, lines: &Lines, line: usize, x: f32) -> usize {
    let start = lines.start(line);
    let end = lines.end(line);
    let top = galley.pos_from_cursor(CCursor::new(map.to_display(start)));
    let hit = galley.cursor_from_pos(Vec2::new(x, top.center().y)).index.0;
    map.to_buffer(hit).clamp(start, end)
}

/// Whether the caret shows `since` seconds after the last interaction, and in how many
/// seconds that changes (`None`: never, the caret does not blink).
fn caret_visible(blink: bool, on: f32, off: f32, since: f64) -> (bool, Option<f32>) {
    if !blink || on + off <= 0.0 {
        return (true, None);
    }
    let total = on + off;
    let t = (since.max(0.0) % total as f64) as f32;
    if t < on {
        (true, Some(on - t))
    } else {
        (false, Some(total - t))
    }
}

/// A fold arrow: pointing right when folded, down when open.
fn paint_arrow(painter: &egui::Painter, center: Pos2, folded: bool, color: Color32) {
    let s = 3.5;
    let points = if folded {
        vec![
            center + Vec2::new(-s * 0.6, -s),
            center + Vec2::new(s * 0.8, 0.0),
            center + Vec2::new(-s * 0.6, s),
        ]
    } else {
        vec![
            center + Vec2::new(-s, -s * 0.6),
            center + Vec2::new(s, -s * 0.6),
            center + Vec2::new(0.0, s * 0.8),
        ]
    };
    painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
}

/// The line breaks inside a selection, painted as a char-wide sliver at the end of their row;
/// only the rows in `shown` (the visible ones) are looked at.
#[allow(clippy::too_many_arguments)]
fn paint_selected_newlines(
    painter: &egui::Painter,
    galley: &Galley,
    row_starts: &[usize],
    shown: std::ops::Range<usize>,
    origin: Pos2,
    (start, end): (usize, usize),
    width: f32,
    color: Color32,
) {
    // The first shown row that can hold a selected line break.
    let from = shown.start
        + row_starts[shown.clone()]
            .partition_point(|&s| s < start)
            .saturating_sub(1);
    for i in from..shown.end {
        let (placed, row_start) = (&galley.rows[i], row_starts[i]);
        if row_start > end {
            break;
        }
        let newline = row_start + placed.row.glyphs.len();
        if placed.ends_with_newline && newline >= start && newline < end {
            let x = placed.row.size.x;
            let min = origin + placed.pos.to_vec2() + Vec2::new(x, 0.0);
            painter.rect_filled(
                Rect::from_min_size(min, Vec2::new(width * 0.6, placed.row.size.y)),
                CornerRadius::ZERO,
                color,
            );
        }
    }
}

/// The highlighted job of the whole buffer with the hidden char ranges replaced by the
/// placeholder.
pub fn fold_job(
    job: &LayoutJob,
    text: &str,
    hidden: &[(usize, usize)],
    placeholder: &TextFormat,
) -> LayoutJob {
    // Char offsets to bytes in one pass.
    let mut wanted: Vec<usize> = hidden.iter().flat_map(|(a, b)| [*a, *b]).collect();
    wanted.sort_unstable();
    let mut bytes = std::collections::HashMap::new();
    let mut k = 0;
    for (ci, (bi, _)) in text.char_indices().enumerate() {
        while k < wanted.len() && wanted[k] == ci {
            bytes.insert(ci, bi);
            k += 1;
        }
        if k >= wanted.len() {
            break;
        }
    }
    let byte = |c: usize| bytes.get(&c).copied().unwrap_or(text.len());
    let mut visible = Vec::with_capacity(hidden.len() + 1);
    let mut at = 0;
    for (from, to) in hidden {
        visible.push((at, byte(*from)));
        at = byte(*to);
    }
    visible.push((at, text.len()));

    let mut out = LayoutJob {
        wrap: job.wrap,
        first_row_min_height: job.first_row_min_height,
        break_on_newline: job.break_on_newline,
        halign: job.halign,
        justify: job.justify,
        round_output_to_gui: job.round_output_to_gui,
        keep_trailing_whitespace: job.keep_trailing_whitespace,
        ..Default::default()
    };
    for (i, (a, b)) in visible.iter().enumerate() {
        if i > 0 {
            out.append(PLACEHOLDER, 0.0, placeholder.clone());
        }
        let first = job.sections.partition_point(|s| s.byte_range.end.0 <= *a);
        for section in &job.sections[first..] {
            if section.byte_range.start.0 >= *b {
                break;
            }
            let x = section.byte_range.start.0.max(*a);
            let y = section.byte_range.end.0.min(*b);
            if x < y {
                out.append(&job.text[x..y], 0.0, section.format.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_caret_blinks_on_then_off() {
        assert_eq!(caret_visible(false, 0.5, 0.5, 3.2), (true, None));
        let (on, wake) = caret_visible(true, 0.5, 0.5, 0.2);
        assert!(on && (wake.unwrap() - 0.3).abs() < 1e-4);
        let (on, wake) = caret_visible(true, 0.5, 0.5, 1.7);
        assert!(!on && (wake.unwrap() - 0.3).abs() < 1e-4);
    }

    #[test]
    fn the_folded_job_shows_the_placeholder_and_keeps_colours() {
        let text = "BEGIN\n  x;\nEND;";
        let red = TextFormat {
            color: Color32::RED,
            ..Default::default()
        };
        let mut job = LayoutJob::default();
        job.append("BEGIN", 0.0, red.clone());
        job.append("\n  x;\n", 0.0, TextFormat::default());
        job.append("END;", 0.0, red.clone());
        let folded = fold_job(&job, text, &[(5, 11)], &TextFormat::default());
        assert_eq!(folded.text, format!("BEGIN{PLACEHOLDER}END;"));
        assert_eq!(folded.sections.first().unwrap().format.color, Color32::RED);
        assert_eq!(folded.sections.last().unwrap().format.color, Color32::RED);
    }
}
