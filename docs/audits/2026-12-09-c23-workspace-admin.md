# Audit: Interface: workspace, MCP and administration (cycle 23)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 23: workspace (except safety.rs, plugins.rs) and admin

## Summary: 0 alta, 1 media, 10 bassa

### Coverage

Read completely:

- `workspace/mcp_tools/ops.rs` 1-1423, `workspace/mcp_tools.rs` 1-989, `workspace/mcp_tools/files.rs` 1-500,
  `workspace/mcp.rs` 1-917, `workspace/mcp_stdio.rs` 1-447, `workspace/pref_sections.rs` 1-1074,
  `workspace/extensions.rs` 1-753, `workspace/connection_form.rs` 1-655, `workspace/url.rs` 1-426,
  `workspace/keymap.rs` 1-415, `workspace/mod.rs` 1-394, `workspace/menus.rs` 1-341,
  `workspace/mcp_settings.rs` 1-281, `workspace/prefs.rs` 1-235, `workspace/ai.rs` 1-227,
  `workspace/sessions_view.rs` 1-182, `workspace/keyboard.rs` 1-111, `workspace/file_job.rs` 1-89
  (the whole `workspace/` area except the two excluded files).
- `admin/data_compare/sorted_rows.rs` 1-536, `admin/prerequisites.rs` 1-250, `admin/run_log.rs` 1-184,
  `admin/loader.rs` 1-109, `admin/sequence.rs` 1-449 (the admin files earlier audits never or
  barely covered).

NOT read (context limit; left for the next cycle): `admin/schema_compare.rs` (2802),
`admin/scheduler.rs` (1268), `admin/explorer_menu.rs` (1252), `admin/apply_sql.rs` (1068),
`admin/data_compare.rs` (947), `admin/fake_data.rs` (892), `admin/users.rs` (827),
`admin/backup.rs` (675), `admin/transfer.rs` (615), `admin/jobs.rs` (571), `admin/multi_query.rs` (548),
`admin/er_export.rs` (404), `admin/script_stream.rs` (396), `admin/package_editor.rs` (346),
`admin/docs.rs` (341), `admin/terminal.rs` (129), `admin/data_compare/script.rs` (98), `admin/mod.rs` (53),
and all of `tools/` (explorer.rs 2179, explorer_layouts.rs 1367, cart.rs 1058, properties.rs 616,
connections.rs 606, activity.rs 550, pg_listen.rs 328, history.rs 243, assistant.rs 233,
bookmarks.rs 158, sessions.rs 124, name_pattern.rs 112, mod.rs 63). `users.rs`, `explorer_menu.rs`,
`script_stream.rs` and `terminal.rs` have the least earlier coverage and should go first.

---

### [MEDIA] Data compare panics on a number whose exponent is `i64::MIN`

`crates/gogosql-ui/src/admin/data_compare/sorted_rows.rs:69-93`

`canonical()` parses the exponent as `i64` and then evaluates `-exponent`. For a text value such as
`1e-9223372036854775808` (or `1.5e-9223372036854775807`, which becomes `i64::MIN` after
`checked_sub(frac.len())`), `numeric()` accepts it (it parses to the finite `0.0`), so
`KeyPart::of` calls `canonical`. There `exponent == i64::MIN`, and `-exponent` overflows: a debug
build panics with "attempt to negate with overflow". A release build wraps, takes the
`-exponent < len` branch, computes `point = (len + exponent) as usize` (a huge value) and panics
on `&trimmed[..point]`.

Scenario: a varchar key or compared column holds that text (pasted data, a fuzzed import). The
data compare's worker panics on the user's own data and the compare is lost. `same_value` goes
through the same path for every compared value, not only for keys.

Fix: make `canonical` total. Work out the exponent with checked arithmetic (`checked_neg`,
`checked_add`) and return `None`, or the `{trimmed}e{exponent}` form, when it overflows. Add the
`i64::MIN` spellings to `canonical_spellings`.

