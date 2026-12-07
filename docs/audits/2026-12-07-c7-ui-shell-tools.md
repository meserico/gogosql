# Audit: Interface: shell, app and tools (cycle 7)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 7: UI shell, tools, app, state

## Summary: 1 alta, 4 media, 8 bassa

Files read completely with the Read tool, by line range:

- `app.rs` 1-480, 480-960, 960-1432
- `app/work.rs` 1-400, 400-800, 800-1250, 1250-1700, 1700-2141
- `app/demo.rs` 1-363
- `tools/explorer.rs` 1-520, 520-1040, 1040-1560, 1560-2044
- `tools/explorer_layouts.rs` 1-560, 560-1121
- `tools/cart.rs` 1-500, 500-963
- `tools/properties.rs` 1-614; `tools/connections.rs` 1-554; `tools/activity.rs` 1-449;
  `tools/pg_listen.rs` 1-317; `tools/history.rs` 1-240; `tools/assistant.rs` 1-186;
  `tools/sessions.rs` 1-125; `tools/name_pattern.rs` 1-113; `tools/bookmarks.rs` 1-96; `tools/mod.rs` 1-63
- `shell/titlebar.rs` 1-576; `shell/sessions_page.rs` 1-474; `shell/toasts.rs` 1-382;
  `shell/statusbar.rs` 1-171; `shell/resize.rs` 1-100; `shell/window_frame.rs` 1-54; `shell/mod.rs` 1-27
- `commands.rs` 1-343; `gestures.rs` 1-229; `state.rs` 1-245; `stores.rs` 1-526; `tasks.rs` 1-128;
  `widgets.rs` 1-795; `theme.rs` 1-756; `phase2.rs` 1-253; `lib.rs` 1-155

No file in the area was left unread.

Cycle 3 UI shell fixes checked and still in place: the cart copy goes through `safety::approve_operation`
(`cart.rs:548`). The editor hash is replaced by the revision key (`work.rs:1250`). Restored documents
are re-checked only on `sessions_version` (`work.rs:1184`). The lock screen is a barrier
(`work.rs:1955`). The folder rename matches `from` or `from/` (`work.rs:1769`). The cart is written
off the UI thread after a pause (`cart.rs:90`). The deployment script streams to a temp file and can
be cancelled (`cart.rs:233`). The explorer tree is virtualized (`explorer.rs:1274`). The status-bar
indicators have names (`statusbar.rs:145`). The Messages panel uses `show_rows` with `messages_rev`
(`activity.rs:401`). The hidden-pattern text is keyed by connection (`explorer.rs:609`). The listener
of a closed session is dropped (`pg_listen.rs:93`). `lerp_color` keeps premultiplied channels
(`theme.rs:650`). Placement is deduplicated and written in the background (`stores.rs:408`). Bookmark
writes go through the background writer. Quiet markers are cleared on an abandoned connect
(`work.rs:895`).

One cycle 3 fix is incomplete: the quit dialog still calls grid edits transactions (see MEDIA 1).

### [ALTA] A quiet restore attaches the wrong connection to the editor in front
`crates/gogosql-ui/src/app.rs:428-448` (`connected`), with `app/work.rs:673-678` and `:1179-1205`

`connected()` gives the new session to the active editor whenever that editor has no session
(`editor.session_ref().is_none()`). It does this even for connections opened quietly by a
restore, where `take_quiet` only stops the new editor from opening. When a work session is
restored, SQL editors waiting for their own saved connection are built with `session: None` and
recorded in `awaiting`. The first quiet reconnect to finish therefore binds the front editor to
whatever connection opened first. `attach_sessions` then skips that editor, because its
`session_ref()` is no longer `None`, so it never receives the connection it was saved with.

Scenario: a work session has editor 1 (saved on "Prod") in front and editor 2 (on "Dev").
Reconnect-all opens both, and Dev answers first. Editor 1, the script written for Prod, is now
bound to Dev. The reverse is worse: a script written for Dev ends up running against Prod. Ctrl+Shift+T
(`reopen`, `work.rs:1449-1455`) has the same problem.

Fix: have one place own the rule. An editor listed in `work.awaiting` (it has a saved connection)
must never take an unrelated session. `connected()` should skip the "editor in front takes the new
session" rule when the front document is awaiting a different connection id, or when the connect
was quiet. Add a headless test: two awaiting editors, the connections open in reverse order, and
each editor ends on its own connection.

