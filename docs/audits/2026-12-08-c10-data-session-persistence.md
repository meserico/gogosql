# Audit: Data: session, MCP execution and persistence (cycle 10)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 10: gogosql-data and gogosql-persistence

## Summary: 2 alta, 4 media, 4 bassa

Read in full (every line, Read tool):
- crates/gogosql-data/src/session.rs 1-2383 (chunks 1-420, 420-869, 869-1318, 1318-1877, 1877-2383)
- crates/gogosql-data/src/mcp_exec.rs 1-354, text_search.rs 1-85, connection_setup.rs 1-314, writer.rs 1-520 (production code; tests from 448 on skimmed)
- crates/gogosql-persistence/src: lib.rs, errors.rs, window.rs, settings.rs, json.rs, connections.rs, secrets.rs, workspace.rs, query_history.rs, history.rs, scheduler.rs (all complete)
- Cross-checked: providers/oracle/src/driver.rs 55-120, providers/sqlite/src/lib.rs 120-141, providers/sqlserver/src/driver.rs 190-215, gogosql-sql/src/mcp_guard.rs 315-350, gogosql-ui/src/admin/scheduler.rs 45-150, gogosql-ui/src/workbench/prefs.rs 180-215, gogosql-ui/src/workspace/mcp_tools.rs 670-700.

NOT read (time budget): gogosql-data/src/admin.rs, information_schema.rs, debugger.rs, debugger/{jdwp,oracle}.rs, debugger/emulated/{mod,parse,tests}.rs, jobs.rs, completion.rs, plan.rs, diagnostics.rs, prerequisites.rs, identity.rs, errors.rs, driver.rs, provider.rs, testing.rs, session/tests.rs, cancel.rs, manager.rs, monitor.rs, scripting.rs, registry.rs, lib.rs, writer.rs 520-1010 (tests).

### [ALTA] MCP transaction statements are invisible to the session's transaction state: the user's work can be rolled back silently
`crates/gogosql-data/src/mcp_exec.rs:222-227`, `crates/gogosql-data/src/session.rs:1212-1257, 1727-1729, 513-525`

With the "Transactions" power the guard accepts `BEGIN`/`START TRANSACTION`/`COMMIT`/`ROLLBACK` (`mcp_guard.rs:338`). `mcp_exec::run` sends them through `with_connection_cancellable` straight to the driver; nothing calls `track_transaction` or `sync_transaction_with_server`, so `TransactionState` never learns of them (and only MySQL/SQL Server drivers report `transaction_status`, so PostgreSQL, Oracle, SQLite and DuckDB never resync).
Scenario (PostgreSQL, autocommit): the MCP client runs `BEGIN; UPDATE t SET ...`. The session still thinks no transaction is open. The user then runs `UPDATE orders ...` in the editor: it joins the MCP transaction, no pending indicator shows. Next the MCP client runs a `SELECT`: `in_transaction()` is false, so the read wrapper sends `START TRANSACTION READ ONLY` (PostgreSQL only warns "already in progress") and then `ROLLBACK`, undoing the user's UPDATE without a word. Closing the app has the same effect (`rollback_pending_quietly` sees nothing pending; the server drops it). Also: an MCP write in manual-commit mode bypasses `begin_if_manual`, so it autocommits while the user believes the session is in manual-commit mode.
Fix: one place owns transaction tracking. Give `Session` a method (used by both `execute_once` and `mcp_exec::run`) that runs statements with `begin_if_manual` + `track_transaction` per statement + `sync_transaction_with_server` at the end, and have `mcp_exec::run` use it for non-wrapped work. Add a session test with the fake driver: MCP `BEGIN` then MCP read must be refused with `mcp_transaction_open`.

### [ALTA] Scheduled tasks and saved exports bypass the "never save over an unreadable file" rule
`crates/gogosql-persistence/src/scheduler.rs:21-35, 49-51, 246-248`; callers `crates/gogosql-ui/src/admin/scheduler.rs:56, 73, 96, 114, 143`

`JsonFile` remembers a failed read *per instance* ("each store is opened once and shared", json.rs:11-21). `scheduled_tasks(paths)` and `saved_exports(paths)` build a fresh `JsonListStore`/`JsonFile` on every call, and the UI loads through one instance (`ensure_loaded`, line 143) and saves through another (`save`, line 56; `save_exports`, line 114).
Scenario: at launch an antivirus or sync client holds `scheduled-tasks.json`; `load()` fails, returns an empty list, and the failure is recorded on an instance that is dropped at once. The user adds one task; `save` builds a new `JsonFile` whose `unread` is `None` and writes `[new task]` over the file: every earlier scheduled task (with its run history) is lost. Same for `saved-exports.json`.
Fix: open both stores once (in `Persistence`/the UI `Stores`, like `WorkSessionStore` and `BookmarkStore`) and share the `Arc`; remove the free `scheduled_tasks()`/`saved_exports()` constructors so a per-call instance cannot be made again. Test: a load failure on the shared store makes a later save return `GGS-STORE-0002`.

### [MEDIA] An MCP read switches a read-only SQLite connection's `query_only` off for good
`crates/gogosql-data/src/mcp_exec.rs:126-130`; `crates/providers/sqlite/src/lib.rs:134-140`

