# Audit: Providers: PostgreSQL and SQL Server (cycle 18)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 18: PostgreSQL and SQL Server providers

Scope: `crates/providers/postgresql/src` (driver 1-769, lib 1-291, catalog 1-934, value 1-745, params 1-313,
util 1-53, errors 1-80, dialect 1-274, ddl 1-183, scripter 1-284, listener 1-251, tls 1-266, plan 1-226;
`tests.rs` not read, test-only) and `crates/providers/sqlserver/src` (driver 1-1399, tap 1-260 (rest tests),
values 1-339, provider 1-620 (rest tests), catalog 1-811, scripter 1-229, ddl 1-320 (rest tests),
dialect 1-252 (keyword table and tests skimmed), plan 1-297 (rest tests), credentials 1-373 (rest tests),
util 1-39, lib 1-29). Everything in the area was read.

## Summary: 1 alta, 6 media, 6 bassa

### [ALTA] PostgreSQL: values of types without a decoder are shown as raw binary wire bytes
`crates/providers/postgresql/src/value.rs:129-139`, `:161-251`

Every result column is fetched in the binary format (`query_raw`), and `decode_value` returns `None` for any
type it does not list; `fallback` then interprets the *binary* representation as UTF-8 text (or bytes).
Types hit: the anonymous `record` (`SELECT ROW(1,'a')`, `SELECT t FROM t` through a sub-select, `array_agg(ROW(...))`),
all `reg*` types (`regclass`, `regtype`, `regnamespace`, `regprocedure`, `regrole`; only `REGPROC` is decoded),
geometric types (`point`, `box`, `circle`, `line`, `lseg`, `path`, `polygon`), `tsvector`/`tsquery`, `pg_lsn`,
`int2vector`/`oidvector`, `txid_snapshot`, `bit` inside unknown extensions, etc.
Scenario: `SELECT 'pg_class'::regclass, oid::regclass FROM pg_class` shows `\0\0\x04\xeb`-style garbage (or a hex
blob), and an export or copy writes that garbage; `SELECT point(1,2)` shows 16 bytes of IEEE doubles as text.
This is wrong data, silently.
Fix: decode `RECORD` with the field oids the binary form carries (`decode_composite` already skips them at
`at + 4`; resolve with `Type::from_oid`, text fallback for unknown oids); decode `REG*` as their oid (or better,
resolve the name); decode geometric types and `pg_lsn`; for any remaining unknown non-text type, re-run the
column through text (e.g. fall back to the simple protocol / `::text`) instead of reinterpreting binary bytes.
Add unit tests with real binary samples.

### [MEDIA] SQL Server: indexes with INCLUDE columns are read as plain indexes, losing the included columns
`crates/providers/sqlserver/src/catalog.rs:340-358`

The doc comment says indexes "with included columns or a filter" are left out, but the query only filters the
*rows* (`ic.is_included_column = 0`), not the index. An index `CREATE INDEX ix ON t(a) INCLUDE (b, c)` is returned
as `ix (a)`. The designer and the scripted CREATE TABLE (`scripter.rs:51-53` goes through `table_definition`)
then recreate it without `INCLUDE`, silently turning a covering index into a narrow one. PostgreSQL was fixed for
the same thing in cycle 6 (`indnkeyatts = indnatts`); SQL Server was not.
Fix: add `AND NOT EXISTS (SELECT 1 FROM sys.index_columns x WHERE x.object_id = i.object_id AND x.index_id =
i.index_id AND x.is_included_column = 1)` (or, better, carry the included columns in `IndexDefinition` and
script them), with a live test in the sqlserver area.

### [MEDIA] SQL Server: `CommandOptions::in_transaction` marks a server transaction open that never ends
`crates/providers/sqlserver/src/driver.rs:203-205`; caller `crates/gogosql-data/src/session.rs:1569-1574`

`execute_partial` sets `self.transaction_open = true` whenever the caller passes `in_transaction`. Only an
ENVCHANGE end-transaction token or `drop_client` clears it. The server-cursor path (`open_cursor`, and the fetches)
always passes `in_transaction: true`, and on SQL Server no transaction is begun (`cursor_needs_transaction` is
false), so no ENVCHANGE ever clears the flag. From then on:
- `run_partial` never describes results (`!self.transaction_open`, line 374): grid results lose their origin
  and are no longer editable for the rest of the session;
- after any Stop or timeout, `drop_client` turns it into `transaction_lost`, so the next command fails with
  "the server rolled back the open transaction" though none existed, and `is_alive` returns false.
Fix: stop deriving server state from the caller's hint; track `transaction_open` only from ENVCHANGE tokens
(they also cover BEGIN TRAN in user SQL) and, where needed, from `transaction_status`. Add a unit test that a
cursor-style call with `in_transaction: true` and no ENVCHANGE leaves the flag false.

### [MEDIA] PostgreSQL LISTEN thread starves while notifications keep arriving
`crates/providers/postgresql/src/listener.rs:180-200`

The inner `timeout_iter(250 ms)` loop only ends on a 250 ms gap or an error. On a busy channel (a NOTIFY at
least every 250 ms) it never ends: `arrived` grows without bound (the `MAX_NOTIFICATIONS` cap applies only in
`push_notifications`, after the loop), the UI never receives a single notification, and LISTEN/UNLISTEN orders
and the drop of the `PgListener` are never processed, so the connection and thread live on.
Fix: leave the inner loop after a deadline (e.g. 250 ms total) or a batch cap, push what arrived, then serve the
order queue; test with a fake iterator or a live test.

