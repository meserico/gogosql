# Audit: Interface: overlays, administration and workbench (cycle 12)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 0 alta, 6 media, 14 bassa

Audit cycle 12. The area is `crates/gogosql-ui/src/overlays/`, `admin/` and `workbench/`.

**Files read in full:**
- overlays: mod 1-374, preferences 1-339, local_history 1-264, search 1-599, connections_io 1-306, work_sessions 1-111, transfer_history 1-600, wizard 1-321, export_wizard 1-2043, import_wizard 1-2516, connection_editor 1-924, server_properties 1-647, palette 1-519, panes 1-257, confirmation 1-133, lock 1-126, password_prompt 1-93, sql_preview 1-96, about 1-83.
- admin: mod 1-53, loader 1-104, scheduler 1-996, backup 1-634, apply_sql 1-842, run_log 1-184, script_stream 1-422, data_compare 1-823, data_compare/script 1-68, data_compare/sorted_rows 1-458, fake_data 1-638, docs 1-209, er_export 1-303, explorer_menu 1-1212, jobs 1-551, multi_query 1-359, package_editor 1-344, prerequisites 1-250, terminal 1-129, sequence 1-413, transfer 1-562.

**Not read (context budget):**
- admin/schema_compare.rs (2557 lines)
- admin/users.rs (798 lines)
- all of workbench/: menus, mod, param_prompt, prefs, query, shared, templates

Because of this, three cycle 8 fixes are still unverified: the schema compare fixes, and in workbench the Engine dedup and the prefs writes.

**Cycle 8 fixes that still hold:**
- preferences: merge removal, with its test
- local_history: `Option` text
- search: `text_search` with the dialect
- connections_io: cancellation, and saving off the UI thread
- work_sessions: lists cached instead of rebuilt every frame
- transfer history: delete and clear run on a task
- scheduler: `start` no longer re-locks
- apply_sql: SecretMask
- script_stream: byte-safe DELIMITER detection
- er_export: PlantUML escaping
- multi_query: cancel on close
- terminal: GGS-coded, localized error
- transfer: check-box accessible names

### [MEDIA] The import wizard runs a stale CREATE TABLE after Back
- **Where:** `overlays/import_wizard.rs:2190-2196`, `1019-1023`, `1329-1334`, `1947`
- **Problem:**
  - Back only decrements `nav.current` and never calls `enter()`.
  - `enter()` clears `create_statement` only when `step < STEP_SUMMARY`.
  - So when the user goes Summary → Mapping, edits the mapping, then goes Next, the old statement is kept.
  - The DDL preview is skipped, and `run()` creates the table from the old statement: wrong columns or types.
- **Fix:** key the statement to a hash of the mapping, or clear it whenever the mapping is edited.

### [MEDIA] Privacy mode leaks real connection names
- **Where:** each of these shows `descriptor().display_name` instead of `crate::workspace::connection_name()`:
  - `export_wizard.rs:1064`, `1275`
  - `data_compare.rs:498`, `518`
  - `transfer.rs:327`, `353`
  - `multi_query.rs:205`: the server column and the error rows
  - `scheduler.rs:504`, `855`
  - `connection_editor.rs:250`, `289`
  - the transfer_history details: they show `entry.connection_name` as is
- **Scenario:** the user turns privacy mode on to share their screen, and the real names still show in these combo boxes, labels and results.
- **Fix:** route every place that shows a connection name through one helper.

### [MEDIA] Multi-query panics when servers return different column counts
- **Where:** `admin/multi_query.rs:242-252`, `324-339`
- **Problem:**
  - `columns` comes from the first server that answers.
  - Each row keeps its own server's width.
  - `rows_table` creates `m.columns.len()` columns, then calls `row.col` once for every cell of a row.
  - In egui_extras 0.38, an extra `col` hits `log_or_panic!`: debug builds panic, and release builds draw broken cells.
