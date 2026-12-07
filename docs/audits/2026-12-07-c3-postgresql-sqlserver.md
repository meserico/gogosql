# Audit: Providers: PostgreSQL and SQL Server (cycle 3)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 3: PostgreSQL and SQL Server providers (+ vendored tiberius patch)

Files read fully: every `*.rs` in `crates/providers/postgresql/src` (lib, util, errors, driver,
params, listener, value, dialect, plan, ddl, scripter, catalog; `tests.rs` skimmed by test list
only) and `crates/providers/sqlserver/src` (lib, util, driver, tap, values, credentials,
provider, dialect, ddl, scripter, catalog, plan). Vendored tiberius: README, the patched
`rustls_tls_stream.rs` in full, `config.rs`/`token_env_change.rs` patch sites, and
`column_data/money.rs`, `pre_login.rs` for reachability of panics. Unpatched tiberius files were
not read in full.

Earlier fixes checked: SQL Server reconnect keeps the current database (ENVCHANGE patch +
`config.database`), streaming via `StreamSink`, the leading-comment replace-in-place fix, the
`catch_unwind` around sql_variant panics, PG cancel draining after `max_rows`. They look correct.
The `pre_login.rs` encryption panic is not reachable (GoGoSql only sets `Required`/`Off`).

## Findings

**Summary**: 0 alta, 6 media, 6 bassa

### [MEDIA] SQL Server: a function's return value is read as an OUT parameter
`crates/providers/sqlserver/src/catalog.rs:554-562` (`direction_of`), used at `:830-845`; test at `:913-916`.
SQL Server's `INFORMATION_SCHEMA.PARAMETERS` reports a scalar or table-valued function's result as
a row with `ORDINAL_POSITION = 0`, `PARAMETER_NAME = ''`, `PARAMETER_MODE = 'OUT'` (`IS_RESULT = 'YES'`).
`direction_of` checks `Some("OUT")` before the position, so that row becomes
`RoutineParameterDirection::Out`. The test even asserts `direction_of(Some("OUT"), 0) == Out`.
`object_editor.rs::shown_parameters` and the debugger filter out only `Return`.
**What goes wrong:** open `dbo.fn_double(@v int)` in the routine editor. It shows an extra blank-named
parameter and writes `SELECT [dbo].[fn_double](<blank>, 42);`, which is the wrong number of
arguments. The return type is also lost.
**Fix:** position 0 always means `Return`, or read `IS_RESULT`. Fix the test. The function is
also an exact copy of `gogosql_data::information_schema::direction_of` (rule 5): keep one shared
helper.

### [MEDIA] SQL Server + Entra ID: reconnecting after Stop or a timeout reuses an expired access token
`crates/providers/sqlserver/src/provider.rs:448-451`; `driver.rs:101-130` (`connect` clones `self.config`), `:144-150`, `:902-905` (`is_alive`).
The AAD token is fetched once and stored in `Config` as `AuthMethod::AADToken`. Every later
reconnect (after Stop, a timeout, a sink failure or a `catch_unwind`) reuses that same `Config`.
**What goes wrong:** an Entra service-principal session is open for more than about 60–90 minutes.
The user stops a query, and the next command's transparent reconnect fails with login error 18456
(token expired). The session then looks broken although a fresh connect would work.
**Fix:** keep the `EntraCertificate` in the connection (or give the connection a token-provider
closure), and get a new token in `connect()` when Entra is used.

