//! Undo and redo. Each step keeps only the changed part of the text (the span between the common
//! prefix and suffix of the text before and after), with the carets before and after, so a long
//! script costs memory only for what was edited. Typing in one place within a second merges into
//! one step.

use super::cursors::Cursors;

/// The span an edit changed: `removed` (chars from `at`) was replaced by `inserted`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff {
    pub at: usize,
    pub removed: String,
    pub inserted: String,
}

/// The smallest span that turns `old` into `new`; `None` when they are the same.
pub fn diff(old: &str, new: &str) -> Option<Diff> {
    if old == new {
        return None;
    }
    let prefix_bytes: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let (old_rest, new_rest) = (&old[prefix_bytes..], &new[prefix_bytes..]);
    let suffix_bytes: usize = old_rest
        .chars()
        .rev()
        .zip(new_rest.chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum::<usize>()
        .min(old_rest.len())
        .min(new_rest.len());
    Some(Diff {
        at: old[..prefix_bytes].chars().count(),
        removed: old_rest[..old_rest.len() - suffix_bytes].to_string(),
        inserted: new_rest[..new_rest.len() - suffix_bytes].to_string(),
    })
}

#[derive(Debug, Clone)]
struct Step {
    diff: Diff,
    before: Cursors,
    after: Cursors,
    time: f64,
    typing: bool,
}

/// The undo and redo stacks of one buffer.
#[derive(Debug, Clone, Default)]
pub struct History {
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// The text both stacks hold (removed plus inserted), kept under [`MAX_BYTES`].
    bytes: usize,
}

const LIMIT: usize = 500;
/// The most text the stacks keep: a format or a Replace all over a large script stores about
/// the whole buffer twice per step, so the oldest steps go first past this.
const MAX_BYTES: usize = 64 * 1024 * 1024;

impl Step {
    fn bytes(&self) -> usize {
        self.diff.removed.len() + self.diff.inserted.len()
    }
}
const MERGE_SECONDS: f64 = 1.0;

impl History {
    /// Records the change from `old` to `new`. `typing` marks a plain character typed at one
    /// caret: it merges with the typing right before it. Returns the diff, if any.
    pub fn record(
        &mut self,
        old: &str,
        new: &str,
        before: Cursors,
        after: Cursors,
        typing: bool,
        time: f64,
    ) -> Option<Diff> {
        let diff = diff(old, new)?;
        self.bytes -= self.redo.drain(..).map(|s| s.bytes()).sum::<usize>();
        if typing
            && diff.removed.is_empty()
            && let Some(last) = self.undo.last_mut()
            && last.typing
            && time - last.time < MERGE_SECONDS
            && last.diff.at + last.diff.inserted.chars().count() == diff.at
            && !diff.inserted.contains(char::is_whitespace)
        {
            last.diff.inserted.push_str(&diff.inserted);
            self.bytes += diff.inserted.len();
            last.after = after;
            last.time = time;
            return Some(diff);
        }
        let step = Step {
            diff: diff.clone(),
            before,
            after,
            time,
            typing,
        };
        self.bytes += step.bytes();
        self.undo.push(step);
        // Past the step count or the size, the oldest steps go (the newest always stays).
        let mut drop = 0;
        while self.undo.len() - drop > 1
            && (self.undo.len() - drop > LIMIT || self.bytes > MAX_BYTES)
        {
            self.bytes -= self.undo[drop].bytes();
            drop += 1;
        }
        self.undo.drain(..drop);
        Some(diff)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Undoes the last step on `text`; returns the carets to restore and the diff applied.
    pub fn undo(&mut self, text: &mut String) -> Option<(Cursors, Diff)> {
        let step = self.undo.pop()?;
        let applied = Diff {
            at: step.diff.at,
            removed: step.diff.inserted.clone(),
            inserted: step.diff.removed.clone(),
        };
        apply(text, &applied);
        let cursors = step.before.clone();
        self.redo.push(step);
        Some((cursors, applied))
    }

    /// Redoes the last undone step on `text`; returns the carets to restore and the diff applied.
    pub fn redo(&mut self, text: &mut String) -> Option<(Cursors, Diff)> {
        let step = self.redo.pop()?;
        apply(text, &step.diff);
        let cursors = step.after.clone();
        let applied = step.diff.clone();
        let mut step = step;
        // A redone step never merges with what is typed next.
        step.typing = false;
        self.undo.push(step);
        Some((cursors, applied))
    }
}

fn apply(text: &mut String, diff: &Diff) {
    let start = crate::editor::text_ops::byte_of_char(text, diff.at);
    let end = start + diff.removed.len();
    text.replace_range(start..end.min(text.len()), &diff.inserted);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::code_view::cursors::Selection;

    fn at(p: usize) -> Cursors {
        Cursors::single(Selection::caret(p))
    }

    #[test]
    fn diff_keeps_only_the_changed_span() {
        let d = diff("select a from t", "select b, c from t").unwrap();
        assert_eq!(
            (d.at, d.removed.as_str(), d.inserted.as_str()),
            (7, "a", "b, c")
        );
        let d = diff("aaa", "aaaa").unwrap();
        assert_eq!(
            (d.at, d.removed.as_str(), d.inserted.as_str()),
            (3, "", "a")
        );
        let d = diff("è€x", "è€").unwrap();
        assert_eq!((d.at, d.removed.as_str()), (2, "x"));
        assert!(diff("x", "x").is_none());
    }

    #[test]
    fn typing_merges_and_undo_redo_restore_text_and_carets() {
        let mut h = History::default();
        let mut text = String::from("ab");
        h.record("", "a", at(0), at(1), true, 0.0);
        h.record("a", "ab", at(1), at(2), true, 0.2);
        // A word break starts a new step.
        h.record("ab", "ab ", at(2), at(3), true, 0.3);
        text.push(' ');
        let (c, _) = h.undo(&mut text).unwrap();
        assert_eq!((text.as_str(), c.primary().head), ("ab", 2));
        let (c, _) = h.undo(&mut text).unwrap();
        assert_eq!((text.as_str(), c.primary().head), ("", 0));
        assert!(h.undo(&mut text).is_none());
        let (c, _) = h.redo(&mut text).unwrap();
        assert_eq!((text.as_str(), c.primary().head), ("ab", 2));
        // A new edit clears what could be redone.
        h.record("ab", "abc", at(2), at(3), false, 5.0);
        assert!(!h.can_redo());
    }

    #[test]
    fn the_stacks_are_bounded_by_size() {
        let mut h = History::default();
        let big = "x".repeat(MAX_BYTES / 4);
        let mut text = String::new();
        for i in 0..8 {
            let new = if i % 2 == 0 {
                big.clone()
            } else {
                String::new()
            };
            h.record(&text, &new, at(0), at(0), false, i as f64 * 10.0);
            text = new;
        }
        assert!(h.bytes <= MAX_BYTES, "{}", h.bytes);
        assert!(h.undo.len() < 8);
        let expected: usize = h.undo.iter().map(Step::bytes).sum();
        assert_eq!(h.bytes, expected);
    }

    #[test]
    fn slow_typing_is_separate_steps() {
        let mut h = History::default();
        h.record("", "a", at(0), at(1), true, 0.0);
        h.record("a", "ab", at(1), at(2), true, 3.0);
        let mut text = String::from("ab");
        h.undo(&mut text);
        assert_eq!(text, "a");
    }
}
