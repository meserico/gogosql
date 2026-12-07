//! Code folding: the regions a script can fold (from the SQL tokenizer, so a `BEGIN` inside a
//! string or a comment never counts), which ones are folded, and how buffer offsets map to the
//! text shown once the folded parts are replaced by a placeholder.
//!
//! Foldable: `BEGIN … END` and `CASE … END` blocks, brackets spanning lines, block comments
//! spanning lines and `-- region` / `-- endregion` markers. A fold hides from the end of its
//! first line to the start of its closing token (`BEGIN … END;`), so the closing line stays
//! readable; a region hides its `-- endregion` line too.

use gogosql_abstractions::SplitterOptions;
use gogosql_sql::tokenizer::{TokenKind, tokenize};
use std::collections::BTreeSet;

/// What is shown in place of a folded part.
pub const PLACEHOLDER: &str = " … ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldKind {
    Block,
    Brackets,
    Comment,
    Region,
}

/// A foldable part of the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldRegion {
    /// Zero-based lines of the opening and the closing token.
    pub start_line: usize,
    pub end_line: usize,
    /// The chars hidden when folded: from the end of the first line to the closing token.
    pub hide_from: usize,
    pub hide_to: usize,
    pub kind: FoldKind,
}

/// Every foldable region of `text`, one per starting line (the largest), sorted by line.
/// A buffer past [`HIGHLIGHT_LIMIT`](crate::editor::highlight::HIGHLIGHT_LIMIT) has no
/// regions, as it has no colours: tokenizing megabytes on every keystroke would make typing lag.
pub fn fold_regions(text: &str, options: Option<&SplitterOptions>) -> Vec<FoldRegion> {
    if text.len() > crate::editor::highlight::HIGHLIGHT_LIMIT {
        return Vec::new();
    }
    // A region needs the char offset of the end of its first line.
    let line_ends: Vec<usize> = text
        .chars()
        .enumerate()
        .filter(|(_, c)| *c == '\n')
        .map(|(i, _)| i)
        .collect();
    let total = text.chars().count();
    let line_end = |line: usize| line_ends.get(line).copied().unwrap_or(total);

    let tokens = tokenize(text, options);
    // (char offset, line) of every token start.
    let mut positions = Vec::with_capacity(tokens.len());
    let (mut chars, mut line) = (0usize, 0usize);
    for token in &tokens {
        positions.push((chars, line));
        chars += token.text.chars().count();
        line += token.text.matches('\n').count();
    }
    let next_word = |from: usize| -> Option<&str> {
        tokens[from + 1..]
            .iter()
            .find(|t| t.is_significant())
            .map(|t| t.text)
    };
    let is_any = |word: Option<&str>, list: &[&str]| {
        word.is_some_and(|w| list.iter().any(|l| w.eq_ignore_ascii_case(l)))
    };

    let mut regions = Vec::new();
    let mut push = |kind, open: (usize, usize), close_line: usize, hide_to: usize| {
        let hide_from = line_end(open.1);
        if close_line > open.1 && hide_to > hide_from {
            regions.push(FoldRegion {
                start_line: open.1,
                end_line: close_line,
                hide_from,
                hide_to,
                kind,
            });
        }
    };
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    let mut brackets: Vec<(usize, usize)> = Vec::new();
    let mut marked: Vec<(usize, usize)> = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        let (at, line) = positions[i];
        match token.kind {
            TokenKind::Word => match token.text {
                w if w.eq_ignore_ascii_case("BEGIN") => {
                    // `BEGIN;` and `BEGIN TRANSACTION` start a transaction, not a block.
                    let after = next_word(i);
                    let transaction = after.is_none()
                        || is_any(
                            after,
                            &[
                                ";",
                                "TRANSACTION",
                                "TRAN",
                                "WORK",
                                "ISOLATION",
                                "DEFERRED",
                                "IMMEDIATE",
                                "EXCLUSIVE",
                                "DISTRIBUTED",
                            ],
                        );
                    if !transaction {
                        blocks.push((at, line));
                    }
                }
                w if w.eq_ignore_ascii_case("CASE") => {
                    // `END CASE` closes a CASE statement: that CASE is not an opener.
                    let closing = tokens[..i]
                        .iter()
                        .rev()
                        .find(|t| t.is_significant())
                        .is_some_and(|t| t.text.eq_ignore_ascii_case("END"));
                    if !closing {
                        blocks.push((at, line));
                    }
                }
                w if w.eq_ignore_ascii_case("END") => {
                    // `END IF`, `END LOOP`… close blocks this does not track.
                    let other = is_any(next_word(i), &["IF", "LOOP", "WHILE", "REPEAT", "FOR"]);
                    if !other && let Some(open) = blocks.pop() {
                        push(FoldKind::Block, open, line, at);
                    }
                }
                _ => {}
            },
            TokenKind::Punctuation => match token.text {
                "(" => brackets.push((at, line)),
                ")" => {
                    if let Some(open) = brackets.pop() {
                        push(FoldKind::Brackets, open, line, at);
                    }
                }
                _ => {}
            },
            TokenKind::Comment => {
                let body = token.text.trim_start_matches(['-', '#']).trim();
                let lower = body.to_ascii_lowercase();
                let lower = lower.trim_start_matches('#');
                if token.text.starts_with("/*") {
                    let end_line = line + token.text.matches('\n').count();
                    push(
                        FoldKind::Comment,
                        (at, line),
                        end_line,
                        at + token.text.chars().count(),
                    );
                } else if lower.starts_with("endregion") {
                    if let Some(open) = marked.pop() {
                        push(FoldKind::Region, open, line, line_end(line));
                    }
                } else if lower.starts_with("region") {
                    marked.push((at, line));
                }
            }
            _ => {}
        }
    }
    regions.sort_by_key(|r| (r.start_line, std::cmp::Reverse(r.hide_to)));
    regions.dedup_by_key(|r| r.start_line);
    regions
}

