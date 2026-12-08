# Audit: Interface: results and code editor (cycle 13)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 13: results/ and editor/ (gogosql-ui)

## Summary: 0 alta, 6 media, 7 bassa

Scope: `crates/gogosql-ui/src/results/` and `crates/gogosql-ui/src/editor/` (31 files, 21,950 lines).

Read in full with Read in chunks of about 400 to 500 lines: `results/grid.rs` (1-2356; the tests
2356-2767 were scanned for names and assertions), `results/grid_tools.rs` (1-3551),
`results/chart.rs` (1-1405), `results/compare.rs` (1-753), `results/record_view.rs`,
`results/column_filter.rs` (1-540; the tests were scanned), `results/referenced.rs`,
`results/mod.rs`, `results/aggregates.rs` (1-110), `results/file_io.rs` (1-200),
`editor/code_view/*` (mod, a11y, cursors, history, edit, folding, widget: all of them),
`editor/code_editor.rs` (1-1652), `editor/highlight.rs`, `editor/decorations.rs`,
`editor/text_ops.rs` (1-330).

Read only in part:
- `results/value_viewer.rs`: 1-560 and `hex_dump`. Lines 560-1034 (JSON tree, XML, geometry UI) were not read.
- `results/geometry.rs`: 100-530 (the binary and WKT parsers). Lines 1-100 and 530-735 were not read.
- `results/map_tiles.rs`: 60-240. Lines 1-60 and 240-285 were not read.
- `results/plan.rs`: 185-265 and 490-540. The rest was not read.
- `results/text_formats.rs`: 1-140 and 280-360. Lines 140-280 and 360-467 were not read.
- `editor/snippets.rs`: the first 20 lines.

Not read at all, except for a grep for panics, slicing, threads and locks:
`results/copy.rs`, `results/cards.rs`, `results/statistics.rs`, `results/plan_graph.rs`,
`results/aggregates.rs` 110-159 (tests).

### Checks on the cycle 9 fixes
- **Edit gate and Apply snapshot**: correct. Every edit path calls `begin_edit`: toolbar, keys, cell menu, commit, replace, paste, duplicate, set value, file load and revert selection. Undo and redo call `accepts_edits`. File loads and clipboard pastes wait while `applying`. `mark_applied` folds in only the snapshot. There is one gap: the rows can be replaced during an Apply (see the first finding).
- **Bounded charts**: correct. Bars and lines use min/max buckets, scatter is capped at 5,000 points, pie slices are grouped, and the shapes are built once per layout.
- **Duplicate-key compare**: correct for duplicates on the right side. Duplicates on the left are not counted (finding 8).
- **Accessibility nodes**: correct. Whole-text values are sent only up to 64 KiB or when the text changes, and text runs cover only the visible rows plus the rows at the selection ends.
- **Folding limit**: correct. `fold_regions` returns nothing past `HIGHLIGHT_LIMIT`.
- **Font validation**: present, in `workspace/prefs.rs::validate_font`, which is outside this area.

---

### [MEDIA] "Load more" stays enabled during an Apply; a reload landing mid-Apply makes the snapshot fold into the wrong rows
`results/grid_tools.rs:2925`, `results/grid.rs:218-257`, `results/grid.rs:707-830`, `documents/sql_editor/studio.rs:1402-1431`

**What is wrong.** `footer_extras` blocks "Load more" and "Load all" only when there is no cursor and edits are pending. It does not block them while `self.applying` is set.

When the cursor batch comes back `Ok(None)` (the cursor was closed by "a write", which can be the Apply itself), the studio runs the statement again. The result goes through `reload_keeping_edits` → `set_result`. `set_result` replaces the rows and calls `revert()`, and `restore_pending` re-adds the edits keyed on the new row ids. However, it leaves `applying` and `apply_snapshot` alone, and the snapshot still holds the old row ids.

When the Apply then ends, `mark_applied` takes the old snapshot and applies its `changes` and `deleted` by row id to the new rows. It also computes `later` against the re-keyed `changes`.

**Failure scenario.**
1. A grid with a cursor holds an edit on row 5. The user clicks Apply.
2. While the Apply runs, the user clicks Load more. The Apply's write closes the cursor, so the batch returns `Ok(None)` and the statement runs again. The reload has a different order, or row 5 is now another row.
3. When the Apply finishes, the edited value is written into whatever row now has id 5. The row actually written keeps its edit as "pending", so the next Apply sends it again and the update fails with "row not found" or writes it twice. Deletes behave the same way.

**Suggested fix.** Make the grid own the rule. Add `|| self.applying` to `blocked`. Make `set_result` refuse or defer while `applying` (or drop the snapshot and clear `applying` explicitly), and record `rows_generation` in the snapshot so that `mark_applied` ignores a snapshot from older rows. Add a test that reloads between `begin_apply` and `end_apply`.

