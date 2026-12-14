# Audit: Interface: workspace, MCP server, workbench, widgets (cycle 2)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 2: gogosql-ui workspace/ (incl. mcp_tools/), workbench/, widgets.rs, accordion.rs

## Findings

**Summary**: 1 alta, 15 media, 8 bassa

Cycle-1 fixes in this area checked: approvals text named, `safety::approve` takes a `rerun`,
keymap covers debugger and go-to-tab, URL round trip (IPv6, TLS files, sqlite paths) is in place.
The URL fix is incomplete (see the `decode` finding below). Everything else listed is new.

### [ALTA] Plugin queries bypass read-only connections and every safety rule
`crates/gogosql-ui/src/workspace/plugins.rs:696-706` (`query_fn`)

**What is wrong:** a plugin with the `query` permission runs its SQL through
`session.with_connection(|c| c.query(sql, &[]))`. `Session::with_connection`
(`gogosql-data/src/session.rs:567`) is raw access: no read-only check (for comparison,
`kill_session` checks `descriptor.is_read_only` by hand), no MCP-style classification, no
environment safety rules (blocks, confirmations), and it closes the user's open grid cursors first
(`close_cursors_before`). The consent dialog only asks whether the plugin may query the
connection. Nothing restricts it to reads.

**Failure scenario:** the user marks a Production connection read-only and allows a reporting
plugin to query it. The plugin (or a buggy or malicious update installed later) sends
`DROP TABLE orders` or `DELETE FROM orders`, and the statement runs. Any streaming result grid on
that session is also cut off.

**Fix:** send plugin SQL through one guarded path. Classify it with the session dialect and refuse
anything but reads on read-only connections, or always run it as a read the way
`mcp_exec::run` does (read-only transaction, rolled back). Apply `safety::rules` blocks. Do not
close the user's cursors. Add a test with a read-only SQLite session and a plugin that writes.

### [MEDIA] Plugin queries fetch every row and only then cut to 100 000
`crates/gogosql-ui/src/workspace/plugins.rs:696-706`, `:166-168`

**What is wrong:** `c.query(sql, &[])` loads the whole result into memory, then `table_json` keeps
`ROW_LIMIT` rows.

**Failure scenario:** `SELECT * FROM events` with 50M rows makes the app allocate gigabytes, or run
out of memory, while the plugin waits.

**Fix:** run with `CommandOptions { max_rows: ROW_LIMIT, .. }` (or a streaming cursor) so only the
rows handed over are fetched.

### [MEDIA] `url::decode` ignores a percent escape at the very end (cycle-1 fix incomplete)
`crates/gogosql-ui/src/workspace/url.rs:46`

**What is wrong:** the guard is `i + 2 < bytes.len()`. It must be `<=`, because the escape occupies
`i..i+3`. A `%XX` in the last three bytes is kept literally.

**Failure scenario:** `postgres://me:secret%40@db/app` (password `secret@`) gives the password
`secret%40`, and the login fails. The same happens to a database name or SQLite path ending in an
escape, e.g. `sqlite:///tmp/a%20`. The round-trip test passes only because its escapes are never
at the end.

**Fix:** `i + 2 < bytes.len()` becomes `i + 3 <= bytes.len()`. Add a test with a trailing escape.

### [MEDIA] The safety "approved" flag is global and survives a run that never happened
`crates/gogosql-ui/src/workspace/safety.rs:101-150`, `app/work.rs:1672`

**What is wrong:** "Run anyway" stores a single bool in egui temp memory
(`ApproveNextRun(scope)`; the scope is ignored). The next call to `approve`, for any editor and any
connection, consumes it. `SqlEditorDocument::execute` can return before reaching `approve`: the
session closed, no statements, or the parameter window opened by `prepare_run`. In those cases the
flag stays armed.

**Failure scenario:** the user confirms a run on Dev. The rerun stops at the parameter-values
window and the user cancels it. Later, in another tab on a Production connection with
"confirm writes", a `DELETE` runs without any confirmation.

**Fix:** tie the approval to what was approved: store `(session id, document id, statements hash)`
and accept it only if it matches, or pass the approval inside the rerun command
(`ExecuteForced { approved: true }`) instead of using ambient state.

### [MEDIA] The assistant API key is saved only on `lost_focus`
`crates/gogosql-ui/src/workspace/pref_sections.rs:610-629`

**What is wrong:** the key goes to the keychain only when the field reports `lost_focus()`. If the
user types the key and then presses OK, switches section or closes the dialog, the field is not
drawn on the next frame, so `lost_focus` never fires. The key is also written even when the user
presses Cancel.

