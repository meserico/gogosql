# Audit: Interface: documents (cycle 15)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 15: crates/gogosql-ui/src/documents/

## Summary: 0 alta, 3 media, 9 bassa

## Coverage

Read in full with the Read tool:
- table_designer.rs 1-2217
- object_editor.rs 1-1314
- trigger_editor.rs 1-418
- sql_editor.rs 1-1316
- sql_editor/studio.rs 1-2434
- sql_editor/source_map.rs 1-136
- data_editor.rs 1-1001
- er_diagram.rs 1-2712
- er_print.rs 1-1543
- pdf_font.rs 1-1295
- query_builder.rs 1-2292
- snapshot.rs 1-327
- mod.rs 1-192
- canvas.rs 1-256
- plugin_panel.rs 1-57
- welcome.rs 1-211
- activity_monitor.rs 1-780
- dashboard.rs 1-1349
- monitor.rs 1-664
- query_store.rs 1-749

- reports.rs 1-1155 (read in two passes)
- routine_debugger.rs 1-1189 (read in two passes)

Nothing was left unread.

## Cycle 12 fixes: verified

- **Stable column ids.** ColumnId and ColumnRef hold stable row ids, and sync_key_order works by id. The test `renaming_a_key_column_keeps_the_key_order` is present.
- **The identifier rule.** object_editor uses `rules.same` in follow_rename and in is_renaming. name_error accepts the name the view already has. canvas::collect_tables matches schema names with `IdentifierRules::same`.
- **Rename follow.** object_editor and trigger_editor follow the new name after a save and reload. trigger_editor's derived cache is keyed on the editor revision.
- **Atomic apply.** The designer goes through `rollback_on_error(script_atomic)`, and `.signal(applied)` is raised only on success. data_editor's export uses table_of, and combine_filters puts each part on its own line.

## Findings

