# Audit: Providers: Oracle, ODBC, DuckDB, SQLite

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit r1: providers (oracle, odbc, duckdb, sqlite)

## Findings

**Summary**: 0 alta, 3 media, 2 bassa

### [MEDIA] ODBC native cursor: the Stop button cannot cancel a query while it executes
`crates/providers/odbc/src/driver.rs:547-576` (`open_row_cursor`), compared with `run_statement` at :178-179 and `cancel_handle` at :628-641.

**What is wrong.** `cancel_handle` (the closure the session keeps in `running_cancel`, `gogosql-data/src/session.rs:328`, which is what Stop calls) sends `SQLCancel` only to the statement handle published in `self.running`. `run_statement` publishes its handle before it executes. `open_row_cursor` does not: it calls `connection.execute(sql, (), timeout)` with nothing published. The handle is published only later, in `read_cursor` (:138), after execution has finished.

**Failure scenario.** The user runs a long `SELECT ... ORDER BY` over ODBC with "keep cursor" on, which is the default path for the last query in a batch. While the server is still sorting, Stop does nothing: `running` is `None`, so the closure is a no-op. The query runs to completion or to its timeout. Then `read_cursor` sees the cancelled token and returns Err. `open_native_cursor` turns that Err into "run plainly", and the plain path finally reports the cancellation.

**Fix.** Execute through `preallocate()` the same way `run_statement` does: publish the handle and keep a `RunningGuard` for the whole of `open_row_cursor`. Better still, move that publish/guard sequence into one helper that both paths use.

### [MEDIA] Native cursor open swallows every execution error, so the query runs twice (doubled timeout, doubled cost)
- `crates/providers/odbc/src/driver.rs:560` `let Ok(Some(mut cursor)) = connection.execute(...) else { return Ok(None) }`
- `crates/providers/oracle/src/driver.rs:612-625` (`let Ok(statement) = ...build() else`, `let Ok(opened) = open_query(...) else`)
- `crates/providers/duckdb/src/driver.rs:710-728` (a failed `prepare` or `stream_arrow` becomes `Ok(None)`)

**What is wrong.** The trait contract (`gogosql-data/src/driver.rs:188-190`) says `Ok(None)` means "nothing ran, and the caller runs it the ordinary way". These three drivers also return `Ok(None)` after the statement has already been sent to the server and failed there. The session then executes it a second time.

**Failure scenario.**
- ODBC: a query with a 60 s command timeout hits the timeout in `execute`. The error is swallowed and the query is re-run plainly, so the user waits 120 s before seeing the timeout.
- Oracle: `open_query` runs the dictionary lookups (`table_info`) and the ROWID rewrite. A runtime error such as ORA-01476 (divide by zero) costs a full second execution.
- DuckDB: a heavy aggregate that fails late in `stream_arrow` is computed twice.

In every case the server log shows two executions.

**Fix.** Return `Ok(None)` only for "not eligible", decided before execution: `prepare` or describe failing, not a query, or `locks_rows`. Errors from the execution itself should be returned as `Err`. Then make `open_native_cursor` report an `Err` as the statement's error instead of retrying. That gives one rule, in the session, rather than three swallowing drivers.

### [MEDIA] Oracle and DuckDB native cursor: the command timeout does not cover the execution phase
- `crates/providers/oracle/src/driver.rs:612-629`: `open_query` runs before any `set_call_timeout` or `cancel.on_cancel` registration. Both are set only inside `read_cursor` (:115-126).
- `crates/providers/duckdb/src/driver.rs:718`: `stream_arrow` executes before `CancelWatch::start`, which is started only in `read_cursor` (:129-130).

**What is wrong.** `options.timeout_seconds` is enforced only while rows are being fetched. On Oracle, statement execute includes the first round trip of work, and pipeline breakers (sorts, hash aggregates) are done before the first row. On DuckDB, `stream_arrow` materializes blocking operators. In both cases that work is not bounded by the timeout.

**Failure scenario.** A user sets a 30 s command timeout and runs `SELECT ... GROUP BY` over a huge table. It runs for minutes, until the user presses Stop. The same statement run through `run`/`execute` would be stopped at 30 s.

**Fix.** Wrap the whole `open_row_cursor` body in the same timeout and cancel scope that `read_cursor` uses:
- Oracle: register `break_execution` on the token and call `set_call_timeout` before `open_query`, and map DPI-1067 to `call_timeout` plus `broken = true`.
- DuckDB: start `CancelWatch` before `stream_arrow`.

Factor the scope into one guard per driver so the open and fetch paths share it.

### [BASSA] DuckDB `index_columns` looks for the first `(` anywhere in the statement
`crates/providers/duckdb/src/catalog.rs:346`

**What is wrong.** `sql.find('(')` takes the first parenthesis in the whole `CREATE INDEX` text, so a `(` inside a quoted index or table name is taken as the start of the column list.

**Failure scenario.** For `CREATE INDEX "ix(a" ON t (b)`, the column list is cut from the wrong place. The function then returns `None`, or wrong columns, and the index shows no columns in the explorer.

**Fix.** Look for the column list after the `ON <table>` tokens, using the dialect tokenizer, which already understands quoting. Add a test that uses a quoted name containing `(`.

### [BASSA] Oracle EXPLAIN PLAN is not cancellable and has no timeout
`crates/providers/oracle/src/plan.rs:85-125`

**What is wrong.** All four calls (`EXPLAIN PLAN`, `DBMS_XPLAN.DISPLAY`, the tree query, `DELETE FROM plan_table`) run with `CancellationToken::none()` and `CommandOptions::default()`, so the user's command timeout and the cancellation token are ignored.

**Failure scenario.** Explain on a statement whose parse or optimisation is slow (very large views, a busy dictionary) can only be stopped through the connection-level Stop. The configured timeout is never applied.

**Fix.** Pass the request's cancellation token and timeout through `PlanReader::explain`.

## Resolution

ODBC Stop now reaches a statement while its cursor opens (`PublishedStatement` Proxy). A failed native cursor open no longer runs the query twice: one contract on the driver trait (`Ok(None)` only before running), followed by every driver including MySQL. Oracle `bounded()` and DuckDB `guarded()` Decorators apply timeout and Stop to cursor opening. DuckDB index columns are tokenized. Oracle EXPLAIN cancellation was done in a follow-up: `PlanLimits` (Stop + timeout) on every `PlanReader`, with a new live `plan` area.
