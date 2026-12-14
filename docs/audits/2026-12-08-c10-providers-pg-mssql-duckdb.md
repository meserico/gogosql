# Audit: Providers: PostgreSQL, SQL Server, DuckDB (cycle 10)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 10: PostgreSQL, SQL Server and DuckDB providers

Area: `crates/providers/postgresql/src`, `crates/providers/sqlserver/src`, `crates/providers/duckdb/src`.

What was read in full: every non-test source file. PostgreSQL: driver.rs, params.rs, lib.rs, catalog.rs, value.rs, listener.rs, tls.rs, scripter.rs, plan.rs, ddl.rs, util.rs, errors.rs, dialect.rs. SQL Server: driver.rs, values.rs, tap.rs, provider.rs, credentials.rs, catalog.rs, ddl.rs, scripter.rs, plan.rs, util.rs, lib.rs, dialect.rs. DuckDB: lib.rs, dialect.rs, driver.rs, catalog.rs, ddl.rs, scripter.rs. The large test modules (`postgresql/src/tests.rs`, `duckdb/src/tests.rs`) were not read in full. The constructors in `gogosql-abstractions/src/splitter.rs` were checked against each engine's lexical rules:

- `postgresql()`: dollar quoting, `E''` strings, nested comments, CR ending a line comment, and a session-dependent backslash setting. Correct.
- `duckdb()`: the PostgreSQL scanner without `standard_conforming_strings`. Correct.
- `sqlserver()`: brackets, nested comments, `GO`, and bodies that run to the batch separator. Correct. `QUOTED_IDENTIFIER OFF` turns `"…"` into a string, but it is lexed the same way (`""` doubling, no backslash escapes), so fail-closed checks lose nothing.

The fixes from earlier cycles were also checked: server-version gating (`gate_columns` matches its templates exactly), money scale, inet and array bounds, the TLS refactor, Entra token renewal, table-valued function calls, and the "Stop after the batch ended" handling. All are correct and complete.

## Summary: 0 alta, 3 media, 4 bassa

### [MEDIA] SQL Server: a PRINT or low-severity RAISERROR message is mistaken for an ENVCHANGE (transaction state and reconnect database)

- `crates/providers/sqlserver/src/tap.rs:107-131`
- `crates/vendor/tiberius/src/tds/stream/token.rs:187` and `:194`

The vendored tiberius emits environment changes (`event!(Level::INFO, "{}", change)`) and server INFO messages (`event!(Level::INFO, "{}", info.message)`) at the same level, target and field. `classify` can tell them apart only by the start of the text. A user message whose text starts with one of the env-change texts is therefore taken as a real context change:

- `Begin transaction` gives `TransactionBegun`.
- `Commit transaction`, `Rollback transaction` or `Defect transaction` gives `TransactionEnded`.
- `Database change from 'a' to 'b'` gives `Database(Some("b"))`, which also calls `self.config.database("b")`.

Messages that only start with these texts (in `ENV_CHANGE_PREFIXES`) are also dropped from the Messages tab.

Failure scenarios:

1. The user runs `BEGIN TRAN; UPDATE …; PRINT 'Commit transaction pending review';`. `transaction_open` becomes false although the transaction is open. The user then presses Stop or hits a timeout. `drop_client` sets `session_reset` instead of `transaction_lost`, so the next `COMMIT` (`IF @@TRANCOUNT > 0 COMMIT`) succeeds and does nothing. The update was silently rolled back while the user believes it was committed. This is the very case the cancellation design exists to prevent.
2. A procedure prints `Database change from 'x' to 'prod'`. After the next Stop, the transparent reconnect logs in to `prod`.

Suggested fix: the dependency is vendored, so patch it. Give env changes their own target (for example `tiberius::tds::envchange`) or a structured field (for example `kind = "envchange"`), and have `TdsTap::event` classify on that rather than on the message text. Add a unit test showing that a message such as `PRINT 'Commit transaction'` stays an Info and changes no context.

### [MEDIA] SQL Server: NULL is bound as `nvarchar`, so writing NULL into a `varbinary`/`image` column fails

- `crates/providers/sqlserver/src/values.rs:239`

`to_parameter(Value::Null)` produces `ColumnData::String(None)`, which tiberius declares as an `nvarchar` parameter. SQL Server refuses the implicit conversion from `nvarchar` to `varbinary`, `binary` and `image` (Msg 257: "Implicit conversion from data type nvarchar to varbinary(max) is not allowed"), even when the value is NULL. Grid edits always bind values as parameters (`gogosql-data/src/writer.rs:201-213`).

Failure scenario: in the results grid of a table with a `varbinary(max)` column, the user sets a cell to NULL and applies. The UPDATE fails with Msg 257. An INSERT of a new row that leaves that column NULL fails the same way.

Suggested fix: send an untyped NULL. Either bind a NULL whose declared type SQL Server converts to every type (for example `ColumnData::Binary(None)` for binary-kind columns, taking the kind from the result column), or write a NULL value as the literal `NULL` in the statement text rather than as a parameter. Add a test with a NULL written into a varbinary column, as an integration test in the `sqlserver` area.

### [MEDIA] SQL Server designer: dropping a column that has a DEFAULT fails, and changing a default is refused for a reason that is false

- `crates/providers/sqlserver/src/ddl.rs:152-159` (the `Ddl_SqlServerDefaultChangeUnsupported` limitation)
- `crates/gogosql-sql/src/ddl.rs:1768-1781` (the shared `append_drop_column`, which SQL Server does not override)

There are two problems:

