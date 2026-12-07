# Audit: Interface: editor, workspace and MCP server (cycle 9)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 9: crates/gogosql-ui/src/editor/, crates/gogosql-ui/src/workspace/, stores.rs

## Summary: 1 alta, 5 media, 10 bassa

Files read (line ranges):
- workspace/mcp.rs 1-764 (all); mcp_tools.rs 1-815 (all); mcp_tools/ops.rs 1-1437 (all);
  mcp_stdio.rs 1-385 (all); mcp_settings.rs 1-258 (all); safety.rs 1-416 (all); ai.rs 1-227 (all);
  file_job.rs 1-35 (all); stores.rs 1-606 (all)
- workspace/pref_sections.rs 1-120, 700-921 (settings import/export, API key commit)
- workspace/plugins.rs 225-505, 671-1090 (consent, run, export jobs, dialogs, manager, install)
- workspace/extensions.rs 60-260 (substitute, run, execute); url.rs 1-250
- editor/code_editor.rs 300-1138; editor/decorations.rs 20-259; editor/text_ops.rs 1-40;
  code_view/history.rs (grep of the byte cap)
- Not read in full this cycle: code_view/widget.rs, edit.rs, folding.rs, cursors.rs, keymap.rs,
  menus.rs, connection_form.rs, sessions_view.rs, keyboard.rs, prefs.rs, highlight.rs, plugins.rs
  1-225 and 1090-1456, pref_sections.rs 120-700, extensions.rs 260-671, url.rs 250-379.

Cycle 5 fixes checked and still in place: library tools (`query_history`, `saved_queries`,
`work_sessions`) go through `Ctx::connection_filter`; `export_query` asks first and applies
`export_path`; the unbounded-write check uses `tokenize_checked` for every reading; a failed keychain
read never replaces the MCP token (`load_token`, `Boot` state, retries reuse the token);
`FindCache` returns an `Arc` and `style_key` hashes (revision, needle, case); the find and replace
boxes go through `name_field` and Go to line uses `labelled_by`; settings import goes through
`imported_from` (but see the MEDIA finding: it is incomplete); the popup arrows wrap over the
visible items; `extract_sql` skips the fence tag; `substitute` scans once; `--max-rows` is clamped;
`kill_session` approves the exact `kill_session_sql`; the undo history has `MAX_BYTES`; external
tool pipes use `PIPE_GRACE`.

---

### [ALTA] `import_csv` preview reads any file on disk without approval or a path policy
`crates/gogosql-ui/src/workspace/mcp_tools/ops.rs:835-891`

**What is wrong:** without `apply`, `import_csv` calls `service.preview(path, …, 20, …)` on the
path the client sends and returns `fileColumns` and `firstRows`. Nothing asks the user, and the
path gets none of the checks `export_path` makes: it can be relative or contain `..`, it can be
hidden or under a hidden folder of the home folder, and any extension is accepted. Only the Files
and Insert powers are required. The CSV reader returns any text file line by line. With `apply`,
the user is asked, but the read itself is never checked.

**Scenario:** a client given Administrator (or Custom with Files+Insert) powers is steered by a
prompt injection in a table comment. It calls `import_csv {connection, table: "t", path:
"/home/u/.ssh/id_ed25519"}` and gets the header and the next 20 lines, which is most of the
private key. `~/.config/…/credentials`, `~/.pgpass` and `.env` files leak the same way. The
activity log shows only "conn t".

**Fix:** keep one path policy for every MCP file argument, read or write: generalise
`export_path` into `file_path(raw, Access::Read | Access::Write, &["csv", "txt", "tsv"])` and
use it in `import_csv`, `backup` and `restore`. Ask for approval before any file is read
(`approve_file` with "Read <path> for import preview"). Log the path in the activity detail.
Test: a hidden home path and a `..` path are refused, and the preview asks first.

### [MEDIA] Settings import still silently applies the safety rules and the privacy settings
`crates/gogosql-ui/src/workspace/pref_sections.rs:695-746`

**What is wrong:** `Guarded` covers the MCP server, the assistant address, the external tools and
the PIN only. These are applied without asking:
- `ext.environments`: the per-environment `SafetyRules` (confirm before writes, block data edits,
  block structure, block scripts, block import);
- `ext.warn_unbounded_writes`;
- `history_skip_secrets` and `privacy_mode`;
- `disconnect_after_minutes` and `lock_after_minutes`.

**Scenario:** a colleague's settings file has `environments.production.confirm = Never` and no
blocks. After the import, `DELETE FROM orders` on Production runs without the confirmation the
user relies on. Nothing on screen says that the protection changed.