**Failure scenario:** the user pastes an API key and clicks OK. The assistant then answers "needs an
API key".

**Fix:** keep the edited key in `PrefView` and write it together with the other settings when the
dialog applies (OK/Apply), not on a focus event.

### [MEDIA] Toggling "accept connections from other computers" leaves the MCP server dead
`crates/gogosql-ui/src/workspace/mcp.rs:106-114`, `:180-217`

**What is wrong:** when the bind changes, the old server only gets `stop = true`. Its accept thread
polls every 100 ms and drops the listener only when it exits. The new `TcpListener::bind` runs in
the same frame. On Linux, binding `0.0.0.0:P` while `127.0.0.1:P` is still bound fails with
`EADDRINUSE`, and the reverse fails too. The failed `Running { error }` stays in `SERVER`, and
nothing retries it until the bind changes again, which races the same way.

**Failure scenario:** the user ticks Mcp_AllowRemote. The status turns into "Address already in
use", and the server stays down until the app restarts.

**Fix:** join the old accept thread (or wait for it to drop the listener) before binding, or retry
a failed bind on later frames while it is `AddrInUse`. Add a test that toggles `allow_remote` and
then connects.

### [MEDIA] MCP HTTP: unbounded pre-auth header read and unlimited threads
`crates/gogosql-ui/src/workspace/mcp.rs:203-253`

**What is wrong:** each connection gets a new thread, with no cap. `handle` reads the request line
and headers with `read_line` into an unbounded `String` before checking the token. The 30 s read
timeout applies to each read, not to the whole request.

**Failure scenario:** with "accept from other computers" on, any host on the network can open
thousands of connections, or send one endless header line trickled under the timeout. The
unauthenticated client grows memory and the thread count without limit and can take the app down.

**Fix:** cap concurrent handlers (a counter, refuse beyond N). Read headers through
`Read::take(16 KiB)` and stop at a header limit. Set an overall deadline per request.

### [MEDIA] `run_query`: offset overflows and drives an unbounded fetch
`crates/gogosql-ui/src/workspace/mcp_tools/ops.rs:46-52`, `mcp_tools.rs:595-597, 726`

**What is wrong:** `offset` is any `u64` from the client and is used as
`offset + limit + 1` (the rows fetched) and `offset + limit`. A huge offset overflows: a panic in
debug builds, which kills the stdio server because `serve` runs on the main thread, and a
wrap-around in release, which returns an empty page with a wrong `more`. A large but valid offset
(10 000 000) makes `mcp_exec::run` fetch and hold offset+limit rows in memory, whatever `max_rows`
says.

**Fix:** use `saturating_add`. Cap `offset` (e.g. to 1 000 000, or reject offsets above a limit),
or page with a server-side cursor instead of refetching and skipping.

### [MEDIA] `export_query` buffers the whole result and the whole file in memory
`crates/gogosql-ui/src/workspace/mcp_tools/ops.rs:664-709`

**What is wrong:** `run_sql(.., 0)` means unlimited rows (`mcp_exec::run` doc). All rows are held,
then the whole CSV/JSON text is built in a `String` (pretty JSON with every row as an object),
then written. This breaks rule 4 (stream).

**Failure scenario:** an agent exports a 20M-row table, and the app's memory grows to several
times the table size, or the app crashes.

**Fix:** stream through the app's export service (`gogosql_transfer` CSV/JSON sinks writing to a
`BufWriter<File>`) from a cursor, as the export wizard does.

### [MEDIA] External tool output above 16 MiB hangs for 5 minutes, then fails
`crates/gogosql-ui/src/workspace/extensions.rs:183-210`

**What is wrong:** each reader thread stops reading after `OUTPUT_LIMIT` bytes (`take`). The child
then blocks writing to a full pipe and never exits. The loop waits until `TIME_LIMIT` (300 s),
kills it and reports "stopped after 300 s". The intended behaviour is to cut the output.

**Failure scenario:** a `pg_dump` external tool whose output goes to a new editor, on a medium
database. The user waits 5 minutes and gets an error instead of the truncated output.

**Fix:** after the limit, keep draining and discard (`std::io::copy` into `io::sink()`), or kill the
child as soon as the limit is reached and return the truncated text with a note.

### [MEDIA] External tool grid window lays out up to 10 000 rows every frame
`crates/gogosql-ui/src/workspace/extensions.rs:332-349`

