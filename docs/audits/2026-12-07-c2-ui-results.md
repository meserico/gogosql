# Audit: Interface: results grid, charts, plans (cycle 2)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 2: crates/gogosql-ui/src/results/

Files read in full: mod.rs, aggregates.rs, cards.rs, chart.rs, column_filter.rs, compare.rs, copy.rs,
file_io.rs, geometry.rs, grid.rs, grid_tools.rs, map_tiles.rs, plan.rs, plan_graph.rs,
record_view.rs, referenced.rs, statistics.rs, text_formats.rs, value_viewer.rs (all 19 files).
Cycle-1 fixes checked: column filter quoting / LIKE escaping / linear matcher / compiled filter,
chart projection cache, bounded tile LRU with retry, file I/O and image decode off the UI thread,
`in_list` hashing, cached WHERE preview: all present and correct. One leftover of the "case"
finding is reported below (#5).

## Findings

**Summary**: 4 alta, 8 media, 14 bassa

### [ALTA] "Load more" shifts the row indices of new rows: their edits become UPDATEs of the loaded rows
`crates/gogosql-ui/src/results/grid.rs:166-175` (`append_rows`), button at `grid_tools.rs:2394-2411`, caller `documents/sql_editor/studio.rs:1142`

Inserted rows are addressed as `originals + i`, and `changes` / `deleted` / undo mementos /
`editing` are keyed by that index. `append_rows` grows `result.rows.rows` without remapping, and
the Load more / Load all buttons stay enabled while edits are pending. Scenario: a result cut at
100 rows, the user clicks Add row and types into row 100 (`changes[100]`), then clicks Load more.
Row 100 is now the 101st row read from the server, so `pending_changes()` emits an **Update** of
that real row with the values typed for the new row (and no Insert). Apply overwrites real data.
The fallback path (no cursor: `studio.rs:1160-1163` → `set_result` → `revert()`) silently drops
every pending edit, although `docs/features/results-and-data-editing.md` says "the rows already
shown, and their edits, stay".
Fix: restructure the row address into one type (for example `enum RowRef { Read(usize), New(usize) }`)
used by `changes`, `deleted`, `Memento`, `editing`, `view`, so appending read rows cannot touch new
rows. Until then, disable Load more/Load all while `pending_count() > 0` (with the reason in the
tooltip), and never let the rerun path drop edits silently. Add a test: add row, edit, append_rows,
check `pending_changes()` is one Insert.

### [ALTA] An invalid "Date format" preference panics the whole app on the next repaint
`crates/gogosql-ui/src/results/grid_tools.rs:2460-2463` (`display_with`), field at `workspace/pref_sections.rs:267`

`d.format(&ext.date_format).to_string()` with chrono 0.4.45: an invalid specifier (`%Q`, or a
trailing `%` while the user is still typing `%Y-%`) makes `Display` return `fmt::Error`, and
`ToString` panics ("a Display implementation returned an error unexpectedly"). The grid calls it
for every visible DateTime cell every frame, so typing in Preferences with a result open crashes
GoGoSql. Fix: validate once when the setting changes (`StrftimeItems::new(fmt)` and reject any
`Item::Error`), cache the parsed items, and format with `write!` into a `String`, falling back to
the plain text on error. Show the field as invalid in Preferences. Add a unit test with `"%Q"`.

### [ALTA] Chart Y-axis tick loop never ends with infinite values or a step below the values' precision
`crates/gogosql-ui/src/results/chart.rs:388-413`

`value()` passes `Float(inf)` (PostgreSQL `'Infinity'`, DuckDB/SQLite inf, a `Decimal` such as
`1e400`) through. Then `hi = inf`, `nice_step` returns 1.0, `hi = ceil(inf) = inf`, and
`while tick <= hi + step * 0.5 { …; tick += step }` loops forever, pushing a Line and a Text per
iteration: the UI thread hangs and memory grows until the process dies. The same happens in a
scatter (where `lo`/`hi` are the data's own min/max) of values near 1e17-1e18 (nanosecond
timestamps, snowflake ids) whose range gives a step under half an ulp: `tick += step` no longer
changes `tick`. Fix: drop non-finite values from the range, and generate ticks by index
(`for i in 0..=n { let tick = lo + i as f64 * step; }` with `n` capped, for example 50). Add a test
laying out a chart with `f64::INFINITY` and with `[1e18, 1e18 + 64.0]`.

### [ALTA] The grid sort comparator is not a total order: `sort_by` can panic on mixed or NaN data
`crates/gogosql-ui/src/results/grid.rs:627-630`, `grid.rs:1764-1792` (`compare_values`), `aggregates.rs:67`

Since Rust 1.81 `slice::sort_by` may panic when the comparison is not a total order. `compare_values`
maps NaN to `Equal` with everything, and mixes numeric and text comparison: with SQLite (a column
can hold `10`, `'9'` and `9`) it gives `Int(10) < Text("9") == Int(9) < Int(10)`, a cycle. A NaN
in a PostgreSQL `float8` column has the same effect. Clicking the column header can then panic the
app; at best the order is inconsistent. `aggregates::compute` sorts `f64` with
`partial_cmp().unwrap_or(Equal)` (same issue with NaN). Fix: rank values by kind first
(NULL < numbers < dates < text < bytes), compare numbers with `f64::total_cmp`, and compare text
with a cached key; use `total_cmp` in the median. Add a test sorting `[Int(10), Text("9"), Int(9),
Float(NaN)]`.

### [MEDIA] Text =, ≠, <, >, IN, BETWEEN ignore case in the grid but not in the WHERE written from them
`crates/gogosql-ui/src/results/column_filter.rs:184-197` (`cmp`) vs `:295-314`

The cycle-1 fix made LIKE / contains / starts / ends case-insensitive on both sides. For text
cells `cmp` still lowercases both sides, but `sql()` writes `col = 'abc'`, `col IN (…)` and
`BETWEEN` without `LOWER`. On PostgreSQL, Oracle, SQLite and DuckDB, "Use the column filter as
WHERE" in the data editor returns other rows than the grid showed (`name = abc` keeps `ABC` in
the grid and not on the server). Fix: make one rule own it. Either compare text exactly in the
grid, or write `LOWER(col) = LOWER(…)` for non-numeric columns. Update the feature document, which
today mentions only the text tests.