### [MEDIA] Data editor: changing page during an apply re-applies edits that were already written
data_editor.rs:569-596 (the toolbar's page, Refresh and Apply-filter buttons) and 287-304 (load_page).

**What is wrong.** Those buttons are disabled only while a load is running (`loading.is_none()`). Nothing checks `apply.is_some()`. During an apply, load_page does three things:
- it calls `grid.export_pending()`,
- it moves the edits that are being written into `restore`,
- it calls `grid.revert()`.

**Failure scenario.**
1. The user inserts rows and clicks Apply.
2. While the INSERT runs, the user clicks Next page.
3. The apply succeeds, but `restore` still holds the inserts.
4. Going back to the page restores them as pending edits, and the next Apply inserts the rows a second time.

**Fix.** Make load_page refuse to run while `self.apply.is_some()`, and disable the paging, Refresh and filter buttons with a "writing changes" hover reason. Add a kittest that clicks Next page during a pending apply.

### [MEDIA] Table designer and ER diagram: a partly failed non-atomic apply leaves a stale script
table_designer.rs:1924-1939 and er_diagram.rs:1135-1152.

**What is wrong.** On an engine whose DDL is not transactional (MySQL or MariaDB DDL, Oracle), a script that fails partway raises no signal (designer) and no APPLIED action (ER diagram). The statements before the failure did run. The design still diffs against the old `original`.

**Failure scenario.**
1. A script renames column a to b, then adds a bad constraint.
2. The rename succeeds and the constraint fails.
3. The user fixes the constraint and clicks Apply again.
4. The new script runs `RENAME COLUMN a TO b` again, which now fails because a no longer exists. The user cannot get out of this without closing the designer.

**Fix.** When the apply is not atomic and fails, re-read the table from the catalogue: rebuild `original` and keep the user's design re-diffed against it. Alternatively, report how many statements succeeded and re-read. The rule belongs in one place, the shared apply-outcome handler, used by both documents. Add a test with a fake session whose second statement fails.

### [MEDIA] SQL editor: Expand `*` can write into the wrong place
studio.rs:740-750 (the request) and 1346-1351 (the result applied).

**What is wrong.** The byte range of the `*` is computed from the text when the request is made. It is applied later through `select_bytes(a, b)` once the catalogue read returns. There is no check that the editor revision is unchanged.

**Failure scenario.** The user starts Expand `*` and keeps typing above the statement while the columns are read on a slow server. The column list replaces some other text, which corrupts the buffer, or lands in the middle of a UTF-8 character.

**Fix.** Store the editor revision with the request. When the result arrives and the revision has changed, drop it (or find the statement again). Add a test that edits between the request and the result.

### [BASSA] Table designer: an earlier load is not cancelled
table_designer.rs:923-931.

`start()` replaces `loading` without cancelling the read it replaces (for example the reload after an apply). The old task keeps running on the connection until it finishes.

**Fix.** Call `if let Some(p) = self.loading.take() { p.cancel() }` before spawning.

### [BASSA] Query store: plan reads that are replaced are not cancelled, and a late read can land on the wrong query
query_store.rs:291-317.

load_plans and load_plan replace `plans_pending` and `plan_pending` without cancelling the earlier task. The orphaned query still runs on the session. Separately, a plan read started for query A can finish after the user has picked query B, and it is then shown under B, because nothing records which query a plan belongs to.

**Fix.** Cancel the earlier pending task in both functions. In load_plans, also cancel `plan_pending`.

### [BASSA] Reports: "Load all" reads an unbounded result into memory
reports.rs:851-856.

When the limit is 0, `usize::MAX / 2` rows are requested and buffered into one ResultGrid. A large report can use up the machine's memory. This goes against rule 4 (stream rather than buffer).

**Fix.** Cap the request at a bounded maximum, the same one the SQL editor's grid uses. Point the user to Export (which streams) for anything larger.

### [BASSA] ER print: paper names are not localized
er_print.rs:49-56.

`Paper::label` returns "Letter" and "Legal" as visible text, without going through `t()`.

**Fix.** Add `ErPrint_Paper_Letter` and `ErPrint_Paper_Legal` (with A4 and A3 for consistency) to the five language files.

### [BASSA] ER print: the diagram's operators are copied into every page
er_print.rs:577-591.

When the diagram is tiled across pages, its whole content stream is written again for each page. A large diagram printed on many pages grows the PDF by a factor of the page count.

**Fix.** Write the diagram once as a Form XObject. Each page then draws it with its own clip and `cm` offset.

### [BASSA] SQL editor: a newly saved keyword can be missed
studio.rs:1840 and 1976.

reload_keywords returns early while a scan is already running. A query saved during that scan does not get its keyword until the next reload.

**Fix.** Set a "dirty" flag when a reload is asked for during a scan, and run the scan again once it finishes.

### [BASSA] Dashboard: per-frame clone of every variable's value
dashboard.rs:486-491.

variables_bar clones `spec.selected` twice per variable on every frame, for `before` and for `shown`. These are small allocations on every frame, against rule 4.

**Fix.** Compare through the combo's `changed()` response, or keep a revision counter, instead of cloning. Borrow `&spec.selected` for the selected text.

### [BASSA] Oracle tablespace report assumes 8 KB blocks
reports.rs:245 (Reports_Builtin_TablespaceUsage).

**What is wrong.** `used_space * 8192` and `tablespace_size * 8192` hard-code the block size.

**Failure scenario.** A tablespace with 16 KB or 32 KB blocks reports half or a quarter of its real size.

**Fix.** Join `dba_tablespaces` and multiply by `t.block_size`.

### [BASSA] Debugger: the source cache misses an edit that keeps the same length
routine_debugger.rs:757-764.

**What is wrong.** `source_lines` counts as fresh when the routine id and `source.len()` are unchanged.

**Failure scenario.** A routine recompiled with a same-length change, for example one digit swapped for another, keeps showing the old lines. The breakpoint gutter and the current-line highlight then point at text that is no longer there.

**Fix.** Key the cache on a hash of the source, or on a revision from the snapshot.

## Notes, not findings

- table_designer's name_problems compares duplicate names without case even on engines where quoted names are case-sensitive. This is conservative: it refuses names that would be valid, but never lets an invalid one through.
- In activity_monitor, Kill takes only ids that the provider's `kill_session_sql` parses (Oracle checks `sid,serial` as two u32). No SQL is injected.
- In query_store, the force and unforce SQL embeds only i64 values parsed from the list. No SQL is injected.

## Resolution

All 12 fixed: the data editor blocks page changes while edits are written; a partly applied script on engines without transactional DDL makes the table designer and the ER diagram re-read the catalogue and rebase the design, so the next Apply runs only what is left; a stale Expand * result is dropped; designer and query-store reads are cancelled when replaced; Load all is capped; ER print paper names localized and the diagram written once per PDF; Oracle tablespace sizes use the real block size; the debugger source cache follows the source revision; run-log marks use a glyph the monospace fonts have; culture-dependent tests made stable.