**Fix:** add `Guarded::SafetyRules` (environments and the unbounded warning),
`Guarded::Privacy` (skip secrets, privacy mode) and `Guarded::Locking` (lock and disconnect
timers), each with a label key in all five locales. Extend `an_import_holds_back_the_guarded_settings`.

### [MEDIA] Data-modifying CTEs are never flagged as unbounded writes
`crates/gogosql-ui/src/workspace/safety.rs:60-86`

**What is wrong:** `unbounded_in` looks only at words at depth 0. In PostgreSQL,
`WITH d AS (DELETE FROM orders RETURNING *) SELECT count(*) FROM d` has the DELETE at depth 1.
The first top-level verb is SELECT, so `false` is returned. The same applies to
`WITH u AS (UPDATE t SET a = 1 RETURNING id) SELECT …`.

**Scenario:** the user runs that statement on Production: every row of `orders` is deleted with
no "without WHERE" warning. If the classifier also reports it as a query, the "confirm writes"
rule does not ask either.

**Fix:** besides the top-level verb, check each CTE body. For every `AS (` at depth 0, take the
words at depth 1 up to the closing parenthesis and apply the same UPDATE/DELETE plus WHERE check.
Add tests for both forms. Check that the classifier in `gogosql_sql` returns `DataModification`
for them; that is outside this area, so tell the owner of `gogosql-sql`.

### [MEDIA] `search_data` fails on PostgreSQL tables with uuid/json columns; wildcards are not escaped
`crates/gogosql-ui/src/workspace/mcp_tools/ops.rs:306-334`

**What is wrong:** columns are chosen by a type-name substring that includes "uuid", "json" and
"xml". Each gets `col LIKE '%text%'` with no cast. PostgreSQL has no `uuid ~~ text` or
`json ~~ text` operator, and SQL Server rejects `xml LIKE`. One such column makes the whole
statement fail. Also, `%` and `_` in the search text are not escaped, so `text: "50%"` matches
far too much.

**Scenario:** `search_data` on any table with a uuid primary key (very common on PostgreSQL)
always returns "operator does not exist: uuid ~~ unknown".

**Fix:** build the predicate through the dialect, with a hook such as
`Dialect::text_search_predicate(column, type_name, pattern)` (**Template Method**), that casts
non-text types (`CAST(col AS TEXT)`, `CONVERT(NVARCHAR(MAX), col)`) and escapes the pattern with
`ESCAPE '\'`. Add an engine test for PostgreSQL uuid/jsonb.

### [MEDIA] Editor decorations do O(buffer) conversions per diagnostic on every frame
`crates/gogosql-ui/src/editor/code_editor.rs:819-846, 877, 886`; `editor/text_ops.rs:8-19`

**What is wrong:** `decorate` runs every frame. For each parameter, the current statement and
each diagnostic it calls `to_char` twice, which is `char_of_byte`, a linear `char_indices` scan
from the start of the text. While the pointer hovers, `byte_of_char` (also linear) and
`identifier_at` run as well. The unknown-name diagnostics are unbounded
(`studio::unknown_diagnostics`).

**Scenario:** a 2 MB script with "flag unknown names" on and 400 warnings costs 800 scans of
2 MB per frame, including the caret blink. Typing and scrolling stutter.

**Fix:** convert once per (revision, decorations change). Keep the decorations' char ranges in a
cache keyed by `self.revision()` and a decorations generation, or keep one sorted
byte→char line index per revision and binary-search it. Paint only the ranges inside the visible
rows.

### [MEDIA] "New token" writes the keychain on the UI thread, ignores failure, and the running server diverges from the store
`crates/gogosql-ui/src/workspace/mcp_settings.rs:230-234`; `mcp.rs:313-317`

**What is wrong:** `set_app_secret` (a blocking keyring/D-Bus call) runs inside the frame. Its
error is dropped with `let _`, and `mcp::set_token` installs the new token anyway. If the write
failed, the running server uses a token that is stored nowhere: the user copies it into the
clients, and at the next start `load_token` reads the old one, so every client gets 401. If the
server is still booting (`Boot::Loading`), `set_token` does nothing and the boot thread may start
the server with the token it read before the write. "Copy token" then copies the old one.
`PrefView::commit` (`pref_sections.rs:40-47`) also drops the API key write error without telling
the user.

**Fix:** run the regeneration as a background task. Only on `Ok` call `set_token` and show
"token replaced"; on `Err` show the coded error (GGS-MCP-0003 style) and keep the old token. For
a token changed while booting, set `BOOT` back to `Idle` so the next frame reloads. Report the
API key write error from `commit`.

---

### [BASSA] `backup`/`restore` paths have no path policy; the BACKUP SQL holds the user's session without a timeout
`crates/gogosql-ui/src/workspace/mcp_tools/ops.rs:1253-1313`

