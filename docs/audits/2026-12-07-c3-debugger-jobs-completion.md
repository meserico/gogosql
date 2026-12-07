# Audit: Debugger, jobs, completion, admin (cycle 3)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 3: gogosql-data (debugger, completion, plan, monitor, driver, testing, admin, jobs, prerequisites, provider, diagnostics)

## Findings

**Summary**: 1 alta, 8 media, 13 bassa

Files read in full: `debugger.rs`, `debugger/oracle.rs`, `debugger/jdwp.rs`, `debugger/emulated/mod.rs`, `debugger/emulated/parse.rs`, `completion.rs`, `plan.rs`, `monitor.rs`, `driver.rs`, `testing.rs`, `admin.rs`, `jobs.rs`, `prerequisites.rs`, `provider.rs`, `diagnostics.rs`. I also read the DuckDB timeout path (`providers/duckdb/src/driver.rs` `guarded`) and `gogosql-data/src/cancel.rs` plus its diff.
The cycle 1 JDWP fixes (short reply, `take()`-bounded packet body) are present and correct. The cycle 1 MySQL-literal fixes in `admin.rs` (`engine_literal`, dialect `escape_literal`) are in place.

---

### [ALTA] A JDWP event count from the wire sets an allocation size: one packet aborts the whole app
`crates/gogosql-data/src/debugger/jdwp.rs:289-290` (`parse_events`)

`let n = r.count()?; let mut events = Vec::with_capacity(n);` takes `n` straight from the composite-event packet (up to `i32::MAX`). `Event` is about 48 bytes, so a count of `0x7FFFFFFF` asks for about 100 GB. A failed allocation calls `handle_alloc_error`, which **aborts the process** (not a panic, so no thread isolation). The cycle 1 fix bounded `read_packet`, but this second allocation driven by the wire was missed. The other list readers (`methods`, `fields`, `frames` and so on) collect through `GgsResult`, whose size hint is 0, so they are safe.
Scenario: during an Oracle debug session, any peer that reaches the listening port (see the next finding), or a corrupt stream, sends a 16-byte composite event with count `7FFFFFFF`. The whole GoGoSql window disappears and unsaved editors are lost.
Fix: `Vec::with_capacity(n.min(r.remaining() / MIN_EVENT_LEN))`, or simply `Vec::new()`. Add a test with a huge count and a short body.

### [MEDIA] The Oracle debugger listens on every interface and accepts the first peer without checking it
`crates/gogosql-data/src/debugger/oracle.rs:289` (`TcpListener::bind(("0.0.0.0", port))`), `:600-601` (`accept`)

For up to 120 s the client accepts the first TCP connection from any host and speaks JDWP to it. It never checks that the peer is the database server. A host on the LAN (or anything that can reach a fixed `GOGOSQL_DEBUG_CALLBACK_PORT`) can take over the session: feed fake stops and sources, starve the real attach, or deliver the abort/panic payloads in the ALTA finding above and the IdSizes finding below.
Fix: after `accept`, compare the peer IP with the server's resolved address(es) (or the `CALLBACK_HOST` network) and drop strangers while waiting on. Also bind to the local interface the server routes to (or `0.0.0.0` only when the env var asks for it). Document the open port (see the docs finding).

### [MEDIA] JDWP `IDSizes` above 8 panic the debugger worker
`crates/gogosql-data/src/debugger/jdwp.rs:151-153` (`Out::id`: `v.to_be_bytes()[8 - size..]`), sizes read unchecked at `:404-411`

The id sizes come from the peer. A size of 9 or more underflows `8 - size` (debug build: overflow panic; release build: wraps, then the slice index panics). The `routine-debugger` thread dies. `DebugSnapshot.phase` stays `Starting`/`Running` forever and the tab never finishes. `In::id` silently overflows the `u64` fold for the same input.
Fix: in `Client::open`, reject any size of 0 or above 8 with a `GgsError`. Add a test.

### [MEDIA] Job editing: renaming an Oracle job drops its schedule and disables it, and "No schedule" on an existing job is ignored
`crates/gogosql-data/src/jobs.rs:634-637`, together with `crates/gogosql-ui/src/admin/jobs.rs:130-131`

