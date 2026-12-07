# Audit: gogosql-transfer and the import/export wizards (cycle 7)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 7: transfer crate and import/export wizards

Area: `crates/gogosql-transfer/src/**` (all non-test code) and
`crates/gogosql-ui/src/overlays/export_wizard.rs`, `import_wizard.rs`.

Read in full: lib.rs 1-38, colors.rs 1-23, endpoint.rs 1-84, copy.rs 1-93, catalogue.rs 1-140,
registry.rs 1-174, format.rs 1-320, spool.rs 1-286, text.rs 1-479, inference.rs 1-511 (tests
skimmed by name past 330), saved.rs 1-271, service.rs 1-450, 450-899, 899-1348, 1348-1797,
1797-2126, 2126-2376, db_copy.rs 1-500, 500-972, formats/mod.rs, markdown.rs 1-109, html.rs
1-168, csv.rs 1-525, excel.rs 1-536, json.rs 1-450, 450-864, parquet.rs 1-420, 420-839,
839-1032, sql_insert.rs 1-372, xml.rs 1-386, fixed_width.rs 1-454, ods.rs 1-450, 450-887;
export_wizard.rs 1-420, 420-839, 839-1258, 1258-1677, 1677-2008; import_wizard.rs 1-420,
420-839, 839-1258, 1258-1677, 1677-2076, 2076-2347. Dependency sources checked:
rust_xlsxwriter 0.90.2 (`validate_sheetname`, `chrono_date_to_excel`), the PostgreSQL provider's
`parameter_text`.

Earlier fixes re-checked and holding: after-statements always run (service.rs:676-767),
rejected-rows header matches the mapped values, SQL Server constraint re-enable failure is
reported (db_copy.rs:682-691), copy cancellable during the source query, IDENTITY_INSERT in
copy and script, `TIMESTAMP(n) WITH TIME ZONE` mapping, Oracle `DATE` as timestamp, single-file
SQL export keeps dotted names (`TableName`), templated destination expanded before the overwrite
check (`resolve_destination`), saved exports expand `{table}` the same way, Parquet row-count
bound and fraction-in-integer refusal, ODS repeat counts up to 16,384, formula guard on tab/CR,
`RowSpool` readers independent, one file-name sanitizer (`safe_file_stem`), clipboard only for
text formats, the wizards' cached groups/labels/target choices, FileProbe in `step_errors`.
Incomplete: see findings 15 and 18.

## Summary: 2 alta, 6 media, 15 bassa

### [ALTA] The rejected-rows file overwrites, then deletes, whatever file is at its path
`crates/gogosql-transfer/src/service.rs:1575-1625` (`RejectedRowsFile::create` / `finish`),
`crates/gogosql-ui/src/overlays/import_wizard.rs:855, 1238-1240, 1816-1858`

`RejectedRowsFile::create` opens the path with `File::create` (truncating any existing file) and
`finish(0)` removes it when no row was skipped. Nothing checks that the path is free, and the
import summary does not show the rejected-rows path at all. A history entry or a `.ggsimport`
definition restores `rejected_file` and jumps straight to the summary.
Scenario: a user (or a shared `.ggsimport` file) has "skip failing rows" with the rejected file
set to an existing document, for example a typo pointing at the source CSV itself or
`~/notes.csv`. The import runs, the document is truncated to a header, then no row fails and the
file is deleted. The source CSV case also truncates the file while it is being read.
Fix: create the file with `File::create_new` (or ask before overwriting, as the export wizard
does), refuse a path equal to the source file, delete only a file the import itself created, and
list the rejected-rows file in the summary lines.

### [ALTA] Zoned timestamps exported to Parquet come back without their zone and shift on import
`crates/gogosql-transfer/src/formats/parquet.rs:619-621, 711-716, 811-818`

