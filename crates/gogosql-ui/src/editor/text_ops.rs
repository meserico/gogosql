//! Pure text operations of the SQL editor: caret position, line comments, case changes, find and
//! replace, go to line and the statement under the caret. They work on plain strings and char
//! indices (what egui's cursor counts), so they are tested without a window.

use gogosql_abstractions::StatementInfo;

/// The byte offset of a char index (clamped to the end).
pub fn byte_of_char(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map(|(b, _)| b)
        .unwrap_or(text.len())
}

/// The char index of a byte offset (clamped to the end; a byte inside a char counts as that char).
pub fn char_of_byte(text: &str, byte: usize) -> usize {
    let byte = byte.min(text.len());
    text.char_indices().take_while(|(b, _)| *b < byte).count()
}

/// Byte offsets and char indices of a text, converted in O(log lines + line length) instead of
/// a scan from the start: the char index of every line start, built once per revision. The
/// decorations of a large script convert hundreds of offsets per frame through it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CharIndex {
    /// `(byte, char)` of each line start, in order; the first is `(0, 0)`.
    lines: Vec<(usize, usize)>,
}

impl CharIndex {
    pub fn new(text: &str) -> Self {
        let mut lines = vec![(0, 0)];
        let mut chars = 0;
        let mut last = 0;
        for (b, _) in text.match_indices('\n') {
            chars += text[last..b].chars().count() + 1;
            last = b + 1;
            lines.push((last, chars));
        }
        Self { lines }
    }

    /// The char index of a byte offset (clamped to the end; a byte inside a char counts as
    /// that char), as [`char_of_byte`].
    pub fn char_of_byte(&self, text: &str, byte: usize) -> usize {
        let byte = byte.min(text.len());
        let at = self.lines.partition_point(|(b, _)| *b <= byte) - 1;
        let (start, chars) = self.lines[at];
        chars
            + text[start..]
                .char_indices()
                .take_while(|(b, _)| start + *b < byte)
                .count()
    }

    /// The byte offset of a char index (clamped to the end), as [`byte_of_char`].
    pub fn byte_of_char(&self, text: &str, char_index: usize) -> usize {
        let at = self.lines.partition_point(|(_, c)| *c <= char_index) - 1;
        let (start, chars) = self.lines[at];
        text[start..]
            .char_indices()
            .nth(char_index - chars)
            .map_or(text.len(), |(b, _)| start + b)
    }
}