/// The folding of one buffer: its regions and the lines whose region is folded.
#[derive(Debug, Clone, Default)]
pub struct Folding {
    regions: Vec<FoldRegion>,
    folded: BTreeSet<usize>,
    /// The hidden ranges, recomputed whenever the regions or the folds change (never per
    /// frame) and shared with the display map without copying.
    hidden: Hidden,
}

/// Hidden char ranges, outermost folds only, sorted.
pub type Hidden = std::sync::Arc<[(usize, usize)]>;

impl Folding {
    /// Reads the regions of the (changed) text; folds whose region is gone are dropped.
    pub fn update(&mut self, text: &str, options: Option<&SplitterOptions>) {
        self.regions = fold_regions(text, options);
        let starts: BTreeSet<usize> = self.regions.iter().map(|r| r.start_line).collect();
        self.folded.retain(|l| starts.contains(l));
        self.refresh();
    }

    pub fn regions(&self) -> &[FoldRegion] {
        &self.regions
    }

    pub fn region_at(&self, line: usize) -> Option<&FoldRegion> {
        self.regions
            .binary_search_by_key(&line, |r| r.start_line)
            .ok()
            .map(|i| &self.regions[i])
    }

    pub fn is_folded(&self, line: usize) -> bool {
        self.folded.contains(&line)
    }

    pub fn any_folded(&self) -> bool {
        !self.folded.is_empty()
    }

    pub fn toggle(&mut self, line: usize) {
        if !self.folded.remove(&line) && self.region_at(line).is_some() {
            self.folded.insert(line);
        }
        self.refresh();
    }

    /// Folds the innermost unfolded region holding `line`. Returns whether anything folded.
    pub fn fold_at(&mut self, line: usize) -> bool {
        let inner = self
            .regions
            .iter()
            .filter(|r| r.start_line <= line && line <= r.end_line)
            .filter(|r| !self.folded.contains(&r.start_line))
            .max_by_key(|r| r.start_line)
            .map(|r| r.start_line);
        let changed = inner.is_some_and(|l| self.folded.insert(l));
        if changed {
            self.refresh();
        }
        changed
    }

    /// Unfolds the region starting on `line`, or else the innermost folded one holding it.
    pub fn unfold_at(&mut self, line: usize) -> bool {
        if self.folded.remove(&line) {
            self.refresh();
            return true;
        }
        let inner = self
            .regions
            .iter()
            .filter(|r| r.start_line <= line && line <= r.end_line)
            .filter(|r| self.folded.contains(&r.start_line))
            .max_by_key(|r| r.start_line)
            .map(|r| r.start_line);
        let changed = inner.is_some_and(|l| self.folded.remove(&l));
        if changed {
            self.refresh();
        }
        changed
    }

    pub fn fold_all(&mut self) {
        self.folded = self.regions.iter().map(|r| r.start_line).collect();
        self.refresh();
    }

    pub fn unfold_all(&mut self) {
        self.folded.clear();
        self.refresh();
    }

    /// The hidden char ranges, outermost folds only, sorted (shared, not copied).
    pub fn hidden(&self) -> &Hidden {
        &self.hidden
    }