### [MEDIA] The editor's layout cache is keyed on the addresses of `Keywords` and `SplitterOptions`, not on their content
`editor/code_editor.rs:740-743`, `documents/sql_editor.rs:1160-1163` and `:1198`

**What is wrong.** `style_key` hashes `keywords as *const Keywords as usize` and `splitter as *const SplitterOptions as usize`.

- The SQL editor replaces `self.keywords` in place when the session changes (`self.keywords = Keywords::new(...)`), so its address stays the same.
- `splitter` is a local clone made each frame (`dialect.splitter_options().clone()`), so its address is a stack slot.

**Failure scenario.** Open an editor with no connection (base keywords), type a PostgreSQL script, then connect to PostgreSQL or switch to MySQL. `LayoutKey` is unchanged, so the view keeps the old galley. Dialect keywords stay uncoloured, and `#` comments or backtick names keep the old dialect's colours, until the text is edited.

If the stack address ever moves between frames (a different call depth), the key changes every frame instead, and the whole buffer is tokenized and laid out every frame.

**Suggested fix.** Give `Keywords` a content id: a hash or generation computed in `new`. Hash `SplitterOptions` by value, or use the dialect's id. Never hash pointers. Add a test that swaps the keywords and checks that the galley is rebuilt.

### [MEDIA] `/*csv*/`-style text results include the hidden ROWID column
`results/mod.rs:315-326`, `results/text_formats.rs:296-319` (`TextResult::spawn` → `by_hint`), `providers/oracle/src/driver.rs:424-428`

**What is wrong.** `push_decorated` passes the raw `ResultSet` to `TextResult::spawn`, which writes `set.columns` and every cell. The grid, the chart and the compare view leave internal columns out (`visible_columns`, `shown_ordinals`, `without_hidden`). The text formats do not.

**Failure scenario.** On Oracle, `/*insert*/ SELECT * FROM emp` is rewritten with a hidden ROWID. The text tab then shows an extra `ROWID` column, and the generated INSERT statements name `ROWID`, so they fail when run. CSV, JSON and fixed-width output also carry the extra column.

**Suggested fix.** Write the text from `set.without_hidden()` (or `project_shown`), in one place inside `TextResult::spawn`. Add a test with a hidden column.

### [MEDIA] Edit menu Paste reads the system clipboard on the UI thread
`editor/code_editor.rs:695` and `:1633-1638`

**What is wrong.** `EditorAction::Paste` calls `read_clipboard()`, which uses `arboard::Clipboard::new().get_text()`, synchronously inside `show`. The grid moved exactly this read to a background task (`grid_tools.rs:2313-2325`) because on X11 it can wait for the selection owner. That breaks the rule that the interface never blocks.

**Failure scenario.** On Linux/X11, when the clipboard owner is slow or hung (a frozen app, a remote session), choosing Edit → Paste or the context-menu Paste freezes the whole window until arboard times out.

**Suggested fix.** Share one background clipboard reader with the grid. The editor keeps a `Pending<Option<String>>` and pushes `Event::Paste` in the frame it lands. Remove `read_clipboard`.

### [MEDIA] Selection aggregates are computed on the UI thread over unbounded selections
`results/grid_tools.rs:704-745`, `results/aggregates.rs:42-97`, called from `footer_extras` (`grid_tools.rs:2899`) every frame

**What is wrong.** The cache avoids recomputing on identical frames. But every change to the selection (each Shift+Arrow or Shift+click) does three things synchronously:
- `selected_cells()` builds a `Vec<(row, col)>` of every cell;
- a `Vec<&Value>` is built over the same cells;
- `compute` formats every non-text value with `display()` for the distinct set, then sorts or selects the numbers.

**Failure scenario.** Click a row number and Shift-click 200,000 rows below on a 30-column result: about 6 million cells, with a String allocated per number or date. The window freezes for a noticeable time on each extension of the selection, and memory spikes. This is the same work the cycle 9 fix wanted kept out of per-frame paths, now done on each selection change.

**Suggested fix.** Compute the aggregates on a background task, cancelled when the selection changes, and show a spinner meanwhile. Alternatively, cap the cells summed and say so ("first N cells"). For the distinct set, hash values without formatting them (reuse `sort_key`/`KeyPart`).

### [MEDIA] The compare view rescans every diff row every frame when no row differs
`results/compare.rs:474-487`

**What is wrong.** `shown` is rebuilt when `self.shown.0.is_empty() && !self.rows.is_empty()`. With "Only differences" on (the default) and two identical results, the filtered list is empty by design, so the condition is true on every frame. All `self.rows` are walked and a new Vec is allocated per frame.

**Failure scenario.** Compare two equal results of 1 million rows (the most common outcome of a comparison). The view scans 1 million rows on every repaint, and keeps doing so while the user moves the mouse over it.

