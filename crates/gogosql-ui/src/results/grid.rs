//! The result grid: a
//! virtualised table with row numbers, NULL styling, right-aligned numbers, a client-side search
//! and sort, resizable columns, cell selection and "copy as", a value viewer, and inline editing
//! when — and only when — the engine said which table the rows came from.
//!
//! Edits are kept beside the rows, never written into them: the rows stay exactly what the
//! engine returned until the changes are applied, so a revert is free and the writer always
//! finds each row by its original values.

use super::aggregates::{CellJob, Cells};
use super::copy::{self, CopyFormat};
use crate::commands::AppCommand;
use crate::gestures;
use crate::i18n::{format_elapsed, t, tf};
use crate::icons;
use crate::state::AppState;
use crate::theme::Palette;
use crate::widgets::{self, AccentButton, IconButton};
use egui::{
    Align, Align2, CornerRadius, FontId, Id, Key, Layout, RichText, Sense, Stroke, StrokeKind, Ui,
    Vec2,
};
use egui_extras::{Column, TableBuilder};
use gogosql_abstractions::{
    ResultColumn, ResultSet, RowChange, RowChangeKind, RowStore, Value, ValueKind,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// What the grid asks of the document that holds it.
#[derive(Debug, Clone, PartialEq)]
pub enum GridEvent {
    /// Show the statements the pending changes would run.
    Preview(Vec<RowChange>),
    /// Write the pending changes.
    Apply(Vec<RowChange>),
    /// Export these rows (the export wizard, phase 2).
    Export,
    /// Read the statement again with more rows (0: all of them).
    LoadMore(usize),
    /// Write a `-- chart:` comment for the chart shown above the statement.
    SaveChart(String),
    /// Open a SQL editor with this text.
    OpenSql(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Selection {
    pub(crate) anchor: (usize, usize),
    pub(crate) cursor: (usize, usize),
    /// Whole rows were selected from the row numbers.
    pub(crate) rows: bool,
}

impl Selection {
    pub(crate) fn rows_range(&self) -> (usize, usize) {
        (
            self.anchor.0.min(self.cursor.0),
            self.anchor.0.max(self.cursor.0),
        )
    }
    pub(crate) fn cols_range(&self, columns: usize) -> (usize, usize) {
        if self.rows {
            (0, columns.saturating_sub(1))
        } else {
            (
                self.anchor.1.min(self.cursor.1),
                self.anchor.1.max(self.cursor.1),
            )
        }
    }
    pub(crate) fn contains(&self, view_row: usize, col: usize, columns: usize) -> bool {
        let (r0, r1) = self.rows_range();
        let (c0, c1) = self.cols_range(columns);
        view_row >= r0 && view_row <= r1 && col >= c0 && col <= c1
    }
}

/// The first row id of the rows added in the grid. Rows read from the engine are addressed by
/// their position (`0..originals`), new rows by `NEW_ROW_BASE + i`: reading more rows ("Load
/// more") never moves a new row's id, so its edits, its delete mark, its undo history and an open
/// editor keep pointing at it. Every map keyed by row (`changes`, `deleted`, mementos, `view`,
/// `editing`) uses these ids.
pub(crate) const NEW_ROW_BASE: usize = usize::MAX / 2;

/// Views up to this many rows are sorted in the frame; larger ones on a background thread.
pub const SORT_INLINE_ROWS: usize = 50_000;

/// Orders `view` (row ids) by column `col` of `cells`: the one sort of the grid, run in the frame
/// or in the background. Each row's key is computed once (text lowercased once, not per
/// comparison).
fn sort_view(view: &mut [usize], cells: &impl Cells, col: usize, ascending: bool) {
    if ascending {
        view.sort_by_cached_key(|r| sort_key(cells.cell(*r, col)));
    } else {
        view.sort_by_cached_key(|r| std::cmp::Reverse(sort_key(cells.cell(*r, col))));
    }
}

/// Whether a row id names a row added in the grid (not one read from the engine).
pub(crate) fn is_new_row(row: usize) -> bool {
    row >= NEW_ROW_BASE
}

/// One result set in a grid, with its pending edits.
pub struct ResultGrid {
    pub(crate) id: Id,
    pub result: ResultSet,
    /// The result's columns, shared with the table's drawing code (refreshed with the result).
    pub(crate) columns: Arc<Vec<ResultColumn>>,
    /// Each column's engine type name lowercased for its header, made with `columns`.
    pub(crate) type_labels: Arc<Vec<String>>,
    /// How many rows were added in the grid: their cells live in `changes` only (a new row's
    /// untouched cell is NULL), so nothing else is stored for them.
    pub(crate) new_rows: usize,
    pub(crate) changes: HashMap<usize, BTreeMap<usize, Value>>,
    pub(crate) deleted: HashSet<usize>,
    pub(crate) view: Vec<usize>,
    pub(crate) view_dirty: bool,
    pub filter: String,
    pub(crate) applied_filter: String,
    /// When the search text last changed by typing: the view follows it after a short pause.
    pub(crate) filter_edited: Option<std::time::Instant>,
    /// Per original row, its non-NULL cells formatted and lowercased (built on first search).
    pub(crate) search_text: Vec<Option<String>>,
    pub(crate) sort: Option<(usize, bool)>,
    /// A sort of more than [`SORT_INLINE_ROWS`] rows running in the background; the view shown
    /// meanwhile stays the last one built. Replacing or dropping it cancels it.
    pub(crate) sort_job: Option<CellJob<Vec<usize>>>,
    /// The `rows_generation` the view was built for: an older view names rows that are gone,
    /// so it is never kept while a sort runs.
    pub(crate) view_rows_generation: u64,
    /// A large copy being formatted in the background; its text lands on the clipboard.
    pub(crate) copy_job: Option<CellJob<Result<String, String>>>,
    /// Repaints the window when a background sort lands (the grid's last frame's context).
    pub(crate) repaint: egui::Context,
    pub(crate) selection: Option<Selection>,
    pub(crate) editing: Option<(usize, usize, String, bool)>,
    pub(crate) widths: Vec<f32>,
    pub(crate) table_generation: u32,
    /// Bumped each time the view is rebuilt, so caches over the visible rows (the chart) know
    /// when to refresh.
    pub(crate) view_generation: u64,
    /// Bumped whenever the rows read are replaced (a new result, a page, an apply): a row id
    /// captured before then no longer names the same row.
    pub(crate) rows_generation: u64,
    /// "N changes applied", shown until the next edit.
    pub applied_text: Option<String>,
    /// The apply is running; the grid accepts no edit meanwhile (`accepts_edits`).
    pub(crate) applying: bool,
    /// The pending edits as the running Apply sent them (**Memento** (GoF)): only these are
    /// folded into the rows when it succeeds.
    pub(crate) apply_snapshot: Option<super::grid_tools::Memento>,
    /// Rows read while an Apply ran ("Load more" that had to run the statement again, a data
    /// editor page): replacing the rows then would fold the Apply's snapshot into other rows, so
    /// they wait here and land when the Apply ends. `true` keeps the pending edits by key.
    pub(crate) deferred_result: Option<(ResultSet, bool)>,
    /// Edits kept for rows of other pages (the data editor): counted in the pending total and
    /// written by the same Apply.
    pub other_pages_pending: usize,
    /// Set when the user reverted, so the owner can forget its other pages' edits too.
    pub reverted: bool,
    /// Rows hidden by paging come from elsewhere (the data editor), so the footer says so.
    pub show_export: bool,
    pub editing_allowed: bool,
    /// The connection the rows came from, for following foreign keys.
    pub session_id: Option<uuid::Uuid>,
    /// The source table's foreign keys the rows can follow, read once in the background.
    pub(crate) references: Vec<super::referenced::GridReference>,
    pub(crate) references_read:
        Option<crate::tasks::Pending<Option<gogosql_abstractions::TableDefinition>>>,
    pub(crate) references_requested: bool,
    /// The linked-record window, while it is open.
    pub(crate) referenced: Option<super::referenced::ReferencedRecord>,
    // ---- workbench additions (phase 3/4) ----
    pub(crate) tools: super::grid_tools::GridTools,
}

/// The header type labels, lowercased once per result rather than once per frame.
fn type_labels(columns: &[ResultColumn]) -> Arc<Vec<String>> {
    Arc::new(
        columns
            .iter()
            .map(|c| c.engine_type_name.to_lowercase())
            .collect(),
    )
}

impl ResultGrid {
    pub fn new(id: Id, result: ResultSet) -> Self {
        let mut grid = Self {
            id,
            columns: Arc::new(result.columns.clone()),
            type_labels: type_labels(&result.columns),
            widths: Vec::new(),
            result,
            new_rows: 0,
            changes: HashMap::new(),
            deleted: HashSet::new(),
            view: Vec::new(),
            view_dirty: true,
            filter: String::new(),
            applied_filter: String::new(),
            filter_edited: None,
            search_text: Vec::new(),
            sort: None,
            sort_job: None,
            view_rows_generation: 0,
            copy_job: None,
            repaint: egui::Context::default(),
            selection: None,
            editing: None,
            table_generation: 0,
            view_generation: 0,
            rows_generation: 0,
            applied_text: None,
            applying: false,
            apply_snapshot: None,
            deferred_result: None,
            other_pages_pending: 0,
            reverted: false,
            show_export: true,
            editing_allowed: true,
            session_id: None,
            references: Vec::new(),
            references_read: None,
            references_requested: false,
            referenced: None,
            tools: Default::default(),
        };
        grid.widths = grid.measure_widths();
        grid
    }

    /// Appends the next rows read from the result's server-side cursor ("Load more"), keeping
    /// the rows, edits and selection already there. `more` says whether the cursor has rows left;
    /// when it has none the result is complete.
    pub fn append_rows(&mut self, rows: Vec<Vec<gogosql_abstractions::Value>>, more: bool) {
        let store = Arc::make_mut(&mut self.result.rows);
        store.rows.extend(rows);
        store.is_truncated = more;
        if !more {
            store.cursor = None;
        }
        self.table_generation += 1;
        self.view_dirty = true;
    }

    /// Replaces the rows with the same statement read again with more rows ("Load more" when the
    /// result could not stay open): the pending edits are carried over by the rows' key values,
    /// and new rows always. Edits that cannot be carried (no key, or the row is gone) are said.
    pub fn reload_keeping_edits(&mut self, result: ResultSet) {
        if self.applying {
            self.deferred_result = Some((result, true));
            return;
        }
        let had_edits = self.pending_count() > 0 || self.new_rows > 0;
        let edits = self.export_pending();
        self.set_result(result);
        let lost = match edits {
            Some(edits) => {
                let (rest, missing) = self.restore_pending(&edits);
                !rest.is_empty() || missing > 0
            }
            None => had_edits,
        };
        if lost {
            self.tools.message = Some(t("Grid_EditsNotKept").to_string());
        }
    }

    /// Replaces the rows (a data editor page, a re-run); edits and selection go with the old rows.
    pub fn set_result(&mut self, result: ResultSet) {
        if self.applying {
            self.deferred_result = Some((result, false));
            return;
        }
        let same_columns = self.result.columns.len() == result.columns.len()
            && self
                .result
                .columns
                .iter()
                .zip(&result.columns)
                .all(|(a, b)| a.name == b.name);
        self.tools.on_new_result(same_columns);
        self.columns = Arc::new(result.columns.clone());
        self.type_labels = type_labels(&result.columns);
        self.result = result;
        self.rows_generation = self.rows_generation.wrapping_add(1);
        self.search_text.clear();
        self.revert();
        self.selection = None;
        self.widths = self.measure_widths();
        self.table_generation += 1;
        self.view_dirty = true;
        // New rows may come from another statement: their keys are read again.
        self.references.clear();
        self.references_requested = false;
    }

    pub fn is_editable(&self) -> bool {
        self.editing_allowed && self.result.identity.is_editable()
    }

    /// Whether a cell may be opened in the editor: the grid is editable and not applying, the
    /// column is writable and the row is not marked deleted (an edit there would be lost, the
    /// delete wins). The one rule for every way into the editor: keys, double-click and menus.
    pub(crate) fn can_edit_cell(&self, row: usize, c: usize) -> bool {
        self.accepts_edits()
            && self.result.identity.writable_ordinals.contains(&c)
            && !self.deleted.contains(&row)
    }

    /// Whether the grid may take an edit now: it is editable and no Apply is running. The one
    /// owner of that rule; every edit goes through `begin_edit`, which asks it.
    pub(crate) fn accepts_edits(&self) -> bool {
        self.is_editable() && !self.applying
    }

    /// Starts one user edit (one undo step): `false`, with the reason in the footer, when the
    /// grid takes no edit now. Every edit path calls it before changing anything.
    pub(crate) fn begin_edit(&mut self) -> bool {
        if !self.accepts_edits() {
            let key = if self.applying {
                "Grid_EditWhileApplying"
            } else {
                "Grid_EditReadOnly"
            };
            self.tools.message = Some(t(key).to_string());
            return false;
        }
        self.checkpoint();
        true
    }

    fn originals(&self) -> usize {
        self.result.rows.rows.len()
    }

    pub fn total_rows(&self) -> usize {
        self.originals() + self.new_rows
    }

    /// The id of the `i`-th new row.
    pub(crate) fn new_row_id(i: usize) -> usize {
        NEW_ROW_BASE + i
    }

    /// The ids of the new rows, in the order they were added.
    pub(crate) fn new_row_ids(&self) -> std::ops::Range<usize> {
        NEW_ROW_BASE..NEW_ROW_BASE + self.new_rows
    }

    /// Every row id: the rows read, then the new rows.
    pub(crate) fn row_ids(&self) -> impl Iterator<Item = usize> + use<> {
        (0..self.originals()).chain(self.new_row_ids())
    }

    /// Adds an empty new row and returns its id.
    pub(crate) fn push_new_row(&mut self) -> usize {
        self.new_rows += 1;
        Self::new_row_id(self.new_rows - 1)
    }

    /// The value shown for a row (original index or inserted) and column, edits included.
    pub fn value(&self, row: usize, col: usize) -> &Value {
        static NULL: Value = Value::Null;
        if let Some(v) = self.changes.get(&row).and_then(|c| c.get(&col)) {
            return v;
        }
        if is_new_row(row) {
            &NULL
        } else {
            self.result
                .rows
                .rows
                .get(row)
                .and_then(|r| r.get(col))
                .unwrap_or(&NULL)
        }
    }

    /// Whether a row id names a row of the grid now (a new row undone or applied does not).
    pub(crate) fn row_exists(&self, row: usize) -> bool {
        if is_new_row(row) {
            row - NEW_ROW_BASE < self.new_rows
        } else {
            row < self.originals()
        }
    }

    fn original_value(&self, row: usize, col: usize) -> Option<&Value> {
        self.result.rows.rows.get(row).and_then(|r| r.get(col))
    }

    fn is_dirty(&self, row: usize) -> bool {
        is_new_row(row)
            || self.deleted.contains(&row)
            || self.changes.get(&row).is_some_and(|c| !c.is_empty())
    }

    /// Sets a cell; setting it back to what was read drops the change.
    pub fn set_value(&mut self, row: usize, col: usize, value: Value) {
        self.applied_text = None;
        let unchanged =
            !is_new_row(row) && self.original_value(row, col).is_some_and(|o| *o == value);
        let entry = self.changes.entry(row).or_default();
        if unchanged {
            entry.remove(&col);
        } else {
            entry.insert(col, value);
        }
        if entry.is_empty() {
            self.changes.remove(&row);
        }
        self.view_dirty = true;
    }

    /// Adds an empty row at the end and starts editing its first writable cell.
    pub fn add_row(&mut self) {
        self.applied_text = None;
        let row = self.push_new_row();
        self.view_dirty = true;
        self.rebuild_view();
        if let Some(view_row) = self.view.iter().position(|r| *r == row) {
            let col = self
                .result
                .identity
                .writable_ordinals
                .first()
                .copied()
                .unwrap_or(0);
            self.selection = Some(Selection {
                anchor: (view_row, col),
                cursor: (view_row, col),
                rows: false,
            });
            self.editing = Some((row, col, String::new(), true));
        }
    }

    /// Marks the selected rows deleted, or brings them back when they all already are.
    pub fn toggle_delete_selected(&mut self) {
        let rows = self.selected_rows();
        if rows.is_empty() {
            return;
        }
        self.applied_text = None;
        let all_deleted = rows.iter().all(|r| self.deleted.contains(r));
        for row in rows {
            if all_deleted {
                self.deleted.remove(&row);
            } else {
                self.deleted.insert(row);
            }
        }
        self.view_dirty = true;
    }

    /// New rows added, filled in or not.
    pub fn inserted_count(&self) -> usize {
        self.new_rows
    }

    /// The pending edits keyed by the rows' key values (with the rows as read, for the writer's
    /// original values), for a snapshot or a page change; new rows are kept even when still
    /// empty. `None` without edits, or with edits of existing rows but no key to tell rows by
    /// (then they could not be restored safely); new rows alone need no key.
    pub fn export_pending(&self) -> Option<crate::documents::snapshot::PendingEdits> {
        use crate::documents::snapshot::{PendingEdits, PendingOriginal, PendingUpdate};
        let keys = self.result.identity.key_ordinals.clone();
        if self.pending_count() == 0 && self.new_rows == 0 {
            return None;
        }
        let existing_edited = self.deleted.iter().any(|r| !is_new_row(*r))
            || self
                .changes
                .iter()
                .any(|(r, c)| !is_new_row(*r) && !c.is_empty());
        if keys.is_empty() && existing_edited {
            return None;
        }
        let name = |c: usize| {
            self.result
                .columns
                .get(c)
                .map(|c| c.name.clone())
                .unwrap_or_default()
        };
        let key_of = |row: usize| {
            keys.iter()
                .map(|k| {
                    self.result.rows.rows[row]
                        .get(*k)
                        .cloned()
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
        };
        let mut edits = PendingEdits {
            key_columns: keys.iter().map(|k| name(*k)).collect(),
            columns: self.result.columns.iter().map(|c| c.name.clone()).collect(),
            ..Default::default()
        };
        let mut deleted: Vec<usize> = self
            .deleted
            .iter()
            .copied()
            .filter(|r| !is_new_row(*r))
            .collect();
        deleted.sort_unstable();
        for row in &deleted {
            edits.originals.push(PendingOriginal {
                key: key_of(*row),
                row: self.result.rows.rows[*row].clone(),
            });
        }
        edits.deletes = deleted.into_iter().map(key_of).collect();
        let mut updated: Vec<usize> = self
            .changes
            .keys()
            .copied()
            .filter(|r| !is_new_row(*r) && !self.deleted.contains(r))
            .collect();
        updated.sort_unstable();
        for row in updated {
            let cells: BTreeMap<String, Value> = self.changes[&row]
                .iter()
                .map(|(c, v)| (name(*c), v.clone()))
                .collect();
            if !cells.is_empty() {
                edits.originals.push(PendingOriginal {
                    key: key_of(row),
                    row: self.result.rows.rows[row].clone(),
                });
                edits.updates.push(PendingUpdate {
                    key: key_of(row),
                    cells,
                });
            }
        }
        for row in self.new_row_ids() {
            if self.deleted.contains(&row) {
                continue;
            }
            let changed = self.changes.get(&row);
            edits.inserts.push(
                changed
                    .into_iter()
                    .flatten()
                    .map(|(c, v)| (name(*c), v.clone()))
                    .collect(),
            );
        }
        if edits.originals.is_empty() {
            edits.columns.clear();
        }
        Some(edits)
    }

    /// Reapplies saved edits to the rows of this page whose key matches. Returns the edits that
    /// found no row here (they belong to another page and wait until it is read) and how many
    /// edits were dropped because a column they name no longer exists. Saved new rows are added
    /// the first time (they are never left for another page).
    pub fn restore_pending(
        &mut self,
        edits: &crate::documents::snapshot::PendingEdits,
    ) -> (crate::documents::snapshot::PendingEdits, usize) {
        use crate::documents::snapshot::PendingEdits;
        let names: Vec<String> = self.result.columns.iter().map(|c| c.name.clone()).collect();
        let column = |name: &str| names.iter().position(|c| c == name);
        let Some(keys) = edits
            .key_columns
            .iter()
            .map(|k| column(k))
            .collect::<Option<Vec<usize>>>()
        else {
            return (
                PendingEdits::default(),
                edits.updates.len() + edits.deletes.len() + edits.inserts.len(),
            );
        };
        let rows = &self.result.rows.rows;
        let matches = |row: &[Value], key: &[Value]| {
            keys.len() == key.len() && keys.iter().zip(key).all(|(k, v)| row.get(*k) == Some(v))
        };
        // The rows indexed once by their key's sort keys (equal values have equal sort keys), so
        // each saved edit is found in constant time rather than by a scan of every row. A hit is
        // confirmed with `==`; the rare values a sort key confuses (1 and 1u) fall back to a scan.
        let index: HashMap<Vec<SortKey<'_>>, usize> =
            if edits.updates.is_empty() && edits.deletes.is_empty() {
                HashMap::new()
            } else {
                let mut index = HashMap::with_capacity(rows.len());
                for (i, row) in rows.iter().enumerate() {
                    if let Some(key) = keys
                        .iter()
                        .map(|k| row.get(*k).map(sort_key))
                        .collect::<Option<Vec<_>>>()
                    {
                        index.entry(key).or_insert(i);
                    }
                }
                index
            };
        let find = |key: &[Value]| {
            let probe: Vec<SortKey<'_>> = key.iter().map(sort_key).collect();
            match index.get(&probe) {
                Some(&i) if matches(&rows[i], key) => Some(i),
                Some(_) => rows.iter().position(|row| matches(row, key)),
                None => None,
            }
        };
        let mut missing = 0;
        let mut rest = PendingEdits {
            key_columns: edits.key_columns.clone(),
            columns: edits.columns.clone(),
            originals: edits.originals.clone(),
            ..Default::default()
        };
        let mut updates = Vec::new();
        for u in &edits.updates {
            match find(&u.key) {
                Some(row) => updates.push((row, u)),
                None => rest.updates.push(u.clone()),
            }
        }
        let mut deletes = Vec::new();
        for key in &edits.deletes {
            match find(key) {
                Some(row) => deletes.push(row),
                None => rest.deletes.push(key.clone()),
            }
        }
        for (row, u) in updates {
            for (name, value) in &u.cells {
                match column(name) {
                    Some(col) => self.set_value(row, col, value.clone()),
                    None => missing += 1,
                }
            }
        }
        self.deleted.extend(deletes);
        for cells in &edits.inserts {
            let row = self.push_new_row();
            for (name, value) in cells {
                match column(name) {
                    Some(col) => {
                        self.changes
                            .entry(row)
                            .or_default()
                            .insert(col, value.clone());
                    }
                    None => missing += 1,
                }
            }
        }
        rest.prune_originals();
        self.view_dirty = true;
        (rest, missing)
    }

    /// Forgets every pending edit.
    pub fn revert(&mut self) {
        self.new_rows = 0;
        self.changes.clear();
        self.deleted.clear();
        self.editing = None;
        self.view_dirty = true;
    }

    /// The pending changes as the writer takes them (`EditableResultRow.ToChange`): a deleted
    /// new row is nothing, an insert carries only the cells the user filled in.
    pub fn pending_changes(&self) -> Vec<RowChange> {
        let originals = self.originals();
        let mut out = Vec::new();
        for row in 0..originals {
            if self.deleted.contains(&row) {
                out.push(RowChange {
                    kind: RowChangeKind::Delete,
                    original_values: Some(self.result.rows.rows[row].clone()),
                    changed_values: BTreeMap::new(),
                    original_is_complete: true,
                });
            } else if let Some(changed) = self.changes.get(&row).filter(|c| !c.is_empty()) {
                out.push(RowChange {
                    kind: RowChangeKind::Update,
                    original_values: Some(self.result.rows.rows[row].clone()),
                    changed_values: changed.clone(),
                    original_is_complete: true,
                });
            }
        }
        for row in self.new_row_ids() {
            if self.deleted.contains(&row) {
                continue;
            }
            // A row added and left empty is not written (as `mark_applied` already knew), so it
            // is not a change either.
            let Some(changed) = self.changes.get(&row).filter(|c| !c.is_empty()).cloned() else {
                continue;
            };
            out.push(RowChange {
                kind: RowChangeKind::Insert,
                original_values: None,
                changed_values: changed,
                original_is_complete: true,
            });
        }
        out
    }

    /// How many changes `pending_changes` would return, without cloning any row.
    pub fn pending_count(&self) -> usize {
        let changed = |row: &usize| self.changes.get(row).is_some_and(|c| !c.is_empty());
        let updates = self
            .changes
            .keys()
            .filter(|r| !is_new_row(**r) && !self.deleted.contains(r) && changed(r))
            .count();
        let deletes = self.deleted.iter().filter(|r| !is_new_row(**r)).count();
        let inserts = self
            .new_row_ids()
            .filter(|r| !self.deleted.contains(r) && changed(r))
            .count();
        updates + deletes + inserts
    }

    /// An Apply of `pending_changes()` starts: the grid accepts no edit until `end_apply`, and
    /// remembers exactly which edits were sent.
    pub fn begin_apply(&mut self) {
        self.applying = true;
        self.editing = None;
        self.apply_snapshot = Some(self.snapshot());
    }

    /// The Apply started by `begin_apply` ended: `Some(count)` when it was written.
    pub fn end_apply(&mut self, applied: Option<usize>) {
        self.applying = false;
        match applied {
            Some(count) => self.mark_applied(count),
            None => self.apply_snapshot = None,
        }
        // Rows read meanwhile land now, against the rows the Apply was folded into.
        match self.deferred_result.take() {
            Some((result, true)) => self.reload_keeping_edits(result),
            Some((result, false)) => self.set_result(result),
            None => {}
        }
    }

    /// The changes were written: the edits the Apply sent (its snapshot, or every pending edit
    /// when none was taken) become the rows. An edit made after the snapshot stays pending, moved
    /// onto the row's new id, and so do the targets of file reads still running.
    pub fn mark_applied(&mut self, count: usize) {
        // A snapshot of rows since replaced names other rows: what is pending now is folded.
        let generation = self.rows_generation;
        let sent = self
            .apply_snapshot
            .take()
            .filter(|m| m.rows_generation == generation)
            .unwrap_or_else(|| self.snapshot());
        let columns = self.result.columns.len();
        let mut remap: HashMap<usize, usize> = HashMap::new();
        let mut rows: Vec<Vec<Value>> = Vec::with_capacity(self.total_rows());
        for (row, values) in self.result.rows.rows.iter().enumerate() {
            if sent.deleted.contains(&row) {
                continue;
            }
            let mut values = values.clone();
            if let Some(cells) = sent.changes.get(&row) {
                for (c, v) in cells {
                    if let Some(slot) = values.get_mut(*c) {
                        *slot = v.clone();
                    }
                }
            }
            remap.insert(row, rows.len());
            rows.push(values);
        }
        for i in 0..sent.new_rows {
            let row = Self::new_row_id(i);
            if sent.deleted.contains(&row) {
                continue;
            }
            // An inserted row nobody filled in was never written.
            let Some(cells) = sent.changes.get(&row).filter(|c| !c.is_empty()) else {
                continue;
            };
            remap.insert(row, rows.len());
            rows.push(
                (0..columns)
                    .map(|c| cells.get(&c).cloned().unwrap_or(Value::Null))
                    .collect(),
            );
        }
        // What changed after the snapshot, against what was written.
        let mut later: Vec<(usize, usize, Value)> = Vec::new();
        for (row, cells) in &self.changes {
            let sent_cells = sent.changes.get(row);
            for (c, v) in cells {
                if sent_cells.and_then(|s| s.get(c)) != Some(v) {
                    later.push((*row, *c, v.clone()));
                }
            }
            if let Some(sent_cells) = sent_cells {
                for c in sent_cells.keys().filter(|c| !cells.contains_key(c)) {
                    // Set back after the snapshot: the value read is pending again.
                    let original = if is_new_row(*row) {
                        Value::Null
                    } else {
                        self.original_value(*row, *c)
                            .cloned()
                            .unwrap_or(Value::Null)
                    };
                    later.push((*row, *c, original));
                }
            }
        }
        let later_deleted: Vec<usize> = self
            .deleted
            .iter()
            .copied()
            .filter(|r| !sent.deleted.contains(r))
            .collect();
        let new_rows_now = self.new_rows;
        let truncated = self.result.rows.is_truncated;
        let cursor = self.result.rows.cursor;
        self.result.rows = Arc::new(RowStore {
            rows,
            is_truncated: truncated,
            cursor,
        });
        self.rows_generation = self.rows_generation.wrapping_add(1);
        self.search_text.clear();
        self.revert();
        self.forget_history();
        self.selection = None;
        // New rows not written (added after the snapshot, or filled in since) stay new rows,
        // in the order they were added.
        let touched: HashSet<usize> = later
            .iter()
            .map(|(r, _, _)| *r)
            .chain(later_deleted.iter().copied())
            .collect();
        for i in 0..new_rows_now {
            let row = Self::new_row_id(i);
            if !remap.contains_key(&row)
                && !sent.deleted.contains(&row)
                && (i >= sent.new_rows || touched.contains(&row))
            {
                let id = self.push_new_row();
                remap.insert(row, id);
            }
        }
        for (row, c, value) in later {
            if let Some(id) = remap.get(&row) {
                self.set_value(*id, c, value);
            }
        }
        for row in later_deleted {
            if let Some(id) = remap.get(&row) {
                self.deleted.insert(*id);
            }
        }
        let generation = self.rows_generation;
        // A row deleted by the Apply keeps a stale target, which is refused when it lands.
        let retarget = |target: &mut super::grid_tools::CellTarget| {
            if let Some(id) = remap.get(&target.row) {
                target.row = *id;
                target.generation = generation;
            }
        };
        if let Some((_, target)) = &mut self.tools.file_load {
            retarget(target);
        }
        if let Some((_, target, _)) = &mut self.tools.file_dialog {
            retarget(target);
        }
        self.applied_text = Some(tf("Grid_Applied", &[&count]));
    }

    fn selected_rows(&self) -> Vec<usize> {
        let Some(sel) = self.selection else {
            return Vec::new();
        };
        let (r0, r1) = sel.rows_range();
        (r0..=r1)
            .filter_map(|v| self.view.get(v).copied())
            .collect()
    }

    /// Sorts the view by a column (or clears the sort). The selection holds view positions,
    /// which name other rows once re-sorted, so it goes: every way of sorting comes here.
    pub(crate) fn set_sort(&mut self, sort: Option<(usize, bool)>) {
        self.sort = sort;
        self.view_dirty = true;
        self.selection = None;
    }

    /// Recomputes which rows show, in which order.
    pub(crate) fn rebuild_view(&mut self) {
        if let Some(view) = self.sort_job.as_ref().and_then(CellJob::poll) {
            self.sort_job = None;
            self.install_view(view);
        }
        let filter_due = self.applied_filter != self.filter
            && self
                .filter_edited
                .is_none_or(|at| at.elapsed() >= FILTER_DEBOUNCE);
        if !self.view_dirty && !filter_due {
            return;
        }
        self.view_dirty = false;
        if filter_due {
            self.applied_filter = self.filter.clone();
            self.filter_edited = None;
        }
        let needle = self.applied_filter.trim().to_lowercase();
        let originals = self.originals();
        if !needle.is_empty() && self.search_text.len() != originals {
            // Rows read later ("Load more") only add entries: the cached ones stay valid.
            self.search_text.resize(originals, None);
        }
        let mut view: Vec<usize> = Vec::with_capacity(self.total_rows());
        let column_filter = self.tools.filter.compile();
        for row in self.row_ids() {
            // A row being changed always stays visible: hiding it because the edit no longer
            // matches the search would make the change look lost. Clean rows hold their original
            // values, so their cached text is always current.
            if !self.is_dirty(row) && !self.passes_filter(row, &column_filter) {
                continue;
            }
            let keep = needle.is_empty() || self.is_dirty(row) || {
                let text = self.search_text[row].get_or_insert_with(|| {
                    row_search_text(&self.result.columns, &self.result.rows.rows[row])
                });
                text.contains(&needle)
            };
            if keep {
                view.push(row);
            }
        }
        // Whatever sort was running was for an older view.
        self.sort_job = None;
        match self.sort {
            Some((col, ascending)) if view.len() > SORT_INLINE_ROWS => {
                // The last view stays until the sorted one lands, unless its rows are gone.
                if self.view_rows_generation != self.rows_generation {
                    self.install_view(view.clone());
                }
                let source = self.cell_source(view, vec![col]);
                self.sort_job = Some(CellJob::spawn(source, &self.repaint, move |s, stop| {
                    let mut view = s.view_rows.clone();
                    if !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        sort_view(&mut view, s, col, ascending);
                    }
                    view
                }));
            }
            Some((col, ascending)) => {
                sort_view(&mut view, self, col, ascending);
                self.install_view(view);
            }
            None => self.install_view(view),
        }
    }

    /// Shows `view` as the grid's rows.
    fn install_view(&mut self, view: Vec<usize>) {
        self.view = view;
        self.view_rows_generation = self.rows_generation;
        self.view_generation = self.view_generation.wrapping_add(1);
    }

    /// Whether a sort of a large view is still running in the background.
    pub fn sorting(&self) -> bool {
        self.sort_job.is_some()
    }

    /// Whether a large copy is still being formatted in the background.
    pub fn copying(&self) -> bool {
        self.copy_job.is_some()
    }

    fn measure_widths(&self) -> Vec<f32> {
        self.result
            .columns
            .iter()
            .enumerate()
            .map(|(c, column)| {
                // The name (semi-bold 12), the state glyph, and the type beside it in
                // `code_small` (6.6 px a character).
                let kind = self.type_labels.get(c).map_or(0, |t| t.chars().count());
                let header = column.name.chars().count() as f32 * 7.5
                    + 34.0
                    + if kind > 0 {
                        kind as f32 * 6.6 + 8.0
                    } else {
                        0.0
                    };
                let sample = self
                    .result
                    .rows
                    .rows
                    .iter()
                    .take(60)
                    .map(|r| {
                        r.get(c)
                            .map(|v| copy::display(v).chars().count().min(60))
                            .unwrap_or(4) as f32
                            * 7.2
                            + 16.0
                    })
                    .fold(0.0, f32::max);
                header.max(sample).clamp(60.0, 380.0)
            })
            .collect()
    }

    /// Copies the selection (bare cells for Ctrl+C, a transfer format with a header for "Copy
    /// as"). Up to [`super::aggregates::INLINE_CELLS`] cells are formatted in the frame; a larger
    /// selection in the background ([`Self::copy_job`]), so copying a million rows never stalls
    /// the window. Either way the cells are borrowed, never copied out of the rows.
    pub(crate) fn copy_selection(&mut self, ctx: &egui::Context, format: CopyFormat, header: bool) {
        let Some(sel) = self.selection else { return };
        let (r0, r1) = sel.rows_range();
        let visible = self.visible_columns();
        let (c0, c1) = sel.cols_range(visible.len());
        let ordinals: Vec<usize> = (c0..=c1.min(visible.len().saturating_sub(1)))
            .map(|d| visible[d])
            .collect();
        let rows: Vec<usize> = (r0..=r1)
            .filter_map(|v| self.view.get(v).copied())
            .collect();
        let request = super::copy::CopyRequest {
            format,
            header,
            columns: ordinals
                .iter()
                .map(|c| self.result.columns[*c].clone())
                .collect(),
            ordinals,
            table: self
                .result
                .identity
                .qualified_name
                .clone()
                .unwrap_or_default(),
        };
        if rows.len().saturating_mul(request.ordinals.len()) <= super::aggregates::INLINE_CELLS {
            self.copy_job = None;
            self.copied(ctx, request.render(self, &rows));
        } else {
            let source = self.cell_source(rows, request.ordinals.clone());
            self.copy_job = Some(CellJob::spawn(source, ctx, move |s, _| {
                request.render(s, &s.view_rows)
            }));
        }
    }

    /// A copy's outcome: the text on the clipboard, or the message why there is none.
    fn copied(&mut self, ctx: &egui::Context, outcome: Result<String, String>) {
        match outcome {
            Ok(text) => ctx.copy_text(text),
            Err(message) => self.tools.message = Some(message),
        }
    }

    /// Reads, once, which columns are foreign keys of the table the rows came from.
    fn poll_references(&mut self, state: &AppState) {
        if !self.references_requested {
            self.references_requested = true;
            if let Some(node) = super::referenced::source_node(&self.result.identity)
                && let Some(session) = self
                    .session_id
                    .and_then(|id| state.find_session(id))
                    .filter(|s| s.is_open())
            {
                let descriptor =
                    gogosql_abstractions::BackgroundTaskDescriptor::new("Metadata_Loading")
                        .category(gogosql_abstractions::BackgroundTaskCategory::Metadata)
                        .owner(session.id().to_string());
                self.references_read = Some(state.spawn(descriptor, move |_, cancel| {
                    session.table_definition_cancellable(&node, cancel)
                }));
            }
        }
        // The marks are a convenience on top of the rows: a catalogue that cannot be read leaves
        // the grid as it was, without an error over a result that is fine.
        if let Some(Ok(Some(definition))) = crate::tasks::take_finished(&mut self.references_read) {
            self.references = super::referenced::references_in(
                &definition,
                &self.result.identity,
                self.result.columns.len(),
            );
        }
    }

    pub(super) fn reference_of(&self, column: usize) -> Option<&super::referenced::GridReference> {
        self.references
            .iter()
            .find(|r| r.ordinals.contains(&column))
    }

    fn follow_reference(&mut self, state: &AppState, row: usize, column: usize) {
        let Some(reference) = self.reference_of(column) else {
            return;
        };
        let Some(session) = self
            .session_id
            .and_then(|id| state.find_session(id))
            .filter(|s| s.is_open())
        else {
            state.notify_simple(
                gogosql_abstractions::NotificationSeverity::Warning,
                "Grid_SessionGone",
                None,
                &[],
            );
            return;
        };
        let values: Vec<Value> = reference
            .ordinals
            .iter()
            .map(|&o| self.value(row, o).clone())
            .collect();
        if values.iter().any(Value::is_null) {
            self.tools.message = Some(t("Grid_ReferenceNull").to_string());
            return;
        }
        if let Some(record) =
            super::referenced::ReferencedRecord::follow(state, session, reference, values)
        {
            self.referenced = Some(record);
        }
    }

    /// Draws the grid with its toolbar and footer.
    pub fn show(&mut self, ui: &mut Ui, state: &mut AppState) -> Vec<GridEvent> {
        let mut events = Vec::new();
        self.poll(ui, state);
        self.toolbar(ui, &mut events);
        self.body(ui, state, &mut events);
        events
    }

    /// The grid with its footer only: stacked results share one toolbar ([`Self::toolbar`]).
    pub fn show_without_toolbar(&mut self, ui: &mut Ui, state: &mut AppState) -> Vec<GridEvent> {
        let mut events = Vec::new();
        self.poll(ui, state);
        self.body(ui, state, &mut events);
        events
    }

    /// The height that shows every row without scrolling, the toolbar excluded. `None` when the
    /// grid shows something that takes what it is given (a chart, a record, a side panel).
    pub fn natural_height(&mut self) -> Option<f32> {
        if self.tools.mode != super::grid_tools::GridMode::Grid
            || self.tools.side != super::grid_tools::SidePanel::None
        {
            return None;
        }
        self.rebuild_view();
        let rows = self.view.len().max(1) as f32;
        let bars = [self.tools.find.open, self.tools.show_filter_bar];
        let bars = bars.into_iter().filter(|b| *b).count() as f32;
        Some(
            FOOTER_HEIGHT
                + crate::theme::CONTROL_HEIGHT * (1.0 + 1.5 * bars)
                + rows * crate::theme::ROW_HEIGHT
                + SCROLL_ROOM,
        )
    }

    /// Takes in what the background work produced and draws the windows of the grid.
    fn poll(&mut self, ui: &mut Ui, state: &mut AppState) {
        self.repaint.clone_from(ui.ctx());
        if let Some(outcome) = self.copy_job.as_ref().and_then(CellJob::poll) {
            self.copy_job = None;
            self.copied(ui.ctx(), outcome);
        }
        self.poll_references(state);
        self.poll_tools(state);
        // A remembered key waits for the engine's dialect, which quotes the table's name; a
        // grid with no connection never writes, so it stops asking.
        if !self.tools.key_checked {
            match self.session_id.map(|id| state.find_session(id)) {
                None => self.tools.key_checked = true,
                Some(None) => {}
                Some(Some(session)) => {
                    self.tools.key_checked = true;
                    self.apply_remembered_key(session.dialect().as_ref());
                }
            }
        }
        self.choose_key_window(ui.ctx(), state);
        self.advanced_copy_window(ui.ctx());
        self.referencing_window(ui.ctx(), state);
        if self.references_read.is_some() || self.is_busy() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        if let Some(record) = &mut self.referenced
            && !record.show(ui.ctx(), self.id.with("referenced"))
        {
            self.referenced = None;
        }
    }

    /// The buttons that act on the grid, and the search of its rows.
    pub fn toolbar(&mut self, ui: &mut Ui, events: &mut Vec<GridEvent>) {
        let p = Palette::of(ui.ctx());
        self.rebuild_view();
        let editable = self.accepts_edits();
        let pending = self.pending_count() + self.other_pages_pending;

        // ---- toolbar -----------------------------------------------------------------------
        widgets::toolbar(ui, |ui| {
            if self.is_editable() {
                if ui
                    .add(IconButton::new(icons::ROW_ADD, t("Grid_AddRow")).enabled(editable))
                    .clicked()
                    && self.begin_edit()
                {
                    self.add_row();
                }
                if ui
                    .add(
                        IconButton::new(icons::ROW_DELETE, t("Grid_DeleteRow"))
                            .enabled(editable && self.selection.is_some()),
                    )
                    .clicked()
                    && self.begin_edit()
                {
                    self.toggle_delete_selected();
                }
                widgets::toolbar_separator(ui);
                if ui
                    .add(IconButton::new(icons::PREVIEW, t("Grid_Preview")).enabled(pending > 0))
                    .clicked()
                {
                    events.push(GridEvent::Preview(self.pending_changes()));
                }
                if ui
                    .add(
                        IconButton::new(icons::UNDO, t("Grid_Revert"))
                            .enabled(pending > 0 && !self.applying),
                    )
                    .clicked()
                {
                    self.revert();
                    self.reverted = true;
                }
                if ui
                    .add(
                        AccentButton::new(t("Grid_Apply"))
                            .icon(icons::CHECK)
                            .enabled(pending > 0 && !self.applying),
                    )
                    .clicked()
                {
                    events.push(GridEvent::Apply(self.pending_changes()));
                }
                if pending > 0 {
                    ui.label(
                        RichText::new(tf("Grid_PendingChanges", &[&pending]))
                            .size(12.0)
                            .color(p.warning),
                    );
                }
                if self.applying {
                    widgets::indeterminate_bar(ui, 60.0, 4.0);
                }
                widgets::toolbar_separator(ui);
            }
            if self.show_export
                && ui
                    .add(egui::Button::new(format!(
                        "{}  {}",
                        icons::EXPORT,
                        t("Grid_Export")
                    )))
                    .on_hover_text(t("Grid_ExportTip"))
                    .clicked()
            {
                events.push(GridEvent::Export);
            }
            widgets::toolbar_separator(ui);
            self.tools_toolbar(ui);
            widgets::toolbar_end(ui, |ui| {
                if !self.filter.is_empty()
                    && ui
                        .add(IconButton::new(icons::CLOSE, t("Results_ClearFilter")))
                        .clicked()
                {
                    self.filter.clear();
                    self.filter_edited = None;
                }
                let r = widgets::search_field(ui, &mut self.filter, t("Results_Filter"), 220.0);
                if r.changed() {
                    self.selection = None;
                    self.filter_edited = Some(std::time::Instant::now());
                    ui.ctx().request_repaint_after(FILTER_DEBOUNCE);
                }
            });
        });
    }

    fn body(&mut self, ui: &mut Ui, state: &mut AppState, events: &mut Vec<GridEvent>) {
        let p = Palette::of(ui.ctx());
        self.rebuild_view();
        let editable = self.accepts_edits();

        // ---- footer first (bottom-up), so the table takes the rest ------------------------------
        egui::Panel::bottom(self.id.with("footer"))
            .exact_size(FOOTER_HEIGHT)
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .inner_margin(egui::Margin::symmetric(10, 4)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let total = self.total_rows();
                    let rows_text = if self.view.len() == total {
                        tf("Results_RowCount", &[&total])
                    } else {
                        tf("Results_FilteredRowCount", &[&self.view.len(), &total])
                    };
                    ui.label(RichText::new(rows_text).font(crate::theme::font::code_small()));
                    ui.label(
                        RichText::new(tf(
                            "Results_Elapsed",
                            &[&format_elapsed(self.result.elapsed)],
                        ))
                        .font(crate::theme::font::code_small())
                        .color(p.ink_muted),
                    );
                    if self.result.rows.is_truncated {
                        ui.label(
                            RichText::new(format!(
                                "{}  {}",
                                icons::WARNING,
                                tf("Results_Truncated", &[&self.originals()])
                            ))
                            .font(crate::theme::font::code_small())
                            .color(p.warning),
                        );
                    }
                    self.footer_extras(ui, events);
                    if let Some(applied) = &self.applied_text {
                        ui.label(
                            RichText::new(format!("{}  {applied}", icons::SUCCESS))
                                .font(crate::theme::font::code_small())
                                .color(p.success),
                        );
                    }
                    if !self.result.identity.is_editable() && self.editing_allowed {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(icons::LOCK).color(p.ink_muted))
                                .on_hover_text(t(self.result.identity.reason.reason_key()));
                        });
                    }
                });
            });

        if self.tools.find.open {
            self.find_bar(ui);
        }
        if self.tools.show_filter_bar {
            self.filter_bar(ui, state);
            self.rebuild_view();
        }
        if self.tools.side != super::grid_tools::SidePanel::None {
            egui::Panel::right(self.id.with("side"))
                .resizable(true)
                .default_size(260.0)
                .frame(
                    egui::Frame::new()
                        .fill(p.surface_raised)
                        .inner_margin(egui::Margin::same(8)),
                )
                .show(ui, |ui| self.side_panel(ui));
        }
        match self.tools.mode {
            super::grid_tools::GridMode::Grid => {
                self.table(ui, state, editable, events);
                self.keyboard(ui, editable);
            }
            super::grid_tools::GridMode::Record => {
                self.record_view(ui, editable);
                self.grid_keys(ui, editable);
            }
            super::grid_tools::GridMode::Chart => self.show_chart_view(ui, state, events),
        }
        self.sweep_jobs();
    }

    fn keyboard(&mut self, ui: &mut Ui, editable: bool) {
        // Only while the pointer is over this grid and no text field has the keyboard: the editor
        // above uses the same keys.
        let hovered = ui.rect_contains_pointer(ui.max_rect());
        let text_focused = ui.memory(|m| m.focused().is_some());
        if !hovered || text_focused || self.editing.is_some() {
            return;
        }
        let copy = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)));
        if copy {
            self.copy_selection(ui.ctx(), CopyFormat::Tsv, false);
        }
        self.grid_keys(ui, editable);
        let Some(sel) = self.selection else { return };
        let visible = self.visible_columns();
        let columns = visible.len();
        let rows = self.view.len();
        if rows == 0 || columns == 0 {
            return;
        }
        let (mut r, mut c) = sel.cursor;
        let shift = ui.input(|i| i.modifiers.shift);
        let mut moved = false;
        ui.input(|i| {
            if i.key_pressed(Key::ArrowDown) {
                r = (r + 1).min(rows - 1);
                moved = true;
            }
            if i.key_pressed(Key::ArrowUp) {
                r = r.saturating_sub(1);
                moved = true;
            }
            if i.key_pressed(Key::ArrowRight) {
                c = (c + 1).min(columns - 1);
                moved = true;
            }
            if i.key_pressed(Key::ArrowLeft) {
                c = c.saturating_sub(1);
                moved = true;
            }
        });
        if moved {
            self.selection = Some(Selection {
                anchor: if shift { sel.anchor } else { (r, c) },
                cursor: (r, c),
                rows: false,
            });
        }
        if editable {
            let c = visible.get(c).copied().unwrap_or(c);
            if ui.input_mut(|i| {
                i.consume_shortcut(&gestures::effective_grid(&gestures::GRID_EDIT_CELL))
                    || i.consume_shortcut(&gestures::effective_grid(&gestures::GRID_EDIT_CELL_ALT))
            }) && let Some(row) = self.view.get(r).copied()
                && self.can_edit_cell(row, c)
            {
                let text = copy::full_text(self.value(row, c)).unwrap_or_default();
                self.editing = Some((row, c, text, true));
            }
            if ui.input_mut(|i| {
                i.consume_shortcut(&gestures::effective_grid(&gestures::GRID_DELETE_ROWS))
            }) && self.begin_edit()
            {
                self.toggle_delete_selected();
            }
        }
    }

    /// Keys of the tools: undo/redo, find/replace, Tab for the record view.
    fn grid_keys(&mut self, ui: &mut Ui, editable: bool) {
        let hovered = ui.rect_contains_pointer(ui.max_rect());
        let text_focused = ui.memory(|m| m.focused().is_some());
        if !hovered || text_focused || self.editing.is_some() {
            return;
        }
        let (undo, redo, find, replace, tab) = ui.input_mut(|i| {
            let mut take =
                |g: &gestures::GridGesture| i.consume_shortcut(&gestures::effective_grid(g));
            // Redo first: its keys hold Undo's plus Shift, and shortcuts match ignoring Shift.
            let redo = take(&gestures::GRID_REDO) || take(&gestures::GRID_REDO_ALT);
            (
                take(&gestures::GRID_UNDO),
                redo,
                take(&gestures::GRID_FIND),
                take(&gestures::GRID_REPLACE),
                take(&gestures::GRID_TOGGLE_RECORD),
            )
        });
        if editable && undo {
            self.undo();
        }
        if editable && redo {
            self.redo();
        }
        if find || replace {
            self.tools.find.open = true;
            self.tools.find.replace = replace && editable;
            self.tools.find.focus = true;
        }
        if tab {
            use super::grid_tools::GridMode;
            self.tools.mode = match self.tools.mode {
                GridMode::Record => GridMode::Grid,
                _ => {
                    if let Some(sel) = self.selection {
                        self.tools.record_row = sel.cursor.0;
                    }
                    GridMode::Record
                }
            };
        }
    }

    fn table(
        &mut self,
        ui: &mut Ui,
        state: &mut AppState,
        editable: bool,
        events: &mut Vec<GridEvent>,
    ) {
        let p = Palette::of(ui.ctx());
        // Shared, not copied: the table's closures need the columns beside `&mut self`.
        let columns = Arc::clone(&self.columns);
        let type_labels = Arc::clone(&self.type_labels);
        // The cells test the find text below: its lowercased form is brought up to date once.
        self.refresh_find();
        if columns.is_empty() {
            widgets::placeholder(ui, t("Results_SchemaChanged"));
            return;
        }
        let visible = self.visible_columns();
        let shown = visible.len();
        // Borrowed: the state is not needed again until the table is drawn.
        let ext = &state.settings.ext;
        let mut tool_actions: Vec<super::grid_tools::ToolAction> = Vec::new();
        let row_height = crate::theme::ROW_HEIGHT;
        let number_width =
            (self.total_rows().max(1).to_string().len() as f32 * 7.5 + 22.0).max(44.0);
        let mut clicked: Option<(usize, usize, bool)> = None; // view row, col, whole-row
        let mut double_clicked: Option<(usize, usize)> = None;
        let mut sort_clicked: Option<usize> = None;
        let mut menu_commands: Vec<CellAction> = Vec::new();
        let mut commit_edit: Option<(usize, usize, String)> = None;
        let mut cancel_edit = false;

        egui::ScrollArea::horizontal()
            .id_salt(self.id.with(("h", self.table_generation)))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut builder = TableBuilder::new(ui)
                    .id_salt(self.id.with(("table", self.table_generation)))
                    .striped(ext.zebra_rows)
                    // A short results pane keeps its body inside it: the table's default
                    // minimum height (200) would draw the last rows over the footer.
                    .min_scrolled_height(0.0)
                    .resizable(true)
                    .auto_shrink([false, false])
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::exact(number_width).resizable(false));
                for w in visible.iter().map(|c| &self.widths[*c]) {
                    builder = builder.column(
                        Column::initial(*w)
                            .at_least(40.0)
                            .clip(true)
                            .resizable(true),
                    );
                }
                let sort = self.sort;
                builder
                    .header(crate::theme::CONTROL_HEIGHT, |mut header| {
                        header.col(|ui| {
                            widgets::header_band(ui);
                        });
                        for &c in visible.iter() {
                            let column = &columns[c];
                            header.col(|ui| {
                                let rect = ui.max_rect();
                                widgets::header_band(ui);
                                let arrow = match sort {
                                    Some((sc, true)) if sc == c => format!(" {}", icons::SORT_ASC),
                                    Some((sc, false)) if sc == c => {
                                        format!(" {}", icons::SORT_DESC)
                                    }
                                    _ => String::new(),
                                };
                                let key = self.result.identity.key_ordinals.contains(&c);
                                // Editable or read-only, and the type, at a glance.
                                let state_icon = if key {
                                    format!("{} ", icons::KEY)
                                } else if self.is_editable()
                                    && self.result.identity.writable_ordinals.contains(&c)
                                {
                                    format!("{} ", egui_phosphor::regular::PENCIL_SIMPLE_LINE)
                                } else if self.is_editable() {
                                    format!("{} ", icons::LOCK)
                                } else {
                                    String::new()
                                };
                                let pin = if self.tools.pinned.contains(&c) {
                                    format!("{} ", egui_phosphor::regular::PUSH_PIN)
                                } else {
                                    String::new()
                                };
                                let label = format!("{pin}{state_icon}{}{arrow}", column.name);
                                // The name and the type share the line by one rule: the name
                                // is cut short (or the type dropped) rather than drawn under it.
                                let type_font = crate::theme::font::code_small();
                                let (name_width, type_width) = ui.fonts_mut(|f| {
                                    (
                                        f.layout_no_wrap(
                                            label.clone(),
                                            FontId::new(12.0, crate::theme::semibold_family()),
                                            p.ink,
                                        )
                                        .size()
                                        .x,
                                        f.layout_no_wrap(
                                            type_labels[c].clone(),
                                            type_font.clone(),
                                            p.ink_muted,
                                        )
                                        .size()
                                        .x,
                                    )
                                });
                                let line = (rect.right() - 4.0) - ui.cursor().left();
                                let (name_max, show_type) =
                                    widgets::share_line(line, name_width, type_width);
                                let name_rect = egui::Rect::from_min_size(
                                    egui::pos2(ui.cursor().left(), rect.top()),
                                    Vec2::new(name_max, rect.height()),
                                );
                                let r = ui
                                    .scope_builder(
                                        egui::UiBuilder::new()
                                            .max_rect(name_rect)
                                            .layout(Layout::left_to_right(Align::Center)),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(label)
                                                        .family(crate::theme::semibold_family())
                                                        .size(12.0),
                                                )
                                                .truncate()
                                                .sense(Sense::click()),
                                            )
                                        },
                                    )
                                    .inner
                                    .on_hover_text(format!(
                                        "{}\n{}",
                                        column.name, column.engine_type_name
                                    ));
                                if r.clicked() {
                                    sort_clicked = Some(c);
                                }
                                r.context_menu(|ui| {
                                    if ui
                                        .button(format!(
                                            "{}  {}",
                                            icons::SORT_ASC,
                                            t("Grid_SortAscending")
                                        ))
                                        .clicked()
                                    {
                                        menu_commands.push(CellAction::Sort(c, true));
                                        ui.close();
                                    }
                                    if ui
                                        .button(format!(
                                            "{}  {}",
                                            icons::SORT_DESC,
                                            t("Grid_SortDescending")
                                        ))
                                        .clicked()
                                    {
                                        menu_commands.push(CellAction::Sort(c, false));
                                        ui.close();
                                    }
                                    if ui.button(t("Grid_ClearSort")).clicked() {
                                        menu_commands.push(CellAction::ClearSort);
                                        ui.close();
                                    }
                                    ui.separator();
                                    if ui
                                        .button(format!(
                                            "{}  {}",
                                            icons::COPY,
                                            t("Metadata_CopyName")
                                        ))
                                        .clicked()
                                    {
                                        menu_commands.push(CellAction::Copy(column.name.clone()));
                                        ui.close();
                                    }
                                    if ui.button(t("Grid_AutoSize")).clicked() {
                                        menu_commands.push(CellAction::AutoSize);
                                        ui.close();
                                    }
                                    self.header_menu(ui, c, &mut tool_actions);
                                });
                                if show_type {
                                    ui.painter().text(
                                        egui::pos2(rect.right() - 4.0, rect.center().y),
                                        Align2::RIGHT_CENTER,
                                        type_labels[c].as_str(),
                                        type_font,
                                        p.ink_faint,
                                    );
                                }
                            });
                        }
                    })
                    .body(|body| {
                        let view_len = self.view.len();
                        body.rows(row_height, view_len, |mut table_row| {
                            let view_row = table_row.index();
                            let row = self.view[view_row];
                            let deleted = self.deleted.contains(&row);
                            let inserted = is_new_row(row);
                            let row_fill = if deleted {
                                Some(p.danger_soft)
                            } else if inserted {
                                Some(p.success_soft)
                            } else {
                                None
                            };
                            table_row.col(|ui| {
                                let rect = ui.max_rect();
                                let response = ui.interact(
                                    rect,
                                    self.id.with(("rownum", row)),
                                    Sense::click(),
                                );
                                ui.painter()
                                    .rect_filled(rect, CornerRadius::ZERO, p.grid_header);
                                let marker = if deleted {
                                    "−"
                                } else if inserted {
                                    "+"
                                } else if self.changes.contains_key(&row) {
                                    "•"
                                } else {
                                    ""
                                };
                                let number = if inserted {
                                    marker.to_string()
                                } else {
                                    format!("{marker}{}", row + 1)
                                };
                                ui.painter().text(
                                    rect.right_center() - Vec2::new(8.0, 0.0),
                                    Align2::RIGHT_CENTER,
                                    number,
                                    crate::theme::font::code_small(),
                                    p.ink_faint,
                                );
                                if response.clicked() {
                                    clicked = Some((view_row, 0, true));
                                }
                            });
                            for (dc, &c) in visible.iter().enumerate() {
                                table_row.col(|ui| {
                                    let rect = ui.max_rect();
                                    let changed =
                                        self.changes.get(&row).is_some_and(|m| m.contains_key(&c));
                                    if let Some(fill) = row_fill {
                                        ui.painter().rect_filled(rect, CornerRadius::ZERO, fill);
                                    }
                                    if changed {
                                        // Edited, not saved: the run tint and a run line on
                                        // the left.
                                        ui.painter().rect_filled(
                                            rect,
                                            CornerRadius::ZERO,
                                            p.run_soft,
                                        );
                                        ui.painter().rect_filled(
                                            egui::Rect::from_min_size(
                                                rect.min,
                                                Vec2::new(
                                                    crate::theme::STROKE_FOCUS,
                                                    rect.height(),
                                                ),
                                            ),
                                            CornerRadius::ZERO,
                                            p.run,
                                        );
                                    }
                                    if let Some(tint) = self.cell_tint(row, c, p) {
                                        ui.painter().rect_filled(rect, CornerRadius::ZERO, tint);
                                    }
                                    if self.is_find_match(row, c) {
                                        ui.painter().rect_filled(
                                            rect,
                                            CornerRadius::ZERO,
                                            p.warning.gamma_multiply(0.25),
                                        );
                                    }
                                    let selected = self
                                        .selection
                                        .is_some_and(|s| s.contains(view_row, dc, shown));
                                    if selected {
                                        ui.painter().rect_filled(
                                            rect,
                                            CornerRadius::ZERO,
                                            p.selection_row,
                                        );
                                    }
                                    if self
                                        .selection
                                        .is_some_and(|s| s.cursor == (view_row, dc) && !s.rows)
                                    {
                                        ui.painter().rect_stroke(
                                            rect.shrink(0.5),
                                            CornerRadius::ZERO,
                                            Stroke::new(crate::theme::STROKE_FOCUS, p.accent),
                                            StrokeKind::Inside,
                                        );
                                    }

                                    if let Some((er, ec, text, focus)) = self.editing.as_mut()
                                        && *er == row
                                        && *ec == c
                                    {
                                        // Screen readers name the editor by its cell.
                                        let name = format!(
                                            "{}, {} {}",
                                            columns[c].name,
                                            t("Grid_RowWord"),
                                            view_row + 1
                                        );
                                        let r = widgets::name_field(
                                            ui.add(
                                                egui::TextEdit::singleline(text)
                                                    .desired_width(rect.width() - 4.0)
                                                    .margin(egui::Margin::symmetric(4, 2)),
                                            ),
                                            &name,
                                        );
                                        if std::mem::take(focus) {
                                            r.request_focus();
                                        }
                                        match edit_end(ui, &r) {
                                            Some(EditEnd::Cancel) => cancel_edit = true,
                                            Some(EditEnd::Commit) => {
                                                commit_edit = Some((row, c, text.clone()))
                                            }
                                            None => {}
                                        }
                                        return;
                                    }

                                    let value = self.value(row, c);
                                    let response = ui.interact(
                                        rect,
                                        self.id.with(("cell", row, c)),
                                        Sense::click(),
                                    );
                                    // Shift+F10 / Menu opens this cell's menu while it holds
                                    // the cursor and no text field has the keyboard.
                                    if self.selection.is_some_and(|s| s.cursor == (view_row, dc))
                                        && ui.memory(|m| m.focused().is_none())
                                    {
                                        crate::workspace::keyboard::publish_context_anchor(
                                            ui.ctx(),
                                            response.id,
                                            rect,
                                        );
                                    }
                                    let custom = self.cell_text(row, c);
                                    let (text, color) = match (value, custom) {
                                        (v, Some(text)) => (
                                            text,
                                            if super::grid_tools::as_expression(v).is_some() {
                                                p.accent
                                            } else {
                                                p.ink
                                            },
                                        ),
                                        (Value::Null, None) => (
                                            if ext.null_text.is_empty() {
                                                t("Results_NullValue").to_string()
                                            } else {
                                                ext.null_text.clone()
                                            },
                                            p.ink_faint,
                                        ),
                                        (v, None) => (
                                            super::grid_tools::display_with(v, ext).into_owned(),
                                            if ext.color_by_type {
                                                super::grid_tools::type_color(v, p)
                                            } else {
                                                p.ink
                                            },
                                        ),
                                    };
                                    let text: String = text
                                        .chars()
                                        .take(super::grid_tools::CELL_CHARS)
                                        .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
                                        .collect();
                                    let numeric = columns[c].kind.is_numeric()
                                        || matches!(
                                            value,
                                            Value::Int(_)
                                                | Value::UInt(_)
                                                | Value::Float(_)
                                                | Value::Decimal(_)
                                        );
                                    // Screen readers announce the column, the row and the value.
                                    // The text is formatted only when accessibility asks for it.
                                    {
                                        let selected_cell = selected;
                                        let column = &columns[c].name;
                                        let shown = &text;
                                        response.widget_info(|| {
                                            egui::WidgetInfo::selected(
                                                egui::Role::Label,
                                                true,
                                                selected_cell,
                                                format!(
                                                    "{column}, {} {}: {shown}",
                                                    t("Grid_RowWord"),
                                                    view_row + 1,
                                                ),
                                            )
                                        });
                                    }
                                    // Grid cells in the monospaced `grid` style (tabular
                                    // figures); NULL in its italic.
                                    let font = if matches!(value, Value::Null) {
                                        FontId::new(12.0, crate::theme::mono_italic_family())
                                    } else {
                                        crate::theme::font::grid()
                                    };
                                    let painter = ui.painter_at(rect);
                                    let galley = painter.layout_no_wrap(text, font, color);
                                    // A foreign key pointing at a row (no NULL part) keeps a
                                    // corner for the arrow that opens that row.
                                    let followable = self.reference_of(c).is_some_and(|r| {
                                        !r.ordinals.iter().any(|&o| self.value(row, o).is_null())
                                    });
                                    let arrow_room = if followable { 12.0 } else { 0.0 };
                                    let pos = if numeric && !matches!(value, Value::Null) {
                                        egui::pos2(
                                            rect.right() - 6.0 - arrow_room - galley.size().x,
                                            rect.center().y - galley.size().y / 2.0,
                                        )
                                    } else {
                                        egui::pos2(
                                            rect.left() + 6.0,
                                            rect.center().y - galley.size().y / 2.0,
                                        )
                                    };
                                    if deleted {
                                        let y = rect.center().y;
                                        painter.line_segment(
                                            [
                                                egui::pos2(pos.x, y),
                                                egui::pos2(pos.x + galley.size().x, y),
                                            ],
                                            Stroke::new(1.0, p.danger),
                                        );
                                    }
                                    if matches!(value, Value::Null) {
                                        painter.galley_with_override_text_color(pos, galley, color);
                                    } else {
                                        painter.galley(pos, galley, color);
                                    }
                                    if followable {
                                        let arrow = egui::Rect::from_min_max(
                                            rect.right_bottom() - egui::vec2(13.0, 13.0),
                                            rect.right_bottom() - egui::vec2(1.0, 1.0),
                                        );
                                        // Registered after the cell, so it takes its own clicks.
                                        let hit = ui
                                            .interact(
                                                arrow,
                                                self.id.with(("follow", row, c)),
                                                Sense::click(),
                                            )
                                            .on_hover_text(t("Grid_QueryReferenced"));
                                        hit.widget_info(|| {
                                            egui::WidgetInfo::labeled(
                                                egui::Role::Button,
                                                true,
                                                t("Grid_QueryReferenced"),
                                            )
                                        });
                                        painter.text(
                                            arrow.center(),
                                            egui::Align2::CENTER_CENTER,
                                            egui_phosphor::regular::ARROW_SQUARE_OUT,
                                            FontId::proportional(11.0),
                                            if hit.hovered() { p.accent } else { p.ink_faint },
                                        );
                                        if hit.clicked() {
                                            tool_actions.push(
                                                super::grid_tools::ToolAction::QueryReferenced(
                                                    row, c,
                                                ),
                                            );
                                        }
                                    }

                                    if response.clicked() {
                                        clicked = Some((view_row, dc, false));
                                    }
                                    if response.double_clicked() {
                                        double_clicked = Some((view_row, dc));
                                    }
                                    response.context_menu(|ui| {
                                        if !self
                                            .selection
                                            .is_some_and(|s| s.contains(view_row, dc, shown))
                                        {
                                            menu_commands.push(CellAction::Select(view_row, dc));
                                        }
                                        // A key with a NULL part points at nothing: the entry is
                                        // shown disabled, with that reason.
                                        let followable = self.reference_of(c).map(|r| {
                                            !r.ordinals
                                                .iter()
                                                .any(|&o| self.value(row, o).is_null())
                                        });
                                        cell_menu(
                                            ui,
                                            &mut menu_commands,
                                            self.can_edit_cell(row, c),
                                            editable,
                                            followable,
                                            (row, c),
                                            &mut tool_actions,
                                        );
                                        self.cell_menu(ui, row, c, editable, &mut tool_actions);
                                    });
                                });
                            }
                        });
                    });
            });

        // ---- apply what the frame asked for -----------------------------------------------------
        // The key that ended the edit is used up: the grid's own keys run after the table in
        // the same frame, and Enter there reopened the editor on the cell just committed.
        if cancel_edit || commit_edit.is_some() {
            ui.input_mut(|i| {
                i.consume_key(egui::Modifiers::NONE, Key::Enter);
                i.consume_key(egui::Modifiers::NONE, Key::Escape);
            });
        }
        if cancel_edit {
            self.editing = None;
        } else if let Some((row, c, text)) = commit_edit {
            self.editing = None;
            self.commit_edit(row, c, &text);
        }
        if let Some(c) = sort_clicked {
            self.set_sort(match self.sort {
                Some((sc, true)) if sc == c => Some((c, false)),
                Some((sc, false)) if sc == c => None,
                _ => Some((c, true)),
            });
        }
        if let Some((view_row, c, whole)) = clicked {
            let shift = ui.input(|i| i.modifiers.shift);
            let anchor = match (shift, self.selection) {
                (true, Some(s)) => s.anchor,
                _ => (view_row, c),
            };
            self.selection = Some(Selection {
                anchor,
                cursor: (view_row, c),
                rows: whole || (shift && self.selection.is_some_and(|s| s.rows)),
            });
            if self.editing.is_some() {
                self.editing = None;
            }
            ui.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        if let Some((view_row, dc)) = double_clicked
            && let Some(row) = self.view.get(view_row).copied()
        {
            let c = visible.get(dc).copied().unwrap_or(dc);
            if self.can_edit_cell(row, c) {
                let text = copy::full_text(self.value(row, c)).unwrap_or_default();
                self.editing = Some((row, c, text, true));
            } else {
                self.open_value_viewer(state, row, c);
            }
        }
        for action in menu_commands {
            match action {
                CellAction::Select(r, c) => {
                    self.selection = Some(Selection {
                        anchor: (r, c),
                        cursor: (r, c),
                        rows: false,
                    })
                }
                CellAction::CopyCell(row, c) => {
                    ui.ctx()
                        .copy_text(copy::full_text(self.value(row, c)).unwrap_or_default());
                }
                CellAction::CopyAs(format) => self.copy_selection(ui.ctx(), format, true),
                CellAction::CopySelection => self.copy_selection(ui.ctx(), CopyFormat::Tsv, false),
                CellAction::Copy(text) => ui.ctx().copy_text(text),
                CellAction::ViewValue(row, c) => self.open_value_viewer(state, row, c),
                CellAction::FollowReference(row, c) => self.follow_reference(state, row, c),
                CellAction::Edit(row, c) if self.can_edit_cell(row, c) => {
                    let text = copy::full_text(self.value(row, c)).unwrap_or_default();
                    self.editing = Some((row, c, text, true));
                }
                CellAction::Edit(..) => {}
                CellAction::SetNull(row, c) => {
                    if self.can_edit_cell(row, c) && self.begin_edit() {
                        self.set_value(row, c, Value::Null)
                    }
                }
                CellAction::DeleteRows => {
                    if self.begin_edit() {
                        self.toggle_delete_selected()
                    }
                }
                CellAction::Sort(c, asc) => self.set_sort(Some((c, asc))),
                CellAction::ClearSort => self.set_sort(None),
                CellAction::AutoSize => {
                    self.widths = self.measure_widths();
                    self.table_generation += 1;
                }
            }
        }
        for action in tool_actions {
            self.apply_tool_action(action, ui, state);
        }
        let _ = events;
    }

    /// Writes what was typed into a cell (grid or record view), as one undo step, when it
    /// changes the value. A text starting with a backslash (`\\now()` typed as \now()) is SQL
    /// written as is.
    pub(crate) fn commit_edit(&mut self, row: usize, c: usize, text: &str) {
        let expression = text
            .strip_prefix('\\')
            .filter(|e| !e.trim().is_empty())
            .map(super::grid_tools::expression);
        let value = match expression {
            Some(e) => (self.value(row, c) != &e).then_some(e),
            None => edited_value(self.value(row, c), text, self.result.columns[c].kind),
        };
        if let Some(value) = value
            && self.can_edit_cell(row, c)
            && self.begin_edit()
        {
            self.set_value(row, c, value);
        }
    }

    fn open_value_viewer(&self, state: &mut AppState, row: usize, c: usize) {
        let column = &self.result.columns[c];
        let viewer = super::value_viewer::ValueViewer::new(
            column.name.clone(),
            column.engine_type_name.clone(),
            self.value(row, c).clone(),
        );
        state.send(AppCommand::ShowOverlay(Box::new(viewer)));
    }
}

