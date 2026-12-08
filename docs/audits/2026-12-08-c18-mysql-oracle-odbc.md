# Audit: Providers: MySQL, Oracle and ODBC (cycle 18)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 18: MySQL, Oracle and ODBC providers

## Summary: 1 alta, 4 media, 3 bassa

Read in full (non-test code): mysql `value.rs`, `driver.rs`, `catalog.rs`, `keys.rs`, `params.rs`,
`lib.rs`, `ddl.rs`, `scripter.rs`, `errors.rs`; oracle `driver.rs`, `catalog.rs`, `provider.rs`,
`source.rs`; odbc `driver.rs`, `catalog.rs` (to line ~400), `ffi.rs` (to line ~340), `errors.rs`.

**Not read (context limit), still to audit:** mysql `dialect.rs`, `plan.rs`; oracle `dialect.rs`,
`ddl.rs`, `plan.rs`, `scripter.rs`, `lib.rs`, `util.rs`; odbc `catalog.rs` from ~line 400,
`ffi.rs` from ~line 340, `lib.rs`, `dialect.rs`, `ddl.rs`, `scripter.rs`.

Fixes from cycles 14 and 16 that touch these files (MySQL key-size side connection with idle close
and retry back-off, ODBC key lookups on published statements, the TIMESTAMP offset rule) were
checked and look correct.

### [ALTA] ODBC: a result after a row count is lost, and errors in later results are not reported

`crates/providers/odbc/src/driver.rs:500-520` (`run_statement`), and the same pattern in
`stream_rows` at 902-909.

`odbc_api`'s `execute` returns `Ok(None)` when the *first* result has no columns
(`odbc-api-30.1.0/src/execute.rs:129`). The driver then reads `row_count` and returns.
`SQLMoreResults` is never called, so the statement's later results are dropped without being
read. Going the other way, when a row set comes first, the `more_results()` loop treats every next
result as a row set. For a row count, `read_result_set` → `next_row` calls `SQLFetch` with no
cursor open, which fails with 24000 or HY010.

**Failure scenarios** (SQL Server through ODBC, `SET NOCOUNT OFF`, the default):
- `EXEC p`, where `p` runs `UPDATE …; SELECT …`. The grid shows "N rows affected" and the
  SELECT's rows never appear.
- `EXEC p`, where `p` runs `UPDATE ok; INSERT dup`. The PK violation is raised on
  `SQLMoreResults`, which is never called. The user is told the command succeeded, while part of
  the procedure failed (and with `XACT_ABORT` off, part of it committed).
- `EXEC p`, where `p` runs `SELECT …; UPDATE …`. The first grid shows, then the whole command
  fails with "Invalid cursor state".

**Fix:** drive the results by hand: after execute, loop on `SQLMoreResults` on the published
statement. For each result, check `SQLNumResultCols`: if it is zero, emit
`Affected(SQLRowCount)`, otherwise read the rows. Map any error that `SQLMoreResults` returns.
`stream_rows` should skip leading row counts until the first row set. Add a unit test against a
fake statement and a live test (`it_areas` odbc).

### [MEDIA] Oracle: a failed or stopped `SELECT … FOR UPDATE` outside a transaction keeps its row locks

`crates/providers/oracle/src/driver.rs:67-92`, `766-796`.

`execute` rolls back after a failure only when `executed` is set. Only the non-query branch of
`run_statement` sets it (line 319). A query fails inside `open_query` / `read_rows` with `executed`
still false. When it succeeds, the commit at line 90 (`locks_rows`) releases the locks. When it is
stopped, times out (ORA-01013) or fails while fetching (for example ORA-01722 on a later row),
nothing releases them. `stream_rows` has the same gap: on the `refused` / `outcome` error paths it
returns before the commit at line 794.

**Failure scenario:** the user runs `SELECT * FROM orders FOR UPDATE` on a large table and presses
Stop after two seconds. Every row fetched so far stays locked in the session. Other sessions block
on those rows until some later non-query statement happens to commit, or the tab is closed.

**Fix:** in autocommit mode, roll back after any failure of a statement for which `locks_rows(sql)`
holds (or after any failure at all once the query was executed). Do this in `execute` and in
`stream_rows`, from one helper, and add a test of the decision helper.

### [MEDIA] Oracle: a query over a native JSON (21c) or VECTOR (23ai) column fails as a whole

`crates/providers/oracle/src/driver.rs:405-415`, 570-589.

`oracle` 0.6.3 has no `VarParam` for `OracleType::Json` (and none at all for VECTOR):
`var_create_param` returns `internal_error("unsupported Oracle type JSON")`
(`oracle-0.6.3/src/sql_type/oracle_type.rs:462`). The define therefore fails before any row is
read. The whole `SELECT * FROM t` fails with that English message and no ORA code, even though
`to_value` was meant to show undecodable types as text ("an object, a BFILE").

