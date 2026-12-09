# Audit: Providers: SQLite, DuckDB and ODBC (cycle 36)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 36, area A8: SQLite, DuckDB and ODBC providers

Scope: every non-test file in `crates/providers/sqlite/src`, `crates/providers/duckdb/src` and
`crates/providers/odbc/src`, read in full. Skipped: `sqlite/src/tests.rs`,
`duckdb/src/tests.rs`, `odbc/src/tests.rs` and the in-file `#[cfg(test)]` modules. No files left.
Localization keys used by the three crates (Ddl_, Designer_, Error_, Remediation_, Connection_,
Provider_, Detail_, Metadata_) all exist in the 5 resource files. no hard-coded
colours, no tool names.

## Findings

### MEDIA

**M1. ODBC: a lost connection reported as `HY000` counts as one row's error.**
`odbc/src/dialect.rs:119-129`. The new `error_scope` scopes every `HY000` to the statement unless
`is_connection_lost()`. That method only looks at class `08` SQLSTATEs (or a `connection_lost`
flag on a Detailed error), and `driver::map_error` (driver.rs:1004) never sets the flag. Some
drivers report a dropped server as `HY000`: MySQL Connector/ODBC uses it for 2006 "server has
gone away" and 2013 "Lost connection", and so do several file and bridge drivers. Two things
follow:
- During an import with "skip failing rows", ODBC has no savepoints, so rows are autocommitted.
  After the drop, every remaining row is rejected and written to the rejected-rows file instead
  of the import stopping (`gogosql-transfer/src/service.rs:771-776`).
- `table_probe` (service.rs:1619-1625) reads the failure as "table missing", so the wizard
  proposes CREATE TABLE for a table that exists.

Fix: decide it in the driver, in one place. On a failed command (`bounded` / `run_statement`
error path), ask `self.connection.is_dead()` (`SQL_ATTR_CONNECTION_DEAD`; odbc-api already wraps
it, and `is_alive` uses it). When it is dead, return the error marked as connection lost (a
Detailed error with `connection_lost`, or SQLSTATE `08S01`). Then `standard_error_scope` and the
ODBC override both give Session. Add a unit test on `error_scope` with a marked `HY000`.

### BASSA

**B1. SQLite object search misses names with non-ASCII capitals.**
`sqlite/src/catalog.rs:396-399`. The `find_objects` template compares
`lower(name) LIKE {p0}`. SQLite's `lower` folds ASCII only, while `run_find_query` lowers the
pattern with Unicode `to_lowercase` (`gogosql-data/src/provider.rs:187`). So a table named
`Ürün` is never found by typing `ürün` or `ÜRÜN`. The dialect already has the Unicode fold for
this (`SqliteDialect::case_fold` → `ggs_casefold`, registered on every connection). Use
`ggs_casefold(name)`, or build the template through `dialect.case_fold("name")`, and test it with
a non-ASCII name.

**B2. SQLite "Load more" cursor binds missing parameters as NULL without saying so.**
`sqlite/src/driver.rs:727-760` and `SqliteCursor::read` (line 109). `open_row_cursor` prepares
and steps the statement without binding anything. A query in the editor that contains `?`,
`:x`, `@x` or `$x` therefore runs with NULLs and returns an empty or wrong grid. The plain path
(`run_batch` → `bind_parameters`) refuses it with the missing-parameters error, and DuckDB and
ODBC fail too. Fix: in `open_row_cursor`, return `Ok(None)` when
`stmt.parameter_count() > 0`. The session then falls back to the normal run, which reports the
missing parameters. Add a test.

**B3. ODBC writes one row per INSERT even for engines it recognises.**
`odbc/src/dialect.rs:111-114`. `multi_row_values` is always `false`, yet the dialect already
knows the DBMS (`for_dbms_version`; `row_limit_for` names PostgreSQL, MySQL/MariaDB, SQL Server,
DB2, SQLite, DuckDB…). All of these accept a multi-row VALUES list. Oracle before 23ai is the
known exception, and Access and unknown engines stay single-row. As written, SQL exports and data
copies through ODBC to those engines run one statement per row, against rule 4. Fix: keep a
`multi_row_values: bool` in `OdbcDialect` set by `for_dbms_version`, next to `row_limit` and
`terminator`. Make it true only for the named engines (Oracle by version, as
`RowLimitPlacement::for_oracle_version` already parses it) and false for the shared or unknown
instance. Add a unit test.

**B4. ODBC `commit`/`rollback` leave autocommit off when they fail.**
`odbc/src/driver.rs:1183-1193`. `commit()?` returns before `set_autocommit(true)`. After a failed
COMMIT, for example a deferred-constraint violation, the connection stays in manual-commit mode.
The session believes the transaction is over, so later statements silently open an implicit
transaction that is never committed and is lost on disconnect. Fix: always try
`set_autocommit(true)` after the commit or rollback attempt, then return the first error. This
can share one helper with `rollback`.

## Checked, no defect

- ODBC: Proxy/Decorator `PublishedStatement` and `cancel_running`. The publish/withdraw lock
  ordering is sound. An abandoned catalogue read is dropped by `Session::after_work`
  (`is_abandoned`) before any further call.
- `hdbc()` duplicate-handle trick, `info_text` and `string_attribute` buffer growth,
  `catalogue_rows`, `index_rows`, `group_foreign_keys` and `group_indexes` ordering,
  `touches_files` for imported connection strings, masked rendering.
- `parse_value` keeps unparsable text. `to_parameter` covers every Value variant.
- SQLite: `guarded` (busy timeout, interrupt, foreign-key restore after a script stopped early),
  change count for DDL via `total_changes`, the page-at-a-time cursor releasing the read lock,
  `describe_columns` origins and key sizes, the AUTOINCREMENT token check, PRAGMA identifiers
  quoted through the dialect.
- DuckDB: cursor teardown order (rows before the boxed statement before the connection),
  Count-column detection with RETURNING, UUID HUGEINT flip, TIME `24:00:00`, interval and decimal
  conversion (duckdb-rs `Decimal::from_chunk` does not panic), cascade rebuild order and FK
  rename, sequence naming and quoting, `index_columns` parsing.
- The DuckDB dialect uses the standard `error_scope`. With no savepoints, a skip-rows import runs
  in autocommit, so an aborted-transaction state cannot arise.

## Files left

None (test files skipped by brief).

## Resolution

Fixed with tests: an ODBC error on a dead connection becomes 08S01; commit and rollback always restore autocommit; multi-row VALUES follows the ODBC back end; SQLite search folds Unicode; SQLite keeps no row cursor for statements with parameters.
