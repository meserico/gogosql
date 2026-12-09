# Audit: Interface: table designer, object, trigger and data editors (cycle 38)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 38, A9a: table designer, object editors, trigger editor, data editor

Files read in full (non-test code): crates/gogosql-ui/src/documents/table_designer.rs (1-2161),
object_editor.rs (1-1096), trigger_editor.rs (1-389), data_editor.rs (1-779).

## MEDIA

1. **table_designer.rs:1848-1857 — edits made after pressing Apply are thrown away.** The Apply
   dialog runs a copy of `design.script` taken at click time, but the designer stays editable while
   the dialog is open. When `applied` is raised, `self.design.take()` discards the whole design and
   re-reads the table, so any column/index/key edited between the click and the run is lost without
   a word (`has_unsaved_work` was true a moment before). Fix: remember the script (or revision)
   that was sent; on `applied`, if the design moved on since, keep it and `rebase` it on the
   re-read table (the same path as REREAD) instead of replacing it; or lock the design while an
   apply is outstanding.

2. **object_editor.rs:682-688, 733-770 — routine Save allowed while the signature reload runs.**
   After a save that renamed the routine or changed its signature, `finish_save` starts
   `reloading`, but `can_save` does not look at `reloading`. A second Save (Ctrl+S) before the
   reload lands writes `write_routine_replace(definition, body)` with the stale `definition` (old
   name / old parameter list): engines that DROP then CREATE drop the old name (already gone or
   wrong overload) and the CREATE then collides with the routine just saved. Fix: `can_save`
   requires `self.reloading.is_none()` (and show it as the disabled reason).

## BASSA

3. **object_editor.rs:792-806 — a reload that returns `Ok(None)` is silent.** After a rename the
   reload may not find the routine; the form keeps the old definition (old name in the call and in
   the next replace) with no message. Report it like the error branch.

4. **object_editor.rs:283-291 vs 344-346 — untrimmed name in `is_renaming`.** `is_renaming`
   compares `self.name` untrimmed, `start_save` trims. Typing a trailing space shows "View_WillRename",
   enables Save, and the save notifies "View_Renamed" for what is really a plain replace. Use
   `self.name.trim()` in `is_renaming` (one owner of the trimmed name).

5. **object_editor.rs:314-337 / 690-713 — production confirmation saves the text current at
   confirm time, not what was shown.** The confirmation is a deferred `SAVE_CONFIRMED` that re-reads
   the editor; text typed while the dialog is open is saved unconfirmed. Capture the script in the
   request (or disable editing while the confirmation is pending).

6. **table_designer.rs:1077-1099, 1878-1881 — failed re-read after a partial apply.** `self.node`
   is set to the target name before the read; if only the original name is found, or nothing is,
   the node (title, snapshot, next re-read) names a table that may not exist; the `Err` is
   swallowed (not reported) in the rebasing branch. Set `node` from what was actually read, and
   report a non-cancelled error.

7. **table_designer.rs:1946-1958 — Apply stays enabled while an Apply dialog is already open**;
   a second click queues a second dialog for the same script (double DDL on accept of both). Track
   the outstanding apply and disable the button with a reason.

8. **table_designer.rs:673-692 — duplicate-name check uses `to_lowercase`, not the engine's
   identifier rules** (`rebase` uses `rules.same`). On engines with case-sensitive quoted names
   ("ID" and "id") the designer refuses a valid design. Rule 5: one rule for name identity; pass
   `dialect.identifier_rules()` into `name_problems`.

9. **table_designer.rs:807-813 — option value checked trimmed, written untrimmed**
   (`set_table_option(..., value)`); pass `value.trim()`.

10. **table_designer.rs:931, 1855, 1935, 2093 — `selected_column` is written but never read**:
    dead state (rule 5). Remove it, or use it.

11. **Per-frame allocation (rule 4).**
    - table_designer.rs:1152-1160: nine header `t(..).to_string()` per frame; pass `&str`.
    - table_designer.rs:1464-1467, 1601-1603: `column_choices()` and `column_labels()` build two
      `Vec`s of names every frame, twice (indexes and foreign keys); cache them with the design
      revision.
    - table_designer.rs:2003-2005: `format!("• {limitation}")` per limitation per frame; 1436-1437
      `format!` per key row.
    - object_editor.rs:836-842: `parameter.name.clone()` (or `tf`) per parameter per frame.
    - data_editor.rs:522: `self.table()` + `format!` each frame for the toolbar label (cache the
      qualified name once; the node does not change).
    - object_editor.rs:484 / trigger_editor.rs:321: `format!("{schema}.")` per frame.

12. **data_editor.rs:612-637 — "Use grid filter" mutates state before a load that may refuse.**
    The WHERE is rewritten and the grid's filter conditions cleared, then `load_page` can return
    early (unkeyed pending edits → "DataEditor_ApplyFirst"): the toolbar shows a WHERE that was
    never applied and the grid filter is gone. Check `pending_count`/keyless state first, or apply
    the filter change only once the load starts.

13. **trigger_editor.rs:339-350 / object_editor.rs:519-528 — Save button has no reason when
    disabled.** On a supported engine the tooltip is `on_hover_text` only, so a disabled Save (no
    change, unparseable text, save running) says nothing; add `on_disabled_hover_text` with the
    reason, as the data editor does.

14. **table_designer.rs:1538-1540, 1381-1383 — repeated identical accessible names.** Each
    index part's "Designer_Descending" checkbox and each part's combo ("Detail_Column") share the
    same name; a screen reader cannot tell parts apart. Include the index name / part number, as
    `FieldNames` does for the column grid.

## Checked, no defect

- data_editor paging SQL per placement, skip/fetch agreement (`paging` owner), stash of edits on
  page change, restore on read, Apply of other pages' edits, stale-apply guard (`reload_blocked`).
- trigger_editor apply-flag protocol (`strong_count == 1`), reload after save keeping typed text,
  rename follow.
- view rename refused without parsed parts; `follow_rename` id rewrite.
- Empty index / foreign-key definitions are skipped by `ddl.rs` (857, 787), so removing the last
  part in the UI writes no invalid DDL.
- Colours all from `Palette`; visible strings localized (SQL keywords WHERE/ORDER BY/CHECK/UNIQUE/
  NULL hint are literals by design).

## Resolution

Fixed with tests: edits made during Apply are kept and rebased; routine save waits for its reload; one save_blocked rule with visible reasons; confirmed saves run what was confirmed; names follow identifier rules; per-revision label cache; grid filter rule owned once; parts get distinct accessible names.
