# Audit: SQLite, DuckDB, ODBC, SSH tunnel, plugins (cycle 3)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 3: SQLite, DuckDB, ODBC, tunnel, plugins

## Findings

**Summary**: 2 alta, 5 media, 8 bassa

Scope: `crates/providers/sqlite`, `crates/providers/duckdb`, `crates/providers/odbc`, `crates/gogosql-tunnel`,
`crates/gogosql-plugins`. Every non-test source file was read in full (lib, ddl, dialect, driver, catalog,
scripter, plan, errors, ffi; tunnel lib/socks/ssh_config; plugins lib/manifest/host/store/ui). The large test
files (`sqlite/src/tests.rs` 1727 lines, `duckdb/src/tests.rs` 1599, `odbc/src/tests.rs` 581,
`gogosql-plugins/tests/example_plugin.rs` 255) were skimmed by test name and grepped for the cases below, not
read line by line.

Earlier fixes checked and found correct: ODBC HY008 read as `Cancelled` (`stopped`), `SQLStatistics`/
`SQLColAttribute` encoding through `ffi::text`, DuckDB struct keys quoted (`quote_text`), the SQLite table
rebuild, the shared `CancelWatch`/`guarded`, the known_hosts refusal on an unreadable file, the plugin table
limit, the localized OK button, `export_limit` saturation, O(1) output accounting, the compiled-module cache,
and IPv6/port handling in `parse_jump`/`resolve`.

---

### [ALTA] A table rebuild recreates indexes from a lossy description: partial, expression and collated indexes are changed or dropped
`crates/providers/sqlite/src/catalog.rs:260-274`, `crates/providers/duckdb/src/catalog.rs:192-230, 350-389`,
used by `crates/gogosql-sql/src/ddl.rs:1601-1605` (`ansi::rebuild_table`)

The rebuild drops the table and recreates its indexes only from `modified.indexes`. That list comes from the
catalogue readers, and they keep only plain column names:
- SQLite `read_indexes` keeps the `x.key = 1 AND x.name IS NOT NULL` rows of `pragma_index_xinfo`. It ignores
  `pragma_index_list.partial`, the expression columns (name NULL) and the collation (`x.coll`).
- DuckDB `read_indexes` leaves out any index whose `sql` contains an expression (`index_columns` returns
  `None`). It also leaves out a quoted name with an escaped quote (`"a""b"`), because
  `quoted.find('"')` stops at the first quote.

Failure scenarios (SQLite): `CREATE UNIQUE INDEX ux ON t(email) WHERE deleted = 0` comes back as a full UNIQUE
index on `email`. The rebuild then fails as soon as two deleted rows share an email. If it succeeds, the
application can no longer insert rows that were valid before. `CREATE UNIQUE INDEX ux ON t(a, lower(b))` comes
back as `UNIQUE(a)`, a stronger constraint than the one declared. `COLLATE NOCASE` is lost silently.
DuckDB: every expression index is dropped by any rebuild (a CHECK/UNIQUE/FK change), and nothing reports it.

Fix: for indexes the design leaves untouched, replay the stored statement. On SQLite that is `sqlite_master.sql`
of the index, which is what is already done for triggers. On DuckDB it is `duckdb_indexes().sql`. Keep the
original SQL on `IndexDefinition` (or carry it beside the triggers in `TableDefinition`). Report an index the
designer cannot describe as a limitation instead of dropping it. Add tests for a partial, an expression and a
collated index surviving a rebuild.

### [ALTA] SQLite: a foreign key declared without a column list is read with the child's column as the target, and the rebuild writes it back wrong
`crates/providers/sqlite/src/catalog.rs:241-253`