**Suggested fix.** Store `shown` as an `Option<(Vec<usize>, bool)>`, invalidated in `poll` and when the toggle changes, instead of using "empty" to mean "not computed".

### [BASSA] Compare: a key column missing on the right silently switches to positional comparison; left-side duplicate keys are not reported
`results/compare.rs:223-245` and `:273`

**What is wrong.** If any chosen key column has no right-side counterpart, `key_columns` is `None` and the diff compares rows by position, with no notice. `duplicates` counts only the right side.

**Failure scenario.**
- The user keys on `id`, but the right result aliased it as `ID2`. Rows are matched by position and reported as changed or one-sided, wrongly.
- The left side has three rows with key 1 and the right side one: two rows show as "only left" with no duplicate warning.

**Suggested fix.** Show a notice (localized) when the keys cannot be matched, and disable those keys in the menu. Count duplicates on both sides (`left_duplicates`, `right_duplicates`).

### [BASSA] The grid's icon-only Colors menu has no accessible name
`results/grid_tools.rs:1341-1350`

**What is wrong.** `ui.menu_button(RichText::new(ph::PALETTE)…)` labels the button with a Phosphor glyph only. `on_hover_text` is not an accessible name, so screen readers announce a private-use character. This breaks the rule that every widget has an accessible name.

**Suggested fix.** Name the response with `widgets::name_field(..., t("Grid_Colors"))`, or use the shared icon-menu helper if one exists.

### [BASSA] "Show the linked record" on a NULL foreign key does nothing
`results/grid.rs:1032-1036`, `results/referenced.rs:81`

**What is wrong.** `lookup_sql` returns `None` for a NULL key part, so `follow` returns `None` and the click is silently ignored.

**Suggested fix.** Write a footer message (a new localized key such as `Grid_ReferenceNull`), or disable the menu entry on NULL cells, with that reason on hover.

### [BASSA] A remembered virtual key applied without a session stores an unquoted table name
`results/grid_tools.rs:2684-2691`, `results/grid.rs:1044-1051`

**What is wrong.** `apply_remembered_key` runs once (`key_checked`). If the session is not found at that moment, `dialect` is `None`, and `qualified_name` becomes `table.table.clone()`: unquoted and without schema or catalogue. Later writes use that name once the session is back.

**Failure scenario.** A table named `Order Lines` in a non-default schema gets an UPDATE or DELETE on the wrong table, or a syntax error.

**Suggested fix.** Store the `SourceTable` and quote it when the writer runs, or defer the remembered key until a dialect is available (leave `key_checked` false).

### [BASSA] The value viewer cuts the hex dump at 64 KiB without saying so
`results/value_viewer.rs:280-283` and `:397`

**What is wrong.** `hex_dump` stops at 4,096 lines, but `text_cut` is only set for blobs over 512 KiB (`blob_cut`). Hex mode on a 100 KB blob shows 64 KiB with no "cut" notice.

**Suggested fix.** Return whether the dump was cut and include it in `text_cut`, so the existing `Grid_ValueCut` notice appears.

### [BASSA] The plan compare cache is keyed on an `Arc` address
`results/plan.rs:524-532`

**What is wrong.** `other_totals` is keyed by `Arc::as_ptr(other) as usize`. After "Clear pinned", or the eviction past 10 pins, a new pinned plan can be allocated at the same address and show the old totals (ABA).

**Suggested fix.** Give pinned plans a sequence id, or keep the `Arc` in the cache and compare with `Arc::ptr_eq`, which keeps the old allocation alive.

### [BASSA] Edit operations and drags copy the whole buffer as `Vec<char>` per key press or per frame
`editor/code_view/edit.rs:144, 192, 221, 525, 578`, `editor/code_view/widget.rs:782-797, 921, 949, 1129, 1141`

**What is wrong.**
- Enter, Backspace, Delete, Tab over lines, Shift+Tab, Copy, Cut, Left/Right, Home/End, Ctrl+D and adding a caret each collect `text.chars()` into a `Vec<char>` (4 bytes per char) and rebuild `Lines`, although the view caches `Lines` per revision (`self.lines(text)`).
- During an Alt+Shift box drag, `column_of` and `make_box` rebuild `Lines::new(chars())` every frame.

**Failure scenario.** On a 400 KB script each arrow key allocates about 1.6 MB, and a box drag does it every frame (about 60 times a second).

**Suggested fix.** Pass the cached `Arc<Lines>` and work on byte or char offsets through `CharIndex` and `Lines`. Collect chars only for the lines touched.

## Resolution

All 13 fixed, plus the files the audit did not read (read in full by the fixer): Load more goes through the edit gate and rows read during an Apply land after it; caches keyed on content, never on addresses; hidden columns left out of every text result; clipboard read in the background; large selection aggregates computed in the background; compare diff index cached and unmatched keys reported; editor edits work on the buffer without copying it; qualified names in INSERT text results; streamed JSON copy; plan texts follow the language.