    fn refresh(&mut self) {
        let mut out: Vec<(usize, usize)> = Vec::new();
        for r in &self.regions {
            if !self.folded.contains(&r.start_line) {
                continue;
            }
            if out.last().is_some_and(|(_, to)| r.hide_from < *to) {
                continue;
            }
            out.push((r.hide_from, r.hide_to));
        }
        if *out != *self.hidden {
            self.hidden = out.into();
        }
    }

    /// Unfolds whatever hides `pos` (a caret or a find match must be seen). Returns whether
    /// anything unfolded.
    pub fn reveal(&mut self, pos: usize) -> bool {
        let hiding: Vec<usize> = self
            .regions
            .iter()
            .filter(|r| self.folded.contains(&r.start_line))
            .filter(|r| r.hide_from < pos && pos < r.hide_to)
            .map(|r| r.start_line)
            .collect();
        for l in &hiding {
            self.folded.remove(l);
        }
        if !hiding.is_empty() {
            self.refresh();
        }
        !hiding.is_empty()
    }

    /// Follows an edit (chars `removed` at `at` replaced by `inserted`, before [`Self::update`]
    /// reads the new text): a fold the edit touches opens; folds after it move with their lines.
    pub fn on_edit(&mut self, at: usize, removed: &str, inserted: &str) {
        if self.folded.is_empty() {
            return;
        }
        let end = at + removed.chars().count();
        let delta =
            inserted.matches('\n').count() as isize - removed.matches('\n').count() as isize;
        let mut kept = BTreeSet::new();
        for r in &self.regions {
            if !self.folded.contains(&r.start_line) {
                continue;
            }
            let (from, to) = (r.hide_from, r.hide_to);
            let touches = if end > at {
                at < to && end > from
            } else {
                at > from && at < to
            };
            if touches {
                continue;
            }
            if end <= from {
                kept.insert((r.start_line as isize + delta).max(0) as usize);
            } else {
                kept.insert(r.start_line);
            }
        }
        self.folded = kept;
        self.refresh();
    }
}

/// How buffer offsets map to the shown text once the hidden ranges are replaced by
/// [`PLACEHOLDER`] (all in chars).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayMap {
    hidden: Hidden,
}

impl DisplayMap {
    pub fn new(hidden: Hidden) -> Self {
        Self { hidden }
    }

    pub fn hidden(&self) -> &[(usize, usize)] {
        &self.hidden
    }

    fn placeholder_len() -> usize {
        PLACEHOLDER.chars().count()
    }

    /// Where a buffer offset is shown; an offset inside a hidden range lands after its
    /// placeholder.
    pub fn to_display(&self, pos: usize) -> usize {
        let ph = Self::placeholder_len() as isize;
        let mut delta = 0isize;
        for &(from, to) in self.hidden.iter() {
            if pos <= from {
                break;
            }
            if pos < to {
                return (from as isize + delta + ph) as usize;
            }
            delta += ph - (to - from) as isize;
        }
        (pos as isize + delta).max(0) as usize
    }

    /// The buffer offset of a shown offset; inside a placeholder, the nearer end of what it hides.
    pub fn to_buffer(&self, shown: usize) -> usize {
        let ph = Self::placeholder_len();
        let mut delta = 0isize;
        for &(from, to) in self.hidden.iter() {
            let shown_from = (from as isize - delta) as usize;
            if shown <= shown_from {
                break;
            }
            if shown < shown_from + ph {
                return if shown - shown_from <= ph / 2 {
                    from
                } else {
                    to
                };
            }
            delta += (to - from) as isize - ph as isize;
        }
        (shown as isize + delta).max(0) as usize
    }

    /// Whether a buffer offset is inside a hidden range.
    pub fn is_hidden(&self, pos: usize) -> bool {
        self.hidden.iter().any(|(f, t)| *f < pos && pos < *t)
    }

