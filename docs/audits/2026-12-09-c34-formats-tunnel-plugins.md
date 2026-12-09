# Audit: Transfer formats, tunnel and plugins (cycle 34)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 0 alta, 4 media, 9 bassa

Cycle 34, area A5 (second audit): transfer formats, tunnel socks/ssh_config, plugins store/manifest/ui.

## MEDIA

### M1. Plugin store: an id differing only in case swaps the module under another plugin's consents
`crates/gogosql-plugins/src/store.rs` `register` / `reload`; `manifest.rs` `validate`.
Ids are compared exactly (`p.manifest.id == manifest.id`), but the module is stored as `<id>.wasm`.
On Windows/macOS (case-insensitive FS), installing `foo` while `Foo` is installed and enabled:
`previous` is `None`, the rename overwrites `Foo.wasm`, and the `Foo` entry stays in `plugins`
with `enabled = true`, its `query_consents` and the same `path` — now holding `foo`'s bytes.
Nothing re-checks `module_hash` when the module is loaded to run (no caller of `fingerprint`
outside store.rs), so the new module runs with the old one's consents until the next reload.
The same gap lets any file swapped on disk after `reload` run under the stored consents.
Fix: compare ids case-insensitively everywhere in the store (and refuse/replace accordingly), and
verify the fingerprint of the bytes actually loaded against `state.module_hash` before running.

### M2. Sheet readers: a panic in the reader thread ends the import silently, as a short file
`crates/gogosql-transfer/src/formats/sheet_stream.rs` `schema` / `read_batch`.
`recv()` returning `Err` (sender dropped) is treated as the normal end: `finished = true`.
If the calamine or ODS reader thread panics (crafted/damaged workbook), the sender is dropped
without an `Err` item, so the import reports success with the rows read so far (or an empty
schema). Fix: the thread sends an explicit end marker (`Item::End`) on success; a disconnect
without it is a coded error (or wrap `read` in `catch_unwind` and send the error).

### M3. Excel reader sizes rows from untrusted cell positions
`crates/gogosql-transfer/src/formats/excel.rs` `ExcelRead::run`.
`width = last_column - first_column + 1` and `vec![Value::Null; width]` per row, and
`while next_row < row { out.row(Vec::new()) }`, both come straight from cell references in the
file. A small crafted sheet with cells at column A and a huge column (or rows 1 and 4e9) makes
every row allocate that width, or streams billions of empty rows (the full-import path has no
`max_rows`). Unless calamine caps positions at 16384 x 1048576 (verify), clamp: refuse
`last_column >= SHEET_MAX_COLUMNS` / `row >= SHEET_MAX_ROWS` with the existing TooManyColumns /
TooManyRows errors, as the ODS reader already bounds its repeats.

### M4. Parquet reader trusts the decimal scale of the file
`crates/gogosql-transfer/src/formats/parquet.rs` `scaled_text` (called from `read_column`).
`scale` is `column.type_scale()` from the footer. A negative scale appends
`scale.unsigned_abs()` zeros, and a positive one pads with `format!("{digits:0>width$}",
width = scale + 1)`: a scale near i32::MAX allocates ~2 GB per value. parquet-rs may reject
negative scales and scale > precision for some physical types, but BYTE_ARRAY decimals have no
precision bound (verify). Fix: refuse (or read as bytes) a decimal column whose scale is outside
0..=precision or above a fixed bound (e.g. 76) when the schema is loaded.

## BASSA

### B1. JSON, XML and Parquet readers do not go through `unique_names`
`json.rs` `JsonSource::load`, `xml.rs` `XmlSource::load`, `parquet.rs` `load`.
CSV, fixed width, Excel and ODS run header names through `formats::unique_names` (blank name ->
`columnN`, case-insensitive duplicates suffixed). These three readers do not: JSON keys `"Id"`
and `"id"`, or `""`, become two columns spelled alike / an empty column name, which collide or
fail in the target table. Restructure so every reader's names pass through `unique_names` (the
per-name index then maps the original key to the unique name).

### B2. JSON reader: one record has no size cap
`json.rs` `RecordScanner::read_value` buffers a whole record in `self.value`, then `Parser`
builds a full tree. A file that is one top-level object (not an array), or one huge element,
is held whole (bytes + tree, several times the file size). Add a per-record byte limit with a
coded error, as ODS has `MAXIMUM_ROW_BYTES`.

### B3. CSV formula guard skips the header row
`csv.rs` `CsvSink::start` writes column names unguarded; a column named `=HYPERLINK(...)` or
`@cmd` runs when the file is opened even with `FormulaGuard` on. Apply the same prefix to the
header fields.

### B4. CSV without header silently drops fields past the first row's width
`csv.rs` `read_schema` (no header) counts columns from the first record; `to_row` takes
`0..columns`, and the reader is `flexible(true)`, so longer later rows lose their extra fields
without an error. Either widen the schema (scan like JSON) or fail with a coded error naming
the line.

