# Audit: Interface: MCP server and grid, coverage pass (cycle 17)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 17: UI coverage pass (MCP, results grid)

## Summary: 0 alta, 3 media, 1 bassa

## Coverage

Read in full with the Read tool:
- `workspace/mcp.rs` 1-916
- `workspace/mcp_stdio.rs` 1-446
- `workspace/mcp_tools.rs` 1-981
- `workspace/mcp_tools/ops.rs` 1-1382
- `results/grid.rs` 1-2449 (everything except the tail of the test module, 2450-2840)
- Spot reads, only to check a finding: `results/copy.rs` 60-90, `results/grid_tools.rs` 1450-1475, 1735-1760, 3124-3170; `admin/schema_compare.rs` 576-615

**Not read this pass (context limit). The next coverage agent should take these:**
- `workspace/mcp_tools/ops/engine_tests.rs` (556, tests only)
- `results/grid.rs` 2450-2840 (tests)
- `results/grid_tools.rs` (3605: all of it, apart from the spot reads above)
- `results/chart.rs` (1405), `value_viewer.rs` (1130), `geometry.rs` (745), `column_filter.rs` (727), `compare.rs` (809), `mod.rs` (668), `plan.rs` (665), `plan_graph.rs` (645), `text_formats.rs` (525), `cards.rs` (343), `referenced.rs` (347), `map_tiles.rs` (299), `file_io.rs` (285), `aggregates.rs` (262), `statistics.rs` (243), `record_view.rs` (219)
- `workspace/pref_sections.rs` (1046), `connection_form.rs` (654), `url.rs` (384), `keymap.rs` (335), `menus.rs` (340)
- `widgets.rs` (802), `gestures.rs` (228)
- `workbench/`: `menus.rs` (162), `mod.rs` (288), `param_prompt.rs` (199), `prefs.rs` (700), `query.rs` (63), `templates.rs` (287)

Earlier fixes checked in the files I read: the MCP token boot and regeneration state machines (a failed keychain read never replaces the token, and a running boot is restarted after a regeneration); bounded headers (431) and the per-request deadline; the 32-handler cap; ClientWatch cancelling when the client leaves; per-call `Deadline`s with condvar wake-up; keeping passwords out of the log through `keep_statement` on both transports; stdio narrowing (no `--allow-writes` means no write powers, connections must be allowed by both lists, `--max-rows` only lowers the cap); the `edit_rows` path through `writer::apply_limited` with a token and a timeout; the `transfer_table` source filter limited to one plain read with no user functions; the extra `ReadData` power for the locks, log and expensive-query admin views; the grid edit gate (`begin_edit` / `accepts_edits`); the Apply snapshot and `deferred_result`; the indexed `restore_pending`. I found no regressions in them.

### [MEDIA] MCP `schema_compare` ignores the call's deadline and cancellation
`crates/gogosql-ui/src/workspace/mcp_tools/ops.rs:883` calls `compare_live(...)`. That function (`admin/schema_compare.rs:583-604`) passes `CancellationToken::none()` to `compare_live_with`. The other long MCP tools (`data_compare`, `transfer_table`, `export_query`, `import_csv`, `backup`) hand over `c.cancel()`, and the cycle 13 rule says "every MCP call has a deadline".
- Failure scenario: an MCP client runs `schema_compare` on a schema with thousands of objects, or against a catalogue blocked by a lock. The 300-second deadline fires and so does the client-disconnect watch, but the comparison keeps reading both sessions' catalogues. The sessions the user's editor shares stay busy, and stopping the MCP server does not stop the comparison either.
- Fix: call `compare_live_with(&a, &node, &b, &target_schema, include_drops, true, &CompareOptions::default(), c.cancel())` and map the error through `c.deadline.stopped`. Then remove `compare_live`, whose only caller is this one, so no caller can run without a token. In the same tool family, `er_diagram` (ops.rs:1288-1292, up to 200 `table_definition` calls), `list_objects` and `browse` also take no token. At minimum, check `c.cancel().is_cancelled()` inside the `er_diagram` loop.

### [MEDIA] MCP `edit_rows`: a JSON string `""` is written as NULL
`ops.rs:391-396` (`cell`) sends every JSON string through `crate::results::grid::parse_input`. That function (`results/grid.rs:2180-2183`) turns an empty text into `Value::Null`, which is the grid's typing rule: an emptied cell means NULL.
- Failure scenario: an MCP client sends `{"update":[{"where":{"id":1},"set":{"note":""}}]}` to clear a text column. The preview and the write contain `note = NULL` instead of `''`. On a `NOT NULL` column the write fails. On a nullable one it silently stores NULL, so the data is not what the client asked for and later `WHERE note = ''` queries miss the row. Inserts and `original` values are affected the same way: an `original` of `""` becomes NULL, so the concurrency check reports a false conflict.
- Fix: JSON already carries types, and `Json::Null` exists for NULL. In `cell`, keep `parse_input` for non-empty strings (to type dates, uuids and so on) and map `Json::String("")` to `Value::Text(String::new())`. Add a test next to `engine_tests`.

### [MEDIA] Grid draws every visible cell by formatting the whole value each frame
`results/grid.rs:1703-1734`: for each visible cell on every frame, `cell_text` / `display_with` / `copy::display` build the full text of the value (`to_invariant_string()` clones the whole `Text`, JSON or XML value; `cell_text` calls `display` up to twice more for formats and descriptions). Only then is it cut to 400 characters (`text.chars().take(400)`).
- Failure scenario: `SELECT` on a table whose JSON, document or log column holds 1-10 MB per row. Every repaint (hover, scroll, the 100 ms busy repaint at grid.rs:1085-1088) clones about 40 rows × N such cells, which means hundreds of MB of allocation per second while the grid is on screen. Scrolling stutters and memory churns. This breaks rule 4 ("no heavy work or allocation per frame").
- Fix: one helper `copy::display_prefix(value, max_chars) -> Cow<str>` that borrows `Text` and truncates on a char boundary before allocating. Use it in the cell path (and in `display_with` / `cell_text`); `full_text` and `display` stay for copy and export. The accessibility label then reuses the truncated text.

### [BASSA] MCP `edit_rows`: extra `where` columns are silently ignored when the table has a primary key
`ops.rs:521-531` (`original_row`) reads only the key ordinals out of `where`. Any other `where` column is dropped without a word, unless `original` is given, in which case the full `where` goes into the read at 541-545. So `where` means different things depending on `original`.
- Failure scenario: a client sends `{"where":{"id":5,"status":"open"},"set":{...}}`, expecting the update to apply only while the status is still `open`. Without `original` the row is updated whatever its status, and the preview's `WHERE` shows only `id`, so the client gets no hint.
- Fix: refuse `where` columns that are not part of the key, with "use `original` for other columns". Alternatively, treat non-key `where` entries as `original` values, so that they join the concurrency check.

## Resolution

All 4 fixed: every MCP tool runs with the call's cancel token, compare_live removed; edit_rows has its own JSON value rule (only null is NULL) and refuses non-key where columns; the grid cuts values before copying them (display_prefix).
