# Audit: SQLite, DuckDB, ODBC, SSH tunnel, plugins (cycle 7)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 7: SQLite, DuckDB, ODBC, SSH tunnel, plugins

Scope: `crates/providers/sqlite`, `crates/providers/duckdb`, `crates/providers/odbc`, `crates/gogosql-tunnel`,
`crates/gogosql-plugins` (non-test sources). Files read completely:
sqlite lib (1-141), ddl (1-105), scripter (1-77), plan (1-53), dialect (1-246), catalog (1-565), errors (1-69),
driver (1-420, 420-823); duckdb lib (1-150), ddl (1-495), dialect (1-188), scripter (1-50), catalog (1-449),
driver (1-450, 450-885); odbc scripter (1-37), dialect (1-229), ddl (1-53), ffi (1-315), lib (1-353),
errors (1-29), driver (1-450, 450-895), catalog (1-439); tunnel lib (1-400, 400-705), socks (1-81),
ssh_config (1-180); plugins manifest (1-327), ui (1-271), host (1-400, 400-800, 800-1170), store (1-345),
lib (1-13). Also checked against duckdb-rs 1.20001 (`Value`/`ValueRef` variants, streaming execution) and
odbc-api 30.1 (`IntoParameter for String`), and `ansi::recreate_indexes` in gogosql-sql.

Cycle 3 fixes verified and holding: stored CREATE INDEX replay on rebuild (SQLite `sqlite_master.sql`, DuckDB
`duckdb_indexes().sql`, `Ddl_IndexRewrittenFromDesign` when rewritten), implicit SQLite FK targets resolved to
the parent key, view replacement checked through a temp view first, DuckDB streaming execution
(`stream_arrow` + `raw_query` reads chunk by chunk), DuckDB per-statement `run_streaming`, wide ODBC catalogue
reads (`ffi::catalogue_rows`), widened secret masking, splitter quote from the driver, ssh_config token
expansion / multi-hop ProxyJump / iterative glob, atomic plugin state and duplicate-id handling, getters that
take instead of clone. No regression found in them.

## Summary: 0 alta, 3 media, 6 bassa

### [MEDIA] SQLite: a "Load more" cursor left open holds the database's read lock indefinitely, blocking every other writer
`crates/providers/sqlite/src/driver.rs:663-702` (`open_row_cursor`), `90-110` (`SqliteCursor`)

The kept cursor is a stepped, never-reset statement. In SQLite that keeps a read transaction open on the
connection (a SHARED lock in the default rollback-journal mode, a pinned snapshot in WAL) for as long as the
grid offers "Load more", which can be hours. The session only closes it on its own next run
(`session.rs` `close_all_cursors`), so nothing bounds it.
Failure scenario: tab A runs `SELECT * FROM big` (more rows than the page) and leaves it. Tab B (its own
connection) or another process runs `UPDATE t …`: it waits the 30 s busy timeout and fails with
"database is locked"; in WAL mode checkpoints cannot complete and the -wal file grows without limit. DuckDB and
ODBC do not have this because their cursors are closed by any other command on the connection, but this
lock is visible across connections.
Fix: for SQLite, do not keep a live statement between pages: read ahead into the session buffer up to a bound
and reset the statement, or close it after an idle timeout and reopen with `LIMIT/OFFSET` (or keyset) paging;
at least document it in `docs/features` and offer closing. Add a test with two connections on one file.

### [MEDIA] ODBC: foreign keys whose driver reports no FK_NAME are merged into one key
`crates/providers/odbc/src/catalog.rs:219-250`

Rows of `SQLForeignKeys` are grouped by `FK_NAME` (`field(&row, 7)`), which the ODBC specification allows to be
NULL ("if not applicable to the data source"). Every key then has the name `""` and all of them are folded
into the first: its `columns` and `referenced_columns` collect the columns of every foreign key, while
`referenced_table` stays the first key's table.
Failure scenario: an Access/file driver or the SQLite ODBC driver; a table `order_line(order_id → orders.id,
product_id → products.id)` is shown in the designer as one key `(order_id, product_id) → orders(id, id)`, and a
designer save that touches the keys drops/creates that wrong key.
Fix: group by FK_NAME when present, otherwise start a new key whenever `KEY_SEQ` (column 9) restarts at 1 (or
the PK table changes); read KEY_SEQ to order the columns. Add a unit test of the grouping with NULL names.

### [MEDIA] ODBC: the pre-execution description of a kept cursor is outside Stop and the timeout
`crates/providers/odbc/src/driver.rs:397-414` (`origins_before_execution`), called at `748`

`open_row_cursor` first runs `connection.prepare(sql)`, `SQLNumResultCols`, four `SQLColAttribute`s per column
and one `SQLPrimaryKeys` per base table, on statement handles that are never published to `running` and get no
query timeout (only `published_statement` sets those). Drivers that describe a prepared statement by asking the
server (SQL Server's describe procedures, psqlODBC's parse/describe round trips, some drivers executing it) can
block there on a slow or locked server, and Stop does nothing until it returns; the command timeout does not
apply either.
Failure scenario: a query against a table under an exclusive lock; the user presses Stop and the tab keeps
spinning for as long as the driver waits on the lock in SQLPrepare/SQLNumResultCols.
Fix: allocate the prepare statement through `published_statement(options)` (so `SQLCancel` reaches it and the
timeout is set) and check `cancel` between the key lookups.

