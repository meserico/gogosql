# Audit: Interface: query builder, dashboards, monitors and other documents (cycle 8)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 8: documents B (query builder, ER print/PDF fonts, dashboard, debugger, object/trigger/data editors, monitors, query store, small documents)

Area: `crates/gogosql-ui/src/documents/{query_builder,er_print,pdf_font,dashboard,routine_debugger,object_editor,data_editor,activity_monitor,query_store,monitor,trigger_editor,snapshot,canvas,welcome,plugin_panel}.rs`

Read in full with the Read tool (line ranges):
- query_builder.rs 1-400, 401-800, 801-1200, 1201-1650, 1651-2133
- er_print.rs 1-400, 401-800, 801-1200, 1201-1570
- pdf_font.rs 1-430, 431-860, 861-1283
- dashboard.rs 1-420, 421-840, 841-1230 (tests end of file)
- routine_debugger.rs 1-400, 401-800, 801-1190
- object_editor.rs 1-400, 401-800, 801-1133
- data_editor.rs 1-480, 481-959
- activity_monitor.rs 1-370, 371-731
- query_store.rs 1-360, 361-708
- monitor.rs 1-550
- trigger_editor.rs 1-363, snapshot.rs 1-241, canvas.rs 1-212, welcome.rs 1-209, plugin_panel.rs 1-58

Also read for verification: `gogosql-sql/src/query_writer.rs` (HAVING/aggregate writing), `gogosql-sql/src/query_reader.rs` (aliases), `tasks.rs` (Pending drop cancels), `gogosql-abstractions` `ExecutionOptions`/`can_page`, ODBC dialect `page_row_limit`, `docs/features/workspaces.md`.

Earlier fixes re-checked and holding: dashboard pinned tile never falls back (c4), dashboard Max/Min localized (c4), cached table-tile cells and borrowed spec (c4), welcome uses effective shortcuts (c4), data editor "Use grid filter" combines with the typed WHERE (c4), data editor moves rows out of the Arc (c4), query builder view without limit/sorts (c2), virtualized table list and lower-cased cache (c2), print/export off the UI thread with background fonts (c2), print panel ids salted (c2), unique temp print file (c2), debugger source lines cached (c2), debugger Disconnected handled (c2, partially: see BASSA below), routine editor cancels its reload (c2). One c2 fix (unsplittable view statements) introduced the ALTA below.

## Summary: 1 alta, 5 media, 12 bassa

### [ALTA] Renaming a view whose statement the reader could not split drops the view
`object_editor.rs:180-197` (with `461`, `314-329`, `346-354`; test `:1120-1131` asserts the behaviour)

What is wrong: when `view_statement::try_parse` fails, the editor shows the whole CREATE statement (old name inside it) and the name field stays editable. If the user changes the name, `view_save_script(parts = None, renaming = true)` returns `<statement as typed>` + `DROP VIEW <original name>`. The statement still creates/replaces the view under the **old** name, then the DROP removes it. Nothing under the new name is created. `finish_save` then renames the tab to a view that does not exist and notifies "renamed".

Failure scenario: a SQL Server view whose definition starts with a comment (OBJECT_DEFINITION keeps it) or a PostgreSQL/MySQL statement with a prefix the reader does not handle. The user types a new name and clicks Save. `CREATE OR REPLACE VIEW v …` succeeds, `DROP VIEW v` succeeds, and the view is gone. With a plain `CREATE VIEW v` the first statement fails and `stop_on_error` saves it, but the OR REPLACE / CREATE OR ALTER forms that engines return are common. This is data loss, and it comes from the cycle 2 fix for unsplittable statements.

Fix: when `parts` is `None`, disable the name field and refuse a rename (tooltip: rename from the statement text). Or read the name from the typed statement (`view_statement::unquote` of what CREATE names) and compare that with `original_name`. Never append a DROP unless the created name provably differs from the dropped one. Change the unit test to assert that no DROP of the name being created is ever produced.

### [MEDIA] Query builder boxes show only the first 14 columns; the rest cannot be ticked or joined
`query_builder.rs:693-704, 1288, 1412`

What is wrong: `box_rect` clamps the height to `MAX_ROWS = 14`, and both the hit-test list and the drawing use `columns.iter().take(MAX_ROWS)`. There is no scrolling inside a box. Columns 15 and later are invisible and cannot be ticked or dragged onto another column to join. A join that names a hidden column (one loaded from SQL) has no line drawn, because `find` fails at `:1309`.

Failure scenario: tables with 30 columns are common. The user cannot pick `orders.shipped_at` (column 20) in the builder, and a loaded statement joining on it shows no line. The docs say each box shows "its columns".

Fix: give each box its own vertical scroll offset (wheel over the box) with the rows windowed, or let the box grow with a "show all" toggle. Draw join lines to the box edge when the column is scrolled out. Add a kittest that ticks column 20.

