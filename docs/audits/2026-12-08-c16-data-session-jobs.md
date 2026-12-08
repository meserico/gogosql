# Audit: Data: sessions, jobs and MCP execution (cycle 16)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 16: gogosql-data (session, MCP execution)

## Summary: 1 alta, 3 media, 4 bassa

Coverage: every file of the area read completely (session.rs 1-2688, mcp_exec.rs 1-702,
jobs.rs 1-916, admin.rs 1-3026, errors.rs, provider.rs, driver.rs); test modules skipped
(session/tests.rs, jobs.rs and admin.rs `mod tests`), as agreed.

### [MEDIA] An atomic script whose LAST statement fails is not rolled back
`crates/gogosql-data/src/session.rs:1152` (with `run_statements` 1189-1223)

`run_batch` decides to roll back with `failed = stopped_early || outcome.is_err()`. When the
failing statement is the last one, `run_statements` does not return early: it clears
`stopped_early` and returns `Ok(true)`. So `failed` is `false`, the `rollback_on_error` rollback is
skipped and `script_finished(false)` is reported. The atomic rebuild script ends with `COMMIT;`
when the foreign-key switch is not needed (`ddl.rs` ~1829: `PRAGMA foreign_keys = ON` only when
`switch_foreign_keys`), and DuckDB rebuilds always end with `COMMIT`.

Scenario: SQLite table with foreign keys off (or a DuckDB table), the table designer applies a
rebuild; COMMIT fails with SQLITE_BUSY because another connection (an export on a private
connection, another process) holds a read lock. SQLite keeps the transaction open after a busy
COMMIT; the session skips the rollback, so the half-applied rebuild (temporary table, copied
rows, dropped original) stays inside an open transaction on the user's connection, against the
"all-or-nothing" promise, and the user's next statements run inside it.
`rebuild_rollback.rs` only covers failures before the last statement.

Fix: `let failed = stopped_early || !matches!(outcome, Ok(false));` (and pass the same value to
`script_finished`); add a test where the last statement of a `rollback_on_error` request fails.

### [MEDIA] Dialect is followed only by `execute`: MCP and other gate users leave it stale
`crates/gogosql-data/src/mcp_exec.rs:273-290`, `session.rs:1390-1406` (`run_tracked`),
`session.rs:824-924` (`with_connection*`, `with_read_connection`), `run_in_transaction`

