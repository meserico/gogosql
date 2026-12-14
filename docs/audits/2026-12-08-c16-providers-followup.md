# Audit: Providers and vendored drivers, follow-up (cycle 16)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 16: providers and vendored patches (cycles 14-15 changes)

Scope: `git diff 577ecd7~1 HEAD -- crates/providers crates/vendor` (25 files). Read the full diffs
of mysql (dialect, driver, keys, lib, tests), sqlserver (driver, tap), odbc (driver, ffi), oracle
(dialect, catalog), postgresql (driver, errors), duckdb (ddl, dialect, driver, lib), sqlite
(dialect, lib), vendor/mysql `conn/mod.rs`, vendor/tiberius `token_done.rs` and `stream/token.rs`,
plus the surrounding code they call (`Session::follow_dialect`, SQL Server `describe`/
`execute_partial`, ODBC `read_cursor`). Unchanged parts of these files were not re-read in full.

Checked and correct: SQL Server `Bound`/`drops_wire` (describe never drops the wire on Stop or a
server error; still skipped while a transaction is open, tracked by ENVCHANGE), `describe_batch`
(SET LOCK_TIMEOUT scoped to `sp_executesql`), distinct key-column counting, tiberius DONE target
with structured fields and the tap listening only to exact targets; ODBC nested published
statements (`previous` restored on drop), login timeout, `SQL_MAX_CONCURRENT_ACTIVITIES`;
vendored mysql session-tracking flag (sticky until taken, cursor-aware in the driver, picked up
after the cursor via `follow_dialect_after_cursor`); PostgreSQL relation cache bound and pg_cron
error (key present in all five locale files); DuckDB blob literal; Oracle `NUMBER(*, s)`;
Oracle CLOB pieces split on char boundaries.

## Summary: 0 alta, 1 media, 4 bassa

### [MEDIA] MySQL `SYSTEM` time zone resolved from an abbreviation picks the wrong tz rules
`crates/providers/mysql/src/dialect.rs:39-55` (`SessionZone::parse`), fed by
`crates/providers/mysql/src/lib.rs:322-334`.

When `@@session.time_zone` is `SYSTEM`, the name parsed is `@@system_time_zone`, which on Linux and
macOS is the *abbreviation* in force when mysqld started (`CET`, `CEST`, `EST`, `EDT`, `MST`...),
not an IANA name. `chrono_tz` accepts several of these as old-style tzdb zones with different rules:
`EST`, `MST`, `HST` are fixed offsets with no daylight saving; `CET`/`MET`/`EET` follow EU rules
but not the server's actual zone history. Scenario: a New York server started in January reports
`EST`; a zoned value `1969-07-20T20:17:00Z` (outside the TIMESTAMP range, so converted client-side)
becomes `15:17` (-05:00) instead of `16:17` (EDT, -04:00): a wrong value is written by a generated
INSERT/UPDATE or a filter. A server started in summer reports `EDT`/`CEST`, which do not parse, so
the same server gives different results depending on its start date.
Fix: for `SYSTEM`, do not trust `@@system_time_zone`; only accept IANA names containing `/` (or
`UTC`) and otherwise return `SessionZone::Unknown` (server-side offset fallback), or ask the server
for its current offset (`TIMEDIFF(NOW(), UTC_TIMESTAMP())`) and treat it as unknown-rules. Add a
unit test for `SessionZone::parse("SYSTEM", "EST")`.

### [BASSA] MySQL key-size side connection now stays open for the whole session
`crates/providers/mysql/src/keys.rs:22-27, 97-140`.

The side connection used for primary-key sizes is opened once and kept (`Side::conn`) for the life
of the `KeySizes` (one per session); before it was opened per lookup and closed. Every MySQL
session now permanently holds two server connections, which halves the headroom of accounts with
`max_user_connections` and keeps an idle connection that `wait_timeout` will kill (handled, but
logged as a warning each time). Fix: close the side connection after a lookup batch (or after an
idle interval, e.g. drop it when `look_up` finds it older than N seconds), keeping the
`refused_at` back-off.

### [BASSA] Dialect refresh on MySQL runs two round-trips and a spurious refresh on `SET NAMES`
`crates/providers/mysql/src/lib.rs:203-212, 315-334`.

`TRACK_DIALECT_VARIABLES` tracks `character_set_results`, which nothing in the dialect reads, so a
`SET NAMES`/`SET character_set_results` triggers a dialect re-read; and `dialect_for_connection`
issues two queries (`@@SESSION.sql_mode`, then `@@session.time_zone, @@system_time_zone`) where
one `SELECT @@SESSION.sql_mode, @@session.time_zone, @@system_time_zone` suffices. The SET also
replaces the server's default tracked list (`autocommit`, `character_set_*`), silently changing
what the server reports. Fix: track only `time_zone,sql_mode` and merge the two queries into one.

### [BASSA] Oracle large-BLOB rewrite scans past comments
`crates/providers/oracle/src/dialect.rs:35-60` (`large_blobs_in_plsql`).

The scanner tracks `'` and `"` quotes but not `--` / `/* */` comments, so an apostrophe inside a
comment of the statement (e.g. a generated header `-- row's key`) flips the quote state and the
`/*ggs:blob*/HEXTORAW('` marks after it are not rewritten: the statement keeps a >2000-byte RAW
literal and fails with ORA-01465/ORA-01704. Fix: skip comments the same way as quotes (or reuse the
dialect's `SplitterOptions` lexer), with a test containing a quoted comment before the value.

### [BASSA] SQLite URI in-memory databases are not recognised as per-connection
`crates/providers/sqlite/src/lib.rs:112-118` (`database_is_per_connection`).

Connections are opened with `SQLITE_OPEN_URI` (`driver.rs:55`), so `file::memory:` or
`file:name?mode=memory` (without `cache=shared`) are private in-memory databases, but the check only
matches the Memory mode, an empty source and the literal `:memory:`. A second connection to such a
source opens a different, empty database (e.g. a private copy/compare target sees no tables).
Fix: also treat a `file:` URI whose path is `:memory:` or whose query has `mode=memory` without
`cache=shared` as per-connection; add tests.

## Resolution

All 5 fixed: MySQL SYSTEM zones given as abbreviations are treated as unknown, and out-of-range values are converted by the server through a same-calendar year; the key-size side connection closes after a minute idle; session tracking covers only the variables the dialect reads, read in one query; the Oracle long-BLOB scanner skips comments; SQLite URI in-memory sources are recognised as private to their connection.
