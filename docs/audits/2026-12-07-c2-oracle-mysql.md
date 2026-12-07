# Audit: Providers: Oracle and MySQL full read (cycle 2)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 2: crates/providers/oracle and crates/providers/mysql

Files read in full: oracle/src/{lib,util,driver,provider,dialect,ddl,source,catalog,scripter,plan}.rs;
mysql/src/{lib,driver,params,value,dialect,ddl,catalog,plan,scripter,errors,tests}.rs. Every source file
in both crates was read. The cycle-1 fixes were checked: the Oracle native cursor now opens inside `bounded`
(timeout and Stop cover execution), Oracle EXPLAIN cleans up PLAN_TABLE on every path, the MySQL
backslash escaping is in place, and the MySQL cursor's `unsafe` is confined to a private `session` module.
They are correct, but the MySQL cursor path did not get the same fix as Oracle (see the first finding).

## Findings

**Summary**: 0 alta, 8 media, 4 bassa

### [MEDIA] MySQL native cursor: the command timeout does not cover the execution phase
`crates/providers/mysql/src/driver.rs:548-591` (`open_row_cursor`), `:252-277` (`Session::open`)

`open_row_cursor` sends the query with `self.session.open(sql, …)` → `conn.query_iter(sql)` and only then
calls `read_cursor`, which is the first place a `CancelWatch` with `options.timeout_seconds` is started.
`query_iter` returns only after the server has run the statement far enough to send the result header, so
for a sort, a GROUP BY or a `SLEEP` the whole execution runs without the timeout. This is the same gap
cycle 1 reported for Oracle and DuckDB (`providers-oracle-odbc-duckdb-sqlite.md`). Oracle was fixed with
`bounded`. MySQL was not.
Scenario: a grid query `SELECT … ORDER BY` on a large table with a 30 s timeout keeps running for minutes.
Stop still works through the session-level handle, but the timeout does not.
Fix: start the `CancelWatch` (timeout and `killed` flag) before `session.open` and finish it after the
first `read_cursor`. That is one watch around open and first read, as Oracle's `bounded` does.

### [MEDIA] MySQL: a Stop from the session's cancel handle can kill the user's next command
`crates/providers/mysql/src/driver.rs:647-649` (`cancel_handle`), `:483`, `:519`, `:95` (`killed.store(false)`)

`Session::with_connection_cancellable` registers `conn.cancel_handle()` on the token as well
(`gogosql-data/src/session.rs:647-650`). For MySQL that is the bare `interrupter()`, which sends
`KILL QUERY` without setting `self.killed`. So `absorb_late_kill` never absorbs a kill sent this way. Also,
`run_streaming`, `stream_rows` and `read_cursor` reset `killed` to `false` before doing anything, so a late
flag would be thrown away anyway. The driver's own comment (`:171-173`) says a KILL that finds the session
idle makes some servers interrupt the next command.
Scenario: Stop is pressed just as a statement ends. The session's handle opens its side connection and kills
an idle session, and the user's next statement fails with 1317 "Query execution was interrupted".
Fix: make `cancel_handle` set the shared `killed` flag before it sends the KILL. Absorb a pending flag
(`absorb_late_kill`) at the start of each command, before resetting it.

### [MEDIA] MySQL: closing a cursor inside a transaction reads the rest of the result with no way to stop it
`crates/providers/mysql/src/driver.rs:72-82` (`end_cursor`), `:562` (`stoppable`)

A cursor opened while `options.in_transaction` is set is marked not `stoppable`. `end_cursor` then just
drops it, and the `mysql` crate reads and throws away every remaining row inside `Drop`. That drain has no
cancel check and no timeout. Killing a plain read does not end a MySQL transaction: 1317 rolls back only the
statement. So the in-transaction exclusion buys nothing for a plain read.
Scenario: in a transaction, `SELECT * FROM big_table` shows its first 1000 rows, then any other statement
(or Load more on another tab) blocks the connection while millions of rows are read and thrown away. Stop
cannot help, because nothing is running from the token's point of view.
Fix: base `stoppable` on `params::is_plain_read(sql)` alone. Keep draining only for reads that may call
writing functions.