1. **Dropping a column with a default.** SQL Server keeps a default as a named constraint (`DF__t__c__…`), and `ALTER TABLE t DROP COLUMN c` fails with Msg 5074/4922 ("The object 'DF__…' is dependent on column 'c'"). The generator emits that plain statement. Failure scenario: the user removes a column that has a default in the table designer, and the script fails on apply.
2. **Changing a default.** Any change is reported as `Ddl_SqlServerDefaultChangeUnsupported`, whose English text says the constraint name is something "the catalogue does not report". That is not true: `sys.default_constraints` (`parent_object_id`, `parent_column_id`) names it. This is a limit left in place, against the "fix every gap now" rule. A type change on such a column (`ALTER COLUMN`) hits the same dependency error.

Suggested fix: emit a T-SQL block that looks up the constraint at run time and drops it before the change. Then re-add the new default with `ALTER TABLE … ADD CONSTRAINT … DEFAULT … FOR [c]`. The lookup:

```sql
DECLARE @df sysname = (
  SELECT dc.name FROM sys.default_constraints dc
  JOIN sys.columns c ON c.object_id = dc.parent_object_id AND c.column_id = dc.parent_column_id
  WHERE dc.parent_object_id = OBJECT_ID(N'[s].[t]') AND c.name = N'c');
IF @df IS NOT NULL EXEC (N'ALTER TABLE [s].[t] DROP CONSTRAINT ' + QUOTENAME(@df));
```

Use this before DROP COLUMN, before an ALTER COLUMN type change, and before changing or removing a default. Override `append_drop_column` for SQL Server. Remove the limitation and its key from all five localization files. Update `docs/features` (the table designer document). Add unit tests and an integration test in the `sqlserver` area.

### [BASSA] SQL Server: the result description runs with no timeout and ignores the command's Stop token

- `crates/providers/sqlserver/src/driver.rs:400-409`

`describe_uncached` runs `sp_describe_first_result_set` through `execute` with `CommandOptions::default()` (no timeout) and `CancellationToken::none()`. It runs after the user's statement, still inside the same task. Describing needs schema-stability locks. If another session takes `Sch-M` between the user's SELECT and the describe (for example an `ALTER TABLE` in an open transaction), the call waits indefinitely. Stop pressed through the session's token does nothing, because the user's token was unregistered before `describe` ran. Only the `cancel_handle` socket shutdown would end it.

Suggested fix: pass the user's token through and register the socket shutdown on it for the describe as well. Give the describe the statement's timeout, or a short fixed one, since it is optional work. A failure keeps meaning "no description".

### [BASSA] SQL Server plan reader: the plan-mode reset has no timeout and duplicates the shared cleanup logic

- `crates/providers/sqlserver/src/plan.rs:57-62` and `:113-118`

`SET SHOWPLAN_XML OFF` and `SET STATISTICS XML OFF` run with `CommandOptions::default()` (unbounded) and `CancellationToken::none()`. The shared `gogosql-data/src/plan.rs::run_plan_statements_with` already solves this with `CLEANUP_TIMEOUT_SECONDS` and a fresh token. On a hung server the reset can block the plan task forever. This is also a second copy of the "always switch the mode off" rule, which goes against the restructure-over-patches rule.

Suggested fix: make `SqlServerPlanReader` a `StatementPlanReader` that returns `[SET … ON (no rows), statement (rows), SET … OFF (no rows)]`, so the shared runner owns the cleanup. Keep the SHOWPLAN parsing in `build`, and filter for `<ShowPlanXML` for the actual plan.

### [BASSA] PostgreSQL Explain can execute statements after the first when the splitter and the server disagree

- `crates/providers/postgresql/src/driver.rs:137-139`
- `crates/providers/postgresql/src/plan.rs:18-20`

The plan text is `EXPLAIN (…) {sql}`. If `sql` reaches the server as several commands, `prepare` fails with 42601 and `run_inner` falls back to `simple_query`, which runs the whole batch. The editor splits statements first, so this only happens when its splitter (standard rules) reads the text differently from the server. That happens with `standard_conforming_strings = off`, which `SplitterOptions::postgresql()` itself flags as session-dependent.

Failure scenario: on such a session, `SELECT 'a\''; DELETE FROM t; SELECT 'b'` is one statement to the splitter. The server reads three. A plain Explain (which promises never to run anything) executes the DELETE.

Suggested fix: never use the simple-protocol fallback for plan statements, for example through a `CommandOptions` flag such as `single_statement`, or by having `run_inner` refuse the fallback when the text starts with EXPLAIN. On 42601 without a position, report "only one statement can be explained".

### [BASSA] DuckDB: FLOAT (REAL) values are widened with `f64::from`, so 0.1 shows as 0.10000000149011612

- `crates/providers/duckdb/src/driver.rs:458` (`convert`)
- `crates/providers/duckdb/src/driver.rs:561` (`convert_owned`)

PostgreSQL's decoder goes through the shortest text of the `f32` (`postgresql/src/value.rs:179-184`, fixed in an earlier cycle). DuckDB still uses `Value::Float(f64::from(f))`. A `REAL`/`FLOAT` column therefore shows noise digits in the grid and in exports. An optimistic-concurrency check that compares against the shown value can also misfire.

Suggested fix: move the shortest-text widening into one shared helper (for example `gogosql_abstractions::f32_to_f64_shortest`), use it in both providers and in nested values (`convert_owned`), and add a unit test.

## Resolution

All 7 fixed: the vendored SQL Server driver emits environment changes as typed events, so a PRINT can never change the tracked database or transaction; NULL is written as a literal so varbinary and image accept it; the table designer drops a column's DEFAULT first and supports changing a default; the result-origin lookup has a timeout and honours Stop; the plan mode reset belongs to the shared plan runner; PostgreSQL Explain refuses text the server reads as several statements (GGS-PG-0002); FLOAT values keep their shortest text through one shared `Value::from_f32`.
