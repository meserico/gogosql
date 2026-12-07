# Audit: gogosql-data and gogosql-persistence (cycle 6)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 6: gogosql-data (session, MCP exec, cancel, manager, registry, writer, identity, connection setup, errors) and gogosql-persistence

## Summary: 1 alta, 3 media, 7 bassa

Files read completely with the Read tool (line ranges):
- `gogosql-data/src/session.rs` 1-400, 400-849, 849-1298, 1298-1797, 1797-2290 (all; `session/tests.rs` is tests only, not read)
- `gogosql-data/src/mcp_exec.rs` 1-306; `cancel.rs` 1-188; `manager.rs` 1-240; `registry.rs` 1-25; `identity.rs` 1-307; `connection_setup.rs` 1-311; `errors.rs` 1-317
- `gogosql-data/src/writer.rs` 1-620 (all non-test code ends at 464; 465-1010 is the test module)
- `gogosql-persistence/src/lib.rs` 1-138, `json.rs` 1-325, `errors.rs` 1-57, `workspace.rs` 1-542, `connections.rs` 1-505, `query_history.rs` 1-563, `history.rs` 1-260 (non-test ends at 202), `scheduler.rs` 1-350, `secrets.rs` 1-758, `settings.rs` 1-222, `window.rs` 1-96
- (`query_history.rs` does not exist in gogosql-data; the query history lives in persistence.)

Earlier fixes checked and correct: MCP wrapper close with its own token (`close_wrapper`) plus `discard_connection`; MCP transaction check under the gate; catalogue reads via `with_reader`; keep-alive ping bounded; `forget_connection_state` under the gate in `open`/`enter_within`; `fetch_cursor` lookup by id under one lock; stoppable grid writes / commit / rollback; case-exact identity keys; import stripping of executable options; history size caps and streamed writes; monthly schedules from `start` and DST gap handling; coded data and store errors (every `DataError_*`, `Debugger_*`, `Session_*`, `Grid_CommitPendingFirst`, `Error_ReadOnlyConnection` key exists in all five locale files).

---

### [ALTA] The "never save over an unread file" guard is cleared by another store instance, which then lets the UI overwrite the file with an empty state
`crates/gogosql-persistence/src/json.rs:27-66, 91-97`; second instances in `crates/gogosql-ui/src/workspace/mcp_tools.rs:32-39` (`Library::open`), used by `ops.rs:141` (`lib.work.load()`) and `ops.rs:121` (`l.bookmarks.load()`)

`JsonFile` keeps the "could not be read" state in a process-wide map keyed by path, and **any** successful `read()` of that path removes it. The MCP `Library` opens its own `WorkSessionStore` and `BookmarkStore` over the same files. Failure scenario: at start-up OneDrive or an antivirus holds `work-sessions.json`; the UI's load fails, the UI starts from `WorkSessions::default()` and its saves are refused (GGS-STORE-0002, only logged at `stores.rs:181`, so the user is never told). Later an MCP client calls `work_sessions`: the MCP store's `load()` now succeeds and clears the flag. The UI's next periodic save writes its in-memory state, which does not hold the saved sessions, over the file: every saved work session (including the unsaved editor text they hold) is gone. Bookmarks go the same way (`BookmarkStore` cache in the UI is the empty default). Even without MCP, the refused saves mean the whole run's work-session state is silently never written.

