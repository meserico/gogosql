# Audit: Data: administration, jobs, debugger, cancellation (cycle 10)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 10: gogosql-data (files other than session, mcp_exec, text_search, connection_setup, writer)

## Summary: 0 alta, 5 media, 5 bassa

Read in full (Read tool / full listing): admin.rs 1-3416, jobs.rs 1-1072, information_schema.rs 1-1482,
debugger.rs 1-1140, debugger/oracle.rs 1-1104, cancel.rs, manager.rs, monitor.rs, scripting.rs,
registry.rs, lib.rs (all complete), completion.rs 1-398 (production code), plan.rs 1-254,
diagnostics.rs 1-285, prerequisites.rs 1-265, identity.rs 1-148 (production code).
Partially read (pattern search for panics/slicing plus the hits' context): debugger/jdwp.rs,
debugger/emulated/mod.rs (200-320, 640-655, 740-780, 1300-1335), debugger/emulated/parse.rs,
driver.rs 1-40, provider.rs, errors.rs. NOT read: testing.rs, session/tests.rs,
debugger/emulated/tests.rs (time budget).
Cross-checked: gogosql-ui/src/admin/jobs.rs 185-210, admin/apply_sql.rs 148-290,
gogosql-abstractions/src/tasks.rs 163-171, providers/mysql/src/driver.rs 46-100,
providers/postgresql/src/driver.rs 440-480 and 619-627, providers/sqlite/src/driver.rs 455-485,
providers/sqlserver/src/driver.rs 470-510, providers/oracle/src/source.rs 432-449.

### [MEDIA] Stop runs the driver's interrupt on the UI thread: a network round trip (a whole new connection on MySQL) freezes the window
`crates/gogosql-data/src/cancel.rs` (`CancelWatch::start`, the `guarded` closure),
`crates/gogosql-abstractions/src/tasks.rs:163-171`, `crates/providers/mysql/src/driver.rs:46-61`,
`crates/providers/postgresql/src/driver.rs:619-627`

`CancellationToken::cancel` runs the registered callbacks synchronously on the caller's thread, and
the UI calls it (`gogosql-ui/src/tasks.rs:23,48`, `app.rs:803`, `dashboard.rs:404`). The callback
`CancelWatch` registers calls `interrupt()` directly, under the `running` mutex. MySQL's interrupter
opens a full new connection (`Conn::new`, handshake, TLS, auth) and runs `KILL QUERY`; PostgreSQL's
`cancel_query` opens a TCP (and TLS) connection. Scenario: the server or the VPN stops answering, the
query hangs, the user presses Stop. The UI thread then waits for the connect timeout (tens of seconds
or more) and the window freezes. This breaks the rule "the interface never blocks". Also, the query
thread's `finish` waits on the same mutex for the whole interrupt.
Fix: in `CancelWatch`, one place owns this. The on-cancel closure only sets a flag and hands the
interrupt to a background thread (`std::thread::spawn`). That thread checks `running` before it
calls the interrupt. Add a test where an interrupt sleeps and `cancel()` still returns at once.

### [MEDIA] Part of a composite primary key counts as the key: the grid offers editing, and every edit then fails
`crates/gogosql-data/src/identity.rs:82-85, 115-146`; drivers: `providers/mysql/src/driver.rs:435`,
`providers/sqlite/src/driver.rs:466-477`, `providers/postgresql/src/driver.rs:474`,
`providers/sqlserver/src/driver.rs:503`

`resolve` makes a result `Editable` as soon as any column has `is_key`. MySQL (`PRI_KEY_FLAG`),
SQLite (`column_metadata` pk), PostgreSQL and SQL Server set the flag on every column of a composite
key, whether or not the whole key was selected. Only Oracle checks `key_complete`
(`source.rs:432-449`). Scenario: `SELECT order_id, qty FROM order_lines`, where the PK is
`(order_id, line_no)`. The grid is editable. Editing `qty` writes
`UPDATE … WHERE order_id = 1`, which matches several rows. The writer's "affected 2" check rolls it
back (`writer.rs:795`), so no data is lost, but the user gets an editable grid where no edit can
ever be saved.
Fix: carry the key's size (or a `key_complete` flag) in `ColumnOrigin`. Each driver fills it, the
way Oracle does. `identity::resolve` then returns `NoKey` unless every key column of the table is
present. Add tests in identity.rs.

### [MEDIA] Job statements run one by one, not atomically: renaming a pg_cron job can delete it, and a failed SQL Server Agent create leaves half a job
`crates/gogosql-data/src/jobs.rs:671-677, 519-544`, `crates/gogosql-ui/src/admin/jobs.rs:201-209`

`apply` builds an `ApplySql` without `.atomic(true)`, so each statement autocommits. A pg_cron
rename is `[cron.unschedule(old), cron.schedule(new …)]`. Scenario: the user renames a job and
types a native cron line the server rejects (`cron()` only checks that it is not empty). The
unschedule has already committed, so the job is gone. SQL Server Agent create: if
`sp_add_jobstep` or `sp_add_jobschedule` fails (bad database name), the job stays behind with no
step, and creating it again fails because the name is taken.
Fix: run job statements atomically on engines with transactional DDL/procedures (PostgreSQL;
SQL Server msdb procedures work inside a transaction). Add a `JobFlavour::atomic()` that the dialog
passes to `ApplySql::atomic`. For pg_cron, also schedule the new name before unscheduling the old.

### [MEDIA] Changing an Agent job's schedule only replaces a schedule named "GoGoSql schedule": a job made elsewhere keeps its old schedule and gets a second one
`crates/gogosql-data/src/jobs.rs:639-648, 471-472`

`alter` deletes only the schedule named `AGENT_SCHEDULE`, then adds a new one. The list query shows
`TOP (1)` of any schedule, with no order. Scenario: a job created by hand or by a script with the
schedule "Nightly" is edited in the job editor and set to every 15 minutes. The job now runs on
both schedules, and the explorer may still show "every 1 days".
Fix: on `Set`/`Remove`, detach every schedule of the job (`sp_detach_schedule` /
`sp_delete_jobschedule` for each row of `sysjobschedules`), or only the one the editor loaded. Give
the list query a deterministic `ORDER BY`.

### [MEDIA] The PostgreSQL server log view loads the whole current log file into memory
`crates/gogosql-data/src/admin.rs:1924-1926`

`SELECT pg_read_file(pg_current_logfile())` reads the whole file in one value. A busy server's log
easily grows to hundreds of MB or GB. The server builds that value, sends it, and the app buffers it
in one cell. The result is a large memory spike or an out-of-memory error, against the "stream
instead of buffering, bounded" rule. Other engines cap at 1000 rows. If `pg_current_logfile()` is
NULL (stderr logging), the view shows a NULL instead of a reason.
Fix: read the tail, for example
`pg_read_file(f, greatest(s.size - 1048576, 0), 1048576) FROM pg_stat_file(f) s` with
`f = pg_current_logfile()`, split into lines. Handle NULL with a localized reason.

### [BASSA] SQL Server rename and object lookups use the unquoted `schema.name` text
`crates/gogosql-data/src/admin.rs:1422-1428, 1628-1633, 2059-2062, 2111-2115, 639`

`sp_rename`, `DBCC CHECKTABLE`, `OBJECT_ID(…)` in statistics, dependencies and index relaxing all
take `qualified_text(node)`, i.e. `schema.name` without brackets. A table named `my.table` or
`a]b` then resolves to the wrong object or to none (`sp_rename` fails, and the statistics or
dependency views come back empty). `column_grants_query` already brackets the name
(`admin.rs:500-503`).
Fix: one helper, `bracketed_text(node)` → `[schema].[name]` with `]]` escaping, used by all of these.

### [BASSA] Primary-key columns are matched case-insensitively in the table designer
`crates/gogosql-data/src/information_schema.rs:881`

`key.iter().position(|k| k.eq_ignore_ascii_case(&c.name))`. On PostgreSQL and DuckDB, `"ID"` and
`id` can be two columns, and both are then marked as the key, so the designer generates a wrong PK.
Fix: compare exactly (the names come from the same catalogue).

### [BASSA] pgAgent jobs are addressed by name, which pgAgent does not keep unique
`crates/gogosql-data/src/jobs.rs:663, 742-746, 776-779, 806-809`

`set_enabled`, `run_now`, `drop` and `alter` filter `WHERE jobname = …`. Two pgAgent jobs with the
same name (allowed) are both enabled, run or deleted, and `alter`'s `SELECT … INTO jid` picks one at
random.
Fix: list `jobid` too (an extra column, or a node attribute) and address jobs by id.

### [BASSA] Debugger and keep-alive threads: a failed spawn is ignored
`crates/gogosql-data/src/debugger.rs:623-625, 801-839`, `crates/gogosql-data/src/manager.rs` (`start_keep_alive`)

`let _ = std::thread::Builder::new().spawn(…)`. If the spawn fails (thread limit reached), the
debugger stays in `DebugPhase::Starting` forever. If the target thread fails to spawn, the proxy
waits for an attach that never comes. Fix: on `Err`, set `DebugPhase::Failed` with a coded error.
Cosmetic: `debugger.rs:674-675` repeats the doc comment ("What a session debugs." / "What a
debugging session runs.").

### [BASSA] One OS thread per command that has a timeout
`crates/gogosql-data/src/cancel.rs` (`CancelWatch::start`)

Every command run with `timeout_seconds > 0` spawns a thread that waits for the timeout. Scripts
with thousands of statements create and join thousands of threads. Fix: one shared timer thread
(a deadline heap fed through a channel) owned by the cancel module. This fits the first finding's
background interrupt thread.

## Resolution

All 10 fixed, plus two found while completing the reading: interrupts are sent by a small worker pool and timeouts by one shared timer thread, so Stop never blocks the window; one key-completeness rule for every engine (drivers report the key size); job edits are atomic and Agent schedules are replaced by id; the PostgreSQL log is tailed; SQL Server names are quoted by the dialect; exact-case key matching; pgAgent jobs by id; thread spawn failures reported; the emulated debugger stops between statements; JDWP counts are bounded by the packet.
