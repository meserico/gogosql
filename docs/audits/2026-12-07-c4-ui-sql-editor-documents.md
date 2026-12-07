# Audit: Interface: SQL editor and documents (cycle 4)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 4: SQL editor, documents, safety

Files read fully: documents/sql_editor.rs, documents/sql_editor/studio.rs, documents/mod.rs,
documents/data_editor.rs, documents/table_designer.rs, documents/er_diagram.rs,
documents/dashboard.rs, documents/welcome.rs, workspace/safety.rs. Nothing in the area was left
unread. (Helpers outside the area were read only where a finding depends on them:
editor/decorations.rs `error_span`, workbench/prefs.rs `update`/`save`, docking.rs tab marks.)

## Summary: 1 alta, 12 media, 11 bassa

### [ALTA] Error diagnostics use offsets of rewritten statements and can panic the UI
`documents/sql_editor/studio.rs:679-683, 657-659, 819-848`; `editor/decorations.rs:25-29`

**What is wrong:** `prepare_run` replaces parameters and sets `s.length = s.text.len()` (the
substituted length) while `start_offset` still points into the buffer. In SQLCMD mode
`script.statements(dialect)` returns offsets into the *expanded* script, not into the buffer.
`push_result` then decides whether the statement is still "in the buffer" with
`statement.text.trim_start().get(..20)`: on non-ASCII text byte 20 is often not a character
boundary, `get` returns `None`, `unwrap_or("")` gives `""`, and `starts_with("")` is always true.
The check passes and `error_span(&buffer, (start, start + length), error.statement_offset)` runs
with an `end` that does not belong to the buffer. `error_span` clamps `end` to `text.len()` but
never to a character boundary, then slices `&text[at..end]`.

**Failure scenario:** PostgreSQL, buffer `SELECT :value, 'èè' FROM nope;` with `:value` = `x`.
The parameter (6 bytes) becomes `'x'` (3 bytes), so `end` moves 3 bytes left. Here it lands
inside a two-byte `è`. The server reports a position, `at` falls inside the span, and the
slice panics. The whole application crashes on an ordinary query error. Without a panic, the red
underline lands on the wrong text, also after SQLCMD expansion or an edit made during the run.

**Fix:** keep the source span of each statement apart from its executed text. Carry
`source_offset`/`source_length` through `PreparedRun` (or keep the original `StatementInfo`
next to the rewritten one) and map errors back only when the statement came from the buffer
untouched. Replace the 20-byte `get` with `floor_char_boundary`. In `error_span`, floor `end` to a
char boundary. Add a test with a substituted parameter and a non-ASCII tail.

### [MEDIA] Values window asked twice when the connection requires a confirmation
`documents/sql_editor/studio.rs:801-803`, `documents/sql_editor.rs:340-347`

**What is wrong:** Run in the values window sets `approved`, calls `execute`, then resets
`approved = None`. If `safety::approve` queues a confirmation (Production, a write, or an
UPDATE without WHERE), the rerun `ExecuteForced(scope)` reaches `prepare_run` with
`approved == None`. The values window opens again. The bypass key only matches if the user
types exactly the same values again.

**Failure scenario:** on a Production connection, running `UPDATE t SET a = :v WHERE id = :id`
asks for the values, then asks for confirmation, then asks for the values again. If the user
changes a value the second time, the confirmation appears again.

**Fix:** keep the approved values until the run actually starts or is refused, keyed by scope
(as `sqlcmd_ready` is). Clear them in `begin_run` or on Cancel.

### [MEDIA] Explain options submenu rewrites workbench.json every frame on the UI thread
`documents/sql_editor/studio.rs:1620-1627`

**What is wrong:** `prefs::update(|s| { ui.checkbox(...) ... })` runs on every frame while the
submenu is open. `update` always calls `save()`, which serializes the whole preferences and
does `write_atomic` synchronously.

**Failure scenario:** hovering the "Explain options" submenu writes the preferences file about
60 times a second: disk churn, stutter on slow or network home folders, and a lock held on the
UI thread.

**Fix:** copy the four flags out, show the checkboxes on the copy, and call `prefs::update` only
when a checkbox `.changed()`.

### [MEDIA] Editor decorations redo whole-buffer work and clone preferences every frame
`documents/sql_editor/studio.rs:1194-1261` (called from `sql_editor.rs:1161`)

