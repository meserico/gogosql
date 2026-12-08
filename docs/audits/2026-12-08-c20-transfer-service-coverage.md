# Audit: Transfer service, coverage pass (cycle 20)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 20 audit: crates/gogosql-transfer/src/service.rs (1-2606) and db_copy.rs 945-955

Read completely: service.rs 1-2606 (non-test part), db_copy.rs 860-960 for context. Earlier fixes
checked and found in place: TargetColumns rule (import `insertable_mappings`, `read_target_schema`,
script data `insertable_columns`), three-part names (`name_parts`/`target_columns`), unique headers
(`schema_of(.., true)` on every file export), streaming (`stream_query`, `Replayed`, rejected-rows
file written as rows are skipped), read-only refusal coded and localized.

## Summary: 0 alta, 2 media, 4 bassa

### [MEDIA] Structure-script failure reasons are hard-coded English shown in the UI
`crates/gogosql-transfer/src/service.rs:2121`, `:2135`, `:2150`

`plan_script` records "The engine gave no definition for it.", "This engine does not script
objects of this kind." and "Objects of this kind are not scripted." as the `error` of a
`ScriptedObjectResult`. `export_wizard.rs:1701` (`script_summary`) puts that text verbatim into the
`Transfer_ScriptIssues` notification. An Italian/German user scripting a sequence or a trigger gets
an English reason inside a localized message: breaks "every visible string is localized" and
"errors carry a code and a localization key".
Fix: make the reasons `TransferError` variants (code + key, added to all five resource files) and
store a `GgsError`/localized key in the result; the script comment can keep the technical English
text through `technical`.

### [MEDIA] ZIP export stages every object's whole file in the system temp folder
`crates/gogosql-transfer/src/service.rs:1359-1361`

`export_to_archive` writes each object to `std::env::temp_dir()/gogosql-export-<uuid>/` before
copying it into the archive. On Linux distributions where `/tmp` is tmpfs (Fedora, the development
machine, Arch…) that file lives in RAM: exporting a multi-GB table to a ZIP takes that much memory
(or fails with ENOSPC on a small tmpfs) even though the archive goes to a disk with room. Also
doubles the I/O on a different volume. Breaks rule 4 (memory first).
Fix: create the work folder beside the destination (e.g. `<archive>.<id>.parts/`, cleaned up the
same way), so staging uses the destination's disk; or stream each object straight into the archive
entry with the entry written to a seekable partial archive and abandoned on failure.

### [BASSA] Script with data: tables without a design use `SELECT *` and no identity switch
`crates/gogosql-transfer/src/service.rs:2515-2539`

When `table_definition` returned `None` (the plan fell back to the engine's CREATE text),
`insertable` is `None`, so the data is selected with `*` (computed/generated/rowversion columns
included) and `identity` is `None` (no `SET IDENTITY_INSERT ... ON`). Re-running such a script
fails on the first INSERT into a computed column or an explicit identity value. The TargetColumns
rule applied to imports and copies is not applied on this path.
Fix: read `TargetColumns` for the table (same probes `target_columns` uses) when no definition is
available, and use it for the select list, the overriding clause and the identity switch.

### [BASSA] One failing DROP script or data query aborts the whole structure script
`crates/gogosql-transfer/src/service.rs:2410`, `:2544-2564`

Definition reads fail per object (recorded in `plan.failures`, the rest still written), but
`endpoint.script(conn, node, ScriptKind::Drop)?` and the data `stream_query(...)?` propagate the
first error and the whole script is discarded (no SELECT permission on one table loses the script
of fifty). Inconsistent with the documented "one object that cannot be read is said in the script
and the result".
Fix: on a non-cancel error, record the object in `plan.failures` (and as a `--` comment) and go on;
for data, the sink must be able to abandon a begun table (write into a buffer per table or emit a
comment marking the table's data as missing).

### [BASSA] Misplaced doc comment on `IntoRow`
`crates/gogosql-transfer/src/service.rs:1111-1112`

"Moves rows to a writer a batch at a time; returns the number moved." belongs to `copy_rows`
(line 1132) but is the first line of the `IntoRow` trait's doc, which now reads as two unrelated
sentences, and `copy_rows` has no doc. Fix: move the line onto `copy_rows`.

### [BASSA] Database copy progress counts rows before they are written
`crates/gogosql-transfer/src/db_copy.rs:943-947`

`written += count; progress(written)` runs as soon as the batch is queued on the channel (capacity
1), before `write_block` commits it; the progress shown is up to two batches ahead of the target,
and when the writer then fails the last progress reported rows that were never written. The
`wrote.and(read)` ordering at 952-955 is correct (writer error first).
Fix: have the writer thread report progress after each `write_block` succeeds (send the count back,
or share an `AtomicU64` updated by the writer and read by `progress`).

## Not covered
Nothing left in the assigned range; the `#[cfg(test)]` module (2607-2816) was out of scope.

## Resolution

All 6 fixed: script and multi-object export failures carry coded, localized errors (GGS-TRF-0035 to 0037); ZIP exports stream each object into its entry with no staging; script data follows the shared insertable rule; a failing object is recorded and the script goes on; copy progress counts only committed rows; a misplaced doc comment moved.