A connection tagged read-only gets `PRAGMA query_only = ON` at connect (it protects databases attached later, which the read-only open flag cannot). The MCP read wrapper ends with `PRAGMA query_only = OFF` unconditionally, so after the first MCP read the session's own enforcement is gone: an `ATTACH`ed writable file, or temp objects, can be written for the rest of the session, contrary to the promise of the read-only tag (only the statement classifier remains).
Fix: the close step restores the state found before: `PRAGMA query_only = OFF` only when `!session.descriptor().is_read_only` (or read the pragma before and restore it). Test with the fake driver asserting the close statements for a read-only descriptor.

### [MEDIA] On Oracle the read-only (and rollback) wrapper is committed away by the driver immediately
`crates/gogosql-data/src/mcp_exec.rs:107, 123, 181-182, 269-272`; `crates/providers/oracle/src/driver.rs:73-75`

The Oracle driver autocommits after every non-query statement unless *its own* `in_transaction` flag is set (set only by `begin()`), ignoring `CommandOptions::in_transaction`. The wrapper sends `SET TRANSACTION READ ONLY` (or `READ WRITE`) with `conn.run`, which the driver commits at once, ending that transaction. The MCP statements then run in no read-only transaction, and the final `ROLLBACK` undoes nothing; the same happens on the private export connection from `open_read_only`. The server-side defence advertised in the module doc does not exist on Oracle (the IT suite would not notice because the classifier refuses first).
Fix: open the wrapper with `conn.begin()` semantics the driver understands (e.g. a driver hook "begin read-only" that sets its `in_transaction`), or make the Oracle driver honour `options.in_transaction` for its autocommit; add a live Oracle test that a function doing DML through `PRAGMA`-less code inside a read is refused by the server (ORA-01456).

### [MEDIA] `discard_connection` rolls back the user's pending transaction without telling anyone
`crates/gogosql-data/src/session.rs:612-617, 558-563`; caller `mcp_exec.rs:212-218`

`discard_connection` sets `close_requested` and `reopen_on_use` but not `lost_transaction`. The next `enter_within` calls `rollback_pending_quietly` and `forget_connection_state`, and `reopen_if_lost` reopens silently. The ODBC read path runs even while the user has a transaction pending (no wrapper, so no `in_transaction` refusal); if `set_read_only(false)` then fails, the user's uncommitted work is rolled back and the next statement just runs on a fresh connection, instead of reporting `GGS-TX-0002` as a dead connection does.
Fix: in `discard_connection`, `self.lost_transaction.store(self.transaction.lock().pending(), SeqCst)` (the same rule as `check_alive`); better, share one private "connection lost" helper between the two.

### [MEDIA] Bookmark add/remove lose concurrent updates (UI and MCP share the store)
`crates/gogosql-persistence/src/workspace.rs:121-147`

`add`/`remove` call `load()` (clone, lock released), edit, then `save_all` (lock taken again). The UI and the MCP tools use the same `BookmarkStore` from different threads: two adds at once both start from the same list and the second save drops the first bookmark, on disk and in the cache.
Fix: hold the cache lock across read-modify-write (a private `change(|list| ...)` that loads under the lock, edits, saves via `file.save`, then stores the list and bumps the revision).

### [BASSA] Saving a connection of an uninstalled provider forgets which secrets it has
`crates/gogosql-persistence/src/connections.rs:76, 107, 134-143`

For a provider that is not installed the resolver returns no names, so `StoredConnection::from_descriptor` writes `SecretParameters: []` over the stored list (renaming such a connection is enough). A later `delete` then removes nothing from the keychain: the password stays orphaned there. Fix: when the resolver is empty, keep the stored entry's `secret_parameters` (merge with the old record read under the gate).

### [BASSA] `SecretToolStore::delete` ignores a failed `secret-tool clear`
`crates/gogosql-persistence/src/secrets.rs:434-438`

`run` returns `Ok((false, stderr))` on a non-zero exit; `delete` drops it and returns `Ok(())`. Behind `FallbackSecretStore` a forgotten password can then come back from the old store on the next `get`. Fix: return `secret_store_failed(output)` when the clear did not succeed (exit 0, or 1 with empty stderr meaning "nothing there").

### [BASSA] Concurrent `SettingsStore::save` can leave the file and `current()` disagreeing
`crates/gogosql-persistence/src/settings.rs:75-83`

`current` is replaced before the (separately locked) file write, so two saves can set `current` to B and write A last. Fix: take the `current` write lock for the whole save (or serialise under the `JsonFile` gate and assign `current` after the write).

### [BASSA] MySQL MCP wrappers change the user's session character set permanently
`crates/gogosql-data/src/mcp_exec.rs:106, 119-122`

`SET NAMES utf8mb4` is sent before every wrapped MCP read/lock and never restored; a user who ran `SET NAMES latin1` (or relies on a connection collation) silently gets another character set and collation on their next statement. Fix: read `@@character_set_client`/`@@collation_connection` first and restore them in the close steps, or run the MCP read on a connection whose charset is already pinned at connect time.

## Resolution

All 10 fixed: every MCP statement goes through the session's transaction tracking (manual commit applies, MCP BEGIN/COMMIT/ROLLBACK are followed, an MCP read during an open transaction is refused with GGS-MCP-0001; live tests on five engines); scheduler stores are shared instances so an unreadable file is never saved over; the MCP wrappers restore SQLite query_only and the MySQL character sets; Oracle no longer commits inside a wrapper; a discarded connection reports the lost transaction; store changes are read-modify-write under one lock; secrets kept or reported correctly.
