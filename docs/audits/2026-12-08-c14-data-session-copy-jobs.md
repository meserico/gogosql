# Audit: Data: sessions, database copy and jobs (cycle 14)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 14: data session, MCP execution, cancel, identity, writer, jobs, database copy

Files read completely: `crates/gogosql-data/src/session.rs` (1-2462), `session/tests.rs` (test list and
coverage checked), `mcp_exec.rs` (1-702), `cancel.rs` (1-346), `identity.rs` (1-368), `writer.rs`
(1-1010), `jobs.rs` (1-1223), `crates/gogosql-transfer/src/db_copy.rs` (1-1168), `insertable.rs` (1-131).

## Summary: 1 alta, 4 media, 5 bassa

### [ALTA] Database copy runs its own BEGIN/COMMIT on the target session and ignores the user's pending transaction

`crates/gogosql-transfer/src/db_copy.rs:744-791` (`write_block`), also `run_prepare_statements` (417-438).

Each block is written through `target.with_connection_cancellable(cancel, |c| { c.begin()?; …; c.commit() })`
on the target `Session`, which may be the very session the user's editor uses (the docs say so at
742-743). Nothing checks `target.has_pending_transaction()` / `in_transaction()`, and the session's
`TransactionState` is bypassed. Callers (`gogosql-ui/src/admin/transfer.rs:240`, `tools/cart.rs:421`,
`workspace/mcp_tools/ops.rs:1113`) do not check either.

Failure scenario: the user is in manual-commit mode (or typed `BEGIN`) on a PostgreSQL / MySQL / SQL Server
target and has uncommitted `DELETE`s, then copies a table into that connection.
- MySQL: `START TRANSACTION` implicitly commits the user's pending work; a failed block then rolls back only
  the block, the user's work is already committed while the UI still shows it as pending.
- SQL Server: `BEGIN TRAN` nests; a failing block's `ROLLBACK` rolls back the user's whole transaction
  (data loss of uncommitted work), a successful `COMMIT` only decrements @@TRANCOUNT.
- PostgreSQL: `BEGIN` warns, `COMMIT` commits the user's pending work.
The DDL of Create/Truncate/Recreate also commits implicitly on MySQL/Oracle without the session knowing.

Fix: write each block through `Session::run_in_transaction(cancel, …)` (savepoint inside a pending
transaction, refusal GGS-TX-0001 without savepoints, own transaction otherwise), or refuse the copy up
front when the target is `in_transaction()`; run the prepare DDL only when no transaction is pending.
Add a test with `FakeProvider` in manual-commit mode.

### [MEDIA] Database copy switches FK checks / replication role / IDENTITY_INSERT on the user's shared connection for the whole copy

`crates/gogosql-transfer/src/db_copy.rs:545-611, 793-861`.

`SET FOREIGN_KEY_CHECKS = 0`, `SET session_replication_role = replica` (disables every trigger and FK
on PostgreSQL), `PRAGMA foreign_keys = OFF` and `SET IDENTITY_INSERT … ON` are session-wide and stay in
force for the whole copy, but the gate is released between blocks. Any statement the user runs from the
editor on the same session meanwhile (or an MCP write) runs with constraints and triggers off, silently
inserting orphan rows. Also, if the connection is lost and transparently reopened mid-copy
(`reopen_if_lost`), the new connection has the checks back on and IDENTITY_INSERT off, so later blocks
fail or behave differently from the first ones.

