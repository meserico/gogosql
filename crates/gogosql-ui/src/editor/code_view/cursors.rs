//! The carets of the editor: one or more selections (char offsets into the buffer), kept sorted
//! and without overlaps, one of them the primary (the one the view follows and the find bar, the
//! completion popup and the status bar read).

/// A selection: where it was started (`anchor`) and where the caret is (`head`). Empty when both
/// are the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head }
    }

    pub fn caret(at: usize) -> Self {
        Self::new(at, at)
    }

    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }

    pub fn end(&self) -> usize {
        self.anchor.max(self.head)
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// The same selection with both ends no further than `len`.
    pub fn clamped(&self, len: usize) -> Self {
        Self::new(self.anchor.min(len), self.head.min(len))
    }
}

/// Every caret, sorted by position, never overlapping; never empty.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Cursors {
    list: Vec<Selection>,
    primary: usize,
}

impl Default for Cursors {
    fn default() -> Self {
        Self::single(Selection::caret(0))
    }
}

impl Cursors {
    pub fn single(selection: Selection) -> Self {
        Self {
            list: vec![selection],
            primary: 0,
        }
    }

    /// Builds the set from a list (any order, overlaps allowed); `primary` indexes the list.
    pub fn from_list(list: Vec<Selection>, primary: usize) -> Self {
        if list.is_empty() {
            return Self::default();
        }
        let primary = primary.min(list.len() - 1);
        let mut cursors = Self { list, primary };
        cursors.normalize();
        cursors
    }

    pub fn all(&self) -> &[Selection] {
        &self.list
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Never true: there is always a caret (for `len`'s sake).
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn is_multi(&self) -> bool {
        self.list.len() > 1
    }

    pub fn primary(&self) -> Selection {
        self.list[self.primary]
    }

    pub fn primary_index(&self) -> usize {
        self.primary
    }

    /// Adds a selection, which becomes the primary.
    pub fn push(&mut self, selection: Selection) {
        self.list.push(selection);
        self.primary = self.list.len() - 1;
        self.normalize();
    }

    /// Keeps only the primary.
    pub fn collapse_to_primary(&mut self) {
        *self = Self::single(self.primary());
    }

    /// Replaces every selection with what `f` makes of it.
    pub fn map(&mut self, mut f: impl FnMut(Selection) -> Selection) {
        for s in &mut self.list {
            *s = f(*s);
        }
        self.normalize();
    }

    /// Keeps every selection inside a buffer of `len` chars.
    pub fn clamp(&mut self, len: usize) {
        self.map(|s| s.clamped(len));
    }

    /// Sorts the selections and merges those that overlap (or carets on the same spot); the
    /// primary is the one the old primary ended up in.
    fn normalize(&mut self) {
        let primary = self.list[self.primary];
        let mut indexed: Vec<(Selection, bool)> = self
            .list
            .iter()
            .enumerate()
            .map(|(i, s)| (*s, i == self.primary))
            .collect();
        indexed.sort_by_key(|(s, _)| (s.start(), s.end()));
        let mut out: Vec<(Selection, bool)> = Vec::with_capacity(indexed.len());
        for (s, is_primary) in indexed {
            if let Some((last, last_primary)) = out.last_mut() {
                let overlaps = s.start() < last.end()
                    || (s.start() == last.end() && (s.is_empty() || last.is_empty()));
                if overlaps {
                    let start = last.start().min(s.start());
                    let end = last.end().max(s.end());
                    // The merged selection keeps the direction of the one the caret was in.
                    let forward = if is_primary {
                        s.head >= s.anchor
                    } else {
                        last.head >= last.anchor
                    };
                    *last = if forward {
                        Selection::new(start, end)
                    } else {
                        Selection::new(end, start)
                    };
                    *last_primary |= is_primary;
                    continue;
                }
            }
            out.push((s, is_primary));
        }
        self.primary = out.iter().position(|(_, p)| *p).unwrap_or(0);
        self.list = out.into_iter().map(|(s, _)| s).collect();
        if self.list.is_empty() {
            self.list.push(primary);
            self.primary = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_selections_merge_and_keep_the_primary() {
        let mut c = Cursors::single(Selection::new(0, 4));
        c.push(Selection::new(2, 6));
        assert_eq!(c.all(), &[Selection::new(0, 6)]);
        assert_eq!(c.primary_index(), 0);

        let mut c = Cursors::single(Selection::caret(5));
        c.push(Selection::caret(1));
        c.push(Selection::caret(5));
        assert_eq!(c.all(), &[Selection::caret(1), Selection::caret(5)]);
        assert_eq!(c.primary(), Selection::caret(5));
    }

    #[test]
    fn touching_selections_stay_apart_and_collapse_keeps_the_primary() {
        let mut c = Cursors::from_list(vec![Selection::new(3, 5), Selection::new(0, 3)], 0);
        assert_eq!(c.len(), 2);
        assert_eq!(c.primary(), Selection::new(3, 5));
        c.collapse_to_primary();
        assert_eq!(c.all(), &[Selection::new(3, 5)]);
        c.clamp(4);
        assert_eq!(c.primary(), Selection::new(3, 4));
    }
}
