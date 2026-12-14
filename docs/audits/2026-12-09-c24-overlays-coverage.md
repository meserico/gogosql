# Audit: Interface: dialogs and wizards, coverage pass (cycle 24)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 24: crates/gogosql-ui/src/overlays/

**Read in full (non-test code):** import_wizard.rs 1-2431, export_wizard.rs 1-1901, connection_editor.rs 1-978,
server_properties.rs 1-646, transfer_history.rs 1-632, search.rs 1-553, palette.rs 1-492, mod.rs 1-354,
connections_io.rs 1-361, local_history.rs 1-344, preferences.rs 1-282, wizard.rs 1-298, panes.rs, confirmation.rs,
lock.rs, work_sessions.rs, sql_preview.rs, password_prompt.rs, about.rs (all lines). Nothing left unread.
Cross-checked: gogosql-transfer service.rs (create_table_statement, import), app.rs SaveExportAsTask,
admin/scheduler add_saved_export, tools/bookmarks.rs, workspace::stored_connection_name, tasks.rs (Pending drop cancels).

**Earlier fixes verified:** stale CREATE after Back now keyed by `shape_fingerprint` (but see finding 1, the
in-flight case is still open); typed passwords never saved; Reset of a shortcut merged (`merge_objects` removes
dropped keys); local history Restore disabled after a failed read; failed revision listing shown; transfer history
writes off the UI thread; connections import saves off the UI thread; search Run disabled on a closed connection;
cancelled object search in the palette.

## Summary: 0 alta, 5 media, 3 bassa

### [MEDIA] Import: a DDL preview still running when the user goes Back is applied to the new mapping
- **Where:** `overlays/import_wizard.rs:974` (create_for set at start), `1324-1326` (result taken on any step),
  `2135-2141` (no new preview while one is pending), `2332-2337` (Back never cancels it), `1443` (run uses it
  without checking the fingerprint).
- **Problem:** the c12 fix keys the statement to `shape_fingerprint`, but only `enter(STEP_SUMMARY)` checks it.
  Summary starts `start_ddl_preview` (fingerprint F1). The user presses Back before it finishes, edits the
  mapping (F2), and presses Next. `forget_stale_create` finds nothing to drop. `ddl_preview` is still `Some`, so
  `summary_step` does not start a new one. Then the old result arrives and `poll` stores it as `create_statement`.
  `run()` sends it as `request.create_statement` with no fingerprint check.
- **Failure:** on a slow or network file, the table is created with the old column names or types. The import then
  fails on the renamed columns, or keeps the wrong types.
- **Fix:** keep one rule for this. Store the fingerprint with the pending preview, and in `poll` accept the result
  only when it still equals `shape_fingerprint()`; otherwise drop it and clear `ddl_preview`. Also cancel
  `ddl_preview` on Back from the summary. In `run()`, pass `create_statement` only when
  `create_for == Some(shape_fingerprint())`. Add a unit test: preview pending, mapping changed, then the old result
  arrives.

### [MEDIA] Export: "Save as task" saves an export the wizard would refuse to run
- **Where:** `overlays/export_wizard.rs:1782-1815`; `app.rs:686`; `admin/scheduler.rs:117`.
- **Problem:** the button shows on the last step whenever a session exists. It never checks
  `step_errors(STEP_SUMMARY)`, which Finish does check at line 1832.
- **Failure:** any of these can be saved as a scheduled export:
  - a restored export whose format plugin is gone (`format_id: None`);
  - an empty destination, or a row limit that is not a number (`row_cap()` then saves 0, "all rows");
  - zero selected objects;
  - a selection taken while the objects are still loading (`model.loading`).

  The task then fails, or exports everything, at its scheduled time with nobody watching. Each click also adds
  another copy with a new `Uuid`.
- **Fix:** enable the button only when `step_errors(STEP_SUMMARY)` is empty (with the reason as disabled hover
  text). After one save, disable it or say that it was saved. Add a UI test.

### [MEDIA] Palette shows bookmark connection names in privacy mode
- **Where:** `overlays/palette.rs:290` (`detail: b.connection_name.clone()`).
- **Problem:** privacy mode masks connection names everywhere else. The Bookmarks panel uses
  `workspace::private_text(state, &b.connection_name)` (`tools/bookmarks.rs:55`), and the palette's own
  saved-connection entries use `connection_name(d)`. The bookmark rows of Open Anything (Ctrl+P) show the real
  name.
