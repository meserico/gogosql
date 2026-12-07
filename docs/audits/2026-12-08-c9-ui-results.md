# Audit: Interface: results grid, compare, charts and viewers (cycle 9)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 9: crates/gogosql-ui/src/results/

Files read in full (Read tool, line ranges):
grid.rs 1-700, 700-1500, 1500-2547; grid_tools.rs 1-900, 900-1800, 1800-2700, 2700-3466;
copy.rs 1-352; column_filter.rs 1-708; compare.rs 1-659; value_viewer.rs 1-1002; chart.rs 1-560,
560-1099; mod.rs 1-664; text_formats.rs 1-467; file_io.rs 1-285; aggregates.rs 1-159;
cards.rs 1-337; geometry.rs 1-735; map_tiles.rs 1-285; plan.rs 1-633; plan_graph.rs 1-645;
record_view.rs 1-219; referenced.rs 1-343; statistics.rs 1-215. Nothing skipped.

Cycle 4 fixes re-checked and still holding: background reads dropped on a new result
(`on_new_result`), cached top values / heat ranges / rule tints / find matches, referencing filter
refusing partial keys (with test), Replace re-checking the remembered match (with test), deleted
rows never edited (`can_edit_cell`), clipboard read on a task, localized "Tab" separator,
descriptions read in 1000-value batches for every row, referencing walk over every table and its
failure state, keyed index in `restore_pending`, header Move skipping hidden columns (with test);
linear bounded `pretty_xml`, full-value blob compare and keys, LOWER only on text columns with
casts for others, linked record via `with_read_connection`, tolerance diff after drag end, cached
JSON search, cached geometry projection, record-view preview, `show_rows` messages, capped text
tab, valid empty IN lists, quoted WHERE preview names, chart/plan exports through `file_io`,
`plan_graph::weight` removed, full-blob distinct, unique JSON names, bounded `read_limited`,
non-finite geometry points dropped, right-only compare columns, NaN equal with tolerance, SVG
control characters replaced.

## Summary: 1 alta, 2 media, 10 bassa

### [ALTA] Edits landing from background reads during an Apply are marked as written but never saved
`crates/gogosql-ui/src/results/grid_tools.rs:2168-2186` (file load), `:2242-2248` and `:2286-2289`
(clipboard paste), `crates/gogosql-ui/src/results/grid.rs:663-692` (`mark_applied`)

Every interactive edit path checks `applying` (`editable = is_editable() && !applying`,
`can_edit_cell`), but the two edits that arrive later from background tasks do not:
- "Load from file" checks only `target_valid` before `checkpoint()` + `set_value`;
- "Paste as new rows" (`use_clipboard` -> `paste_rows`) checks nothing.

The Apply sent `pending_changes()` as they were when clicked. When it succeeds, `mark_applied`
rebuilds the rows from `self.value(row, c)` over every row id, so any change made in between is
folded into the "written" rows and `revert()` drops it from `changes`.

Failure scenario: pick "Load from file" on a blob cell with a large file (the read takes seconds,
up to 256 MiB), click Apply for other pending edits meanwhile. The file lands while `applying`,
`set_value` records it, Apply finishes, `mark_applied` shows the blob in the cell as applied,
nothing pending, "N changes applied". The database never received it; the user's data is
silently lost (same with a paste whose clipboard read finishes during the Apply).

Fix: one rule for task-delivered edits: if `applying` (or the grid is no longer editable), keep
the result waiting (re-poll after the apply ends) or refuse with a message; better, have
`mark_applied` take the exact `Vec<RowChange>` that was applied (or a snapshot memento taken at
Apply time) and keep any change made after it as still pending. Add a test that sets a value
between `pending_changes()` and `mark_applied()` and asserts it stays pending.

### [MEDIA] Result compare pairs rows wrongly when the key is not unique
`crates/gogosql-ui/src/results/compare.rs:237-257`

The right side is indexed with `right_index.entry(key).or_insert(i)`: only the first right row of a
key is reachable. Every left row with that key matches that same right row, and the other right
rows with the key are reported "only right".

