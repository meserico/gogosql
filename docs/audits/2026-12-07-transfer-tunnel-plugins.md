# Audit: gogosql-transfer, gogosql-tunnel, gogosql-plugins

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit r2: gogosql-transfer, gogosql-tunnel, gogosql-plugins

## Findings

**Summary**: 1 alta, 9 media, 16 bassa

### [ALTA] Import: "after" statements are skipped on several error paths, so triggers, constraints or indexes stay switched off
`crates/gogosql-transfer/src/service.rs:624-673` (the after statements run only at `:744`)

`before_statements` run at :624. Several `?` returns come after that point and before the
`outcome` closure, and every one of them skips the `after_statements` loop at :744:
- `read_column_types(...)?` at :630, which returns `Err(Cancelled)` when the user cancels;
- the "ReplaceAll needs savepoints" error at :637-644;
- `upsert_sql(...).ok_or_else(...)?` at :662-672 ("This engine has no upsert, or the key columns are not mapped.");
- `conn.begin()?` at :647;
- a failing second `before_statement` after the first one succeeded (:625).

Several before statements change the database for good, not just the session (`ALTER TABLE … DISABLE TRIGGER ALL`,
`NOCHECK CONSTRAINT`, disabled indexes).

Failure scenario: a user imports with "disable triggers" ticked and with upsert keys on an engine that has no upsert
(or with "replace all" plus "skip rows" where there are no savepoints). The import fails at once, and the table's
triggers stay disabled on the server with no warning.

Fix: check everything that is known in advance (upsert SQL, the savepoint rule) before any before statement runs. Then
run the before statements and the rest inside a guard (a closure or a Drop guard) whose cleanup always runs the after
statements, as `copy_table` does with `toggle_on`.

### [MEDIA] The rejected rows CSV has a header that does not match its rows when the mapping is not 1:1
`crates/gogosql-transfer/src/service.rs:685, 1529-1543`

`kept = row.clone()` stores the whole file row (every file column). `write_rejected_rows` writes the header from
`mappings` (only the mapped source columns, in mapping order) and then writes every value of the row.

Failure scenario: the file has 5 columns and 3 are mapped, or they are reordered. The CSV header has 3 names and each
row has 5 values, so the columns are shifted or mislabeled. Fixing the file and importing it again then puts data into
the wrong columns.

Fix: write the values through `mapping.source_index` (one per mapping), or take the header from the file schema. Add a
test with a partial or reordered mapping.

### [MEDIA] On SQL Server, failing to switch constraints back on after a database copy is ignored
`crates/gogosql-transfer/src/db_copy.rs:367-370, 521-523`

With `disable_constraints`, SQL Server runs `ALTER TABLE t NOCHECK CONSTRAINT ALL` and, at the end,
`WITH CHECK CHECK CONSTRAINT ALL`. Its error is dropped by `let _ =`.

Failure scenario: the copied rows break a foreign key or check constraint. Re-enabling fails, the copy reports success,
and the table's constraints stay disabled (NOCHECK) for good.

