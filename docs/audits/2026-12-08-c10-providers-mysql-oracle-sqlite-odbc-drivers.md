# Audit: Providers: MySQL, Oracle, SQLite, ODBC drivers (cycle 10)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 10: providers B (MySQL/MariaDB, Oracle, SQLite, ODBC, vendored mysql)

Read in full: mysql/src/driver.rs (1-729), value.rs (1-531), lib.rs (1-345), the vendored
`crates/vendor/mysql` patch (`io/mod.rs` `set_timeouts`/`socket`, `conn/mod.rs` `set_timeouts`);
oracle/src/driver.rs (1-965); sqlite/src/driver.rs (1-847); odbc/src/lib.rs (1-353),
driver.rs (1-933), dialect.rs (1-226). Targeted reads: mysql/src/catalog.rs (320-460), plan.rs
(MariaDB analyze path), oracle dialect/catalog/scripter version handling,
`gogosql-abstractions/src/splitter.rs::for_dbms`, `gogosql-sql/src/lexer.rs::readings`.
Not read line by line: the catalogue/DDL/scripter/plan/tests files of the four crates beyond the
ranges above.

Cycle 5 fixes checked and still correct: the MySQL handshake bound (15 s read/write timeouts
lifted by the vendored `Conn::set_timeouts` in `connect_live`), the MariaDB `ANALYZE FORMAT=JSON`
path, Oracle 11g ROWNUM previews (`OracleDialect::for_version`), the ROWID error-offset remap
(`in_users_text`), long INTERVAL DAY TO SECOND shown as text, and generated columns keeping NOT NULL.
I checked the MySQL `NO_BACKSLASH_ESCAPES` handling through ODBC. It is safe: `SplitterOptions::mysql`
sets `backslash_depends_on_session`, so fail-closed checks read the text both ways.

## Summary: 0 alta, 2 media, 3 bassa

### [MEDIA] ODBC: the command timeout depends entirely on the driver, and a driver that refuses it fails every command
`crates/providers/odbc/src/driver.rs:222-226` (`published_statement`)

The ODBC adapter applies `CommandOptions::timeout_seconds` only through `SQL_ATTR_QUERY_TIMEOUT`,
and it treats a refusal as fatal with `.map_err(map_error)?`. The other adapters arm a
`CancelWatch` timer as well. ODBC arms none, although `cancel_handle` already provides `SQLCancel` on the
published statement.
- A driver that returns an error for the attribute (HYC00 "optional feature not implemented",
  which several file and desktop drivers do) makes every command with a timeout fail before it
  runs. MCP commands always set one (`gogosql-data/src/mcp_exec.rs:170`, `COMMAND_TIMEOUT_SECONDS`), and
  so do plan cleanups (`plan.rs:150`). Both are then unusable on such a driver, and so is any session
  with a command timeout set.
- A driver that accepts the attribute but ignores it, or replaces the value (01S02), never times out:
  nothing on the client side enforces the limit.

Fix: if setting the attribute fails, carry on without it, and wrap execution and fetching in
`CancelWatch::start(cancel, timeout, || SQLCancel(published))`, reusing the `RunningStatement` lock.
Translate the result with `timeout_error` the way MySQL and SQLite do. Add a unit test with a stub
or failing attribute, if the test harness allows it.

### [MEDIA] ODBC to Oracle 11g: previews and paging use FETCH FIRST, which the server rejects
`crates/providers/odbc/src/dialect.rs:67-68` (`row_limit_for`)

Cycle 5 changed the native Oracle provider to use ROWNUM before 12c. The ODBC dialect still maps any DBMS
named "oracle" to `TrailingFetchFirst`, both for `build_row_limited_select` and for `page_row_limit`.
The DBMS version is never read: `server_info` leaves it empty, with the comment "not exposed by
odbc-api". Through an Oracle ODBC driver to an 11g server, "Select rows" and paged reads fail
with ORA-00933.

Fix: read `SQL_DBMS_VER`. It is available through `SQLGetInfo` on the raw `hdbc()` handle, the same way
`set_read_only` already makes raw calls. Fill `ServerInfo` with it, and in `dialect_for_connection`
pass it to `for_dbms`. For Oracle below 12, return `None` (let `max_rows` trim the result) or the
ROWNUM wrapper from the Oracle dialect. This also removes the documented gap that the version is
left empty. Update `docs/features` for ODBC.

### [BASSA] Oracle: the command timeout bounds each round trip, not the command
`crates/providers/oracle/src/driver.rs:122-145` (`bounded`)

The doc comment says the call timeout is set "for its whole length". ODPI-C's call timeout
(`OCI_ATTR_CALL_TIMEOUT`) limits a single round trip, though. `stream_rows` (`:709-731`),
`read_rows` and a cursor page fetch 500 rows per round trip, so an export or a large read whose
fetches are each fast runs far past `timeout_seconds` and never times out. MySQL and SQLite apply
the limit to the whole run.

Fix: also arm a `CancelWatch` with `break_execution` for the full length, mapping its expiry to
`timeout_error`. Keep the call timeout as the hard bound for a hung round trip. Or, at the least,
correct the comment and the feature document.

### [BASSA] Oracle: the work of a PL/SQL block is left uncommitted when reading its implicit results fails
`crates/providers/oracle/src/driver.rs:270-297`, `:73-75`

`run_statement` runs the block with `execute_named` and then calls `statement.implicit_result()?`.
That call needs a 12.1+ client: with an 11.2 Instant Client it returns DPI-1050. An error there
returns through `?` after the block has already run. `execute` then never reaches its autocommit
`commit()`, so outside a transaction the block's DML stays pending: the user sees an error, and the
next successful statement commits that DML silently. Fix: in autocommit, commit (or explicitly
roll back) whenever `execute_named` succeeded, whatever happens later. Or skip `implicit_result`
when the client is older than 12.1 (`oracle::Version::client()`).

### [BASSA] MySQL: `design_column` is a test-only public wrapper with a misleading rule
`crates/providers/mysql/src/catalog.rs:351-358`

`design_column(r, is_mariadb, dialect)` passes `is_mariadb` as `quotes_defaults`, which is only true
for MariaDB 10.2.7 and later. Its only callers are the tests at `:523` and `:548`. The production path
(`read_design_columns`) calls `design_column_for` directly. Dead public API that encodes an
outdated rule: remove it and have the tests call `design_column_for` (CLAUDE.md rule 5: remove the
old path).

## Resolution

All 5 fixed: ODBC commands have a client-side deadline that calls SQLCancel when the driver refuses or ignores the query timeout; ODBC reads the server version so Oracle before 12c pages with ROWNUM through one shared rule; Oracle's deadline covers the whole command; a PL/SQL block whose implicit results fail is rolled back outside a transaction; the unused MySQL helper is removed.
