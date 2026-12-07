# Audit: Interface: workbench and administration tools (cycle 4)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 4: gogosql-ui workbench/ and admin/

## Summary: 2 alta, 8 media, 12 bassa

Files read completely with the Read tool (line ranges):
- workbench/mod.rs 1-300, shared.rs 1-164, menus.rs 1-162, query.rs 1-66, prefs.rs 1-488, templates.rs 1-272, param_prompt.rs 1-198
- admin/mod.rs 1-36, loader.rs 1-104, terminal.rs 1-119, docs.rs 1-165, backup.rs 1-582, apply_sql.rs 1-576,
  data_compare.rs 1-420 and 420-812, data_compare/script.rs 1-68, data_compare/sorted_rows.rs 1-458, er_export.rs 1-272,
  fake_data.rs 1-433, jobs.rs 1-496, multi_query.rs 1-274, package_editor.rs 1-307, prerequisites.rs 1-251,
  sequence.rs 1-360, schema_compare.rs 1-450, 450-900, 900-1350, 1350-1750, 1750-2081, users.rs 1-660,
  transfer.rs 1-544, scheduler.rs 1-420 and 420-832, explorer_menu.rs 1-420, 420-840, 840-1207
- Also read: tasks.rs (Pending drop semantics), gogosql-data admin.rs 2380-2480 (backup plans), session.rs `script`, db_copy `prepare_statements`.

Earlier fixes checked and still holding: terminal (no `cmd /C`, owner-only macOS script), Run SQL file / schema-compare file read in background, package compile stops after a failed spec, fake data composite-FK tuples and driver-side limit, data compare streaming sorted merge with NULL keys, one shared HTML escaper, users `split_qualified` shared with doubled quotes, workbench shortcuts via `gestures`, atomic `workbench.json`, background saved-query/dashboard reads, backup `run_native` kills and reaps on error, bounded log lines. **One regression:** the data-compare target-table field lost its accessible name (finding 9).

---

### [ALTA] Schema compare drops target objects when the source script cannot be read
`crates/gogosql-ui/src/admin/schema_compare.rs:691, 752, 768-787`

`let script = |s, n, kind| s.script(n, kind).ok().flatten();` turns every error (permission denied, a timeout, a dropped connection, an encrypted SQL Server module, a scripter failure) into an empty string. For a matched pair, `source_ddl = ""` and the target's DDL differ, so the row is `Different`, `include: true` by default, and the script is: the target's DROP (the header check fails on `""`) plus `create(l.kind, "")`, which is no statement. If both sides fail, `"" == ""` marks the row `Identical`, which is also wrong.

Scenario: the user can read the target's view definitions but not the source's (for example a missing VIEW DEFINITION grant on SQL Server). Every view is listed as Different. Apply drops them all on the target and creates nothing.

Fix: keep the `Result`. Mark an unreadable object with its own status (or fail the compare with the error), and never emit a DROP for a row whose source script is empty or failed. Add a unit test that uses a scripter which fails.

### [ALTA] Run SQL file puts a dump of up to 256 MB into an editable egui TextEdit
`crates/gogosql-ui/src/admin/backup.rs:509-537` → `apply_sql.rs:447-470`; also `fake_data.rs:340` (100 000 INSERTs)

`RunSqlFile` reads up to `MAX_LOAD_BYTES` (256 MB) and hands the whole text to `ApplySql`. ApplySql shows `self.sql` in a `TextEdit::multiline` inside a ScrollArea. egui hashes the text every frame to find its layout cache entry, and lays the whole text out into one galley. For a dump of tens of MB, the first frame takes seconds and the galley takes gigabytes, and every later frame re-hashes the text. In practice "Run SQL file" on a real dump freezes the UI or exhausts memory. The fake-data generator at 100 000 rows (about 10-20 MB of SQL) does the same.

Fix: above a threshold (for example 1 MB), show a read-only preview of the first N KB plus the statement count. Keep the full text out of any widget, and split and run it from the owned buffer (or stream it from the file). Add a test for the large-input path.

### [MEDIA] "Open in editor" while ApplySql runs closes the dialog and cancels the run mid-way
`crates/gogosql-ui/src/admin/apply_sql.rs:523-531` (and `Pending` drop in `tasks.rs:20-26`)

The Open-in-editor button stays enabled while `busy`, and it returns `OverlayResult::Close`. Dropping the overlay drops `self.running`, and a `Pending` now cancels on drop. A non-atomic batch is cut at an arbitrary statement: a partial DDL migration, or a dump import half applied. The `after` commands, the `signal` flag and the explorer invalidation are never sent, so the designer and the explorer stay stale.

