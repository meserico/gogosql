# Audit: Interface documents: designer, SQL editor, ER diagram, data editor (cycle 21)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 21 audit: crates/gogosql-ui/src/documents/ (partial)

Files read completely: table_designer.rs (non-test part, 1-2160), sql_editor.rs, sql_editor/studio.rs
(1-2360, tests skipped), sql_editor/source_map.rs, er_diagram.rs (1-2535, tests skipped),
data_editor.rs (1-782, tests skipped).

NOT read (context limit reached; to be covered by another pass): query_builder.rs, object_editor.rs,
dashboard.rs, er_print.rs, pdf_font.rs, routine_debugger.rs, reports.rs, activity_monitor.rs,
query_store.rs, monitor.rs, trigger_editor.rs, snapshot.rs, canvas.rs, welcome.rs, mod.rs,
plugin_panel.rs.

## Summary: 0 alta, 2 media, 5 bassa

### [MEDIA] A finished SQLCMD expansion runs whatever editor is active, not the one that asked

`crates/gogosql-ui/src/documents/sql_editor/studio.rs:1285-1293`, dispatch in
`crates/gogosql-ui/src/app.rs:800-807`.

In SQLCMD mode, `prepare_run` starts a background task to expand the script (it reads `:r` files)
and returns `None`. When the task finishes, `poll_studio` sends `AppCommand::ExecuteForced(scope)`.
`app.rs` sends that command to `self.active_document`, not to the editor that started the run. The
editor that polls is not always the active one: with two editors docked side by side, both are
drawn and polled every frame.

Failure scenario: SQLCMD mode is on in editor A and the user presses Run. A slow `:r` include is
read. Meanwhile the user clicks into editor B, which is docked beside A. The expansion finishes,
`ExecuteForced(Script)` reaches B, and B runs its whole buffer with `force = true`, which skips the
"discard grid edits" question. A's run never starts, and A keeps `sqlcmd_ready` until its text
changes.

Fix: send `AppCommand::DocumentAction { id: self.id, action: … }`, as the table designer and the
ER diagram already do, or call `self.execute(key.0, true, state)` directly from `poll_studio`, since
the editor already holds `&mut AppState` there. Add a test with two editors.

### [MEDIA] Data editor pages ignore the statement-timeout preference (fixed 60 s)

`crates/gogosql-ui/src/documents/data_editor.rs:349-356`.

`load_page` builds `ExecutionOptions { max_rows, ..Default::default() }`, so
`command_timeout_seconds` is the default of 60 (`gogosql-abstractions/src/execution.rs:44`). The
SQL editor and `workbench::query::run` use `workspace::safety::timeout_seconds(state)` instead. The
grid Apply of the same document goes through `spawn_apply`, which does use the preference.

Failure scenario 1: the user sets the statement timeout to 0 (none) or to 600 s, then opens a large
table with a WHERE filter on a column that has no index. The page read is cut off after 60 s with a
timeout error, although the SQL editor runs the same SELECT without a problem.

Failure scenario 2: the user sets a short timeout (5 s) to protect a production server. The data
editor still waits 60 s.

Fix: set `command_timeout_seconds: crate::workspace::safety::timeout_seconds(state)` in
`load_page`. The same `..Default::default()` pattern is in `results/grid_tools.rs:3650`, which is
outside this area, and should also be checked. Better still, add one helper that builds the
interactive `ExecutionOptions`, so the rule lives in one place.

### [BASSA] Ctrl+click result opens an object of the previous catalogue on the new session

`crates/gogosql-ui/src/documents/sql_editor/studio.rs:1325-1339`, `sql_editor.rs:209-215`.

`catalogue_changed` (session switch, USE or schema picker) clears only the hover caches. It leaves
`ctrl_click`, `expand` and `joins` in flight. When the Ctrl+click lookup finishes, the node found on
the old session is opened with `self.session.clone()`, which is the new session. That gives an
`OpenDataEditor` for a node that may not exist there, or a same-named table in another database.
"Expand *" and "Suggest joins" results are also inserted after a session change. "Expand *" is
guarded only by buffer revision.