- **Scenario:** `SELECT *` from a table that has a different shape on two servers.
- **Fix:** pad or cut each row to the header width, or group the results by column set.

### [MEDIA] Data compare and fake data keep running after the dialog closes
- **Where:** `admin/data_compare.rs` and `admin/fake_data.rs`
- **Problem:** neither dialog overrides `Overlay::cancel` and neither has a `Drop`, so pressing Escape or Close leaves the background work running.
- **Scenario:**
  - A comparison of a huge table keeps the connections busy and keeps writing its spool files.
  - Fake-data inserts keep going after the dialog is gone.
- **Fix:** implement `cancel` so it cancels the pending task, as multi_query does.

### [MEDIA] ER and HTML documentation exports merge tables whose names collide
- **Where:** `admin/er_export.rs:49-59` (`ident`), `admin/docs.rs:17-20` (`anchor`), `admin/docs.rs:109`
- **Problem:**
  - `ident` maps every non-ASCII-alphanumeric character to `_`, so different names produce the same identifier:
    - `a-b` and `a_b` collide;
    - tables with the same name in different schemas collide;
    - CJK names collapse to `__`.
  - A name that starts with a digit gives an invalid identifier.
  - In the HTML docs, the foreign-key link matches by table name only and ignores the schema.
- **Result:** the Mermaid, PlantUML and DOT diagrams merge distinct tables, and the HTML links point to the wrong table.
- **Fix:**
  - Build each identifier from schema plus name, and make it unique (prefix plus a counter, or a hash).
  - Quote labels separately from identifiers.
  - Match foreign keys on (schema, name).

### [MEDIA] Data compare puts the target table into SQL unquoted
- **Where:** `admin/data_compare.rs`, where the generated script uses `target_table`
- **Problem:** the name is used exactly as typed, so a name with spaces, mixed case or a schema prefix produces wrong SQL. The import wizard handles this with `qualify_target`, which splits the name and quotes each part.
- **Fix:** use the same shared helper here.

### [BASSA] Transfer history entries are written on the UI thread
- **Where:** `export_wizard.rs:873` and `import_wizard.rs:1288`
- **Problem:** both call `state.stores.exports()/imports().add(entry)` synchronously. Cycle 8 moved only delete and clear to a task.
- **Fix:** run `add` on a task as well.

### [BASSA] The scheduler and Task Center do disk and lock work every frame
- **Where:** `admin/scheduler.rs`
- **Problem:**
  - `ensure_loaded` (135-141) and `saved_list` (69-72) read files on the UI thread.
  - `task_center_section` draws while holding the `SCHEDULER` lock, and calls `describe` for every task on every frame.
  - `ScheduleEditor` rebuilds its connections Vec on every frame (852-856).
- **Fix:** load in the background, and cache the list and the descriptions behind a version counter.

### [BASSA] Saved exports can be lost
- **Where:** `admin/scheduler.rs`, `save_exports` against `add_saved_export`
- **Problem:** the editor writes its own snapshot with `write_file`, while `add_saved_export` uses `store.update` on another task. The two writers are not ordered.
- **Scenario:** an export added while the editor is open is overwritten when the editor saves.
- **Fix:** make every write go through `store.update` with a read-modify-write.

### [BASSA] Some errors are shown raw or without a GGS code
- **Where:** `e.to_string()` is used instead of `overlays::error_message` / `error_text` in:
  - `loader.rs:80`
  - `backup.rs:273`, `592`
  - `import_wizard.rs:1152`, `1172`, `1220`
  - `apply_sql.rs:410`, `455`, `600`
  - `script_stream.rs:295`, `309`
  - `prerequisites.rs:108`
  - `sequence.rs:222`
  - `transfer.rs:284`, `288`
- **Errors with no code:** these are created as `GgsError::other(t(..))`:
  - `data_compare.rs:124`
  - `docs.rs:170`
  - `sequence.rs:207`
- **Fix:** use the shared formatter everywhere, and give these errors coded variants.

