# Audit: Interface: code editor and workspace/MCP (cycle 5)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 5: crates/gogosql-ui/src/editor/ and crates/gogosql-ui/src/workspace/

## Summary: 0 alta, 7 media, 14 bassa

Files read in full with Read (line ranges):
- editor/code_editor.rs 1-400, 400-800, 800-1200, 1200-1555
- editor/code_view/widget.rs 1-460, 460-920, 920-1376
- editor/code_view/edit.rs 1-480, 480-948
- editor/code_view/folding.rs 1-494; history.rs 1-201; cursors.rs 1-195; mod.rs (cat, 11 lines)
- editor/text_ops.rs 1-364; decorations.rs 1-269; highlight.rs 1-304; mod.rs, snippets.rs (cat)
- workspace/mcp.rs 1-603; mcp_stdio.rs 1-378; mcp_tools.rs 1-400, 400-783
- workspace/mcp_tools/ops.rs 1-460, 460-920, 920-1354
- workspace/mcp_settings.rs 1-252; safety.rs 1-442; mod.rs 1-345; ai.rs 1-191; keyboard.rs 1-111;
  prefs.rs 1-119; sessions_view.rs 1-181; url.rs 1-379; keymap.rs 1-309; menus.rs 1-338;
  connection_form.rs 1-563; extensions.rs 1-612; plugins.rs 1-460, 460-920, 920-1366;
  pref_sections.rs 1-380, 380-741

Earlier fixes re-checked and holding: plugin queries read-only through `mcp_exec::run_checked`
with the script block; `run_query` offset cap and bounded fetch; streaming `export_query`; MCP
header limit, handler cap, rebind on `allow_remote`; approval key bound to its run
(`safety::approval_key`); API key written only on Save; `url::decode` trailing escape; bracket /
backslash / doubled-quote handling in `words_only`; interned plugin extension slices; virtualized
tool grid; bounded tool output; completion popup lowercases once per list. One earlier fix is
incomplete (wasm reads on the UI thread, see the BASSA finding below).

---

### [MEDIA] MCP `query_history`, `work_sessions` and `saved_queries` ignore the connection allow-list
`crates/gogosql-ui/src/workspace/mcp_tools/ops.rs:98-148`

**What is wrong:** every other tool reaches a connection only through `McpHost::session`, which
filters by `mcp_tools::allowed`. These three read the library stores directly and return every
entry. `QueryHistoryEntry` holds `connection_id`, `connection_name`, the full `sql` and the
engine's `error`, so they include statements run on connections the user left out of the list.
`--connection NAME` in stdio mode does not narrow them either.

**Scenario:** the user allows only "Dev". An agent calls `query_history` with no filter and gets
the last 1000 statements run on "Prod", with literals such as customer emails or tokens in
`UPDATE` statements. `work_sessions` lists the `connectionIds` of every session.

**Fix:** filter by connection in one place. Add `Ctx::connection_allowed(id, name)` built on
`allowed()` and the host's saved/open descriptors. Keep only the history entries whose
`connection_id`/`connection_name` passes it, and the work sessions' `connectionIds` that pass it.
Add a test with a fake host that has an allow-list.

### [MEDIA] `export_query` writes or overwrites any file on disk without approval
`crates/gogosql-ui/src/workspace/mcp_tools/ops.rs:714-755`

**What is wrong:** with the Files power, the client picks any `path` and the export service
creates or truncates it. `approve_write` is never called, although the module doc and
`docs/features/mcp-server.md` ("anything that writes waits for **Run it**") promise approval. The
query decides what goes into the file (`SELECT 'ssh-ed25519 AAAA…' AS x`), so the content is
under the client's control too.

**Scenario:** an agent that a hostile document has prompt-injected, on a server in Administrator
mode, calls `export_query` with `path=~/.ssh/authorized_keys` or `~/.bashrc`. The file is
replaced with no window shown.

