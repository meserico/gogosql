//! The editor's text for screen readers: one AccessKit text run per shown row (split every
//! 255 chars, as AccessKit's `word_starts` are bytes), built for the visible rows and the rows
//! holding the selection's ends only, so a multi-megabyte script costs no more per frame than
//! a short one. Node ids follow egui's own text widgets (`parent.with(row).with(chunk)`), so
//! the selection positions resolve the same way. Each run is registered under the editor's node
//! through a child `Ui` whose accessibility parent is the editor (a hover-only widget per run,
//! which takes no clicks).

use egui::accesskit;
use egui::emath::TSTransform;
use egui::text_selection::text_cursor_state::is_word_char;
use egui::{Galley, Id, Ui};

/// AccessKit's `word_starts` are `u8` indices: a run is at most this many chars.
const MAX_CHARS_PER_RUN: usize = 255;

/// The node and char index of a (row, column) position.
fn run_position(parent: Id, row: usize, column: usize) -> accesskit::TextPosition {
    // A column on a chunk boundary is the end of the previous chunk.
    let chunk = if column > 0 && column.is_multiple_of(MAX_CHARS_PER_RUN) {
        column / MAX_CHARS_PER_RUN - 1
    } else {
        column / MAX_CHARS_PER_RUN
    };
    accesskit::TextPosition {
        node: parent.with(row).with(chunk).accesskit_id(),
        character_index: column - chunk * MAX_CHARS_PER_RUN,
    }
}

/// Sets the selection on the editor's node and adds the text runs of `rows` (sorted, may
/// repeat) as its children.
pub(super) fn update(
    ui: &mut Ui,
    id: Id,
    selection: egui::text::CCursorRange,
    to_global: TSTransform,
    galley: &Galley,
    rows: &[usize],
) {
    let anchor = galley.layout_from_cursor(selection.secondary);
    let focus = galley.layout_from_cursor(selection.primary);
    let ctx = ui.ctx().clone();
    let parent = ctx.accesskit_node_builder(id, |b| {
        b.set_text_selection(accesskit::TextSelection {
            anchor: run_position(id, anchor.row, anchor.column.0),
            focus: run_position(id, focus.row, focus.column.0),
        });
        id
    });
    let Some(parent) = parent else {
        return;
    };
    let runs = ui.new_child(egui::UiBuilder::new().accessibility_parent(parent));
    let mut last = None;
    for &index in rows {
        if last == Some(index) || index >= galley.rows.len() {
            continue;
        }
        last = Some(index);
        let after_newline = index == 0 || galley.rows[index - 1].ends_with_newline;
        add_row(&runs, parent, to_global, galley, index, after_newline);
    }
}

/// The runs of one row.
fn add_row(
    runs: &Ui,
    parent: Id,
    to_global: TSTransform,
    galley: &Galley,
    index: usize,
    after_newline: bool,
) {
    let row = &galley.rows[index];
    let count = row.glyphs.len() + usize::from(row.ends_with_newline);
    let mut value = String::with_capacity(count);
    let mut lengths = Vec::<u8>::with_capacity(count);
    let mut positions = Vec::<f32>::with_capacity(count);
    let mut widths = Vec::<f32>::with_capacity(count);
    let mut word_starts = Vec::<usize>::new();
    // A wrapped continuation row starts a word; a paragraph start gets one implicitly.
    let mut at_word_end = !after_newline;
    for glyph in &row.glyphs {
        let word = is_word_char(glyph.chr);
        if word && at_word_end {
            word_starts.push(lengths.len());
        }
        at_word_end = !word;
        let before = value.len();
        value.push(glyph.chr);
        lengths.push((value.len() - before) as u8);
        positions.push(glyph.pos.x - row.pos.x);
        widths.push(glyph.advance_width);
    }
    if row.ends_with_newline {
        value.push('\n');
        lengths.push(1);
        positions.push(row.size.x);
        widths.push(0.0);
    }
    let total = lengths.len();
    let chunks = total.div_ceil(MAX_CHARS_PER_RUN).max(1);
    let row_rect = row.rect_without_leading_space();
    let mut byte = 0usize;
    for chunk in 0..chunks {
        let (from, to) = (
            chunk * MAX_CHARS_PER_RUN,
            ((chunk + 1) * MAX_CHARS_PER_RUN).min(total),
        );
        let bytes: usize = lengths[from..to].iter().map(|&l| l as usize).sum();
        let text = &value[byte..byte + bytes];
        byte += bytes;
        let run = parent.with(index).with(chunk);
        let rect = if chunks == 1 {
            row_rect
        } else {
            egui::Rect::from_min_max(
                egui::pos2(row.pos.x + positions[from], row_rect.min.y),
                egui::pos2(
                    row.pos.x + positions[to - 1] + widths[to - 1],
                    row_rect.max.y,
                ),
            )
        };
        let rect = to_global * rect;
        // Registers the run under the editor (hover-only: it never takes a click).
        runs.interact(rect, run, egui::Sense::hover());
        runs.ctx().accesskit_node_builder(run, |b| {
            b.set_role(accesskit::Role::TextRun);
            b.set_text_direction(accesskit::TextDirection::LeftToRight);
            if chunk > 0 {
                b.set_previous_on_line(parent.with(index).with(chunk - 1).accesskit_id());
            }
            if chunk + 1 < chunks {
                b.set_next_on_line(parent.with(index).with(chunk + 1).accesskit_id());
            }
            b.set_bounds(accesskit::Rect {
                x0: rect.min.x.into(),
                y0: rect.min.y.into(),
                x1: rect.max.x.into(),
                y1: rect.max.y.into(),
            });
            b.set_value(text.to_owned());
            b.set_character_lengths(lengths[from..to].to_vec());
            let offset = positions.get(from).copied().unwrap_or(0.0);
            b.set_character_positions(
                positions[from..to]
                    .iter()
                    .map(|p| p - offset)
                    .collect::<Vec<_>>(),
            );
            b.set_character_widths(widths[from..to].to_vec());
            b.set_word_starts(
                word_starts
                    .iter()
                    .filter(|&&w| w >= from && w < to)
                    .map(|&w| (w - from) as u8)
                    .collect::<Vec<_>>(),
            );
        });
    }
}