### [MEDIA] Selection aggregates, grouping and find highlight are recomputed every frame
`grid_tools.rs:2371-2376` (`footer_extras`), `:776-779` (side panel), `:825` (`group_rows`), `:1066-1088` (`is_find_match`)

The footer computes `aggregates::compute` over every selected cell on every frame, as soon as more
than one cell is selected. That means a `Vec<&Value>`, a `HashSet<String>` of `display()` of
every cell, and a sort for the median. A shift-click from the first to the last row number of a
100k × 20 result runs about 2M formats and allocations per frame, so the grid becomes unusable.
The Grouping panel rebuilds `group_rows` over the whole view (with `String` keys) every frame. The
find highlight runs `full_text` + `to_lowercase` of each visible cell **and** lowercases the
needle again for each cell, every frame. Fix: cache the aggregates keyed by (selection,
view_generation, edit revision), the groups keyed by (group columns, view_generation), and the
lowercased needle. Or compute large aggregates on a background task.

### [MEDIA] Find next / Replace all build a vector of every cell of the view
`crates/gogosql-ui/src/results/grid_tools.rs:1090-1101`, `:1144-1150`

`find_next` collects `(view_row, row, col)` for **every** cell, then filters it into a second
vector, on each Enter press. On 1M rows × 30 columns that is 30M tuples (about 720 MB) on the UI
thread. Fix: iterate lazily from the current position (forward or backward) and stop at the first
match. Replace all can filter without the intermediate collect.

### [MEDIA] Load / Save to file apply to a (row, column) captured before the dialog
`crates/gogosql-ui/src/results/grid_tools.rs:1792-1830`