### [MEDIA] SQL Server: the Entra token request has no timeout and ignores Stop
`crates/providers/sqlserver/src/credentials.rs:312-321`.
`ureq::post` has no `timeout_global` set (ureq 3's default is none). `acquire_token` runs before
`SqlServerConnection::open`, so the connect's `CancellationToken` is never consulted. The rest of
the app sets explicit ureq timeouts (`map_tiles.rs:80`, `ai.rs:58`).
**What goes wrong:** a proxy or firewall silently drops packets to `login.microsoftonline.com`.
The connect task then hangs indefinitely and Cancel on the connect does nothing.
**Fix:** set `.timeout_global(Some(15s))` (matching `CONNECT_TIMEOUT`), and pass the cancel token
so it is checked before and after the request.

### [MEDIA] SQL Server `money` values above ~9×10^11 lose their last digits
`crates/vendor/tiberius/src/tds/codec/column_data/money.rs:8-15`; `crates/providers/sqlserver/src/values.rs:450-455`.
tiberius decodes the exact 64-bit scaled integer into an `f64` divided by 1e4. `money_to_text`
then rounds it back. That is exact only below 2^53 raw units, about 900 billion. The type goes to
about 922 trillion. The test in `values.rs:641` documents the limit instead of removing it.
**What goes wrong:** `SELECT CAST(123456789012345.6789 AS money)` shows the wrong final digits in
the grid, in exports and in copy, so the data is wrong.
**Fix:** tiberius is already vendored. Patch `money::decode` to return
`ColumnData::Numeric(Numeric::new_with_scale(raw_i64 as i128, 4))` (the type info still says
Money), mark it as a GoGoSql patch in the README, and drop `money_to_text`.

### [MEDIA] PostgreSQL < 10: the table designer and Script as CREATE fail, despite the version gating
`crates/providers/postgresql/src/catalog.rs:617-648` (`read_table_definition` joins `pg_catalog.pg_sequence` unconditionally); `scripter.rs:180-202` (`script_sequence`).
`gate_columns` and `server_version` exist exactly to support servers older than 10 (`attidentity`)
and 11 (`prokind`). But `read_table_definition` always joins `pg_sequence`, a catalogue added in
PostgreSQL 10, and so does `script_sequence`.
**What goes wrong:** on PostgreSQL 9.6, Design table, Script as CREATE on a table, and Script
sequence all fail with `relation "pg_catalog.pg_sequence" does not exist`.
**Fix:** below 100000, take the start and increment from the sequence relation itself
(`SELECT start_value, increment_by FROM <seq>`), or leave the LATERAL out and treat serials by
their `nextval(` default alone. Gate `script_sequence` the same way.

### [MEDIA] LISTEN/NOTIFY panel: the notification list is unbounded and cloned every frame
`crates/providers/postgresql/src/listener.rs:545-547` (`s.notifications.extend(arrived)` with no cap); consumer `crates/gogosql-ui/src/tools/pg_listen.rs:128-135` (clones `s.notifications` on every frame).
**What goes wrong:** a busy channel (for example a trigger that NOTIFYs per row during a bulk
load) adds thousands of entries per second. Memory grows without limit while the panel is open,
and every repaint deep-clones the whole list under the shared lock, so the UI slows to a crawl.
This breaks rule 4 (bounded caches, no per-frame allocation).
**Fix:** keep the list in a `VecDeque` bounded at a fixed cap (drop the oldest and count the
dropped ones), with a version counter. The UI copies it only when the version changes, or reads
it under the lock without cloning.

### [BASSA] PostgreSQL parameter and "plain read" scanners ignore backslash escapes in `E'…'` strings
`crates/providers/postgresql/src/params.rs:41-43, 204-207, 259-272` (`skip_quoted`).
The dialect enables `supports_escape_string_prefix`, but `skip_quoted` treats `\'` inside `E'...'`
as the end of the literal.
**What goes wrong:** with a bound `@p0`, the statement `SELECT E'it\'s @p0', @p0` gets the
`@p0` inside the string rewritten to `$1`. The rest of the text is then scanned as if it were
inside a string, so the real parameter is not rewritten. In `calls_a_function`, a call after
such a literal can be hidden, so a statement that writes is judged a plain read and cancelled at
`max_rows`.
**Fix:** when the quote is preceded by `E`/`e` (not part of an identifier), treat a backslash as
an escape. Better, reuse the shared tokenizer with the dialect's `SplitterOptions` instead of a
third hand-written scanner.

### [BASSA] PostgreSQL value decoder can panic on a malformed `inet` value; array dimensions can overflow
`crates/providers/postgresql/src/value.rs:342-345`: when `family == 2` but `len < 4`,
`addr[0..3]` indexes past the slice and panics. Decode is supposed to "never fail a whole result".
`value.rs:423-424`: `dims.iter().product()` can overflow (a panic in debug builds), and
`Vec::with_capacity(total)` can abort on an absurd header.
**Fix:** require `addr.len() == 4` (use `try_into::<[u8;4]>`), use `checked_mul` for the
product, and cap the capacity at `raw.len() / 4`.

### [BASSA] PostgreSQL TLS setup is duplicated, and client keys must be PKCS#8
`crates/providers/postgresql/src/lib.rs:85-151`: `tls_connector_for` repeats `tls_connector`'s
mode match word for word (rule 5).
`native_tls::Identity::from_pkcs8` rejects `BEGIN RSA PRIVATE KEY` (PKCS#1) and EC (SEC1) keys,
which the SQL Server side accepts (`credentials.rs:104-112`), and reports it as "not valid PEM".
A client certificate with an empty key path reads `""` and reports "The TLS file  could not be
read".
**Fix:** one builder function with the files applied on top. Convert PKCS#1/SEC1 to PKCS#8 (or
reuse `credentials::identity_from_pem`-style parsing), and allow the key inside the certificate
file as SQL Server does.

### [BASSA] SQL Server replace-in-place breaks `CREATE OR ALTER` written with irregular spacing
`crates/providers/sqlserver/src/dialect.rs:193-198`: `starts_with_ci(statement, "CREATE OR ALTER")`
matches only single spaces.
**What goes wrong:** a body starting `CREATE  OR ALTER PROCEDURE` or `CREATE\nOR ALTER ...`
becomes `ALTER  OR ALTER PROCEDURE`, which does not parse.
**Fix:** compare the first three significant tokens from the tokenizer that is already used.

### [BASSA] PostgreSQL catalogue asks for `server_version_num` again on every call
`crates/providers/postgresql/src/catalog.rs:29-34`, called from `load_routines` (`:279`),
`read_table_definition` (`:616`) and `read_indexes` (`:798`). One table definition therefore costs
two extra round trips, and every routine folder one. `PgConnection` already caches the version
(`driver.rs:535-552`), but the catalogue cannot reach that cache.
**Fix:** expose the cached version through the connection (for example in `ServerInfo` or a
driver accessor) and read it from there (rule 4).

### [BASSA] SQL Server: a Stop that lands just after a batch finishes poisons the next command
`crates/providers/sqlserver/src/driver.rs:186-193, 239, 259-261, 886-895`.
Two things can fire between the end of `block_on` and `cancel.unregister`: the registered
callback, or `cancel_handle` called by a session-level registration. Either one sets
`cancelled = true` and shuts down the socket while `client` stays `Some`. `cancelled` is reset
only in `connect()`.
**What goes wrong:** the user's next command fails on the dead socket with an I/O error. Because
the flag is set, it is reported as `Cancelled` for a command the user never stopped, and any
open transaction is marked lost.
**Fix:** after unregistering, check whether `cancelled` is set while the batch succeeded. If so,
`drop_client()` right away and clear the flag, so the next command reconnects cleanly and
reports the reset notice.

## Resolution

All 12 fixed: one shared routine-parameter direction rule (function results are not OUT parameters); Entra tokens renewed before expiry on every login (`EntraSignIn` Proxy) with a 15 s request timeout; exact `money` decoding (vendored TDS patch); PostgreSQL before 10 supported in the designer and Script as CREATE, verified live on a new optional `postgres96` server; bounded LISTEN/NOTIFY list; tokenizer-based parameter scanning; safe `inet`/array decoding; one TLS module with more key formats; late Stop no longer fails the next command.