1. The editor maps both `ScheduleMode::Keep` and `ScheduleMode::None` to `schedule: None`. `alter` documents `None` as "keep the schedule". So choosing **No schedule** while editing a job leaves its schedule in place, for every flavour. The two intents cannot be told apart.
2. `OracleScheduler if renamed` runs `drop(old)` and then `create(spec)`. With the default **Keep**, `create` gets `schedule: None`, writes `repeat_interval => NULL` and `enabled => FALSE` (`:516`). Renaming a nightly job turns it into a disabled job with no schedule, without any warning. pg_cron refuses the same case with `Jobs_RenameNeedsSchedule`; Oracle does not.
3. The drop-then-create pair is not atomic. If the create fails (a body that does not compile, an ORA- on the new name), the job is already gone.
Fix: give `JobSpec.schedule` three states (Keep / Remove / Set). For an Oracle rename use `DBMS_SCHEDULER.COPY_JOB(old, new)`, then `DROP_JOB(old)`, then `SET_ATTRIBUTE` for the changed fields, all in one PL/SQL block so a failure leaves the old job. Add tests for both paths.

### [MEDIA] The emulated debugger silently cuts cursors at 100 000 rows
`crates/gogosql-data/src/debugger/emulated/mod.rs:713-718` (`max_rows: 100_000`), `:887-900` (`Op::Open`)

`OPEN` reads the cursor whole through `exec`, which uses `options()` with `max_rows: 100_000`. The `truncated` flag of the `DriverResult::Rows` is ignored. On a larger result the FETCH loop sees NOT FOUND after 100 000 rows and the routine's run ends "normally". The run did different work than the real routine: wrong totals, and for routines that write, a partial update committed on the server.
Fix: on `truncated == true`, fail the step with a clear (localized) error. Better, keep a native row cursor (`open_row_cursor`/`fetch_row_cursor`) and fetch in batches. Test with a fake that returns `truncated`.

### [MEDIA] SQLite restore breaks on any path with an apostrophe
`crates/gogosql-data/src/admin.rs:2466-2470`

The command is `sqlite3 <db> ".restore 'path'"`, quoted with `standard_literal`, which doubles `'`. The sqlite3 shell's dot-command argument parser has no doubled-quote escape: a single-quoted argument ends at the next `'`. A path such as `/home/o'brien/backup.db` becomes `.restore '/home/o''brien/backup.db'`, which parses as two arguments: database `/home/o`, file `brien/backup.db`. The restore fails, or targets the wrong schema name. Windows profiles such as `C:\Users\D'Angelo\…` are common.
Fix: use single quotes only when the path has no `'`. Otherwise use double quotes, where the shell takes C escapes, so escape `\` and `"` there; on Windows prefer forward slashes. Add a test.

### [MEDIA] Completion clones up to 20 000 catalogue nodes on every keystroke
`crates/gogosql-data/src/completion.rs:167-178`, `:83`, `:128`

`objects()` returns `nodes.clone()` from the cache: a `Vec<MetadataNode>` of up to `MAX_OBJECTS = 20_000` nodes, each with strings and an attributes map. That happens on every `complete()` call, and again in `columns_of` on every column-cache miss (and per column reference in `unknown_names`). On a large catalogue each keystroke does tens of thousands of allocations. CLAUDE.md rule 4 (borrow instead of clone).
Fix: keep `Arc<[MetadataNode]>` (or `Arc<Vec<_>>`) in `CompletionCache` and hand out the `Arc`. Build `CompletionItem`s from references, and keep a lowercase-name index for the `find`/`filter` lookups.

### [MEDIA] Why `the_timeout_interrupts_a_long_query` fails (DuckDB, and SQLite too)
Cause: `crates/gogosql-data/src/cancel.rs:123-125` (working-tree change) together with `crates/gogosql-data/src/errors.rs:193-202`; failing assertions at `crates/providers/duckdb/src/tests.rs:747-751` and `crates/providers/sqlite/src/tests.rs:1164-1168`

The DuckDB timeout path works: `driver.rs:831-839` wraps every engine call in `gogosql_data::cancel::guarded`. The watch thread fires `InterruptHandle::interrupt()` after 1 s, the query errors, and `CancelWatch::conclude` maps that error to `timeout_error(seconds)` because `timed_out` is set. The uncommitted change in `cancel.rs` turned `timeout_error` from `GgsError::Database { message: "The command did not finish within 1 seconds…", sql_state: 57014, … }` into `crate::errors::command_timed_out(seconds)`, which returns **`GgsError::Detailed`** (code `GGS-SES-0007`, the text only in `technical`). The provider tests still match `Err(GgsError::Database { message, .. })`, so they reach `other => panic!("expected a timeout, got {other:?}")`. `cancel.rs`'s own unit test was updated; the provider tests were not.
- `providers/sqlite/src/tests.rs:1150-1170` (`the_timeout_interrupts_a_long_query`) fails for the same reason.
- `providers/duckdb/src/tests.rs:1557` (`the_command_timeout_bounds_opening_a_cursor`) still passes: it searches `format!("{error:?}")`, which holds the technical text "1 seconds".
- MySQL, PostgreSQL and SQL Server also return `timeout_error`. Any live test (`gogosql-it`) or UI code that matches `GgsError::Database` with `sql_state == "57014"` for a timeout would also miss it; grep found none in `gogosql-it`, but check `scripts/it_areas.py`-covered tests when they run.
Fix: change the two provider tests to match `GgsError::Detailed(d)` with `d.code == Some("GGS-SES-0007")` and `d.sql_state == Some("57014")`. That is the shape the rest of the code now expects.