### [BASSA] An MCP approval outlives its call: the deadline and the client's disconnect are ignored while waiting

`crates/gogosql-ui/src/workspace/mcp.rs:728-741` (`Shared::approve`), callers in
`workspace/mcp_tools.rs:749-783`

`approve` blocks on `rx.recv_timeout(APPROVAL_TIMEOUT)` (300 s) and never looks at the call's
token. The `ClientWatch` cancels the token when the client hangs up, and the deadline cancels it
when the limit passes, but the approval window stays on screen for up to 5 minutes. The handler
thread and its `MAX_HANDLERS` slot stay held for the same time. If the user then clicks Approve,
they approve a request whose client is gone. Only the next statement fails, with "Stopped".

Fix: pass the call's `CancellationToken` to `McpHost::approve` (stdio ignores it). Wait in short
`recv_timeout` slices that check `token.is_cancelled()`. On cancel, remove the entry from
`approvals` and return `false`, so the window disappears at once.

### [BASSA] The stdio host opens a connection with no deadline, holding the server and the open-list lock

`crates/gogosql-ui/src/workspace/mcp_stdio.rs:153-162`

`session()` calls `manager.connect(&descriptor, &CancellationToken::new())` while holding
`self.open`. The call's deadline (`Ctx::deadline`) is not used, because `McpHost::session` takes
no token. A server that never answers (a firewall that drops packets, an SSH tunnel waiting on
the agent) blocks the whole stdio loop for as long as the driver's own timeout, possibly forever.
Every later request waits behind it.

Fix: give `McpHost::session` the call's token (`Ctx::session` passes `self.cancel()`), connect
with it, and connect outside the `open` lock (insert after the connect, checking again for a
session opened meanwhile).

### [BASSA] MCP file paths are checked once, then opened by name after an approval that can last minutes

`crates/gogosql-ui/src/workspace/mcp_tools/files.rs:239-291`; uses in
`workspace/mcp_tools/ops.rs:757-790` (export), `:800-868` (import), `:1233-1292` (backup/restore)

`FileRequest::check` refuses symlinks and protected folders on the path as it is when checked.
The tool then waits for the approval (up to 300 s) and opens `file.path` by name. A file or
folder replaced by a symbolic link in that window (for example `/tmp/out.csv` swapped for a link
to `~/.bashrc`-style targets with a permitted extension) is followed. The policy promises that
these targets are off limits.

Fix: run the check again right after the approval and immediately before opening. Better, open
the file in the policy (no-follow open with `O_NOFOLLOW` / `FILE_FLAG_OPEN_REPARSE_POINT`,
`create_new` for new files), confirm that the opened handle's canonical path still passes, and
hand the open file to the export/import.

### [BASSA] External tool failures show untranslated English text

`crates/gogosql-ui/src/workspace/extensions.rs:177` (`"No program"`), `:198` (`"{program}: {e}"`),
`:238-241` (`"{program}: stopped after {} s"`)

These strings become argument `{1}` of the localized `Tools_FailedText` notification. An Italian,
Spanish, French or German user reads "stopped after 300 s" / "No program" in English. That breaks
the "every visible string is localized" rule, and the errors carry no `GGS-` code.

Fix: return a `GgsError` with `ErrorDetail` keys (for example `Tools_NoProgram`,
`Tools_TimedOut` with the seconds, `Tools_SpawnFailed` with the OS message as the technical
detail) and codes, render it with `file_io::error_text`, and add the keys to the five resource
files.

### [BASSA] A PIN set just before leaving the Privacy section is silently lost

`crates/gogosql-ui/src/workspace/pref_sections.rs:663-687`

"Set PIN" moves the PIN into a background `pin_job` (a deliberately slow derivation) and clears
the field. The job is collected only inside `privacy()`, which is drawn only while the Privacy
section is shown. If the user clicks Set PIN, goes to another section and presses Save before
returning, `ext.lock_pin_hash` is never written. The PIN the user typed is dropped without any
message, and the field is already empty.

