# Audit: Interface: app, shell, tools, admin dialogs (cycle 15)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 15: interface app, shell, tools, admin (transfer, jobs), overlays (partial)

## Summary: 0 alta, 4 media, 12 bassa

**Read in full:** app.rs 1-1546; app/work.rs 1-2292; app/saved_connections.rs 1-100; shell/ (mod, window_frame, resize, statusbar, titlebar, toasts, sessions_page) all lines; tools/ (mod, sessions, name_pattern, bookmarks, history, assistant, activity, pg_listen, properties, connections, cart 1-1031, explorer 1-2142, explorer_layouts 1-1335); admin/transfer.rs 1-578; admin/jobs.rs 1-559; admin/fake_data.rs 500-748; state.rs 1-291; commands.rs 1-260; overlays/mod.rs 1-374, lock.rs, password_prompt.rs.

**Not read (budget):** app/demo.rs; overlays/ about, confirmation, connection_editor, connections_io, export_wizard, import_wizard, local_history, palette, panes, preferences, search, server_properties, sql_preview, transfer_history, wizard, work_sessions; admin/ everything except transfer, jobs and the end of fake_data (apply_sql, backup, data_compare*, docs, er_export, explorer_menu, loader, multi_query, package_editor, prerequisites, run_log, schedule r, schema_compare, script_stream, sequence, terminal, users, mod); commands.rs 260-351.

**Earlier fixes verified:** atomic layout write (app.rs:281); saved connections changed off the UI thread (saved_connections.rs); cart and explorer.json go through `JsonFile` (refuse to overwrite unreadable files); one open per bookmark double click (bookmarks.rs:435); privacy names in pickers (pg_listen, cart target, explorer, transfer); cached session list (state.rs:165); no zombie launcher (app.rs:1146). Dropping a `Pending` cancels its task (tasks.rs:20), so the c12 "fake data keeps running" finding is covered by Drop.

### [MEDIA] Work sessions are rewritten on every autosave after the first change
- **Where:** `app/work.rs:906-918`
- **Problem:** `last_saved` is the hash taken *before* `record.updated` is set to now. The next `save()` hashes the new `updated` value, so the hash always differs: the file is written again, `updated` moves again, and `revision` is bumped, which rebuilds the sessions view (with JSON parsing of every stored document).
- **Scenario:** the user moves the mouse; every 20 s the work-session file is serialized and written, even though nothing changed.
- **Fix:** hash after the timestamp is set, or leave `updated` out of the fingerprint.

### [MEDIA] Transfer data and the "Apply directly" dialog ignore the connection safety rules
- **Where:** `admin/transfer.rs:218-274, 550-564`; `admin/apply_sql.rs` (no `safety::rules` call anywhere under `admin/`); fake data goes through ApplySql (`fake_data.rs:546`).
- **Problem:** `docs/features/connections.md:210` says Block structure changes, Block scripts and Block imports are refused. Only the work.rs filter (designers, data editor, import wizard) and the cart (`safety::approve_operation`) check them. Transfer data loads rows and creates tables with only a Production checkbox. ApplySql runs drops, truncates, renames, fake-data inserts, job statements and dump imports without checking the blocks or the Confirm-before-running rule.
- **Scenario:** a connection set to Block imports takes a drag-and-drop transfer or 100 000 fake rows; one set to Block structure changes accepts Drop table from the explorer.
- **Fix:** give TransferData and ApplySql an `Operation`, and route both through `safety::approve_operation`. That makes it the one gate.

