# Audit: Providers: drivers and dialects (cycle 14)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 14: provider drivers and dialects

Scope read: `crates/providers/*/src/{driver,dialect,keys,value(s),tap,lib,provider}.rs` and
`crates/vendor/tiberius/src/tds/stream/token.rs` (`wc -l`: 14,159 lines in total).

- Read in full: postgresql driver.rs (1-759), value.rs (1-745), dialect.rs (1-274), lib.rs (1-290);
  mysql driver.rs (1-771), keys.rs (1-87), value.rs (1-338, the non-test code), dialect.rs (all
  non-keyword lines 1-518), lib.rs (1-345); sqlserver driver.rs (1-1300), values.rs (1-339),
  tap.rs (1-339), provider.rs (1-792), dialect.rs (all non-keyword lines 1-549), lib.rs;
  vendored tiberius token.rs (1-294); odbc driver.rs (1-999); oracle driver.rs (1-1022),
  provider.rs (225-360); sqlite driver.rs (1-830); duckdb driver.rs (1-919).
- Only grepped (signatures, `format!`, literals, timeouts, unwrap): odbc dialect.rs and lib.rs;
  oracle dialect.rs (lines 20-60 and 170-210 read), oracle provider.rs 1-224, oracle lib.rs;
  sqlite dialect.rs (80-130 read) and lib.rs; duckdb dialect.rs and lib.rs. Keyword lists were
  skipped, and so were the test modules of value.rs and the dialects.

Fixes from earlier cycles that I checked and found correct: the PostgreSQL `E''` literal for
values that hold a backslash (dialect.rs:239-245, tested), the bytea escape literal, the MySQL
side connection for key sizes (keys.rs, bounded at 1024 entries), the ODBC client-side deadline
(`bounded` + `published_statement`), the Oracle `bounded` deadline with the call-timeout grace
period and DPI-1067 marking the connection broken, the SQL Server describe now bounded by its own
timeout, ENVCHANGE events moved to a structured target, and the malformed inet/array guards in the
PostgreSQL decoder.

## Summary: 0 alta, 4 media, 3 bassa

### [MEDIA] SQL Server: the TDS tap formats every row with `Debug` and then throws the text away

`crates/vendor/tiberius/src/tds/stream/token.rs:104,112,119` and
`crates/providers/sqlserver/src/tap.rs:160-166,180-187`

**What is wrong:** `TdsTap::enabled` accepts every event whose target starts with
`tiberius::tds::stream`. That target is the module of `token.rs`, so it covers the DONE events
and also `event!(Level::TRACE, message = ?return_value)` for every ROW and NBCROW token and for
every COLMETADATA token. No `max_level_*` tracing feature is set anywhere in the workspace, so
those TRACE events are compiled in. For each one, `TdsTap::event` runs `MessageVisitor`, whose
`record_debug` writes `format!("{value:?}")` of the whole `TokenRow` (every cell, including a
`varbinary(max)` or `nvarchar(max)` value) into a `String`. `classify` then discards the string
because it does not start with "Done with status".

**Failure scenario:** a `SELECT` of 1,000,000 rows, or an export that streams a table with large
blob columns. Each row costs a full Debug rendering, roughly doubling CPU time and adding one
transient allocation the size of the row (a 10 MB blob makes a string of about 30 MB). This
breaks rule 4 (speed and memory) on the hottest path of the engine.

**Fix:** in the vendored tiberius, emit the DONE, DONEPROC and DONEINPROC events on a dedicated
target (for example `tiberius::tds::done`) with structured fields (`has_count`, `rows`), as was
already done for ENVCHANGE. Make `enabled` match the three exact targets only, and read the count
from the field instead of parsing the Display text. The fragile text parsing in `classify` goes
away with it. Add a test that a ROW event on the token target reaches no visitor.

### [MEDIA] SQL Server: a timed-out or stopped optional describe resets the user's session

`crates/providers/sqlserver/src/driver.rs:391-431` together with `:280-284` and `:286-288`

