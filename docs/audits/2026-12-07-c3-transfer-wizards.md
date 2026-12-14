# Audit: gogosql-transfer and the import/export wizards (cycle 3)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 3: gogosql-transfer, export and import wizards

Read fully: every file of `crates/gogosql-transfer/src` (lib, colors, catalogue, copy, endpoint,
format, registry, saved, service, spool, text, inference, db_copy, formats/{mod, csv, json,
excel, ods, parquet, sql_insert, xml, html, markdown, fixed_width}) and
`crates/gogosql-ui/src/overlays/export_wizard.rs` and `import_wizard.rs`. Not read fully: the test
files `crates/gogosql-transfer/tests/{formats,pipeline,common/mod}.rs` (looked up only for
coverage) and the unit-test module at the end of `import_wizard.rs` (names only).

The cycle-1 fixes I checked are in place: "after" statements always run, rejected-rows header,
SQL Server constraint restore, IDENTITY_INSERT, time-zone families, reserved device names,
widths bounded, `TIMESTAMP(n) WITH TIME ZONE`, cancel of the copy source query. One fix is only
partial (dotted names in SQL scripts, below).

## Findings

**Summary**: 1 alta, 9 media, 13 bassa

### [ALTA] Database copy maps Oracle `DATE` to a date-only type and silently drops the time of day
`crates/gogosql-transfer/src/db_copy.rs:168` (`"date" => TypeFamily::Date`), `:244-245`, `:276-282`

`family_of` does not know the source engine. On Oracle, `DATE` holds a date and a time to the
second. A copy from Oracle to any other engine maps it to `DATE` (PostgreSQL, MySQL, SQL Server,
DuckDB) or `TEXT` (SQLite). On PostgreSQL and MySQL the inserted literal
`'2024-03-01 14:35:10'` is cast to the date column and the time is thrown away without an error.
A related case: SQL Server `timestamp` is a `rowversion` (8 bytes of binary), but it is mapped to
`TypeFamily::Timestamp`, so a copy to another engine fails on every row.
Scenario: you copy an Oracle `ORDERS` table to PostgreSQL. Every `ORDER_DATE` value becomes
midnight, and nothing reports it.
Fix: pass the source `Engine` to `family_of` (or add `family_of_engine(type, source)`). Map
Oracle `DATE` to `Timestamp` and SQL Server `timestamp`/`rowversion` to `Binary`. Add tests in
`types_cross_engines`, and update the "Type translation" list in
`docs/features/import-export-and-compare.md`.

### [MEDIA] A single-file SQL export of several objects splits table names that contain a dot (cycle-1 fix incomplete)
`crates/gogosql-transfer/src/service.rs:1425-1429`, `formats/sql_insert.rs:298-306`, `:224-235`

`export_to_single_file` calls `begin_table(source.display_name(), …)`. The display name is the
unquoted `schema.name` built by `ExportObject::display_name`. `SqlInsertSink::begin_table`
always passes `qualified = true`, so the name is split on every dot. The cycle-1 fix (use
`source_qualified_name`) covers only the one-object path, through `SourceTable::of(context)`.
Scenario: you export the tables `dbo.orders` and `dbo."sales.2024"` from SQL Server into one
`.sql` file. The second block is `INSERT INTO [dbo].[sales].[2024] …`, which is wrong. On SQLite,
a table named `a.b` becomes `"a"."b"`. The feature document says a dot inside a table's own name
stays part of it.
Fix: give `MultiTableDataSink::begin_table` the `ExportSource`, or both names: the sheet name for
spreadsheets and the qualified name for SQL. That keeps one rule in one place.

### [MEDIA] The overwrite check runs on the unexpanded template, so a templated destination is overwritten silently
`crates/gogosql-ui/src/overlays/export_wizard.rs` (Overlay::ui, `WizardAction::Finish`: `Path::new(&destination).exists()`), `run()` (`expand_destination`)