The writer stores a `DateTimeTz` column as `Timestamp { is_adjusted_to_u_t_c: true }` in UTC
(parquet.rs:129-130, 218). The reader maps every `LogicalType::Timestamp` to `ValueKind::DateTime`
and `timestamp()` returns `Value::DateTime(naive_utc)`, dropping the UTC flag. `convert_for_column`
only converts text, so the naive value is bound as is; the PostgreSQL provider sends it as
`%Y-%m-%d %H:%M:%S` with no offset (providers/postgresql/src/value.rs:62), which a `timestamptz`
column reads in the session's `TimeZone`.
Scenario: export `events(created_at timestamptz)` to Parquet, import the file into the same table
on a server whose session time zone is Europe/Rome: every instant moves by one or two hours,
silently.
Fix: when the logical type says `is_adjusted_to_u_t_c`, report `ValueKind::DateTimeTz` and return
`Value::DateTimeTz` with a zero offset; add a round-trip test for a zoned column.

### [MEDIA] CSV and fixed-width reading replace invalid UTF-8 without a word
`crates/gogosql-transfer/src/formats/csv.rs:256-276, 294-297`, `formats/fixed_width.rs:115`

With the default "utf-8" encoding every field goes through `String::from_utf8_lossy`. A file in
Windows-1252/Latin-1 (the usual case for a spreadsheet saved on Windows) imports with every
accented letter turned into U+FFFD, and the import reports success. The writer side does the same
in the other direction: the Latin-1 sink writes `?` for every character above U+00FF
(csv.rs:375-388) with no warning.
Scenario: `città;€` saved as Latin-1, imported with defaults, stores `citt�`.
Fix: decode strictly; on the first invalid sequence fail with a coded error that names the row
and suggests the Latin-1 encoding (or detect it in the preview). On export, count the replaced
characters and report them, or refuse.

### [MEDIA] Excel export writes dates before 1900 or after 9999 as invalid serial numbers
`crates/gogosql-transfer/src/formats/excel.rs:401-421`

`write_datetime_with_format` converts through `chrono_date_to_excel`, which subtracts the
1899-12-31 epoch without a range check (rust_xlsxwriter datetime.rs:1353-1365). A date such as
`0001-01-01` (the common "no date" sentinel of `datetime2` data) or `1850-03-01` becomes a
negative serial, which Excel shows as `#######` and cannot read as a date.
Scenario: exporting a SQL Server table with `datetime2` defaults of `0001-01-01` produces a
workbook where those cells are unusable; the data is lost to the reader.
Fix: write a value outside 1900-01-01..9999-12-31 as its ISO text (`format_value`), like
out-of-range integers already are; add a test.

### [MEDIA] Fixed-width export sizes measured columns without a bound
`crates/gogosql-transfer/src/formats/fixed_width.rs:249-260, 342-344`

`MAXIMUM_WIDTH` (65,535) bounds only declared widths. A column without a declared width is sized
from its widest value, however long, and every line is padded to that width.
Scenario: a `notes text` column where one row holds 5 MB of text; exporting 2 million rows
writes about 10 TB of spaces before the disk fills.
Fix: clamp measured widths to `MAXIMUM_WIDTH` (values longer are cut, as `compose` already does
for declared widths) and say so in the hint and the feature document.

### [MEDIA] LibreOffice Calc export writes every value as a text cell
`crates/gogosql-transfer/src/formats/ods.rs:653-706`

`write_row` emits `office:value-type="string"` for every cell, after `format_value`. Numbers,
dates and booleans arrive in the spreadsheet as text: they align left, `SUM` ignores them, sorting
is lexical. The Excel writer types them (excel.rs:383-424), and the ODS reader already reads
typed cells (`typed_value`), so the two spreadsheet formats behave differently.
Fix: write `office:value-type="float" office:value=…` for numbers (within the same exactness
rule as Excel), `date`/`date-value` for dates and timestamps, `boolean`, `time` for times, text
otherwise; extend the round-trip test.

### [MEDIA] A new table's column types are inferred from the 20 preview rows only
`crates/gogosql-ui/src/overlays/import_wizard.rs:46, 1024-1032, 1227`;
`crates/gogosql-transfer/src/service.rs:599-610`

`build_mapping` infers from `self.model.rows`, the 20 rows the preview read. The proposed types
are then sent as `target_columns`, so the service's own 200-row sample (`type_sample_size`) is
never used.
Scenario: a CSV whose `amount` column holds whole numbers in its first 20 rows and `12.50` on
row 21 gets an `INTEGER` column; on PostgreSQL the import fails on row 21 (after the table was
created, see finding 9) or, under "skip", rejects every fractional row.
Fix: infer in the background from a sample of `type_sample_size` rows (the preview task can read
that many and show only 20), and use the same sample for the summary's CREATE TABLE.