Fix: run the whole copy's writes on a private target connection (`open_private_connection`) when the
toggles or IDENTITY_INSERT are used (they then never leak to the user's session), or hold the gate for
the full copy; make the restore part of that connection's lifetime.

### [MEDIA] Keep-alive pings and catalogue reads kill open native cursors ("Load more" silently re-runs)

`crates/gogosql-data/src/session.rs:660-717` (`keep_alive_tick`), `743-776` (`with_reader*`),
`803-824` (`with_read_connection`); driver side `providers/mysql/src/driver.rs:80-89, 571`.

The session keeps native cursors (MySQL, SQLite, DuckDB, Oracle, ODBC) open between "Load more" calls,
and documents that reads "leave open cursors alone". But the MySQL driver ends the cursor (with a
`KILL QUERY` when stoppable) on any other command on the connection. The keep-alive ping
(`execute_with(ping_sql)`) and every explorer/completion catalogue read via `with_reader`, plus MCP reads
via `with_read_connection` (which only closes cursors when `cursor_transaction` is set), therefore
destroy the cursor while `self.cursors` still lists it. Scenario: MySQL connection with keep-alive 30 s,
the user reads the first 1000 rows, waits a minute, presses "Load more": `fetch_row_cursor` returns
`None`, the cursor is closed and the statement is re-run from scratch (cost, and a different snapshot).
Same after expanding a node in the explorer.

Fix: `keep_alive_tick` skips the ping while `!self.cursors.lock().is_empty()` (the connection is in use);
for reads, ask the driver whether it can interleave a command with an open row cursor (a
`DriverConnection` capability) and close the session's cursor entries (`close_all_cursors`) when it
cannot, so the state stays truthful. Add a session test with a fake driver that drops its cursor on
`execute`.

### [MEDIA] pg_cron: creating or renaming onto an existing job name silently replaces that other job

`crates/gogosql-data/src/jobs.rs:616-631` (create), `728-736` (rename = create + drop).

`cron.schedule(job_name, schedule, command)` in pg_cron 1.3+ updates the existing job with that name
instead of failing. The job editor (`gogosql-ui/src/admin/jobs.rs:194-195`) does no existence check.
Scenario: jobs `nightly` and `cleanup` exist; the user renames `cleanup` to `nightly`: the alter schedules
`nightly` (overwriting the real `nightly`'s schedule and command) and then unschedules `cleanup`. One job
is lost and the other's definition is overwritten, with no error. Creating a "new" job named like an
existing one overwrites it too.

Fix: in the pg_cron create/rename statements guard against an existing name (e.g. a `DO` block or a
`SELECT … WHERE NOT EXISTS (SELECT 1 FROM cron.job WHERE jobname = …)` that raises
`Jobs_NameTaken`), or have the editor refuse a name already in the listed jobs; add a test.

### [MEDIA] Grid write on SQL Server with IMPLICIT_TRANSACTIONS ON and nothing pending fails on SAVE TRANSACTION

`crates/gogosql-data/src/session.rs:1902-1906` (`run_in_transaction_held`).

`tx.in_transaction()` is true as soon as `implicit_transactions` is set, even when no transaction is
active on the server (@@TRANCOUNT = 0, e.g. right after a COMMIT). The write then goes the savepoint path:
`conn.savepoint("ggs_write")`. On SQL Server `SAVE TRANSACTION` does not start an implicit transaction
and fails with error 628 ("Cannot issue SAVE TRANSACTION when there is no active transaction"); the grid
save fails although nothing is pending. (MySQL `autocommit=0` is fine: a transaction is always implicitly
active there.)

Fix: use the savepoint path only when `tx.pending()` (a transaction is known to be open); in implicit mode
with nothing pending, run the work after a `conn.begin()` (or just run it: the engine opens the implicit
transaction) and mark `implicit_open`, leaving the commit to the user. Cover it with a fake-driver test.

### [BASSA] Database copy into an Oracle table with a GENERATED ALWAYS identity always fails

`crates/gogosql-transfer/src/db_copy.rs:709-730`, `insertable.rs:37-52`.

Only PostgreSQL is probed for "always" identities; `insertable_columns` (the script path) drops such a
column on Oracle, but `copy_rows` (Append/Truncate into an existing Oracle table) still writes explicit
values and every block fails with ORA-32795. Fix: probe `all_tab_identity_columns`
(`generation_type = 'ALWAYS'`) on Oracle and leave those columns out (as `insertable_columns` does), with a
note in the transfer feature document.

### [BASSA] Concurrency check deduplicates base column names case-insensitively

`crates/gogosql-data/src/writer.rs:392-408`.

`seen` lower-cases base names, while `identity.rs` deliberately compares names exactly (case-sensitive
engines). On PostgreSQL a table with columns `"Name"` and `name` gets only one of them compared, so a
concurrent change to the other goes undetected. Fix: compare exactly (`base == other`), as `identity.rs`
does.

### [BASSA] `track_transaction` tokenizes the whole statement for its first four words

`crates/gogosql-data/src/session.rs:1264-1276`.

After every successful statement the full text is tokenized into a `Vec` and then `.take(4)`; for a
multi-megabyte INSERT script this doubles the tokenizing cost per statement (rule 4). Fix: tokenize
lazily / only a bounded prefix (e.g. the first 256 bytes at a char boundary, which always holds the first
four words of any transaction-control statement), or reuse the classifier's leading-keyword helper.

### [BASSA] Keep-alive runs every session sequentially; one slow reconnect stalls the others

`crates/gogosql-data/src/manager.rs:137-153`, `session.rs:701-715`.

A dead connection's reconnect (`self.open`) runs on the single keep-alive thread and can take the full
connect / tunnel timeout; meanwhile no other session is pinged, so their idle connections can be dropped by
firewalls. Fix: run the reconnect on the shared background pool (or one short-lived thread per reconnect),
keeping only the cheap ping in the loop.

### [BASSA] Risky session paths have no tests

`crates/gogosql-data/src/session/tests.rs`.

No test covers: `commit_every` (`commit_batch_part`, 1028-1031, 1802-1814), the "reconnect and run again"
policy in `execute` (889-925: held errors, no repeat after a success, no repeat after a lost transaction),
`keep_alive_tick` (ping failure, reconnect, lost transaction), and the `fetch_cursor` error path that
closes the cursor and breaks a dead session (1631-1641). Add fake-driver tests for each.

## Checked and found correct

- Cycle 10-13 fixes: wrapper close with its own token and bounded timeout, `discard_connection` reporting
  the lost transaction once, MySQL charset and SQLite `query_only` restore, Oracle wrapped/quoted routine
  check, single-flight `open` with close-wins, cursors forgotten under the gate, savepoint failure
  surfaced to the user, composite-key completeness in `identity.rs`, pgAgent by id, Agent changes in one
  transaction, Oracle rename copy-then-drop.
- `cancel.rs`: no interrupt can outlive `finish` (the `running` lock), timer heap bounded, fallback
  without threads correct.

## Resolution

All 10 fixed: database copies write through a private side connection, so their transactions, constraint switches and IDENTITY_INSERT never touch the user's connection (refused with GGS-SES-0009 where only the user's connection exists and a transaction is open); one rule closes cursors a read would end, and keep-alive skips connections with open cursors; pg_cron names are unique on create and rename (coded GGS-PG-0003 from a HINT marker); savepoints only when a transaction is pending; Oracle ALWAYS identities left out of copies; exact-case concurrency checks; background reconnects; the missing session tests.