### [MEDIA] HAVING with Sum/Average/Min/Max on "*" silently becomes COUNT(*)
`query_builder.rs:997-1025` (UI), `gogosql-sql/src/query_writer.rs:201-213`

What is wrong: the HAVING row offers every aggregate together with the `*` column choice (`("", "")`). The writer turns any HAVING whose column is empty or `*` into `COUNT(*)`, whatever aggregate was chosen. The SQL then says something different from the grid, with no warning.

Failure scenario: the user picks "Sum" and then "*" (which is the default when no aggregated output exists, `:957-963`) with "> 1000". The query runs `HAVING COUNT(*) > 1000` and returns the wrong groups.

Fix: when the column is `*`, offer only Count (force `aggregate = Count` when `*` is chosen), or add a warning `Query_Warning_HavingStar`. In the writer, return an error for a non-count aggregate on `*` instead of rewriting it. Add a unit test.

### [MEDIA] A dashboard whose connection closes silently moves to whatever connection is active
`dashboard.rs:959-963, 1149-1153, 277-281, 338-343`

What is wrong: `on_session_closed` clears `self.session`, and the next frame sets `self.session = active_session(state)`. Unpinned tiles, and the variables' choice queries, then run on another server. With auto-refresh on, the numbers switch servers with only the toolbar label changing. Cycle 4 fixed exactly this for pinned tiles. The dashboard's own connection has the same flaw.

Failure scenario: a dashboard over "Billing PROD" refreshing every 10 s. PROD drops, and DEV is the active editor's connection. The tiles now show DEV figures under the same titles.

Fix: adopt the active session only when the document is created (or when `session` was never set). After a close, keep `session = None` and show `Execution_NoConnection` on the tiles until the user picks a connection. Better still, store the connection id in `DashboardSpec` and reconnect to that one.

### [MEDIA] Monitor lanes format and lay out up to 1,000 rows per lane every frame
`monitor.rs:348-386`

What is wrong: each lane draws an unvirtualized `egui::Grid` of every row (up to `MONITOR_ROWS = 1000`) × every column, calling `display(v)` (an allocation) for every cell, every frame. With auto-refresh the document repaints at least every 500 ms, and on every pointer move. Rule 4 asks for no heavy per-frame work. The dashboard got a `cells` cache in cycle 4; the monitor did not.

Failure scenario: three lanes × 1000 rows × 8 columns means 24,000 string allocations and labels per frame, and the UI stutters while the monitor tab is visible.

Fix: format the cells once when a result arrives (as `TileState::cells` does), and draw them with `TableBuilder::body.rows` (virtualized) instead of a `Grid`.

### [MEDIA] Trigger rename: the editor reloads the old trigger name after a successful save
`trigger_editor.rs:139-153, 159-170, 233-240, 91-97`

What is wrong: after a save, `poll_saved` sets `loaded = false; drop = None` ("a rename changes it"), but `self.node` keeps the old name. The reload scripts the old node. If the body renamed the trigger, the old one no longer exists. Either `script` fails and "Error_MetadataLoadFailed" is reported after a successful save, or it returns `None`. In the `None` case, because `editor.text() == original`, the editor is set to `""` and `original` to `""`, which wipes the text shown. The title, `trigger_replace(…, &self.node.name, …)` and the next DROP also keep the old name.

Fix: read the new name from the saved text (the same header reader the routine editor uses, `routine_header::try_read_name` or a trigger equivalent) and update `node.name`/`node.id` before reloading, as `RoutineEditorDocument::finish_save` does. Never replace the editor text with an empty script.

### [BASSA] Dashboard: editing a tile or variable after removing another one overwrites the wrong entry
`dashboard.rs:1123-1127, 909-915, 483-491, 580-584`

`editing` / `editing_variable` keep an index. If a tile (or variable) before it is removed while the window is open, OK writes over the entry that now has that index. Fix: key the edit by a stable id (a generated uuid in the spec), or close the edit window when an entry is removed.

### [BASSA] Dashboard / Monitor / Query Store tabs are not kept by work sessions
`dashboard.rs` (no `snapshot`), `monitor.rs`, `query_store.rs`; `snapshot.rs:115-188`

These documents return no `DocumentSnapshot`, so switching work sessions or restarting loses them. A dashboard opened from a file is not reopened, and an unsaved dashboard is lost. `docs/features/workspaces.md:66-71` lists what is kept and does not mention them. Fix: add `Dashboard { path, spec }`, `Monitor { sql, connection_ids, refresh }` and `QueryStore { connection_id, view, metric, hours }` variants, and update the doc.

### [BASSA] Monitor key matching with duplicate first-column values miscounts
`monitor.rs:69-98`

