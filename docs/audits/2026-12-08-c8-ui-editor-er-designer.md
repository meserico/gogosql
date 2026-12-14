# Audit: Interface: SQL editor, ER diagram, table designer (cycle 8)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 8: documents A (SQL editor, studio, source map, ER diagram, table designer, mod)

Files read fully with the Read tool, every chunk:
- `documents/mod.rs` 1-163 (whole)
- `documents/sql_editor/source_map.rs` 1-136 (whole)
- `documents/sql_editor.rs` 1-400, 400-849, 850-1307
- `documents/sql_editor/studio.rs` 1-400, 400-799, 800-1199, 1200-1599, 1600-2154
- `documents/er_diagram.rs` 1-420, 420-839, 840-1259, 1260-1679, 1680-2079, 2080-2435
- `documents/table_designer.rs` 1-400, 400-799, 800-1199, 1200-1599, 1600-1959
- Helpers checked where a finding depends on them: `gogosql-sql/src/params.rs::substitute_mapped`,
  `providers/sqlite/src/ddl.rs` (rebuild), `app.rs::new_query`, `workbench/mod.rs` OpenSavedQuery,
  `tasks.rs` Pending drop, `widgets` combo salts.

## Cycle 4 fixes re-checked

All hold: source map (`source_map.rs`, char-boundary safe, tested); values asked once (`approved`
keyed by scope + revision, cleared in `begin_run` / Cancel); Explain options write prefs only on
`changed()`; text cache keyed by revision + dialect, triggers keyed by prefs revision + keyword
generation; effective shortcuts in the menu; `push_result` borrows the buffer; ER swatches in
`theme::ER_HEADER_SWATCHES`; ER foreign keys through `generate_alter` with reasons; designer
checkboxes/fields named; saved queries in the background with overwrite confirmation and
`Component::Normal`-only names; designer re-reads after Apply via `target_node`; designer ids
salted through `push_id(doc)`; grid apply outcome reported outside the grid; hover cache bounded
and localized; ER notes/colours count as unsaved work; `neighbours` sorts before dedup;
expression markers replaced per statement.

## Summary: 0 alta, 3 media, 10 bassa

### [MEDIA] ER edit mode: a second pending change on the same table drops the first foreign key on rebuild engines
`documents/er_diagram.rs:934-970, 605-681` (also `submit_column_form` 1081-1129)

**What is wrong:** every proposed change is generated from `self.originals` plus the columns in
`self.added`. Foreign keys already proposed (in `self.pending`) are not part of that "original".
On SQLite (and any engine whose generator rebuilds the table for a foreign key,
`providers/sqlite/src/ddl.rs:4,30-50`) each link produces a full create/copy/drop/rename whose new
table holds only the original foreign keys plus the one being added.

**Failure scenario:** SQLite, edit mode: drag `orders` -> `customers`, then `orders` -> `products`.
The pending script holds two rebuilds; the second recreates `orders` without
`fk_orders_customers`. After "Apply pending" only the second key exists; the first was silently
lost although the diagram showed it pending.

**Fix:** keep one modified `TableDefinition` per table key (original + added columns + added
foreign keys) and regenerate that table's whole script with `generate_alter(original, modified)`
on every change, replacing its previous pending entry instead of appending independent scripts.
Add a test with two links from the same child on SQLite.

### [MEDIA] Changing the ER "Depth" drops the whole session catalogue cache on every drag step
`documents/er_diagram.rs:2068-2076, 2255-2258`

**What is wrong:** the depth `DragValue` sets `refresh = true` on every `changed()`, and refresh
calls `self.session.invalidate(None)` then `load`. Dragging the value from 0 to 5 invalidates the
entire metadata cache of the session (explorer, completion, other diagrams) several times and
starts and cancels several full reads of the schema(s) (`neighbours` reads every table definition).
A depth change needs no invalidation at all: the catalogue did not change.

**Failure scenario:** on a large server schema, nudging Depth makes the explorer and completion
re-read everything and the diagram restart its load per frame of the drag.

**Fix:** separate "reload" from "refresh": a depth change only calls `load(state)` (and only on
`drag_stopped()`/`lost_focus()` or a discrete change); `invalidate(None)` stays for the Refresh
button and after Apply. Keep `depth` in the snapshot too (it is lost on restore today, so a
restored "tables + neighbours" diagram shows only the picked tables).

### [MEDIA] Saved queries: a double-click opens the file twice
`documents/sql_editor/studio.rs:1703-1709`; `workbench/mod.rs:193-212`; `app.rs:185-210`

**What is wrong:** `if r.double_clicked() || r.clicked()` sends `OpenSavedQuery` on the first
click and again on the second (egui reports `clicked()` for each click of a double-click).
`new_query` never looks for a tab already bound to that path, so each command opens a new editor
bound to the same file.

**Failure scenario:** the user double-clicks a saved query (the usual gesture for a file): two tabs
of the same file open. Editing and saving both silently overwrites one with the other.

**Fix:** react to `clicked()` only, and in the `SavedQueryLoaded` path focus an open document whose
`file_path()` matches (as `open_bookmark` in `app/work.rs:2183` does) instead of opening another.

### [BASSA] A saved-query name with a dot is written but never listed
`documents/sql_editor/studio.rs:71-73, 537-555`

`.sql` is added only when the name has no extension, but the list keeps only `*.sql`. Saving
"report.2024" writes `report.2024`, which the panel never shows (and its `-- keyword:` never
works). The test even accepts `a\b.txt`. Fix: always end the file in `.sql` (append it unless the
extension already is `sql`), and update the test and `docs/features/sql-editor.md`.