### [MEDIA] The quit dialog still offers "Commit / Roll back" for grid edits that are not transactions (cycle 3 fix incomplete)
`crates/gogosql-ui/src/app/work.rs:944-972`, `:1003-1011`; `app.rs:1019-1044`; `documents/data_editor.rs:471`, `documents/sql_editor.rs:1121`

`at_risk` sets `transactions |= d.has_uncommitted_changes()`. That method is `true` for a data
editor with unapplied grid edits (`has_unsaved_work`) and for an SQL editor whose result grid has
pending edits, neither of which is a database transaction. The dialog then offers only
"Commit and quit" and "Roll back and quit". `quit_resolving` commits or rolls back only the sessions
where `has_pending_transaction()` is true, so the grid edits are never applied.

Scenario: the user edits three rows in the data editor and closes the window. The dialog says
"Commit and quit"; the user picks it. Nothing is written, and the edits are lost without notice.

Fix: `at_risk` should only report `transactions` for `status().pending_transaction` or the
session's `has_pending_transaction()`. When the only risks are pending edits, show
"Discard and quit", or make "Commit" apply the grid edits first. Update
`docs/features/workspaces.md` and add a test.

### [MEDIA] The assistant reads the whole schema and the keychain on the UI thread
`crates/gogosql-ui/src/tools/assistant.rs:30-49`, `:51-79`

`ask()` runs on the UI thread from the button handler. When "send schema" is on, it calls
`schema_summary`, which runs `collect_tables` and then `session.table_definition` for up to 200
tables, all synchronously on the session's connection. It also reads the API key through
`state.stores.app_secret` (the system keychain) on the UI thread. Only the HTTP call runs on
another thread, and that thread is a bare `std::thread::spawn`: it is not on the task service, so it
does not appear in the Task Center and cannot be cancelled. The failure is shown as
`format!("{}: {e}", ...)`, with an unlocalized error and no code.

Scenario: on a remote PostgreSQL server with 200 tables, clicking "Write SQL" freezes the window for
the length of 200+ catalogue round trips. With a locked keychain, the window freezes until the
keychain prompt is answered.

Fix: move the schema collection, the secret read and `ai::ask` into one `state.spawn` task, with a
`Pending` and a cancel button. Report failures through the task service (code plus localization key).

### [MEDIA] The Columns explorer layout is not virtualized and allocates per node per frame
`crates/gogosql-ui/src/tools/explorer_layouts.rs:1022-1093`, `:936-945`, `:968-973`

The default tree was virtualized in cycle 3. The Columns strategy still draws every child of every
open level, every frame. For each node it builds `node_caption` (a `String`), calls
`caption.to_lowercase()` while filtering, clones the node through `dnd_set_drag_payload(node.clone())`,
and builds a context-menu closure. On every frame, `find_node` scans every loaded node for each
selected column id (`:940`, `:972`).

Scenario: in a schema of 20 000 tables, the second column lays out 20 000 rows each frame. Every
hover or animation stutters.

Fix: draw each column with `ScrollArea::show_rows` over a cached list of kept, filtered indices,
rebuilt only on `(tree.version, filter, view.rev)`, as the default layout's `FlatKey` does. Cache the
selected node instead of calling `find_node` per frame.

### [MEDIA] The Columns layout's details panel shows unlocalized text
`crates/gogosql-ui/src/tools/explorer_layouts.rs:874-891`

`details()` shows the node kind as `format!("{:?}", node.kind)` (for example `MaterializedView`),
labels a row with the literal `"SQL"`, and uses the raw attribute keys (`k.clone()`) as captions.
This breaks the rule that every visible string is localized: an Italian or German user sees English
Rust identifiers.

Fix: map the kind through a localization key (the explorer's kind names, or a new `Explorer_Kind_*`
set in all five files). Add a key for the definition row, and translate or hide internal attribute keys.

### [BASSA] Per-frame allocations left in the explorer and its layouts
`crates/gogosql-ui/src/tools/explorer.rs:870`, `:919-928`, `:1485-1489`, `:1544`; `explorer_layouts.rs:94-110`, `:448-459`, `:471-474`

The explorer and its layouts still allocate on every frame:

- `tree_ui` builds `session.descriptor().id.to_string()` and a `FlatKey` holding `filter.to_string()`.
- Each visible row clones its caption for `layout_no_wrap(caption.to_string(), ...)` and clones the
  whole `MetadataNode` (with its attribute map) into `dnd_set_drag_payload` even when nothing is
  dragged.
- The Unified, Grouped, Selector, Tabs and Columns layouts rebuild `entries()`, joining each saved
  connection's folder into a new `String`.
- Unified rebuilds a `BTreeSet<String>` of folders and a `Vec` per folder.