### [MEDIA] The export wizard lays out every catalogue object on every frame
`crates/gogosql-ui/src/overlays/export_wizard.rs:1112-1165`

The object list is a plain `ScrollArea::show` over all visible groups: each frame builds a
`format!` label and a checkbox for every object, visible or not. The c3 fix cached the grouping,
but the drawing is still O(n) with an allocation per object per frame.
Scenario: a SQL Server database with 20,000 tables keeps the wizard repainting (it requests a
repaint every 100 ms while loading) with 20,000 allocations and layouts per frame.
Fix: flatten the groups into rows and draw with `ScrollArea::show_rows` (only the visible rows),
caching the label strings with the groups.

### [BASSA] An import creates the target table before the checks that can refuse it
`crates/gogosql-transfer/src/service.rs:598-664`

`create_target`/the edited CREATE TABLE runs before the "replace all needs savepoints" and "no
upsert on this engine" refusals, and outside the transaction. A refused (or later failed) import
leaves a new empty table behind. The feature document says these checks "run before anything is
disabled", which is true, but the table is already there.
Fix: move both checks above the creation; on failure of an import that created the table, drop it
(or say in the error that it stays).

### [BASSA] "Drop and create" still fails on a missing table for the generic (ODBC) engine
`crates/gogosql-transfer/src/db_copy.rs:407-416`

The c3 fix covers every engine but `Engine::Generic`, which still gets a plain `DROP TABLE`.
Fix: ask whether the table exists first (the `SELECT * … WHERE 1 = 0` probe the import uses) and
skip the drop when it does not.

### [BASSA] DuckDB `HUGEINT` and `UBIGINT` map to a signed 64-bit column
`crates/gogosql-transfer/src/db_copy.rs:172`

Both land in `BIGINT`, while the MySQL `bigint unsigned` case above correctly goes to
`Decimal(20, 0)`. A copy of a HUGEINT or UBIGINT value above `i64::MAX` fails on the target.
Fix: `hugeint` → `Decimal(38, 0)`, `ubigint` → `Decimal(20, 0)`; add them to `types_cross_engines`.

### [BASSA] A table called "history" gives a sheet name Excel reserves
`crates/gogosql-transfer/src/text.rs:185-214`, `formats/excel.rs:333-345`

rust_xlsxwriter documents "History" as reserved by Excel but does not check it
(`validate_sheetname`), and `unique_sheet_name` does not either.
Fix: treat `history` (case ignored) as taken in the Excel sink's `taken` set so it becomes
`history (2)`.

### [BASSA] `first_rows` subtracts row numbers without a guard
`crates/gogosql-transfer/src/formats/excel.rs:163-166`

`(row - first)` on `u32`: a sheet whose cells come out of order (a damaged or hand-made file)
panics in a debug build and wraps in release, cutting the preview short.
Fix: `row.saturating_sub(first)`.

### [BASSA] The import preview of a JSON or XML file reads the whole file
`crates/gogosql-transfer/src/formats/json.rs:554-592`, `formats/xml.rs:206-239`

Both sources scan every record to collect the column names before the first row, ignoring
`TransferContext::row_limit`, so the 20-row preview of a multi-gigabyte file waits for a full
pass. Excel and ODS honour the limit.
Fix: with a row limit, collect names only from the first `row_limit` records.

### [BASSA] Synchronous file-system work on the interface thread (c3 fix incomplete) and an action outside `AppCommand`
`crates/gogosql-ui/src/overlays/import_wizard.rs:868-871` (`restore` calls `Path::is_file`),
`:1273-1288` (`save_definition` writes the file in `poll`),
`crates/gogosql-ui/src/overlays/export_wizard.rs:1711-1739` ("Save as repeatable task" loads and
saves `saved-exports.json` in the click handler)

The c3 FileProbe fix covers `step_errors` but not `restore`; the two writes block a frame on a
slow or network profile folder. "Save as repeatable task" is also a user action handled inline
rather than queued as an `AppCommand`.
Fix: use the FileProbe answer (or a background check) in `restore`; run both writes as
background tasks; route "Save as repeatable task" through an `AppCommand`.