### [BASSA] "Parameters and variables" from the menu can only run the whole script
`documents/sql_editor/studio.rs:628-641, 707, 877-925`

`ManageVariables` opens the window with scope `Script`; its only action, Run, stores the values
and runs the entire script (ignoring a selection). The `_run` argument of `open_params` is dead:
it was meant to tell the two uses apart. Fix: when opened from the menu, show "Save" (write the
remembered values, no run) besides Run, using the flag; remove the dead parameter otherwise.

### [BASSA] Approved values survive a declined confirmation; values window ignores names added meanwhile
`documents/sql_editor/studio.rs:782-806, 924-930`

- If the safety confirmation that follows the values window is declined, `approved` stays; the
  next Run at the same revision reuses those values without showing the window.
- `approved` is stamped with the revision at Run time, not the one the window was opened for: if
  the user edits the text while the (non-modal) window is open and adds `:other`, the run starts
  with `:other` left in the SQL (`substitute_mapped` skips names without a value) and the engine
  reports a syntax error.

Fix: stamp the prompt with the revision it was built from and refuse/reopen when it changed or
when a found name has no value; clear `approved` when the confirmation is dismissed (or key it to
the confirmation command).

### [BASSA] SQLCMD expansion is not keyed to the text and is redone on every retry
`documents/sql_editor/studio.rs:744-775, 1141-1161`

`sqlcmd_ready` is matched by scope only: text edited while `:r` files are expanded runs the old
expansion. And the ready script is consumed by the first `prepare_run`; when the values window or
a safety confirmation intervenes, the next attempt expands (re-reads every `:r` file) again, up to
three times per run. Fix: key the ready script by (scope, revision) and keep it until `begin_run`
or a text change.

### [BASSA] Switching database/schema keeps the old catalogue's hover cards and name warnings
`documents/sql_editor/studio.rs:1245-1257`

After a successful `USE`/`SET search_path`, only `keywords_for` is reset. Hover cards
(`hover_cache`) and the "unknown table/column" warnings still describe the previous database, and
no new name check is scheduled. Fix: call `self.studio.forget_session_caches()`, clear `unknown`,
set `unknown_due = Some(now)`. The same applies in `ui()` (`sql_editor.rs:1147-1149`), which drops a
closed session without `set_session(None)`.

### [BASSA] Duplicate constraint names from ER links and designer "Add CHECK/UNIQUE"
`documents/er_diagram.rs:654`; `documents/table_designer.rs:1024-1046`

ER links always name the key `fk_<child>_<parent>`: two links from `orders` to `customers` (billing
and shipping) produce the same name (and reuse the same `customers_id` column), and Apply fails.
The designer names constraints `ck_<table>_<len+1>`, which collides after a removal and then
blocks the script with "duplicate name". Fix: use `TableDesign::next_name` (and an equivalent over
existing + pending keys in the ER) for every generated name.

### [BASSA] A brand-new table designer counts as unsaved work at once
`documents/table_designer.rs:697-702, 756-785`

`has_changes` for a new table is `!columns.is_empty() || !table_name.is_empty()`, and `new_table`
always adds the `id` column. Opening "New table" and closing it untouched asks about unsaved work.
Fix: remember the initial design (or a "touched" flag set on the first `changed`) and compare with it.

### [BASSA] Fields without an accessible name
`documents/sql_editor/studio.rs:837-840` (parameter value), `1519-1520` (picker filter),
`1656-1660` (saved-query name); `documents/er_diagram.rs:2218` (note text), `2069-2071` (Depth)

These `TextEdit`s / `DragValue` have a hint or a label beside them but no `widget_info` /
`labelled_by`, unlike the rest of the area which uses `widgets::name_field`. Fix: wrap each in
`widgets::name_field` (parameter value named after the parameter), and extend the accessibility
guard test to `TextEdit`s with only a `hint_text`.

### [BASSA] Per-frame allocations in the editor side windows and the ER/designer drawing (rule 4)
- `studio.rs:1412-1418` clones the hover card string every frame; `1479` clones all JOIN
  suggestions every frame the window is open; `1689` clones the saved-file list and formats each
  relative path every frame; `1530-1537` lowercases every picker item every frame.
- `er_diagram.rs:1449-1566`: per table per frame `table.key()` (two `to_lowercase` + `format!`,
  computed twice), an `fk_columns` Vec, and per column `type_name.to_lowercase()` / `format!` plus a
  linear scan of `added`; with 150 tables of 20 columns that is thousands of allocations a frame.
- `table_designer.rs:872` builds a `tf` string per field per row per frame (8 per column);
  `1632-1659` hashes the whole script and clones the cached `LayoutJob` every frame; `1509-1511`
  re-derives the suggested type and `1680-1681` the option kinds every frame.

Fix: cache keys/labels per table (store `key` in `ErTable`, precompute type text), keep the
designer's field names and the script galley keyed by revision, borrow the lists instead of
cloning (`take`/put back like `picker`).

### [BASSA] SVG export repeats the line-end geometry instead of sharing `link_ends`
`documents/er_diagram.rs:218-241` vs `786-795`

`to_svg` re-implements the side choice that `link_ends` owns; a change to one leaves the PNG/screen
and the SVG drawing lines differently (rule 5). Fix: call `link_ends` from `to_svg`.

## Resolution

All 13 fixed: one pending script per changed table in the ER editor so several links survive a rebuild (tested on SQLite); depth reloads only when settled and is saved; one rule focuses an editor already bound to a file; parameter values reused only when still valid; SQLCMD expansion cached by revision; catalogue-dependent hints dropped on USE; unique generated constraint names; a new table is unsaved only after an edit; every placeholder-only field named, with a guard test; cached boxes, names and galleys.
