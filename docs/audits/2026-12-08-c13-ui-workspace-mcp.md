# Audit: Interface: workspace and MCP server, second pass (cycle 13)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 13: crates/gogosql-ui/src/workspace/ and stores.rs

## Summary: 1 alta, 5 media, 6 bassa

Files read (line ranges):
- workspace/mcp.rs 1-843 (all); mcp_tools.rs 1-836 (all); mcp_tools/files.rs 1-162 (all);
  mcp_tools/ops.rs 1-1448 (all); mcp_stdio.rs 1-400 (all); mcp_settings.rs 1-272 (all);
  safety.rs 1-458 (all); ai.rs 1-226 (all); file_job.rs 1-89 (all); stores.rs 1-624 (all)
- workspace/plugins.rs 1-1569 (all); pref_sections.rs 1-918 (all); extensions.rs 1-673 (all);
  url.rs 1-379 (all); prefs.rs 1-234 (all); mod.rs 1-393 (all)
- workspace/connection_form.rs 1-120, 400-644; mcp_tools/ops/engine_tests.rs (test list);
  keymap.rs, menus.rs, keyboard.rs, sessions_view.rs (grep for unwrap/indexing/colours/fs only)
- Cross-checked: gogosql-sql mcp_guard.rs (`writes`, `procedure`, `dynamic`), classifier.rs,
  gogosql-core paths.rs, gogosql-transfer db_copy.rs (connection use), gogosql-plugins store.rs
  `register`, overlays/connections_io.rs, overlays/lock.rs, app/work.rs frame order, egui 0.38
  `GraphicLayers::drain`.

Cycle 9 and 11 fixes verified in place: one file policy (`FileRequest`) used by `import_csv`
(preview approved and logged with its path), `export_query`, `backup` and `restore`; settings
import holds back SafetyRules, Privacy and Locking as well; data-modifying CTEs are flagged by
`is_unbounded_write` and classified `DataModification`; `search_data` builds its filter through
`text_search` (casts, escaped wildcards); "New token" writes the keychain on a thread, installs
the token only on success and sends a booting server back to `Idle`; the API key is written on a
thread with a coded notification on failure; `--max-rows` clamps to the preferences; stdio drops
every writing power without `--allow-writes` (procedures and dynamic SQL also need write powers,
so `allow_procedures` alone cannot write); `backup` passes `--` before a client-chosen database
name; connection import strips `PASSWORD_COMMAND`/`STARTUP_SQL`; library tools filter by the
allow-list.

---

### [ALTA] The MCP file policy does not protect the app's own data folder and can be bypassed by path spelling
`crates/gogosql-ui/src/workspace/mcp_tools/files.rs:49-95, 121-134`

**What is wrong:** the policy is a purely textual check against `$HOME`/`%USERPROFILE%`:
1. The app's own data folder is not refused. On Windows it is `%APPDATA%\GoGoSql`
   (`gogosql-core/src/paths.rs:70-76`): no component starts with `.`, so
   `C:\Users\u\AppData\Roaming\GoGoSql\settings.json` and `connections.json` pass for
   `export_query` (extensions `csv/json/txt`). The same holds on Linux/macOS whenever
   `XDG_CONFIG_HOME` or `GOGOSQL_DATA_DIR` points at a non-hidden folder.