Fix: make the unread state belong to the store that loaded the file, not to whoever reads the path next: (a) one store instance per file (pass the app's `Arc<WorkSessionStore>`/`BookmarkStore`/`QueryHistoryStore` into `Library` instead of opening new ones), and (b) in `JsonFile::write`, when the owner's last load failed, re-read the file: if it is readable now, set the existing file aside (`set_aside`) before writing, so neither the old content nor the new state is lost; surface GGS-STORE-0002 to the user (notification) instead of only logging. Add a test with two instances over one path.

### [MEDIA] Uncommitted work in an implicit transaction (MySQL `autocommit=0`, SQL Server `IMPLICIT_TRANSACTIONS ON`) is invisible to Commit, the quit check and idle disconnect
`crates/gogosql-data/src/session.rs:116-127` (`pending()` excludes `implicit_transactions`), `1633-1635` (`has_pending_transaction`), `1686-1689` (`end_transaction` returns `Ok` when not `pending()`), `455-467` (`rollback_pending_quietly`)

The session tracks `implicit_transactions`, and MCP and grid writes respect it (`in_transaction()`), but everything user-facing uses `pending()`: `has_pending_transaction()` drives the editor's Commit/Rollback state (`sql_editor.rs:897, 1223`), the quit warning (`app/work.rs:963`, `app.rs:1027`) and idle disconnect (`app/work.rs:1330` skips sessions with a pending transaction). Failure scenario: on MySQL the user runs `SET autocommit = 0; UPDATE orders SET ...;` (or saves a grid edit, which joins the implicit transaction through the savepoint branch of `run_in_transaction_held`). No pending indicator is shown, Commit does nothing (`end_transaction` returns `Ok(())` without sending COMMIT), quitting does not warn, and idle disconnect closes the session; the server rolls the work back. Silent loss of the user's changes.

Fix: track whether a statement ran since the last COMMIT/ROLLBACK while `implicit_transactions` is on (set a `implicit_dirty` flag in `track_transaction` for any statement that is not transaction control, clear it on `TxEffect::End`), and make `pending()` include it; `end_transaction` then sends `COMMIT`/`ROLLBACK` as for an explicit transaction, and `rollback_pending_quietly` rolls it back. Add session tests for `SET autocommit=0` + UPDATE + `has_pending_transaction()` and Commit.

### [MEDIA] The MCP query history (and bookmarks) are read from a private cache that never refreshes
`crates/gogosql-persistence/src/query_history.rs:56-63, 325-332`; `workspace.rs:91-109`; instances opened in `gogosql-ui/src/workspace/mcp_tools.rs:37`

`QueryHistoryStore` and `BookmarkStore` cache the file on first use and never re-read it; they assume they are the only instance over the file. The MCP `Library` opens second instances, so its first `query_history` call freezes the list: statements run afterwards in the window are never returned to the MCP client for the rest of the run (and `saved_queries` never shows bookmarks added later). Fix together with the ALTA finding: share the app's store instances (one per file); document on the stores that they must be single-instance per path, or make them check the file's modification time before using the cache.

### [MEDIA] A session can end up Open after it was disconnected (keep-alive or auto-reconnect racing `close`)
`crates/gogosql-data/src/session.rs:356-429` (`open`), `433-453` (`close`), `637-650` (keep-alive reopen), `565-582` (`reopen_if_lost`); `manager.rs:109-124`

`open()` has no single flight and nothing tells it the session was closed while it was connecting: the connect, the password command and the tunnel all run before the gate is taken, and at the end it unconditionally installs the connection and sets `Open`. Failure scenario: the keep-alive thread finds a dead connection and calls `open(&CancellationToken::none())` (the connect can take seconds, e.g. through an SSH tunnel). Meanwhile the user disconnects: `manager.disconnect` removes the session and `close()` sets `Disconnected` and drops the tunnel. Then `open()` finishes, opens a new tunnel (`effective_descriptor` sees no tunnel), installs a live connection and sets `Open`. The connection and tunnel stay open, unlisted, until the last `Arc<Session>` (held by tabs) is dropped, and those tabs see an open session that the manager no longer knows. Two concurrent `reopen_if_lost` calls likewise both connect and one connection is thrown away.

Fix: give the session an "epoch" (bumped by `close`) read at the start of `open` and checked under the gate before installing the connection (drop the new connection if it changed), and make reopening single-flight (a `Mutex<()>` around `open`, the second caller rechecking `state()` after taking it). Keep-alive's reopen should use a token that `close` cancels.

### [BASSA] The Windows password-command quoting test never compiles
`crates/gogosql-data/src/connection_setup.rs:242-257`

The test module is `#[cfg(all(test, unix))]`, and inside it `a_quoted_program_path_runs_on_windows` is `#[cfg(windows)]`, so it is compiled on no platform; the cycle 3 fix (`raw_arg`) has no running test. Fix: make the module `#[cfg(test)]`, mark the unix tests `#[cfg(unix)]` individually.

### [BASSA] `fetch_cursor` never checks whether the connection died
`crates/gogosql-data/src/session.rs:1497-1504`

On a failed fetch the cursor is closed and `Ok(None)` returned, but `check_alive` is not called (every other path calls it on a non-cancel error). If the connection dropped during "Load more", the session stays `Open` with a dead connection; the next statement fails once before the session notices, and with "Reconnect and run again" the reconnect path is bypassed for that first failure. Fix: call `self.check_alive(&mut gate)` before returning `Ok(None)` for a non-cancel error.

### [BASSA] ODBC MCP read: a failed switch back to read-write is swallowed and the user's connection stays read-only
`crates/gogosql-data/src/mcp_exec.rs:189-195`

When the read itself failed, the error of `conn.set_read_only(false)` is dropped. The user's own connection then stays in `SQL_MODE_READ_ONLY`, and the user's next INSERT fails for no visible reason. Fix: if restoring fails, call `session.discard_connection()` (as the wrapper close does), whatever the read's outcome.

### [BASSA] Grid write entry points without Stop or timeout remain, and the MCP write uses one
`crates/gogosql-data/src/writer.rs:167-183` (`apply`, `apply_with` call `apply_limited` with `WriteLimits::none()`); caller `gogosql-ui/src/workspace/mcp_tools/ops.rs:664`

The cycle 3 fix added `apply_limited`, but the unbounded wrappers stay and the MCP grid write uses `apply_with`: an MCP update that waits on a row lock holds the session's gate with no timeout and no cancel (the MCP request's token is not passed). Restructure: remove `apply`/`apply_with` (tests can pass `WriteLimits::none()`), and have the MCP tool pass its token and the MCP command timeout.