### B5. XML writer emits element names that are not XML names
`text.rs` `to_element_name` keeps any `char::is_alphanumeric`, which includes characters outside
XML NameChar (e.g. `²`, U+00B2; other Unicode digits/letters-like symbols). A column `m²`
becomes `<m²>`, a malformed document for strict readers. Keep only XML 1.0 NameStartChar /
NameChar ranges; the `name` attribute already carries the original.

### B6. SQL INSERT: a "quoted" table-name part is emitted verbatim
`sql_insert.rs` `is_quoted` only checks the first and last character, so a TableName setting
part like `"t"; DROP TABLE x; --"` (or `[a]; ...]`) is written into the script unescaped. It is
the user's own setting, but a saved transfer can be shared. Validate the inside of a quoted part
(doubled closing quotes only) or re-quote it through `dialect.quote_identifier` after unquoting.

### B7. XML reader merges namespaced cells
`xml.rs` `cell_name` uses `local_name()`: `<a:x>` and `<b:x>` in a row map to the same column,
the later one overwriting the earlier. Use the qualified name (or prefix) when the local names
clash.

### B8. SOCKS client: password without user is dropped silently; empty host accepted
`crates/gogosql-tunnel/src/socks.rs`: `with_auth = !proxy.user.is_empty()`, so a configured
password with an empty user sends no credentials and fails later as "no acceptable
authentication method" (or connects unauthenticated). `connect_request("")` sends ATYP 3 with
length 0. Refuse both up front with a clear message. (Timeouts are covered: lib.rs wraps the
call in `CONNECT_TIMEOUT`.)

### B9. ssh_config: every `Match` block is ignored; Include fan-out unbounded
`crates/gogosql-tunnel/src/ssh_config.rs` `parse_into`: `"match" => *active = false` skips also
`Match all` and `Match host <pattern>`, which many configs use instead of `Host`. Support at
least `all` and `host`/`originalhost` criteria. Separately, depth 16 bounds nesting but not
breadth: a glob Include matching the file itself reads N^16 files; keep a set of files already
on the current include stack.

## Checked, no problem
- JSON parser: depth limit 512, lone surrogates refused, strict UTF-8, BOM skipped, two-pass with
  rewind holds one record; writer escapes control characters; non-finite floats quoted.
- XML reader: unknown entities refused (no entity expansion), whitespace kept, attribute
  unescaped; writer sanitizes values and the `name` attribute, validates root/row names.
- ODS reader: repeat counts clamped (rows, columns), expansion budget per row, `text:s` charged,
  annotations excluded, typed values preferred over display text; writer escapes, typed cells.
- Excel writer: constant-memory mode, cell text clipped, out-of-range dates as text, big ints as
  text; `write_string` never makes formulas.
- Parquet reader: `get_bytes` bounded by file length, row-group value counts checked, reads in
  bounded steps, repeated columns refused, Float16 LE correct, nanos before 1970 floor.
  Writer: lossless plan (falls back to text), exact decimal unscaling, coded lossy error.
- CSV: delimiter validated both ways, RFC 4180 quoting, strict UTF-8 decode with line number.
- HTML writer escapes title, headers, cells. Spool: private temp file, validated on read.
- SOCKS reply parsing (versions, bound address skipped), RFC 1929 lengths.
- ssh_config wildcard is linear, `IdentityFile none`, first value wins.
- Manifest: id alphabet and length, reserved state stem and Windows device names, duplicate
  ids, setting validation; custom-section parser bounds-checked (LEB128 shift capped).
- Plugin UI dialog: size cap, table rows cut, choice value normalized.
- host.rs from line 960: `describe` only (error chain), fine.

## Files read
transfer/formats: csv.rs, json.rs, xml.rs, excel.rs, ods.rs, parquet.rs, sheet_stream.rs,
html.rs (sink), sql_insert.rs (begin/flush/split), mod.rs; transfer: spool.rs (non-test),
text.rs (`to_element_name`, `comment_text` only).
tunnel: socks.rs, ssh_config.rs.
plugins: lib.rs, manifest.rs, store.rs, ui.rs, host.rs 955-970.

## Files left
transfer: copy.rs, endpoint.rs, catalogue.rs, colors.rs, lib.rs, registry.rs, errors.rs,
encoding.rs, saved.rs, format.rs, inference.rs, text.rs (rest), insertable.rs;
formats/fixed_width.rs, formats/markdown.rs, formats/html.rs (`style`, header part).
plugins: errors.rs.

## Resolution

All 13 fixed with tests: plugin ids compared ignoring case and modules verified against their hash before each run (GGS-PLG-0012); sheet readers send an end marker (GGS-TRF-0039); Excel cell positions and Parquet decimal scales are bounded (GGS-TRF-0041); JSON, XML and Parquet names go through unique_names; JSON records capped (GGS-TRF-0040); CSV header guarded and over-wide rows refused (GGS-TRF-0042); XML element names valid and qualified; quoted SQL table parts checked; SOCKS refuses empty user or host; ssh_config supports Match all/host/originalhost and reads each Include once.