Finish checks `self.model.destination`, for example `/backup/{table}_{date}.csv`, which never
exists as a literal path. `run()` then expands the template and `write_file` renames over any
file already at that path. The comment there says "A file is never overwritten silently".
`exists()` is also a blocking filesystem call on the UI thread.
Scenario: you run an export to `~/out/{table}.csv` twice on the same day, or once more after a
previous run. The earlier file is replaced without the confirmation.
Fix: compute the expanded destination once, in a helper on `ExportModel`, and use it for both the
check and `run()`. The check should run in the background or be cheap.

### [MEDIA] Saved and scheduled exports expand `{table}` differently from the wizard, so a repeated export writes elsewhere
`crates/gogosql-transfer/src/saved.rs:75-80` vs `crates/gogosql-ui/src/overlays/export_wizard.rs` `run()` (`first_name = …display_name()`)

The wizard expands `{table}` with `schema.name` (`ExportObject::display_name`), which becomes
`dbo_orders`. `run_saved_export` uses `ExportedObject::name` only, which becomes `orders`.
`expand_destination` says it is "the one place" the rule lives, but its input differs between
the two callers. The wizard also expands `{table}` from an object that is still ticked when the
export is a query.
Scenario: you export `dbo.orders` to `~/x/{table}.csv`, which writes `dbo_orders.csv`. You save
it as a task and the scheduler writes `orders.csv`.
Fix: have `expand_destination` take the `ExportSource` or `ExportedObject`, and derive the name
there. Use nothing for a query.

### [MEDIA] Import history and `.ggsimport` definitions lose upsert keys, rejected-rows file, relax options and the edited CREATE TABLE
`crates/gogosql-ui/src/overlays/import_wizard.rs` `ImportModel::describe`, `crates/gogosql-abstractions/src/transfer.rs:326-340`

`ImportHistoryEntry` has no fields for `upsert_keys`, `rejected_file`, `relax` or
`create_statement`, and `describe` drops them. `docs/features/import-export-and-compare.md`
("Save definition… stores every choice") is therefore wrong.
Scenario: you save an "update if exists" import keyed on `id` and run it again from Recent
imports. It runs as plain inserts and fails on duplicate keys, or duplicates rows on a table
without a key. Triggers that were switched off the first time stay on.
Fix: add these fields, with serde defaults, to `ImportHistoryEntry` and `import_definition`.
Restore them in `ImportWizard::restore` and extend the round-trip test.

### [MEDIA] Skipped rows are kept in memory without a bound during an import
`crates/gogosql-transfer/src/service.rs:673-735`, `:764-768`, `:1584-1613`

Under "skip rows", every rejected row adds a `RejectedRow` with the full error text. With a
rejected-rows file, it also adds a copy of all mapped values. The file is written only at the end
(one `String` built in memory, then `std::fs::write`).
Scenario: a 5-million-row CSV is imported with a wrong mapping, so every row fails. Gigabytes are
held until the end, and the process can run out of memory. This breaks rule 4 (stream, bounded).
Fix: open the rejected-rows CSV at the start and stream each row into it. Keep at most N
`RejectedRow`s in `ImportResult` plus a total count. Also, a failure to write that file currently
replaces the import's own error (`write_rejected_rows(...)?` runs before `outcome?`): report the
import error first.

### [MEDIA] Fixed-width export buffers the whole result in memory, and silently ignores widths that do not match the column count
`crates/gogosql-transfer/src/formats/fixed_width.rs:565-626`

Streaming happens only when `declared.len() == names.len()`. Otherwise every row is kept as
`Vec<String>` in `self.rows` until `complete`. A user who typed widths for 3 of 4 columns gets
measured widths without being told.
Scenario: a 20-million-row table is exported as fixed-width without widths, and the export holds
every row as strings. Rule 4 is broken, and `RowSpool` already exists for exactly this case.
Fix: spool the rows (as Parquet does) and measure while spooling. Refuse a width count that does
not match the columns with a clear error, or apply the widths given and measure the rest.

