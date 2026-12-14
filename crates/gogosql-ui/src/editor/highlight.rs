//! SQL syntax colouring for the editor: the text is tokenized with `gogosql_sql::tokenizer` (the
//! same lexical rules the splitter and formatter use, so a string or comment is coloured exactly
//! where the engine would see one), and words are coloured as keywords when the dialect lists them.

use crate::theme::Palette;
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, Stroke};
use gogosql_abstractions::SplitterOptions;
use gogosql_sql::tokenizer::{TokenKind, tokenize};
use std::collections::HashSet;

/// Very large buffers are coloured only in their first part, and the editor's other whole-text
/// scans (bracket pairs) stop at the same size: tokenizing megabytes on every change would make
/// typing lag, and nobody reads a 5 MB dump through syntax colours.
pub(crate) const HIGHLIGHT_LIMIT: usize = 512 * 1024;

/// The keywords of a dialect, upper-cased, for lookups while colouring.
#[derive(Debug, Clone, Default)]
pub struct Keywords {
    words: HashSet<String>,
    /// A digest of the words, computed once: caches over the coloured text key on it, so two
    /// lists with the same words share a layout and a new list always rebuilds it.
    content_id: u64,
}

impl Keywords {
    pub fn new<'a>(words: impl IntoIterator<Item = &'a str>) -> Self {
        let mut set: HashSet<String> = words.into_iter().map(str::to_uppercase).collect();
        // The handful every engine understands, so an editor without a connection still reads well.
        for w in BASE_KEYWORDS {
            set.insert((*w).to_string());
        }
        // Order-independent: the sum of each word's hash, plus the count.
        let content_id = set
            .iter()
            .map(|w| {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                w.hash(&mut h);
                h.finish()
            })
            .fold(set.len() as u64, u64::wrapping_add);
        Self {
            words: set,
            content_id,
        }
    }

    /// What the list holds, as a number: equal lists give equal ids.
    pub fn content_id(&self) -> u64 {
        self.content_id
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

/// How a token is set: the face of its family it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Face {
    Regular,
    /// SQL keywords, semi-bold.
    Bold,
    /// Comments.
    Italic,
}

/// Data types, coloured as types wherever they appear (`VARCHAR(20)` included).
const TYPES: &[&str] = &[
    "INT",
    "INTEGER",
    "BIGINT",
    "SMALLINT",
    "TINYINT",
    "DECIMAL",
    "NUMERIC",
    "NUMBER",
    "FLOAT",
    "REAL",
    "DOUBLE",
    "MONEY",
    "CHAR",
    "NCHAR",
    "VARCHAR",
    "NVARCHAR",
    "VARCHAR2",
    "NVARCHAR2",
    "TEXT",
    "NTEXT",
    "CLOB",
    "NCLOB",
    "BLOB",
    "BYTEA",
    "BINARY",
    "VARBINARY",
    "DATE",
    "TIME",
    "TIMESTAMP",
    "TIMESTAMPTZ",
    "DATETIME",
    "DATETIME2",
    "DATETIMEOFFSET",
    "INTERVAL",
    "BOOLEAN",
    "BOOL",
    "BIT",
    "UUID",
    "UNIQUEIDENTIFIER",
    "JSON",
    "JSONB",
    "XML",
    "SERIAL",
    "BIGSERIAL",
];

