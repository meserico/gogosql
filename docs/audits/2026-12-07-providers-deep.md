# Audit: Providers: all seven (full read)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit r4: crates/providers/*

## Findings

**Summary**: 1 alta, 4 media, 3 bassa

Scope note: the MySQL driver and the `PlanReader::explain` signatures were being edited by other agents
and were only skimmed. Areas I checked and found sound: literal escaping (`escape_literal` in MySQL
honours `NO_BACKSLASH_ESCAPES`; SQL Server, Oracle and DuckDB double quotes), identifier and savepoint
quoting, PostgreSQL error-position mapping (characters to bytes), PostgreSQL's cancel-after-`max_rows`
(guarded by `in_transaction` and `is_plain_read`), the Oracle autocommit and `FOR UPDATE` handling,
and catalogue queries, which bind their values as parameters.

### [ALTA] SQL Server: reconnecting after Stop or a timeout silently goes back to the login database
`crates/providers/sqlserver/src/driver.rs:91-121` (`connect`), `:124` (`ensure_connected`), `:868` (`is_alive`)

To cancel, the driver shuts the socket down. The next command then reconnects with
`self.config.clone()`, which is the config from the original login. The driver does notice the
`Database change from` ENVCHANGE (tap.rs:97), but it only uses it to clear `describe_cache`; it never
writes the new database back into `self.config`. Only a lost *transaction* is reported
(`transaction_lost`). A database switch, and session settings such as
`SET IMPLICIT_TRANSACTIONS ON` or `SET XACT_ABORT`, are dropped without any message.

Scenario: the user runs `USE Sales`, then a long `SELECT` that they stop. The next statement,
`DELETE FROM dbo.Orders WHERE ...`, runs against the login database (for example `master`, or a
different database that also has `dbo.Orders`). That gives wrong results or changes the wrong data.

Fix: when a `ContextChange::Database` event arrives, read the new name (from the ENVCHANGE text or
`SELECT DB_NAME()`) and store it with `self.config.database(..)`, so a reconnect lands in the same
database. Also make the first command after a cancel-reconnect return a notice (or a one-time error,
as `transaction_lost_error` does) saying that session state (SET options, temporary tables) was
reset. Add a unit test for the config update.

### [MEDIA] SQL Server, Oracle and ODBC load whole result sets into memory for exports and streaming
`crates/gogosql-data/src/driver.rs:165` (default `stream_rows`). Only duckdb, mysql, postgresql and
sqlite override it.

The default `stream_rows` calls `run()` and hands the rows over in batches only after collecting all
of them. With `max_rows = 0` (exports, database copy), these three drivers buffer the entire table as
`Vec<Vec<Value>>`. On SQL Server, `collect` (driver.rs:462) also reads every remaining row off the
wire even after `max_rows` is reached, because the cap only stops the rows from being kept.

Scenario: exporting a 50-million-row SQL Server or Oracle table to CSV takes several GB of RAM, or the
process is killed for running out of memory. This breaks rule 4 (stream instead of buffering).

Fix: override `stream_rows` in each of the three drivers:
- SQL Server: push rows into a `RowBatcher` from inside the `collect` loop.
- Oracle: use `query` with `FETCH_ARRAY_SIZE`, iterating rows; `OracleCursor` already does this.
- ODBC: batch from `cursor.next_row()`.

### [MEDIA] Four copies of `CancelWatch`, and only two guard against a late interrupt
- `crates/providers/postgresql/src/driver.rs:594` (has the `active` guard)
- `crates/providers/mysql/src/driver.rs:683` (has the `running` guard)
- `crates/providers/sqlite/src/driver.rs:720` (no guard)
- `crates/providers/duckdb/src/driver.rs:848` (no guard)

The same watcher (token registration plus a timeout thread) is written out four times. The SQLite and
DuckDB copies have no "still running" guard. If the timeout expires while `finish` is running, the
timer thread can call `interrupt()` after the command has returned. On SQLite, a statement kept open
for "Load more" (`open_row_cursor`) is then interrupted. On DuckDB, the next query can be interrupted.
The four `timeout_error` helpers also disagree: PostgreSQL sets SQLSTATE 57014, SQLite and DuckDB set
none.

This breaks rule 5 (one place owns the rule).

Fix: move a single guarded `CancelWatch` and one `timeout_error` into `gogosql-data` (a
**Decorator** over the call), and use it from all drivers.

### [MEDIA] SQLite refuses column changes and foreign-key changes, although the table rebuild already exists
`crates/providers/sqlite/src/ddl.rs:76-120`, `crates/gogosql-sql/src/ddl.rs:776-782`

