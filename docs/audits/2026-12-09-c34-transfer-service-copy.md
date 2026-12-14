# Audit: Transfer: service and database copy (cycle 34)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 0 alta, 3 media, 2 bassa

Area A5, cycle 34: gogosql-transfer, gogosql-tunnel, gogosql-plugins. Read-only, no builds.

## Findings

### M1 (MEDIA): `is_row_error` treats SQLSTATE `HY000` as fatal, but MySQL and many ODBC drivers report ordinary row errors with it
- `crates/gogosql-transfer/src/service.rs:1632`: `!matches!(state.as_str(), "HYT00" | "HYT01" | "HY000")`.
- MySQL: `crates/vendor/mysql/src/error/mod.rs:31` falls back to `HY000`, and the server itself sends `HY000` for common data errors. For example, 1366 "Incorrect integer value" in strict mode and 1364 "Field doesn't have a default value". `crates/providers/mysql/src/driver.rs:782-786` passes the state through unchanged.
- Scenario 1: CSV import into MySQL with "skip rows that fail". A row with `abc` in an INT column gets 1366/HY000. `is_row_error` returns false, so the whole import rolls back instead of skipping the row.
- Scenario 2: `table_probe` uses the same test (service.rs:1607). An ODBC driver that reports "no such table" as `HY000` (the SQLite ODBC driver does this) makes the probe an error instead of `None`. "Create target if missing" then fails, and so does Generic "drop and create" (`db_copy.rs:493-501`).
- Fix: keep the classification in one place, but base it on structure, not on `HY000`. Treat `HY000` as a row error unless `is_connection_lost()` is set (that check already runs first), or let providers map their own fatal codes to a structured kind.

### M2 (MEDIA): `family_of_engine` sends any unknown type containing "int" to BIGINT (`interval`, `point`, `int4range`…)
- `crates/gogosql-transfer/src/db_copy.rs:240`: the fallback `_ if has("int") => TypeFamily::BigInt` runs on a substring match. PostgreSQL `interval`, `point`, `int4range`/`int8range`/`tsrange`… and DuckDB `interval` all become BIGINT.
- Scenario: copying a PostgreSQL table with an `interval` column to SQL Server, MySQL or Oracle plans a `BIGINT` target column. Writing `'1 day'` into it then fails. Fake data (`crates/gogosql-ui/src/admin/fake_data.rs:239`) generates integers for an `interval` or `point` column, and PostgreSQL refuses them.
- Fix: match whole integer names only (`uinteger`, `usmallint`, `utinyint`, `int16`, `int32`, `int64`, `int128`…). Map `interval` explicitly (to Text, or to `INTERVAL` where the target has it) and let the rest fall to `Text(None)`. Add tests.

### M3 (MEDIA): Time of day loses its fractional seconds on MySQL targets
- `db_copy.rs:306`: `(F::Time, _) => "TIME"`. MySQL `TIME` has fractional-second precision 0, while timestamps get `DATETIME(6)` (line 307).
- Scenario: copying a PostgreSQL `time(6)` or SQL Server `time(7)` column to MySQL silently rounds `12:00:00.123456` to `12:00:00`.
- Fix: `(F::Time, E::MySql) => "TIME(6)"`, plus a test next to `types_cross_engines`.

### B1 (BASSA): derived/identity column names are matched by exact case in `TargetColumns::split`, but identity-insert detection ignores case
- `crates/gogosql-transfer/src/insertable.rs:205,208` compares with `==`. `db_copy.rs:957` and `service.rs:2482` compare identity columns with `eq_ignore_ascii_case`.
- Scenario: a copy in Append mode into an existing SQL Server or MySQL table. The mapping says `Total` but the catalogue stores the computed column as `TOTAL`. The column is not left out, and the INSERT fails on the computed column. This is an error, not data loss.
- Fix: one name comparison owned by `TargetColumns`, under the target dialect's `identifier_rules().same(..)`, used for both lists and for the identity probe.