Fix: disable the button while busy. Alternatively, open the editor without closing the dialog, or `detach()` the run and still invalidate the explorer when it ends.

### [MEDIA] Run logs are unbounded and drawn one label per line every frame
`apply_sql.rs:221-234, 498-511`; `backup.rs:385-398`; `transfer.rs:480-493`

- ApplySql pushes one `LogLine` per statement. A result set adds up to 200 formatted rows, so with "continue after errors" on a large dump the log holds hundreds of thousands of lines. All of them are drawn as `ui.label` each frame (no `show_rows`).
- BackupDialog draws up to 5000 labels per frame while holding `log.lock()`. That blocks the stdout and stderr pipe threads for the whole frame.

Fix: cap the stored lines (keep the head and tail plus counts), use `ScrollArea::show_rows`, and copy what is shown under a short lock.

### [MEDIA] SQL, DDL and plans rebuilt every frame in the admin dialogs (rule 4)
- `schema_compare.rs:1583` `sync_statements(...)` clones every statement of the migration script every frame (hundreds of KB on a large schema). `:1547` `render_script` for the selected row runs every frame too.
- `transfer.rs:459` `db_copy::prepare_statements` (clones the table definition and generates DDL) runs every frame.
- `backup.rs:350-365` `plan()` clones `BackupOptions` and the connected descriptor (the descriptor is cloned whole when not connected-as) and builds the command with password env, every frame.
- `jobs.rs:434-438` `statements()` plus the `join`; `sequence.rs:299` `sql()`; `users.rs:621,625` `problem()` twice and `sql()`.
- `package_editor.rs:226` `package_sync::missing(spec, body)` re-parses the whole package source every frame.
- `scheduler.rs:431` `tasks(state)` clones every task with all its run logs every frame while the Task Center is open.

Fix: cache each preview with the inputs it was built from (as `FormatterOverlay` and `TemplatesOverlay` already do), and recompute on change only.

### [MEDIA] Scheduler reads the saved-exports file from disk on the UI thread every frame
`crates/gogosql-ui/src/admin/scheduler.rs:413-420` (called from `:460`)

`describe()` calls `saved_exports(&state.paths).load()` (file read plus JSON parse) for every expanded Export task on every frame of the Task Center. `start()` (`:302`) and `ScheduleEditor::new` (`:547`) also read it on the UI thread.

Fix: keep the saved exports in the scheduler singleton, loaded once and refreshed on save.

### [MEDIA] Package editor compiles on Production without the acknowledgement
`crates/gogosql-ui/src/admin/package_editor.rs:285-299, 130-170`

Compile runs `CREATE OR REPLACE PACKAGE` / `PACKAGE BODY` directly through `with_connection`. On a Production connection there is no "I understand" checkbox, which every other change goes through (`apply_sql.rs` doc: "every destructive action … go through this one dialog"). On a read-only connection the button is disabled with no reason on hover, against the "disabled with the reason" rule.

Fix: run the two units through `ApplySql::statements(..)` (it already keeps PL/SQL whole), or apply the same ack gate and `on_disabled_hover_text(t("Admin_ReadOnlyBlocked"))`.

### [MEDIA] Query on several servers buffers every row, draws a non-virtual grid, ignores cancel
`crates/gogosql-ui/src/admin/multi_query.rs:160-210, 232-244`

- `c.query(&sql, &[])` reads every row of each server into memory with no limit. The merged result then copies them all as `String`s. A `SELECT *` on a large table across 5 servers can take gigabytes.
- The grid draws up to 5000 × columns labels every frame (no `show_rows`).
- The task closure ignores its cancellation token, and the per-server threads go on after Close.

Fix: pass `CommandOptions { max_rows }` (stream with a cap and show "truncated"), virtualize the rows, and pass `cancel` to every server's query.

### [MEDIA] Fake data primary keys collide with existing rows
`crates/gogosql-ui/src/admin/fake_data.rs:158-161`

An integer primary key without identity gets `row + 1` (1..N). On any table that already holds rows 1..N, every generated INSERT fails with a duplicate key, although the module promises rows that "insert cleanly".

Fix: read `MAX(pk)` with the parent tuples (in the background task) and start after it. Or skip key columns that have a default or sequence. Add a test.

### [MEDIA] Regression: data compare target-table field has no accessible name
`crates/gogosql-ui/src/admin/data_compare.rs:517-518`

`ui.add(egui::TextEdit::singleline(&mut self.target_table))` has no `name_field` or `labelled_by`. Cycle 1 listed this exact field as fixed. Fix: `labelled_by(label.id)`, and extend the accessible-name test to catch bare `TextEdit` in admin/.

