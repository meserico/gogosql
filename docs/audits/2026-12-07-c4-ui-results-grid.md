# Audit: Interface: results grid (cycle 4)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 4: results grid (grid.rs, grid_tools.rs)

Read in full with the Read tool:
- `crates/gogosql-ui/src/results/grid.rs` lines 1-420, 421-840, 841-1260, 1261-1680, 1681-2100, 2101-2497 (all 2497).
- `crates/gogosql-ui/src/results/grid_tools.rs` lines 1-420, 421-840, 841-1260, 1261-1680, 1681-2100, 2101-2520, 2521-3035 (all 3035).

Earlier fixes re-checked and still holding (docs/audits/2026-12-07-c2-ui-results.md and the cycle-1 file): total `SortKey` order with `sort_by_cached_key` (grid.rs:695-702, 1885-1932), stable new-row ids `NEW_ROW_BASE` across Load more (grid.rs:83, 187-196), date-format items parsed once and invalid formats falling back (grid_tools.rs:2657-2737), cached aggregates/groups keyed by view generation (grid_tools.rs:574-606), lazy find walk (grid_tools.rs:1216-1258), undo bounded by depth and cells (grid_tools.rs:209-249), stale file targets refused by `rows_generation` (grid_tools.rs:1940-1999), accessible names on filter/find/advanced-copy fields, `IS NULL` for NULL keys (grid_tools.rs:2741-2751), screen-reader text built lazily (grid.rs:1518-1534), `prefs::snapshot()` only while the saved-filters menu is open.

## Summary: 0 alta, 4 media, 9 bassa

### [MEDIA] Grid background tasks are never cancelled when the result is replaced or the grid closes
`grid_tools.rs:352-361` (`on_new_result` clears `descriptions_read`), `grid.rs:236-238` and `:795` (`references_read` overwritten), `grid_tools.rs:2158` (`referencing`), `gogosql-core/src/tasks.rs:285` (`TaskHandle` has no `Drop` that cancels).
`Pending` does not cancel on drop. `on_new_result` simply drops the description reads (each runs a `SELECT … IN (1000 literals)` on the session); `set_result` resets `references_requested` so the next frame overwrites `references_read` with a new task while the old one keeps running; closing the tab/grid drops the "referencing tables" walk (up to 400 `table_definition` calls) without cancelling it. Only `referencing_window` cancels, and only when its window is closed.
Scenario: re-run a query on a big schema three times while "Show referencing" is reading: three catalogue walks keep the session busy (sessions serialize work), delaying the user's next query by seconds.
Fix: give the grid one owner of its tasks: cancel `descriptions_read`, `references_read`, `referencing`, `file_load` in `set_result`/`on_new_result` and in an `impl Drop for ResultGrid` (or make `Pending` cancel on drop, with an explicit `detach()` for the rare fire-and-forget case).

### [MEDIA] "Top values" submenu rescans the whole view every frame it is open
`grid_tools.rs:1615-1619` calling `top_values` (`:411-420`).
While the submenu is open egui redraws it every frame and `top_values` formats (`display`) and hashes every row of the view, cloning values into a `HashMap<String, …>`. With 1M rows that is ~1M string allocations per frame: the UI stalls while the menu is open (and the menu re-opens each frame the pointer moves).
Fix: cache the result in `GridTools` keyed by `(column, view_generation)`, like `groups()`/`selection_aggregates()`.

### [MEDIA] "Referencing rows" builds a partial or empty filter when a key column is not in the result
`grid_tools.rs:2198-2221`.
`filter_map` silently drops each FK column whose referenced column is not among the result's columns; the remaining conditions are AND-ed, and with none left `filter` is `""`. The table then opens filtered by part of the key, or not filtered at all, presented as "rows referencing this row".
Scenario: `SELECT name FROM customers` (no `id`), right click → Referencing → `orders`: opens all orders, not the customer's.
Fix: if any key column cannot be matched, do not open the table; show a message (`Grid_KeyNotInResult`, localized in all five files) and disable/explain the entry. Add a unit test.

### [MEDIA] "Replace" writes the remembered match without checking it still matches
`grid_tools.rs:1290-1296`, `:1260-1265`.
For `all == false` the target is `find.current`, kept from the last Find; it is filtered only for writability. If the needle (or match case / whole cell) changed since, the cell is still "replaced": with Whole cell it is overwritten with the replacement outright, otherwise `parse_input` may re-type the value, a checkpoint is pushed and "1 replaced" is shown.
Scenario: find `abc`, land on a cell, change the needle to `xyz` and tick Whole cell, click Replace: the `abc` cell becomes the replacement text.
Fix: filter the current target with `self.matches_needle(self.value(r, c))` too (and when it no longer matches, `find_next` first). Add a unit test.