`generate_alter` only uses `rebuild_table` when `constraints_differ`, that is for CHECK and UNIQUE
changes. For a type, nullability or default change, `append_alter_column` returns
`Ddl_SqliteColumnChangeUnsupported`. Any foreign-key change returns
`Ddl_SqliteForeignKeyChangeUnsupported`. Yet `ansi::rebuild_table(.., true)` is exactly the migration
SQLite needs for both: create, copy, drop, rename, in one transaction.

Scenario: in the designer, the user changes a SQLite column from `TEXT` to `INTEGER NOT NULL`, or adds
a foreign key. They get a limitation message and no script.

Under the project rule ("every limit is built at once"), this is a gap. Fix: let the generator ask
for a rebuild for these changes as well, for example with a hook
`needs_rebuild(original, modified)` that covers constraints, column changes and foreign keys.
Use it from `generate_alter`, remove the two limitation keys if nothing else uses them, and add tests
and documentation in `docs/features`.

### [MEDIA] ODBC: Stop comes back as a database error (HY008), not as `Cancelled`
`crates/providers/odbc/src/driver.rs:580-604`, `:567` (`map_error`)

`cancel_handle` calls `SQLCancel`. The interrupted `execute` or `next_row` then fails with SQLSTATE
HY008, and `map_error` turns that into an ordinary `GgsError::Database`. `run` and `run_streaming` do
not apply the `Err(_) if cancel.is_cancelled() => Cancelled` mapping that every other driver uses.
`open_row_cursor` (line 626) does apply it, so the behaviour is inconsistent within the driver.

Scenario: the user presses Stop on an ODBC query and sees a red error, "Operation canceled", instead
of the cancelled state. Because the error is not `is_cancelled()`, the session also runs
`check_alive` (session.rs:561), which costs an extra round trip.

Fix: in `run` and `run_streaming`, map `Err(_)` to `GgsError::Cancelled` when
`cancel.is_cancelled()`, or when the SQLSTATE is HY008. Put that mapping in one helper shared with
`open_row_cursor`.

### [BASSA] ODBC `statistics` reads index rows as UTF-16 even on macOS (iODBC)
`crates/providers/odbc/src/ffi.rs:181-190`

The module keeps one place for the text encoding: the `text` module, with `fetch` and `decode`, which
is narrow (UTF-8) on macOS. `statistics()` bypasses it and calls `row.get_wide_text` with
`String::from_utf16_lossy`. With iODBC, wide characters are 32-bit, so index and column names can come
back garbled.

Scenario: on macOS, the index list of an ODBC table shows mangled names, or names that do not match
the table's columns.

Fix: use `text::fetch` and `text::decode` in the `field` closure.

### [BASSA] Oracle EXPLAIN leaves its rows in `PLAN_TABLE` when reading the plan fails
`crates/providers/oracle/src/plan.rs:91-127`

`EXPLAIN PLAN SET STATEMENT_ID = ...` inserts rows. If the following `DBMS_XPLAN.DISPLAY` call fails,
or Stop is pressed, `?` returns early and the `DELETE FROM plan_table WHERE statement_id = ...` never
runs.

Scenario: repeated failed or stopped explains make `PLAN_TABLE` grow. Inside a user transaction, the
inserted rows are also left in that transaction.

Fix: run the cleanup on every path after the EXPLAIN succeeds, with a guard or by matching on the
`DISPLAY` result before returning.

### [BASSA] DuckDB: struct keys are not escaped when nested values are rendered
`crates/providers/duckdb/src/driver.rs:461`

`format!("'{k}': {}", ...)` writes the struct field name between quotes without doubling any `'`
inside it. Values next to it are escaped (`render_quoted`).

Scenario: for `SELECT {'it''s': 1}`, the grid shows `{'it's': 1}`, which is ambiguous, and copying it
back as a literal fails.

Fix: escape `k` the same way as `render_quoted` does.

## Resolution

All 8 fixed. SQL Server: the vendored TDS library reported the `Database` change with old and new swapped; patched, the driver keeps the current database for reconnects (live test `cursor_reconnect_keeps_database`) and warns that session settings were lost. SQL Server, Oracle and ODBC stream rows. One shared `CancelWatch` (`gogosql-data/src/cancel.rs`) with the late-interrupt guard and one `timeout_error`. The SQLite designer rebuilds the table for column-type and foreign-key changes (`DdlGenerator::needs_rebuild`). ODBC maps HY008 to Cancelled; index names decoded through the text module; Oracle always clears PLAN_TABLE; DuckDB struct keys escaped. Catalogue child ids go through `MetadataNode::child_id`.
