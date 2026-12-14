# Audit: Interface: results, workbench, widgets, coverage pass (cycle 17)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 17 coverage pass 2: results/, workbench/, gestures (crates/gogosql-ui/src)

## Summary: 1 alta, 6 media, 13 bassa

## Coverage

Read in full with the Read tool (test modules skipped):
- `results/grid_tools.rs` 1-3397
- `results/chart.rs` 1-1167, `value_viewer.rs` 1-1054, `geometry.rs` 1-534, `column_filter.rs` 1-516, `compare.rs` 1-607, `mod.rs` 1-668, `plan.rs` 1-665, `plan_graph.rs` 1-554, `text_formats.rs` 1-411, `cards.rs` 1-343, `referenced.rs` 1-266, `map_tiles.rs` 1-257, `file_io.rs` 1-217, `aggregates.rs` 1-185, `statistics.rs` 1-230, `record_view.rs` 1-208
- `gestures.rs` 1-216
- `workbench/menus.rs` 1-162, `mod.rs` 1-288, `param_prompt.rs` 1-174, `prefs.rs` 1-659, `query.rs` 1-63, `templates.rs` 1-267
- Spot reads to verify findings: `gogosql-data/src/session.rs` 879-914, 2291-2410; `documents/sql_editor.rs` 370-400; `documents/sql_editor/studio.rs` 1095-1125; `providers/oracle/src/driver.rs` 415-435; `gogosql-abstractions/src/execution.rs` 351-368; `workspace/safety.rs` 402-404

- `workspace/pref_sections.rs` 1-1046 (its small `import_tests` module included), `workspace/connection_form.rs` 1-634, `workspace/url.rs` 1-326, `workspace/keymap.rs` 1-297, `workspace/menus.rs` 1-340
- `widgets.rs` 1-802

Nothing in the assigned area is left unread (test modules skipped).

Earlier fixes checked in the files read: undo history bounded by depth and cell budget; `CellTarget` generation checks for file load/save; file reads waiting for a running Apply; clipboard read off the UI thread; aggregates offloaded past `INLINE_CELLS`; find cache and rule-tint cache bounded by `CELL_CACHE_LIMIT`; `display_with` / `cell_text` now cut through `display_prefix` (the cycle-16 grid finding is fixed for the grid cell path); chart sampling (min/max buckets, scatter and pie caps); value viewer preparing off-thread with caps; geometry decoders bounded (`Reader::count`); tile cache LRU and host-only logging; `read_limited` bounded; plan layout computed once. No regressions found in them.

### [ALTA] `/*csv*/`-style hinted results are silently cut at the row limit and leak the server cursor
`results/mod.rs:315-327` (`push_decorated`) turns a `ResultSet` with a format hint into `ResultContent::Text` through `text_formats::TextResult::spawn` (`text_formats.rs:294-323`). The run that produced it asks for `keep_cursor: true` and `max_rows: effective_row_limit(...)` (`documents/sql_editor.rs:383-388`). So:
- the text holds only the first `max_rows` rows; neither `TextResult` nor `cards::text_result` (`cards.rs:144-205`) looks at `set.rows.is_truncated`, so nothing tells the user the CSV/JSON/INSERT text is partial;
- `set.rows.cursor` is dropped with the `ResultSet`: `ResultTab::close_cursor` (`mod.rs:95-103`) only closes cursors of `ResultContent::Grid`, so the server cursor (and on some engines the open transaction/snapshot it holds) stays open until the session closes.
- Failure scenario: `/*csv*/ SELECT * FROM orders` on a 50 000-row table with the default 1 000-row limit. The text tab shows 1 000 CSV lines, the user copies it as the full export, and the PostgreSQL connection keeps a cursor (and its snapshot) open for the rest of the session.
- Fix: one rule in `push_decorated`: when the set carries a cursor, hand the session and cursor to `TextResult::spawn`, which reads the remaining rows through the cursor in its background thread (streaming them into the writer) before finishing, then closes the cursor; without a cursor but `is_truncated`, show a `Results_TextTruncated` warning in `cards::text_result` with the row count. In every case close the cursor (move `close_cursor` to work on any tab that still owns a `RowStore` cursor). Add a UI test.