### [MEDIA] Privacy mode leaks connection names in the cart
- **Where:** `tools/cart.rs:829` (`item.connection_name` drawn raw); `cart.rs:156` stores `display_name`; the errors at `cart.rs:211, 219` also use `display_name`. `workspace/safety.rs:304` (approve_operation's notification) uses `display_name` too.
- **Scenario:** with privacy on, the cart panel and the "not open" / "read-only" errors show the real connection names.
- **Fix:** route these through `crate::workspace::private_text` / `connection_name`.

### [BASSA] The explorer shows "Connecting…" forever after a failed connect
- **Where:** `tools/explorer_layouts.rs:264-267, 394-401`; `explorer.rs:541-547`
- **Problem:** `pending_select` is cleared only when the session appears. A failed connect, or a cancelled password prompt, leaves the row saying Explorer_Connecting.
- **Fix:** clear it on ConnectAbandoned or a failure. For example, drop it when the id is no longer `is_open_or_opening`.

### [BASSA] Explorer refresh lets old row counts back in
- **Where:** `tools/explorer.rs:108-117` (`Tree::reset`)
- **Problem:** `counts` is cleared but `counts_loading` is not cancelled. The old count queries land in `counts` after the refresh.
- **Fix:** drain `counts_loading` in `reset`.

### [BASSA] The Columns layout hides a level that failed to read
- **Where:** `tools/explorer_layouts.rs:1238-1241`
- **Problem:** a level that is not loaded, not loading, and has an error is treated as a leaf (`break`). Nothing is shown and there is no Retry.
- **Fix:** show the error with Retry, as `FlatRow::Error` does.

### [BASSA] Background loops ignore their cancellation token
- **Where:** `tools/properties.rs:181-219` (up to 500 `table_definition` calls); `tools/cart.rs:469-528` (`compare_with`, which also re-lists the target's tables for every item)
- **Problem:** dropping the Pending cancels the token, but these loops never check it, so the catalogue work runs to the end.
- **Fix:** call `cancel.check()?` in the loops, and list the target's tables once per container in `compare_with`.

### [BASSA] Icon-only menu buttons have no accessible name
- **Where:** `tools/connections.rs:405` (MORE), `tools/explorer.rs:659` (FILTER), `tools/explorer_layouts.rs:875` (PLUS)
- **Problem:** `ui.menu_button(glyph, …)` announces the glyph. Hover text does not set the name.
- **Fix:** `widgets::accessible_name` on the response, with a localized label.

### [BASSA] The Messages log costs a lot for each new line
- **Where:** `state.rs:258-261`; `tools/activity.rs:325-359`
- **Problem:** past 2000 lines, every `add_message` drains the front of a Vec (it shifts 2000 entries). Every new message rebuilds all rows, running `redact_sessions` and the formatting on up to 2000 entries.
- **Fix:** use a VecDeque, and append rows incrementally (rebuild only when the filter, privacy or sessions change).

### [BASSA] The job editor rebuilds its spec every frame and accepts an empty name or body
- **Where:** `admin/jobs.rs:164-172, 147-161, 528`
- **Problem:** `refresh_preview` calls `spec()` every frame, cloning the body, description and native text only to compare them. Apply is enabled with an empty name or an empty body, so the server error is the only check.
- **Fix:** keep a dirty flag set by `changed()`, and validate name and body with a localized reason.

### [BASSA] Transfer waits forever for a target whose connect failed
- **Where:** `admin/transfer.rs:150-155, 307-329`
- **Problem:** `awaiting` is never cleared when the connect fails, so the dialog repaints every 200 ms forever with no target and no message. `acknowledged` also carries over from one Production target to another.
- **Fix:** clear `awaiting` when the id is no longer opening and show the error; reset `acknowledged` when the target changes.

### [BASSA] The sessions view key uses a pointer address
- **Where:** `app/work.rs:268`
- **Problem:** `Arc::as_ptr` as the key can match again: when the list is freed and a new one is allocated at the same address, the key repeats. Also `update_connection`'s `Arc::make_mut` mutates in place, so the address does not change. In both cases renamed names show late.
- **Fix:** use a revision counter bumped on every change to `saved_connections`.

### [BASSA] Per-frame allocations in tree and panel rows (rule 4)
- **Where:**
  - `tools/explorer.rs:1583` clones `caption.to_string()` for each visible row every frame;
  - `tools/pg_listen.rs:80-90` collects a sessions Vec every frame;
  - `tools/activity.rs:16-17` clones the task snapshots every frame;
  - `tools/connections.rs:234` collects the `unsaved` Vec every frame.
- **Fix:** keep `Arc<str>` captions and cache the lists by `sessions_key()` or the tasks' version.

## Second pass

**Also read:**
- `commands.rs` 260-351 (nothing new);
- `admin/fake_data.rs` 1-500 (now read in full);
- egui 0.38 source: `layers.rs` `GraphicLayers::drain`, `memory/mod.rs` `Areas::set_state` / `move_to_top` / `end_pass`, `context.rs` `layer_painter`.

**Checked across the remaining files:** the whole remaining `overlays/` and `admin/`, plus `app/demo.rs`, were searched for `unwrap`, `expect`, `from_rgb` and `display_name`. Every `expect` found is in a test or has its condition checked just before it (data_compare merge, transfer_history, import_wizard). No colours are built outside `theme.rs`. The `display_name` uses found are listed below.

**Still not read in full:** `app/demo.rs`; `overlays/` connection_editor, export_wizard, import_wizard, server_properties, transfer_history, palette, search, preferences, local_history, connections_io, wizard, panes, work_sessions, confirmation, sql_preview, about; `admin/` apply_sql, backup, data_compare (+ `script`, `sorted_rows`), docs, er_export, explorer_menu, loader, multi_query, package_editor, prerequisites, run_log, scheduler, schema_compare, script_stream, sequence, terminal, users, mod. A third pass is needed to cover them.

### [MEDIA] The lock screen's opaque cover is painted over the lock dialog itself
- **Where:** `overlays/lock.rs:50-56`
- **Problem:** the cover is drawn with `ctx.layer_painter(LayerId::new(Order::Middle, "gogosql_lock_cover"))`. The layer is never registered as an area: `layer_painter` does not call `set_state` or `move_to_top`, so it is never in `Areas::order`.
  - `GraphicLayers::drain` (egui-0.38.0/src/layers.rs:263-290) paints a level's ordered layers first, then "areas that are missing in `area_order`".
  - So the cover is painted after every ordered Middle layer, the lock card included. The opaque `p.workbench` fill hides the PIN field and the Unlock button.
  - The accessibility-tree test in `tests/ui_overlay_fixes.rs` cannot see this, because it does not check what is painted.
- **Scenario:** after Lock (Ctrl+Alt+L, or the idle timer), the window shows a plain cover. The PIN can only be typed blind, because the field still holds the focus.
- **Fix:** paint the cover inside the barrier's own backdrop Area: an opaque backdrop for the dialog pushed with `push_barrier`, drawn by `OverlayStack::show`. That layer is ordered and sits under the lock card. Add a kittest that renders the lock screen and checks the card's pixels.

### [BASSA] Fake data overflows NUMERIC(p,s) when s = p
- **Where:** `admin/fake_data.rs` `value_for`, `TypeFamily::Decimal`
- **Problem:** `int_digits = (p - s).clamp(1, 6)` gives at least one integer digit.
- **Scenario:** `NUMERIC(2,2)` (at most 0.99) receives values like `7.42`, and the generated insert fails.
- **Fix:** allow 0 integer digits (emit `0.xx`) when `s >= p`.

### [BASSA] Fake data repeats values in UNIQUE non-text columns
- **Where:** `admin/fake_data.rs` `value_for` (`unique` is used only by the text `fit`)
- **Problem:** a UNIQUE integer, date or decimal column that is not the primary key gets random values: integers from 0..100000 for example.
- **Scenario:** 100 000 rows into a table with a UNIQUE integer column fail on duplicates.
- **Fix:** count on from the column's MAX, as primary keys do (`key_bases` / `is_counted_key`), for every unique integer column; derive unique dates and decimals from the row number.

### Privacy note (part of the MEDIA privacy finding)
- `overlays/export_wizard.rs:1793` names a saved export task after `session.descriptor().display_name`.
- `admin/scheduler.rs:440` names the backup file after `display_name`.

The names are stored, not shown, so these are consistent with saved data. They are listed for the privacy helper review.

## Resolution

All 16 fixed: one safety gate read by every executing dialog (Transfer data, Apply directly, Restore, fake data); privacy names in the cart, notifications, saved task and backup names; the lock cover painted as the barrier's backdrop under the card, checked by a paint-order test; autosave hashes without timestamps; explorer, transfer and Task Center fixes; bounded Messages log; job editor validation; per-frame allocations removed; fake data respects NUMERIC scale and UNIQUE non-text columns.