**What is wrong:** `describe_uncached` runs `sp_describe_first_result_set` through `execute`, with
a timeout of `DESCRIBE_TIMEOUT_SECONDS` and the user's Stop token. When it times out or is
stopped, `execute_partial` calls `drop_client()`, which shuts the socket down and sets
`session_reset` (or `transaction_lost`). The describe is skipped while a transaction is open
(line 366-367), so the outcome is `session_reset`. The user's statement has already succeeded,
but the session loses its temporary tables and SET options. The next command then shows "The
connection was reset after a cancelled or timed-out command", for a command that was never
cancelled.

**Failure scenario:** the user creates `#work`, then runs `SELECT * FROM dbo.big` while another
session holds Sch-M on `dbo.big` for more than 10 s after the SELECT finished. The grid shows the
rows. The describe waits on the schema lock and times out, and the wire is dropped. The next
`SELECT * FROM #work` fails with "Invalid object name '#work'". Pressing Stop while the grid is
being described does the same.

**Fix:** keep the bound on the server side so the wire survives. Run the describe as one batch,
`SET LOCK_TIMEOUT <ms>; EXEC sp_describe_first_result_set …; SET LOCK_TIMEOUT <previous>` (read
`@@LOCK_TIMEOUT` first), so a lock wait ends with error 1222 and the connection is kept. Keep the
client timeout only as a much longer hard bound. On Stop during the describe, do not register the
socket shutdown: check the token before and after instead. Add a unit test that a failed
describe never sets `session_reset`.

### [MEDIA] MySQL: a timestamp with time zone is moved by today's UTC offset, not the offset at its own date

`crates/providers/mysql/src/dialect.rs:237-245`

**What is wrong:** `datetime_tz_literal` writes the UTC instant and adds
`TIMESTAMPDIFF(SECOND, UTC_TIMESTAMP(), NOW())`, the session zone's offset at the moment of
execution. With a named session time zone that has daylight saving time (`Europe/Rome`, or
`SYSTEM` on a server in such a zone), a value on the other side of the DST change is converted
with the wrong offset and is stored one hour off.

**Failure scenario:** the session time zone is Europe/Rome and the statement runs in July (+02:00).
The value `2024-01-15T10:00:00+01:00` (09:00 UTC) is written as 11:00 local, but on 15 January
Rome was at +01:00, so the correct value is 10:00. Grid edits, generated INSERT scripts and data
copies into a DATETIME or TIMESTAMP column all store the wrong time silently.

**Fix:** convert in the server with the zone's rules where it can:
`COALESCE(CONVERT_TZ(CAST(<utc literal> AS DATETIME(6)), '+00:00', @@session.time_zone), <current
arithmetic fallback>)`. `CONVERT_TZ` handles DST for named zones when the zone tables are loaded,
and returns NULL when they are not, which selects the fallback. An alternative for the TIMESTAMP
range is `FROM_UNIXTIME(<epoch>)`, which uses the session zone's rules. Document the remaining
fallback and add a test of the generated SQL.

### [MEDIA] ODBC: key lookups run on unpublished statements that Stop and the deadline cannot reach

`crates/providers/odbc/src/driver.rs:346,359-362,430-439,485-503,521`

**What is wrong:** the client-side deadline (`bounded`) and Stop work by calling `SQLCancel` on
the statement published in `running`. These catalogue calls bypass that:

- `read_table_keys` (reached through `attach_origins` from `read_result_set` on every run, and
  from the fallback path of `open_cursor`) allocates with `connection.preallocate()` and not with
  `published_statement`. Its `SQLPrimaryKeys` calls are never published and get no
  `SQL_ATTR_QUERY_TIMEOUT`.
- In `open_cursor`, `*self.running.lock() = None` (line 346) clears the published handle before
  `describe_result` and the fallback `attach_origins`, so during that window `cancel_running`
  finds nothing at all.