Fix: in `catalogue_changed`, cancel and drop `ctrl_click`, `expand` and `joins`, or keep the
session with the pending task and open the node on that session.

### [BASSA] Expand `*` and Suggest joins write unquoted table names and aliases

`crates/gogosql-ui/src/documents/sql_editor/studio.rs:438-451`, `477-500`.

When more than one table is read, the columns are qualified with `alias` or, when there is no
alias, the bare `name` from `read_sources`. That name is not quoted. The same is true of `from` in
the JOIN suggestions. The column names themselves are quoted with `dialect.quote_identifier`.

Failure scenario: in PostgreSQL, `SELECT * FROM "Order Lines" JOIN customers c ON …`. Expanding
`*` writes `Order Lines."id"`, which does not parse. A mixed-case name such as `"Orders"` becomes
`Orders."id"`, which folds to `orders`.

Fix: when the qualifier is the table name, quote it with `dialect.quote_identifier`. A bare alias
the user typed can stay as written.

### [BASSA] A confirmed saved-query delete or overwrite is silently dropped while another file operation runs

`crates/gogosql-ui/src/documents/sql_editor/studio.rs:1919-1922`, `1939-1942`.

`saved_file_op` and `save_query` return without doing anything when `saved_io` is busy. A Delete or
Overwrite that the user has just confirmed in a dialog does nothing, and nothing says so. For
example, the user confirms the delete while an "Insert" read of a large file is still running.

Fix: queue the operation (a small `VecDeque`), or report "busy" with a notification. Do not drop it
without a word.

### [BASSA] Icon-only menu buttons and ER colour swatches have no accessible name

- `crates/gogosql-ui/src/documents/sql_editor.rs:885-898`: the snippets `menu_button` label is the
  snippet glyph alone. `on_hover_text` is not an accessible name.
- `crates/gogosql-ui/src/documents/sql_editor/studio.rs:2000-2162`: the "More" menu
  (`DOTS_THREE_OUTLINE`) has the same problem.
- `crates/gogosql-ui/src/documents/er_diagram.rs:1877-1885`: the header colour swatches are
  clickable `allocate_exact_size` areas with no `widget_info`.

A screen reader reads these as a private-use glyph or as nothing.

Fix: name them with `widget_info(... labeled(Role::Button, true, t("Editor_Snippets") / t("Editor_More") / colour name))`.
The swatches need a localized colour name, or "Er_Color" plus an index. Extend an a11y kittest.

### [BASSA] Editor row-limit bounds written as literals instead of `MAX_GRID_ROWS`

`crates/gogosql-ui/src/documents/sql_editor.rs:181`, `753`.

`with_row_limit` clamps to `1_000_000`, and the DragValue range is `1..=1_000_000`. Both repeat
`MAX_GRID_ROWS` (line 110) as literals. If the constant changes, the picker and the restored value
no longer match the runner's clamp in `effective_row_limit`.

Fix: use `MAX_GRID_ROWS` in both places, so one place owns the rule.

## Earlier fixes checked in the files read

- The table designer widget ids are salted (`push_id(doc)`, combo ids). Checkboxes are named
  through `name_checkbox`. After Apply, the table is read again under `target_node`. The read-only
  index name is disabled.
- Error diagnostics now map through `source_map::RunSources` (they check the revision and floor
  char boundaries). `save_chart` uses `locate_statement` with a char-boundary floor.
- The hover cache is bounded (256). Saved-query I/O runs in the background and the path is
  validated (`saved_query_path`). The explain-options submenu writes the preferences only when
  something changes.
- ER header colours come from `theme::rgb` and `ER_HEADER_SWATCHES`. Notes and colours are counted
  as unsaved work (`marks_changed`). Edit mode uses the DDL generator (`PendingTable::regenerate`).
- The data editor "Use grid filter" combines the filters with `combine_filters`. Pages do not
  change during an Apply (`reload_blocked`).

## Resolution

All 7 fixed: ExecuteForced names its document so a SQLCMD expansion runs only its own editor; one read_options helper applies the statement-timeout preference to every page and grid read; lookups are dropped when the catalogue changes; qualifiers are quoted through the dialect; saved-query file operations are queued; icon-only controls are named; MAX_GRID_ROWS is used throughout.
