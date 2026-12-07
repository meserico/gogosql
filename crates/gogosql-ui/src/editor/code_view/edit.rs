//! Pure editing of a buffer with several carets: typing, deleting, pasting and the caret moves
//! that do not depend on the layout (words, line starts and ends, columns). Everything works on
//! char offsets, the unit the cursors and egui's galleys count in.

use super::cursors::{Cursors, Selection};
use crate::editor::text_ops::is_word_char;

/// Where each line of a buffer starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lines {
    starts: Vec<usize>,
    len: usize,
}

impl Lines {
    pub fn new(chars: &[char]) -> Self {
        let mut starts = vec![0];
        starts.extend(
            chars
                .iter()
                .enumerate()
                .filter(|(_, c)| **c == '\n')
                .map(|(i, _)| i + 1),
        );
        Self {
            starts,
            len: chars.len(),
        }
    }

    /// The lines of `text`, in one pass and without collecting its chars.
    pub fn of(text: &str) -> Self {
        let mut starts = vec![0];
        let mut len = 0;
        for (i, c) in text.chars().enumerate() {
            if c == '\n' {
                starts.push(i + 1);
            }
            len = i + 1;
        }
        Self { starts, len }
    }

    /// The number of chars of the text.
    pub fn char_count(&self) -> usize {
        self.len
    }

    pub fn count(&self) -> usize {
        self.starts.len()
    }

    /// The zero-based line holding a char offset.
    pub fn line_of(&self, pos: usize) -> usize {
        self.starts.partition_point(|s| *s <= pos).saturating_sub(1)
    }

    pub fn start(&self, line: usize) -> usize {
        self.starts
            .get(line)
            .copied()
            .unwrap_or(self.len)
            .min(self.len)
    }

    /// Where the line ends, before its `\n`.
    pub fn end(&self, line: usize) -> usize {
        match self.starts.get(line + 1) {
            Some(next) => next - 1,
            None => self.len,
        }
    }

    pub fn column(&self, pos: usize) -> usize {
        pos - self.start(self.line_of(pos))
    }
}

/// Replaces char ranges (sorted, not overlapping) with new text. Returns the new text and, for
/// each edit, the offset right after what it inserted.
pub fn apply(text: &str, edits: &[(usize, usize, String)]) -> (String, Vec<usize>) {
    // One walk over the text, char offsets turned into byte offsets on the way: no copy of
    // the buffer as chars.
    let mut out = String::with_capacity(text.len());
    let mut ends = Vec::with_capacity(edits.len());
    let mut walk = text
        .char_indices()
        .map(|(b, _)| b)
        .chain(std::iter::once(text.len()))
        .skip(1);
    // (char offset, byte offset) of the walk; it stops at the end of the text.
    let mut cursor = (0usize, 0usize);
    let mut seek = |target: usize| -> (usize, usize) {
        while cursor.0 < target {
            match walk.next() {
                Some(b) => cursor = (cursor.0 + 1, b),
                None => break,
            }
        }
        cursor
    };
    let (mut at, mut at_byte) = (0usize, 0usize);
    let mut out_len = 0usize;
    for (start, end, insert) in edits {
        // Clamped like the offsets: never before the last edit, never past the end.
        let (start, start_byte) = seek((*start).max(at));
        let (end, end_byte) = seek((*end).max(start));
        out.push_str(&text[at_byte..start_byte]);
        out_len += start - at;
        out.push_str(insert);
        out_len += insert.chars().count();
        ends.push(out_len);
        (at, at_byte) = (end, end_byte);
    }
    out.push_str(&text[at_byte..]);
    (out, ends)
}

/// Replaces every selection with what `f` gives for it (by index); the carets end up after the
/// inserted text.
pub fn replace_selections(
    text: &str,
    cursors: &Cursors,
    mut f: impl FnMut(usize, Selection) -> String,
) -> (String, Cursors) {
    let edits: Vec<(usize, usize, String)> = cursors
        .all()
        .iter()
        .enumerate()
        .map(|(i, s)| (s.start(), s.end(), f(i, *s)))
        .collect();
    let (text, ends) = apply(text, &edits);
    let list = ends.into_iter().map(Selection::caret).collect();
    (text, Cursors::from_list(list, cursors.primary_index()))
}