/// One-based line and column of a char index.
pub fn line_col(text: &str, char_index: usize) -> (usize, usize) {
    let mut line = 1;
    let mut col = 1;
    for c in text.chars().take(char_index) {
        if c == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

/// The char index where a one-based line starts; past the last line, the end of the text.
pub fn line_start(text: &str, line: usize) -> usize {
    if line <= 1 {
        return 0;
    }
    let mut current = 1;
    for (i, c) in text.chars().enumerate() {
        if c == '\n' {
            current += 1;
            if current == line {
                return i + 1;
            }
        }
    }
    text.chars().count()
}

pub fn line_count(text: &str) -> usize {
    text.chars().filter(|c| *c == '\n').count() + 1
}

/// The char range of the whole lines touched by `[start, end)`.
fn touched_lines(chars: &[char], start: usize, end: usize) -> (usize, usize) {
    let mut s = start.min(chars.len());
    while s > 0 && chars[s - 1] != '\n' {
        s -= 1;
    }
    // A selection ending at the very start of a line does not take that line.
    let mut e = if end > start && end > 0 && chars.get(end - 1) == Some(&'\n') {
        end - 1
    } else {
        end.min(chars.len())
    };
    while e < chars.len() && chars[e] != '\n' {
        e += 1;
    }
    (s, e)
}

/// Toggles `-- ` on every line touched by the selection: when every non-blank line is commented
/// the comments go, otherwise every line gets one.
/// Returns the new text and the new selection (char indices).
pub fn toggle_line_comment(text: &str, start: usize, end: usize) -> (String, usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let (s, e) = touched_lines(&chars, start.min(end), start.max(end));
    let block: String = chars[s..e].iter().collect();
    let lines: Vec<&str> = block.split('\n').collect();
    let all_commented = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .all(|l| l.trim_start().starts_with("--"))
        && lines.iter().any(|l| !l.trim().is_empty());
    let changed: Vec<String> = lines
        .iter()
        .map(|line| {
            if line.trim().is_empty() {
                return (*line).to_string();
            }
            if all_commented {
                let indent = line.len() - line.trim_start().len();
                let rest = &line[indent + 2..];
                let rest = rest.strip_prefix(' ').unwrap_or(rest);
                format!("{}{}", &line[..indent], rest)
            } else {
                format!("-- {line}")
            }
        })
        .collect();
    let replacement = changed.join("\n");
    let new_len = replacement.chars().count();
    let mut out: String = chars[..s].iter().collect();
    out.push_str(&replacement);
    out.extend(chars[e..].iter());
    (out, s, s + new_len)
}

/// Upper- or lower-cases the selection (or, without one, the word under the caret).
pub fn change_case(text: &str, start: usize, end: usize, upper: bool) -> (String, usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let (mut s, mut e) = (
        start.min(end).min(chars.len()),
        start.max(end).min(chars.len()),
    );
    if s == e {
        while s > 0 && is_word_char(chars[s - 1]) {
            s -= 1;
        }
        while e < chars.len() && is_word_char(chars[e]) {
            e += 1;
        }
    }
    let part: String = chars[s..e].iter().collect();
    let changed = if upper {
        part.to_uppercase()
    } else {
        part.to_lowercase()
    };
    let mut out: String = chars[..s].iter().collect();
    let new_end = s + changed.chars().count();
    out.push_str(&changed);
    out.extend(chars[e..].iter());
    (out, s, new_end)
}

pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Every match of `needle` in `text`, as char ranges.
pub fn find_all(text: &str, needle: &str, match_case: bool) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    // Lower-casing can change the length of a character (e.g. 'İ' becomes two), so every
    // folded char remembers the original char it came from; matches map back through it.
    let mut hay: Vec<char> = Vec::with_capacity(text.len());
    let mut origin: Vec<usize> = Vec::with_capacity(text.len());
    for (index, c) in text.chars().enumerate() {
        if match_case {
            hay.push(c);
            origin.push(index);
        } else {
            for lower in c.to_lowercase() {
                hay.push(lower);
                origin.push(index);
            }
        }
    }
    let pat: Vec<char> = if match_case {
        needle.chars().collect()
    } else {
        needle.chars().flat_map(char::to_lowercase).collect()
    };
    let mut out = Vec::new();
    if pat.is_empty() || pat.len() > hay.len() {
        return out;
    }
    let mut i = 0;
    while i + pat.len() <= hay.len() {
        let end = i + pat.len();
        // A match must cover whole original characters, never half of a folded one.
        let whole = (i == 0 || origin[i - 1] != origin[i])
            && (end == hay.len() || origin[end] != origin[end - 1]);
        if whole && hay[i..end] == pat[..] {
            out.push((origin[i], origin[end - 1] + 1));
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// The first match at or after `from`, wrapping around.
pub fn find_next(
    text: &str,
    needle: &str,
    match_case: bool,
    from: usize,
) -> Option<(usize, usize)> {
    let all = find_all(text, needle, match_case);
    all.iter()
        .copied()
        .find(|(s, _)| *s >= from)
        .or_else(|| all.first().copied())
}

/// The last match before `before`, wrapping around.
pub fn find_previous(
    text: &str,
    needle: &str,
    match_case: bool,
    before: usize,
) -> Option<(usize, usize)> {
    let all = find_all(text, needle, match_case);
    all.iter()
        .rev()
        .copied()
        .find(|(s, _)| *s < before)
        .or_else(|| all.last().copied())
}

/// Replaces a char range.
pub fn replace_range(text: &str, start: usize, end: usize, with: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let (s, e) = (
        start.min(chars.len()),
        end.min(chars.len()).max(start.min(chars.len())),
    );
    let mut out: String = chars[..s].iter().collect();
    out.push_str(with);
    out.extend(chars[e..].iter());
    out
}

/// Replaces every match; returns the new text and how many were replaced.
pub fn replace_all(text: &str, needle: &str, with: &str, match_case: bool) -> (String, usize) {
    let matches = find_all(text, needle, match_case);
    if matches.is_empty() {
        return (text.to_string(), 0);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (s, e) in &matches {
        out.extend(chars[last..*s].iter());
        out.push_str(with);
        last = *e;
    }
    out.extend(chars[last..].iter());
    (out, matches.len())
}

/// The statement under the caret (byte offset): the one that contains it, else the nearest one
/// that ends before it (the caret usually sits right after the terminating semicolon).
pub fn statement_at(statements: &[StatementInfo], caret_byte: usize) -> Option<&StatementInfo> {
    statements
        .iter()
        .find(|s| caret_byte >= s.start_offset && caret_byte <= s.start_offset + s.length)
        .or_else(|| {
            statements
                .iter()
                .rev()
                .find(|s| s.start_offset + s.length <= caret_byte)
        })
        .or_else(|| statements.first())
}

/// The indentation of the line holding `char_index`, for auto-indent after Enter.
pub fn indentation_before(text: &str, char_index: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut s = char_index.min(chars.len());
    while s > 0 && chars[s - 1] != '\n' {
        s -= 1;
    }
    chars[s..]
        .iter()
        .take_while(|c| **c == ' ' || **c == '\t')
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_char_index_agrees_with_the_scans() {
        let text = "sé\nàb€\n\nlast😀x";
        let index = CharIndex::new(text);
        for byte in 0..=text.len() + 2 {
            assert_eq!(
                index.char_of_byte(text, byte),
                char_of_byte(text, byte),
                "{byte}"
            );
        }
        for c in 0..=text.chars().count() + 2 {
            assert_eq!(index.byte_of_char(text, c), byte_of_char(text, c), "{c}");
        }
        assert_eq!(CharIndex::new("").char_of_byte("", 3), 0);
    }

    #[test]
    fn line_and_column_are_one_based() {
        assert_eq!(line_col("ab\ncd", 0), (1, 1));
        assert_eq!(line_col("ab\ncd", 4), (2, 2));
        assert_eq!(line_start("ab\ncd\nef", 3), 6);
        assert_eq!(line_start("ab", 9), 2);
        assert_eq!(line_count("a\nb\n"), 3);
    }

    #[test]
    fn toggles_comments_on_touched_lines() {
        let (out, s, e) = toggle_line_comment("select 1;\nselect 2;", 2, 12);
        assert_eq!(out, "-- select 1;\n-- select 2;");
        assert_eq!((s, e), (0, out.chars().count()));
        let (back, _, _) = toggle_line_comment(&out, 0, 3);
        assert_eq!(back, "select 1;\n-- select 2;");
        let (all_back, _, _) = toggle_line_comment(&out, 0, out.chars().count());
        assert_eq!(all_back, "select 1;\nselect 2;");
    }

    #[test]
    fn mixed_lines_are_all_commented() {
        let (out, _, _) = toggle_line_comment("-- a\nb", 0, 6);
        assert_eq!(out, "-- -- a\n-- b");
    }

    #[test]
    fn changes_case_of_selection_or_word() {
        assert_eq!(
            change_case("select x from t", 0, 6, true).0,
            "SELECT x from t"
        );
        assert_eq!(change_case("SELECT x", 3, 3, false).0, "select x");
    }

    #[test]
    fn finds_and_replaces_ignoring_case() {
        assert_eq!(
            find_all("Ab ab AB", "ab", false),
            vec![(0, 2), (3, 5), (6, 8)]
        );
        assert_eq!(find_all("Ab ab AB", "ab", true), vec![(3, 5)]);
        assert_eq!(find_next("a b a", "a", false, 1), Some((4, 5)));
        assert_eq!(find_next("a b a", "a", false, 5), Some((0, 1)));
        assert_eq!(find_previous("a b a", "a", false, 4), Some((0, 1)));
        assert_eq!(
            replace_all("x1 X2", "x", "y", false),
            ("y1 y2".to_string(), 2)
        );
    }

    #[test]
    fn statement_at_caret_prefers_the_one_containing_it() {
        let s = |start: usize, len: usize| StatementInfo {
            index: 0,
            text: String::new(),
            start_offset: start,
            length: len,
            start_line: 1,
            kind: Default::default(),
        };
        let list = vec![s(0, 9), s(11, 9)];
        assert_eq!(statement_at(&list, 3).map(|x| x.start_offset), Some(0));
        assert_eq!(statement_at(&list, 10).map(|x| x.start_offset), Some(0));
        assert_eq!(statement_at(&list, 15).map(|x| x.start_offset), Some(11));
    }

    #[test]
    fn char_and_byte_offsets_round_trip() {
        let t = "é1";
        assert_eq!(byte_of_char(t, 1), 2);
        assert_eq!(char_of_byte(t, 2), 1);
        assert_eq!(indentation_before("  ab\n    cd", 9), "    ");
    }

    #[test]
    fn case_insensitive_find_maps_back_through_folded_characters() {
        // 'İ' lower-cases to two chars; matches after it must still land on the right chars.
        let text = "İx SELECT select";
        assert_eq!(find_all(text, "select", false), vec![(3, 9), (10, 16)]);
        assert_eq!(find_all(text, "i̇x", false), vec![(0, 2)]);
        assert_eq!(find_all(text, "SELECT", true), vec![(3, 9)]);
    }
}