Failure scenario: compare two identical results keyed on a non-unique column (the user picks
"customer_id" in "Key columns", or the engine key of a joined result): left `[k1:a, k1:b]`,
right `[k1:a, k1:b]` gives `Same`, `Changed (b vs a)`, `OnlyRight (k1:b)`: three differences for
identical data. Wrong results, and the summary counts are wrong.

Fix: index the right rows as `HashMap<key, VecDeque<usize>>` and pop one per left match (pair the
n-th duplicate with the n-th), so duplicates pair in order; leftovers are only-left/only-right.
Optionally warn in the toolbar when the chosen key is not unique. Add a test with duplicate keys.

### [MEDIA] The chart draws one shape per row with no bound: a large result freezes the window
`crates/gogosql-ui/src/results/chart.rs:496-610` (layout), `:616-674` (`paint`),
`crates/gogosql-ui/src/results/grid_tools.rs:2927-2936` (projection)

`show_chart_view` projects (clones) every row of the view, and `layout` emits one `Rect` per row
and series (bars), one `Circle` per point (scatter), one vertex per row (lines/areas). The scene
is cached, but `paint` re-adds every shape (and re-collects every line's points) on every frame,
and every wheel tick changes `zoom` and lays the whole thing out again on the UI thread.

Failure scenario: "Load all" on a 2-million-row result, switch to Chart: millions of rects are
tessellated per frame and the copy doubles the memory of the result; zooming re-lays out millions
of shapes per wheel event. The interface stalls (rule 4: no heavy per-frame work).

Fix: decimate in `layout`: bucket rows into at most ~2x the plot width in pixels (min/max per
bucket for lines/areas, aggregated bars or a "too many categories" message, a sample for
scatter), project only the visible zoom window, and build the scene once into an `Arc<Mesh>` /
cached `egui::Shape` list so paint is a cheap clone. Project only the X and Y columns instead of
cloning every column of every row.

### [BASSA] "Add condition" does not refresh the view and starts on column 0 with `= ''`
`crates/gogosql-ui/src/results/grid_tools.rs:927-938`, `:1977`

The button pushes an enabled `Eq ""` condition on column 0 without setting `changed`, so the view
is not rebuilt: the bar shows an active condition the rows do not reflect until something else
changes, at which point nearly every row disappears (`= ''` matches only empty text). Column 0 can
be an internal hidden column (a ROWID), which the column combo does not even list. "Filter on this
column" (`FilterColumn`) has the same `= ''` effect immediately.

Fix: add new conditions disabled until a value is typed (or treat an empty value as "no
condition" in `compile`/`where_sql` for operators that take a value), pick the first shown
column, and set `changed`.

### [BASSA] Column manager's Move up / Move down can swap with a hidden or filtered-out column
`crates/gogosql-ui/src/results/grid_tools.rs:1172-1185`, `:1202-1205`

The side panel swaps `order[pos]` with `order[pos ± 1]` even when that neighbour is hidden by the
user, internal, or filtered out by the column search, so the click looks like a no-op. Cycle 4
fixed this for the header menu (`move_column`) but not here, so the rule lives in two places.

Fix: route the side panel buttons through `move_column` (one owner of the rule), or move to the
next listed neighbour.

### [BASSA] Paste as new rows splits quoted spreadsheet cells
`crates/gogosql-ui/src/results/grid_tools.rs:494-499`

`parse_tsv` splits on `lines()` and `'\t'` only. Spreadsheets put a cell holding a line break or tab
in double quotes (`"a\nb"`), so one row with such a cell becomes two broken rows with a stray `"`.

Fix: parse TSV with quote handling (the CSV reader of `gogosql_transfer` with a tab delimiter, or
a small quote-aware splitter), with a test.

### [BASSA] Compare: tolerance treats equal infinities as different; diffs are never cancelled
`crates/gogosql-ui/src/results/compare.rs:80-84`, `:310-332`

With a tolerance, `inf` vs `inf` gives `(inf - inf).abs() = NaN <= tol` = false: equal values are
marked changed (without a tolerance they compare equal). Each refresh also starts a raw
`std::thread` computing the full diff; earlier runs keep running to the end after their receiver
is dropped (toggling a few "Ignore" boxes on a large compare runs several full diffs at once), and
the work bypasses the task service the rest of the area uses.

Fix: `x == y || (x - y).abs() <= tolerance || both NaN`; run the diff with `state.spawn` and a
cancellation token checked per row block, dropping the previous `Pending` on refresh.

### [BASSA] Geometry viewer clones every projected line on every frame
`crates/gogosql-ui/src/results/value_viewer.rs:831-845`

The projection is cached (cycle 4), but `painter.add(egui::Shape::line(pts.clone(), …))` copies
every part's points each frame, and the dots are re-added point by point. For a detailed
polygon this is tens of thousands of points allocated per frame.

Fix: cache the finished shapes (`Vec<egui::Shape>` or a tessellated `Arc<Mesh>`) in
`GeometryDrawing` and add clones of those (`Shape::Mesh(Arc)` is a cheap clone).

### [BASSA] Fixed egui ids shared by every instance
`crates/gogosql-ui/src/results/chart.rs:818` (`"chart_x"`), `plan.rs:510` (`"plan_compare"`),
`plan.rs:543` (`"plan_cmp_totals"`), `referenced.rs:240` (`("referenced_fields", index)`),
`value_viewer.rs:885,902` (`"value_viewer_map_settings"`, `"map_settings_grid"`),
`cards.rs:124` (`"result_messages"`)

Two editors docked side by side, both showing a chart (or a plan compare, or a linked-record
window), use the same ids: egui reports "double use of id" and the combo popups / scroll states
are shared between them.

Fix: salt each id with the owner's id (`self.id.with(...)` / `ui.id().with(...)`), as the grid
already does for its own widgets.

### [BASSA] Saved filters menu clones the whole preferences every frame while open
`crates/gogosql-ui/src/results/grid_tools.rs:952-958`

`prefs::snapshot()` clones the entire `Prefs` (every saved filter of every table, virtual keys,
map settings…) on every frame the menu is open, just to read one table's list.

Fix: read under the lock: `prefs::get().filters.get(&key).cloned()` (or cache it with the prefs
revision counter).

### [BASSA] Sorting from the header menu keeps a selection that now covers other rows
`crates/gogosql-ui/src/results/grid.rs:1744-1751` versus `:1665-1673`

A header click clears the selection after changing the sort; "Sort ascending / descending / Clear
sort" from the header menu do not. The selection stores view positions, so after the re-sort it
covers different rows; Delete row, Set value, Copy act on rows the user did not pick.

Fix: one helper `set_sort(Option<(usize,bool)>)` that sets the sort, marks the view dirty and
clears the selection, used by both paths.

### [BASSA] A re-run drops grids with open cursors without closing them
`crates/gogosql-ui/src/results/mod.rs:204-219`, caller `documents/sql_editor.rs:360`

`clear_unpinned` drops grid tabs without `close_cursor`. The session closes its cursors on its next
execution, which covers the usual case, but when the editor was pointed at another connection
before re-running, the old session's server-side cursor (and the read transaction or locks it
holds) stays open until that session runs something else.

Fix: call `tab.close_cursor(state)` for each dropped grid (pass `state` to `clear_unpinned`), the
same way the close button and `close_cursors` do.

### [BASSA] Small cleanups
- `crates/gogosql-ui/src/results/mod.rs:34-35`: the doc comment "The text format a `/*csv*/`-style
  comment asked for…" sits on `grids()` (two comments run together); `TextHint` below has none.
- `crates/gogosql-ui/src/results/plan.rs:104-105`: `t(…).to_string().to_string()` allocates twice.

## Resolution

12 fixed, 1 not a defect: one gate (`accepts_edits`/`begin_edit`) for every edit path, and an Apply snapshot so only what was sent is marked applied (edits landing during an Apply stay pending); compare pairs duplicate keys in order and reports them; charts are bounded (min/max buckets, scatter cap, grouped pie slices) with a notice and shapes built once; empty conditions filter nothing; quoted TSV paste; cancellable diffs; geometry mesh cached; sort clears the selection; dropped grids close their cursors. The fixed-id finding does not apply: egui 0.38 salts ids with the parent Ui id.