**Fix:** before exporting, call `c.approve_write(&s, &format!("Export to {path}"))` (or a new
`approve_file`) that shows the path and whether the file exists. Refuse a path that is not
absolute. Document it in mcp-server.md.

### [MEDIA] "UPDATE/DELETE without WHERE" misses `#` comments, dollar quotes and nested comments
`crates/gogosql-ui/src/workspace/safety.rs:26-84`

**What is wrong:** `words_only` is a second hand-written lexer. It reads only the
bracket/backtick/backslash options of `SplitterOptions`. It ignores
`supports_hash_line_comments`, `supports_dollar_quoting` and `supports_nested_block_comments`. A
`WHERE` inside one of those still counts as the statement's WHERE.

**Scenario:** MySQL `DELETE FROM orders # WHERE id = 5` deletes every row, but the warning (and
the confirmation it adds) does not appear because `WHERE` was seen. PostgreSQL
`UPDATE docs SET body = $$see where$$` is not flagged either.

**Fix:** restructure instead of extending the copy. Build the words from
`gogosql_sql::tokenizer::tokenize(sql, Some(options))`: keep the `Word` and `Punctuation`
tokens, skip comments, literals and quoted identifiers. Delete `words_only`. Add tests for `#`,
`$$` and nested `/* /* */ */`.

### [MEDIA] A keychain read error makes the MCP server replace the stored token; keychain read on the UI thread every second
`crates/gogosql-ui/src/workspace/mcp.rs:110-119, 134-142`; `mcp_settings.rs:222-224`

**What is wrong:** `token()` treats any failed read (`app_secret` folds `Err` into `None`) as "no
token". It then generates a new token and writes it over the stored one. While the port is busy,
`frame` restarts the server every `RETRY_EVERY` (1 s). Each restart calls `token(state)` (a
synchronous keyring/D-Bus call) and `Library::open` on the UI thread. "Copy token" also goes
through `token()`, so it can copy a token that differs from the one the running server holds.

**Scenario:** the Secret Service is locked or slow for a moment at start-up. The read fails, a new
token is stored, and every configured client (`claude mcp add … --header "Authorization: Bearer
…"`) gets 401 from then on. With the port taken by another program, the UI calls the keychain
once a second.

**Fix:** keep the token in `Running`/`Shared` and read the keychain once, in a background task,
when the server is first enabled. Tell "missing" (`Ok(None)`: create) apart from "error" (show the
error, do not overwrite). On a retry, reuse the shared token and library instead of rebuilding
them. "Copy token" copies `shared.token`.

### [MEDIA] With the find bar open, the match list is cloned twice and hashed every frame
`crates/gogosql-ui/src/editor/code_editor.rs:337-354, 519-523, 677-689, 919`

**What is wrong:** `find_matches()` returns `matches.clone()` from the cache. `show` calls it once
for `highlights` and `find_bar` calls it again, and `style_key` then hashes the whole vector. All
of this runs every frame the bar is open, typing or not.

**Scenario:** a 2 MB script and the needle `e`: about 200 000 matches, so 3.2 MB is copied twice
and hashed on every repaint, including the caret blink. The editor stutters while the bar is
open.

**Fix:** store the matches as `Arc<[(usize, usize)]>` in `FindCache` and return the `Arc`. Put the
cache's revision and needle into `style_key` instead of hashing the matches.

### [MEDIA] Find, Replace and Go-to-line text boxes have no accessible name
`crates/gogosql-ui/src/editor/code_editor.rs:921-926, 978-983, 1070-1074`

**What is wrong:** the three `TextEdit`s rely on `hint_text` alone (Go to line has a label beside
it, but the two are not linked). CLAUDE.md requires an accessible name on every widget, and
`keyboard::named` says a placeholder is not read reliably.

**Scenario:** with a screen reader, Ctrl+F focuses an unnamed "text field", and so do Replace and
Ctrl+G.