Fix: poll `view.pin_job` from `section_ui` (or from the dialog's frame) whatever the section is.
On Save, either wait for it or keep the Save button disabled while it runs.

### [BASSA] `extract_sql` throws away a block it already found when a later fence is not closed

`crates/gogosql-ui/src/workspace/ai.rs:187-192`

Inside the loop, `after.find('\n')?` and `body.find("```")?` return `None` from the whole
function. An answer such as "```text\nnote\n```\n…and use ``` to quote" (or one cut off by
`max_tokens` inside a second block) yields `None` even though `first` already holds a block. The
assistant then shows "no SQL" for an answer that has some.

Fix: `break` out of the loop when the fence line or the closing fence is missing, and return
`first`. Add a test for a trailing unterminated fence.

### [BASSA] The preferences search misses labels the sections show

`crates/gogosql-ui/src/workspace/pref_sections.rs:206-213` (Editor), `:223-232` (Safety)

`Section::label_keys` is the list the search uses, but it lacks labels that the sections draw.
The Editor section shows "Settings_FlagUnknownNames" (line 333), and the Safety section shows the
`ConfirmStatements` choices (line 406). Searching for "unknown names" finds no section.

Fix: list every label key each section draws. A test that compares the keys passed to `f.row` /
`f.check` with `label_keys` would keep the two in step. Alternatively, derive both from one table
per section.

### [BASSA] The MCP activity log redacts and formats up to 100 lines on every frame

`crates/gogosql-ui/src/workspace/mcp_settings.rs:257-278`

While the activity accordion is open, each frame builds a `format!` string per entry and runs
`redact_sessions`. In privacy mode that clones the text once per open session and scans every
private parameter for each of the 100 entries. It also calls `mcp::log_len()` and
`mcp::current_token()` (a token clone) every frame. That is per-frame allocation, against rule 4.

Fix: keep a cached `Vec<String>` of the rendered lines, keyed by a log revision counter in
`Shared` (bumped in `record`) plus the privacy flag and the sessions' fingerprint, and draw it
with `ScrollArea::show_rows`.

### [BASSA] Small correctness gaps found on the way

- `workspace/mcp_tools/ops.rs:247-253` `split_name`: `rsplit_once('.')` before quotes are
  removed, so an unqualified quoted name that contains a dot (`"sales.2024"`) becomes schema
  `sales`, table `2024`, and `describe_table`, `edit_rows`, `transfer_table` and the others report
  "Table … not found". Fix: split with the dialect's identifier splitter (quote-aware), which the
  SQL crate already has for parsing qualified names.
- `admin/prerequisites.rs:57-67, 94-97`: when the fix dialog raises `fixed` while a check is still
  running, `check()` replaces `self.checking` without cancelling the earlier task, which keeps
  holding the user's session until it ends. Fix: cancel the previous `Pending` in `check()` before
  spawning.

### Earlier fixes checked

- c9/c13/c17 MCP fixes are in place: import preview approval (`ops.rs:833-835`), `explain` and
  `edit_rows` timeouts, `admin_view` read-data gate (`ops.rs:1172-1177`), off-thread token
  regeneration with install-only-on-success (`mcp.rs:335-398`), coded keychain errors, the
  log's secret filter (`mcp_tools.rs:866-867`), the `--connection` intersection by id
  (`mcp_stdio.rs:86-101`), the bounded header reader and the request deadline.
- The settings import holds every guarded setting (`pref_sections.rs:837-854`); the pack import
  holds tools (`extensions.rs:483-500`); file jobs that panic report `Lost` (`file_job.rs`).

## Resolution

All 11 fixed: data compare's canonical() uses checked exponent arithmetic; MCP approvals and stdio connects follow the call's token; file requests are rechecked after approval; external-tool errors are coded (GGS-EXT-0001 to 0003); the PIN result is never lost; extract_sql keeps a found block; preferences search finds the safety choices; the MCP activity log is cached; split_name respects quotes; a new prerequisites check cancels the old one.