### [MEDIA] Single catalogue reads take no cancel token: an MCP deadline (or a closed window) cannot stop a slow `roots` / `children` / `table_definition`
`gogosql-data/src/session.rs:2291-2410`: `roots()`, `children()` and `table_definition()` all go through `with_reader` (`session.rs:879-892`), which waits with `enter_bounded()` and registers no cancel with the driver. Only `find_objects_cancellable` uses `with_reader_cancellable` (`session.rs:896-914`), which already does both (`enter(cancel)` and `register_cancel`).
Callers that hold a token but cannot pass it: MCP `list_objects` / `browse` / `describe_table` / `er_diagram` (`workspace/mcp_tools/ops.rs:194-219, 268, 1058, 1327`), the grid's referencing walk and descriptions (`results/grid_tools.rs:3241, 3325, 3350, 3381`: they check `cancel` only between reads), schema compare.
- Failure scenario: an MCP client calls `describe_table` on SQL Server while a DDL lock blocks `sys.columns`. The per-call 300 s deadline fires, the client gets its timeout, but the catalogue read keeps the session's connection until the lock clears; every later editor action on that session queues behind it. The same happens to "Referencing" in the grid: closing the window cancels the token, but the current `table_definition` runs to its end.
- Fix (design): add `roots_cancellable(&CancellationToken)`, `children_cancellable(node, cancel)` and `table_definition_cancellable(node, cancel)` on `Session`, routed through `with_reader_cancellable` (the cache lookups stay first, so a cached answer costs nothing); make the existing three thin wrappers passing `CancellationToken::none()`, exactly as `find_objects` wraps `find_objects_cancellable`. No provider trait change is needed: the driver-level cancel is registered by `with_reader_cancellable`, and the catalogue code keeps its signatures. Then pass the token everywhere one exists: `all_tables`, `referencing_tables`, `describe` in `grid_tools.rs`; the MCP ops (`c.cancel()`), `compare_live_with`, the transfer endpoint's `table_definition`/`roots` (`gogosql-transfer/src/endpoint.rs:20-73`, add a token parameter). Map a cancellation under an MCP deadline through `c.deadline.stopped` like the other tools. Add a session test with the testing provider: a blocked `table_definition` returns `Cancelled` once its token is cancelled, and the connection is usable afterwards.

### [MEDIA] Find / Replace All scan every cell on the UI thread, allocating the full text of each
`results/grid_tools.rs:1486-1528` (`find_next`) and `1547-1559` (`replace(true)`) walk `view.len() × visible.len()` cells on the frame thread; each test (`matches_needle`, 1429-1446) builds `full_text(value)` (a full copy of the cell) and, without Match case, `to_lowercase()` of it (a second copy). `find_next` also does `self.view.iter().position(...)` (O(rows)) to find the current match.
- Failure scenario: 500 000 rows × 20 columns with a JSON column of a few KB per row, search for a text that is absent. One click on Find next runs 10 million cell tests and allocates gigabytes before returning; the window freezes for many seconds (Replace All the same). This breaks rule 4 and the "interface never blocks" convention; the aggregates already move to a thread past `INLINE_CELLS`.
- Fix: test cells without copying: borrow `Value::Text` (`display_prefix(value, usize::MAX)` already returns a borrowed `Cow`), and for case-insensitive search use a lowercase-free matcher (ASCII fast path with `eq_ignore_ascii_case` windows, fall back to `to_lowercase` only for non-ASCII). Past a cell budget (reuse `INLINE_CELLS`), run the scan as a background job over the shared `Arc<RowStore>` plus the copied edits of the view (as `CellSource` does), cancelled when the needle or the view changes, and show a spinner in the find bar. Keep the position of the current match as a view index so `position` is not needed.

### [MEDIA] `workbench::query::run` ignores the user's statement timeout (always 60 s)
`workbench/query.rs:22-30` builds `ExecutionOptions { max_rows, stop_on_error, ..Default::default() }`; `ExecutionOptions::default()` sets `command_timeout_seconds: 60` (`gogosql-abstractions/src/execution.rs:44`). The editor's own run uses `crate::workspace::safety::timeout_seconds(state)` (`documents/sql_editor.rs:385`, `safety.rs:402-404`).
Callers: "Load more"/"Load all" re-run without a cursor (`documents/sql_editor/studio.rs:1210`), reports (`reports.rs:537`), dashboards (`dashboard.rs:365, 409`), monitor, Query Store.
- Failure scenario: the user sets the statement timeout to 0 (no limit) and runs a 3-minute reporting query; the grid shows the first 1 000 rows. "Load all" re-runs the statement through `query::run` and fails after 60 s with a timeout, although the same statement ran to completion in the editor. With a user timeout of 10 s, dashboards instead run up to 60 s, ignoring the user's limit.
- Fix: `query::run` takes the timeout from `safety::timeout_seconds(state)` (it already has `state`), so one place owns the rule; add a unit test that the request carries the setting.