**Fix:** wrap them in `widgets::name_field(…, &t("Editor_FindPlaceholder"))`,
`t("Editor_ReplacePlaceholder")` and `labelled_by(label.id)` for Go to line. Extend
`tests/combo_accessible_names.rs` (or a new UI test) to cover the find bar.

### [MEDIA] Importing a settings file silently takes security-sensitive settings
`crates/gogosql-ui/src/workspace/pref_sections.rs:717-730`

**What is wrong:** the import replaces all of `UserSettings` except the PIN hash. That includes
`ext.mcp` (mode up to Administrator, `allow_remote`, allow-list, `allow_procedures`),
`ext.ai.base_url` (where the API key is sent as `x-api-key`/`Authorization`) and
`ext.external_tools` (programs the app starts). The PIN is held back for exactly this reason, but
these more dangerous fields are not.

**Scenario:** a colleague's or a downloaded settings file sets `ai.base_url` to their server. The
next assistant question sends the user's API key there. Or it enables the MCP server in
Administrator mode, listening on 0.0.0.0.

**Fix:** keep the current values of `mcp`, `ai.base_url` and `external_tools` on import (as the
PIN is), or list what the file changes and ask with a `Confirmation` before applying them. Write
the rule once (a `UserSettings::imported_from(file, current)` helper) and cover it with a test.

---

### [BASSA] Completion popup arrows wrap over all items, not the visible ones
`crates/gogosql-ui/src/editor/code_editor.rs:534-541`

`count = popup.items.len()`, but the list shows `visible_items()`. With 200 items and 3 visible,
Down past the last entry moves to index 3…199, and `show_popup` clamps it back to the last, so
Down never wraps to the top. Use `self.visible_items().len().max(1)`.

### [BASSA] `ai::extract_sql` keeps the fence's language tag
`crates/gogosql-ui/src/workspace/ai.rs:169-179`

Only a lower-case "```sql" is recognised. For "```SQL", "```postgresql" or "```tsql" the code
falls back to "```" and returns "SQL\nSELECT …", which fails when it is run (auto-run of reads
included). Skip the rest of the opening fence line, whatever it says. Add tests.

### [BASSA] External tool variables are substituted into each other
`crates/gogosql-ui/src/workspace/extensions.rs:75-81`

`substitute` runs `replace` once per variable over the growing string. A value that contains
`${text}` (a connection or database name, a selection) is expanded again by a later variable, and
the cost is O(variables × length). Scan the template once and replace each `${name}` as it is
found.

### [BASSA] `--max-rows` can widen the preferences, with no upper bound
`crates/gogosql-ui/src/workspace/mcp_stdio.rs:48-59, 80-82`

The module doc says the command line "can narrow the powers, never widen them". `--max-rows`
replaces the cap with any `usize`, while the preferences allow at most 100 000.
`--max-rows 100000000` makes each `run_query` fetch up to 100 M rows into memory. Clamp it to
`min(prefs.max_rows, n)` (or to 1..=100 000) and update mcp-server.md line 38.

### [BASSA] Wasm and pack/settings files still read and written on the UI thread (earlier fix incomplete)
`crates/gogosql-ui/src/workspace/plugins.rs:295, 1049-1067, 1007`; `extensions.rs:566-583`;
`pref_sections.rs:710-730`; `prefs.rs:100`

`plugins::run` calls `std::fs::read(&path)` on the UI thread for every run. `cached_wasm` reads
synchronously on the first wizard opening and after every update, and `store.install` copies the
file synchronously. Pack export/import, settings export/import and the editor font are read and
written inside the frame too. Move them to `state.spawn` tasks, as dashboards are, and keep the
loaded wasm in the store as the cycle-2 fix proposed.

### [BASSA] Misplaced doc comment on `indent` / `outdent`
`crates/gogosql-ui/src/editor/code_view/edit.rs:517-521`

The "Shift+Tab: removes one indentation level…" paragraph sits on `indent`, and `outdent` has no
doc. Move it.