**Failure scenario:** a 21c+ table with a `JSON` column. Opening it from the explorer
(`SELECT * …`) or running any query that selects the column shows only the error. The table cannot
be browsed at all.

**Fix:** vendor and patch the crate, as is already done for `mysql`. Map `Json` to a CLOB define
(`DPI_ORACLE_TYPE_CLOB`/`NativeType::Clob`, which ODPI-C converts) and VECTOR to text, so the value
is read as `Value::Text`. Also give the unsupported-type error a GGS code. Add a live test on the
23ai container.

### [MEDIA] MySQL: FULLTEXT and SPATIAL indexes are read as plain indexes

`crates/providers/mysql/src/catalog.rs:78-107`.

`read_indexes` already leaves out prefix and functional indexes, because "keeping only its plain
columns would let a save rebuild it narrower". It does not look at `index_type`, though, and
`IndexDefinition` has no kind. A `FULLTEXT(title, body)` or `SPATIAL(geo)` index therefore reaches
the designer, schema compare and copy as an ordinary index.

**Failure scenario:** schema compare from a database that has `FULLTEXT ft(title)` to one that
lacks it generates `CREATE INDEX ft ON t (title)`, a BTREE. MATCH … AGAINST then fails on the
target ("Can't find FULLTEXT index"). The same happens to a table copied through the designer.

**Fix:** apply the same rule as for prefix indexes: add `OR index_type IN ('FULLTEXT','SPATIAL')`
to the exclusion subquery (or add the kind to `IndexDefinition` and emit it). Update the catalogue
test.

### [MEDIA] ODBC: an index with an expression column is read narrower than it is

`crates/providers/odbc/src/ffi.rs:259-283`, `catalog.rs:321-362`.

`statistics` drops each *row* whose `COLUMN_NAME` is empty. A driver returns an empty column for an
expression key (the ODBC spec allows it; psqlODBC and others do this for functional parts). A
two-part index `(lower(name), id)` is therefore kept as a unique or plain index on `id` alone. This
is the "narrower rebuild" the MySQL and Oracle readers already avoid, by dropping such an index
whole.

**Failure scenario:** a UNIQUE index on `(lower(email), tenant_id)` is read as UNIQUE on
`tenant_id`. If the designer or compare recreates it, the new index rejects every second user of a
tenant.

**Fix:** collect the names of indexes that have any row with an empty column (or a `FILTER_CONDITION`
column 13, for partial indexes) and leave those indexes out entirely, as `oracle/catalog.rs` does with
`rejected`. Add a unit test to `group_indexes` / `statistics`.

### [BASSA] Oracle: a REF CURSOR column shows the driver's English error as the cell value

`crates/providers/oracle/src/driver.rs:620-623`.

`to_value` falls back to `Value::Text(value.to_string())`. For `NativeType::Stmt`
(`SELECT d.*, CURSOR(SELECT …) FROM dept d`), `SqlValue`'s `Display` writes the error text
("invalid type conversion…", `sql_value.rs:1398`). That error text is then shown as data, in every
row.

**Fix:** when the conversion fails, use a localized placeholder (for example `(cursor)` or
`(unsupported: TYPE)`), as a Value::Text built from a resource key, rather than the Display of the
error. Alternatively, read the nested cursor's rows as text.

### [BASSA] MySQL: cached key sizes never expire after DDL

`crates/providers/mysql/src/keys.rs:98-137`.

The `(schema, table) → key size` cache lives as long as the connection and is cleared only when it
grows past 1024 entries. After `ALTER TABLE t DROP PRIMARY KEY, ADD PRIMARY KEY (id)` (two columns
→ one), the cache still says 2. The grid then treats the single flagged key column as an
incomplete key, and the result is read-only until the user reconnects. The opposite change lets a
partial key look complete for one statement.

**Fix:** clear the cache when the session runs DDL (the session already classifies statements, so
add a `DriverConnection` hook such as `schema_changed()`, or let the cache expire entries after a
short TTL).

### [BASSA] MySQL: a cursor ended by a late kill is reported as having more rows

`crates/providers/mysql/src/driver.rs:112-119`.

When `killed` is set after a successful read, the cursor is dropped, but the call still returns
`exhausted == false`. `open_row_cursor` turns that into `truncated: true`. The grid offers
"Load more", and `fetch_row_cursor` then returns `None` with no explanation.

**Fix:** report `exhausted || killed` as exhausted (or return a cancellation) when the cursor is
dropped there.

## Resolution

All 8 fixed: ODBC reads every result of a command in order and reports later errors; Oracle releases the locks of a failed locking read; Oracle JSON and VECTOR columns read as text through a vendored, patched driver; index kinds (FULLTEXT, SPATIAL), parsers, prefixes and expressions read and generated, with ODBC indexes the catalogue cannot describe kept read-only with a reason; Oracle REF CURSOR cells show their type; MySQL key sizes expire; a cursor ended by a late kill is reported finished.