### [MEDIA] Debugger errors reach the user as unlocalized English text without an error code
`crates/gogosql-data/src/debugger.rs:189, 217, 342, 358`; `debugger/oracle.rs:290, 343, 508, 604-608, 766`; `debugger/emulated/mod.rs:909, 922, 934, 1046, 1052, 1172, 1191, 1273, 1413`; `debugger/jdwp.rs:196, 356, 368, 394, 434`

All of these are `GgsError::other("…")` strings such as "the debugged session ended", "line {n} has no statement", "the session did not attach to …" and "the routine's source cannot be read". `Worker::fail` stores them verbatim in `DebugPhase::Failed(String)` and `notice`, and the UI shows them as they are. An Italian user sees English. CLAUDE.md requires every visible string to be localized and every error to carry a `GGS-xxx-nnnn` code plus a localization key. (`notice = Some("Debugger_DepositRefused")` stores a key in the same field that holds raw text, which mixes the two.)
Fix: add `errors::debugger_*` constructors (`GgsError::Detailed` with code and key, the args for line, host and port), and make `notice`/`Failed` carry an `ErrorDetail`. Add the keys to all five language files.

### [BASSA] PostgreSQL debugger readiness fails with a raw permission error for non-superusers
`crates/gogosql-data/src/debugger.rs:179-182`

`current_setting('shared_preload_libraries', true)` raises "permission denied to examine" for logins without `pg_read_all_settings`. The `missing_ok` flag does not cover `GUC_SUPERUSER_ONLY`, as `prerequisites.rs:103-104` itself notes. The user gets a generic failure instead of `Debugger_NotPreloaded` or a "needs privileges" reason.
Fix: read the value through `pg_settings` (empty when hidden) and, when hidden, test for the plugin another way (for example `pg_available_extensions` plus a `pldbg_*` call caught on error). Or catch the error and map it to a readiness reason.

### [BASSA] `with_create_prefix` misses a CREATE preceded by a comment or spread over more than 24 characters
`crates/gogosql-data/src/admin.rs:1095-1116`

The prefix is recognised only within the first 24 characters, and only when the text opens with `CREATE`. A SQL Server trigger whose stored definition starts with a comment header (common for `sys.sql_modules` text) is returned unchanged. The save then runs a plain `CREATE TRIGGER` and fails with "already exists". `CREATE\n    OR\n        ALTER TRIGGER` (more than 24 characters) is read as plain `CREATE` and becomes `CREATE OR ALTER OR ALTER`.
Fix: skip leading comments and whitespace with the dialect's tokenizer, then match the keywords on tokens, not on a fixed character window.

### [BASSA] Guarded Oracle trigger text above about 32 KB overflows PL/SQL VARCHAR2 concatenation
`crates/gogosql-data/src/admin.rs:966-998`, used at `:1048`

`oracle_text_expression` joins 8000-byte `q'[…]'` chunks with `||`. The result is VARCHAR2, limited to 32767 bytes in PL/SQL, so a large trigger body fails with ORA-06502 before the CREATE runs.
Fix: build a CLOB (`DECLARE v CLOB; … DBMS_LOB.APPEND`, or `TO_CLOB(q'..') || …`) and `EXECUTE IMMEDIATE` the CLOB.

### [BASSA] The default backup path uses the database name as a file name without sanitising it
`crates/gogosql-data/src/admin.rs:2840-2852`

`folder.join(format!("{base}-{stamp}…"))`, with `base` taken from the server. PostgreSQL and SQL Server database names may contain `/`, `\`, `:` or `..`, which turns the default path into a sub-folder, a different folder, or an invalid name on Windows.
Fix: replace path separators and reserved characters (`<>:"/\|?*`, control characters) in `base`.

### [BASSA] Native tool arguments: a database name can be read as an option or a connection string
`crates/gogosql-data/src/admin.rs:2378`, `:2421`, `:2431`, `:2441`, `:2490`, `:2494`