`pragma_foreign_key_list` reports `to` as NULL when the key is declared as `REFERENCES parent` (implicitly the
parent's primary key). The reader substitutes `from`, the child's own column name:
`let to = opt_text_at(row, 3).unwrap_or_else(|| from.clone());`.

For `child(parent_id INTEGER REFERENCES parent)` with `parent(id INTEGER PRIMARY KEY)`, the design says
`REFERENCES parent(parent_id)`. Any rebuild of `child` (a type, nullability or CHECK change) recreates the table
with that key. SQLite then raises "foreign key mismatch" on every write to `child` and on every delete from
`parent`, and the rebuild's own foreign-key guard fails. Either the designer can never alter the table, or the
table is left unusable for writes if the guard is bypassed (foreign keys off). The detail pane also shows a
wrong "Referenced column".

Fix: when `to` is NULL, resolve the parent's primary-key columns (`pragma_table_info(parent)` where `pk > 0`,
ordered by `pk`). Alternatively, keep an empty `referenced_columns` and have the generator write `REFERENCES
parent` with no list. Add a test with the implicit form.

### [MEDIA] SQLite: saving an edited view drops it before creating it, outside a transaction, so a failing definition deletes the view
`crates/providers/sqlite/src/dialect.rs:76-85`, run by `crates/gogosql-ui/src/documents/object_editor.rs:54-72, 305-329`

`write_view_replace` returns `DROP VIEW IF EXISTS v;` followed by `CREATE VIEW v …`. `SaveRun::start` runs the
statements one by one in autocommit mode (`ExecutionOptions::default()`). If the new definition has an error (a
typo, a column that does not exist), the DROP is already committed and the view is gone from the database. Only
the editor text remains.

Fix: SQLite has transactional DDL, so wrap the pair (`SAVEPOINT ggs_view; DROP …; CREATE …; RELEASE ggs_view;`)
and roll back to the savepoint on failure. Another option is to validate first with `CREATE TEMP VIEW` under a
scratch name and drop that. Add a test that a failing save keeps the old view.

### [MEDIA] DuckDB `stream_rows` materializes the whole result before streaming it
`crates/providers/duckdb/src/driver.rs:166-231, 645-682`

`run_statement` always calls `stmt.raw_execute()`, which in duckdb-rs 1.20001 is `duckdb_execute_prepared`
(`raw_statement.rs:158-163`): a fully materialized result. Only after that does it read rows into the
`RowBatcher`. Exports, database copies and the "Copy as" stream of a large DuckDB table (or Parquet/CSV scan)
therefore hold the entire result in native memory first, which defeats the batching and breaks rule 4. The
cursor path already uses streaming execution (`stream_arrow`, `duckdb_execute_prepared_streaming`).

Fix: in the streaming branch, execute with the streaming API, as `open_row_cursor` does. Keep `raw_execute` only
for the change-count path.

### [MEDIA] "Add CHECK constraint…" / "Add UNIQUE constraint…" are offered on DuckDB (and ODBC) but generate `ALTER TABLE … ADD CONSTRAINT`, which DuckDB does not accept; on SQLite CHECK is disabled although the rebuild exists
`crates/gogosql-data/src/admin.rs:1705-1760`, `crates/gogosql-ui/src/admin/explorer_menu.rs:407-460`,
`crates/providers/duckdb/src/ddl.rs:142-145`

`add_check_constraint` returns `None` only for SQLite. DuckDB gets `ALTER TABLE t ADD CONSTRAINT ck CHECK (…)`,
and the menu entry is enabled because the probe returns `Some`. The DuckDB DDL generator itself says "DuckDB takes
CHECK and UNIQUE constraints only in CREATE TABLE" (`supports_constraint_changes() == false`), so the statement
always fails at run time. On SQLite the CHECK entry is disabled ("not available") although
`SqliteDdlGenerator::rebuild_table` can add a CHECK. That is a limit that should be built, and
`docs/features/object-explorer.md:239` documents it as missing.

Fix: route both entries through the provider's `DdlGenerator`. Read the table definition, add the constraint,
then call `generate_alter`, which rebuilds where `supports_constraint_changes()` is false. That works for SQLite
and DuckDB alike. Disable the entries with the reason for ODBC. Update the feature document.

