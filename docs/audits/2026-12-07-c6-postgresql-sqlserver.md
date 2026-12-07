# Audit: Providers: PostgreSQL and SQL Server (cycle 6)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 6: PostgreSQL and SQL Server providers, vendored tiberius patches

Files read completely (Read tool, line ranges):
- postgresql/src: driver.rs 1-688, value.rs 1-697, params.rs 1-313, lib.rs 1-289, util.rs 1-53, errors.rs 1-56,
  listener.rs 1-245, tls.rs 1-266, dialect.rs 1-259, plan.rs 1-226, scripter.rs 1-284, ddl.rs 1-143,
  catalog.rs 1-400, 400-800, 800-1016 (tests.rs is a test file, not audited)
- sqlserver/src: driver.rs 1-420, 420-840, 840-1229, tap.rs 1-347, values.rs 1-339, provider.rs 1-400, 400-792,
  credentials.rs 1-495, dialect.rs 1-521, catalog.rs 1-450, 450-900, ddl.rs 1-459, plan.rs 1-421,
  scripter.rs 1-206, util.rs 1-39, lib.rs 1-29
- vendor/tiberius (patched parts per its README): client/config.rs 20-219, client/tls_stream/rustls_tls_stream.rs 1-260,
  tds/codec/column_data/money.rs 1-29, tds/codec/token/token_env_change.rs 70-175 (+ fixed_len/var_len call sites)

Earlier fixes checked and still holding: function results not OUT parameters (`direction_of`, position 0 = Return);
`EntraSignIn` Proxy with renewal margin and 15 s timeout; exact money (vendored `money.rs`, both fixed and var-len
paths); PG < 10 gating (`gate_columns`, LATERAL sequence join); bounded LISTEN list with version counter;
tokenizer-based PG parameter scanning with `E''` escapes; safe `inet` / array decoding; single PG TLS module with
PKCS#1/SEC1 wrapping; late Stop drops the client before the next command; ENVCHANGE database order fixed;
replace-in-place with irregular spacing and leading comments.

## Summary: 0 alta, 3 media, 7 bassa

### [MEDIA] PostgreSQL: a failed `server_version_num` read is cached as 0 for the whole connection
`crates/providers/postgresql/src/driver.rs:67-84` (used by `catalog.rs:31-42, 300-308, 640, 819`, `scripter.rs:183`, `driver.rs:404`)

`server_version_num()` runs `SHOW server_version_num`; on any error it stores `Some(0)` and never asks again.
Errors happen on a live, healthy session, e.g. inside a transaction that has already failed
(`25P02 current transaction is aborted`), which the catalogue shares with the editor (`Session::with_reader`).
With 0 cached, every version gate takes the "pre-10" branch for the rest of the session.
**Failure:** user runs `BEGIN; SELECT 1/0;` then expands Routines on PostgreSQL 16. The first read fails and
caches 0. After ROLLBACK, `load_routines` keeps sending `... NOT p.proisagg AND NOT p.proiswindow`, columns
removed in PostgreSQL 11, so the Routines folder fails with "column p.proisagg does not exist" until reconnect.
`read_indexes` also loses the `indnkeyatts` filter (INCLUDE columns become key columns in the designer), and
identity/generated columns read as plain.
**Fix:** cache only a successful read (keep `None` on error and return 0 for that call), or read the version
once at connect time from the startup `server_version` parameter. Add a unit test for the cache rule.

### [MEDIA] SQL Server: a table-valued function is called as a scalar (`SELECT f(...)`)
`crates/providers/sqlserver/src/dialect.rs:211-220`, `catalog.rs:747-765`

`write_routine_call` writes `SELECT [s].[f](args);` for every function. Inline and multi-statement TVFs
(`IF`, `TF`, listed in the tree, `routine_type = FUNCTION`, `data_type = TABLE`) cannot be called that way.
**Failure:** in the object editor, "Open the call" / "Run" on a TVF gives
`Cannot find either column "s" or the user-defined function or aggregate "s.f"`.
**Fix:** when `return_type_name` is `TABLE` (information_schema reports it so), write
`SELECT * FROM [s].[f](args);`. Add a dialect test for both shapes and update the object-editor feature doc.

### [MEDIA] PostgreSQL `money` is always read with two decimals
`crates/providers/postgresql/src/value.rs:184-191`

The binary `money` value is an integer in the smallest unit of `lc_monetary`; the decoder always divides by 100.
**Failure:** a database with `lc_monetary = 'ja_JP.UTF-8'` (0 decimals) stores 1000 yen as 1000 and the grid
shows `10.00`; one with a 3-decimal currency (`ar_BH`) shows 1.000 BHD as `10.00`. Exports and copies carry the
wrong amount. (The comment acknowledges the assumption; it is a wrong result, not a display choice.)
**Fix:** learn the scale once per connection (e.g. `SELECT 1::money::text` and count fractional digits, cached
like the server version, refreshed when `SET lc_monetary` runs) and pass it to the decoder; or read money
columns as text. Test with 0, 2 and 3 decimals.

