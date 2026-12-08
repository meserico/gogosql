# Audit: Providers: DuckDB and SQLite (cycle 18)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 18: DuckDB and SQLite providers

Scope: every non-test file in `crates/providers/duckdb/src` (catalog, ddl, dialect, driver, lib, scripter) and `crates/providers/sqlite/src` (catalog, ddl, dialect, driver, errors, lib, plan, scripter), read in full. Earlier findings for these crates (the SQLite cursor read lock, TIME 24:00, FLOAT widening, generated columns and collations on SQLite, FK without a column list, the view replace check, DuckDB streaming and index parsing) were checked and are fixed correctly.

## Summary: 1 alta, 2 media, 2 bassa

### [ALTA] DuckDB: generated columns are read as plain columns, and a rebuild turns them into ordinary stored columns
`crates/gogosql-data/src/information_schema.rs:851-900` (shared `table_definition`, used by `DuckDbCatalogHooks`), `crates/providers/duckdb/src/ddl.rs:479`

DuckDB supports `col AS (expr)` / `GENERATED ALWAYS AS (expr) VIRTUAL` columns. The DuckDB catalogue reads columns through the generic information-schema reader, which never sets `ColumnDefinition::computed_expression` or `is_computed_stored`. No DuckDB hook overrides this. As a result:
- The designer shows a generated column as a normal column, with no expression.
- Any rebuild (`rebuild_alone`, or `cascade_rebuild` for referencing tables) writes `CREATE TABLE` with that column as a plain column and copies its current values into it. The column silently stops being computed. The `.filter(|c| c.computed_expression.is_none())` in `cascade_rebuild` (ddl.rs:479) is dead code for DuckDB, because the field is never filled.
- Scenario: `CREATE TABLE t (a INT, b INT AS (a*2)); CREATE TABLE c (x INT REFERENCES t(a)...)`. Change a CHECK on `t` in the designer and press Apply. Afterwards `b` is a plain INTEGER: `UPDATE t SET a = 5` no longer changes `b`. The same happens to any table rebuilt by the cascade.

This is the same defect that was fixed for SQLite in an earlier cycle.

Fix: add a DuckDB hook that reads the generation expression. Use `duckdb_tables().sql`, the stored CREATE TABLE, parsed with `gogosql_sql::ddl_reader::read_stored_table` as SQLite does. Fill `computed_expression` for those columns (DuckDB generated columns are always VIRTUAL). Show them in the tree and details as SQLite does. Add a unit test that rebuilds a table with a generated column, and a test on a cascade dependent.

### [MEDIA] SQLite: a trigger declared on the table with different letter case is not captured, so a rebuild deletes it
`crates/providers/sqlite/src/catalog.rs:556-560`

The triggers that a rebuild re-creates are read with `WHERE type = 'trigger' AND tbl_name = $p0`. For a trigger, SQLite stores `tbl_name` exactly as written in its `ON` clause, not in the table's declared case. Table names are case-insensitive, so `CREATE TABLE Orders(...)` with `CREATE TRIGGER trg AFTER INSERT ON orders ...` is valid, but its row has `tbl_name = 'orders'`. That row does not match `'Orders'`, so the trigger is missing from `TableDefinition::triggers`. The rebuild drops the old table, which drops its triggers with it, and nothing re-creates the trigger. It is lost with no warning.

Fix: compare case-insensitively, `tbl_name = $p0 COLLATE NOCASE`, matching SQLite's identifier rules. Add a test that creates a table and a trigger written in different case, runs a rebuild and checks that the trigger is still there. Also check that `gogosql_sql::ddl::dependent_views` matches view bodies case-insensitively; it is outside this area.

### [MEDIA] DuckDB: a TIME_NS column (and any Arrow type the duckdb crate does not map) panics the driver and fails the whole query
`crates/providers/duckdb/src/driver.rs:78, 247, 271` → `duckdb-1.20001.0/src/row.rs` `value_ref_internal`

Every cell is read with `row.get_ref(index)`. The duckdb crate converts the Arrow column with a `match` that ends in `_ => unreachable!("invalid value: …")`. Its handling of `DataType::Time64(TimeUnit::Nanosecond)` is commented out, and `Interval` units other than MonthDayNano hit `unimplemented!`. GoGoSql already treats `LogicalTypeId::TimeNs` as a type it shows (`kind_of`, `type_name` "TIME_NS"), but reading one of its cells panics inside the driver. The task's `catch_unwind` (gogosql-core tasks.rs) turns the panic into a generic, uncoded failure. The whole result is lost, not just one column shown as text, and no test covers TIME_NS.

Scenario: `SELECT '12:34:56.123456789'::TIME_NS` fails the query instead of showing the time. Opening a table with a TIME_NS column fails the same way.

Fix: guard before reading rows. After prepare, if any column's logical type has no mapping in the crate, either vendor/patch the duckdb crate (add Time64 Nanosecond → `ValueRef::Time64(Nanosecond, v)`, as was done for tiberius, mysql and oracle), or report a coded, localized error that names the column type. Patching is preferred: `time_value(unit.to_micros(v))` already handles the value. Add a driver test for TIME_NS.

### [BASSA] "Values were not supplied for the parameters" is an uncoded English string, duplicated in both drivers
`crates/providers/duckdb/src/driver.rs:635-638`, `crates/providers/sqlite/src/driver.rs:618-621`

GoGoSql writes this error itself, not the engine. It is built with `GgsError::database(format!(...))` in English, has no `GGS-` code and no localization key, and the same text is copied into two drivers. This breaks the rules "errors carry a code and a localization key" and "every visible string is localized".

Fix: add one shared error in `gogosql-data`, for example a `GgsError` variant or helper with a code such as `GGS-DAT-nnnn` and an `Error_MissingParameters` key in all five language files. Both drivers, and any other driver with the same check, call it.

### [BASSA] SQLite `stream_rows` ignores the command timeout for lock waits and never puts back an interrupted script's foreign-key setting
`crates/providers/sqlite/src/driver.rs:702-721`

`run_streaming` sets `busy_timeout` from `options.timeout_seconds` and calls `settle_foreign_keys()`. `stream_rows`, used for exports and copies, does neither. A stream that waits on a locked file waits the fixed 30 s busy timeout regardless of the command timeout. The CancelWatch still interrupts it, but only after the full timeout. A pending `restore_foreign_keys` is also not applied when a stream ends a transaction left open by a script.

Fix: move the per-run setup and teardown (busy timeout, watch, settle, timeout/cancel mapping) into one helper that both entry points use, rather than keeping two copies that can drift apart.

## Resolution

All 5 fixed: DuckDB generated columns survive rebuilds; SQLite rebuilds keep triggers whose ON clause spells the table in another case; DuckDB TIME_NS values read at nanosecond precision through a vendored, patched driver; one coded missing-parameters error (GGS-SES-0011); SQLite streams share the lock-wait and foreign-key restore helper.