**What is wrong:** an `egui::Grid` with every cell as a `Label`, up to 10 000 rows times the
columns, is laid out each frame, with no virtualization.

**Failure scenario:** a tool that prints a 10 000-row CSV makes the whole app crawl while the window
is open.

**Fix:** use `ScrollArea::show_rows` (or the results grid widget) so only visible rows are laid
out.

### [MEDIA] Widgets without an accessible name: custom radio, sliders, colour checkbox
`crates/gogosql-ui/src/widgets.rs:578-622`; `workspace/pref_sections.rs:215, 419`;
`workspace/connection_form.rs:217`

**What is wrong:** `widgets::radio` allocates `Sense::click()` and never calls `widget_info`, so
every radio in the app (formatter, wizards) is an unnamed, role-less node. The UI-scale and
editor-font-size `Slider`s have no text and are not linked to their row label. The connection
colour is a `checkbox(&mut on, "")` with an empty name. This breaks the rule "every widget has an
accessible name", and `combo_accessible_names.rs` does not cover these widgets.

**Fix:** `radio` sets `WidgetInfo::selected(Role::RadioButton, enabled, selected, label)`. Name
the sliders through `name_field` (or `labelled_by`). Give the colour checkbox a label. Extend the
guard test to `Slider::new(` and `widgets::radio`.

### [MEDIA] Workbench shortcuts hard-coded outside `gestures.rs`
`crates/gogosql-ui/src/workbench/menus.rs:59, 62, 74`; `documents/sql_editor/studio.rs:1691-1703`

**What is wrong:** the menu shows the literal "Ctrl+9", "Ctrl+0" and "Ctrl+Shift+D". The keys are
consumed with ad-hoc `KeyboardShortcut::new(COMMAND, Num9/Num0)`. None of them is in
`gestures.rs`, so they show "Ctrl" on macOS (where it is Cmd), cannot be rebound in
Preferences ▸ Keyboard, and are missing from conflict handling. This breaks the convention that
every action's shortcut lives in `gestures.rs`.

**Fix:** add `PICK_DATABASE`, `PICK_SCHEMA` and `DUPLICATE_LINE` to `gestures.rs` and to
`keymap::bindable()`. Use `gestures::text(&gestures::effective(..))` in the menu, as
`workspace/menus.rs::item` does.

### [MEDIA] `workbench.json` written non-atomically while holding the store lock
`crates/gogosql-ui/src/workbench/prefs.rs:217-239`

**What is wrong:** `save` holds the global mutex and calls `std::fs::write` on the UI thread.
`init` treats a file that does not parse as "use defaults". The persistence crate already has
`gogosql_persistence::json::write_atomic`.

**Failure scenario:** a crash or power loss during a save truncates `workbench.json`. On the next
start every user template, report, saved filter, virtual key and remembered variable is silently
replaced by the defaults, and the next save overwrites the file for good.

**Fix:** serialize under the lock, release it, then write with `write_atomic`. Keep a `.bak` copy,
or refuse to overwrite a file that failed to parse.

### [MEDIA] Blocking file I/O on the UI thread in the workbench
`crates/gogosql-ui/src/workbench/mod.rs:185-197` (OpenSavedQuery); `workbench/shared.rs:415-451`
(`reload_keywords`, called from `documents/sql_editor/studio.rs:1189`)

**What is wrong:** opening a saved query does `read_to_string` inside `dispatch`. The first editor
decoration pass walks the whole `queries/` tree, up to 8 levels deep, and reads every `.sql` file
in full, also on the UI thread, then keeps every body in memory. Dashboards were already moved to a
background task in cycle 1; these two were not. This breaks "the interface never blocks".

**Fix:** load both through `state.spawn` (as `OpenDashboard` → `DashboardLoaded` does). Cache only
keyword → path, and read the body when the keyword is expanded (in the background).

### [MEDIA] External tools and packs are not documented in docs/features
`crates/gogosql-ui/src/workspace/extensions.rs` vs `docs/features/preferences.md`

**What is wrong:** the External tools section (the program, the argument variables `${host}`,
`${database}`, `${selection}`…, standard input, the three output targets, the 300 s limit, the
16 MiB cut) and pack export/import ("Export pack…", `*.gogosql-pack.json`, merge by name) appear
nowhere in `docs/features/`. preferences.md only lists the section's name. This breaks rule 8.

**Fix:** add an "External tools" section (and "Packs") to `preferences.md` (or a new feature file)
using the exact `Tools_*` labels from en.json.