### [MEDIA] Both drivers ignore `CommandOptions::describe_source`
`crates/providers/sqlserver/src/driver.rs:369-377`; `crates/providers/postgresql/src/driver.rs:220`, `:289`

The option exists so that "catalogue reads, exports and the like run exactly the statement they were given"
(`gogosql-data/src/driver.rs:83-86`). SQL Server runs `sp_describe_first_result_set` after every parameterless
SELECT whatever the flag says (including internal queries such as `refresh_database`'s `SELECT DB_NAME()`,
`transaction_status`, MCP and compare reads), each one a round trip that may wait up to 10 s on a schema lock;
PostgreSQL issues a `pg_attribute` query per new relation oid for every result.
Fix: gate the description (`run_partial`) and `with_origins` on `options.describe_source`.

### [MEDIA] Server messages and row counts are collected without a bound
`crates/providers/sqlserver/src/tap.rs:51-62`, `driver.rs:318`; `crates/providers/postgresql/src/lib.rs:229-232`,
`driver.rs:551-552`

Every PRINT / RAISERROR-info / DONE token (SQL Server) and every NOTICE (PostgreSQL) of a batch is pushed into a
`Vec` with no cap, and on SQL Server every counted DONEINPROC becomes its own `DriverResult::Affected`. A
procedure looping a million times with `PRINT` or single-row inserts (NOCOUNT off) keeps millions of events and
results in memory and sends them all to the UI. Rule 4 (bounded buffers).
Fix: cap the kept messages (count the dropped ones and add one "n more messages" line), and fold consecutive
in-procedure counts into one total.

### [MEDIA] Driver-level errors and notices are unlocalized English with no GGS code
`crates/providers/sqlserver/src/driver.rs:121-130`, `:260-263`, `:1167-1183`;
`crates/providers/postgresql/src/driver.rs:534-541`, `:571-579`, `:68-70`

The connect timeout, the sql_variant panic message, "transaction rolled back after reset", the session-reset
notice and the PostgreSQL read-only refusal are hard-coded English strings (`GgsError::Database`/`other`), so an
Italian/German UI shows English text, and none carries a `GGS-…` code (CLAUDE.md: errors carry a code and a
localization key). The read-only refusal text is also duplicated in two places.
Fix: `GgsError::detailed(ErrorDetail::new(key).code("GGS-MSSQL-000n"/"GGS-PG-000n"))` with keys in all five
locale files; one helper for the PG read-only refusal.

### [BASSA] PostgreSQL routine signature fallback merges all overloads
`crates/providers/postgresql/src/catalog.rs:582-605`

Without an `oid` attribute or annotation (a node built elsewhere, e.g. from search), parameters are read for every
`specific_name` of that routine name, so overloads' parameters are concatenated with duplicate ordinals.
Fix: when more than one specific name matches, return the first overload only (or `None`), never the union.

### [BASSA] PostgreSQL activity query fails on servers before 10
`crates/providers/postgresql/src/lib.rs:267-276`

`backend_type` exists from PostgreSQL 10; the catalogue goes out of its way to support 9.x (`gate_columns`), but
the activity monitor errors there. Fix: gate on the version (drop the filter, or use `pid <> 0` style filter) –
`activity_query` would need the version or a version-neutral query.

### [BASSA] SQL Server: a transient description failure is cached for good
`crates/providers/sqlserver/src/driver.rs:410-420`

A lock timeout (error 1222) or any error during `sp_describe_first_result_set` is cached as `None` per statement
text, so that query's grid stays non-editable until DDL/USE clears the cache. Fix: cache only real answers, or
cache failures for a short time.

### [BASSA] SQL Server identity seeds beyond i64 are dropped
`crates/providers/sqlserver/src/catalog.rs:275-280`, `util.rs:13-27`

A `decimal(38,0) IDENTITY(10000000000000000000, 1)` column's seed does not parse into `i64`, so `identity` becomes
`None` and the designer/script recreates the column as a plain decimal that no longer generates keys.
Fix: keep the seed as text (or i128) in `ColumnIdentity`, or at least keep the identity with a default seed and
report a limitation.

### [BASSA] Entra authority is not required to be HTTPS
`crates/providers/sqlserver/src/credentials.rs:203-209`, `:357`

The authority is user-configurable; an `http://` value sends the signed client assertion (replayable for its
10-minute lifetime) in clear text. Fix: refuse a non-`https` authority with a configuration error.

### [BASSA] PostgreSQL silently replaces an invalid port with 5432; `"char"` decoded as Latin-1
`crates/providers/postgresql/src/lib.rs:110-116`; `value.rs:184`

A typo in the port connects to 5432 instead of failing (SQL Server reports it, `provider.rs:170-173`). And a
`"char"` byte above 127 is turned into a Latin-1 code point rather than read as the database encoding.
Fix: return a coded configuration error for an invalid port; decode `"char"` like text (`from_utf8_lossy`).

## Resolution

All 13 fixed: PostgreSQL types with no binary decoder are rendered as text by the server; the SQL Server transaction flag is set only by the server; SQL Server INCLUDE columns read, written and kept by the designer; identity seeds beyond 64 bits kept exactly; LISTEN runs in bounded rounds; describe_source honoured; server messages and row counts capped; driver-raised errors coded and localized; one overload per PostgreSQL routine signature, version-independent activity query, cached descriptions only for real answers, https-only Entra authority, invalid ports refused.