/// How a cell editor ended this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditEnd {
    Commit,
    Cancel,
}

/// The one rule for ending a cell edit, shared by the grid and the record view: losing the
/// focus commits, unless Escape took it (then the typed text is dropped).
pub(crate) fn edit_end(ui: &Ui, editor: &egui::Response) -> Option<EditEnd> {
    if !editor.lost_focus() {
        return None;
    }
    Some(if ui.input(|i| i.key_pressed(Key::Escape)) {
        EditEnd::Cancel
    } else {
        EditEnd::Commit
    })
}

enum CellAction {
    Select(usize, usize),
    CopyCell(usize, usize),
    CopySelection,
    CopyAs(CopyFormat),
    Copy(String),
    ViewValue(usize, usize),
    FollowReference(usize, usize),
    Edit(usize, usize),
    SetNull(usize, usize),
    DeleteRows,
    Sort(usize, bool),
    ClearSort,
    AutoSize,
}

fn cell_menu(
    ui: &mut Ui,
    actions: &mut Vec<CellAction>,
    cell_writable: bool,
    editable: bool,
    followable: Option<bool>,
    (row, c): (usize, usize),
    tool_actions: &mut Vec<super::grid_tools::ToolAction>,
) {
    if ui
        .button(format!("{}  {}", icons::COPY, t("Grid_CopyCell")))
        .clicked()
    {
        actions.push(CellAction::CopyCell(row, c));
        ui.close();
    }
    if ui
        .button(format!("{}  {}", icons::COPY, t("Grid_CopySelection")))
        .clicked()
    {
        actions.push(CellAction::CopySelection);
        ui.close();
    }
    ui.menu_button(format!("{}  {}", icons::COPY, t("Grid_CopyAs")), |ui| {
        for format in CopyFormat::ALL {
            if ui.button(t(format.label_key())).clicked() {
                actions.push(CellAction::CopyAs(format));
                ui.close();
            }
        }
        ui.separator();
        ResultGrid::copy_as_entries(ui, tool_actions);
    });
    ui.separator();
    if ui
        .button(format!("{}  {}", icons::VALUE, t("Grid_ViewValue")))
        .clicked()
    {
        actions.push(CellAction::ViewValue(row, c));
        ui.close();
    }
    if let Some(has_key) = followable
        && ui
            .add_enabled(
                has_key,
                egui::Button::new(format!("{}  {}", icons::LINK, t("Results_ShowReferenced"))),
            )
            .on_disabled_hover_text(t("Grid_ReferenceNull"))
            .clicked()
    {
        actions.push(CellAction::FollowReference(row, c));
        ui.close();
    }
    if cell_writable {
        if ui
            .button(format!("{}  {}", icons::EDIT, t("Grid_EditCell")))
            .clicked()
        {
            actions.push(CellAction::Edit(row, c));
            ui.close();
        }
        if ui
            .button(format!("{}  {}", icons::SET_NULL, t("Grid_SetNull")))
            .clicked()
        {
            actions.push(CellAction::SetNull(row, c));
            ui.close();
        }
    }
    if editable
        && ui
            .button(format!("{}  {}", icons::ROW_DELETE, t("Grid_DeleteRow")))
            .clicked()
    {
        actions.push(CellAction::DeleteRows);
        ui.close();
    }
}