### [BASSA] Comments name the earlier drivers of the earlier implementation
`postgresql/src/value.rs:186` ("what the PostgreSQL client library assumed"), `postgresql/src/params.rs:2` ("as the PostgreSQL client library accepted"),
`postgresql/src/lib.rs:48` ("named as the PostgreSQL client library named them"), `sqlserver/src/driver.rs:39` ("the SQL Server client library's default"),
`sqlserver/src/provider.rs:32, 241, 254` ("the SQL Server client library").

CLAUDE.md rule 2: the guard list in `crates/gogosql-core/tests/no_tool_references.rs` already bans the other
libraries of the earlier earlier version (several third-party library names), so these slipped through.
**Fix:** describe the behaviour ("the saved-connection spelling", "the usual 15 s login timeout",
"`host\\instance,port` data-source form") and add the two library names to the guard list.

### [BASSA] Catalogue grouping and type-spelling helpers duplicated in both providers
`postgresql/src/catalog.rs:844-903` (`ForeignKeyRow`, `group_foreign_keys`, `group_indexes`),
`sqlserver/src/catalog.rs:440-552` (`format_declared_type`, `group_foreign_keys`, `group_indexes`, tuple row type)

`gogosql_data::information_schema` already owns `ForeignKeyRow`, `group_foreign_keys`, `IndexRow`,
`group_indexes` and `format_declared_type(&DeclaredType)` with the same logic. Rule 5 (one place owns the rule):
a fix in one copy (e.g. the max/length rules) will not reach the others.
**Fix:** use the shared types and functions; build a `DeclaredType` in the SQL Server reader; delete the copies
and their duplicated tests.

### [BASSA] SQL Server parameter rewriting uses its own hand-written scanner
`crates/providers/sqlserver/src/driver.rs:671-763`

PostgreSQL rewrites `@name` through the shared tokenizer (`gogosql_sql::tokenizer`, cycle 3), and cycle 5 moved
the MCP guard onto one lexer; SQL Server still walks `chars` with its own rules for strings, brackets, quotes and
nested comments (and allocates a `Vec<char>` of the whole text). Two lexers for the same dialect can disagree
(e.g. on `N'…'` or unterminated text). **Fix:** tokenize with `SqlServerDialect::instance().splitter_options()`
and rewrite `Word` tokens starting with one `@`, as `postgresql/src/params.rs` does; keep the existing test.

### [BASSA] Vendored tiberius panics when the system has no root certificates
`crates/vendor/tiberius/src/client/tls_stream/rustls_tls_stream.rs:165-172, 238, 256`

In the patched `TrustConfig::Default` branch (Encrypt on, TrustServerCertificate off, no CA file, no pin),
`with_native_roots` does `load_native_certs().expect(...)` and `assert!(!roots.is_empty())`. On a minimal Linux
without a CA bundle, connecting panics; the task runner's `catch_unwind` turns it into a failure whose text is a
raw panic message, with no error code. **Fix:** in the vendored file return `Error::Tls("no system root
certificates were found; set a CA file or pin the certificate")` instead of `expect`/`assert`, and list the
change in `crates/vendor/tiberius/README.md`.

### [BASSA] Entra `expires_in` can overflow `Instant` and panic
`crates/providers/sqlserver/src/credentials.rs:305-312`

`now + Duration::from_secs(lifetime)` panics on overflow. The authority URL is user-configurable, so an
answer with an absurd `expires_in` (e.g. `18446744073709551615`) crashes the connect task.
**Fix:** `now.checked_add(...)` with a cap (e.g. 24 h), plus a test.

### [BASSA] SQL Server: Script as CREATE of a `decimal`/`numeric` sequence loses its precision
`crates/providers/sqlserver/src/scripter.rs:78-85`

`TYPE_NAME(q.user_type_id)` gives `decimal` without precision; the script declares `AS decimal`
(= decimal(18,0)) while `MAXVALUE` is the original's (up to 38 digits). **Failure:** a sequence
`AS decimal(38,0)` scripts as `CREATE SEQUENCE … AS decimal … MAXVALUE 99999999999999999999999999999999999999`,
which fails with an out-of-range error. **Fix:** add `q.precision`/`q.scale` and write
`decimal(p,s)` / `numeric(p,s)`; extend `sequences_are_rebuilt_from_their_declaration`.

### [BASSA] LISTEN panel sends NOTIFY as interpolated text
`crates/providers/postgresql/src/listener.rs:153-156`

The payload is pasted into `NOTIFY "c", '…'` with only `'` doubled. With `standard_conforming_strings = off`
a backslash in the payload escapes the quote and breaks the statement (or turns the rest of the payload into
SQL on that connection). **Fix:** run `SELECT pg_notify($1, $2)` with the channel and payload as parameters
(no quoting at all), and test a payload with `\` and `'`.

## Resolution

All 10 fixed: the PostgreSQL version is read once at connect and a failed read is a coded error, never an old-server guess; SQL Server table-valued functions are called with SELECT * FROM; PostgreSQL money follows the session's currency scale; shared catalogue grouping and type spelling; parameter renaming through the shared tokenizer; the vendored TDS driver reports missing root certificates instead of panicking; capped Entra token lifetimes; decimal sequence precision; NOTIFY through pg_notify with parameters.