### [MEDIA] Parquet export silently rounds fractional values in an integer column
`crates/gogosql-transfer/src/formats/parquet.rs:147-162`, `:219-224`, `:282-306`

`accepts(Storage::Int64, v)` is true for `Value::Float(1.5)` and `Value::Decimal("1.5")`, because
`to_i64` rounds ties to even. The plan therefore keeps INT64, and `write_row_group` writes 2. The
`plan` doc comment promises that a value the type cannot take moves the column to text "rather
than having that value silently written". `to_bool` likewise turns `Int(2)` into `true`.
Scenario: an SQLite `INTEGER` column that holds `1.5` (dynamic typing) is exported to Parquet,
and the file says 2.
Fix: in `accepts`, accept for Int64 only values whose fractional part is zero. For Boolean,
accept only 0 and 1. Add unit tests.

### [MEDIA] A Parquet file's row count can make the import allocate without limit
`crates/gogosql-transfer/src/formats/parquet.rs:893-913`, `:539-549`

`count` comes from the file's metadata (`num_rows`), and `(0..count).map(...).collect()` builds
`count` rows of `Value::Null` whatever the columns actually returned. `get_bytes` also allocates
`vec![0u8; length]` for a length taken from the file.
Scenario: a damaged or crafted `.parquet` says a row group has 10^10 rows. The preview, which
only wants 20 rows, aborts the process on allocation.
Fix: build the rows from the shortest column vector actually read, check
`num_rows` against the column chunk sizes, and check `length` against `self.length` before
allocating.

### [MEDIA] Per-frame allocation and O(n) work in both wizards
`export_wizard.rs` `source_step` (`visible_groups()`, `selected_count()`, `offered_count()` every
frame); `import_wizard.rs` `target_step` (`labels` of every table every frame), `mapping_step`
(`available_targets.clone()`, and per row `choices = vec![""] + targets.clone()`),
`duplicate_targets()` every frame

`visible_groups` formats and lower-cases the display name of every catalogue object on every
frame. The counts rebuild `Vec<&ExportObject>`. The mapping grid clones the whole target-column
list once per mapped row per frame.
Scenario: a catalogue of 10 000 tables, or a 300-column file mapped onto a 300-column table
(90 000 `String` clones per frame), makes the dialog sluggish while it repaints at 100 ms. This
breaks rule 4 (no per-frame allocation; cache and recompute on change).
Fix: cache the groups and counts, keyed by filter text, content and a selection generation.
Build the mapping `choices` once when the mapping is built, and cache the table labels when the
tables arrive.

### [BASSA] The import treats any error while reading the target as "table does not exist"
`crates/gogosql-transfer/src/service.rs:479-502`

`read_target_schema` maps every non-cancel error to `Ok(None)`. A lost connection or a
permission error makes the mapping step propose creating a table that exists. `target_exists`
already distinguishes these errors with `is_row_error`. Use the same rule, so that one helper
owns it.

### [BASSA] "Drop and create" fails when the target table does not exist
`crates/gogosql-transfer/src/db_copy.rs:369-373`

`TargetMode::Recreate` always emits `DROP TABLE {name}`. On a target without the table, the
first statement fails and the copy stops. Use the admin's drop-if-exists form, or check that the
table exists first.

### [BASSA] Dead code: `db_copy::upsert_statements`
`crates/gogosql-transfer/src/db_copy.rs:750-764`. It has no caller in the workspace. Remove it
(rule 5).

### [BASSA] Two sanitizers for file names
`crates/gogosql-transfer/src/saved.rs:16-31` vs `service.rs:1151-1202`

`sanitize_file_name` (used for `{table}` and `{connection}`) does not handle Windows reserved
device names. A table called `con` exported to `{table}.csv` gives `con.csv`, which Windows
refuses. Keep one helper with both rules.

### [BASSA] Parquet export cannot be cancelled during its final phase
`crates/gogosql-transfer/src/formats/parquet.rs:282-356`