### [MEDIA] MySQL designer: an existing AUTO_INCREMENT column is not read as an identity
`crates/providers/mysql/src/catalog.rs:374-400` (`design_column_for`), `crates/providers/mysql/src/ddl.rs:79-81, 101-108`

`design_column_for` keeps `extra` ("auto_increment") in `engine_attributes` but never sets
`column.identity`. The designer therefore shows an AUTO_INCREMENT column as not auto-numbered, and
`column_clause` writes the attribute back from `engine_attributes` on every MODIFY:
- Unticking the numbering is impossible: identity goes None → None, so nothing changes and the attribute
  is restated.
- Ticking it emits `` `id` BIGINT AUTO_INCREMENT NOT NULL auto_increment `` (identity clause plus the raw
  attribute).

Fix: when `extra` contains `auto_increment`, set `identity = Some(ColumnIdentity::default())` and remove
the word from the restated attributes (in `restatable_attributes`), so the identity field alone decides it.
Add a unit test.

### [MEDIA] Oracle: Stop pressed during the dictionary lookup is lost and the query runs to the end
`crates/providers/oracle/src/driver.rs:322` (`table_info(connection, &select).ok().flatten()?` in `open_query`)

`open_query` runs inside `bounded`, whose `on_cancel` callback calls `break_execution` once. When Stop lands
while `table_info`'s dictionary queries run (three round trips against `ALL_TAB_COLS`/`ALL_CONSTRAINTS`,
which can take seconds on a large dictionary), ORA-01013 is swallowed by `.ok()`. `open_query` then
executes the user's query with the token already cancelled. The callback does not fire again and nothing
checks the token, so the query runs to completion or to the timeout.
Fix: after `table_info`, propagate an ORA-01013 error, or return when `cancel.is_cancelled()`. That needs
the token passed into `open_query`, or the check done in `bounded`'s callers.

### [MEDIA] Oracle ROWID rewrite breaks a query whose select list ends in a `--` comment
`crates/providers/oracle/src/source.rs:376-383` (`with_rowid`)

`with_rowid` takes `sql[..from_offset]`, trims the trailing whitespace and appends
`, <qualifier>.ROWID <tail>` on the same line. If the select list ends in a line comment, the tokenizer
ignores the comment while reading, but the text still contains it:

```sql
SELECT id, name -- columns
FROM t
```

becomes `SELECT id, name -- columns, t.ROWID FROM t`. The appended column and the FROM clause are now
commented out, and the valid query fails (ORA-00923). This happens only on tables without a primary key,
which is exactly when the rewrite runs.
Fix: insert `, q.ROWID` right after the last significant token of the select list (keep its end offset in
`SingleTableSelect`), or put a newline before `FROM`. Add a test with a trailing comment.

### [MEDIA] Oracle object search returns an arbitrary subset
`crates/providers/oracle/src/catalog.rs:514-521` (`find_objects`)

`… AND LOWER(object_name) LIKE … AND ROWNUM <= {limit} ORDER BY object_name`: Oracle applies ROWNUM before
ORDER BY. The query keeps the first `limit` rows in whatever order the dictionary returns them, then sorts
only those. On a schema with more matches than `limit`, the search shows a random subset, not the first
names alphabetically. Exact matches can be missing.
Fix: wrap the query, `SELECT * FROM (… ORDER BY object_name) WHERE ROWNUM <= {limit}`. ROWNUM keeps 11g
support.

### [MEDIA] Removing a column comment is refused, though both engines can do it
`crates/gogosql-sql/src/ddl.rs:966-971` (shared), affects `oracle/src/ddl.rs:106-125` and `mysql/src/ddl.rs:111-114`