### [BASSA] A saved structure export reports in English
`crates/gogosql-transfer/src/saved.rs:172-176`

`"{} object(s) scripted to {}"` is a hard-coded English string, while the data branches use
`trf`. The key `Transfer_ScriptSummary` already exists.
Fix: `trf("Transfer_ScriptSummary", …)`.

### [BASSA] Database copy refuses a read-only target with an uncoded, unlocalized error
`crates/gogosql-transfer/src/db_copy.rs:494-496`

The import refuses the same thing with `Error_ReadOnlyConnection` / `GGS-RO-0002`
(service.rs:570-578); the copy uses `GgsError::other("The target connection is read-only.")`.
Fix: one shared helper for the read-only refusal, used by both.

### [BASSA] Runtime-library terms are still in the comments (c1 fix incomplete)
`crates/gogosql-transfer/src/text.rs:13` ("round-trip `O` shape"), `:54`, `:69` ("constant
format"), `:251` ("in the invariant culture"), `crates/gogosql-transfer/src/inference.rs:78, 224`

The c1 finding asked to describe the behaviour instead of the runtime library's format names;
these remain.
Fix: describe the shapes (`yyyy-mm-ddThh:mm:ss.fffffff`, `[-][d.]hh:mm:ss`, "dot as decimal
separator, no grouping").

### [BASSA] An unreadable fixed-width width silently becomes 1
`crates/gogosql-transfer/src/formats/fixed_width.rs:83-91`

`"10, 1O, 5"` parses as `[10, 1, 5]`: a typo shifts every later column without a message.
Fix: refuse a width that is not a whole number, naming it.

### [BASSA] The new-table name check splits on every dot
`crates/gogosql-ui/src/overlays/import_wizard.rs:416`

`target_errors` uses `split('.')` while everything else uses `split_name`. `"".orders` passes
(both pieces non-empty) and becomes an empty quoted identifier at import time.
Fix: `split_name(&self.new_table_name).iter().any(|p| p.is_empty())`.

### [BASSA] Repeating an export whose format is gone silently uses the first format
`crates/gogosql-ui/src/overlays/export_wizard.rs:655-664`

When the history entry's format (a plugin format, for example) is not registered, the wizard
keeps the first format with its defaults and opens on the summary; `run_saved_export` refuses
the same entry (saved.rs:178-182).
Fix: clear `format_id` so the summary reports the missing choice, and show which format was
missing.

### [BASSA] Per-frame allocations in both wizards
`export_wizard.rs:1662-1666` and `import_wizard.rs:1962-1966` (session list rebuilt every frame),
`export_wizard.rs:1181-1186` and `import_wizard.rs:1350-1355` (format ids and translated names),
`import_wizard.rs:1618-1642` (`target_node()` and `import_relax` statements built for every
relax kind every frame), `import_wizard.rs:1433-1443` (preview cells formatted every frame),
`import_wizard.rs:1720` (`format!` per mapping row)
Fix: cache these with the state they derive from (sessions on a change counter, format lists in
the wizard, relax support when the target or session changes, preview strings when the rows
arrive).

### [BASSA] Target column types are keyed by lower-cased name, so `ID` and `id` share one
`crates/gogosql-transfer/src/service.rs:1697-1702, 1747-1749`

`read_column_types` keeps the first of two columns differing only by case (`or_insert`), so a
value for the second is converted to the first column's type. `read_target_schema` was fixed
for exactly this case.
Fix: look up by exact name first, falling back to the case-insensitive match only when the exact
one is missing.

## Resolution

All 23 fixed: the rejected-rows file is created new, never the source, never over an existing file without confirmation, and shown in the summary; zoned Parquet timestamps keep their instant (new zoned column type, verified live on PostgreSQL and SQL Server); invalid UTF-8 is refused with a Latin-1 option and Latin-1 export refuses unrepresentable characters; Excel dates out of range as text; bounded fixed-width columns; typed ODS cells; type inference over 10 000 rows in the background; a failed import drops the table it created; Save as repeatable task is an AppCommand; generic-engine drop-and-create checks the table first, also from the cart.