### B2 (BASSA): multi-row `VALUES` is used for every Generic (ODBC) target
- `db_copy.rs:875`: `multi_row = !Oracle && !upsert`, so a Generic target gets `INSERT … VALUES (..),(..)` of 200 rows. Some ODBC back ends (Access/Jet, older Informix/DB2) reject a multi-row VALUES list, and the whole copy then fails.
- Fix: make multi-row a dialect or provider capability (Generic: off, or detected once), rather than a per-engine special case here.

## Checked, no problem
- db_copy: copy-into-source refusal; ConstraintGuard restores the session's previous state on every path; pump_blocks counts only committed rows and reports the writer's error first; Oracle `DROP` block escapes quotes; decimal clamping; `NUMBER(*,s)` and negative scale; IDENTITY_INSERT off on every path; side connection for writes and private connection for reads.
- service: partial-file discipline (`create_new` + rename; partial removed on error) for single export, folder, archive (`abort_file` + `set_len` cut) and single-file layouts; import ordering (refusals before "before" statements, after-statements always run, created table dropped on failure, ReplaceAll needs a transaction); rejected-rows file (consent, same-file check, removed when empty and created by the import); import values always bound; script plan, dependency ordering (cycle-safe), DROP order, data section cut back on a per-table failure.
- insertable: per-engine catalogue probes (literals escaped by the dialect, SQLite `pragma_table_xinfo` argument order, MySQL/MariaDB generated-column flags).
- tunnel/lib.rs: known_hosts check (changed key refused, TOFU only when known_hosts is readable); jump credentials never sent to later hops; IPv6 jump parsing; timeouts; shutdown and join.
- plugins/host.rs: imports limited to `gogosql::` host functions, guest pointers bounds-checked, output and log caps, fuel sliced with cancel/deadline checks, query deadline watchdog, store limits (memory, tables, instances), module cache compared by bytes.
- plugins/store.rs install/register/remove and manifest id validation: safe alphabet with no path separators, reserved and device names refused. No path traversal through the id.
- sql_insert.rs (lines 1-260): Oracle one row per statement, terminators, qualified-name splitting.

## Files read
- crates/gogosql-transfer/src/db_copy.rs (full)
- crates/gogosql-transfer/src/service.rs (1-2890: all non-test code)
- crates/gogosql-transfer/src/insertable.rs (60-260, the probes and rules; the header was only partly seen)
- crates/gogosql-transfer/src/formats/sql_insert.rs (1-260)
- crates/gogosql-tunnel/src/lib.rs (full)
- crates/gogosql-plugins/src/host.rs (1-960)
- crates/gogosql-plugins/src/store.rs (install/register/remove, 282-375)
- crates/gogosql-plugins/src/manifest.rs (validate, 145-170)

## Files left (not read in full; context limit)
- gogosql-transfer: copy.rs, endpoint.rs, catalogue.rs, colors.rs, lib.rs, registry.rs, errors.rs, encoding.rs, saved.rs, spool.rs, format.rs, inference.rs, text.rs; formats/{mod,markdown,sheet_stream,html,xml,csv,inference-free fixed_width,excel,json,ods,parquet}.rs; sql_insert.rs 260-391; service.rs tests 2890-3031
- gogosql-tunnel: socks.rs, ssh_config.rs
- gogosql-plugins: lib.rs, errors.rs, ui.rs, the rest of manifest.rs and store.rs, host.rs 960-1462 (describe + tests)

## Resolution

Fixed with tests: whether an error ends a statement or the session is the dialect's rule (ErrorScope; MySQL HY000 row errnos and ODBC HY000 are row errors), used by skip-row imports and table probes; engine types are matched by whole word; MySQL time of day is TIME(6); column names are compared under the dialect's column rule (case-insensitive on MySQL and MariaDB); multi-row VALUES is a dialect capability (off on Oracle and ODBC). The rest of the area carries over.