The row index is captured when the menu is clicked. The file dialog and the background read can
take seconds. Meanwhile `mark_applied` (rows removed and renumbered), `set_result` (another data
editor page or a rerun), undo (inserted rows dropped) or `append_rows` (#1) change what that index
means. The only check is `row < self.total_rows()`, so the loaded bytes are written into another
record as a pending change, or "Save to file" writes another cell's value. Fix: capture the row's
key values (or a generation counter bumped by every row-set change) and drop the result, with a
message, when the row no longer matches.

### [MEDIA] Undo checkpoints clone the whole edit state, 200 deep
`crates/gogosql-ui/src/results/grid_tools.rs:380-390`

Each `checkpoint()` clones `inserted`, `changes` and `deleted` completely, and `remove(0)` shifts
the vector. After pasting 50k rows, each later single-cell edit clones all 50k rows again, and up
to 200 copies are kept: memory grows to hundreds of MB. Fix: store a command-style delta in each
memento (the cells, rows and deletes the action changed, with their previous values), or cap the
history by bytes. Use a `VecDeque`.

### [MEDIA] Plan diagram and flame graph lay out the whole tree again every frame, in O(n²)
`plan_graph.rs:44-84` (`leaves` is recomputed for each node), `:124-157` (`weight` recursion inside `best`), `:311-317` (`boxes.iter().find` per edge), `:401-492`; `plan.rs:434` (`PINNED.lock().clone()`)

`diagram()` and `flame()` recompute `layout`, `heaviest_path`, `total_own` and `max_rows` on every
frame. `leaves()` and `weight()` recurse again from each node, and finding each edge's parent is a
linear scan: quadratic per frame. Large SQL Server or Oracle plans (thousands of operators) make
the tab stutter. The Compare mode also clones all pinned plans (up to 10, with their native XML
documents) every frame. Fix: cache the layout, the heaviest path and the totals in `PlanView`
(the plan does not change). Compute `leaves` and `weight` bottom-up once, and index the boxes by
path. Borrow the pinned list under the lock instead of cloning it.

### [MEDIA] The value viewer does all its preparation on the UI thread, with no size cap
`crates/gogosql-ui/src/results/value_viewer.rs:61-107`, `:316-333`

`ValueViewer::new` runs when the user double-clicks a cell. It computes `full_text` (full hex of a
blob: a 200 MB blob becomes a 400 MB `String`), parses JSON twice (`pretty_json`, then again for
`tree`), pretty-prints XML, and copies the blob for the image thread. Only the image decode moved
off the thread in cycle 1. The Text mode then hands the whole string to a `TextEdit`, which lays
it out. Fix: build the representations lazily per mode on a background task. Cap the text and hex
shown (as `hex_dump` already does at 64 KiB) and offer Copy and Save for the full value. Parse
JSON once.

### [MEDIA] Result compare treats large integers as equal when they differ
`crates/gogosql-ui/src/results/compare.rs:31-47`

`equal` converts `Int` / `UInt` / `Decimal` to `f64` before comparing, even when the tolerance is
0. Ids above 2^53 that differ by less than one ulp count as "Same": for example 9007199254740993
vs 9007199254740992, or snowflake ids around 1.8e18 that differ by up to 128. Decimals with more
than 15 significant digits behave the same way. The compare result is wrong. Fix: compare
integers exactly, compare decimals as text after normalising (or with a decimal type), and use
f64 only when a tolerance > 0 is set.

### [BASSA] Plan views: unlocalized words and a colour outside theme.rs
`plan_graph.rs:94-109` (`"cost"`, `"rows"`, `"ms"` in `subtitle`, also in the SVG), `plan_graph.rs:481` (`Color32::BLACK`)

These break rule 1 (colours only from `theme.rs`) and the "every visible string is localized"
convention. Fix: add a theme token for the flame label text and localization keys for the
subtitle.

### [BASSA] Grid shortcuts are hard-coded instead of going through gestures.rs
`crates/gogosql-ui/src/results/grid.rs:1031,1038,1052-1075`

Ctrl+Z / Ctrl+Y / Ctrl+Shift+Z / Ctrl+F / Ctrl+H / Tab / F2 / Enter / Delete are read with
literal `KeyboardShortcut`s. They are not `AppCommand`s, they ignore rebinding, and they
duplicate `gestures::UNDO` and `gestures::FIND`. Fix: route them through `gestures.rs` and
commands aimed at the focused grid.

### [BASSA] Widgets without an accessible name in the grid tools
`grid_tools.rs:615` (`checkbox(&mut cond.enabled, "")`), `:647-659` (condition value fields), `:713` (filter name), `:915-919` (column manager ↑/↓ icon buttons), `:1182,1211` (find/replace fields), `:2321,2351` (advanced-copy separator and NULL text), `record_view.rs:127` (record editors)

Only hint text or nothing: a screen reader announces "edit text" or "check box". Fix: use
`widgets::name_field`, as `pref_sections.rs` does, and use `IconButton` with a tooltip key.

### [BASSA] `file_io::error_text` drops the message arguments, and duplicates `cards::error_text`
`crates/gogosql-ui/src/results/file_io.rs:40-54`, caller `admin/backup.rs:488`; also `file_io.rs:145,161` and `referenced.rs:189`

`coded_text` calls `t(key)` and ignores `message_arguments`. "Load from file" in Backup with a
file that is too large shows "GGS-GRID-0003: {0} is larger than {1} MB and was not loaded."
`reserve_free_path` returns uncoded `GgsError::other(e.to_string())`, and the linked-record
window shows `error.to_string()`. Fix: one helper (`cards::error_text` plus the code) used
everywhere, with coded errors.

### [BASSA] The numeric literal check accepts `inf` / `NaN`
`crates/gogosql-ui/src/results/column_filter.rs:277-278`

`"inf".parse::<f64>()` succeeds, so a numeric column filter `= inf` writes `col = inf` unquoted:
an identifier, which fails or compares with another column. Fix: also require `is_finite()` and
ASCII digits.

### [BASSA] Record view commits an edit on Escape
`crates/gogosql-ui/src/results/record_view.rs:140-143`

`lost_focus` always commits, whereas the grid's editor cancels on Escape (`grid.rs:1383-1388`). Fix:
share the grid's commit/cancel helper.

### [BASSA] Per-frame clones and allocations in the result views
`grid.rs:1109,1116` (all columns and `ExtendedSettings` cloned each frame), `grid.rs:1451-1458` (screen-reader text formatted eagerly for every visible cell each frame), `grid_tools.rs:696` (`prefs::snapshot()` each frame in the filter bar), `value_viewer.rs:466` (`prefs::snapshot()` each frame), `grid_tools.rs:2009` (referencing list cloned each frame), `compare.rs:214,271-286` (counts, columns clone, map each frame), `mod.rs:441,540` (tab titles and "compare with" lists rebuilt each frame), `record_view.rs:77`

These break rule 4. Fix: borrow, move the `format!` into the `widget_info` closure, and cache what
changes rarely.

### [BASSA] Misplaced or merged doc comments
`mod.rs:183-184` (doc of `clear_unpinned` on `close_cursors`), `grid.rs:162-165` (doc of `set_result` merged into `append_rows`), `grid.rs:710-711` ("Draws the grid…" on `poll_references`), `grid.rs:1794-1800` (doc of `parse_input` on `edited_value`), `copy.rs:1-4` (says gogosql-transfer is a stub)

Fix: move each comment to its function and drop the stale sentence.

### [BASSA] Opening the chart copies the whole result just to guess the axes
`grid_tools.rs:441-446` (`show_chart`), `:982-986` (chart button)

`project_shown` clones every row. `guess` reads 20 of them, and `show_chart_view` projects the
rows again on the next frame. Fix: guess from the columns and the first rows by borrowing.

### [BASSA] The tile URL is written to the log
`crates/gogosql-ui/src/results/map_tiles.rs:225`

User tile templates often carry an API key (`…?apikey=…`). The debug log keeps the full URL.
Fix: log the host and z/x/y only.

### [BASSA] Heatmap uses the light palette's token in every theme
`crates/gogosql-ui/src/results/grid_tools.rs:1268`

`crate::theme::LIGHT.data_bar_low` ignores the active palette. The value is the same today, but
a dark-theme change in `theme.rs` would not apply. Fix: pass `&Palette` to `cell_tint`.

### [BASSA] Quick filters lose values with commas, truncated bytes or the text "NULL"
`grid_tools.rs:1622` (clipboard values joined with `", "` then split on `,`), `:864-871` (group key from `display()`, so bytes are cut at 64 and shown with "…", and text `"NULL"` becomes IS NULL)

The filter then matches nothing or the wrong rows. Fix: keep the values as a list in `Condition`
(not one comma-joined string), and build group filters from the values themselves.

### [BASSA] "Referencing rows" writes `col = NULL` for a NULL key
`crates/gogosql-ui/src/results/grid_tools.rs:2051-2055`

This never matches. `open_referenced` (`:1948-1950`) writes `IS NULL`. Fix: share one condition
builder.

### [BASSA] XML copy can produce invalid XML
`crates/gogosql-ui/src/results/text_formats.rs:143-162`

Control characters (U+0000 to U+001F other than tab, LF and CR) are copied as is, which XML 1.0
forbids. Fix: drop them or encode them (for example as base64 with an attribute).

## Resolution

All 26 fixed. Pending new rows have stable ids, so Load more never moves their edits onto loaded rows (and a rerun carries edits over by key); date formats are validated once and invalid ones shown in red; chart ticks are bounded and ignore infinite values; one total `SortKey` order for every sort; one case rule for text filters in the grid and in SQL; cached aggregates, groups, plan layouts and compare state; lazy find; stale file targets dropped; undo capped by steps and cells; value viewer prepared in the background with a 1 MiB display cap; exact integer comparison; rebindable grid gestures; accessible names; coded file errors; quoted IN lists; `IS NULL` for referencing rows; XML-safe copy.
