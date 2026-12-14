# Audit: Interface: regressions from cycles 16 to 19 (cycle 20)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 20: regression audit of cycles 16-19 in crates/gogosql-ui/src

## Summary: 0 alta, 2 media, 2 bassa

Scope: every non-test file in `git diff --stat 4db6f37~1 HEAD -- crates/gogosql-ui/src` (39 files) was
read in diff form, with the surrounding functions read in full where the change was risky
(grid_tools find/replace/groups/top values, aggregates `CellJob`, text_formats `drain`, chart
`Painted`, table_designer index parts, keymap `conflicts` + Keyboard settings, MCP `ops.rs`
`json_value`/`original_row`/cancellable catalogue, safety `Operation::of_run`, url ssh auth,
work.rs `UnboundedKey`, plugins/mcp_settings privacy names, widgets `editable_combo`).
Checked clean: colours (only `Palette` tokens; `Color32::*` appear only in tests), localization
(new visible strings go through `t`/`tf`; MCP error strings are for the client, as before),
accessible names (`editable_combo` still names the text box through `name_field`; the pin
toggle is now an `IconButton` with a label), privacy names (plugins, MCP settings), safety gate
(`approve` now uses the shared `Gate`/`Operation::of_run`, `EXEC`/`CALL` count as structure),
per-frame work (keymap conflicts cached by bindings, plugin names cached by revision + privacy,
chart marks tessellated once, cells cut with `display_prefix`), dialect singletons make the
`Arc::ptr_eq` key in `unbounded_warning` stable.

### [MEDIA] Background Find / Replace All is not cancelled when the needle, options or column layout change, or the bar closes
`crates/gogosql-ui/src/results/grid_tools.rs:1782-1806` (`poll_find`), `1840`, `1745`, `1904`, `1960-1967`

The job is keyed only by `view_generation`. Cycle 17's fix asked for it to be "cancelled when the
needle or the view changes", and this was not done:
- Editing the find text, Match case, Whole cell or the replacement text does not clear
  `find_running`. When a `ReplaceAll` job finishes, `poll_find` writes
  `write_replacements(matches)`, and `replace_text` reads the *current* `find` settings. Example:
  50k+ cells, the user clicks Replace All for `foo` → `bar` with Whole cell, then while it scans
  changes the needle to `x`. Every cell that matched `foo` is overwritten with the replacement
  (Whole cell returns `replacement` whatever the needle is), or, without Whole cell, the cells are
  rewritten with the new needle. Cells holding `x` but not `foo` are skipped. The `Grid_Replaced`
  count is wrong. The edits are pending and can be undone, but they are wrong.
- Hiding, showing, pinning or reordering a column does not bump `view_generation`
  (`visible_columns` is keyed by `table_generation`/order/pinned/hidden). A `Next` job's flat index
  `i` is then decoded in `go_to_match` against the new `visible_columns()`, so it selects the wrong
  cell, which is not a match.
- Closing the find bar (`find.open = false`) leaves the job alive, and `poll_find` only runs inside
  `find_bar`. A Replace All started before the close is applied silently the next time the bar
  opens, maybe much later.

Fix: key `find_running` by everything the scan depended on: `view_generation`, the
`OwnedMatcher` (needle, lower, case, whole), the replacement text and the `visible_columns()`
`Arc` (compare with `Arc::ptr_eq` or the cached layout key). Have `poll_find` drop the job when
any of these differ. Clear `find_running` when the bar closes. Add a kittest that changes the
needle (and hides a column) while a large scan runs and checks that nothing is written or
selected.

### [MEDIA] Read-only index name stays editable; the rename is silently not saved
`crates/gogosql-ui/src/documents/table_designer.rs:1478-1488`

For an index with `read_only_reason`, the unique checkbox, the parts, the order buttons and
"Add column" are disabled, but the `Designer_IndexName` text field is not. Renaming such an index
changes `to_definition()`. `append_index_changes` (`gogosql-sql/src/ddl.rs:1669-1683`) then sees a
change, and `describes_index` refuses it with the read-only limitation. The user edits a field the
card says is read-only, and the save leaves the old name with only a limitation note. This
contradicts the comment "only removing it stays possible".

Fix: put the name field in `ui.add_enabled_ui(!locked, …)` as well, and compute `locked` once
before the `horizontal`. Extend `index_kinds_prefixes_expressions_and_read_only_indexes_survive_the_design`
or add a kittest that checks the field is disabled.

### [BASSA] Background Top values / Grouping jobs outlive their menu or panel
`crates/gogosql-ui/src/results/grid_tools.rs:1002-1030` (`top_values_cached`), `1034-1058` (`groups`)

A job is replaced only by another call with a different key. If the "Top values" submenu or the
"Grouping" panel closes while a large count runs, the job stays in `top_values_running` /
`groups_running` and its thread scans all rows to the end. Nothing polls it, and the job is only
dropped (cancelled) on the next request. The cost is one wasted full scan per abandoned count. It
is bounded, but it goes against the "cancelled on change" design of `CellJob`.

Fix: drop `top_values_running` when the context menu is not open this frame, and drop
`groups_running` when the grouping panel is hidden or `group_columns` is cleared, so `CellJob`'s
`Drop` stops the thread.

### [BASSA] `top_values` order between equal counts is arbitrary
`crates/gogosql-ui/src/results/grid_tools.rs` (`top_values`, `all.sort_by_key(|v| Reverse(v.1))`)

The counts come from a `HashMap`, and the sort has no tie-break. When there are more than 30
values, which values with the same count make the cut, and their order, change from run to run
(and between the inline path and the background path). `group_rows` already breaks ties by key.

Fix: break ties by `Distinct`/sort key (or by display text) before `truncate(30)`, as
`group_rows` does.

## Resolution

All 4 fixed: one JobSlot owns every background cell job (find, replace, top values, grouping), cancelling it when its key (view, column layout, needle, options, replacement) changes or its bar, panel or menu closes; a read-only index's name is disabled; top values break ties by value.
