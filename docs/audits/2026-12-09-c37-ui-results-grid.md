# Audit: Interface: results grid and editor, hot paths (cycle 37)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 0 alta, 1 media, 1 bassa

Scope A10 (results/, editor/, widgets.rs), ~24k lines. Economical pass: targeted greps across the
whole area (colours, file I/O, blocking calls, panics/unwrap/unsafe) plus full reads of the hot
paths below. Prior audits (c4, c16, ui-editor-results-documents) checked to avoid repeats.

### [MEDIA] "Copy as" / Ctrl+C format the whole selection on the UI thread, deep-cloning it
`crates/gogosql-ui/src/results/grid.rs:950-994` (called from :1287, :1901, :1906)

`selection_as` builds `Vec<Vec<&Value>>` for the whole selection, and for "Copy as" (header=true)
also clones every column and every selected `Value` (`owned_rows`) before calling
`gogosql_transfer::copy_rows_as`, all synchronously in the frame. Scenario: 1M-row result,
Ctrl+A then "Copy as > JSON/SQL INSERT": window freezes for seconds and peak memory is ~3x the
selection (borrowed refs + owned clone + output string + clipboard copy). Violates "interface
never blocks" and rule 4. Fix: one owner for clipboard copies: snapshot only row ids + ordinals
(the rows are already `Arc`-shareable via the result) and run formatting in `state.spawn`, then
`copy_text` on completion; make `copy_rows_as` take borrowed rows so no clone is needed; cap
clipboard size with a localized message above the cap (same rule the export wizard got in c4).

### [BASSA] Grid sort/filter rebuild runs inline on the UI thread
`crates/gogosql-ui/src/results/grid.rs:873-920`

`rebuild_view` filters every row and `sort_by_cached_key` over all rows within the frame
(clicking a header on a 1M-row result builds 1M sort keys, lower-cased text included). Cached
search text and debounce mitigate filtering; sorting is not. Fix: compute the view (row-id Vec)
in a background task above a row threshold (as aggregates do with `INLINE_CELLS`) and keep the
old view until it arrives.

## Checked, no problem
- No colour literals outside tests (only `Color32::TRANSPARENT`/`PLACEHOLDER`, allowed); chart.rs
  `Color32::BLACK/...` hits are in the test module.
- No `unsafe`, `todo!`, `unimplemented!`; `unwrap/expect/[0]` hits are tests or guarded
  (geometry.rs:150 via `take::<1>()?`, value_viewer.rs:848 `pts.len()==1`).
- file_io.rs: writes/reads via background tasks, `read_limited` bounded, atomic writes, exclusive
  name reservation; synchronous `read_limited` callers are inside spawned tasks.
- editor/code_editor.rs:165 `rx.recv()` runs on a worker thread.
- code_view/widget.rs: galley cached by `LayoutKey` (revision, style, wrap, ppp, hidden folds) and
  font-atlas probe; line numbers drawn only for visible rows; no per-frame highlight.
- grid cell paint: per-visible-cell text capped at `CELL_CHARS`, a11y label formatted lazily via
  `widget_info` closure; editor field has accessible name.

## Files read
Full: results/file_io.rs. Partial (hot paths): results/grid.rs (873-1000, 1640-1790, fn index),
editor/code_view/widget.rs (170-200, 380-420, 1240-1275). Grep-only across all area files.

## Files left (not read in full)
results/: aggregates, cards, chart, column_filter, compare, copy, geometry, grid (rest),
grid_tools, map_tiles, mod, plan_graph, plan, record_view, referenced, statistics, text_formats,
value_viewer. editor/: clipboard, code_editor, decorations, highlight, mod, snippets, text_ops,
code_view/{a11y, cursors, edit, folding, history, mod, widget (rest)}. widgets.rs.

## Resolution

Fixed with tests: copy and Copy as format in the background over borrowed rows with a 64 MB clipboard cap (GGS-TRF-0043); large sorts build in the background keeping the last view.
