//! SQL syntax colouring for the editor: the text is tokenized with `gogosql_sql::tokenizer` (the
//! same lexical rules the splitter and formatter use, so a string or comment is coloured exactly
//! where the engine would see one), and words are coloured as keywords when the dialect lists them.

use crate::theme::Palette;
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, Stroke};
use gogosql_abstractions::SplitterOptions;
use gogosql_sql::tokenizer::{TokenKind, tokenize};
use std::collections::HashSet;

/// The keywords of a dialect, upper-cased, for lookups while colouring.
#[derive(Debug, Clone, Default)]
pub struct Keywords {
    words: HashSet<String>,
}

impl Keywords {
    pub fn new<'a>(words: impl IntoIterator<Item = &'a str>) -> Self {
        let mut set: HashSet<String> = words.into_iter().map(str::to_uppercase).collect();
        // The handful every engine understands, so an editor without a connection still reads well.
        for w in BASE_KEYWORDS {
            set.insert((*w).to_string());
        }
        Self { words: set }
    }

    pub fn contains(&self, word: &str) -> bool {
        self.words.contains(&word.to_uppercase())
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
}

const BASE_KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "IS",
    "IN",
    "AS",
    "ON",
    "JOIN",
    "LEFT",
    "RIGHT",
    "INNER",
    "OUTER",
    "FULL",
    "CROSS",
    "GROUP",
    "BY",
    "ORDER",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "INSERT",
    "INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE",
    "CREATE",
    "ALTER",
    "DROP",
    "TABLE",
    "VIEW",
    "INDEX",
    "PRIMARY",
    "KEY",
    "FOREIGN",
    "REFERENCES",
    "UNIQUE",
    "DEFAULT",
    "CHECK",
    "CONSTRAINT",
    "DISTINCT",
    "UNION",
    "ALL",
    "EXISTS",
    "BETWEEN",
    "LIKE",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "ASC",
    "DESC",
    "WITH",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "TRANSACTION",
    "TRUE",
    "FALSE",
    "TOP",
    "PROCEDURE",
    "FUNCTION",
    "TRIGGER",
    "RETURNS",
    "RETURN",
    "DECLARE",
    "IF",
    "SCHEMA",
    "DATABASE",
    "GRANT",
    "REVOKE",
    "EXPLAIN",
    "TRUNCATE",
    "REPLACE",
    "OVER",
    "PARTITION",
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "CAST",
    "COALESCE",
];

/// Colours `text` for the editor. `highlights` are char ranges painted behind the text (find
/// matches); `current` is the one match painted stronger.
pub fn layout_job(
    text: &str,
    keywords: &Keywords,
    options: Option<&SplitterOptions>,
    palette: &Palette,
    font: FontId,
    highlights: &[(usize, usize)],
    current: Option<(usize, usize)>,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    // Very large buffers are coloured only in their first part: tokenizing megabytes on every
    // frame would make typing lag, and nobody reads a 5 MB dump through syntax colours.
    const LIMIT: usize = 512 * 1024;
    let (coloured, rest) = if text.len() > LIMIT {
        let mut cut = LIMIT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.split_at(cut)
    } else {
        (text, "")
    };

    let base = TextFormat {
        font_id: font.clone(),
        color: palette.foreground,
        ..Default::default()
    };
    let mut spans: Vec<(usize, usize, Color32)> = Vec::new();
    for token in tokenize(coloured, options) {
        let color = match token.kind {
            TokenKind::Whitespace => palette.foreground,
            TokenKind::Comment => palette.syntax_comment,
            TokenKind::Literal => {
                if token
                    .text
                    .starts_with(|c: char| c.is_ascii_digit() || c == '.')
                {
                    palette.syntax_number
                } else {
                    palette.syntax_string
                }
            }
            TokenKind::QuotedIdentifier => palette.syntax_identifier,
            TokenKind::Punctuation => palette.syntax_punctuation,
            TokenKind::Word => {
                if token.text.chars().all(|c| c.is_ascii_digit() || c == '.') {
                    palette.syntax_number
                } else if keywords.contains(token.text) {
                    palette.syntax_keyword
                } else {
                    palette.foreground
                }
            }
        };
        spans.push((token.start, token.start + token.text.len(), color));
    }
    if !rest.is_empty() {
        spans.push((coloured.len(), text.len(), palette.foreground));
    }
    // Tokens must cover the text exactly; anything the tokenizer skipped is filled in plainly so
    // the galley always holds every character (the cursor would be wrong otherwise).
    let mut covered = 0;
    let mut filled: Vec<(usize, usize, Color32)> = Vec::with_capacity(spans.len());
    for (s, e, c) in spans {
        if s > covered {
            filled.push((covered, s, palette.foreground));
        }
        if e > covered {
            filled.push((s.max(covered), e, c));
            covered = e;
        }
    }
    if covered < text.len() {
        filled.push((covered, text.len(), palette.foreground));
    }

    // Find matches come in as char ranges; turned into byte ranges once.
    let byte_ranges: Vec<(usize, usize, bool)> = if highlights.is_empty() {
        Vec::new()
    } else {
        let offsets: Vec<usize> = text
            .char_indices()
            .map(|(b, _)| b)
            .chain(std::iter::once(text.len()))
            .collect();
        let at = |c: usize| offsets.get(c).copied().unwrap_or(text.len());
        highlights
            .iter()
            .map(|(s, e)| (at(*s), at(*e), current == Some((*s, *e))))
            .collect()
    };

    for (s, e, color) in filled {
        // Split each span at highlight boundaries so the background follows the match exactly.
        // Matches are sorted and disjoint: only those overlapping the span are looked at.
        let mut cuts = vec![s, e];
        let first = byte_ranges.partition_point(|(_, he, _)| *he <= s);
        let overlapping =
            &byte_ranges[first..byte_ranges[first..].partition_point(|(hs, _, _)| *hs < e) + first];
        for (hs, he, _) in overlapping {
            if *hs > s && *hs < e {
                cuts.push(*hs);
            }
            if *he > s && *he < e {
                cuts.push(*he);
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        for w in cuts.windows(2) {
            let (a, b) = (w[0], w[1]);
            if a >= b || !text.is_char_boundary(a) || !text.is_char_boundary(b) {
                continue;
            }
            let mut format = TextFormat {
                color,
                ..base.clone()
            };
            if let Some((_, _, is_current)) =
                overlapping.iter().find(|(hs, he, _)| a >= *hs && b <= *he)
            {
                format.background = if *is_current {
                    palette.warning.gamma_multiply(0.55)
                } else {
                    palette.warning.gamma_multiply(0.25)
                };
            }
            if color == palette.syntax_comment {
                format.italics = true;
            }
            format.underline = Stroke::NONE;
            job.append(&text[a..b], 0.0, format);
        }
    }
    if text.is_empty() {
        job.append("", 0.0, base);
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_holds_every_character() {
        let p = crate::theme::Palette::for_dark(false);
        let kw = Keywords::new(["SELECT"]);
        let text = "select 'a' -- c\nfrom t where x = 1.5;";
        let job = layout_job(
            text,
            &kw,
            None,
            p,
            FontId::monospace(13.0),
            &[(0, 6)],
            Some((0, 6)),
        );
        assert_eq!(job.text, text);
        assert!(job.sections.len() > 5);
    }

    #[test]
    fn keywords_ignore_case() {
        let kw = Keywords::new(["merge"]);
        assert!(kw.contains("MERGE"));
        assert!(kw.contains("select"));
        assert!(!kw.contains("customer"));
    }
}
