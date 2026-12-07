# Audit: Interface: shell, state and main tools (cycle 3)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 3: UI shell, app, stores, docking, tools

Scope (all read fully): `app.rs`, `app/work.rs`, `app/demo.rs` (skimmed: demo-only), `state.rs`,
`commands.rs`, `gestures.rs`, `tasks.rs`, `stores.rs`, `script_files.rs`, `docking.rs`,
`shell/{mod,resize,window_frame,statusbar,titlebar,toasts,sessions_page}.rs`, `motion.rs`,
`theme.rs` (palette tables skimmed, all functions read), `i18n.rs`, `monitors.rs`, `lib.rs`,
`fonts.rs` (functions skimmed), `file_dialogs.rs`, `tools/{connections,explorer,explorer_layouts,sessions,history,activity,cart,pg_listen}.rs`.
Not read: `app/demo.rs` in detail (only feature `demo`), the colour constant tables in `theme.rs`.

Cycle 1-2 fixes verified as correct: background store writer (single ordered channel, joined at
quit and in `on_exit`), `QuitState` (resolve, then close with a 5 s deadline, no UI blocking on
the network), the shortcuts table (`effective()` per entry, most-specific-first sort, Alt+1…9 now
through the keymap), script open/save on background tasks with atomic write and the 32 MB limit
(also for `OpenPath`), toasts hidden while locked, caption/resize/toast accessible names,
monitor clamp in points, `TabRef::Stored` focus checked against `built_for`.

## Findings

**Summary**: 1 alta, 11 media, 10 bassa

### [ALTA] The deployment cart bypasses every safety rule of the target connection
`crates/gogosql-ui/src/tools/cart.rs:159-224` (`copy_to`), started at `:421-430`

"Copy to" runs DDL (`prepare_statements`, `source.script(Create)`), bulk inserts (`copy_table`)
and the user's pre/post scripts (`run_script`, several statements) on the target with
`with_connection(c.execute)`. Only `is_read_only` is checked. The connection's safety rules
(`Block structure changes`, `Block imports`, `Block scripts`) and the Production confirmation are
never consulted: every other path that does this goes through `work::filter` / `safety::check`.
Scenario: a Production connection with "Block structure changes" and "Block imports" on is
chosen as cart target; Copy to creates tables, inserts rows and runs a multi-statement
post-script with no question. Docs (`connections.md:156`) promise "the action is refused".
Fix: before `start`, read `safety::rules(state, target.descriptor())`; refuse with the
`Safety_Blocked*` notification when `block_structure`/`block_import`/`block_scripts` apply, and ask
the Production confirmation (as `EditorRequest::into_command` does). Add a kittest.

### [MEDIA] "Roll back idle transactions" rolls back transactions that are in active use
`crates/gogosql-ui/src/app/work.rs:1294-1309`

The age is measured from the first time `has_pending_transaction()` was seen, never reset by
activity. A user working inside one manual-commit transaction for longer than the limit (or a
long statement running) gets it rolled back; the rollback task waits on the connection gate, so it
runs right after the user's running statement and undoes it. Also, a commit followed by a new
transaction within the 1 s check window keeps the old entry, so the new transaction inherits the
old age. Fix: key the timer on the session's last statement time (the session already tracks
activity for keep-alive; expose `last_activity()`), reset it whenever a statement runs, and skip
sessions with a running task (as `idle()` does with `owner_key`).

### [MEDIA] The editor text (up to 32 MB) is hashed every frame
`crates/gogosql-ui/src/app/work.rs:1167-1203` (`unbounded_warning`, called from `frame`)

Every frame hashes the whole text of the editor in front with `DefaultHasher` (SipHash, roughly
1 GB/s: ~30 ms per frame on a 32 MB script), plus `registry.providers()` and `find_session`.
It also hashes only text and the flag, not the dialect, so switching connection never recomputes.
Fix: key on `editor.editor.revision()` (exists in `code_editor.rs:364`), the document id and the
session id; drop the hash.

### [MEDIA] Restored documents waiting for a connection wake the window twice a second forever
`crates/gogosql-ui/src/app/work.rs:1116-1123`, `:1127-1165`

When a work session is restored and the user declines reconnecting (or the answer "none" is
remembered, or a connect fails), `awaiting`/`deferred` stay non-empty forever. `frame` then asks
for a repaint every 500 ms, and every frame `attach_sessions` calls `open_session_for` per
document, each building `state.sessions()` (a Vec of Arcs). Scenario: open a session with ten SQL
editors, answer "No" to reconnect: the idle app redraws at 2 Hz indefinitely. Fix: re-check only
when `state.sessions_version` moves (store the last seen version), and drop the 500 ms tick.
Same for `quiet` (see BASSA below).

### [MEDIA] Dialogs pushed while locked appear above the lock screen
`crates/gogosql-ui/src/app.rs:1153-1157`, `app/work.rs:950-970`