Fix: return or surface the toggle_on error (keep the copy's own error first when both fail). At minimum, add it to the
result as a warning.

### [MEDIA] Saved or scheduled exports of several objects do not expand the destination template
`crates/gogosql-transfer/src/saved.rs:370, 429`

A single-source export uses `destination` (expanded). The batch branch uses `entry.destination_path.trim()`, the raw
template. `docs/features/import-export-and-compare.md:23` says `{table} {connection} {date} {time} {timestamp}` are
supported.

Failure scenario: a scheduled export of 10 tables to `D:\backup\{date}` writes into a folder literally named `{date}`
and overwrites it every day.

Fix: expand once and use the same value in both branches (for a batch, `{table}` should probably expand to nothing or
be refused). Add a test.

### [MEDIA] A database copy cannot be cancelled while the source query is running
`crates/gogosql-transfer/src/db_copy.rs:498-512`

The reader uses `CancellationToken::none()`. `cancelled()` is checked only when a non-empty batch arrives. A slow
`SELECT` (a big unindexed `source_filter`, a view) or the wait for the first batch cannot be interrupted, and the
background task keeps the connection busy until the engine answers.

Fix: take a `CancellationToken` in `copy_table` (as `TransferService` does) and pass it to
`open_private_connection` and `stream_rows`.

### [MEDIA] Copy and script-with-data never handle IDENTITY columns on SQL Server
`crates/gogosql-transfer/src/db_copy.rs:446-491`, `crates/gogosql-transfer/src/service.rs:2086-2147`

Nothing in the transfer code (or anywhere in the workspace outside `mcp_guard`) emits `SET IDENTITY_INSERT … ON`. A
copy in Append or Truncate mode into a SQL Server table with an IDENTITY key, and a structure+data script whose CREATE
TABLE carries IDENTITY, both insert explicit key values.

Failure scenario: SQL Server refuses every insert with "Cannot insert explicit value for identity column".

Fix: put this behind the provider (an `ObjectAdmin`/dialect hook that wraps the inserts with
`SET IDENTITY_INSERT <t> ON/OFF` when the target has an identity column), and use it in both places.

### [MEDIA] Cross-engine type mapping drops the time zone of `TIMESTAMP(n) WITH TIME ZONE`
`crates/gogosql-transfer/src/db_copy.rs:115-121, 149-154`

`base` is cut at the first `(`, so for `timestamp(6) with time zone` (the way Oracle and PostgreSQL report it) `base`
is `"timestamp"`. The `with time zone` test never matches, and the type maps to `TypeFamily::Timestamp`. Also, `time with
time zone` matches the tz test and becomes `TimestampTz` (a time column turned into a timestamp).

Failure scenario: copying an Oracle `TIMESTAMP(6) WITH TIME ZONE` column to PostgreSQL creates `TIMESTAMP`, and the
offsets are lost.

Fix: test `lower` (the whole name) for `with time zone` / `with local time zone`, and send `time … with time zone` to
`Time` (or to a dedicated family). Add these to the `types_cross_engines` test.

### [MEDIA] Plugin sandbox: no limit on table size, so a module can force a huge allocation
`crates/gogosql-plugins/src/host.rs:398-401`

`StoreLimitsBuilder` sets only `memory_size` and `instances`. `table_elements` and the table and memory counts are
left unlimited, so a module that declares `(table 200000000 funcref)` makes the host allocate gigabytes at
instantiation, outside the 64 MiB memory cap.

Failure scenario: a malicious or buggy plugin takes the app down with an out-of-memory error when it is validated or
run. `validate` only compiles, but `run` instantiates.

Fix: add `.table_elements(…)` (for example 100_000), `.tables(…)` and `.memories(1)` to the builder, plus a test with
an oversized table.

### [MEDIA] Importers read the whole file into memory (JSON, XML, ODS, Parquet, Excel)
`crates/gogosql-transfer/src/formats/json.rs:400-426`, `formats/parquet.rs:778-833`, `formats/ods.rs:761`,
`formats/xml.rs:256`, `formats/excel.rs:202`

These sources `read_to_end` the file and then build every record or row (`Vec<DataRow>`) before the first batch.
Parquet keeps the raw bytes and all the decoded rows at the same time. JSON keeps the bytes, a lossy copy and the whole
`Json` tree. `infer_columns` and `preview` open a second source, which parses the whole file again just to sample 200
rows. This breaks rule 4 ("stream instead of buffering").

Failure scenario: importing a 2 GB Parquet or NDJSON file uses well over 10 GB of RAM and the app is killed. Even the
wizard's preview of such a file parses all of it.

Fix: stream where the format allows it. Parquet: read one row group at a time through the `SerializedFileReader` over a
`File` (`ChunkReader`). NDJSON: one line at a time. JSON array: an incremental parser over a `BufRead`. XML: a pull
reader. For ODS and Excel, at least avoid the second full parse for inference and preview.

### [MEDIA] SSH: an unreadable or damaged known_hosts is accepted silently under trust-on-first-use
`crates/gogosql-tunnel/src/lib.rs:299-303`

`Err(_) if self.accept_new` matches every error from `check_known_hosts` except `KeyChanged`, including I/O and parse
errors. In that case the key is accepted and appended, and the `learn_known_hosts` result is ignored. The comment says
this is meant only for "no known_hosts file at all".

Failure scenario: known_hosts exists but cannot be read (permissions, a corrupt line that makes the parser fail). A
changed host key is then accepted instead of refused, which allows a man-in-the-middle attack on the tunnel.

Fix: accept only when the known_hosts file does not exist (check `path.exists()` or a NotFound I/O error), and refuse
with the reason on any other error. Log the `learn_known_hosts` failure as the `Ok(false)` branch does.

### [BASSA] The plugin dialog's default button label "OK" is not localized
`crates/gogosql-plugins/src/ui.rs:713-718`

`Dialog::parse` adds `Button { label: "OK" }`, and `workspace/plugins.rs:636` shows it as written. Every visible
string must be localized. Fix: leave `label` empty and let the UI fall back to a localized key (for example
`t("Common_Ok")`) when `id == "ok"` and the label is empty.

### [BASSA] `export_limit_mib * 1024 * 1024` can overflow
`crates/gogosql-plugins/src/store.rs:352`

`export_limit_mib` comes from `plugins.json`, which the user can edit. A huge value panics in debug builds and wraps in
release builds (giving a tiny limit). Fix: use `saturating_mul`.

### [BASSA] Plugin output accounting is O(n) per host call
`crates/gogosql-plugins/src/host.rs:241-253`

`add_output` adds up the lengths of every `editor_inserts` entry on each `editor_insert` or `output_write`. A plugin
that inserts many small pieces gets quadratic cost. Fix: keep a running `used: usize` in `HostState`.

### [BASSA] A plugin export compiles the module up to three times
`crates/gogosql-plugins/src/host.rs:188-193, 519-522, 391`; `export_grid` at :719 plus `begin`

`supports_streaming` builds a `Module`, `run` builds another to look for `gogosql_export`, and `instantiate` builds a
third. Fix: compile once (`Module::new`), look at its exports, and pass the module on. A small per-plugin module cache
keyed by path and mtime would also help.

### [BASSA] RowSpool readers share the writer's file cursor
`crates/gogosql-transfer/src/spool.rs:364-372`

`try_clone()` duplicates the descriptor, so its file offset is shared with the writer. `read()` moves the writer's
offset to 0 and reading advances it. A `push` after a `read` (or two readers at once) would overwrite or misread rows.
Today it is not triggered (Parquet pushes everything, then reads), but the doc says "may be called more than once".
Fix: seek the writer to `End(0)` in `push` after a read, or reopen the file through a `tempfile::NamedTempFile` path for
each reader.

### [BASSA] A hex palette lives outside theme.rs
`crates/gogosql-transfer/src/colors.rs:24-30`

`ExportColors::neutral()` spells `#000000`, `#ffffff` and `#808080`. CLAUDE.md rule 1 says no hex value anywhere else,
"export and print palettes included". Fix: drop the fallback and require the composition root to pass colours (have
tests build them from theme tokens), or make `HtmlDataFormat` need `ExportColors` explicitly.

### [BASSA] The CREATE TABLE for an import is built in two places
`crates/gogosql-transfer/src/service.rs:1549-1581` and `:1583-1625`

`create_table_statement` and `create_target` repeat the same type-resolution and declaration logic, so the preview and
the statement actually run can drift apart. This breaks rule 5. Fix: have `create_target` execute
`create_table_statement(...)`.

### [BASSA] Fixed-width widths have no upper bound
`crates/gogosql-transfer/src/formats/fixed_width.rs:73-87, 262-282`

A typed width such as `1000000000` becomes a 1 GB padding per line (`repeat_n(' ', width - length)`,
`" ".repeat(widths[0])`), which ends in an out-of-memory abort. Fix: clamp the widths (for example to 65 535) when
parsing and say so in the setting hint.

### [BASSA] Export file names can be Windows reserved device names
`crates/gogosql-transfer/src/service.rs:1132-1162`

A table called `CON`, `NUL`, `AUX`, `PRN`, `COM1`… gives `CON.csv`, which Windows cannot create (or which goes to the
device). Fix: add a `_` suffix to reserved stems (compare case-insensitively, before the extension) and extend the
`file_names_are_valid_and_unique` test.

### [BASSA] Turning constraints back on after a database copy ignores the session's previous state, and the toggle has a dead parameter
`crates/gogosql-transfer/src/db_copy.rs:355-375`

After the copy, `PRAGMA foreign_keys = ON` and `FOREIGN_KEY_CHECKS = 1` are forced, even when the session had them off
(SQLite's default is OFF). The `dialect` parameter is unused (`let _ = dialect;`). Fix: read the current value first
and restore it, and remove the parameter.

### [BASSA] JSON import: each cell is found by a linear search, and the schema is cloned on every batch
`crates/gogosql-transfer/src/formats/json.rs:461-489`

For each row and each column, `record.iter().find(|(k,_)| *k == c.name)` runs, which is O(columns²) per row.
`self.schema.clone()` runs on every batch. `to_record`'s duplicate-key check (:313-324) is also quadratic. Fix: build a
name-to-index map once and keep each record as a `Vec<Option<Json>>` ordered by column.

### [BASSA] "Copy as" clones every row of the selection
`crates/gogosql-transfer/src/copy.rs:73-81`

Every row is cloned into `batch` even when its width already matches. Fix: pass `rows` directly when every row has
`width` values (the sinks take `&[DataRow]`), and pad only the short rows.

### [BASSA] Latin-1 reader allocates on every read
`crates/gogosql-transfer/src/formats/csv.rs:129`

`vec![0u8; room]` runs on every `read` call during a Latin-1 CSV import. Fix: keep a reusable buffer in
`Latin1Reader`.

### [BASSA] SQL INSERT export splits a source table name that contains a dot
`crates/gogosql-transfer/src/formats/sql_insert.rs:188-197, 240-242`

When the table setting is empty, the unquoted `source_name` (the display name) goes through `split_qualified`. A table
literally named `sales.2024` becomes `"sales"."2024"`. Fix: quote a `source_name` that comes from the context as one
identifier, and split only what the user typed.

### [BASSA] `~/.ssh/config` and jump-host parsing edge cases
`crates/gogosql-tunnel/src/lib.rs:347-351, 369-380`

An explicit port 22 in the connection is replaced by the config's `Port`, because 22 is treated as "not set".
`parse_jump("[::1]:2222")` keeps the brackets in the host, so an IPv6 jump host fails. Fix: make the port an `Option`
in `SshOptions` (or add a flag) and strip `[]` in `parse_jump`. Add unit tests.

### [BASSA] Wrong engine type families for a few names
`crates/gogosql-transfer/src/db_copy.rs:132-162, 183-184`

- MySQL `BIT(n>1)` maps to `Bool`.
- `bigint unsigned` maps to `BigInt` (values over i64 overflow).
- `NUMERIC(p.min(38), s)` can give a scale larger than the precision on SQL Server (`NUMERIC(38, 45)` is refused).
- MySQL `VARCHAR(16000)` columns quickly go over the 65 535-byte row limit when there are several of them.

Fix: handle each case in `family_of` and `render_family`, and clamp `s <= p`.

### [BASSA] Third-party library names in code comments
`crates/gogosql-transfer/src/formats/csv.rs:191, 401` and `crates/gogosql-transfer/src/text.rs:251`
named classes of the runtime library the behaviour was first written against.

These are libraries, not SQL tools, so rule 2 may not strictly apply, but they point at the product the behaviour came
from. Fix: describe the behaviour itself ("quoted when it holds the delimiter…", "sign, digits, fraction, exponent").

## Resolution

All 26 fixed. Highlights: after-statements always run; rejected-rows CSV matches its header; SQL Server IDENTITY_INSERT and constraint re-enable handled (verified live); copy cancellable during the source query; JSON/XML/Parquet/Excel importers stream; SSH known_hosts errors refuse the connection; plugin store limits; shared destination expansion; type mapping fixes. Follow-up: the import preview of Excel/ODS stops after the rows it needs.