/// Words that open a parenthesis without being a function call (`IN (…)`, `VALUES (…)`).
const CLAUSES: &[&str] = &[
    "IN",
    "VALUES",
    "EXISTS",
    "AS",
    "ON",
    "USING",
    "OVER",
    "FILTER",
    "WITHIN",
    "AND",
    "OR",
    "NOT",
    "INTO",
    "TABLE",
    "KEY",
    "REFERENCES",
    "CHECK",
    "UNIQUE",
    "ANY",
    "ALL",
    "SOME",
    "WHERE",
    "SELECT",
    "FROM",
    "JOIN",
    "WITH",
    "RETURNS",
    "PRIMARY",
    "INDEX",
    "VIEW",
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
    let (coloured, rest) = if text.len() > HIGHLIGHT_LIMIT {
        let mut cut = HIGHLIGHT_LIMIT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.split_at(cut)
    } else {
        (text, "")
    };

    let base = TextFormat {
        font_id: font.clone(),
        color: palette.ink,
        ..Default::default()
    };
    // (start, end, colour, face): keywords are semi-bold and comments italic by kind, never by
    // colour.
    let mut spans: Vec<(usize, usize, Color32, Face)> = Vec::new();
    let tokens = tokenize(coloured, options);
    for (i, token) in tokens.iter().enumerate() {
        let next = tokens.get(i + 1);
        let adjacent = |t: Option<&gogosql_sql::tokenizer::Token<'_>>| {
            t.is_some_and(|t| t.start == token.start + token.text.len())
        };
        let previous_is_colon = i > 0 && {
            let prev = &tokens[i - 1];
            prev.text == ":" && prev.start + 1 == token.start
        };
        let (color, face) = match token.kind {
            TokenKind::Whitespace => (palette.ink, Face::Regular),
            TokenKind::Comment => (palette.syn_comment, Face::Italic),
            TokenKind::Literal => {
                if token
                    .text
                    .starts_with(|c: char| c.is_ascii_digit() || c == '.')
                {
                    (palette.syn_number, Face::Regular)
                } else {
                    (palette.syn_string, Face::Regular)
                }
            }
            TokenKind::QuotedIdentifier => (palette.syn_identifier, Face::Regular),
            // `:name` parameters: the colon and the name are one parameter.
            TokenKind::Punctuation
                if token.text == "?"
                    || (token.text == ":"
                        && adjacent(next)
                        && next.is_some_and(|n| n.kind == TokenKind::Word)) =>
            {
                (palette.syn_param, Face::Regular)
            }
            TokenKind::Punctuation => (palette.syn_operator, Face::Regular),
            TokenKind::Word => {
                let word = token.text;
                if word.chars().all(|c| c.is_ascii_digit() || c == '.') {
                    (palette.syn_number, Face::Regular)
                } else if previous_is_colon || word.starts_with(['@', '$']) {
                    (palette.syn_param, Face::Regular)
                } else if TYPES.iter().any(|t| t.eq_ignore_ascii_case(word)) {
                    (palette.syn_type, Face::Regular)
                } else if adjacent(next)
                    && next.is_some_and(|n| n.text == "(")
                    && !CLAUSES.iter().any(|t| t.eq_ignore_ascii_case(word))
                {
                    (palette.syn_function, Face::Regular)
                } else if keywords.contains(word) {
                    (palette.syn_keyword, Face::Bold)
                } else {
                    (palette.syn_identifier, Face::Regular)
                }
            }
        };
        spans.push((token.start, token.start + token.text.len(), color, face));
    }
    if !rest.is_empty() {
        spans.push((coloured.len(), text.len(), palette.ink, Face::Regular));
    }
    // Tokens must cover the text exactly; anything the tokenizer skipped is filled in plainly so
    // the galley always holds every character (the cursor would be wrong otherwise).
    let mut covered = 0;
    let mut filled: Vec<(usize, usize, Color32, Face)> = Vec::with_capacity(spans.len());
    for (s, e, c, face) in spans {
        if s > covered {
            filled.push((covered, s, palette.ink, Face::Regular));
        }
        if e > covered {
            filled.push((s.max(covered), e, c, face));
            covered = e;
        }
    }
    if covered < text.len() {
        filled.push((covered, text.len(), palette.ink, Face::Regular));
    }
    // The bundled monospace has real semi-bold and italic faces; another family is slanted
    // instead and keeps its weight.
    let faces = (font.family == egui::FontFamily::Monospace).then(|| {
        (
            FontId::new(font.size, crate::theme::mono_semibold_family()),
            FontId::new(font.size, crate::theme::mono_italic_family()),
        )
    });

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

    for (s, e, color, face) in filled {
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
            match (face, &faces) {
                (Face::Bold, Some((bold, _))) => format.font_id = bold.clone(),
                (Face::Italic, Some((_, italic))) => format.font_id = italic.clone(),
                (Face::Italic, None) => format.italics = true,
                _ => {}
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
        assert_eq!(kw.content_id(), Keywords::new(["select"]).content_id());
        assert_ne!(
            kw.content_id(),
            Keywords::new(["SELECT", "MERGE"]).content_id()
        );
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

    /// The italic face follows the token kind: a palette whose comment colour equals another
    /// token's colour sets only the comments in italic.
    #[test]
    fn only_comments_are_italic() {
        let mut p = *crate::theme::Palette::for_dark(false);
        p.syn_comment = p.ink;
        let job = layout_job(
            "x -- c",
            &Keywords::default(),
            None,
            &p,
            FontId::monospace(13.0),
            &[],
            None,
        );
        for section in &job.sections {
            let piece = &job.text[section.byte_range.start.0..section.byte_range.end.0];
            let italic = section.format.font_id.family == crate::theme::mono_italic_family();
            assert_eq!(italic, piece.starts_with("--"), "{piece:?}");
        }
    }

    #[test]
    fn keywords_ignore_case() {
        let kw = Keywords::new(["merge"]);
        assert!(kw.contains("MERGE"));
        assert!(kw.contains("select"));
        assert!(!kw.contains("customer"));
    }
}