The lock screen is just an overlay; any overlay pushed later is drawn on top and takes input.
Closing the window (Alt+F4, taskbar) while locked with an open transaction sends `Quit`, and
`on_quit` pushes the confirmation listing document titles and "Open transaction on <connection>"
over the cover, with "Commit and quit" usable without the PIN. Scheduler/plugin/`ShowOverlay`
commands queued from the background do the same. Fix: in `OverlayStack::push` (or in `dispatch`),
while `work.locked` queue new overlays behind the lock (insert below it) or defer them until
`Unlocked`; the quit confirmation should wait for unlock.

### [MEDIA] Renaming a folder can rename a different folder
`crates/gogosql-ui/src/tools/connections.rs:237-254`, `tools/explorer_layouts.rs:523-549`

`renaming.get_or_insert_with(|| (folder, folder))` keeps the first folder whose context menu was
opened. Open folder A's menu, close it without OK, open folder B's menu: the field shows "A" and
OK sends `RenameFolder { from: "A", … }`. Fix: store the folder with the edit and reset it when
`renaming.0 != folder` (or clear it when the menu closes).

### [MEDIA] The cart writes its file to disk on the UI thread at every keystroke, and clones itself twice per frame
`crates/gogosql-ui/src/tools/cart.rs:345-346`, `:542-547`, `:36-40`, `:28-33`, `:321-335`

Each frame the whole cart is cloned twice (`with_cart(|c| c.clone())`, `before = cart.clone()`)
and compared; any change (each character typed in the WHERE filter or the pre/post scripts)
calls `persist` → `save_to` synchronously on the UI thread. The first `with_cart` and Open/Save
via dialog also read/write synchronously. Violates "I/O on background threads" and "no per-frame
allocation". Fix: edit the cart in place under the lock, mark it dirty, and write it through
`Stores`' background writer (add a `StoreWrite::Cart`) after typing pauses.

### [MEDIA] "Export script" of the cart buffers whole tables in memory and cannot be cancelled
`crates/gogosql-ui/src/tools/cart.rs:121-139`, `:391-393`

`with_connection(|c| c.query(SELECT * …))` loads every row of each included table, then builds
one `String` of INSERTs (twice the data), then `log` keeps up to 400 lines and `script` another
full copy. The closure ignores the cancellation token (`move |_|`). A cart holding a 10-million-row
table with "Data" checked exhausts memory. Fix: stream batches (the transfer crate's row
iterator) into a temp file, honour `cancel`, and open the file in the editor (within the 32 MB
limit) or offer save.

### [MEDIA] The explorer tree is not virtualized and allocates per node per frame
`crates/gogosql-ui/src/tools/explorer.rs:1102-1453`

Every expanded node is walked every frame, including off-screen ones: `node_caption(node)` (a
`String`, a localization lookup for folders) is built for `tree_item` even when the row is not
visible (`:1139`) and again for drawing (`:1179`); `tree.children.remove/insert(node.id.clone())`
per expanded node (`:1396-1420`); `tree.multi.iter().any` per node; `node.name.to_lowercase()`
per table with counts on. A schema of 20 000 tables expanded costs tens of thousands of
allocations per frame. Fix: compute a flat list of visible rows once per (tree.version, expanded,
filter) change and draw it with `ScrollArea::show_rows`; build captions only for visible rows.

### [MEDIA] Clickable rows and status-bar indicators have no accessible name
`crates/gogosql-ui/src/widgets.rs:548-567` (`list_row_sensing`, used by `tools/connections.rs:288`, `tools/history.rs:135` via `list_row`), `shell/statusbar.rs:318-342`

`list_row_sensing` allocates a click/drag-sensing rect with no `widget_info`: the connection
rows (double-click connects) and history rows (double-click opens) are unnamed buttons for a
screen reader. The status-bar `indicator` (unread notifications, running tasks) is a clickable
scope without a name either. Fix: take a label in `list_row_sensing`/`indicator` and call
`response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label))`; extend
`combo_accessible_names.rs`-style test to these.

### [MEDIA] The Messages panel formats and lays out up to 2000 lines every frame, and stops following new lines at the cap
`crates/gogosql-ui/src/tools/activity.rs:312-354`, `state.rs:633-636`

All messages are drawn each frame without `show_rows`, each with a timestamp `format`,
`private_text` and `redact_sessions` allocation. Also `stick = messages.len() != seen`: once the
log is capped at 2000 the length no longer changes, so new lines no longer scroll into view.
Fix: count appended messages with a monotonic counter in `AppState` (not `len`), cache the
formatted lines per message (recompute on privacy change), draw with `show_rows`. The
notifications list (`:160`, `snapshot()` cloned and formatted per frame) has the same cost.

### [MEDIA] Cart failures are unlocalized and carry no error code
`crates/gogosql-ui/src/tools/cart.rs:81-84`, `:166`, `:152`, `:216`, `:482`

`GgsError::other("…: the connection … is not open.")`, `"The target connection is read-only."`
are English text shown in the log as `✗ {error}`; the "DDL" checkbox label is literal. Rule: every
visible string localized, errors carry a `GGS-xxx-nnnn` code and key. Fix: dedicated error codes
with keys in the five resource files, `t("Cart_Ddl")`.

### [BASSA] The unsaved-documents quit confirmation is dead code, and the remaining one mislabels non-transaction changes
`crates/gogosql-ui/src/app.rs:672-687`, `:263-267`; `app/work.rs:917-971`

