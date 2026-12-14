# Audit: Interface: regressions from cycles 20 and 21 (cycle 22)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 22: regression audit of the cycle 20-21 changes in crates/gogosql-ui/src

Scope: `git diff 5d21f50 HEAD -- crates/gogosql-ui/src` (26 files). All 26 diffs were read, along with the
surrounding functions for JobSlot/sweep, FindKey/poll_find/find_next/replace, ExecuteForced routing,
read_options, the SavedOp queue, forget_session_caches, Document::execute plus MonitorDocument::run_all,
VariableEditor, ReportsDocument::stop, source_editing.rs, plugin_error_text plus PluginError -> GgsError,
the export_wizard failure_text, the routine debugger's on_session_closed and poll, er_print/pdf_font
stream_object, and the ER swatch names. The five locale files contain the new keys (Er_Swatch_*).
Theme colours and accessible names were checked in the changed code and are clean.

## Summary: 0 alta, 2 media, 3 bassa

### [MEDIA] Expand `*` and JOIN suggestions quote the name as the user typed it, so case-folding engines break
`crates/gogosql-ui/src/documents/sql_editor/studio.rs:505`, `:545`, `qualifier` at `:521`.
Cycle 21 changed the qualifier of a table without an alias from the bare name to
`dialect.quote_identifier(name)`. Here `name` is the text the user typed (from `read_sources`). `find_table`
matches it against the catalogue without regard to case (`eq_ignore_ascii_case`), so it is not the
catalogue's name.
Scenario: on PostgreSQL, `SELECT * FROM Orders, Customers` followed by Expand `*` produces `"Orders"."id", …`.
The table is really `orders`, so the query fails with "missing FROM-clause entry for table "Orders"". Before
this change, `Orders.id` worked. Oracle has the same problem the other way round (`FROM orders` is stored
as ORDERS, and `"orders".x` fails). A JOIN suggestion's `ON "Orders".customer_id = …` breaks the same way.
Fix: quote the catalogue node's name (`definition` already returns the node), or quote only when the
dialect needs it. A schema-qualified source should keep its schema too. Add a test with a name in a
different case.

### [MEDIA] The routine debugger's "read again after the session closed" fails at once
`crates/gogosql-ui/src/documents/routine_debugger.rs:1021-1025` with `poll` at `:509-547`.
`on_session_closed` now sets `Stage::Loading(None)`. On the next frame `poll` spawns
`session.routine_definition` on the same session, which has just been closed. `with_reader` ->
`reopen_if_lost` reopens only a *Broken* session, so a closed one returns `not_open`. That sets
`load_error`, and the stage moves to `Parameters`. The cycle-21 intent ("or the tab would say cannot read
for good") is therefore not met. The new test checks only the stage value right after the call. It never
polls.
Scenario: the user disconnects while the debugger tab is loading. One frame later the tab shows the load
error permanently, exactly as before the fix.
Fix: keep `Loading(None)` idle while `!self.session.is_open()` (do not spawn, show "no connection"), and
start the read once the session is open again. Alternatively, let the session's reopen own it. Extend the
test to poll.

### [BASSA] Run gestures now reach the monitor, which skips the safety rules
`crates/gogosql-ui/src/app.rs:800-811` -> `documents/monitor.rs:549` (`execute`) -> `run_all:208`, which
uses `workbench::query::run`.
The SQL editor runs through `workspace::safety::approve` (production confirmation, the block_* rules).
The monitor's user-written SQL does not, and it runs on every lane. The session itself still enforces
read-only connections. The gap existed before, but cycle 21 sends the editor's Execute shortcuts there,
so the same key runs a write on several connections without the confirmation it gets in the editor.
Fix: put `run_all` (and the other user-SQL pages that use `query::run`: reports, dashboard tiles)
through the same `safety::approve` / `Operation::of_run` gate, in one shared helper.

### [BASSA] Plugin export failures no longer name the plugin
`crates/gogosql-ui/src/workspace/plugins.rs:1478` (`PluginSink::fail`).
`fail` used to prefix the message with `self.manifest.name`. It now just converts the `PluginError`
(`self` is unused). In a batch export with several plugin formats, "the export exceeds its size limit of
N MiB" or a trap message no longer says which plugin failed.
Fix: carry the name in the error detail (an `.arg`/context on the GgsError), or remove `fail` and say
which plugin failed where the result is shown.

### [BASSA] Per-frame error construction for broken plugins in Preferences
`crates/gogosql-ui/src/workspace/plugins.rs:1127-1130`.
While the Plugins preferences page is open, every frame does `plugin_error_text(error.clone())` for each
broken plugin. Each call clones the error, builds a GgsError and formats the localized text. This goes
against rule 4 (no allocation per frame).
Fix: build the texts once when the store loads or changes (keep them next to `broken`), or cache them by
store version.

## Checked, no finding
- JobSlot/sweep: `sweep_jobs` runs once at the end of `ResultGrid::show`. The find bar, the groups panel and
  the column menu poll inside the frame. FindKey compares the generation, the visible columns (Arc pointer
  or contents), the matcher and the replacement. `visible_columns` is cached, so `poll_find` does not
  allocate per frame.
- ExecuteForced now carries the document id. Every producer (`forced_run`: discard edits, confirmation,
  SQLCMD expansion) uses it.
- `read_options` is used by `query::run`, the data editor and the FK description (`max_rows` stays at
  least 1).
- SavedOp queue: runs in order, the next one starts when one finishes, and a Write captures the text when
  it is asked for.
- `forget_session_caches` cancels every lookup. `ReportsDocument::stop` is the one reset path.
  VariableEditor keeps `from_query` across frames.
- `stream_object` lengths are correct. The ER swatches have names, with keys in all five locales.
  `refresh_label`/`EVERY`/`known_interval` are shared between the dashboard and the monitor.
- The export_wizard failure lists use `failure_text` (coded and localized).

## Resolution

All 5 fixed: qualifiers quote the catalogue's stored name, so folding engines keep working; the debugger tab waits in a Closed stage with a Reconnect button and reads the routine again only once a session is open; one safety review (Proxy) gates the monitor, reports and dashboard tiles like every other run, pausing timers on a refusal; plugin export errors name the plugin; broken-plugin lines are cached.