When the deadline fires during a key lookup, `SQLCancel` goes to the main statement, or to
nothing. The catalogue call keeps waiting, and the command exceeds its timeout without limit.

**Failure scenario:** an ODBC source whose metadata calls are slow or blocked (a remote driver
behind a link, a catalogue locked by DDL in another session). The user's query returns in 1 s,
then `SQLPrimaryKeys` blocks. The configured 30 s timeout never triggers, and Stop does nothing.

**Fix:** give `read_table_keys` and `apply_origins` the `options` and allocate each catalogue
statement through `self.published_statement(options)`, as `origins_before_execution` already
does. Do not clear `running` in `open_cursor` until the origins have been attached. That gives
one rule, owned by `published_statement`, for every statement the command executes.

### [BASSA] MySQL key sizes: a refused side connection is retried on every result, under the cache lock

`crates/providers/mysql/src/keys.rs:40-73`

**What is wrong:**

1. When `Conn::new` fails (for example error 1226 when `max_user_connections` is reached, which
   is common for accounts limited to one connection), nothing is cached. Every later result that
   holds a key column tries a full TCP, TLS and authentication handshake again before its rows
   are read.
2. The handshake runs while `cache` is locked.
3. `tables` has one entry per key column, so `missing` holds duplicates. The
   `cache.len() + missing.len() > CACHE_LIMIT` check then overcounts, and each duplicate runs the
   `COUNT(*)` query again.

**Failure scenario:** an account with `max_user_connections = 1`. Every SELECT of a keyed table
attempts and fails one extra login, which the server counts as a failed connection, and the
query is slowed by that round trip.

**Fix:** deduplicate `missing`, for example with a `BTreeSet` or with sort and dedup. Remember a
failed side connection (an `Instant` of the last failure, with a backoff of about 60 s) and skip
the lookup meanwhile. Keep one lazily opened side `Conn` in the struct instead of opening one per
`fill`.

### [BASSA] SQL Server: the key size counts a column selected twice as two key columns

`crates/providers/sqlserver/src/driver.rs:490-498`

**What is wrong:** `key_sizes` adds 1 for every description row flagged
`is_part_of_unique_key`. When the same key column is selected twice (`SELECT id, id AS copy FROM
t`, or `SELECT *, id FROM t`), there are two visible rows with the same `source_column`, so a
one-column primary key is counted as size 2. `incomplete_keys` then judges the result as holding
only part of its key, and the grid refuses to edit it.

**Fix:** count distinct `source_column` values per (database, schema, table), for example with a
`HashSet<String>` per table. Add a duplicate-column case to
`a_description_maps_visible_columns_to_their_origin`.

### [BASSA] PostgreSQL: the per-connection relation cache has no bound

`crates/providers/postgresql/src/driver.rs:42,406-415`

**What is wrong:** `relations: HashMap<u32, Option<Arc<Relation>>>` gains one entry per relation
OID a result reads from, each holding every column of that relation. It is cleared only when a
statement without a result runs. A long session that browses many tables through queries (a
schema with thousands of partitions, or a script that SELECTs each table in turn) keeps them all.
Rule 4 asks for bounded caches; the MySQL key cache (1024) and the SQL Server describe cache (256)
are bounded.

**Fix:** clear the map when it passes a limit (for example 1024 entries), as the other providers
do, or keep it in a small LRU.

## Resolution

All 7 fixed, plus 3 found while completing the reading and the follow-ups: the vendored SQL Server driver reports DONE tokens as structured events, so rows are never rendered for the tap; the result description is bounded on the server and keeps the session; MySQL zoned times follow the session zone at the value's own date (and the zone is re-read after SET time_zone or sql_mode); ODBC catalogue calls honour Stop and the deadline, with a login timeout; MySQL key-size lookups use one remembered side connection; Oracle long text and binary literals (CLOB pieces, PL/SQL-built BLOBs) through one finish_literal_statement owner; per-connection databases and cursor capabilities declared per driver; a guard test keeps error codes unique.
