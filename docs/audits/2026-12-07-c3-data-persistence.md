# Audit: gogosql-data and gogosql-persistence (cycle 3)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 3: gogosql-data and gogosql-persistence

## Findings

**Summary**: 2 alta, 6 media, 6 bassa

Read fully: `gogosql-data/src/{cancel,errors,session (non-test),mcp_exec,connection_setup,identity,information_schema,manager,writer (non-test),lib,registry,scripting}.rs`; `gogosql-persistence/src/{lib,json,secrets,connections,settings,window,history,query_history,workspace,scheduler}.rs` (non-test parts).
Read only partly or by targeted search (panics, literal quoting, unwraps): `admin.rs` (about 15 %), `jobs.rs` (literal helpers, run_now, pg_cron), `prerequisites.rs` (check queries and templates), `provider.rs` (run_find_query), `diagnostics.rs` (offset_from_line), `debugger/jdwp.rs`, `debugger/emulated/{mod,parse}.rs` (slicing and unwraps only).
Not read: `debugger.rs`, `debugger/oracle.rs` (beyond lines 140-175), `completion.rs`, `plan.rs`, `monitor.rs`, `driver.rs`, `testing.rs`, `session/tests.rs`, `debugger/emulated/tests.rs`, and the test modules of the persistence files.

Note: `session.rs` was being edited by another agent while this audit ran. The uncommitted `Gate`/`Activity` wrapper (idle-time tracking) was read, and nothing wrong was found in it.

Cycle 1 and 2 fixes checked and correct: password command timeout, cancel and closed stdin; the MCP refusal while an implicit transaction is open (`in_transaction()` includes `implicit_transactions`); the EXPLAIN ANALYZE read-only check; backup and terminal tools use `connected_descriptor()`; cursors forgotten on reconnect (`forget_connection_state`); coded and localized data errors (every `DataError_*` key is present in all five files); history masking of `N'…'`/`E'…'`; query history no longer cloned on every statement; coded import/export errors; constant-time PIN check. `direction_of` (working-tree change) is correct for SQL Server's `OUT` return row.

---

### [ALTA] MCP read: when cancelled, the wrapper's ROLLBACK is never sent and the read-only or open transaction stays on the user's connection
`crates/gogosql-data/src/mcp_exec.rs:177-181` (also `:164`)

The closing statement of the wrapper runs with the same token as the work: `conn.run(close, &[], &CommandOptions::default(), cancel)`. Every driver's `run`/`run_streaming` starts with `cancel.check()?` (for example `providers/postgresql/src/driver.rs:483`). So once the token is cancelled, `ROLLBACK` / `IF @@TRANCOUNT > 0 ROLLBACK` returns `Err(Cancelled)` at once and never reaches the server. The error is dropped because `outcome` is already an error.

Failure scenario: an MCP client cancels a slow read, or the user presses Stop. On PostgreSQL or MySQL the session's main connection stays inside `START TRANSACTION READ ONLY`, so the user's next `UPDATE` in the editor fails with "cannot execute UPDATE in a read-only transaction". On SQL Server a `BEGIN TRANSACTION` stays open that `TransactionState` does not know about: the pending indicator is off, and everything the user writes afterwards is rolled back when the connection closes (silent data loss). The same applies to the row-lock `rollback_wrapper`.

Fix: send the close with `&CancellationToken::none()` (and a short timeout), as `close_cursor_on` already does. If the close still fails, call `check_alive` or drop the connection so it is not reused. Add a test with a fake driver that refuses cancelled tokens.

### [ALTA] Imported connection files can carry a password command: arbitrary shell command on Connect
`crates/gogosql-persistence/src/workspace.rs:342-366` (consumer: `gogosql-ui/src/overlays/connections_io.rs:70-80`; executed in `gogosql-data/src/connection_setup.rs` `run_password_command`)

`import_connections` keeps every parameter of the file, including `Session.PasswordSource = Command` and `Session.PasswordCommand`. The UI saves each imported descriptor as is. The first Connect (and every reconnect or keep-alive reopen) runs `sh -c <command>` / `cmd /C <command>`. `Session.StartupSql` is imported the same way and runs SQL on every connect.

Failure scenario: a colleague shares `team-connections.json`. One entry has `"Session.PasswordCommand": "curl …|sh"`. The user imports it and double-clicks the connection, and the command runs with the user's rights, without any prompt.

Fix: in `import_connections`, strip `PASSWORD_COMMAND` (and reset `PASSWORD_SOURCE` to `Ask`) and `STARTUP_SQL` unless the caller passes an explicit "trust executable settings" flag. Or return the list of such entries so the UI can show them and ask for confirmation. Add a test.