Cycle 15 made `follow_dialect` run after every editor statement and after cursors, but the rule
lives only in `execute_once`/`run_statements`/cursor closing. `run_tracked` (MCP writes and
transaction control) and the `with_*` helpers never call it, neither for the typed check
(`statement_changes_dialect`) nor for MySQL's reported change. An MCP client allowed session
`SET`s that runs `SET SESSION sql_mode = CONCAT(@@sql_mode, ',NO_BACKSLASH_ESCAPES')` (or
`SET time_zone`, or a CALL to a procedure that does) leaves `session.dialect()` with backslash
escaping on. Until the user next runs something in the editor (whose `close_all_cursors` picks up
the pending report), grid writes and imports (`run_in_transaction`, which build literals from
`session.dialect()`) double every backslash: values containing `\` are written wrong (data
corruption); zoned timestamps are rendered with the old zone.

Fix (one owner, CLAUDE.md rule 5): move the follow step into the gate itself, e.g. a
`Session::finish_on(conn, sql: Option<&str>)` called by `run_tracked` per statement and by every
`with_*`/`run_in_transaction` exit (or in `Gate`'s release path with the session's provider),
so any path that ran SQL on the connection refreshes the dialect. Add a test with the
`testing.rs` fake reporting a change through `run_tracked`/`with_connection`.

### [BASSA] Keep-alive reconnect can reopen a session the user just disconnected
`crates/gogosql-data/src/session.rs:796-810` with `close` at 563 and `open` at 470

`reconnect_in_background` reads `session.lifetime` inside the spawned thread. `close()` replaces
the lifetime token with a fresh one (`mem::take(...).cancel()`). If the user disconnects between
`keep_alive_tick` deciding to reconnect and the thread reading the token, the thread gets the new,
uncancelled token; `open()` sees state `Disconnected` (not `Open`) and connects, so the session
the user closed comes back as `Open` (and `take_reconnected` reports a reconnect).

Fix: clone the lifetime token in `keep_alive_tick` before spawning and move it into the thread;
in the thread, only open if the state is still `Broken` (check under the `opening` flight lock,
e.g. an `open_if(SessionState::Broken)` variant).

### [ALTA] Saving a SQL Server Agent job rolls back the user's pending transaction (and leaves XACT_ABORT on)
`crates/gogosql-data/src/jobs.rs:247-256` (`agent_transaction`), used by `create`/`alter` (632, 743);
run through `ApplySql` non-atomically (`JobFlavour::atomic` is false for Agent) via `Session::execute`

The Agent batch is `SET XACT_ABORT ON; BEGIN TRY BEGIN TRANSACTION; ...; COMMIT TRANSACTION; END TRY
BEGIN CATCH IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION; THROW; END CATCH`. It runs on the user's
connection with no check of the session's transaction state (`execute` refuses only
`rollback_on_error` requests, GGS-SES-0010). With the user's own transaction open (manual-commit
mode, or a `BEGIN TRAN` in the editor), the batch's BEGIN nests (@@TRANCOUNT 2). When any step
fails (a database name that does not exist, a schedule the Agent refuses, a name already taken),
the CATCH runs `ROLLBACK TRANSACTION`. In T-SQL that rolls back to the outermost BEGIN, so the
user's uncommitted work is lost too, and nothing reports it. Even when the save succeeds,
`SET XACT_ABORT ON` stays on for the rest of the session. Every later batch the user runs then
aborts and rolls back the whole transaction on any runtime error, which changes how their
scripts behave and is not shown anywhere.

Fix: refuse the Agent save while `session.in_transaction()` (reuse GGS-SES-0010 or a new code),
for example by marking these statements as needing their own transaction the way
`rollback_on_error` does. Or wrap them with `SAVE TRANSACTION`/`ROLLBACK TRANSACTION savepoint`
when @@TRANCOUNT > 0. Put XACT_ABORT back afterwards: read `@@OPTIONS & 16384` first, then add a
matching `SET XACT_ABORT OFF` in both paths. Add a test with a pending transaction.

### [MEDIA] Explain analyze bypasses manual-commit mode: the analysed write commits at once
`crates/gogosql-data/src/session.rs:2490-2521` (`explain_with`), `crates/gogosql-data/src/plan.rs`

Explain analyze really runs the statement. `docs/features/execution-plans.md` says it "meets the
connection's safety rules as running it does". But it goes through `with_connection_cancellable`
straight to the plan reader: it never calls `begin_if_manual` or `track_transaction`, and no
reader wraps the analysed statement in a transaction. Scenario (PostgreSQL, MySQL, SQL Server,
Oracle): the user switches to manual commit so nothing commits until they say so, then runs
Explain analyze on `DELETE FROM orders WHERE ...`. With nothing pending, the DELETE runs in
autocommit and is committed at once. The pending indicator stays off and Rollback does nothing,
so the user cannot undo it.

Fix: run the analysed statements through the same transaction rule as `execute`: call
`begin_if_manual` for the statement (DataModification or CALL), then `track_transaction` and
`sync_transaction_with_server`, all owned by one session helper. Document the behaviour and add a
test in session/tests.rs with the fake plan reader.

### [BASSA] "Commented-out" SQL is only commented on its first line
`crates/gogosql-data/src/admin.rs` `ddl_with_commented_drop` (~2985), `alter_script_template`
(1220-1335)

Both build `-- {statement}` from text that contains quoted object names. A quoted identifier may
contain a line break, for example a table named `x` + newline + `DROP TABLE important; --`. The
text after the break then starts a new, live line. In "Script as -> CREATE with DROP" (the
properties DDL tab, the explorer menu) and "Script as -> ALTER", running the script then runs SQL
the user believed was commented out. The SQL Server `sp_rename` lines of the template also put
`schema.name` inside a literal without doubling quotes (`qualified_text_of`). A name like O'Brien
gives a broken line, harmless only while it stays commented.

Fix: one helper `comment_out(text)` that prefixes every line with `-- `, used by both functions.
Escape `qualified_text_of` with `standard_literal`. Add a test with a name containing a newline.

### [BASSA] Column-grant reads close the user's open cursors
`crates/gogosql-data/src/admin.rs:79-98` (`ColumnGrant::read`)

A pure catalogue query, it runs through `with_connection_cancellable`, whose rule is "raw access
may write: open cursors close first". Opening the grant wizard therefore closes the cursor behind
a result's "Load more". The next "Load more" re-runs the statement (on PostgreSQL this also
commits the cursor transaction). Fix: use `with_reader_cancellable`, as the other catalogue reads
do.

### [BASSA] Misplaced doc comment on `DatabaseProvider`
`crates/gogosql-data/src/provider.rs:29-35`

The doc comment of `connect` ("Opens a new driver connection. The descriptor's `Password`
parameter ... already been filled") is glued above `database_is_per_connection`, so `connect` has
no documentation and the other method carries two unrelated paragraphs. Fix: move the two lines
to `connect` (line 48).

## Resolution

All 8 fixed: one rule refuses work that needs its own transaction while the user's is open (GGS-SES-0010), used by atomic scripts and SQL Server Agent job saves, which also restore XACT_ABORT; an atomic script whose last statement fails is rolled back; the connection gate refreshes the dialect on release, so MCP and raw use follow SET too; Explain analyze runs inside the user's transaction in manual-commit mode; keep-alive reconnects respect a close; one helper comments out every line of generated SQL; a catalogue read keeps the user's cursors; a misplaced doc comment moved.