### [MEDIA] Compare view formats the full text of every visible cell on every frame
`results/compare.rs:579-598`: for each visible row and column, `text(l)` / `text(r)` call `copy::display(v)` (the whole value, `to_invariant_string`), and changed cells build it twice more for the label and the hover text. This is the per-frame allocation the cycle-16 grid finding fixed for the grid with `display_prefix`, still present in the compare tab (and in `referenced.rs:254`, `record_view.rs` uses `preview`, which is fine).
- Failure scenario: comparing two results of a table with a 2 MB `text`/`json` column; with 20 rows on screen every repaint clones ~80 MB (both sides, changed cells three times), scrolling stutters.
- Fix: use `copy::display_prefix(v, grid_tools::CELL_CHARS)` for the cell label (borrowed for text), and build the hover text only inside `on_hover_ui`. Same in `referenced.rs:254` for the linked-record window.

### [MEDIA] Grouping and "Top values" run over the whole view on the UI thread
`results/grid_tools.rs:467-482` (`group_rows`) and `485-495` (`top_values`) are called from the frame (`groups()` at 834, `top_values_cached` at 820): every row's grouping cells are copied whole through `full_text` (group) or formatted with `display` (top values) and hashed. They are cached per view generation, but every edit, filter or sort bumps the generation and recomputes synchronously.
- Failure scenario: 1 million rows grouped by a text column: opening the Group panel, then each edit or filter change, freezes the window for seconds and allocates a copy of the column each time. The same for opening the "Top values" submenu.
- Fix: compute both as background jobs over the shared `Arc<RowStore>` + copied edits of the view (the `aggregates::RunningAggregates` pattern), cancelled on change, with a spinner while they run; key the counts by borrowed values (`Distinct`-style key) instead of owned strings.

### [BASSA] `spawn_write_new` leaves the reserved empty file when the build step fails
`results/file_io.rs:108-114`: `reserve_free_path` creates the file, then `write_atomic(&path, &build()?)`: if `build()` fails, `?` returns before the `remove_file` in the error branch, so an empty `<name>.<ext>` stays in the folder and the next save picks `<name>_2`.
- Fix: `let bytes = match build() { Ok(b) => b, Err(e) => { let _ = std::fs::remove_file(&path); return Err(e); } };` then the write. Add a test with a failing build.

### [BASSA] Find/Replace and the edit path turn an emptied text into NULL
`results/grid_tools.rs:1588-1592`: a replacement goes through `grid::parse_input`, which maps `""` to `Value::Null`. Replacing `foo` by nothing in a cell holding exactly `foo` (or with "Whole cell") writes NULL, not an empty string; on a `NOT NULL` column the Apply fails. The cell menu has an explicit "Empty text" entry (2031), so the replace path is the odd one out.
- Fix: in `replace`, build `Value::Text(String::new())` when the replaced text is empty and the column is textual (same rule the MCP finding of the previous pass asks for in `ops.rs::cell`): put the rule in one helper next to `parse_input` (`parse_replacement`) used by both.

### [BASSA] Fixed egui ids shared between views
`results/chart.rs:1011` (`ComboBox::from_id_salt("chart_x")`), `plan.rs:539` (`"plan_compare"`), `plan.rs:571` (`Grid::new("plan_cmp_totals")`), `referenced.rs:241` (`("referenced_fields", index)`), `value_viewer.rs:1007/1024` (`"value_viewer_map_settings"`, `"map_settings_grid"`). Two editors showing charts or plan comparisons side by side (or two linked-record windows) share the popup/collapse state and egui reports id clashes in debug builds.
- Fix: salt them with the owner's id (`self.id.with(...)`, the grid's `id`, the window `id`).

### [BASSA] Columns panel: the pin toggle has no accessible name; per-frame lowercase allocations
`results/grid_tools.rs:1284-1287`: `ui.selectable_label(pinned, ph::PUSH_PIN)` exposes the icon glyph as its name (the tooltip is not the accessible name), against the "every widget has an accessible name" rule; use `IconButton::new(ph::PUSH_PIN, t("Columns_Pin")).selected(pinned)`. Lines 1232 and 1245 lowercase the search text and every column name on every frame; cache the lowercase names per `table_generation`.

### [BASSA] Chart frame clones every painted shape
`results/chart.rs:1096-1098`: `painter.extend(shapes.iter().cloned())` copies each cached `egui::Shape` every frame, including the point `Vec`s of lines and polygons (up to ~2 samples per pixel per series). The geometry viewer already solved this with a tessellated `Arc<Mesh>` (`value_viewer.rs:830-865`).
- Fix: cache the tessellated mesh (`Arc<egui::Mesh>`) for the non-text shapes and keep only the galleys as shapes (their `Arc<Galley>` clones are cheap).

### [BASSA] Line and area charts over a numeric X draw in row order, not X order
`results/chart.rs:671-709`: with `numeric_x`, points are placed at their X but joined in row order; an unsorted result draws a zig-zag line and the area polygon (`egui` path fill assumes a simple polygon) fills garbage.
- Fix: when `numeric_x` is used for Line/Area, sort `picks` by X (stable) before building the points, and say so nowhere else: one rule in `layout`.

