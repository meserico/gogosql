# Audit: Transfer formats, tunnels and plugins, coverage pass (cycle 20)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 20 coverage audit: transfer formats, tunnel SOCKS, plugins host

## Summary: 1 alta, 2 media, 9 bassa

Read fully (test modules skipped): gogosql-tunnel/src/socks.rs; gogosql-plugins/src/host.rs, manifest.rs,
ui.rs; gogosql-transfer/src catalogue.rs, colors.rs, copy.rs, encoding.rs, endpoint.rs, format.rs,
registry.rs, saved.rs, spool.rs, formats/html.rs, markdown.rs, xml.rs, json.rs, excel.rs, ods.rs,
parquet.rs, db_copy.rs 1-414.

**NOT read (context limit), still to audit:** `crates/gogosql-transfer/src/service.rs` lines 1-2606
(the whole non-test part) and `crates/gogosql-transfer/src/db_copy.rs` lines 945-955.

### [ALTA] ODS import: `<text:s text:c="N"/>` expands without any memory bound
`crates/gogosql-transfer/src/formats/ods.rs:330-333`
Every `<text:s>` inside a cell paragraph appends up to 10,000 spaces (`repeat_count(.., 10_000)`) to
the paragraph string, and nothing limits it: `ExpansionBudget` only counts the copies made by
`number-columns-repeated` in `push_cells`, and the paragraph is built before that. One element of
about 25 bytes turns into 10,000 bytes (a 400x expansion), and zip deflate shrinks the repeated
element to almost nothing on disk.
Scenario: a crafted .ods whose `content.xml` holds one cell with a few million
`<text:s text:c="10000"/>` elements (a few hundred KB compressed). On import or preview the reader
thread allocates tens of GB for that one cell, and the app runs out of memory and aborts.
Fix: charge the space runs, and the text appended to the open cell's paragraphs in general, to the
row's `ExpansionBudget` (or to a per-cell cap). Fail with `RowExpandsTooMuch` once the budget is
passed. Add a test with a crafted `content.xml`.

### [MEDIA] JSON import silently drops every record that is not an object
`crates/gogosql-transfer/src/formats/json.rs:599-606, 641-650`
`load` takes column names only from `Json::Object` records. `read_batch` fills a row only from an
object and gives any other record (array, scalar) an all-NULL row (or an empty row when no column
was found). A file such as `[[1,"a"],[2,"b"]]` or `[1,2,3]` previews and imports as rows of nothing,
with no error. That is silent data loss.
Fix: either map array records by position (`column1..n`, width = the longest array) and a scalar
record to a single `value` column, or fail with a coded, localized error naming the first
non-object record. Test both shapes.

### [MEDIA] Plugin manifest accepts empty command/format titles and an empty extension
`crates/gogosql-plugins/src/manifest.rs:174-191`
`validate` checks ids but not `CommandSpec::title`, `ExportFormatSpec::title`, or an empty
`extension` (`"".chars().all(..)` is true). The UI uses them as is: an empty menu or palette entry
(`workspace/plugins.rs:225`), and the save filter becomes `"."` (`workspace/plugins.rs:1429`), so the
exported file gets no extension.
Fix: require a non-blank title for commands and formats and a non-empty extension (or fall back to
the id in one place), with a manifest test.

### [BASSA] Plugin `log`/`notify`/`editor_insert`/`output_write` copy guest memory before checking caps
`crates/gogosql-plugins/src/host.rs:348, 366, 418-419, 431-432`
`read_text` copies the whole `len` bytes (up to the 64 MiB memory cap) and only then truncates to
4000/1000 chars or checks `add_output`. A plugin calling `log(ptr, 64MiB)` 1000 times makes the host
copy 64 GB within the time limit.
Fix: for log and notify, read at most `4 * 4000` / `4 * 1000` bytes. For the output functions, call
`add_output(len)` before `read`.

### [BASSA] SOCKS5 replies: version bytes not checked
`crates/gogosql-tunnel/src/socks.rs:37-43, 49-58`
The auth sub-negotiation reply (`r[0]` must be 1) and the CONNECT reply (`head[0]` must be 5) are not
validated. A non-SOCKS peer that happens to answer with a zero second byte is taken as success.
Fix: check both version bytes and return `err("bad reply")`.

### [BASSA] Parquet: DATE columns are written as timestamps and come back as DateTime
`crates/gogosql-transfer/src/formats/parquet.rs:132`
`storage_for(ValueKind::Date)` → `Storage::Timestamp`. A Date exported and re-imported (or opened in
an analytics tool) becomes a midnight timestamp, and an import that creates a table infers a
datetime column. Parquet has a DATE logical type (INT32 days), and the reader already decodes it
(lines 841-846).
Fix: add `Storage::Date` (INT32 + `LogicalType::Date`).

### [BASSA] Parquet reader ignores a negative decimal scale
`crates/gogosql-transfer/src/formats/parquet.rs:713`
`scale.max(0)` drops a negative scale, so an unscaled 123 with scale -2 reads as 123 instead of
12300: wrong value. Fix: append `-scale` zeros when the scale is negative.

### [BASSA] `args_of` drops unparsable arguments, which shifts positions
`crates/gogosql-transfer/src/db_copy.rs:108-119`
The doc says the arguments are "kept in their positions", but `filter_map` removes any argument
that does not parse (for example the negative scale in Oracle `NUMBER(10,-2)`), so `[10]` maps to INT.
NUMBER(10,-2) holds 12-digit values, which overflow INT on the target.
Fix: parse signed values (map a negative scale to `Decimal(p - s, 0)`), or keep a placeholder so the
positions hold.

### [BASSA] Per-cell allocations in the text sinks
`formats/xml.rs:322, 362` (`"  ".repeat(level)` per cell, `xml_sanitize` of the column name per cell
per row); `formats/json.rs:726, 770` (`NEW_LINE.to_string()+"  "` and a new `String` per row);
`formats/ods.rs:941-977` (`Vec<char>`, two `String`s and `format!` per cell). The ODS struct comment
at line 668 claims per-row allocation only.
Fix: precompute the escaped name attributes and the indent strings once in `start`, write into a
reused buffer, and have `paragraph` write into `out` directly over `char_indices`.

### [BASSA] `export_catalogue` sort allocates on every comparison
`crates/gogosql-transfer/src/catalogue.rs:52-58`
Each comparison clones and lowercases the schema and the names: O(n log n) allocations on catalogues
with thousands of objects. Fix: `sort_by_cached_key`.

### [BASSA] Misplaced doc comment and duplicate error helpers
`formats/ods.rs:865` ("Writes one line of a cell as an ODF paragraph.") sits on `struct Typed` instead
of `fn paragraph` (line 940). `format.rs:262-269`: `not_supported` and `invalid_operation` are
identical; keep one.

### [BASSA] Markdown export: a NULL cell is indistinguishable from an empty string
`crates/gogosql-transfer/src/formats/markdown.rs:96`
NULL is written as an empty cell, while HTML writes `NULL`. Fix: write `NULL` (or the configured
null text) so the two writers follow the same rule, and update docs/features accordingly.

## Resolution

All 12 fixed: ODS runs of spaces count against the per-row budget; JSON records that are not objects are refused by number (GGS-TRF-0034); plugin manifests need titles and an extension, and every plugin error carries a GGS-PLG code through one PluginError type; host copies capped before copying; SOCKS5 reply versions checked; Parquet DATE and negative scales; copy type arguments never shift; fewer per-cell allocations; one NULL display for Markdown and HTML. The error-code uniqueness test now covers every crate and found one collision, fixed.