### [BASSA] DuckDB: TIME '24:00:00' is read as 00:00:00
`crates/providers/duckdb/src/driver.rs:391-397` (`time_from_micros`)

DuckDB's TIME range includes `24:00:00` (86 400 000 000 µs). `micros.rem_euclid(86_400_000_000)` folds it to 0,
so the grid shows `00:00:00`, and an edit of another column of that row writes the row back with the wrong
time (or a key comparison misses it).
Fix: when `micros == 86_400_000_000` return `Value::Text("24:00:00")` (as for other out-of-range values), or
reject only real overflows; add a test.

### [BASSA] DuckDB `stream_rows` materializes every row set after the first and throws it away
`crates/providers/duckdb/src/driver.rs:167-262, 710-718`

Once the batcher has been taken by the first row set, later statements of the batch go through the
non-streamed branch, which pushes every row into `fetched` (subject only to `max_rows`) and then discards it.
SQLite's `stream_batch` drains such results without keeping them (`while rows.next()…{}`).
Failure scenario: an export of `SELECT * FROM small; SELECT * FROM read_parquet('huge.parquet')` holds the whole
second result in memory for nothing (rule 4).
Fix: pass a "drain" mode to `run_statement` for row sets after the streamed one (read and drop each row), keep
the materializing path only for `run`.

### [BASSA] ODBC: two different errors share the code GGS-ODBC-0001
`crates/providers/odbc/src/lib.rs:216`, `crates/providers/odbc/src/errors.rs:12`

`Error_OdbcTargetRequired` (no DSN nor connection string) is stamped `GGS-ODBC-0001`, which is also the
`ERROR_CODE` every ODBC database failure gets from the translator (and what `docs/features/connections.md:260`
documents). A code must identify one error.
Fix: give the missing-target error its own code (e.g. `GGS-ODBC-0003`), update the test at `tests.rs:90` and the
feature document.

### [BASSA] SSH: the jump host's user fallback is dead code; `Include` in ~/.ssh/config is not read
`crates/gogosql-tunnel/src/lib.rs:639-642`, `crates/gogosql-tunnel/src/ssh_config.rs:180-220`

- `resolve` always fills an empty user with the local user (`lib.rs:396-398`), so
  `if jump_hop.user.is_empty() { jump_hop.user = hop.user.clone(); }` can never run. Remove it (rule 5) or
  decide which fallback is intended (OpenSSH uses the jump's own config User, else the local user, which is
  what happens today).
- `parse` ignores `Include` directives, so hosts defined in included files (`Include ~/.ssh/config.d/*`, a
  common layout) are not found and the tunnel connects to the literal alias with the wrong user/key. This is a
  gap under the project rule. Fix: expand `Include` (relative to `~/.ssh`, with glob patterns, depth-limited)
  inline while parsing; add a test.

### [BASSA] Plugins: a plugin id `plugins` turns its sidecar manifest into the state file
`crates/gogosql-plugins/src/store.rs:89-91, 195-202, 237-244, 61-73`

Installed modules are `<dir>/<id>.wasm` with the manifest at `<dir>/<id>.json`, and the store's state is
`<dir>/plugins.json`. `Manifest::validate` accepts the id `plugins`. Installing such a plugin writes its
manifest over `plugins.json` (then `save` writes the state over it again), and at the next start
`read_manifest(plugins.wasm)` reads the state file as the sidecar manifest: a module without a custom section
is listed as broken; `remove` deletes `plugins.json`.
Related: `prepare_install` always writes `<id>.wasm`, while `reload` also loads modules dropped in under other
names; reinstalling a plugin that was first dropped in as `a.wasm` leaves both, and after restart the older
`a.wasm` (sorted first) wins and the new version is listed as broken.
Fix: reserve the id `plugins` in `validate` (or move the state file to a name no id can take, e.g.
`.state.json`), and in `register` remove a previous module of the same id at another path.

### [BASSA] Comment in ffi.rs says text "follows the one odbc-api is built with", which is not the case on Linux
`crates/providers/odbc/src/ffi.rs:1-8`, `crates/providers/odbc/Cargo.toml:17-19`

odbc-api 30 is built without the `wide` feature on Linux, so its own calls (parameters, `col_name`,
`into_tables_cursor` arguments, connection string) are narrow there, while `ffi::text` uses the UTF-16 entry
points. Mixing is legal (the driver manager converts), so nothing breaks, but the module doc and the
Cargo.toml comment ("UTF-16 text where the driver manager supports it (Windows, unixODBC)") describe a build
that is not the actual one. Either enable `wide` for unixODBC so all text is UTF-16 (narrow text on unixODBC is
the client code page, not guaranteed UTF-8), or correct both comments.

## Resolution

All 9 fixed: SQLite Load more pages on a fresh statement and holds no lock between pages (test with a concurrent writer); unnamed ODBC foreign keys kept apart; ODBC cursor description honours Stop and the timeout; ODBC text is UTF-16 end to end; DuckDB 24:00:00 and streamed later row sets; distinct ODBC error codes; ssh_config Include; the plugin id `plugins` reserved and stale copies removed.