**What is wrong:** every frame, `decorate` does all of this:
- splits the whole buffer (`d.split(text)`, with no size cap) to find the current statement;
- runs `params::find` over up to 200 KB;
- takes `prefs::snapshot()`, a clone of the whole preferences (templates, variables, reports);
- rebuilds the triggers and macros lists, cloning every template body and every saved-keyword
  body;
- clones all diagnostics.

`side_panel` (outline) splits the buffer every frame as well. This breaks rule 4 ("no heavy
work or allocation per frame").

**Failure scenario:** a 5 MB migration script open in an editor is split and its statements
cloned 60 times a second while the caret blinks: high CPU, and typing lags.

**Fix:** cache the split (and the parameter spans) keyed by the editor's text revision. Rebuild
triggers and macros only when the prefs `REVISION` or the saved-keywords generation changes.
Keep diagnostics in place instead of cloning them.

### [MEDIA] Hard-coded "Ctrl+9" / "Ctrl+0" in the editor menu (cycle-2 fix incomplete)
`documents/sql_editor/studio.rs:1650, 1660`

**What is wrong:** cycle 2 moved the keys to `gestures::PICK_DATABASE`/`PICK_SCHEMA`
(`studio_keys` uses `effective`). The menu labels are still the literals `"{} Ctrl+9"` and
`"{} Ctrl+0"`. "Duplicate line" right below already uses `.shortcut_text(gestures::text(&effective(..)))`.

**Failure scenario:** on macOS, or after rebinding in Preferences > Keyboard, the menu shows a
shortcut that does nothing.

**Fix:** use `.shortcut_text(gestures::text(&gestures::effective(&PICK_DATABASE)))` and the same
for `PICK_SCHEMA`. Update `docs/features/sql-editor.md:174` to name the default only.

### [MEDIA] Every statement result copies the whole editor buffer
`documents/sql_editor/studio.rs:820`

**What is wrong:** `push_result` starts with `let buffer = self.editor.text().to_string();` for
each result that arrives. It only needs `&str`.

**Failure scenario:** a 2 MB script of 20,000 INSERTs copies 40 GB of memory while the
results stream in. The run's UI thread stalls for seconds.

**Fix:** borrow the text (`let buffer = self.editor.text();`) and finish the borrow before
`self.results.push_decorated`, or compute title, chart and diagnostic in a helper that takes
`&str`.

### [MEDIA] A dashboard tile with its own connection silently runs on another one
`documents/dashboard.rs:253-266`

**What is wrong:** when `tile.connection` is set but that connection is not open,
`session_for` falls through to the dashboard's session, or to the active session. No message
is shown.

**Failure scenario:** a tile pinned to "Billing PROD" shows numbers from "Billing DEV" (the
dashboard's connection) because PROD is not connected. The tile looks normal and the numbers
are wrong.

**Fix:** if `tile.connection` is `Some` and no open session has that id, set
`tile.error = tf("Dashboard_TileConnectionClosed", [name])` (new key in all five files). Or
offer to connect through `AppCommand::Connect`. Never fall back.

### [MEDIA] Table designer after Apply: renamed table unreadable, new table stays in "create" mode
`documents/table_designer.rs:1417-1424, 1682-1697, 690-695`

**What is wrong:** when the Apply dialog signals success, the designer reloads only
`if self.node.is_some()`, and it reads the old `node`.
- If the table was renamed, `table_definition(&old node)` finds nothing, `cannot_read` is set,
  and the document shows "Designer_CannotRead".
- A new table has `node == None`, so nothing is reloaded. The design keeps `original == None`,
  the script is still `CREATE TABLE`, Apply stays enabled, and `has_changes()` stays true. Closing
  the tab asks about unsaved work that is already in the database.

**Failure scenario:** the user creates table `t` and clicks Apply; it succeeds. They add a column
and Apply again: the CREATE TABLE runs a second time and fails with "already exists".

**Fix:** on `applied`, build the node from the design's current schema and table name
(`dialect.qualified_name`), store it in `self.node`, then reload.

### [MEDIA] ER diagram header colours defined as RGB literals outside theme.rs
`documents/er_diagram.rs:688-697`

**What is wrong:** `TABLE_COLORS: [[u8; 3]; 7]` holds raw RGB values in the document. This
breaks rule 1: no colour values outside `theme.rs`, so changing the palette is a one-file change.

**Fix:** move the swatches to `theme.rs` as a named token (for example `ER_HEADER_SWATCHES`) and
use it here.

### [MEDIA] ER edit mode writes foreign-key SQL by hand and offers it where the engine cannot run it
`documents/er_diagram.rs:842-907`

**What is wrong:** `propose_foreign_key` writes `ALTER TABLE … ADD col type` and
`ADD CONSTRAINT … FOREIGN KEY` with `format!` instead of going through the DDL generator
(`dialect.ddl().generate_alter`, which `add_column_statements` already uses). Only SQLite is
excluded. Engines whose ALTER cannot add a foreign key afterwards still get the script (DuckDB,
to my knowledge, has no `ADD CONSTRAINT`), and it fails only at Apply. Columns the script adds
are also not put into `added`, so the box does not show them.

**Fix:** build a modified `TableDefinition` (the new column if needed, plus the new
`ForeignKeyDefinition`) and call `generate_alter`. Show the generator's limitations and refuse
the link with the reason, as the project rule asks ("an engine that cannot do something shows it
disabled, with the reason").

### [MEDIA] Table designer checkboxes have no accessible name
`documents/table_designer.rs:886, 888, 890, 914`

**What is wrong:** the Nullable, Primary key, Auto increment and Stored checkboxes are
`ui.checkbox(&mut …, "")`, with an empty label and no `widget_info`. A screen reader announces
an unnamed checkbox in every column row. This breaks "every widget has an accessible name". The
same goes for the column name, default, computed and comment `TextEdit`s, which have no label.

**Fix:** give each one a `widget_info` with the column header text and the column name (for
example "Nullable, column id"). Extend the accessibility guard test to cover `checkbox(.., "")`.

### [MEDIA] Saved queries: Save silently overwrites, file I/O on the UI thread, Delete errors ignored
`documents/sql_editor/studio.rs:1491-1519, 1553-1565`

**What is wrong:** Save writes `std::fs::write(&path, …)` without checking whether the file
exists. `create_dir_all`, `write`, `read_to_string` (Insert) and `remove_file` (Delete) all run
on the UI thread, which breaks "the interface never blocks". `let _ = std::fs::remove_file`
drops any failure without telling the user.

**Failure scenario:** typing the name of an existing saved query and clicking Save replaces it
without a question; the old text is lost. On a network profile folder the window freezes while
the file is written.

**Fix:** ask with a `Confirmation` when the file exists. Do the write, read and delete with
`file_io::spawn_write` and `state.spawn`. Report a failed delete with a coded error.

### [MEDIA] Data editor "Use grid filter" throws away the typed WHERE
`documents/data_editor.rs:575-592`

**What is wrong:** the button sets `self.filter = where_sql(...)`, which replaces the user's
WHERE. The grid filter was applied to rows that already matched that WHERE.

**Failure scenario:** WHERE `country = 'IT'`, then a grid filter `amount > 100`, then "Use grid
filter". The server now returns every country with amount > 100: the result is wider than what
the grid showed.

**Fix:** combine the two: `(old) AND (grid)` when the old filter is not empty. Add a unit test
for the combined text.

### [BASSA] Grid apply result dropped when its tab is gone
`documents/sql_editor.rs:560-580`

**What is wrong:** the outcome is handled only `if let Some(grid) = self.results.grid_mut(tab)`.
If the user confirmed "discard and run" during the apply, `clear_unpinned` has removed the grid.
The apply error (or its statements in Messages) is then silently lost.

**Fix:** report errors and messages outside the `if let`, and only update the grid inside it.

### [BASSA] Hover cache unbounded; hover card text not localized
`documents/sql_editor/studio.rs:85, 1058, 203-243`

**What is wrong:** `hover_cache` grows with every distinct word hovered, for the life of the
tab. Rule 4 asks for bounded caches. The card uses the literals "TABLE"/"VIEW" and
`format!("{:?}", n.kind)` (for example "StoredProcedure"), which are not localized.

**Fix:** cap the cache (an LRU of about 256 entries) and clear it on `set_session`. Use the
localized kind label the explorer already shows.

### [BASSA] Welcome page shows default shortcuts, not the user's
`documents/welcome.rs:154`

**What is wrong:** `gestures::text(&shortcut)` formats the built-in default. After a rebind the
page lists keys that no longer work.

**Fix:** `gestures::text(&gestures::effective(&shortcut))`.

### [BASSA] Unlocalized visible strings
`documents/table_designer.rs:909` (`hint_text("expr")`); `documents/dashboard.rs:747, 754`
(`"max {}"`, `"min {}"` on the sparkline)

**Fix:** add keys (for example `Designer_ComputedHint`, `Dashboard_Max`, `Dashboard_Min`) to all
five language files.

### [BASSA] Table designer widget ids not salted per document
`documents/table_designer.rs:842, 1014, 1562, 880, 1168, 1276, 1287, 1300`

**What is wrong:** `"designer_columns"`, `"designer_constraints"`, `"designer_script_scroll"`,
`("designer_type", index)`, `("ix_col", …)` and `("fk_del"/"fk_upd"/"fk_col", …)` do not include
`self.id`. Two designers docked side by side share combo popups and scroll state. The same class
of problem was fixed for the print panel in cycle 2.

**Fix:** add `self.id` to each salt (pass it into the static `*_ui` helpers).

### [BASSA] Per-frame clones in data editor and dashboard
`documents/data_editor.rs:351`; `documents/dashboard.rs:652, 785-788`

**What is wrong:**
- The data editor copies the page rows: `set.rows.rows.clone()` copies up to
  `(page+1)*200+1` rows on engines without OFFSET. `Arc::try_unwrap` or a slice would avoid it.
- `tile_ui` clones each `TileSpec` (its SQL included) every frame.
- Table tiles format up to 200 × N cells with `display()` every frame.

**Fix:** move the rows out of the `Arc`. Borrow the spec. Cache the formatted cells per result.

### [BASSA] "UPDATE without WHERE" check misreads bracketed identifiers and backslash escapes
`workspace/safety.rs:22-59`

**What is wrong:** `words_only` blanks `'…'`, `"…"` and `` `…` `` but not `[…]`, and it ends a
literal at a `\'` (MySQL escape). `UPDATE t SET [where] = 1` counts as bounded, so no warning is
shown. With `'it\'s'` the rest of the statement is read inside a literal.

**Fix:** blank `[ … ]` when the dialect uses brackets, and honour the dialect's backslash
escapes (the splitter options already describe both). Add cases to `writes_without_where_are_found`.

### [BASSA] ER notes and colours are lost on close without a question
`documents/er_diagram.rs:1699-1701, 1717-1727`

**What is wrong:** `has_unsaved_work` looks only at `pending`. `snapshot` does not keep notes,
colours, notation, depth or positions. Notes the user typed disappear when the tab closes or a
work session is restored.

**Fix:** include the layout (`self.layout()`) in the snapshot, or count notes and colours changed
since the last layout save as unsaved work.

### [BASSA] `neighbours` reads a schema more than once
`documents/er_diagram.rs:435-436`

**What is wrong:** `schemas.dedup()` removes only consecutive duplicates. Picked tables from
schemas A, B, A read schema A twice: every table definition is fetched again and pushed twice
into `all`.

**Fix:** `sort()` before `dedup()`, or collect the schemas into a set.

### [BASSA] Expression grid edits replace the literal in every statement
`documents/sql_editor/studio.rs:1779-1788`

**What is wrong:** `s.replace(&literal, expr)` runs over all statements of all changes. If
another row's key or old value has the same text as the marker literal (for example a cell that
really holds `'\now()'`), its WHERE is rewritten too, and the wrong row is updated or none.

**Fix:** generate each change's statement separately and replace only inside the SET/VALUES
part of its own statement. Better, have the writer accept raw-expression values.

### [BASSA] Saved-query name can escape the folder on Windows
`documents/sql_editor/studio.rs:1496-1500`

**What is wrong:** `..` and empty parts are filtered out, but a part like `C:` (or `\\server`
after `\` is turned into `/`) is pushed onto `PathBuf`. On Windows, a part with a prefix
replaces the whole path, so the name `C:/temp/x` writes outside `queries/`.

**Fix:** keep only `Component::Normal` parts (`Path::new(part).components()`) and refuse any
name that yields something else.

## Resolution

All fixed: one source map from executed text to editor ranges ends the non-ASCII error-span crash; the values window asks once; no per-frame preference writes or buffer splits; effective shortcuts shown; dashboard tiles never fall back to another connection; ER colours in theme.rs and foreign keys through the engine's DDL generator; saved queries in the background with overwrite confirmation; the grid filter combines with the typed WHERE; the table designer re-reads a renamed or created table, names every field and salts its ids; the unbounded-write check understands bracketed names and escapes. Also: SQL Server Agent steps keep their database; SQLite Add CHECK opens the designer's Constraints tab.