Clearing a comment always gives the `Ddl_CommentRemovalUnsupported` limitation. Oracle removes one with
`COMMENT ON COLUMN t.c IS ''`. MySQL removes it by restating the column without `COMMENT` (its MODIFY
replaces the whole definition), which `append_alter_column` already does. Under the project rule that every
gap is built, this limitation should not exist for these engines.
Fix: add a `DdlGenerator` hook, for example `append_comment_removal`. Oracle writes `IS ''`, MySQL
restates the column, and only engines that really cannot do it keep the limitation. Add tests and update
docs/features.

### [BASSA] Error code GGS-ORA-0003 names two different errors
`crates/providers/oracle/src/provider.rs:56` (`configuration_error`, Error_InvalidConnectionSettings), `crates/providers/oracle/src/driver.rs:161` (`call_timeout`, Error_OperationTimedOut)

The same code means both a bad port or role in the form and a call timeout that broke the connection.
Error codes must identify one failure.
Fix: give the configuration error its own number (GGS-ORA-0005) and document it wherever the codes are
listed.

### [BASSA] MySQL defaults: a string default that is `NULL`, starts with a quote or starts with a time function is written back unquoted
`crates/providers/mysql/src/catalog.rs:404-444` (`is_expression_default`, `default_for`)

On MySQL, `default_for` returns the raw value unquoted when it equals `NULL` (case-insensitive), starts with
`'`, or starts with `CURRENT_TIMESTAMP`, `NOW(` or another time function. It does this whatever the data
type. A VARCHAR with `DEFAULT 'NULL'` (reported as `NULL`) is saved back by the designer as `DEFAULT NULL`,
silently. A VARCHAR default of `'x` produces an unterminated literal.
Fix: apply the expression and `NULL` shortcuts only to temporal types, or only with `DEFAULT_GENERATED`.
On MySQL, always quote character types.

### [BASSA] MySQL routine replace loses its safety net for `DEFINER = CURRENT_USER()`
`crates/providers/mysql/src/dialect.rs:344-354` (`rename_routine_in_header`)

The header lexer reads `DEFINER = name[@name]` only. With `DEFINER=CURRENT_USER()`, which is valid MySQL,
the `(` makes `word()` fail. `write_routine_replace_in_place` then falls back to plain DROP + CREATE, which
loses the routine if the new body is refused.
Fix: accept an optional `()` after the definer name. Add a test.

### [BASSA] Dead code and minor leftovers
- `crates/providers/mysql/src/driver.rs:43-51`: `MySqlConnection::sql_mode()` has no caller
  (`dialect_for_connection` uses `query_strings`). Remove it.
- `crates/providers/oracle/src/driver.rs:737-743`: `server_info` reads `banner` and discards it with
  `let _ = banner;`.
- `crates/providers/oracle/src/plan.rs:224-231`: after EXPLAIN ANALYZE, `statistics_level` is reset to
  `TYPICAL`, not to the session's previous value. A session set to `ALL` or `BASIC` is changed silently.
  Read `SELECT value FROM v$parameter …`, or keep the old value, before changing it.
- `crates/providers/oracle/src/provider.rs:129-143`: `Connector::connect` has no connect timeout and no
  cancel check, so an unreachable host blocks the background open for the OS TCP timeout. The MySQL side
  sets 15 s. Add `?connect_timeout=15` to Easy Connect, or `(CONNECT_TIMEOUT=15)` to the descriptor form.

## Resolution

All 12 fixed: MySQL cursor timeout covers opening, late kills absorbed, plain reads stoppable in transactions, AUTO_INCREMENT read as identity and switchable (new `append_identity_change` hook); Oracle Stop during the dictionary lookup, ROWID after a trailing comment, ordered object search, connect timeout, statistics level restored; distinct Oracle error codes; MySQL defaults quoted by type. Column comments can now be set, read back and removed on PostgreSQL, MySQL, Oracle, SQL Server (`MS_Description`) and DuckDB, with live tests; new live tests also cover AUTO_INCREMENT, the ROWID case, Oracle MCP reads and Oracle SID/empty service connections.