### [BASSA] The palette's object search ignores cancellation
- **Where:** `overlays/palette.rs:273`
- **Problem:** `find_objects` is called without the cancellation token. Searches made stale by further typing keep running on the reader connection and pile up.
- **Fix:** pass the token through and check it.

### [BASSA] Some work is redone every frame (rule 4)
- **export_wizard:** `summary_lines`, and the key and Arc clones in `cached_groups` (242-253).
- **import_wizard:**
  - the summary lines and `columns_summary`
  - `relax_support().to_vec()` (1760)
  - `source_path.clone()` (1449)
  - the mapping grid (1822-1935) draws every row, with no virtualization
- **connection_editor:** `fallback_name` and the `visible` Vec (506-528).
- **local_history:** a multiline TextEdit laid out over revisions of up to `MAX_LOAD_BYTES`.
- **Fix:** cache these and rebuild them only when their inputs change.

### [BASSA] The export wizard keeps a pending selection across a connection switch
- **Where:** `overlays/export_wizard.rs`, `set_session`
- **Problem:** it clears `restore` but not `pending_selection` or `scope`.
- **Scenario:** objects with the same names get ticked on the new connection.
- **Fix:** clear both in `set_session`.

### [BASSA] Fake data generates colliding keys
- **Where:** `admin/fake_data.rs`
- **Problem:**
  - Text primary keys such as `C{row+1}` and random names repeat, both within one run and across runs.
  - Unique email columns collide on a second run.
- **Fix:** start from the current maximum or use a run-unique token, and deduplicate within the run.

### [BASSA] Data compare refuses large scripts even for Apply
- **Where:** `admin/data_compare/script.rs`, `Outcome::script`
- **Problem:** a script over `MAX_SCRIPT_BYTES` is refused even though `ApplySql` can stream a file.
- **Fix:** stream the spool file to `ApplySql` and to Save.

### [BASSA] A failed revision listing looks like an empty history
- **Where:** `overlays/local_history.rs:64`
- **Problem:** `unwrap_or_default()` hides the read error.
- **Fix:** show the error.

### [BASSA] An edited CREATE that starts with a comment is dropped
- **Where:** `overlays/import_wizard.rs:1333`
- **Problem:** statements that start with `-- ` are filtered out, so a user's edited CREATE that begins with a comment is silently replaced by the generated one.
- **Fix:** strip leading comments before testing whether the text is empty.

### [BASSA] The package editor's Compile skips the confirmation dialog
- **Where:** `admin/package_editor.rs:315-336`
- **Problem:** Compile runs DDL directly, behind an inline Production check box, instead of going through the `ApplySql` preview and confirmation that every other admin change uses. The read-only check is duplicated here.
- **Fix:** send the parts through `ApplySql::statements`.

### [BASSA] Multi-query's read-only check splits with each target's dialect only to classify
- **Where:** `admin/multi_query.rs:208-216`
- **Problem:** this is acceptable, but the refusal is uncoded plain text, and it is mixed into the error rows that show the raw `display_name` (see the privacy finding).
- **Fix:** use a coded error.

### [BASSA] The transfer dialog reloads the mapping when focus leaves the schema box
- **Where:** `admin/transfer.rs:372`
- **Problem:** `changed |= r.lost_focus()` reloads the mapping even when the text did not change, and throws away the user's edits to names and types.
- **Fix:** reload only when the trimmed schema actually changed.

## Resolution

19 fixed, 1 not a defect (data compare and fake data already stop on close), plus the files the audit did not read (schema compare, users, workbench) read in full and fixed: the import wizard drops a CREATE made for an older mapping; privacy names everywhere a connection is shown; multi-query fits rows of another shape; ER and HTML docs keep same-named tables apart; quoted data-compare targets and spooled large scripts; schema compare pairs tables by schema and name; background history, scheduler and preference work; coded errors; cancellable palette and explorer searches.