/// Types the same text at every caret.
pub fn type_text(text: &str, cursors: &Cursors, typed: &str) -> (String, Cursors) {
    replace_selections(text, cursors, |_, _| typed.to_string())
}

/// Enter: a new line at every caret, indented like the line it was pressed on.
pub fn newline(text: &str, cursors: &Cursors) -> (String, Cursors) {
    let chars: Vec<char> = text.chars().collect();
    let lines = Lines::new(&chars);
    replace_selections(text, cursors, |_, s| {
        let start = lines.start(lines.line_of(s.start()));
        let indent: String = chars[start..s.start()]
            .iter()
            .take_while(|c| **c == ' ' || **c == '\t')
            .collect();
        format!("\n{indent}")
    })
}

/// Tab: spaces up to the next tab column (or a tab character) at every caret.
pub fn tab(text: &str, cursors: &Cursors, width: usize, spaces: bool) -> (String, Cursors) {
    let lines = Lines::of(text);
    let width = width.max(1);
    // A selection over several lines indents those lines, like Shift+Tab outdents them (it
    // used to replace the selection with one indent).
    if cursors
        .all()
        .iter()
        .any(|s| lines.line_of(s.start()) != lines.line_of(s.end()))
    {
        return indent(text, cursors, width, spaces);
    }
    replace_selections(text, cursors, |_, s| {
        if spaces {
            " ".repeat(width - lines.column(s.start()) % width)
        } else {
            "\t".to_string()
        }
    })
}

/// Pastes: with as many lines on the clipboard as there are carets, one line each; otherwise the
/// whole text at every caret.
pub fn paste(text: &str, cursors: &Cursors, clip: &str) -> (String, Cursors) {
    let clip = clip.replace("\r\n", "\n");
    let parts: Vec<&str> = clip.trim_end_matches('\n').split('\n').collect();
    if cursors.is_multi() && parts.len() == cursors.len() {
        replace_selections(text, cursors, |i, _| parts[i].to_string())
    } else {
        type_text(text, cursors, &clip)
    }
}

/// What each non-empty selection holds, one per line (for Copy and Cut).
pub fn selected_text(text: &str, cursors: &Cursors) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let parts: Vec<String> = cursors
        .all()
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| {
            chars[s.start().min(chars.len())..s.end().min(chars.len())]
                .iter()
                .collect()
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// How far a deletion reaches from an empty selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Char,
    Word,
}

