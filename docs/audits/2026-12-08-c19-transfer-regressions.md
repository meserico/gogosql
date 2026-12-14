# Audit: Transfer: regressions from cycles 15 to 18 (cycle 19)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 0 alta, 1 media, 5 bassa

Scope: crates/gogosql-transfer/src, crates/gogosql-tunnel/src, crates/gogosql-plugins/src.
Read: the full diff e945fe3~1..HEAD of all 19 changed files (host.rs, store.rs, db_copy.rs, errors.rs,
formats/{csv,excel,fixed_width,json,mod,ods,parquet,sheet_stream,sql_insert}.rs, inference.rs,
insertable.rs, service.rs, text.rs, tunnel lib.rs, ssh_config.rs), plus db_copy.rs:415-944 in full,
service.rs:440-760, 1490-1530, parquet.rs:190-230, 777-1000, and import_wizard.rs:565-600 for comparison.
NOT read in full this cycle (context budget): the rest of service.rs (2840 lines), the rest of
db_copy.rs, parquet.rs, ods.rs, json.rs, excel.rs, host.rs, and the unchanged files (catalogue, colors,
copy, encoding, endpoint, format, registry, saved, spool, html, markdown, xml, socks, manifest, ui).

Cycle 15 fixes verified correct: one upsert builder (`Upsert::statement`) used by copy and import with
the overriding clause; Oracle `NUMBER(*, s)`; comment sanitiser used by structure scripts and the
INSERT sink (CR, LF, NEL, U+2028/2029); exact decimals (bounded shift, 1000-digit cap); `unique_names`
shared by CSV/fixed width/Excel/Calc/query shape; per-hop credentials (`FirstJump`/`LaterJump`, docs
updated); streaming Parquet (lockstep readers, `rows_left`, `div_euclid`); Calc leading gaps; sheet
limits shared; `SheetStream` finished flag; plugin orphan states; `IdentityFile none`.

### [MEDIA] Database copy into an existing table writes into the target's computed/generated columns
`crates/gogosql-transfer/src/db_copy.rs:334` and `:736-760`. Cycle 15 made import probe the *target*
for derived columns (`insertable::derived_columns_probe`, used only in `service.rs:1975`). The copy
still decides derived columns from the *source* definition (`is_derived_between`, line 334) and probes
the target only for ALWAYS identities (line 738). Scenario: copy `orders` (plain column `total`) with
mode Append/Truncate into an existing target table where `total` is `GENERATED ALWAYS AS (...) STORED`
(PostgreSQL), a computed column or `rowversion` (SQL Server), or a virtual column (Oracle/MySQL): every
INSERT fails ("cannot insert into column total"). It is also two rules for one question (CLAUDE.md rule
5): import and copy decide "which target columns can take a value" differently. Fix: move
`unwritable_columns`/`insertable_mappings` from service.rs into `insertable.rs` as one function over a
`DriverConnection` and target names, and call it from `copy_rows` too (for modes that keep an existing
table), dropping derived target columns as import does; update import-export-and-compare.md (copy
section) accordingly.

### [BASSA] Copy's identity probe swallows cancellation and lost connections
`db_copy.rs:744-748`: `target.run(...).unwrap_or_default()` turns any error, including
`GgsError::Cancelled` and a lost connection, into "no ALWAYS identity"; the copy then goes on and fails
later with a less clear error (or ignores the cancel until the next check). The import version
(`service.rs:1963-1970`) distinguishes these. Fix: share that `read` helper (falls out of the MEDIA fix).

### [BASSA] Upsert keyed on a column the insertable rule removed reports a misleading error
`db_copy.rs:792-797` and `service.rs:647-660`. On Oracle an ALWAYS identity primary key is removed from
the written columns, but `upsert_keys` still names it, so `Upsert::statement` returns `None` and the
user sees `UpsertNeedsKey` ("table has no primary key") / `NoUpsert`, although it has one. Fix: when a
key column was removed by the insertable rule, report a dedicated error naming the column (localized,
all five files), or refuse the upsert option for such a target up front.

### [BASSA] Import's derived-column probe drops the database part of a three-part name
`service.rs:1955-1982` with `insertable.rs:72-127`: `name_parts` splits `db.schema.table`, but only
`schema` and `table` reach the probe, which rebuilds `d.qualified_name(schema, table)`. On SQL Server
an import into `[otherdb].[dbo].[t]` runs `OBJECT_ID('[dbo].[t]')` in the current database: it finds
nothing (computed columns then fail the INSERT) or, worse, a same-named table's columns and drops
mappings that are writable. Fix: pass the full qualified name to the SQL Server probe
(`OBJECT_ID(N'[otherdb].[dbo].[t]')` and `otherdb.sys.columns`), or skip the probe when a database part
is present.

### [BASSA] The position-then-name lookup of saved column choices is written twice
`service.rs:1809-1828` (`create_table_statement`) and `crates/gogosql-ui/src/overlays/import_wizard.rs:574-588`
(`apply_pending_columns`) repeat the same three-step match (by `source_index`, then exact name, then
case-insensitive name among entries without a position). CLAUDE.md rule 5. Fix: one generic helper in
gogosql-abstractions (e.g. `find_by_source(items, index, name, |c| (c.source_index, &c.name))`).

### [BASSA] Stale duplicated doc comment on `read_column`
`crates/gogosql-transfer/src/formats/parquet.rs:805-806`: two doc lines ("Reads one column of a row
group as values." then "Reads `rows` values of one column; ..."), the first left over from before the
streaming change. Fix: drop the first line.

## Resolution

All 6 fixed: one TargetColumns rule asks the target which columns an INSERT may write, used by copy and import, with live appends into computed and generated columns; probe errors that mean cancel or a lost connection are passed on; an upsert keyed on a column the target fills is refused (GGS-TRF-0033); three-part names keep their database; one position-then-name lookup; stale doc comments fixed.