`work::on_quit` always returns `true`, so the `AppCommand::Quit` arm with `unsaved_count` and
`Shell_UnsavedTitle/Message/DiscardAndQuit` never runs. Meanwhile `at_risk` lists unsaved
designers and pending grid edits, but the dialog only offers "Commit and quit"/"Roll back and
quit", both of which silently discard those changes; `docs/features/workspaces.md:93` says only
open transactions are asked about. Fix: remove the dead arm, `unsaved_count` and the keys; offer
"Discard and quit" when nothing at risk is a transaction, and update the doc.

### [BASSA] Explorer hidden-pattern text leaks between connections
`crates/gogosql-ui/src/tools/explorer.rs:545-569`

`hidden_text` is one field refilled only when empty: after editing A's patterns and switching to
B, B's menu shows A's text and any edit stores A's patterns under B. Each keystroke also writes
`explorer.json` synchronously (`:120-126`, also on favourite toggles). Fix: keep `(conn_key, text)`
and reload when the key differs; save through the background writer.

### [BASSA] A PostgreSQL listener started for a session that closed meanwhile stays connected
`crates/gogosql-ui/src/tools/pg_listen.rs:92-114`, `:140-150`

If the session closes while `PgListener::start` runs, `session`/`listener` are cleared but
`connecting` is not; when the thread finishes, `listener` is set again and a dedicated connection
stays open with no session. The start also uses a bare `std::thread` instead of the task service
(not in the Task Center, not cancellable). Fix: clear `connecting` when the session goes; run the
start through `state.spawn`.

### [BASSA] `theme::lerp_color` double-premultiplies translucent colours and duplicates `motion::lerp`
`crates/gogosql-ui/src/theme.rs:635-645`, `motion.rs:105-114`

It reads premultiplied channels (`a.r()`) and feeds them to `from_rgba_unmultiplied`, which
premultiplies again: translucent stops (data bars from `data_bar_low`, `results/grid_tools.rs:1412`)
come out darker than intended. Two lerp helpers with different semantics break "one place owns
the rule". Fix: one helper in `theme.rs` (premultiplied blend), `motion::fill` calls it.

### [BASSA] Per-frame allocations in the shell and panels
- `tools/connections.rs:144-163`, `explorer_layouts.rs:93-114`: every saved `ConnectionDescriptor`
  (with its parameter map) is cloned each frame, `by_folder` clones them again, names lowercased
  per frame.
- `app.rs:1259`, `shell/statusbar.rs:289`, `app/work.rs:1118`: `tasks.active()` builds a Vec three
  times per frame; `statusbar.rs:243-251` clones `server_info()` twice.
- `docking.rs:427`: `d.title()` allocates a `String` per tab per frame just to hash the cache key;
  `title()` then clones the cached `WidgetText`.
- `shell/toasts.rs:186-187`: title and message re-localized per toast per frame.
- `tools/history.rs:45-49`: the search text cloned into the key each frame.
Fix: cache by the relevant versions (`sessions_version`, settings revision, localization version).

### [BASSA] The window placement is written to disk every 30 seconds on the UI thread
`crates/gogosql-ui/src/app.rs:1269-1273`

eframe's `persistence` feature calls `App::save` at its autosave interval; each call does
`write_atomic` of `window.json` even when the placement did not move. Fix: write only when it
changed since the last write (or only at quit, which `shutdown_sequence` already does).

### [BASSA] Bookmark files read and written on the UI thread
`crates/gogosql-ui/src/app/work.rs:1530-1547`, `:1914-1940`

`BookmarkObject` and `ToggleBookmark` call `bookmarks.load()` and `add/remove` synchronously.
`toggle_line_bookmark` also copies the whole editor text to find the caret line. Fix: go through
the stores' writer; count lines on `editor.text()` without copying.

### [BASSA] Quiet-reconnect markers and deferred snapshots leak when a connect does not happen
`crates/gogosql-ui/src/app/work.rs:1356-1369`, `:1823-1826`

`quiet.insert(c)` is done before `Connect`; if the password prompt is cancelled or the connect
fails, the marker stays, so the next manual connect of that connection opens no editor, and the
reopened tab pops up whenever that connection is next opened. Fix: clear `quiet` (and the
matching deferred snapshot) when the connect task fails or the prompt is cancelled.

### [BASSA] Leftover and repeated-confirmation nits
- `tools/cart.rs:548`: `let _ = tf;` is dead.
- `app.rs:1153-1156`: a second window close while the quit confirmation is open pushes another
  identical confirmation on the stack. Fix: ignore close requests while a quit dialog or
  `QuitState::Resolving` is pending.

## Resolution

All 22 fixed: the deployment cart's Copy to goes through the shared safety gate and Production confirmation; idle-transaction rollback measures real idle time; no per-frame hashing or 2 Hz wake-ups; the lock screen stays above every dialog; folder rename targets the right folder; the cart saves in the background and streams its export script; the explorer tree draws only visible rows; accessible names for list rows; the Messages panel is virtualized; coded cart errors.
