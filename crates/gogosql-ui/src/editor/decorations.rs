//! What the editor paints over its text: the statement Ctrl+Enter would run, diagnostics (a wavy line under an error or an unknown name), the matching bracket,
//! and the active tab stop of a template.

use egui::text::{CCursor, Galley};
use egui::{Color32, Painter, Pos2, Stroke, Vec2};
use gogosql_abstractions::SplitterOptions;
use gogosql_sql::tokenizer::{TokenKind, tokenize};

/// A problem shown in the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Byte range in the buffer.
    pub start: usize,
    pub end: usize,
    pub message: String,
    /// An error (red) rather than a warning (amber).
    pub error: bool,
}

/// The byte range to underline for an error the engine placed at `offset` inside the statement
/// `statement` (a byte range of `text`): the word, quoted name or single character there; the
/// whole statement when the engine gave no position (`offset` at the statement's start) or one
/// outside it.
pub fn error_span(text: &str, statement: (usize, usize), offset: Option<usize>) -> (usize, usize) {
    // Every bound lands on a character boundary, so no slice below can split a character.
    let end = text.floor_char_boundary(statement.1.min(text.len()));
    let start = text.floor_char_boundary(statement.0.min(end));
    let Some(at) = offset
        .map(|o| text.floor_char_boundary(o.min(text.len())))
        .filter(|o| *o > start && *o < end)
    else {
        return (start, end);
    };
    let rest = &text[at..end];
    let mut chars = rest.char_indices();
    let Some((_, first)) = chars.next() else {
        return (start, end);
    };
    let len = match first {
        '"' | '`' | '[' | '\'' => {
            let close = if first == '[' { ']' } else { first };
            rest[1..].find(close).map_or(rest.len(), |i| i + 2)
        }
        c if c.is_alphanumeric() || c == '_' || c == '@' || c == '#' || c == '$' => rest
            .char_indices()
            .find(|(_, c)| !(c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '$' | '.')))
            .map_or(rest.len(), |(i, _)| i),
        c => c.len_utf8(),
    };
    (at, (at + len.max(1)).min(end))
}

#[cfg(test)]
mod error_span_tests {
    use super::error_span;

    #[test]
    fn underlines_the_word_at_the_position() {
        let text = "SELECT 1;\nSELECT * FORM t;";
        let statement = (10, text.len());
        assert_eq!(error_span(text, statement, Some(19)), (19, 23));
        // No position, or the statement's start: the whole statement.
        assert_eq!(error_span(text, statement, None), statement);
        assert_eq!(error_span(text, statement, Some(10)), statement);
        assert_eq!(error_span(text, statement, Some(99)), statement);
        // Bounds inside a multi-byte character are floored, never sliced through.
        let wide = "SELECT 'èè' FROM nope";
        let inside = wide.find('è').unwrap() + 1;
        assert_eq!(error_span(wide, (0, inside), Some(3)), (3, 6));
        assert_eq!(
            error_span(wide, (0, wide.len()), Some(inside)).0,
            inside - 1
        );
        // A quoted name and a punctuation mark.
        let text = "SELECT \"a b\" , ;";
        assert_eq!(error_span(text, (0, text.len()), Some(7)), (7, 12));
        assert_eq!(error_span(text, (0, text.len()), Some(15)), (15, 16));
    }
}

/// How a range is marked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mark {
    Underline(Color32),
    Wavy(Color32),
    Box(Color32),
    Fill(Color32),
}

/// The screen rectangles a char range covers, one per row.
pub fn range_rects(galley: &Galley, origin: Pos2, start: usize, end: usize) -> Vec<egui::Rect> {
    let mut rects = Vec::new();
    let mut row_start = 0usize;
    for placed in &galley.rows {
        let count = placed.char_count_including_newline().0;
        let row_end = row_start + count;
        let glyphs = placed.row.glyphs.len();
        if end > row_start && start < row_start + glyphs.max(1) {
            let a = start.saturating_sub(row_start).min(glyphs);
            let b = (end - row_start).min(glyphs);
            let x0 = placed.row.x_offset(epaint_index(a));
            let x1 = placed.row.x_offset(epaint_index(b));
            if x1 > x0 {
                let min = origin + placed.pos.to_vec2() + Vec2::new(x0, 0.0);
                rects.push(egui::Rect::from_min_size(
                    min,
                    Vec2::new(x1 - x0, placed.row.size.y),
                ));
            }
        }
        if row_start >= end {
            break;
        }
        row_start = row_end;
    }
    rects
}

fn epaint_index(i: usize) -> egui::epaint::text::CharIndex {
    egui::epaint::text::CharIndex(i)
}