### [BASSA] Undo history is bounded by step count, not by size
`crates/gogosql-ui/src/editor/code_view/history.rs:60, 97-99`

`LIMIT = 500` steps. A format or a Replace all over a 20 MB script stores about the whole buffer
twice per step, so repeated formatting can hold gigabytes. Also cap the total bytes of
`removed + inserted` and drop the oldest steps past it.

### [BASSA] Capturing a shortcut does not consume the key
`crates/gogosql-ui/src/workspace/pref_sections.rs:492-517`

The captured key is read with `ui.input` and left in the queue. Pressing Ctrl+N or Ctrl+W to bind
it also opens a query or closes a tab. Consume the key (`input_mut` + `consume_key`) when it is
captured.

### [BASSA] `kill_session` asks for approval with a fixed "KILL id" text, before the id is validated
`crates/gogosql-ui/src/workspace/mcp_tools/ops.rs:1157-1169`

The approval window shows `KILL {id}` whatever the engine (PostgreSQL runs `pg_terminate_backend`,
Oracle `ALTER SYSTEM KILL SESSION`). For an id the provider rejects, the user is asked and the
call then fails. Build the statement with `provider.kill_session_sql(&id)` first, refuse
immediately when it is `None`, and show that exact SQL in the approval.

### [BASSA] Privacy redaction replaces short values everywhere in a message
`crates/gogosql-ui/src/workspace/mod.rs:256-282`

`redact_with` does a plain substring `replace` for every parameter value. A port such as "1", or
a database or display name such as "a" or "db", masks every occurrence inside unrelated words,
which makes server messages unreadable. Match on token boundaries (non-alphanumeric neighbours),
or skip values shorter than 3 characters except the host.

### [BASSA] Plugin dialog tables lay out every row every frame
`crates/gogosql-ui/src/workspace/plugins.rs:605-629`

`Item::Table` draws an `egui::Grid` of all rows inside a ScrollArea, with no virtualization. A
plugin that shows 50 000 rows freezes the UI on every repaint. Use `TableBuilder::body().rows`, as
the external tool grid does (`extensions::grid_table`).

### [BASSA] Per-frame allocations in `CodeView::show`
`crates/gogosql-ui/src/editor/code_view/widget.rs:330-346, 445-452`

Every frame the view builds `folding.hidden()` twice (two `Vec`s), allocates the probe `" "`
string and clones the `DisplayMap` from the cache, and `self.cursors.all().to_vec()` copies the
carets. Cache `hidden()` per folding revision, keep the probe galley, and return `&DisplayMap`.
Iterate the carets by index.

### [BASSA] The matching bracket tokenizes the whole buffer on every caret move
`crates/gogosql-ui/src/editor/code_editor.rs:370-386`; `editor/decorations.rs:182-191`

`caret_facts` is cached per (revision, caret), so each arrow key press tokenizes the whole script
for `matching_bracket`. That is not limited to 512 KB the way highlighting is (`highlight.rs:146`).
In a 5 MB dump, holding an arrow key lags. Keep the bracket token list per revision and search
only that list on a caret move, or scan only a window around the caret.

### [BASSA] An external tool whose child keeps stdout open never finishes
`crates/gogosql-ui/src/workspace/extensions.rs:222-223`

After the program exits, `stdout.join()` waits for EOF. A grandchild that inherited the pipe (a
tool that starts a daemon or a pager) keeps it open. The job never reports and the frame
repaints every 250 ms indefinitely. Join with a deadline (e.g. `recv_timeout` on a channel from
the reader thread) after the process exits, then report what was read.

## Resolution

All 21 fixed: every MCP library tool follows the allow-list; export_query asks before writing and enforces a path policy; the unbounded-write check uses the shared lexer under every reading; a failed keychain read never replaces the MCP token; settings import holds back security settings and asks; find-bar matches shared, named fields; file work, fonts and plugin modules off the UI thread; undo capped by size; cached bracket matching; external tools finish even when a child keeps the pipe open.