Fix: compare the key without allocating (store the filter once and compare `&str`). Set the drag
payload only when `response.drag_started()`. Cache the entry and folder lists on
`Arc::ptr_eq(saved_connections)` plus `sessions_version`.

### [BASSA] The Bookmarks panel clones and lower-cases every bookmark each frame, and its first read is on the UI thread
`crates/gogosql-ui/src/tools/bookmarks.rs:29-36`

`state.stores.bookmarks.load()` clones the cached vector each frame. The first call reads
`bookmarks.json` from disk on the UI thread. Each label is lower-cased, and `private_text` runs on
each row every frame. Fix: keep a filtered view in `BookmarksTool`, rebuilt when the filter text or a
store revision changes. Load the file once in the background.

### [BASSA] Whole scripts are copied just to read a document's path or kind
`crates/gogosql-ui/src/app/work.rs:949`, `:2080-2082`, `:1160-1171`

Three places take a document snapshot only to read its path or kind:

- `at_risk` (each window close) calls `d.snapshot()` on every document of every work session, just to
  test `matches!(.., SqlEditor)`.
- `open_bookmark` snapshots every open document to compare file paths.
- The 5-minute revision loop snapshots every document.

`SqlEditor` snapshots clone the full text (up to 32 MB) and its saved text, so closing a window with
a few large scripts copies hundreds of MB. Fix: add cheap accessors (`as_sql_editor().map(|e| &e.path)`,
`is_dirty`) and use them instead of building snapshots.

### [BASSA] Unlocalized strings left in the cart and in Properties
`crates/gogosql-ui/src/tools/cart.rs:462`, `:484`, `:486`, `:685`, `:698`, `:922-924`; `tools/properties.rs:229`, `:236`, `:240`

- The cart's comparison writes `-- x: only in the cart`, `identical` and `different` in English, and
  those lines are also shown in the result log.
- The file-dialog filter is named `"GoGoSql cart"`, and the size units `KB`/`MB` are hard-coded.
- Properties shows tab failures with `e.to_string()`, not `error_text(&e)` (no localization, no code).

Fix: add the keys in all five resources, and use `crate::results::file_io::error_text` for the
Properties errors.

### [BASSA] Object names are written into SQL comments without escaping
`crates/gogosql-ui/src/tools/cart.rs:258-261`, `:462`, `:484-486`

Both the deployment script and the comparison write `-- {name} ({connection})`. A quoted identifier
or connection name holding a newline (legal in PostgreSQL and SQL Server) ends the comment, so the
rest of the name becomes executable SQL in a script the user then runs. Fix: replace
`\r`/`\n` in names written into comments, or write the names through the dialect's identifier
quoting.

### [BASSA] Renaming a folder in the Unified layout leaves its empty subfolders under the old name
`crates/gogosql-ui/src/tools/explorer_layouts.rs:525-530`

`folder_menu` renames only the entries of `prefs.folders` equal to `from`. Meanwhile
`W::RenameFolder` (`work.rs:1762-1783`) also moves every connection under `from/...`. Empty user
folders `from/sub` stay in `prefs.folders` under the old path and reappear as orphans. Fix: rename
`f == from || f.starts_with("{from}/")` there too, through one shared helper with `work.rs`.

### [BASSA] Reopen closed tab drops the tab silently when its connection was deleted
`crates/gogosql-ui/src/app/work.rs:1457-1471`

When the snapshot needs a connection that is not open and no longer saved, the `if let` fails. The
snapshot has already been popped from `closed`, so the tab is lost with no message. Fix: push it back,
or open it unconnected when it `works_offline()`, and notify the user.

### [BASSA] An overlay-suppression frame also hides the lock screen
`crates/gogosql-ui/src/app.rs:1228-1237`; `shell/mod.rs:18-26`

When a document asks for overlay suppression (the ER diagram's PNG capture), `overlays.show` is
skipped for the whole frame, the lock screen included. If a capture runs while the app is locked, one
frame shows the workspace uncovered, and the PNG captures it. Fix: ignore the suppression while
`work::is_locked`, or always draw barrier overlays.

## Resolution

All 13 fixed: a restored editor binds only to its own saved connection (one rule, kittest with two connections); the quit dialog handles unapplied grid edits with Review / Discard instead of a Commit that dropped them; the assistant runs as a cancellable Task Center task with coded errors; the Columns explorer layout is virtualized and localized; cached explorer entries and bookmarks; scripts no longer copied to read a path; safe comments in cart scripts; folder rename and reopen fixes; the lock screen always drawn.