### [BASSA] Colours outside theme.rs
`crates/gogosql-ui/src/widgets.rs:327, 600` (`Color32::WHITE`);
`workspace/connection_form.rs:215` (`[0x4c, 0x8b, 0xf5]` default connection colour)

**What is wrong:** this breaks rule 1, and changing the palette no longer stays a one-file change.

**Fix:** add `on_danger` / `radio_dot` and `default_connection_color` tokens to `theme.rs`.

### [BASSA] Visible strings not localized
- `workspace/keymap.rs:127-158`: the preset buttons "F5 to run", "Alt+X script",
  "Ctrl+Alt+L format".
- `workbench/templates.rs:211`: the preview placeholder `"<selection>"`.
- `workbench/prefs.rs:137-152`: the default template names "Select from table", "Count rows",
  "Wrap in count", shown in the templates list.

**Fix:** use localization keys (the template defaults can take their names from keys when they are
created).

### [BASSA] Two parsers for the same shortcut text
`workbench/templates.rs:71-89` vs `workspace/keymap.rs:200-225`

**What is wrong:** they differ in details: keymap accepts `Ctrl++`, `break` and punctuation, and
templates require a modifier. This breaks rule 5.

**Fix:** one `keymap::parse`. Templates call it and add the "needs a modifier" check.

### [BASSA] Per-frame work in preview overlays and the MCP frame hook
- `workbench/prefs.rs:373-380`: `FormatterOverlay` reformats the (user-editable) sample every
  frame.
- `workbench/templates.rs:211`: `TemplatesOverlay` expands the template, plus `chrono::now`, every
  frame.
- `workspace/mcp.rs:96-119`: `mcp::frame` clones `McpSettings` and builds `state.sessions()` every
  frame.
- `workspace/mcp_settings.rs:231`: `mcp_settings` clones the whole 200-entry log every frame while
  the section is shown, even when the accordion is closed.

**Fix:** cache the result and recompute it when the input changes (rule 4). Push sessions and
settings to the server only when they change.

### [BASSA] Plugin export formats leak an array and read every wasm on the UI thread per wizard
`crates/gogosql-ui/src/workspace/plugins.rs:1019-1050`

**What is wrong:** `Box::leak(Box::new([intern(&ext)]))` is not interned, so each opening of the
export wizard leaks a new slice per format. `std::fs::read(&p.path)` reads each enabled plugin's
wasm synchronously. `start_export` also clones the whole grid row vector (`rows.clone()`, :411).

**Fix:** intern the extension slice (cache by string). Load the wasm once in the store (an
`Arc<Vec<u8>>`). Move the rows out instead of cloning them.

### [BASSA] "UPDATE/DELETE without WHERE" false positive on `WITH … SELECT … FOR UPDATE`
`crates/gogosql-ui/src/workspace/safety.rs:62-80`

**What is wrong:** for a statement starting with `WITH`, any `UPDATE` word anywhere marks it as a
write. A CTE read with `FOR UPDATE` and no `WHERE` triggers the warning and the confirmation. A CTE
whose only `WHERE` sits inside the CTE masks a real unbounded `DELETE`.

**Fix:** find the main verb after the CTE list (skip balanced parentheses). Check `WHERE` only at
depth 0 of that statement. Add the two cases to the test.

### [BASSA] Stale or false comments in the MCP code
- `workspace/mcp.rs:7-9`: the module doc still says the tools are "list_connections, list_objects,
  describe_table, run_query" and "anything else is refused unless the preferences allow writes".
  There are 29 tools and a powers model now.
- `workspace/mcp_tools/ops.rs:1086`: "it runs read-only" is false. `admin_view` calls
  `with_connection(|c| c.query(..))` with no read-only wrapper.

**Fix:** correct the comments, or make `admin_view` actually run through the read-only wrapper.

### [BASSA] Dead code: `workbench::shared::saved_query_for`
`crates/gogosql-ui/src/workbench/shared.rs:453-464`

**What is wrong:** nothing calls it. The editor reads `shared::get().saved_keywords` directly.

**Fix:** remove it.

## Resolution

All 24 fixed. Plugin queries only read, in a rolled-back read-only transaction, and respect the script block. URL decoding of a trailing escape; "Run anyway" approval bound to its run; API key saved only on Save; MCP server rebind, request limits, offset cap and streaming export; bounded external tool output; virtualized tool grid; accessible names; configurable workbench shortcuts; atomic `workbench.json`; background file reads; theme tokens and localized strings.