`mysqldump … --databases <db>`, `mysql <db>` and `mysql_base(...).arg(db)` pass the name as a bare argument: a name starting with `-` is taken as an option. `psql --dbname=<db>` treats a value containing `=` (or starting with `postgresql://`) as a full conninfo string, so the host and user given before are silently overridden.
Fix: pass `--database=<db>` (MySQL tools) or put `--` before positional names. For psql use `--dbname=dbname=<quoted db>` (conninfo quoting), or refuse names containing `=`.

### [BASSA] The table engine and collation values go into the SQL unchecked
`crates/gogosql-data/src/admin.rs:687-694`, `:1636-1645`

`ALTER TABLE t ENGINE = {value}` and `… COLLATE {value}` insert the designer's text as it is. Text with a space or `;` produces broken or extra SQL. The preview shows it, so the impact is limited.
Fix: accept only `[A-Za-z0-9_]+` (as `set_variable` does for names), or validate against the server's `ENGINES`/`COLLATIONS` lists.

### [BASSA] A pgAgent job name or description can close the `$gogosql_job$` dollar quote
`crates/gogosql-data/src/jobs.rs:431-433` (`check`)

Only the body is checked for `PG_DO`. The name and the description are also placed inside the `DO $gogosql_job$ … $gogosql_job$` block (`:481-487`, `:582-588`). One containing `$gogosql_job$` ends the block early and the rest runs as top-level SQL.
Fix: check `name` and `description` too (or choose a tag not present in any of the three).

### [BASSA] The emulated MySQL literal always doubles backslashes
`crates/gogosql-data/src/debugger/emulated/mod.rs:622-624`

`sql_literal(&raw.replace('\\', "\\\\"))` is correct only without `NO_BACKSLASH_ESCAPES`. Under that sql_mode, a deposited or fetched value `a\b` becomes `a\\b` in the session variable. `admin.rs` already solved this with the hex form (`engine_literal`).
Fix: reuse the hex-string rule (`_utf8mb4 X'…'`) for text with a backslash. Move it to one shared helper, per rule 5.

### [BASSA] Misplaced doc comment in `DatabaseProvider`
`crates/gogosql-data/src/provider.rs:71-75`

The doc lines for `exception_translators` ("The engine's own links of the error-translation chain (Chain of Responsibility) …") now sit above `admin()`. `admin()` therefore documents the wrong thing, and `exception_translators` (`:86`) has no doc. The GoF pattern name the project requires is attached to the wrong method.
Fix: move the three lines down to `exception_translators`.

### [BASSA] Feature document: missing Oracle debugger network details and emulated-debugger caveats
`docs/features/object-explorer.md:158-181`

The document says nothing about the following, which the code does:
- `GOGOSQL_DEBUG_CALLBACK_HOST` / `GOGOSQL_DEBUG_CALLBACK_PORT` (`oracle.rs:27-29`);
- the client opening a listening port (any free port, all interfaces) that the server must reach, with a 120 s attach timeout;
- the emulated debugger really executing the routine's statements (the data changes are real, Stop leaves them half done) and reading each cursor whole (capped, see the MEDIA finding above).

Rule 8.
Fix: document them in the Engines/Notes bullets.

### [BASSA] The JDWP event queue has no bound
`crates/gogosql-data/src/debugger/jdwp.rs:441-443`

While a command waits for its reply, every non-reply packet is pushed onto `self.events` without any cap. A peer that floods events before replying makes memory grow without limit.
Fix: cap the queue (for example 1024 packets or a byte budget) and fail the session beyond it.

### [BASSA] Changing a SQL Server Agent job ignores the database
`crates/gogosql-data/src/jobs.rs:570` (`let _ = database;`)

`alter` takes `database` but never updates the step's `@database_name`, so a job created in another database keeps running there. The parameter is dead for this flavour and the `let _` hides it.
Fix: add `@database_name = N'…'` to the `sp_update_jobstep`, or drop the parameter.

### [BASSA] The plan-mode cleanup after a failure runs with no timeout and no token
`crates/gogosql-data/src/plan.rs:143-150`

When an EXPLAIN fails, the `SHOWPLAN OFF`/reset commands run with `CommandOptions::default()` and `CancellationToken::none()`. On a server that hangs (the reason the statement failed may be a timeout), the background task blocks indefinitely and Stop cannot end it.
Fix: run the cleanup with `limits.options()` (the timeout) and a fresh short-lived token. Keep a log line on failure.

## Resolution

All 22 fixed: JDWP never allocates from wire counts and refuses bad id sizes; the Oracle debugger binds one address and accepts only the database host; job schedules can be removed and Oracle renames are atomic; the emulated debugger stops with a coded error at its cursor limit; SQLite restore quoting; completion copies only matching items; coded, localized debugger errors; safer native tool arguments; DuckDB and SQLite add-constraint actions follow what each engine supports; the timeout tests expect the coded error.