    /// The shown text: `text` with every hidden range replaced by the placeholder.
    pub fn display_text(&self, text: &str) -> String {
        if self.hidden.is_empty() {
            return text.to_string();
        }
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for &(from, to) in self.hidden.iter() {
            out.extend(&chars[at.min(chars.len())..from.min(chars.len())]);
            out.push_str(PLACEHOLDER);
            at = to;
        }
        out.extend(&chars[at.min(chars.len())..]);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines_of(regions: &[FoldRegion]) -> Vec<(usize, usize, FoldKind)> {
        regions
            .iter()
            .map(|r| (r.start_line, r.end_line, r.kind))
            .collect()
    }

    /// Past the colouring limit nothing is tokenized, so typing in a huge dump stays fast.
    #[test]
    fn huge_buffers_have_no_regions() {
        let block = "BEGIN\n  SELECT 1;\nEND;\n";
        assert!(!fold_regions(block, None).is_empty());
        let big = block.repeat(crate::editor::highlight::HIGHLIGHT_LIMIT / block.len() + 1);
        assert!(fold_regions(&big, None).is_empty());
    }

    #[test]
    fn keywords_match_in_any_case() {
        let regions = fold_regions("begin\n select 1;\nend;\nbegin transaction;\n", None);
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].kind, FoldKind::Block);
    }

    #[test]
    fn finds_blocks_brackets_comments_and_regions() {
        let text = "-- region setup\nCREATE PROCEDURE p AS\nBEGIN\n  SELECT CASE\n    WHEN 1 THEN 'end'\n  END,\n  f(a,\n    b)\nEND;\n-- endregion\n/* one\n two */\nSELECT 1";
        let r = fold_regions(text, None);
        assert_eq!(
            lines_of(&r),
            vec![
                (0, 9, FoldKind::Region),
                (2, 8, FoldKind::Block),
                (3, 5, FoldKind::Block),
                (6, 7, FoldKind::Brackets),
                (10, 11, FoldKind::Comment),
            ]
        );
        // BEGIN … END hides from the end of the BEGIN line to the END token.
        let block = r[1];
        let chars: Vec<char> = text.chars().collect();
        assert_eq!(chars[block.hide_from], '\n');
        assert_eq!(
            chars[block.hide_to..block.hide_to + 3]
                .iter()
                .collect::<String>(),
            "END"
        );
    }

    #[test]
    fn transactions_strings_and_single_lines_do_not_fold() {
        let text =
            "BEGIN;\nUPDATE t SET a = 'BEGIN';\nCOMMIT;\nSELECT f(1, 2);\nBEGIN TRANSACTION\nEND";
        assert!(fold_regions(text, None).is_empty());
        let plpgsql = "BEGIN\n  IF x THEN\n    y;\n  END IF;\nEND";
        assert_eq!(
            lines_of(&fold_regions(plpgsql, None)),
            vec![(0, 4, FoldKind::Block)]
        );
    }

    #[test]
    fn folding_maps_offsets_both_ways() {
        let text = "BEGIN\n  x;\nEND;\nok";
        let mut f = Folding::default();
        f.update(text, None);
        assert!(f.fold_at(1));
        let map = DisplayMap::new(f.hidden().clone());
        assert_eq!(map.display_text(text), "BEGIN … END;\nok");
        // "END" starts at 11 in the buffer and at 8 on screen.
        assert_eq!(map.to_display(11), 8);
        assert_eq!(map.to_buffer(8), 11);
        assert_eq!(map.to_display(3), 3);
        assert_eq!(map.to_display(16), 13);
        assert_eq!(map.to_buffer(13), 16);
        assert!(map.is_hidden(7));
        assert!(!map.is_hidden(5));
        // Inside the placeholder: the nearer end.
        assert_eq!(map.to_buffer(6), 5);
        assert_eq!(map.to_buffer(7), 11);
    }

    #[test]
    fn edits_inside_open_the_fold_and_edits_before_move_it() {
        let text = "x\nBEGIN\n  y;\nEND";
        let mut f = Folding::default();
        f.update(text, None);
        f.toggle(1);
        assert!(f.is_folded(1));
        // A line added before the block moves the fold down.
        f.on_edit(0, "", "\n");
        f.update("\nx\nBEGIN\n  y;\nEND", None);
        assert!(f.is_folded(2));
        // Typing inside the hidden part opens it.
        f.on_edit(12, "", "z");
        assert!(!f.any_folded());

        let mut f = Folding::default();
        f.update(text, None);
        f.fold_all();
        // Typing at the end of the BEGIN line (before the placeholder) keeps it folded.
        f.on_edit(7, "", " ");
        assert!(f.is_folded(1));
        // Deleting the whole block opens it (and the region goes).
        f.on_edit(2, "BEGIN\n  y;\nEND", "");
        assert!(!f.any_folded());
    }

    #[test]
    fn reveal_and_nested_folds() {
        let text = "BEGIN\n  CASE\n    WHEN 1\n  END;\nEND";
        let mut f = Folding::default();
        f.update(text, None);
        f.fold_all();
        assert_eq!(f.hidden().len(), 1);
        assert!(f.reveal(10));
        assert!(!f.is_folded(0));
        assert!(f.unfold_at(2));
        assert!(!f.any_folded());
    }
}