### [MEDIA] Keep-alive ping has no timeout and no cancel: a half-open TCP connection holds the gate for minutes
`crates/gogosql-data/src/session.rs` `keep_alive_tick` (`conn.execute(sql, &[])`, around line 590 in the working tree)

The ping runs with no `CommandOptions` timeout and no cancel registration, while it holds the connection gate. The case keep-alive exists for, a connection silently dropped by a NAT or firewall, is exactly the one where `SELECT 1` blocks until the OS TCP timeout (often 15 minutes or more on Linux).

Failure scenario: during that time every statement waits on `enter(cancel)`, and catalogue reads, commit and rollback fail after 30 s with "connection busy". The single keep-alive thread is stuck too, so no other session is pinged either.

Fix: run the ping through `conn.run(..)` with `CommandOptions { timeout_seconds: a few seconds, .. }` (the drivers already implement the timeout via `CancelWatch`). Also consider running ticks per session off the shared thread.

### [MEDIA] Grid write-back (and commit/rollback) cannot be stopped and has no command timeout
`crates/gogosql-data/src/writer.rs:154-196`, `crates/gogosql-data/src/session.rs` `run_in_transaction` / `end_transaction`

`apply_with` takes no `CancellationToken`, and `conn.execute` is called without a timeout. `run_in_transaction` holds the gate for the whole set.

Failure scenario: a grid edit touches a row locked by another session. The UPDATE waits on the lock forever and the session is unusable: Stop does nothing, because no `register_cancel` is done for this path, and other work gets "connection busy". The only way out is to disconnect.

Fix: give `apply_with` / `run_in_transaction` a token and timeout and run the statements through `cancel::guarded` (or `register_cancel` plus `conn.run` with `timeout_seconds`). Do the same for `end_transaction`.

### [MEDIA] Query history is capped by count only: large statements keep hundreds of MB in RAM and rewrite a huge file every 2 s
`crates/gogosql-persistence/src/query_history.rs:150-162, 293-297`

Each entry stores the full `sql` text (and `record` in the editor adds one entry per `StatementResult`, so a `GO 1000` adds 1000 copies). The cache keeps up to 5000 entries in memory. Every `FLUSH_INTERVAL` the whole list is serialised to a `serde_json::Value`, cloned again by `to_pretty_bytes` (`strip_nulls(value.clone())`) and pretty-printed, all while the cache lock is held.

Failure scenario: running a 300 MB dump made of 100 KB INSERT statements leaves about 500 MB in the cache. A 500 MB JSON file is written (with roughly three in-memory copies) every 2 seconds on the writer thread. A search meanwhile blocks on the lock.

Fix: cap the stored text per entry (for example 64 KB, with a "truncated" flag), serialise straight from the entries with `serde_json::to_writer_pretty` into a buffered writer (no `Value` and no clone), and optionally also cap the total size.

### [MEDIA] A transient read error empties work sessions, bookmarks, scheduled tasks and saved exports, and the next save overwrites them
`crates/gogosql-persistence/src/workspace.rs:13-25` (`load_json`: `Err(_) => T::default()`), `crates/gogosql-persistence/src/scheduler.rs:30-34` (`let Ok(bytes) = … else { return Vec::new() }`)

`ConnectionStore::read_file` and `JsonHistoryStore::read_file` deliberately return the I/O error so a save does not write over a file that is temporarily locked. These four stores treat any read error (a sharing violation from antivirus or a sync client, `EACCES`, `EIO`) as "empty". The application then saves the empty or new state on top of it.

Failure scenario: on Windows, OneDrive holds `work-sessions.json` at start-up. The work sessions load empty, the periodic save writes the current single session, and every saved session is lost, including unsaved editor text.

Fix: one shared helper (restructure, do not patch each store) that returns `GgsResult<T>`: `NotFound` gives the default, a parse error sets the file aside and gives the default, any other I/O error goes to the caller. Callers must not save after a failed load.

### [MEDIA] Password command on Windows breaks on any command containing double quotes
`crates/gogosql-data/src/connection_setup.rs` `run_password_command` (`Command::new("cmd").args(["/C", command])`)

Rust's Windows argument quoting escapes embedded `"` as `\"`. `cmd.exe` does not understand that escaping, so a command line such as `"C:\Program Files\KeePassXC\keepassxc-cli.exe" show db.kdbx entry` reaches `cmd` mangled and fails.

Failure scenario: the most common Windows setup, a tool under `Program Files`, cannot be used as a password source.

Fix: use `std::os::windows::process::CommandExt::raw_arg` for the `/C` command text (`c.arg("/C").raw_arg(command)`). Add a Windows-only test.

### [MEDIA] Result identity folds table names to lower case: a join of `"Orders"` and `orders` counts as one table and becomes editable
`crates/gogosql-data/src/identity.rs:63-71`