- **Failure:** screen sharing in privacy mode, Ctrl+P: the real connection names of every bookmark are on screen.
- **Fix:** build the detail with `stored_connection_name(&b.connection_name, &id)` when `b.connection_id` is set, or
  with `private_text` otherwise, as the bookmarks panel does. Add a privacy test for the palette.

### [MEDIA] Search in source: the 5000-object cap is applied before the schema filter, and silently
- **Where:** `overlays/search.rs:229-231` (the cap inside `walk`), `276-282` (the schema filter afterwards).
- **Problem:** `walk` stops collecting at 5000 objects across all schemas and databases. Only then are the
  objects kept to the schema the user typed. The data search, by contrast, passes the schema to `collect_tables`.
- **Failure:** on a large catalogue, a search limited to schema `sales` can come back with "No results" while
  `sales` holds matches, because its objects came after the first 5000. Nothing tells the user that the list was
  cut.
- **Fix:** apply the schema while walking: skip a Schema node whose name does not match, before descending into
  it. When the cap is reached, set a `truncated` flag in `Found` and show a localized notice (new key in all five
  files). Add a test with a fake session.

### [MEDIA] Sidebar entries and environment segments have no accessible name
- **Where:** `overlays/panes.rs:119-174` (`sidebar_item`: `allocate_exact_size` plus painted text);
  `overlays/connection_editor.rs:839-845` (`environment_picker`: `ui.interact` per segment, painted label).
- **Problem:** neither response gets `widget_info`. The tabs of Preferences and the connection editor, and the
  Development / Staging / Production picker, are clickable widgets with no name for a screen reader. This breaks
  the "every widget has an accessible name" rule. `combo_accessible_names.rs` checks only combo boxes, so the test
  suite does not catch it.
- **Fix:** call `response.widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, label))`
  in `sidebar_item`, and the same with `t(env.key())` for each segment. Add a kittest that finds the Preferences
  sections and the environment segments by name.

### [BASSA] A restored export can turn a folder or zip export into one file written at the folder path
- **Where:** `overlays/export_wizard.rs:712-752`, `842-845`, `1837-1849`.
- **Problem:** restoring ticks only the objects that still exist. When a two-object export into a folder loses
  one object, `is_single()` becomes true and `uses_folder()` false, but `destination` is still the folder path.
- **Failure:** Finish checks whether the "file" exists. The folder does, so the user is asked to overwrite it, and
  the export then fails on a directory. If the folder is gone, an extension-less file named like the folder is
  written.
- **Fix:** after `select_exported`, if `is_single()` changed, propose the path again (`propose_path`), or send the
  user to the destination step with the summary's missing-objects note. Add a model test.

### [BASSA] Per-frame allocations left in dialogs (rule 4)
- **Where:**
  - `server_properties.rs:602-617`: 19 capability labels are `format!`-ed every frame. Build them once, like `facts`.
  - `local_history.rs:223`: `path.display().to_string()` every frame.
  - `panes.rs:213`: `Filter::hit` lower-cases every row label every frame while a search is typed.
  - `work_sessions.rs:48`: `connection_name` per row per frame.
  - `import_wizard.rs:1938` (`duplicates.clone()`) and `1959-1966`: header captions `to_string` per frame.
- **Fix:** cache each with the data it comes from.

### [BASSA] The lock-screen PIN is not wiped after the check
- **Where:** `overlays/lock.rs:166-172`.
- **Problem:** `connections_io.rs` wipes its passphrase on drop (`Passphrase`, `wipe`). The lock PIN is moved into
  the task closure and dropped without being overwritten, so it stays in freed memory.
- **Fix:** move `Passphrase` and `wipe` to a shared helper, and use it for the PIN (and for the password-prompt
  buffer when it is dropped without connecting).

## Resolution

All 8 fixed: a CREATE TABLE preview carries its mapping fingerprint, so a late one is never run; Save as task follows the export's own rules and updates the saved task; one bookmark_names helper masks names in the palette and the Bookmarks panel; the definitions search filters schemas before its cap and notes when results are cut; dialog sidebars and environment segments are named; a restored export that lost objects returns to the destination step; per-frame allocations removed; PINs and prompts are wiped with zeroize.