`plan()` reads the whole spool, and `write_file` writes every row group, without checking
`cancel`. On a large export, Cancel waits for the whole file. Check the token per row group, and
in `plan` every few thousand rows.

### [BASSA] "Copy to clipboard" is offered for binary formats
`crates/gogosql-ui/src/overlays/export_wizard.rs` `destination_step` (checkbox shown whenever
`!uses_folder()`), `copy_file_to_clipboard`

For xlsx, ods, parquet or a ZIP archive, the clipboard receives lossy UTF-8 of binary data.
Offer the checkbox only for text formats: add `DataFormat::is_text()` or check the format id,
and never offer it for the ZIP layout.

### [BASSA] The CSV formula guard misses tab and carriage-return prefixes
`crates/gogosql-transfer/src/formats/csv.rs:475-479`

The guard covers `= + - @` but not values that start with `\t` or `\r`, which spreadsheets also
treat as formula prefixes (the usual CSV-injection list).

### [BASSA] The import's relax target and dropped-file names split on every dot
`crates/gogosql-ui/src/overlays/import_wizard.rs` `target_node()`, `DroppedFileImport::ui`

`target_node` rebuilds the node from `table_display` (`schema.name`, unquoted), so an existing
table whose name contains a dot gets the wrong schema and name in the `import_relax` statements.
Use the selected `MetadataNode`. A file `sales.2024.csv` dropped on a schema proposes
`schema.sales.2024`, which is read as three parts.

### [BASSA] ODS: a repeat count above 1024 shifts later columns left
`crates/gogosql-transfer/src/formats/ods.rs:264`

`number-columns-repeated` is capped at 1024 per cell. A wide sheet with a run of more than 1024
empty cells before a value puts that value in the wrong column. Cap at
`MAXIMUM_COLUMNS - cells.len()`, which `push_cells` already does, and leave out the separate
1024 cap. Separately, the 50M-cell budget counts cells, not bytes: a large value repeated across
cells is cloned for each one.

### [BASSA] Excel writer allocates a number format for each time cell
`crates/gogosql-transfer/src/formats/excel.rs:398-405`

`Format::new().set_num_format("hh:mm:ss")` is created for every `Value::Time` cell. Keep it in
`ExcelSink`, as `date_format` already is.

### [BASSA] A comment names another tool
`crates/gogosql-transfer/src/formats/excel.rs:22` (named the spreadsheet library the behaviour was copied from)

This breaks rule 2 if that product counts as one of the tools the app took ideas from (a third-party
library). Describe the behaviour instead, and add the name to
`crates/gogosql-core/tests/no_tool_references.rs`.

### [BASSA] A stray doc comment is attached to the test module
`crates/gogosql-transfer/src/formats/ods.rs:785`

"/// Reads a whole stream; used where a library needs the bytes at hand." sits on
`mod tests`. It belongs to a function that has been removed. Delete it.

### [BASSA] Synchronous filesystem checks on the UI thread in the import wizard
`crates/gogosql-ui/src/overlays/import_wizard.rs` `step_errors(STEP_FILE)`, `file_step`,
`summary_step`

`Path::is_file()` runs during drawing: `file_step` calls it every frame once errors are
revealed, and `summary_step` calls it through `step_errors(STEP_SUMMARY)`. On a network path
that does not respond, the frame stalls. Cache the answer when the path changes, or check it in
the background.

## Resolution

All 23 fixed: engine-aware type reading (Oracle DATE keeps its time, SQL Server rowversion is binary); dotted names in multi-table scripts; overwrite check and `{table}` expansion share one rule with saved and scheduled exports; import history keeps every choice; rejected rows and fixed-width exports spool to disk; Parquet bounds and integer checks; cached wizard lists. New cross-engine live tests (Oracle, SQL Server, PostgreSQL, MySQL to PostgreSQL, MySQL, SQL Server, SQLite, DuckDB) found and fixed four more bugs: a runtime clash when SQL Server feeds PostgreSQL, offset timestamps on DuckDB and MySQL, money precision and MySQL BIT(n).