### [MEDIA] ODBC catalogue names are decoded as strict UTF-8 from narrow 255-byte buffers; any failure silently drops the object
`crates/providers/odbc/src/catalog.rs:82-89, 112-125, 145-161`; `crates/providers/odbc/src/driver.rs:418`

`SQLTables`/`SQLColumns`/`SQLForeignKeys`/`SQLPrimaryKeys` rows come back as odbc-api `VarCharArray<128|255>`
(narrow `SQL_C_CHAR`). `text()` uses `as_str().ok().flatten().unwrap_or_default()`, so a name that is not valid
UTF-8 becomes `""`. This happens on Windows, where narrow data is in the ANSI code page (e.g. `Città` in cp1252),
and with a name cut mid-character at the buffer size. The empty name is then filtered out (`!name.is_empty()`).
The table disappears from the tree, `read_columns` keeps no column (the name comparison fails), and a key column
read as `""` makes `primary_key_columns` miss it. Earlier cycles moved `SQLStatistics` and the column attributes
to `ffi::text` (wide on unixODBC and Windows), but the catalogue functions were not moved.

Fix: read the catalogue rows through the same `ffi::text` path (wide entry points, `get_wide_text`). At least
decode lossily instead of dropping, and report truncation.

### [MEDIA] ODBC: a result opened as a kept cursor is never editable on drivers with one active statement per connection
`crates/providers/odbc/src/driver.rs:692-727` (`open_row_cursor`), `340-370` (`attach_origins`)

`open_row_cursor` calls `attach_origins` (one `SQLPrimaryKeys` per base table) while the cursor's statement is
still open with unread rows. The comment accepts that a single-active-statement driver (SQL Server without MARS,
for example) refuses the call, and then the whole result is reported as `describes_source = false`. Every result
that goes through "Load more" is therefore read-only in the grid on those drivers, although the same query run
without a cursor is editable. This is a limit the project rule says to build.

Fix: read the column sources and keys before executing, from a prepared statement (`SQLPrepare` +
`SQLColAttribute` on the prepared result descriptor, then the catalogue calls, then `SQLExecute`). Another
option is to fall back to opening a second statement only when the driver reports `SQL_MAX_CONCURRENT_ACTIVITIES
= 1`.

### [BASSA] DuckDB: a failing statement in a batch discards the results of the statements before it
`crates/providers/duckdb/src/driver.rs:147-164`

`run_batch` collects with `.map(...).collect::<GgsResult<Vec<_>>>()`, and the provider does not override
`run_streaming`. So in `INSERT …; SELECT bad_column` the insert is executed (and committed in autocommit) but its
"rows affected" result is lost with the error. SQLite and ODBC hand over each result as it is produced, as the
`DriverConnection` contract intends.

Fix: implement `run_streaming` for DuckDB, calling `on_result` per statement, and let `run` collect from it.

### [BASSA] ODBC `render_masked` masks only `Pwd` and `Password`
`crates/providers/odbc/src/lib.rs:166-175`

`describe_connection` shows the connection string with only those two keys masked. Drivers commonly take secrets
under other keys (`Token`, `AccessToken`, `AuthToken`, `ClientSecret`, `KeyPassword`, `PrivateKeyPassword`,
`SecretKey`), and these appear in clear wherever the description is shown or logged.

Fix: mask by a shared list of secret-looking key names (any key containing `pwd`, `password`, `secret`, `token`,
`key` followed by `password`). Add a test.

### [BASSA] ODBC dialect: the splitter ignores the identifier quote the driver reports
`crates/providers/odbc/src/dialect.rs:323-333`

`for_dbms` sets `quote` from `SQL_IDENTIFIER_QUOTE_CHAR` but keeps `SplitterOptions::ansi()`. With a MySQL ODBC
driver (backtick), a backtick-quoted name containing `;` or `--` is split or treated as a comment.

Fix: enable `supports_backtick_identifiers` (or the bracket option) when the reported quote is a backtick (or
`[`).