### [BASSA] Heatmap ranges go stale after filtering or editing
`grid_tools.rs:1393-1407`; cleared only at `:1825`, `:508`, `:354`.
The min/max per heatmap column is cached forever, computed over the view of the first frame; filtering, sorting into a different view, or editing values does not refresh it, so colours no longer span the visible range (edited values beyond the old max all clamp to full colour).
Fix: key `heat_ranges` by `view_generation` (clear when it changes), as the other caches do.

### [BASSA] Keyboard and menu edit open an editor on a row marked deleted
`grid.rs:1100-1110` (F2/Enter), `:1582-1596` and `:1688-1691` (`CellAction::Edit`), `grid_tools.rs:1851-1858` (`MarkExpression`), versus `grid.rs:1652-1655` (double-click refuses deleted rows).
Three paths into the editor disagree; editing a deleted row stores a change that `pending_changes` then ignores (deleted wins), so the typed text silently vanishes.
Fix: one `can_edit_cell(row, c)` helper (writable, editable, not deleted) used by all paths and the menu's `cell_writable`.

### [BASSA] Clipboard read synchronously on the UI thread, failures silent
`grid_tools.rs:1763` (Quick filter from clipboard), `:1845` (Paste as new rows).
`arboard::Clipboard::new().get_text()` blocks the frame (on X11 it waits for the selection owner, up to its timeout) and an error leaves no message.
Fix: read through egui's paste event or on a background task; show `tools.message` on failure.

### [BASSA] Unlocalized label "Tab" in Advanced copy
`grid_tools.rs:2468`.
The separator choice "Tab" is a visible English word (the others are symbols). Fix: `t("Copy_SeparatorTab")` in all five resource files.

### [BASSA] Silent limits: referencing walk stops at 400 tables, descriptions read for the first 5000 rows / 1000 values
`grid_tools.rs:2879`, `:2067-2074`.
Tables past the 400th are never searched and the window says "No referencing tables"; rows past 5000 (after Load more) never get a description. Nothing tells the user.
Fix: per the project rule, remove the limits (stream the walk, batch the IN lists in chunks of 1000 and read descriptions again when rows are appended), or at least report the cut in the window/footer; document in `docs/features/results-and-data-editing.md`.

### [BASSA] A failed referencing read shows "No referencing tables"
`grid_tools.rs:2032-2040`, `:2177-2181`.
On `Err` the task is taken but `referencing_found` stays `(empty, row)`, so the window claims nothing references the row. Fix: on error close the window (the error is already notified) or show an error line.

### [BASSA] restore_pending searches rows linearly per edit
`grid.rs:492-519`.
`find` scans every row for every saved update/delete: O(edits × rows) on the UI thread at each page change or `reload_keeping_edits`. 5000 edits on a 200k-row reload is 10^9 comparisons. Fix: build a `HashMap<Vec<&Value>, usize>` over the key columns once (values hash via their sort/display key).

### [BASSA] Per-frame allocations in cell drawing
`grid_tools.rs:433-452` (`visible_columns` allocates and is called several times per frame: `table`, `keyboard`, `selection_aggregates`→`selected_cells`), `:1387-1392` (`cell_tint` formats `display(v)` for every colour rule for every visible cell every frame), `:1185-1201` (find match lowercases each visible cell each frame while the bar is open), `grid.rs:1325` (`engine_type_name.to_lowercase()` per header per frame).
Fix: cache visible columns keyed by `table_generation`; pre-match colour rules on the `Value` (store the rule value as `Value` or cache per row by `view_generation`); cache lowercased type names with the columns.

### [BASSA] Header "Move left/right" can look like a no-op
`grid_tools.rs:1809-1817`.
The swap happens in `tools.order`, which still contains hidden columns and ignores pinning, so moving a column next to a hidden one swaps with the hidden one and nothing visibly moves. Fix: move within the visible order (skip hidden columns), as the column manager would show it.

## Resolution

All 13 fixed, plus the two backup findings of the first results pass: `Pending` cancels its work when dropped unless detached (one owner of the rule); cached top values; referencing rows never open with a partial or empty filter; Replace re-checks the match; one edit-permission helper; background clipboard read; no silent limits on descriptions or the referencing walk; hashed restore of pending edits; cached visible columns and tints; backup tools stopped on a status error and bounded log lines.