### [BASSA] WKT `MULTIPOINT (1 2, 3 4)` is drawn as a line
`results/geometry.rs:504-530` makes each innermost parenthesised list one part; the valid WKT form without inner parentheses gives one part with all points, which the viewer draws as a polyline joining unrelated points.
- Fix: when the geometry keyword is `MULTIPOINT`, split each coordinate into its own part. Add a test.

### [BASSA] `workbench::menus::database_menu` takes a dead `_has_session` parameter
`workbench/menus.rs:116`: the argument is unused (rule 5: remove a now-dead option). Remove it and its caller's argument.

### [BASSA] Referencing walk matches table names case-insensitively
`results/grid_tools.rs:3334` (`fk.referenced_table.eq_ignore_ascii_case(table)`) and 3360/3366 (schema names): on PostgreSQL, where `"Orders"` and `orders` are different tables, "Referencing" lists foreign keys of both. Compare exactly when the dialect is case-sensitive for quoted identifiers (the dialect knows), case-insensitively otherwise.

### [MEDIA] Keymap presets bind keys that collide with other actions, and Preferences ▸ Keyboard never detects a conflict
`workspace/keymap.rs:155-163`: the preset `Keymap_PresetCtrlAltL` binds `format` to `Ctrl+Alt+L`, which is the default of `lock` (`gestures.rs:67`, `LOCK = COMMAND+ALT+L`), and `openAnything` to `Ctrl+Shift+N`, the default of `newConnection` (`gestures.rs:16-17`). `pref_sections.rs:541-615` applies presets and captured keys without checking whether another bindable action (or a grid key) already uses the combination, and `Overrides::from_bindings` (`keymap.rs:180-201`) accepts duplicates.
- Failure scenario: the user picks that preset and presses Ctrl+Alt+L to format a script: the app locks (with a PIN set) or the two actions race, depending on dispatch order; Ctrl+Shift+N no longer opens the new-connection dialog. The same happens when the user captures any key already in use, with no warning.
- Fix: one conflict rule in `keymap` (`conflicts(&BTreeMap<String,String>) -> Vec<(id, id, shortcut)>`, comparing effective shortcuts of all bindable ids, grid keys in their own scope); make each preset complete (rebind or unbind the displaced action, e.g. `lock` to `Ctrl+Alt+Shift+L`, `newConnection` elsewhere); in the Keyboard section show conflicting rows in the danger colour with the other action's label, and refuse a captured key that collides (or offer to unbind the other). Add a unit test that every preset is conflict-free and a localized key for the conflict message in all five files.

### [BASSA] Keyboard section rebuilds the binding list and the presets every frame
`workspace/pref_sections.rs:544` calls `keymap::presets()` (four `BTreeMap`s of owned strings) and `594` calls `keymap::bindable()` (a ~60-entry `Vec`, sorted) on every frame while the section is open. Cache both (they are static data): a `OnceLock<Vec<...>>` for `bindable()` and `presets()` returning `&'static` data.

### [BASSA] Settings export bypasses the file facade: non-atomic write, uncoded error
`workspace/pref_sections.rs:933-941`: `std::fs::write(&path, json)` writes the export in place (a crash or full disk leaves a truncated file over the previous export) and reports `e.to_string()` without a `GGS-` code, while `results/file_io.rs` owns the rule (atomic write, coded message). Use `gogosql_persistence::write_atomic` and `file_io::error_text` / `io_error_text` (or `file_io::spawn_write_with`).

### [BASSA] Connection URL round trip loses the SSH key authentication
`workspace/url.rs:264-276` writes `user@host:port/` for the SSH part (never the auth method); `parse` (`url.rs:162-167`) sets `SSH_AUTH` to `Agent` whenever there is no password. "Copy URL" of a connection tunnelled with a key file, applied again (or shared), silently switches it to agent authentication and drops `SSH_KEY_FILE`. Carry the method in the query (`sshauth=key&sshkey=<path>`) and read it back; add a round-trip test for the three methods.

### [BASSA] `editable_combo` sets the text box's accessible name twice
`widgets.rs:757-768`: `name_field` already sets the label of `r.id`; the following `accesskit_node_builder(r.id, …)` repeats it. Remove the second call (dead duplicate).

## Resolution

19 fixed, 1 rejected (egui ids are already scoped by their parent): text-hinted results drain their cursor and close it, with a truncation note; catalogue reads are cancellable; find, replace, grouping and top values run in the background without copies; the workbench uses the user's timeout; compare and referenced views cut values; one keymap conflict rule with fixed presets; plus reserved-file cleanup, empty replacements, chart mesh caching, X-ordered line charts, MULTIPOINT, Referencing name matching, atomic settings export (GGS-SET-0003) and SSH key authentication in connection URLs.