### [BASSA] Schema documentation page has hard-coded English headers; file written on the UI thread
`crates/gogosql-ui/src/admin/docs.rs:48, 63, 80, 145`

"Column", "Type", "Null", "Default", "Comment", "Index", "Columns", "Unique", "Foreign key" and "References" are literal English in a user-facing page. The HTML is written with `std::fs::write` inside the continuation, which runs on the UI thread. Fix: `t()` keys in all five locales, and write the file in the `work` closure.

### [BASSA] Unlocalized error and log strings, Debug-formatted errors
`data_compare.rs:97, 434`; `fake_data.rs:382`; `scheduler.rs:218, 281, 292, 306, 334, 379` ("statement(s) run"); `apply_sql.rs:350` ("(line {})"); `scheduler.rs:360` and `schema_compare.rs:1038` use `{error:?}` (Debug struct dumps in a user log). Fix: localization keys (with codes where they are errors) and `Display` / `cards::error_text`.

### [BASSA] Background work that ignores its cancellation token
`fake_data.rs:225, 380` (`CancellationToken::none()`); `schema_compare.rs:408, 462`; `transfer.rs:192`; `package_editor.rs:84, 130`; `users.rs:171, 451, 464`; `sequence.rs:154`; `prerequisites.rs:64`; `backup.rs:95` (SQL plan: Cancel does nothing for SQL Server BACKUP). Closing the dialog now cancels the `Pending`, but these closures take `|_, _|` and keep running, holding the session. Fix: pass `cancel` into the driver calls and check it between steps.

### [BASSA] Schema qualifier stripping has no word boundary and is quadratic
`schema_compare.rs:199-212, 656-670`

`"{schema}."` is removed wherever it appears, including inside another identifier: with schema `s`, `items.id` becomes `itemid`. That can make two different definitions compare equal. The loop also re-lowercases the whole text after every removal. Fix: match only at identifier boundaries (or reuse `name_resolver::schema_references`), in one pass.

### [BASSA] Script and HTML files written synchronously in `ui()`
`schema_compare.rs:1577` (Save script); `docs.rs:145`. Fix: write on the task service.

### [BASSA] Passwords shown in clear in the users dialog's SQL preview
`users.rs:409-425` → `ApplySql`

The password field is masked, but the CREATE USER / ALTER … PASSWORD text shows it in the preview. Copy and "Open in editor" also put it on the clipboard or into an editor (and so into autosave and local history on disk). Fix: mask the literal in the displayed text, keep the real SQL only for execution, and disable Open in editor / Copy for password actions.

### [BASSA] Scheduler: deletes without confirmation; edits overwrite newer runs
`scheduler.rs:490-492` deletes a task, and `:752-767` deletes a saved export (silently breaking the tasks that use it), both immediately and with no confirmation. `:658` `task.runs = self.runs.clone()` writes back the runs captured when the editor opened, so a run that finished while the editor was open is lost. Fix: confirm the deletes, refuse or relink exports that are still referenced, and merge `runs` from the live task on save.

### [BASSA] Spawned child processes are never reaped
`terminal.rs:107-108`, `admin/mod.rs:33`: the `Child` is dropped without `wait`. On Unix each terminal or opened file leaves a zombie until the app exits. Fix: a detached thread that waits on the child.

### [BASSA] Sequence editor says "Not supported" for an invalid number
`sequence.rs:306-315`: in create mode, a non-numeric min, max or cache makes `sql()` return `None`, and the label says `Admin_NotSupported`. Fix: tell the two cases apart (the field already shows "not a number").

### [BASSA] Scheduled script file read without a size limit
`scheduler.rs:328`: `std::fs::read_to_string` on any path. Fix: `file_io::read_limited(.., MAX_LOAD_BYTES)` as the other readers do.

### [BASSA] Saved-keyword scan flag can stick
`workbench/shared.rs:85-94`: if the scan thread panics (for example on a poisoned path), `saved_keywords_loading` stays `true` and keywords are never reloaded. Fix: reset the flag in a drop guard.

### [BASSA] Needless `Arc<Mutex<Vec>>` in the panel query runner
`workbench/query.rs:37-40`: the sink is a local `&mut` closure. A plain `Vec` pushed directly is enough.

## Resolution

All 22 fixed: schema compare marks unreadable objects as errors and never drops them; large SQL files and fake data are streamed statement by statement with a read-only preview, progress and Stop; bounded run logs; cached previews; package compile on Production needs the acknowledgement; multi-server queries are bounded, virtual and cancellable; fake data keys continue from the current maximum; accessible names restored and the guard test tightened; localized and coded errors; cancellation honoured everywhere; passwords masked in the users preview; scheduler confirmations; reaped child processes.