### [BASSA] `~/.ssh/config` handling: tokens not expanded, multi-hop ProxyJump silently truncated, exponential pattern match
`crates/gogosql-tunnel/src/ssh_config.rs:103-155`, `crates/gogosql-tunnel/src/lib.rs:390-391`

- `HostName %h.internal` and `IdentityFile ~/.ssh/%r_key` are taken literally. OpenSSH expands `%h`, `%p`, `%r`,
  `%u`, `%%`, so the tunnel tries to resolve a host literally named `%h.internal`.
- `ProxyJump a,b` keeps only `a` (`split(',').next()`), so the tunnel connects through the wrong path without
  saying so.
- `matches` is a recursive backtracking glob, which is exponential on patterns such as `*a*a*a*a*b`.

Fix: expand the tokens. Chain each hop of ProxyJump (the code already opens one jump session, so extend it to a
list), or refuse more than one hop with a clear message. Use an iterative glob.

### [BASSA] Plugin state file written non-atomically; a module dropped beside an installed one with the same id is loaded twice
`crates/gogosql-plugins/src/store.rs:85-142`

`save` uses `std::fs::write` on `plugins.json`. A crash mid-write leaves invalid JSON, which `reload` turns into
"no state": every plugin disabled and all query consents lost. `reload` also pushes every `*.wasm` whose manifest
parses. Two files with the same manifest id give duplicate menu entries and commands, and `get` returns
whichever sorted first.

Fix: write through the persistence crate's atomic writer (temp file + rename). Skip a duplicate id and list it in
`broken` with the reason.

### [BASSA] Plugin getters clone the whole grid string on every host call
`crates/gogosql-plugins/src/host.rs:323-355`

`get: fn(&Invocation) -> Option<String>` makes `grid_json`, `editor_text` and similar copy the full text, which
can be tens of MB, before copying it again into guest memory. A plugin calling `grid_json` twice allocates the
grid twice on the host.

Fix: take the string out of the invocation (`Option::take`), hand it over, and put it back. Or pass `&str` and
release the borrow before calling `give`.

### [BASSA] Comments name the runtime library the SQLite behaviour was copied from
`crates/providers/sqlite/src/driver.rs:21, 25, 35, 506`

named the database client library and the parsing helper the behaviour was copied from. The previous cycle removed the same kind of reference
from `gogosql-transfer`. The user-facing message "Must add values for the following parameters" (`driver.rs:557`)
and the ODBC "Format of the initialization string does not conform to specification" (`odbc/src/lib.rs:80`) are
that library's messages verbatim.

Fix: describe the behaviour itself, and add the names to `no_tool_references.rs` if the user counts libraries.

### [BASSA] DuckDB cascade rebuild's view handling is dead code
`crates/providers/duckdb/src/catalog.rs:173-186`, `crates/providers/duckdb/src/ddl.rs:422-443, 504-506`

`DuckDbCatalogHooks::read_dependents` builds `TableDependents { …, ..Default::default() }`, so `views` is always
empty for DuckDB. The view collection, `DROP VIEW IF EXISTS` and re-creation in `cascade_rebuild` never run. If
they ever did, the DROP uses the bare view name, without its schema.

Fix: remove the dead branch (DuckDB binds views lazily and does not block the drop), or fill `views` with
schema-qualified names and qualify the DROP (rule 5: one owner, no dead option).

## Resolution

All fixed: table rebuilds replay each engine's stored CREATE INDEX (partial, expression and collated indexes survive) and warn when an index must be rewritten from the design; implicit SQLite foreign-key targets resolve to the parent key; a SQLite view is checked before the old one is dropped; DuckDB really streams (memory test) and keeps earlier batch results; ODBC reads catalogue names in wide text, describes kept cursors before running them, masks every secret key and honours the driver's quote; SSH config tokens, multi-hop ProxyJump and an iterative pattern match; atomic plugin files and duplicate ids refused.