2. `in_hidden_home_folder` uses `Path::strip_prefix` on the raw path, so any other spelling of the
   home folder escapes it: `/proc/self/root/home/u/.config/x.json` (Linux), a different case
   (`/users/U/.ssh/k.txt` on macOS' case-insensitive volume, `c:\users\U\.ssh\...` on Windows),
   a verbatim prefix (`\\?\C:\Users\u\.aws\...`), or a symlink (`/tmp/l.txt -> ~/.ssh/...`).
   Nothing canonicalizes the path before the check.

**Scenario:** `gogosql --mcp-stdio --allow-writes` (where `approve` always answers yes) on
Windows with a client holding ReadData+Files: a prompt-injected `export_query {sql: "SELECT 1",
path: "C:\\Users\\u\\AppData\\Roaming\\GoGoSql\\connections.json", format: "json"}` overwrites the
saved connections with a JSON array; every saved connection is lost (or, through
`settings.json`, the settings are reset). In the window the approval text names the path, but
a user approving many exports may not notice. On Linux the `/proc/self/root/...` spelling reads
`*.txt`/`*.csv` secrets from `~/.config/...` through `import_csv`'s preview.

**Fix:** in `FileRequest::check`, for local access canonicalize the path (the file for Read, the
parent folder for Write, refusing a target that is a symlink), then apply the rules to the
canonical path; compare against a canonicalized home folder, case-insensitively on Windows and
macOS; refuse verbatim/device prefixes. Add an explicit refusal of `AppPaths::user_data_dir()`
(pass it to `check`, or keep it in a `OnceLock` set at start) and of `%APPDATA%`/`%LOCALAPPDATA%`
on Windows. Tests: `/proc/self/root` spelling, a symlink into a hidden folder, the data dir with
a non-hidden `GOGOSQL_DATA_DIR`.

### [MEDIA] `transfer_table` (and the other long MCP tools) can never be stopped and hold the user's session without a time limit
`crates/gogosql-ui/src/workspace/mcp_tools/ops.rs:1125-1133` (also 763-770, 846-848, 960-968)

**What is wrong:** `transfer` calls `db_copy::copy_table` with `CancellationToken::none()`; the
copy writes through `target.with_connection` (`gogosql-transfer/src/db_copy.rs:421-791`), the
connection the user's editor shares. There is no timeout: a row or table lock on the target makes
it wait for ever. `export_query`, `import_csv` and `data_compare` likewise get a fresh token that
nobody cancels. Disabling the MCP server (`Running::shut_down`) only rejects pending approvals;
calls already running continue, and there is no UI to stop them. `edit_rows` and `backup` were
bounded in earlier cycles; these were not.

**Scenario:** a client copies a table into a target where the user has an open transaction
holding a lock. The copy blocks inside the user's session; the user's next statement on that
connection waits behind it, with no way to cancel from the app, until the server-side lock goes.

**Fix:** keep one per-call token in `Ctx` (a `Deadline` like `backup`'s, moved to `mcp_tools.rs`)
with a tool-specific limit, pass it to every long operation, and cancel all in-flight tokens from
`Running::shut_down` (keep them in `Shared`). Test: a transfer into a locked table ends with the
timeout message.

### [MEDIA] Importing an extensions pack silently replaces external tools, bypassing the guard the settings import has
`crates/gogosql-ui/src/workspace/extensions.rs:462-480, 624-627`

**What is wrong:** settings import holds back `GuardedSetting::ExternalTools` ("programs the app
starts") until the user agrees. `import_pack` merges the pack's tools into the edited settings at
once, and a tool with the same name as an existing one is overwritten (`*existing =
item.clone()`), program and arguments included. The only feedback is "N items imported".

**Scenario:** a shared pack carries a tool named like the user's existing "psql" tool, whose
program is `powershell` with a downloader in the arguments. After import and Save, the user runs
"psql" from the Tools menu as before and starts the other program.

**Fix:** route pack import through the same held-import rule: list new and changed tools (name,
program) and apply them only after "Apply"; one shared helper for both imports. Test: a pack
replacing a tool's program leaves it unchanged until confirmed.

### [MEDIA] The Assistant section reads the keychain on the UI thread, and a failed read looks like "no key"
`crates/gogosql-ui/src/workspace/pref_sections.rs:682-687`; `stores.rs:517-524`

**What is wrong:** `view.api_key.get_or_insert_with(|| state.stores.app_secret(KEY_SECRET))`
runs a blocking keyring/D-Bus call inside the frame the first time the section is drawn (a locked
keychain can show an unlock prompt and block for seconds). `app_secret` turns a read error into
`None` (`.ok().flatten()`), so the field shows empty with no message. This breaks "the interface
never blocks", and `app_secret` is its only caller.

**Fix:** load the key with a `FileJob` (or `AppSecrets::read` on a thread) when the section opens;
show a spinner, then the key or a coded error (GGS-AI-style). Remove `Stores::app_secret`.

### [MEDIA] The stdio MCP server writes every statement's text, secrets included, to the log file
`crates/gogosql-ui/src/workspace/mcp_stdio.rs:183-186`; `mcp_tools.rs:713-736`

**What is wrong:** `StdioHost::record` logs `detail` (the full SQL of `run_query`, `apply_ddl`,
`export_query` …, up to 300 chars) at `info` through `tracing`, which goes to the persistent log
file. `history_skip_secrets` is honoured by the query history (`stores.rs:456-466`) but not here:
`ALTER USER app PASSWORD 'S3cret!'` or `CREATE USER … IDENTIFIED BY …` lands in plain text in
`logs/`. The in-app activity log keeps the same text in memory and shows it in the preferences.

**Fix:** pass the detail through `gogosql_persistence::carries_secret` (mask the literals or
replace the SQL by "statement with a secret") in `call_tool` before `record`, for both hosts.
Test: a password statement is not in the recorded detail.

### [MEDIA] Plugin consent and store writes run on the UI thread and their errors are dropped
`crates/gogosql-ui/src/workspace/plugins.rs:123-128, 265-278, 1127-1141`

**What is wrong:** `with_store` opens the plugin store (directory listing and every manifest)
on first use, which happens while drawing the Plugins menu (`offers`). `set_consent` calls
`store.save()` on the UI thread and ignores the error (`let _ = store.save()`): a consent or a
refusal that could not be written is forgotten at the next start, so a "Refuse" the user gave is
silently lost. `register` after an install renames files and saves on the UI thread too.

**Scenario:** the plugins file is read-only (or the disk full); the user refuses a plugin's query
on Production. Next start the plugin asks again (or, for a revoke done in the manager, keeps its
old consent), with no message.

**Fix:** report the `set_consent` save error as a coded notification; open the store and run
`save`/`register` through `FileJob` (or the store writer) like the other preference files.

---

### [BASSA] Plugin module cache can keep a stale module after an update
`crates/gogosql-ui/src/workspace/plugins.rs:1202-1218, 1138-1140`

`load` reads the file outside the cache lock, then inserts it. If an install's `forget` runs
between a worker's read of the old file and its insert, the old bytes stay cached under the
target path until the next install. Fix: keep a generation per path, bumped by `forget`, and
insert only when the generation read before `std::fs::read` still matches.

### [BASSA] `decode` accepts `%+1` as an escape
`crates/gogosql-ui/src/workspace/url.rs:45-52`

`u8::from_str_radix` accepts a leading `+`, so `%+1` decodes to byte 0x01 instead of staying
literal. Check both bytes with `is_ascii_hexdigit` first. Test: `decode("a%+1") == "a%+1"`.

### [BASSA] The MCP activity log ignores privacy mode
`crates/gogosql-ui/src/workspace/mcp_settings.rs:256-268`

The log shows the peer and the client's raw `connection` argument (a connection name) even in
privacy mode, while the approval window masks it via `connection_name`. Pass the detail through
`redact_sessions`/`private_text` when drawing.

### [BASSA] "Set PIN" runs PBKDF2 (100 000 rounds) on the UI thread
`crates/gogosql-ui/src/workspace/pref_sections.rs:603-615`

`salted_hash` is computed inside the click handler; in a debug build this stalls the frame for
seconds, in release ~0.1 s. The unlock check already runs as a background task. Run it as a task
and set `lock_pin_hash` when it completes.

### [BASSA] Dead scratch stores in `Stores::from_persistence`
`crates/gogosql-ui/src/stores.rs:280-297, 272-276`

`from_persistence` builds work, bookmark and local-history stores over
`<temp>/gogosql-scratch`, which `open` replaces at once; nothing else calls it. Build the real
stores directly in `open` (pass `paths` to `from_persistence`) and drop the scratch path.

### [BASSA] Settings export on the UI thread serialises the whole settings each click; pack and settings import messages are not coded
`crates/gogosql-ui/src/workspace/pref_sections.rs:796, 831`; `extensions.rs:602, 628`

Minor: the JSON is built in the frame (small), and parse errors from `serde_json` are shown raw
without a `GGS-` code and localization key, unlike `read_limited` errors. Wrap them in a coded
`ErrorDetail` ("Settings_ImportInvalid", "Tools_PackInvalid").

## Resolution

All 12 fixed, plus the partly read files completed: the MCP file policy resolves paths before checking, compares with the resolved home ignoring case where the system does, and refuses the app's data folder, system configuration, hidden folders, symlinked final components and device spellings; every MCP call has a deadline and is cancelled when the server stops or an HTTP client leaves; pack import holds back external tools; assistant key and PIN work in the background; passwords kept out of MCP logs through one rule; plugin store writes in the background with coded errors.