With `by_key`, the index keeps the last base row per key. Several rows of `other` with the same key all match that one row (false cell differences against the wrong row), and `missing_rows = base.len() - matched` undercounts. Fix: map key → list of base rows and consume them in order. Add a test with duplicate keys.

### [BASSA] Query Store: a confirmed force/unforce can run on another connection, and errors never clear
`query_store.rs:299-344, 488-497, 648-655, 357-366`

The confirmation stores `(query_id, plan_id)` but not the session. If the connection picker changes before the user confirms, `act` runs `sp_query_store_force_plan` with ids from another server. Also `self.error` is only cleared by `refresh`, so an old error stays above a later successful plan load. Fix: keep the session id in `confirming` and refuse when it differs. Clear `error` at the start of `load_plans`/`load_plan`/`act`.

### [BASSA] Activity monitor lower-cases every cell every frame
`activity_monitor.rs:535, 50-55`

`filter_rows` runs each frame (repaints every 250 ms with an interval, and on hover), lower-casing every cell of every row. Fix: cache the filtered indices (and lower-cased rows) per `(filter, rows revision)`, as the query builder does with `visible_for`.

### [BASSA] Debugger definition still read on an untracked thread
`routine_debugger.rs:313-319`

Cycle 2 asked for the task service. Only the `Disconnected` half was done: the read is still a bare `std::thread::spawn`. It is not listed in the Task Center and not cancelled on close. Fix: use `state.spawn` with a `Metadata_Loading` descriptor (the constructor would need `&AppState`, as the other editors use in `ui`).

### [BASSA] Unnamed inputs (accessibility)
`routine_debugger.rs:614-616` (parameter values), `:894-895` (variable edit); `object_editor.rs:461` (view name, tooltip only); `dashboard.rs:844, 899-904` (tile title, tile SQL; also the literal `ui.label("SQL")`); `query_builder.rs:1035-1036, 1565-1569, 1598, 1845` (HAVING value, output alias, sort priority, row limit); `query_store.rs:528` (hours)

These widgets have no accessible name. Fix: `labelled_by` / `widgets::name_field`, and localize the "SQL" caption.

### [BASSA] Print panel takes a colour from egui visuals, not the theme
`er_print.rs:1161`

`ui.visuals().warn_fg_color` bypasses `theme.rs` (rule 1). Fix: `Palette::of(ui.ctx()).warning`.

### [BASSA] PDF: synthetic bold leaves a thin line width for the next box border
`pdf_font.rs:316-318`, `er_print.rs:390-395, 429-439`

With an embedded TrueType face and no bold sibling, a bold title sets `size*0.03 w` (0.39 pt), which is graphics state and outlives `ET`. The next table's border (`… B`) is stroked at 0.39 pt instead of 0.8 pt. Fix: write `0.8 w` with each box (or wrap text in `q … Q`).

### [BASSA] PDF font lookups re-parse the font for every character
`pdf_font.rs:245-267, 852-856, 864-877`

`glyph`/`covers` build `FontRef::from_index` and a charmap per call. `runs`/`face_for` call them per character per face, and `missing` per distinct char. This is background work, but O(chars × faces) re-parses for large CJK diagrams. Fix: keep a `Charmap` (or a small `HashMap<char, u16>` cache) per `UnicodeFont`.

### [BASSA] A single unreadable schema empties the builder's whole table list
`canvas.rs:161-163, 170-172`

`walk` propagates the first `children` error with `?`, so one schema the login cannot list fails the whole catalogue ("Query_CatalogueFailed") and the builder shows no tables. Fix: skip a failing child (log or count it), and return what was found with a warning.

### [BASSA] Paging decision and page fetch use different rules
`data_editor.rs:48, 310`

`page_sql` pages only when `placement.can_page()`, but `page_fetch(placement.is_some(), …)` does not apply that filter. A dialect returning `Some(WrappingRownum)` from `page_row_limit` (allowed by the trait signature; the default filters it today) would read 201 rows with no OFFSET on every page, so every page shows page 1. Fix: compute `let paging = placement.filter(|p| p.can_page())` once and pass it to both (one owner of the rule).

### [BASSA] Unlocalized "s" unit in refresh pickers
`dashboard.rs:1053, 1060`, `monitor.rs:262`

`format!("{secs} s")` hard-codes the unit, while the activity monitor uses `tf("Activity_Every", …)`. Fix: reuse a localized key in both pickers.

## Resolution

All 18 fixed: renaming a view never drops it (rename disabled with a reason when the statement cannot be split; tested on SQLite); wide query-builder boxes scroll; HAVING on * is Count only; dashboards keep their own connection; monitor lanes virtualized and keyed correctly; trigger renames followed; dashboard, monitor and Query Store tabs kept by work sessions; Query Store actions bound to their connection; debugger definition read as a task; named inputs; theme colour in printing; cached PDF glyphs; one paging rule in the data editor.