/// Backspace (`forward == false`) or Delete at every caret: a selection goes as a whole, an
/// empty one takes a char or a word. `None` when there is nothing to delete.
pub fn delete(
    text: &str,
    cursors: &Cursors,
    forward: bool,
    unit: Unit,
) -> Option<(String, Cursors)> {
    let chars: Vec<char> = text.chars().collect();
    let mut ranges: Vec<(usize, usize)> = cursors
        .all()
        .iter()
        .map(|s| {
            if !s.is_empty() {
                (s.start(), s.end())
            } else if forward {
                let to = match unit {
                    Unit::Char => (s.head + 1).min(chars.len()),
                    Unit::Word => next_word(&chars, s.head),
                };
                (s.head, to)
            } else {
                let from = match unit {
                    Unit::Char => s.head.saturating_sub(1),
                    Unit::Word => prev_word(&chars, s.head),
                };
                (from, s.head)
            }
        })
        .collect();
    if ranges.iter().all(|(a, b)| a == b) {
        return None;
    }
    // Two carets reaching into the same text delete it once; the range that takes in the
    // primary's stays the primary.
    let primary_range = ranges[cursors.primary_index()];
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    let mut primary = 0;
    ranges.sort_unstable();
    for (a, b) in ranges {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
        if (a, b) == primary_range {
            primary = merged.len() - 1;
        }
    }
    let edits: Vec<(usize, usize, String)> = merged
        .iter()
        .map(|(a, b)| (*a, *b, String::new()))
        .collect();
    let (text, ends) = apply(text, &edits);
    let list = ends.into_iter().map(Selection::caret).collect();
    Some((text, Cursors::from_list(list, primary)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Other,
}

fn class(c: char) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if is_word_char(c) {
        Class::Word
    } else {
        Class::Other
    }
}

/// Where Ctrl+Left lands: the start of the word (or run of punctuation) before `pos`.
pub fn prev_word(chars: &[char], pos: usize) -> usize {
    let mut i = pos.min(chars.len());
    while i > 0 && class(chars[i - 1]) == Class::Space && chars[i - 1] != '\n' {
        i -= 1;
    }
    if i > 0 && chars[i - 1] == '\n' {
        return if i == pos { i - 1 } else { i };
    }
    if i > 0 {
        let k = class(chars[i - 1]);
        while i > 0 && class(chars[i - 1]) == k {
            i -= 1;
        }
    }
    i
}

/// Where Ctrl+Right lands: the end of the word (or run of punctuation) after `pos`.
pub fn next_word(chars: &[char], pos: usize) -> usize {
    let mut i = pos.min(chars.len());
    while i < chars.len() && class(chars[i]) == Class::Space && chars[i] != '\n' {
        i += 1;
    }
    if i < chars.len() && chars[i] == '\n' {
        return if i == pos { i + 1 } else { i };
    }
    if i < chars.len() {
        let k = class(chars[i]);
        while i < chars.len() && class(chars[i]) == k {
            i += 1;
        }
    }
    i
}

/// The word around `pos` (for a double click and Ctrl+D), as a char range.
pub fn word_at(chars: &[char], pos: usize) -> (usize, usize) {
    let pos = pos.min(chars.len());
    let mut s = pos;
    while s > 0 && is_word_char(chars[s - 1]) {
        s -= 1;
    }
    let mut e = pos;
    while e < chars.len() && is_word_char(chars[e]) {
        e += 1;
    }
    (s, e)
}

/// Home: the first non-blank char of the line, or the line start when already there.
pub fn home(chars: &[char], lines: &Lines, pos: usize) -> usize {
    let line = lines.line_of(pos);
    let start = lines.start(line);
    let end = lines.end(line);
    let first = (start..end)
        .find(|i| chars[*i] != ' ' && chars[*i] != '\t')
        .unwrap_or(end);
    if pos == first { start } else { first }
}

/// Moves every caret with `to` (the new head for a head); `extend` keeps the anchors.
pub fn move_heads(cursors: &Cursors, extend: bool, mut to: impl FnMut(usize) -> usize) -> Cursors {
    let mut out = cursors.clone();
    out.map(|s| {
        let head = to(s.head);
        Selection::new(if extend { s.anchor } else { head }, head)
    });
    out
}

/// Left/Right (by char or word): a selection collapses to its side first, as in every editor.
pub fn move_horizontal(
    chars: &[char],
    cursors: &Cursors,
    forward: bool,
    word: bool,
    extend: bool,
) -> Cursors {
    let mut out = cursors.clone();
    out.map(|s| {
        if !extend && !word && !s.is_empty() {
            return Selection::caret(if forward { s.end() } else { s.start() });
        }
        let head = match (forward, word) {
            (true, false) => (s.head + 1).min(chars.len()),
            (false, false) => s.head.saturating_sub(1),
            (true, true) => next_word(chars, s.head),
            (false, true) => prev_word(chars, s.head),
        };
        Selection::new(if extend { s.anchor } else { head }, head)
    });
    out
}

/// The visual column of a char offset: tabs reach the next multiple of `tab`.
pub fn visual_column(chars: &[char], lines: &Lines, pos: usize, tab: usize) -> usize {
    let tab = tab.max(1);
    let pos = pos.min(chars.len());
    let mut col = 0;
    for c in &chars[lines.start(lines.line_of(pos))..pos] {
        col = if *c == '\t' {
            (col / tab + 1) * tab
        } else {
            col + 1
        };
    }
    col
}

/// The char offset on `line` nearest to a visual column (inside a tab, the closer side;
/// past the end, the line end).
pub fn offset_at_column(
    chars: &[char],
    lines: &Lines,
    line: usize,
    column: usize,
    tab: usize,
) -> usize {
    let tab = tab.max(1);
    let (start, end) = (lines.start(line), lines.end(line));
    let mut col = 0;
    for (i, c) in chars.iter().enumerate().take(end).skip(start) {
        let next = if *c == '\t' {
            (col / tab + 1) * tab
        } else {
            col + 1
        };
        if next > column {
            return if column - col > (next - col) / 2 {
                i + 1
            } else {
                i
            };
        }
        col = next;
    }
    end
}

/// A column selection between two lines: `place` gives, for each line, its (anchor, head)
/// offsets. One selection per line; the head's line holds the primary.
pub fn box_selection_with(
    lines: &Lines,
    anchor_line: usize,
    head_line: usize,
    mut place: impl FnMut(usize) -> (usize, usize),
) -> Cursors {
    let last = lines.count().saturating_sub(1);
    let (a_line, h_line) = (anchor_line.min(last), head_line.min(last));
    let range: Vec<usize> = if a_line <= h_line {
        (a_line..=h_line).collect()
    } else {
        (h_line..=a_line).rev().collect()
    };
    let list: Vec<Selection> = range
        .iter()
        .map(|line| {
            let (a, h) = place(*line);
            Selection::new(a, h)
        })
        .collect();
    let primary = list.len() - 1;
    Cursors::from_list(list, primary)
}

/// A column selection between two (line, visual column) points, clipped to each line.
pub fn box_selection(
    chars: &[char],
    lines: &Lines,
    anchor: (usize, usize),
    head: (usize, usize),
    tab: usize,
) -> Cursors {
    box_selection_with(lines, anchor.0, head.0, |line| {
        (
            offset_at_column(chars, lines, line, anchor.1, tab),
            offset_at_column(chars, lines, line, head.1, tab),
        )
    })
}

/// Ctrl+Alt+Up/Down: a new caret on the next visible line above or below the outermost caret;
/// `place` gives its offset on that line.
pub fn add_cursor_vertical_with(
    lines: &Lines,
    cursors: &Cursors,
    up: bool,
    visible: impl Fn(usize) -> bool,
    place: impl FnOnce(usize) -> usize,
) -> Cursors {
    let edge = if up {
        cursors.all().first()
    } else {
        cursors.all().last()
    }
    .map(|s| lines.line_of(s.head))
    .unwrap_or(0);
    let mut line = edge;
    loop {
        if up {
            if line == 0 {
                return cursors.clone();
            }
            line -= 1;
        } else {
            if line + 1 >= lines.count() {
                return cursors.clone();
            }
            line += 1;
        }
        if visible(line) {
            break;
        }
    }
    let mut out = cursors.clone();
    out.push(Selection::caret(place(line)));
    out
}

/// Ctrl+Alt+Up/Down at the primary caret's visual column.
pub fn add_cursor_vertical(
    chars: &[char],
    lines: &Lines,
    cursors: &Cursors,
    up: bool,
    tab: usize,
    visible: impl Fn(usize) -> bool,
) -> Cursors {
    let column = visual_column(chars, lines, cursors.primary().head, tab);
    add_cursor_vertical_with(lines, cursors, up, visible, |line| {
        offset_at_column(chars, lines, line, column, tab)
    })
}

/// Tab over a selection of several lines: one indent at the start of every line the
/// selections touch; the selections grow with their lines.
pub fn indent(text: &str, cursors: &Cursors, width: usize, spaces: bool) -> (String, Cursors) {
    let chars: Vec<char> = text.chars().collect();
    let lines = Lines::new(&chars);
    let unit = if spaces {
        " ".repeat(width.max(1))
    } else {
        "\t".to_string()
    };
    let n = unit.chars().count();
    let mut touched: Vec<usize> = Vec::new();
    for s in cursors.all() {
        let first = lines.line_of(s.start());
        let mut last = lines.line_of(s.end());
        if last > first && s.end() == lines.start(last) {
            last -= 1;
        }
        touched.extend(first..=last);
    }
    touched.sort_unstable();
    touched.dedup();
    let starts: Vec<usize> = touched
        .iter()
        .map(|l| lines.start(*l))
        // An empty line stays empty.
        .filter(|s| lines.end(lines.line_of(*s)) > *s)
        .collect();
    let edits: Vec<(usize, usize, String)> =
        starts.iter().map(|s| (*s, *s, unit.clone())).collect();
    let (out, _) = apply(text, &edits);
    // A position moves by one indent per line start before it (or at it, for a selection
    // end that is not a line start of an untouched line).
    let map = |pos: usize, at_start_moves: bool| {
        let before = starts
            .iter()
            .filter(|s| **s < pos || (at_start_moves && **s == pos))
            .count();
        pos + before * n
    };
    let mut moved = cursors.clone();
    moved.map(|s| {
        let (lo, hi) = (s.start(), s.end());
        let (lo, hi) = (map(lo, false), map(hi, true));
        if s.anchor <= s.head {
            Selection::new(lo, hi)
        } else {
            Selection::new(hi, lo)
        }
    });
    (out, moved)
}

/// Shift+Tab: removes one indentation level (a tab, or up to `width` leading spaces) from
/// every line touched by a selection. `None` when no line is indented.
pub fn outdent(text: &str, cursors: &Cursors, width: usize) -> Option<(String, Cursors)> {
    let chars: Vec<char> = text.chars().collect();
    let lines = Lines::new(&chars);
    let width = width.max(1);
    let mut touched: Vec<usize> = Vec::new();
    for s in cursors.all() {
        let first = lines.line_of(s.start());
        let mut last = lines.line_of(s.end());
        // A selection ending at a line start does not take that line.
        if last > first && s.end() == lines.start(last) {
            last -= 1;
        }
        touched.extend(first..=last);
    }
    touched.sort_unstable();
    touched.dedup();
    // (line start, chars removed)
    let cuts: Vec<(usize, usize)> = touched
        .iter()
        .map(|line| {
            let start = lines.start(*line);
            let end = lines.end(*line);
            let n = if chars.get(start) == Some(&'\t') {
                1
            } else {
                (start..end)
                    .take_while(|i| chars[*i] == ' ')
                    .count()
                    .min(width)
            };
            (start, n)
        })
        .filter(|(_, n)| *n > 0)
        .collect();
    if cuts.is_empty() {
        return None;
    }
    let edits: Vec<(usize, usize, String)> = cuts
        .iter()
        .map(|(s, n)| (*s, s + n, String::new()))
        .collect();
    let (out, _) = apply(text, &edits);
    let map = |pos: usize| {
        let mut shift = 0;
        for (s, n) in &cuts {
            if *s >= pos {
                break;
            }
            shift += (*n).min(pos - s);
        }
        pos - shift
    };
    let mut moved = cursors.clone();
    moved.map(|s| Selection::new(map(s.anchor), map(s.head)));
    Some((out, moved))
}

/// The IME composition typed at every caret: returns the text, the carets after it and the
/// composed ranges (one per caret).
pub fn type_preedit(
    text: &str,
    cursors: &Cursors,
    preedit: &str,
) -> (String, Cursors, Vec<(usize, usize)>) {
    let (out, carets) = type_text(text, cursors, preedit);
    let n = preedit.chars().count();
    let ranges = carets.all().iter().map(|s| (s.head - n, s.head)).collect();
    (out, carets, ranges)
}

/// Removes the composed ranges (sorted, apart); the carets land where they were.
pub fn clear_ranges(text: &str, ranges: &[(usize, usize)], primary: usize) -> (String, Cursors) {
    let edits: Vec<(usize, usize, String)> = ranges
        .iter()
        .map(|(a, b)| (*a, *b, String::new()))
        .collect();
    let (out, ends) = apply(text, &edits);
    let list = ends.into_iter().map(Selection::caret).collect();
    (
        out,
        Cursors::from_list(list, primary.min(ranges.len().saturating_sub(1))),
    )
}

/// Ctrl+D: with an empty primary, selects its word; otherwise adds the next occurrence of the
/// primary's text (after it, wrapping around) that is not selected yet.
pub fn add_next_occurrence(chars: &[char], cursors: &Cursors) -> Cursors {
    let primary = cursors.primary();
    let mut out = cursors.clone();
    if primary.is_empty() {
        let (s, e) = word_at(chars, primary.head);
        if s < e {
            out.map(|sel| {
                if sel == primary {
                    Selection::new(s, e)
                } else {
                    sel
                }
            });
        }
        return out;
    }
    let needle = &chars[primary.start()..primary.end().min(chars.len())];
    let n = needle.len();
    if n == 0 || n > chars.len() {
        return out;
    }
    let taken = |at: usize| {
        cursors
            .all()
            .iter()
            .any(|s| s.start() == at && s.end() == at + n)
    };
    let count = chars.len() - n + 1;
    let first = primary.end().min(count);
    for k in 0..count {
        let at = (first + k) % count;
        if &chars[at..at + n] == needle && !taken(at) {
            out.push(Selection::new(at, at + n));
            return out;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    /// Merging two carets' deletions keeps the primary on the merged range, not on the caret
    /// that now sits at its old index.
    #[test]
    fn merged_deletion_keeps_the_primary() {
        use super::super::cursors::{Cursors, Selection};
        let text = "ab cdefgh ij";
        let list = vec![
            Selection::caret(1),
            Selection::caret(2),
            Selection::caret(9),
        ];
        let cursors = Cursors::from_list(list, 1);
        assert_eq!(cursors.primary().head, 2);
        let (_, after) = super::delete(text, &cursors, false, super::Unit::Word).unwrap();
        assert_eq!(after.all().len(), 2);
        assert_eq!(after.primary_index(), 0);
        assert_eq!(after.primary().head, 0);
    }

    use super::*;

    fn carets(list: &[usize]) -> Cursors {
        Cursors::from_list(list.iter().map(|p| Selection::caret(*p)).collect(), 0)
    }

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn apply_works_on_char_offsets_and_clamps_them() {
        let (out, ends) = apply(
            "àé日x",
            &[(1, 2, "E".into()), (3, 3, "!".into()), (9, 12, "z".into())],
        );
        assert_eq!(out, "àE日!xz");
        assert_eq!(ends, vec![2, 4, 6]);
        let (out, ends) = apply("", &[(0, 5, "a".into())]);
        assert_eq!((out.as_str(), ends), ("a", vec![1]));
    }

    #[test]
    fn tab_over_several_lines_indents_them() {
        let text = "a\nb\n\nc";
        let cursors = Cursors::single(Selection::new(0, 6));
        let (out, moved) = tab(text, &cursors, 2, true);
        assert_eq!(out, "  a\n  b\n\n  c");
        assert_eq!(moved.primary(), Selection::new(0, out.chars().count()));
        let (back, _) = outdent(&out, &moved, 2).unwrap();
        assert_eq!(back, text);
        // Within one line Tab still types the indent.
        let (one, _) = tab("ab", &Cursors::single(Selection::new(1, 2)), 4, true);
        assert_eq!(one, "a   ");
    }

    #[test]
    fn lines_know_starts_ends_and_columns() {
        let l = Lines::of("ab\ncde\n");
        assert_eq!(l.count(), 3);
        assert_eq!(l.line_of(4), 1);
        assert_eq!((l.start(1), l.end(1)), (3, 6));
        assert_eq!(l.column(5), 2);
        assert_eq!((l.start(2), l.end(2)), (7, 7));
    }

    #[test]
    fn typing_goes_to_every_caret() {
        let (t, c) = type_text("ab\ncd", &carets(&[1, 4]), "XY");
        assert_eq!(t, "aXYb\ncXYd");
        assert_eq!(c.all(), &[Selection::caret(3), Selection::caret(8)]);
    }

    #[test]
    fn typing_replaces_selections() {
        let c = Cursors::from_list(vec![Selection::new(0, 2), Selection::new(5, 3)], 1);
        let (t, c) = type_text("abcdef", &c, "-");
        assert_eq!(t, "-c-f");
        assert_eq!(c.primary(), Selection::caret(3));
    }

    #[test]
    fn backspace_and_delete_act_on_every_caret() {
        let (t, c) = delete("abc\ndef", &carets(&[2, 6]), false, Unit::Char).unwrap();
        assert_eq!(t, "ac\ndf");
        assert_eq!(c.all(), &[Selection::caret(1), Selection::caret(4)]);
        let (t, _) = delete("select from", &carets(&[6]), true, Unit::Word).unwrap();
        assert_eq!(t, "select");
        assert!(delete("abc", &carets(&[0]), false, Unit::Char).is_none());
        // Two carets eating the same char delete it once.
        let (t, c) = delete("abc", &carets(&[1, 2]), false, Unit::Word).unwrap();
        assert_eq!(t, "c");
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn newline_keeps_the_indentation() {
        let (t, c) = newline("  ab", &carets(&[4]));
        assert_eq!(t, "  ab\n  ");
        assert_eq!(c.primary().head, 7);
    }

    #[test]
    fn tab_reaches_the_next_column() {
        let (t, _) = tab("ab", &carets(&[1]), 4, true);
        assert_eq!(t, "a   b");
        let (t, _) = tab("ab", &carets(&[0]), 4, false);
        assert_eq!(t, "\tab");
    }

    #[test]
    fn paste_splits_lines_when_counts_match() {
        let (t, _) = paste("a\nb", &carets(&[1, 3]), "1\n2\n");
        assert_eq!(t, "a1\nb2");
        let (t, _) = paste("a\nb", &carets(&[1, 3]), "x\ny\nz");
        assert_eq!(t, "ax\ny\nz\nbx\ny\nz");
        let (t, _) = paste("a", &carets(&[1]), "1\r\n2");
        assert_eq!(t, "a1\n2");
    }

    #[test]
    fn copies_every_selection() {
        let c = Cursors::from_list(vec![Selection::new(0, 1), Selection::new(2, 4)], 0);
        assert_eq!(selected_text("abcd", &c).as_deref(), Some("a\ncd"));
        assert_eq!(selected_text("abcd", &carets(&[1])), None);
    }

    #[test]
    fn word_moves_and_home() {
        let c = chars("select  a.b\n  x");
        assert_eq!(next_word(&c, 0), 6);
        assert_eq!(next_word(&c, 6), 9);
        assert_eq!(prev_word(&c, 9), 8);
        assert_eq!(prev_word(&c, 6), 0);
        assert_eq!(next_word(&c, 11), 12);
        assert_eq!(prev_word(&c, 12), 11);
        let l = Lines::new(&c);
        assert_eq!(home(&c, &l, 15), 14);
        assert_eq!(home(&c, &l, 14), 12);
        assert_eq!(word_at(&c, 3), (0, 6));
    }

    #[test]
    fn horizontal_moves_collapse_or_extend() {
        let c = chars("abcd");
        let sel = Cursors::single(Selection::new(1, 3));
        assert_eq!(
            move_horizontal(&c, &sel, false, false, false).primary(),
            Selection::caret(1)
        );
        assert_eq!(
            move_horizontal(&c, &sel, true, false, true).primary(),
            Selection::new(1, 4)
        );
        let moved = move_heads(&carets(&[0, 2]), false, |h| h + 1);
        assert_eq!(moved.all(), &[Selection::caret(1), Selection::caret(3)]);
    }

    #[test]
    fn box_selection_clips_short_lines() {
        let t = chars("abcdef\nab\nabcdef");
        let l = Lines::new(&t);
        let c = box_selection(&t, &l, (0, 1), (2, 4), 4);
        assert_eq!(
            c.all(),
            &[
                Selection::new(1, 4),
                Selection::new(8, 9),
                Selection::new(11, 14)
            ]
        );
        assert_eq!(c.primary(), Selection::new(11, 14));
    }

    #[test]
    fn adds_carets_above_and_below_skipping_hidden_lines() {
        let t = chars("abcd\nab\nabcd\nabcd");
        let l = Lines::new(&t);
        let c = Cursors::single(Selection::caret(3));
        let c = add_cursor_vertical(&t, &l, &c, false, 4, |line| line != 2);
        assert_eq!(c.all(), &[Selection::caret(3), Selection::caret(7)]);
        let c = add_cursor_vertical(&t, &l, &c, false, 4, |line| line != 2);
        // The new caret takes the primary's column (2 on the short line).
        assert_eq!(c.primary(), Selection::caret(15));
        let up = add_cursor_vertical(
            &t,
            &l,
            &Cursors::single(Selection::caret(1)),
            true,
            4,
            |_| true,
        );
        assert_eq!(up.len(), 1);
    }

    #[test]
    fn ctrl_d_selects_the_word_then_the_next_occurrences() {
        let c = chars("id, id, x.id");
        let s = add_next_occurrence(&c, &Cursors::single(Selection::caret(1)));
        assert_eq!(s.primary(), Selection::new(0, 2));
        let s = add_next_occurrence(&c, &s);
        assert_eq!(s.primary(), Selection::new(4, 6));
        let s = add_next_occurrence(&c, &s);
        let s = add_next_occurrence(&c, &s);
        assert_eq!(s.len(), 3);
        assert_eq!(s.primary(), Selection::new(10, 12));
    }

    #[test]
    fn visual_columns_expand_tabs() {
        let t = chars("\tab\n    ab\na\tb");
        let l = Lines::new(&t);
        assert_eq!(visual_column(&t, &l, 1, 4), 4);
        assert_eq!(visual_column(&t, &l, 2, 2), 3);
        assert_eq!(visual_column(&t, &l, 13, 4), 4);
        assert_eq!(offset_at_column(&t, &l, 0, 4, 4), 1);
        assert_eq!(offset_at_column(&t, &l, 0, 1, 4), 0);
        assert_eq!(offset_at_column(&t, &l, 0, 3, 4), 1);
        assert_eq!(offset_at_column(&t, &l, 1, 4, 4), 8);
        assert_eq!(offset_at_column(&t, &l, 0, 99, 4), 3);
        // Box selection from column 4: after the tab, after four spaces, after "a\t".
        let c = box_selection(&t, &l, (0, 4), (2, 5), 4);
        assert_eq!(
            c.all(),
            &[
                Selection::new(1, 2),
                Selection::new(8, 9),
                Selection::new(13, 14)
            ]
        );
        // A new caret below a tab-indented one keeps the visual column.
        let c = add_cursor_vertical(
            &t,
            &l,
            &Cursors::single(Selection::caret(2)),
            false,
            4,
            |_| true,
        );
        assert_eq!(c.primary(), Selection::caret(9));
    }

    #[test]
    fn shift_tab_outdents_every_touched_line() {
        let text = "    a\n\tb\n  c\nd";
        let c = Cursors::from_list(vec![Selection::new(2, 7), Selection::caret(13)], 0);
        let (out, c) = outdent(text, &c, 4).unwrap();
        assert_eq!(out, "a\nb\n  c\nd");
        assert_eq!(c.all()[0], Selection::new(0, 2));
        assert_eq!(c.all()[1], Selection::caret(8));
        let c = Cursors::single(Selection::caret(12));
        let (out, c) = outdent("    a\n\tb\n  c\nd", &c, 4).unwrap();
        assert_eq!(out, "    a\n\tb\nc\nd");
        assert_eq!(c.primary(), Selection::caret(10));
        assert!(outdent("a\nb", &Cursors::single(Selection::caret(0)), 4).is_none());
    }

    #[test]
    fn ime_composes_at_every_caret() {
        let c = Cursors::from_list(vec![Selection::caret(1), Selection::caret(3)], 1);
        let (t, c, r) = type_preedit("a\nb", &c, "xy");
        assert_eq!(t, "axy\nbxy");
        assert_eq!(r, vec![(1, 3), (5, 7)]);
        assert_eq!(c.primary(), Selection::caret(7));
        let (t, c) = clear_ranges(&t, &r, c.primary_index());
        assert_eq!(t, "a\nb");
        assert_eq!(c.all(), &[Selection::caret(1), Selection::caret(3)]);
        assert_eq!(c.primary_index(), 1);
    }
}