/// Paints a mark over a char range.
pub fn paint(
    painter: &Painter,
    galley: &Galley,
    origin: Pos2,
    start: usize,
    end: usize,
    mark: Mark,
) {
    for rect in range_rects(galley, origin, start, end) {
        match mark {
            Mark::Underline(color) => {
                let y = rect.bottom() - 0.5;
                painter.line_segment(
                    [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                    Stroke::new(1.0, color),
                );
            }
            Mark::Wavy(color) => {
                let y = rect.bottom() - 1.5;
                let mut points = Vec::new();
                let mut x = rect.left();
                let mut up = true;
                while x <= rect.right() {
                    points.push(egui::pos2(x, if up { y - 1.5 } else { y + 0.5 }));
                    x += 2.5;
                    up = !up;
                }
                if points.len() > 1 {
                    painter.add(egui::Shape::line(points, Stroke::new(1.0, color)));
                }
            }
            Mark::Box(color) => {
                painter.rect_stroke(
                    rect.expand(0.5),
                    egui::CornerRadius::same(2),
                    Stroke::new(1.0, color),
                    egui::StrokeKind::Outside,
                );
            }
            Mark::Fill(color) => {
                painter.rect_filled(rect, egui::CornerRadius::same(2), color);
            }
        }
    }
}

/// The char under a screen position, when it is inside the text.
pub fn char_at(galley: &Galley, origin: Pos2, pos: Pos2) -> Option<usize> {
    let local = pos - origin;
    if local.y < 0.0 || local.y > galley.size().y || local.x < 0.0 || local.x > galley.size().x {
        return None;
    }
    let cursor: CCursor = galley.cursor_from_pos(local);
    Some(cursor.index.0)
}

/// The bracket next to the caret (byte offset) and its partner, as byte offsets; brackets in
/// strings and comments do not count.
pub fn matching_bracket(
    text: &str,
    caret: usize,
    options: Option<&SplitterOptions>,
) -> Option<(usize, usize)> {
    bracket_partner(&bracket_tokens(text, options), caret)
}

/// The round brackets of a text outside strings and comments, in order: tokenized once per
/// change of the text, then searched on every caret move by [`bracket_partner`].
pub fn bracket_tokens(text: &str, options: Option<&SplitterOptions>) -> Vec<(usize, char)> {
    tokenize(text, options)
        .into_iter()
        .filter(|t| t.kind == TokenKind::Punctuation && matches!(t.text, "(" | ")"))
        .map(|t| (t.start, t.text.chars().next().unwrap_or('(')))
        .collect()
}

/// The bracket next to the caret in a list from [`bracket_tokens`], and its partner.
pub fn bracket_partner(brackets: &[(usize, char)], caret: usize) -> Option<(usize, usize)> {
    let find = |at: usize| brackets.binary_search_by_key(&at, |(b, _)| *b).ok();
    let at = caret
        .checked_sub(1)
        .and_then(find)
        .or_else(|| find(caret))?;
    let (pos, ch) = brackets[at];
    let mut depth = 0i32;
    if ch == '(' {
        for &(p, c) in &brackets[at..] {
            depth += if c == '(' { 1 } else { -1 };
            if depth == 0 {
                return Some((pos, p));
            }
        }
    } else {
        for &(p, c) in brackets[..=at].iter().rev() {
            depth += if c == ')' { 1 } else { -1 };
            if depth == 0 {
                return Some((p, pos));
            }
        }
    }
    None
}

/// The identifier (with its qualifiers, `s.t.c`) around a byte offset, as a byte range.
pub fn identifier_at(text: &str, byte: usize) -> Option<(usize, usize)> {
    let is_part = |c: char| c.is_alphanumeric() || c == '_' || c == '.' || c == '"' || c == '$';
    if byte > text.len() {
        return None;
    }
    let mut start = byte;
    while let Some(c) = text[..start].chars().next_back() {
        if !is_part(c) {
            break;
        }
        start -= c.len_utf8();
    }
    let mut end = byte;
    while let Some(c) = text[end..].chars().next() {
        if !is_part(c) {
            break;
        }
        end += c.len_utf8();
    }
    let word = text[start..end].trim_matches('.');
    (!word.is_empty() && word.chars().any(|c| c.is_alphabetic())).then_some((start, end))
}

/// The word right before a char offset (for template triggers), as a char range.
pub fn word_before(text: &str, caret_char: usize) -> Option<(usize, String)> {
    let chars: Vec<char> = text.chars().take(caret_char).collect();
    let mut start = chars.len();
    while start > 0 && (chars[start - 1].is_alphanumeric() || chars[start - 1] == '_') {
        start -= 1;
    }
    (start < chars.len()).then(|| (start, chars[start..].iter().collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_matching_bracket_outside_strings() {
        let text = "select f(a, ')', (b))";
        assert_eq!(matching_bracket(text, 9, None), Some((8, 20)));
        assert_eq!(matching_bracket(text, 21, None), Some((8, 20)));
    }

    #[test]
    fn reads_the_identifier_and_the_word_before() {
        let text = "select * from sales.orders o";
        let (s, e) = identifier_at(text, 18).unwrap();
        assert_eq!(&text[s..e], "sales.orders");
        assert_eq!(word_before("x sel", 5), Some((2, "sel".to_string())));
    }
}