The approval window shows the command, but the path may be relative, hidden or anywhere (for
example `~/.bashrc` as the pg_dump output, or `/etc/…` read by restore). Apply the shared file path
policy (see the ALTA finding). `BackupPlan::Sql` runs through `s.with_connection` on the app's own
session with no timeout or cancel, and `Command` runs with `output()` and no time limit. Use
`mcp_exec::COMMAND_TIMEOUT_SECONDS` and a cancellable token, and a deadline for the child.

### [BASSA] MCP `explain` runs on the app's session with no timeout
`crates/gogosql-ui/src/workspace/mcp_tools/ops.rs:65-74`

`s.explain(&sql, &CancellationToken::new(), 0)`: a planner that is stuck on a lock (Oracle
`EXPLAIN PLAN` waiting on `PLAN_TABLE`, or catalogue locks) holds the session that the user's
editor shares, indefinitely. Pass `mcp_exec::COMMAND_TIMEOUT_SECONDS`.

### [BASSA] `admin_view` returns other sessions' SQL text and the server log under the metadata power only
`crates/gogosql-ui/src/workspace/mcp_tools/ops.rs:1195-1231`; `mcp_tools.rs:415-420`

`expensiveQueries`, `log` and `locks` contain statement texts with literals (data). A Custom
mode with ReadMetadata but not ReadData still gets them. Require `P::ReadData` for those views.

### [BASSA] A file job that panics or cannot spawn leaves the view busy for good
`crates/gogosql-ui/src/workspace/file_job.rs:24-34`

`poll` maps `Disconnected` to `None`, the same as "still running". In settings import/export
(`pref_sections.rs:787`), the plugin install and the pack export, the job stays `Some` and the
buttons stay disabled until the dialog is reopened. Return an enum (`Running`/`Done(T)`/`Lost`)
and report "Lost" as an error.

### [BASSA] Go to line closes on any Escape press, even when it lacks focus
`crates/gogosql-ui/src/editor/code_editor.rs:1127-1131`

`ui.input(|i| i.key_pressed(Key::Escape))` is read whatever has focus. An Escape meant for the
completion popup, the find bar or a dialog also closes the Go to line bar. Use
`r.lost_focus() && key_pressed(Escape)` as the find bar does.

### [BASSA] Bracket matching tokenizes the whole buffer per edit with no size cap and the wrong dialect
`crates/gogosql-ui/src/editor/code_editor.rs:391-394`

`bracket_tokens(&self.text, None)` runs on every revision (each keystroke) over the whole text,
with no cap like the 512 KB cap in highlighting. It uses ANSI rules, so brackets inside MySQL `#`
comments, backtick names or PostgreSQL `$$` bodies are paired. Pass `env.splitter`, and skip or
window the scan above the highlight limit.

### [BASSA] Find bar searches the match list linearly every frame
`crates/gogosql-ui/src/editor/code_editor.rs:992-996`

`matches.iter().position(|m| *m == c)` runs every frame while the bar is open. With 200 000
matches that is a 200 000-element scan per repaint. The matches are sorted, so use
`binary_search`, or cache the index when `find.current` is set.

### [BASSA] `--connection` intersection compares the raw strings only
`crates/gogosql-ui/src/workspace/mcp_stdio.rs:84-99`

If the preferences list holds a connection's id and the command line gives its name (or the other
way round), nothing matches and every connection is refused. This fails closed but surprises the
user. Resolve both lists to descriptor ids against `saved` before intersecting.

### [BASSA] `add_history` clones the whole settings for every statement run
`crates/gogosql-ui/src/stores.rs:446-451`

`self.persistence.settings.current()` copies `UserSettings` (shortcuts map, tools, environments)
on the UI thread to read one bool. A script of 5 000 statements makes 5 000 copies. Read the flag
through a borrowing accessor, or pass it in from `AppState.settings`.

### [BASSA] Several approval windows open at the same spot
`crates/gogosql-ui/src/workspace/mcp.rs:614-665`

Each pending approval is a `Window` anchored at `CENTER_CENTER`. With two concurrent MCP writes,
the windows sit exactly on top of each other, so the user can approve the hidden one while
reading the other's SQL. Show one approval at a time (the first in the queue) with a "1 of N"
counter.

## Resolution

All 16 fixed: one file policy and one approval step for every MCP tool that reads or writes a file (import_csv preview included; private keys, hidden folders, relative paths and `..` refused); the guarded settings-import set defined once next to the settings type; writes inside a WITH flagged by the unbounded-write check; one shared text-search filter with dialect casts, case fold and escaped wildcards; editor decorations through a char index and only for visible rows; the access token switched only after the keychain write succeeded; timeouts for backup, restore and explain; one approval window at a time.