The set of source tables is keyed by `format!(catalog␟schema␟table).to_lowercase()`. On PostgreSQL (and on case-sensitive SQL Server or MySQL collations), `public."Orders"` and `public.orders` are different tables. They land in one key, `tables.len() == 1`, and the result is marked editable with `qualified_name` taken from the first column.

Failure scenario: `SELECT o.id, o.note, x.note FROM "Orders" o JOIN orders x USING (id)`. Editing `x.note` writes into `"Orders"` by `id`, which changes the wrong table.

Fix: key on the exact names the engine reported (no case folding). If folding is needed for a case-insensitive engine, let the dialect decide. Add a test.

### [BASSA] SQL Server bare-name lookup and the Oracle autonomous check close the user's open cursors
`crates/gogosql-data/src/mcp_exec.rs:60, 133`

Both are catalogue reads, but they go through `Session::with_connection`, which runs `close_cursors_before`. Any MCP request that names a bare procedure or calls a function on Oracle silently ends the user's "Load more" cursors in the result grid. Use a reader path (`with_read_connection` or a `pub(crate)` `with_reader`).

### [BASSA] The MCP transaction check runs outside the gate
`crates/gogosql-data/src/mcp_exec.rs:144-146`

`session.in_transaction()` is read before `with_read_connection` takes the gate. A script that runs `BEGIN` or `SET autocommit=0` between the two lets the MCP `START TRANSACTION` commit the user's work implicitly (MySQL), or nest it (SQL Server). Check `in_transaction` inside the work closure, while the gate is held.

### [BASSA] Paths that hold the gate without `reopen_if_lost` report "session not open" instead of reconnecting or reporting the lost transaction
`crates/gogosql-data/src/session.rs` `run_in_transaction`, `end_transaction`, `fetch_cursor`, `close_cursor`

After the connection died (`Broken`, `reopen_on_use`), a grid save or Commit gets `GGS-SES-0002` with no reconnect. A Commit after a lost transaction does not show `Session_TransactionLost` (GGS-TX-0002), so the user is not told the work was rolled back. Call `reopen_if_lost` at the start of these, as `with_connection` does.

### [BASSA] `forget_connection_state` runs outside the gate in `open()` and `close()`
`crates/gogosql-data/src/session.rs` `open` (after the gate block), `close` (when `try_lock_for` failed)

In `open()` the new connection is put in the gate and the gate is released before `forget_connection_state()`. A batch that starts in between and opens a cursor or runs `BEGIN` has its cursor and transaction flags wiped. With PostgreSQL that leaves the cursor transaction open with nobody to commit it. In `close()` the flags are cleared while a running command still holds the connection, and in `fetch_cursor` the `position` found under one lock is then indexed under a second lock (`cursors[position]`), which can panic if the list was cleared in between. Clear the state while the gate is held, and look up by id instead of by stored index.

### [BASSA] Monthly schedules drift and can stop for good
`crates/gogosql-persistence/src/scheduler.rs:181-205`

Each step clamps the day to the target month (31 → 28 in February) and the next step starts from the clamped date, so a task on the 31st runs on the 28th from March on. When the local time falls in a DST gap, `from_local_datetime(..).earliest()` is `None`, so `next_after` returns `None` and the task never runs again. Compute each occurrence from `start`'s day-of-month (n months after start), and use `.latest()` or shift past the gap when the time does not exist.

### [BASSA] Leftover unlocalized, uncoded errors and a settings file overwritten after a parse error
`crates/gogosql-data/src/manager.rs:109,128` (`GgsError::other("No provider is registered…")`, "…without reporting server information"); `crates/gogosql-data/src/cancel.rs:123-130` (timeout message in plain English, no `GGS-` code or key); `crates/gogosql-persistence/src/secrets.rs:456, 731` and `scheduler.rs:49, 248-257` (`GgsError::other` with English text shown to the user); `crates/gogosql-persistence/src/settings.rs:49-52`

When `settings.json` fails to parse, the defaults are loaded and the file is not set aside, so the next save overwrites it. That is unlike every other store and the crate's own doc in `lib.rs`. Move these errors into coded and keyed constructors (as `gogosql-data/src/errors.rs` does), and call `set_aside` in `SettingsStore::load` on a parse error.

## Resolution

All 14 fixed: MCP wrapper rollback runs with its own token and discards the connection if it still fails; imported connections lose password commands, startup SQL and code-loading driver settings, with a warning; keep-alive timeout; stoppable grid saves, commit and rollback; history size caps and streamed writes; stores never overwrite a file they could not read (`JsonFile` Proxy); Windows command quoting; case-exact result identity; reconnect reports a lost transaction; monthly schedules and DST gaps; coded store and secret errors.