/// An `f64` ordered by [`f64::total_cmp`], so NaN and the infinities have a place.
#[derive(Debug, Clone, Copy)]
pub struct TotalF64(pub f64);

impl PartialEq for TotalF64 {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for TotalF64 {}
/// Consistent with `Eq`: `total_cmp` calls two floats equal exactly when their bits are.
impl std::hash::Hash for TotalF64 {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}
impl PartialOrd for TotalF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for TotalF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// What a value sorts by: kinds first (NULL, booleans, numbers, dates and times, intervals, text,
/// bytes), then the value inside its kind. Being a plain lexicographic key, it is a total order
/// whatever a column mixes (SQLite stores `10`, `'9'` and `9.5` side by side; a float column can
/// hold NaN), which `slice::sort_by` requires. Text keys are computed once per row by the sort.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SortKey<'a> {
    Null,
    Bool(bool),
    /// The number as `f64`, then exact tie-breaks: integers (by their exact value) before floats
    /// before decimals (by their text), so values the `f64` cannot tell apart keep an order.
    Number(TotalF64, u8, i128, &'a str),
    Date(chrono::NaiveDate),
    DateTime(chrono::NaiveDateTime),
    DateTimeTz(chrono::DateTime<chrono::FixedOffset>),
    Time(chrono::NaiveTime),
    Interval(TotalF64),
    /// Lowercased text, then the text itself.
    Text(String, std::borrow::Cow<'a, str>),
    Bytes(&'a [u8]),
}

/// The key a value sorts by: the one rule every client-side ordering of values uses.
pub fn sort_key(v: &Value) -> SortKey<'_> {
    match v {
        Value::Null => SortKey::Null,
        Value::Bool(b) => SortKey::Bool(*b),
        Value::Int(i) => SortKey::Number(TotalF64(*i as f64), 0, *i as i128, ""),
        Value::UInt(u) => SortKey::Number(TotalF64(*u as f64), 0, *u as i128, ""),
        Value::Float(f) => SortKey::Number(TotalF64(*f), 1, 0, ""),
        Value::Decimal(d) => match d.trim().parse::<f64>() {
            Ok(f) => SortKey::Number(TotalF64(f), 2, 0, d.as_str()),
            Err(_) => SortKey::Text(d.to_lowercase(), std::borrow::Cow::Borrowed(d)),
        },
        Value::Date(d) => SortKey::Date(*d),
        Value::DateTime(d) => SortKey::DateTime(*d),
        Value::DateTimeTz(d) => SortKey::DateTimeTz(*d),
        Value::Time(t) => SortKey::Time(*t),
        Value::Interval(i) => SortKey::Interval(TotalF64(i.approx_micros())),
        Value::Text(s) => SortKey::Text(s.to_lowercase(), std::borrow::Cow::Borrowed(s)),
        Value::Bytes(b) => SortKey::Bytes(b),
        other => {
            let text = copy::display(other);
            SortKey::Text(text.to_lowercase(), std::borrow::Cow::Owned(text))
        }
    }
}

/// Orders values for the client-side sort and the aggregates' minimum and maximum: a total
/// order, see [`SortKey`].
pub fn compare_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    sort_key(a).cmp(&sort_key(b))
}

/// The value an edit leaves in a cell, or `None` when it changed nothing: a cell opened and
/// closed without touching its text is not an edit, even when reading the text back would give
/// another representation of the same value (a date, a decimal, a timestamp) — the phase-1 grid
/// counted those, and "Apply changes" lit up with nothing to apply.
pub fn edited_value(current: &Value, text: &str, kind: ValueKind) -> Option<Value> {
    if copy::full_text(current).unwrap_or_default() == text {
        return None;
    }
    let value = parse_input(text, kind);
    (*current != value).then_some(value)
}

/// Turns what was typed into a cell into a value of the column's kind. An empty cell is NULL;
/// text that does not parse as the column's kind is kept as text and the engine decides.
pub fn parse_input(text: &str, kind: ValueKind) -> Value {
    if text.is_empty() {
        return Value::Null;
    }
    let trimmed = text.trim();
    match kind {
        ValueKind::Int => trimmed
            .parse()
            .map(Value::Int)
            .unwrap_or_else(|_| Value::Text(text.to_string())),
        ValueKind::UInt => trimmed
            .parse()
            .map(Value::UInt)
            .unwrap_or_else(|_| Value::Text(text.to_string())),
        ValueKind::Float => trimmed
            .parse()
            .map(Value::Float)
            .unwrap_or_else(|_| Value::Text(text.to_string())),
        ValueKind::Decimal => {
            // The rule the SQL writer uses: `nan`, `inf` and the like are no decimal.
            if gogosql_sql::dialect::is_decimal_syntax(trimmed) {
                Value::Decimal(trimmed.to_string())
            } else {
                Value::Text(text.to_string())
            }
        }
        ValueKind::Bool => match trimmed.to_lowercase().as_str() {
            "true" | "1" | "yes" => Value::Bool(true),
            "false" | "0" | "no" => Value::Bool(false),
            _ => Value::Text(text.to_string()),
        },
        ValueKind::Uuid => uuid::Uuid::parse_str(trimmed)
            .map(Value::Uuid)
            .unwrap_or_else(|_| Value::Text(text.to_string())),
        ValueKind::Date => chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
            .map(Value::Date)
            .unwrap_or_else(|_| Value::Text(text.to_string())),
        ValueKind::DateTime => {
            chrono::NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%.f")
                .or_else(|_| chrono::NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S%.f"))
                .map(Value::DateTime)
                .unwrap_or_else(|_| Value::Text(text.to_string()))
        }
        ValueKind::Interval => gogosql_abstractions::Interval::parse(trimmed)
            .map(Value::Interval)
            .unwrap_or_else(|| Value::Text(text.to_string())),
        ValueKind::Bytes => {
            let hex = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
                .unwrap_or(trimmed);
            decode_hex(hex)
                .map(Value::Bytes)
                .unwrap_or_else(|| Value::Text(text.to_string()))
        }
        _ => Value::Text(text.to_string()),
    }
}

/// How long the search waits for the typing to pause before filtering.
/// The line under the rows: their count, the time, what is cut off.
const FOOTER_HEIGHT: f32 = 26.0;
/// The room under the rows for the scroll bar of the columns.
const SCROLL_ROOM: f32 = 16.0;
const FILTER_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(200);

/// A row's non-NULL cells, formatted and lowercased, separated so a search never spans two cells.
fn row_search_text(columns: &[ResultColumn], row: &[Value]) -> String {
    let mut out = String::new();
    // An internal column (a ROWID added to find rows) is not something the user can see, so
    // a search does not match it either.
    for (v, _) in row
        .iter()
        .zip(
            columns
                .iter()
                .map(|c| c.hidden)
                .chain(std::iter::repeat(false)),
        )
        .filter(|(_, hidden)| !hidden)
    {
        if !matches!(v, Value::Null) {
            out.push_str(&copy::display(v).to_lowercase());
            out.push('\u{0}');
        }
    }
    out
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect()
}

/// A one-column (text) grid over the rows given, for the tests of the grid's tools.
#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;

    pub(crate) fn grid_of(rows: Vec<Vec<Value>>) -> ResultGrid {
        let result = ResultSet {
            statement: gogosql_abstractions::StatementInfo {
                index: 0,
                text: "select".into(),
                start_offset: 0,
                length: 6,
                start_line: 1,
                kind: gogosql_abstractions::StatementKind::Query,
            },
            elapsed: std::time::Duration::ZERO,
            result_set_index: 0,
            columns: vec![ResultColumn {
                ordinal: 0,
                name: "v".into(),
                engine_type_name: "text".into(),
                kind: ValueKind::Text,
                hidden: false,
            }],
            rows: Arc::new(RowStore {
                rows,
                is_truncated: false,
                cursor: None,
            }),
            identity: Default::default(),
        };
        ResultGrid::new(Id::unique("test grid"), result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{
        ResultColumn, ResultEditability, ResultIdentity, StatementInfo, StatementKind,
    };

    fn grid(rows: Vec<Vec<Value>>) -> ResultGrid {
        let columns = vec![
            ResultColumn {
                ordinal: 0,
                name: "id".into(),
                engine_type_name: "int".into(),
                kind: ValueKind::Int,
                hidden: false,
            },
            ResultColumn {
                ordinal: 1,
                name: "name".into(),
                engine_type_name: "text".into(),
                kind: ValueKind::Text,
                hidden: false,
            },
        ];
        let result = ResultSet {
            statement: StatementInfo {
                index: 0,
                text: "select".into(),
                start_offset: 0,
                length: 6,
                start_line: 1,
                kind: StatementKind::Query,
            },
            elapsed: std::time::Duration::from_millis(3),
            result_set_index: 0,
            columns,
            rows: Arc::new(RowStore {
                rows,
                is_truncated: false,
                cursor: None,
            }),
            identity: ResultIdentity {
                reason: ResultEditability::Editable,
                key_ordinals: vec![0],
                writable_ordinals: vec![0, 1],
                ..Default::default()
            },
        };
        ResultGrid::new(Id::unique("test"), result)
    }

    /// A grid whose `id` column is a foreign key to `product`: the arrow sits on the cells whose
    /// key is set, and the labels toggle is offered, labels off by default.
    #[test]
    fn foreign_key_cells_carry_an_arrow_and_labels_toggle() {
        use egui_kittest::kittest::Queryable;
        gogosql_localization::set_culture("en");
        let mut g = grid(vec![
            vec![Value::Int(1), Value::Text("a".into())],
            vec![Value::Null, Value::Text("b".into())],
            vec![Value::Int(3), Value::Text("c".into())],
        ]);
        g.references = vec![super::super::referenced::GridReference {
            key: gogosql_abstractions::ForeignKeyDefinition {
                name: "fk".into(),
                columns: vec!["id".into()],
                referenced_table: "product".into(),
                referenced_columns: vec!["id".into()],
                ..Default::default()
            },
            ordinals: vec![0],
        }];
        g.tools
            .descriptions
            .insert(0, [("1".to_string(), "Lamp".to_string())].into());
        let dir = tempfile::tempdir().unwrap();
        let mut app: Option<AppState> = None;
        let mut h = egui_kittest::Harness::builder()
            .with_size([800.0, 300.0])
            .build_ui_state(
                move |ui, g: &mut ResultGrid| {
                    // The app's fonts (the icon font draws the arrow) before the first frame.
                    let fonts = egui::Id::unique("grid_test_fonts");
                    if !ui
                        .ctx()
                        .data(|d| d.get_temp::<bool>(fonts).unwrap_or(false))
                    {
                        ui.ctx().set_fonts(crate::fonts::definitions());
                        crate::theme::install(ui.ctx());
                        ui.ctx().data_mut(|d| d.insert_temp(fonts, true));
                        ui.ctx().request_repaint();
                        return;
                    }
                    let app = app.get_or_insert_with(|| {
                        let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
                        let stores =
                            crate::stores::Stores::open(&paths, gogosql_providers::registry());
                        AppState::new(ui.ctx().clone(), paths, stores)
                    });
                    g.show(ui, app);
                },
                g,
            );
        h.run_steps(3);
        let arrows = h
            .query_all_by_label("Open the referenced row in a new query")
            .count();
        assert_eq!(arrows, 2, "one arrow per set key, none on the NULL one");
        assert_eq!(h.state().cell_text(0, 0), None, "labels are off by default");
        h.get_by_label("Foreign key labels").click();
        h.run_steps(3);
        assert!(h.state().tools.show_labels);
        assert_eq!(h.state().cell_text(0, 0).as_deref(), Some("1 · Lamp"));
    }

    fn rows() -> Vec<Vec<Value>> {
        vec![
            vec![Value::Int(1), Value::Text("a".into())],
            vec![Value::Int(2), Value::Text("b".into())],
        ]
    }

    #[test]
    fn a_hidden_key_column_is_not_shown_but_still_keys_the_edit() {
        let mut g = grid(rows());
        g.result.columns[0].hidden = true;
        assert_eq!(&*g.visible_columns(), [1]);
        assert!(!row_search_text(&g.result.columns, &g.result.rows.rows[0]).contains('1'));
        g.set_value(0, 1, Value::Text("z".into()));
        let changes = g.pending_changes();
        assert_eq!(
            changes[0].original_values.as_ref().unwrap()[0],
            Value::Int(1)
        );
        assert_eq!(g.result.without_hidden().columns.len(), 1);
    }

    #[test]
    fn an_edit_back_to_the_original_is_no_change() {
        let mut g = grid(rows());
        g.set_value(0, 1, Value::Text("z".into()));
        assert_eq!(g.pending_count(), 1);
        g.set_value(0, 1, Value::Text("a".into()));
        assert_eq!(g.pending_count(), 0);
    }

    #[test]
    fn changes_follow_editable_result_row() {
        let mut g = grid(rows());
        g.set_value(1, 1, Value::Text("x".into()));
        g.deleted.insert(0);
        g.add_row();
        g.set_value(NEW_ROW_BASE, 1, Value::Text("new".into()));
        let changes = g.pending_changes();
        assert_eq!(changes.len(), 3);
        assert_eq!(changes[0].kind, RowChangeKind::Delete);
        assert_eq!(changes[1].kind, RowChangeKind::Update);
        assert_eq!(changes[1].changed_values.len(), 1);
        assert_eq!(changes[2].kind, RowChangeKind::Insert);
        assert_eq!(
            changes[2]
                .changed_values
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            vec![1]
        );
    }

    #[test]
    fn an_untouched_cell_and_an_empty_new_row_are_no_change() {
        let mut g = grid(rows());
        g.add_row();
        assert!(g.pending_changes().is_empty(), "an empty new row");
        let date = Value::Text("2024-01-02".into());
        assert_eq!(edited_value(&date, "2024-01-02", ValueKind::Date), None);
        assert_eq!(
            edited_value(&Value::Int(4), "5", ValueKind::Int),
            Some(Value::Int(5))
        );
    }

    #[test]
    fn a_deleted_new_row_is_nothing() {
        let mut g = grid(rows());
        g.add_row();
        g.deleted.insert(NEW_ROW_BASE);
        assert!(g.pending_changes().is_empty());
    }

    #[test]
    fn applied_changes_become_the_rows() {
        let mut g = grid(rows());
        g.set_value(0, 1, Value::Text("z".into()));
        g.deleted.insert(1);
        g.mark_applied(2);
        assert_eq!(g.result.rows.rows.len(), 1);
        assert_eq!(g.result.rows.rows[0][1], Value::Text("z".into()));
        assert_eq!(g.pending_count(), 0);
    }

    #[test]
    fn an_edit_made_while_applying_stays_pending_after_the_apply() {
        let mut g = grid(rows());
        g.set_value(0, 1, Value::Text("sent".into()));
        g.deleted.insert(1);
        g.add_row();
        g.set_value(NEW_ROW_BASE, 1, Value::Text("inserted".into()));
        g.begin_apply();
        // Edits that bypass the gate (a task landing) after the snapshot.
        g.set_value(0, 0, Value::Int(7));
        g.set_value(0, 1, Value::Text("later".into()));
        g.add_row();
        g.set_value(NEW_ROW_BASE + 1, 1, Value::Text("new later".into()));
        g.end_apply(Some(3));
        // Only what was sent became the rows: row 1 deleted, the insert appended.
        assert_eq!(g.result.rows.rows.len(), 2);
        assert_eq!(g.result.rows.rows[0][1], Value::Text("sent".into()));
        assert_eq!(g.result.rows.rows[0][0], Value::Int(1));
        assert_eq!(g.result.rows.rows[1][1], Value::Text("inserted".into()));
        // The later edits are still pending, on the rows' new ids.
        assert_eq!(g.value(0, 0), &Value::Int(7));
        assert_eq!(g.value(0, 1), &Value::Text("later".into()));
        assert_eq!(g.new_rows, 1);
        assert_eq!(g.value(NEW_ROW_BASE, 1), &Value::Text("new later".into()));
        assert_eq!(g.pending_count(), 2);
    }

    #[test]
    fn rows_read_during_an_apply_land_after_it() {
        let mut g = grid(rows());
        g.set_value(0, 1, Value::Text("sent".into()));
        g.begin_apply();
        // A reload lands mid-Apply, with the rows in another order.
        let mut other = g.result.clone();
        let mut store = (*other.rows).clone();
        store.rows.reverse();
        other.rows = Arc::new(store);
        let reversed = other.rows.rows.clone();
        g.reload_keeping_edits(other);
        assert!(g.deferred_result.is_some());
        g.end_apply(Some(1));
        // The snapshot was folded into the rows it named, then the reload replaced them.
        assert!(g.deferred_result.is_none());
        assert_eq!(g.result.rows.rows, reversed);
        assert_eq!(g.pending_count(), 0);
    }

    #[test]
    fn a_snapshot_of_older_rows_is_not_folded() {
        let mut g = grid(rows());
        g.set_value(0, 1, Value::Text("sent".into()));
        let mut m = g.snapshot();
        m.rows_generation = g.rows_generation.wrapping_add(5);
        g.apply_snapshot = Some(m);
        g.applying = true;
        g.end_apply(Some(1));
        assert_eq!(g.result.rows.rows[0][1], Value::Text("sent".into()));
        assert_eq!(g.pending_count(), 0);
    }

    #[test]
    fn a_failed_apply_keeps_every_edit() {
        let mut g = grid(rows());
        g.set_value(0, 1, Value::Text("sent".into()));
        g.begin_apply();
        g.end_apply(None);
        assert_eq!(g.pending_count(), 1);
        assert!(g.apply_snapshot.is_none());
    }

    #[test]
    fn every_edit_path_is_refused_while_applying() {
        let mut g = grid(rows());
        g.set_value(0, 1, Value::Text("sent".into()));
        g.begin_apply();
        assert!(!g.can_edit_cell(0, 1));
        assert!(!g.begin_edit());
        assert!(g.tools.message.is_some());
        assert_eq!(g.paste_rows("x\ty"), 0);
        g.commit_edit(1, 1, "typed");
        g.selection = Some(Selection {
            anchor: (0, 0),
            cursor: (1, 1),
            rows: false,
        });
        g.set_selected(Value::Text("set".into()));
        g.duplicate_selected();
        g.revert_selection();
        g.undo();
        assert_eq!(g.pending_count(), 1);
        assert_eq!(g.new_rows, 0);
        g.end_apply(Some(1));
        assert_eq!(g.pending_count(), 0);
        assert_eq!(g.result.rows.rows[0][1], Value::Text("sent".into()));
        // Once applied, edits are taken again.
        assert_eq!(g.paste_rows("3\tc"), 1);
    }

    #[test]
    fn sorting_from_any_path_clears_the_selection() {
        let mut g = grid(rows());
        g.selection = Some(Selection {
            anchor: (0, 0),
            cursor: (0, 0),
            rows: true,
        });
        g.set_sort(Some((1, false)));
        assert!(g.selection.is_none());
        assert_eq!(g.sort, Some((1, false)));
    }

    #[test]
    fn pending_count_matches_pending_changes() {
        let mut g = grid(rows());
        g.set_value(0, 1, Value::Text("q".into()));
        g.add_row();
        g.add_row();
        g.set_value(NEW_ROW_BASE + 1, 0, Value::Int(9));
        g.selection = Some(Selection {
            anchor: (1, 0),
            cursor: (1, 0),
            rows: false,
        });
        g.toggle_delete_selected();
        assert_eq!(g.pending_count(), g.pending_changes().len());
        assert_eq!(g.pending_count(), 3);
    }

    #[test]
    fn filter_keeps_dirty_rows_and_sort_orders() {
        let mut g = grid(rows());
        g.set_value(0, 1, Value::Text("q".into()));
        g.filter = "b".into();
        g.rebuild_view();
        assert_eq!(g.view, vec![0, 1]);
        g.filter = "zzz".into();
        g.filter_edited = Some(std::time::Instant::now());
        g.rebuild_view();
        assert_eq!(g.view, vec![0, 1], "a search still being typed waits");
        g.filter.clear();
        g.filter_edited = None;
        g.sort = Some((0, false));
        g.view_dirty = true;
        g.rebuild_view();
        assert_eq!(g.view, vec![1, 0]);
    }

    #[test]
    fn input_parses_by_kind() {
        assert_eq!(parse_input("", ValueKind::Text), Value::Null);
        assert_eq!(parse_input("42", ValueKind::Int), Value::Int(42));
        assert_eq!(parse_input("x", ValueKind::Int), Value::Text("x".into()));
        assert_eq!(
            parse_input("12.50", ValueKind::Decimal),
            Value::Decimal("12.50".into())
        );
        for bad in ["nan", "inf", "-Infinity", "1e"] {
            assert_eq!(
                parse_input(bad, ValueKind::Decimal),
                Value::Text(bad.into()),
                "{bad}"
            );
        }
        assert_eq!(
            parse_input("0xAB", ValueKind::Bytes),
            Value::Bytes(vec![0xAB])
        );
        assert_eq!(parse_input("true", ValueKind::Bool), Value::Bool(true));
        let iv = gogosql_abstractions::Interval::new(14, 3, 5);
        assert_eq!(
            parse_input(&iv.to_string(), ValueKind::Interval),
            Value::Interval(iv)
        );
    }

    #[test]
    fn nulls_sort_first() {
        assert_eq!(
            compare_values(&Value::Null, &Value::Int(1)),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            compare_values(&Value::Int(10), &Value::Int(9)),
            std::cmp::Ordering::Greater
        );
    }

    #[test]
    fn restored_edits_of_other_pages_wait_for_their_page() {
        use crate::documents::snapshot::{PendingEdits, PendingUpdate};
        let edits = PendingEdits {
            key_columns: vec!["id".into()],
            updates: vec![
                PendingUpdate {
                    key: vec![Value::Int(2)],
                    cells: [("name".to_string(), Value::Text("x".into()))].into(),
                },
                PendingUpdate {
                    key: vec![Value::Int(7)],
                    cells: [("name".to_string(), Value::Text("y".into()))].into(),
                },
            ],
            deletes: vec![vec![Value::Int(9)]],
            inserts: vec![],
            ..Default::default()
        };
        let mut page1 = grid(rows());
        let (rest, missing) = page1.restore_pending(&edits);
        assert_eq!(missing, 0);
        assert_eq!(page1.pending_count(), 1);
        assert_eq!(rest.updates.len(), 1);
        assert_eq!(rest.deletes.len(), 1);
        let mut page2 = grid(vec![
            vec![Value::Int(7), Value::Text("g".into())],
            vec![Value::Int(9), Value::Text("i".into())],
        ]);
        let (rest, missing) = page2.restore_pending(&rest);
        assert_eq!(missing, 0);
        assert!(rest.is_empty());
        assert_eq!(page2.pending_count(), 2);
        // What a snapshot keeps: this page's edits and the ones still waiting.
        let saved = page1.export_pending().unwrap().merged(&edits);
        assert_eq!(saved.updates.len(), 2);
        assert_eq!(saved.deletes.len(), 1);
    }

    #[test]
    fn page_changes_keep_the_rows_as_read_and_new_rows_even_empty() {
        let mut page1 = grid(rows());
        page1.set_value(1, 1, Value::Text("x".into()));
        page1.deleted.insert(0);
        page1.add_row();
        page1.add_row();
        page1.set_value(NEW_ROW_BASE + 1, 1, Value::Text("new".into()));
        let edits = page1.export_pending().unwrap();
        assert_eq!(edits.columns, ["id", "name"]);
        assert_eq!(edits.original(&[Value::Int(2)]), Some(&rows()[1][..]));
        assert_eq!(edits.original(&[Value::Int(1)]), Some(&rows()[0][..]));
        assert_eq!(edits.inserts.len(), 2);
        assert!(edits.inserts[0].is_empty());
        // Another page: the new rows move along (the empty one too), the rest waits with its
        // original rows.
        let mut page2 = grid(vec![vec![Value::Int(5), Value::Text("e".into())]]);
        let (rest, missing) = page2.restore_pending(&edits);
        assert_eq!(missing, 0);
        assert_eq!(page2.inserted_count(), 2);
        assert_eq!(page2.pending_count(), 1);
        assert_eq!(rest.originals.len(), 2);
        assert!(rest.inserts.is_empty());
        // Back on page 1 the rows are found again and the originals are no longer needed.
        let mut again = grid(rows());
        let (rest, _) = again.restore_pending(&rest);
        assert!(rest.is_empty() && rest.originals.is_empty());
        assert_eq!(again.pending_count(), 2);
    }

    #[test]
    fn new_rows_alone_leave_a_page_without_a_key() {
        let mut g = grid(rows());
        g.result.identity.key_ordinals.clear();
        g.add_row();
        g.set_value(NEW_ROW_BASE, 1, Value::Text("n".into()));
        let edits = g.export_pending().unwrap();
        assert!(edits.key_columns.is_empty());
        assert_eq!(edits.inserts.len(), 1);
        // An edit of an existing row cannot be told apart without a key.
        g.set_value(0, 1, Value::Text("z".into()));
        assert!(g.export_pending().is_none());
    }

    #[test]
    fn reading_more_rows_never_moves_a_new_row() {
        let mut g = grid(rows());
        g.add_row();
        let new = NEW_ROW_BASE;
        g.set_value(new, 1, Value::Text("typed".into()));
        assert!(matches!(g.editing, Some((r, ..)) if r == new));
        // "Load more" appends rows read from the cursor after the new row was added.
        g.append_rows(
            vec![
                vec![Value::Int(3), Value::Text("c".into())],
                vec![Value::Int(4), Value::Text("d".into())],
            ],
            false,
        );
        let changes = g.pending_changes();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].kind, RowChangeKind::Insert);
        assert_eq!(
            changes[0].changed_values.get(&1),
            Some(&Value::Text("typed".into()))
        );
        // The rows read stay untouched and the new row still shows what was typed.
        assert_eq!(g.value(2, 1), &Value::Text("c".into()));
        assert_eq!(g.value(new, 1), &Value::Text("typed".into()));
        g.rebuild_view();
        assert_eq!(g.view, vec![0, 1, 2, 3, new]);
        // Undo history also keeps addressing it.
        g.checkpoint();
        g.set_value(new, 0, Value::Int(9));
        g.undo();
        assert_eq!(g.value(new, 0), &Value::Null);
        assert_eq!(g.pending_count(), 1);
    }

    #[test]
    fn the_sort_is_a_total_order_on_mixed_and_nan_values() {
        let mut values = vec![
            Value::Int(10),
            Value::Text("9".into()),
            Value::Int(9),
            Value::Float(f64::NAN),
            Value::Null,
            Value::Text("a".into()),
            Value::Float(9.0),
            Value::Bool(true),
        ];
        // Transitive on every triple: the property `sort_by` relies on.
        for a in &values {
            for b in &values {
                for c in &values {
                    if compare_values(a, b).is_le() && compare_values(b, c).is_le() {
                        assert!(compare_values(a, c).is_le(), "{a:?} {b:?} {c:?}");
                    }
                }
                assert_eq!(compare_values(a, b), compare_values(b, a).reverse());
            }
        }
        values.sort_by(compare_values);
        assert_eq!(values[0], Value::Null);
        let mut g = grid(
            [Value::Int(10), Value::Text("9".into()), Value::Int(9)]
                .into_iter()
                .map(|v| vec![v, Value::Null])
                .collect(),
        );
        g.sort = Some((0, true));
        g.rebuild_view();
        assert_eq!(g.view, vec![2, 0, 1]);
        g.sort = Some((0, false));
        g.view_dirty = true;
        g.rebuild_view();
        assert_eq!(g.view, vec![1, 0, 2]);
        // Integers past 2^53 keep their order.
        assert!(
            compare_values(
                &Value::Int(9_007_199_254_740_993),
                &Value::Int(9_007_199_254_740_992)
            )
            .is_gt()
        );
    }

    #[test]
    fn undo_history_is_bounded_by_cells() {
        let mut g = grid(rows());
        for i in 0..300 {
            g.checkpoint();
            g.set_value(0, 1, Value::Text(i.to_string()));
        }
        // Depth bound: the oldest steps went.
        let mut steps = 0;
        while g.can_undo() {
            g.undo();
            steps += 1;
        }
        assert_eq!(steps, 200);
    }

    #[test]
    fn a_cell_chosen_before_the_rows_changed_is_refused() {
        let mut g = grid(rows());
        g.add_row();
        let target = g.cell_target(NEW_ROW_BASE, 1);
        assert!(g.target_valid(target));
        // Undone: the new row is gone.
        g.revert();
        assert!(!g.target_valid(target));
        let target = g.cell_target(1, 1);
        g.set_result(g.result.clone());
        assert!(!g.target_valid(target));
    }

    #[test]
    fn a_rerun_carries_pending_edits_by_key() {
        let mut g = grid(rows());
        g.set_value(1, 1, Value::Text("x".into()));
        g.add_row();
        g.set_value(NEW_ROW_BASE, 1, Value::Text("new".into()));
        // The statement read again with more rows, in another order.
        let mut more = g.result.clone();
        more.rows = Arc::new(RowStore {
            rows: vec![
                vec![Value::Int(3), Value::Text("c".into())],
                vec![Value::Int(2), Value::Text("b".into())],
                vec![Value::Int(1), Value::Text("a".into())],
            ],
            is_truncated: false,
            cursor: None,
        });
        g.reload_keeping_edits(more);
        assert_eq!(g.value(1, 1), &Value::Text("x".into()));
        assert_eq!(g.pending_count(), 2);
        assert!(g.tools.message.is_none());
    }

    #[test]
    fn a_large_copy_runs_in_the_background_with_edits_and_keeps_the_view() {
        let n = aggregates_rows();
        let mut g = grid(
            (0..n as i64)
                .map(|i| vec![Value::Int(i), Value::Text(format!("n{i}"))])
                .collect(),
        );
        g.rebuild_view();
        g.set_value(0, 1, Value::Text("edited".into()));
        g.selection = Some(Selection {
            anchor: (0, 0),
            cursor: (n - 1, 1),
            rows: false,
        });
        let ctx = egui::Context::default();
        g.copy_selection(&ctx, CopyFormat::Tsv, false);
        assert!(
            g.copying(),
            "past the inline limit the copy leaves the frame"
        );
        let mut text = None;
        for _ in 0..500 {
            if let Some(out) = g.copy_job.as_ref().and_then(CellJob::poll) {
                text = Some(out);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let text = text.expect("the copy never finished").expect("copied");
        assert!(text.starts_with("0\tedited"), "{}", &text[..20]);
        assert_eq!(text.lines().count(), n);
    }

    #[test]
    fn a_large_sort_keeps_the_last_view_until_it_lands() {
        let n = SORT_INLINE_ROWS + 5;
        let mut g = grid(
            (0..n as i64)
                .map(|i| vec![Value::Int(i), Value::Null])
                .collect(),
        );
        g.rebuild_view();
        let before = g.view.clone();
        g.set_sort(Some((0, false)));
        g.rebuild_view();
        assert!(g.sorting());
        assert_eq!(g.view, before, "the last view stays meanwhile");
        for _ in 0..500 {
            g.rebuild_view();
            if !g.sorting() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(g.view.first(), Some(&(n - 1)));
    }

    fn aggregates_rows() -> usize {
        super::super::aggregates::INLINE_CELLS / 2 + 10
    }
}