### [BASSA] Daily, hourly and weekly schedules drift by an hour across DST
`crates/gogosql-persistence/src/scheduler.rs:174-184`

Monthly occurrences are computed in local time, but the other recurrences add a fixed UTC `Duration` (24 h, 7 days). A daily task at 09:00 local runs at 10:00 (or 08:00) after the clocks change, and stays there. Fix: compute daily/weekly occurrences like monthly ones, as n days/weeks after `start` in local wall-clock time through `local_to_utc`; keep hourly in UTC.

### [BASSA] The "do not overwrite an unreadable file" rule still lives in four places
`crates/gogosql-persistence/src/connections.rs:165-184`, `query_history.rs:334-350`, `history.rs:118-138`, `json.rs:47-81`

`json.rs` presents `JsonFile` as "the one place the rule lives", yet `ConnectionStore`, `QueryHistoryStore` and `JsonHistoryStore` each re-implement read / NotFound / set-aside with their own semantics (returning the error to the caller instead of the unread map). CLAUDE.md rule 5: one owner. Fix: give `JsonFile` a `try_load() -> GgsResult<Option<T>>` used by these three (and the window store), so the policy, and the fix of the ALTA finding, apply everywhere at once.

### [BASSA] Leftover uncoded errors in persistence and a silent fixed salt
`crates/gogosql-persistence/src/workspace.rs:218, 229, 232, 250, 312` (`GgsError::other("No randomness…")`, `"Encryption failed."`, serde text), `connections.rs:188`, `history.rs:141`; `workspace.rs:389-391`

These reach the user (export with a passphrase, saving connections) without a `GGS-` code or a localization key. `salted_hash` falls back to the fixed salt `[7; 8]` when `getrandom` fails instead of failing. Fix: add coded constructors to `persistence/src/errors.rs` (as for the store errors) and return an error from `salted_hash` when no randomness is available.

## Resolution

All 11 fixed: one store instance per file shared by the window and the MCP server, the unreadable state kept per instance and re-checked before every save, failed writes reported to the user; implicit server transactions (MySQL autocommit=0, SQL Server IMPLICIT_TRANSACTIONS) read back from the server after each batch so Commit, quit and idle handling see them; a close during an open wins and opens are single-flight; grid writes always have Stop and a timeout; DST-safe daily and weekly schedules; no fixed-salt fallback.
