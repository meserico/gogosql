# Audit: Interface documents: query builder, object editors, debugger tab, coverage pass (cycle 21)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 21 – documents (part 2): query_builder, object_editor, trigger_editor, routine_debugger

Read completely (test modules skipped):
- query_builder.rs 1-420, 420-840, 840-1260, 1260-1680, 1680-2098
- object_editor.rs 1-400, 400-800, 800-1093
- trigger_editor.rs 1-395
- routine_debugger.rs 1-400, 400-800, 800-1099

NOT read (context limit, left for the next pass): dashboard.rs (1358), reports.rs (1155),
activity_monitor.rs (780), query_store.rs (760), monitor.rs (664), snapshot.rs (327),
canvas.rs (265), er_print.rs (1617), pdf_font.rs (1295), welcome.rs (211), plugin_panel.rs (57),
mod.rs (192).

## Summary: 0 alta, 0 media, 7 bassa

### [BASSA] "Load SQL" a second time leaks the first load's task
`crates/gogosql-ui/src/documents/query_builder.rs:890-941` (`start_load`), `:941`
`self.loading = Some((read, pending))` replaces an in-flight load without cancelling it. Scenario:
the user presses OK on "Load SQL", then reopens the dialog and loads another statement before the
first definitions arrive: the first task keeps reading every table definition from the server and
stays in the Task Center, its result discarded. Fix: `if let Some((_, p)) = self.loading.take() { p.cancel(); }`
at the top of `start_load` (same for `adding` on `Query_Clear`, whose in-flight boxes reappear on a
cleared design).

### [BASSA] Load SQL matches catalogue tables case-insensitively on case-sensitive engines
`query_builder.rs:904-915`
The table named in the loaded statement is matched with `eq_ignore_ascii_case` for name and schema.
On PostgreSQL (or any engine where quoted names are exact) with both `"Orders"` and `orders`, the
first one in the catalogue wins, so the box shows the wrong table's columns. Fix: compare with
`session.dialect().identifier_rules().same(..)` (the rule the view editor already uses).

### [BASSA] View editor: whitespace around the name counts as a rename
`object_editor.rs:298-306` (`is_renaming`), `:308-310`, `:359-378`, `:395-404`
`is_renaming` compares the untrimmed `self.name` with `original_name`, while the save trims it.
Typing a trailing space marks the tab unsaved, enables Save and shows the "will rename" badge; Save
then sends a plain replace (the trimmed names are the same) but notifies "View_Renamed". Fix: trim
in `is_renaming` (`same(self.name.trim(), &self.original_name)`).

### [BASSA] Routine editor drops a failed signature reload silently
`object_editor.rs:951-958`
`if let Some(Ok(Some(reloaded))) = take_finished(&mut self.reloading)` ignores `Err` and `Ok(None)`:
after a save that changed the signature, a failed re-read leaves the old parameter form and call
with no message. Fix: report non-cancelled errors through `state.report(&e, "Error_MetadataLoadFailed")`.
Also `finish_save` (`:788`) overwrites a running `reloading` without cancelling it.

### [BASSA] Format and EditorEnv duplicated across the three object editors; per-frame clone in the trigger editor
`object_editor.rs:415-421`, `:1078-1083`; `trigger_editor.rs:225-231`, `:372-381`
The "Format" step is written three times, and the trigger editor builds its own `EditorEnv`
instead of `object_editor::editor_env`, cloning `dialect.splitter_options()` every frame
(`let splitter = dialect.splitter_options().clone();`, an allocation per frame, against rule 4).
Fix (rule 5): one shared `format_editor(&mut CodeEditor, &dyn Dialect)` helper and make
`editor_env` `pub(super)` for the trigger editor, borrowing the splitter options.

### [BASSA] Debugger tab stuck on "cannot read" when its session closes while loading
`routine_debugger.rs:1014-1018` with `:579-582`
`on_session_closed` sets `Stage::Parameters` unconditionally. If the routine definition is still
being read, the pending task is dropped (not cancelled) and `definition` stays `None`, so the tab
shows `Designer_CannotRead` for good, with no way to retry. Fix: when the stage is `Loading`, cancel
it and set `Stage::Loading(None)` (re-read on the next frame) or keep it; only a `Debugging` stage
needs to go back to `Parameters`.

### [BASSA] Debugger variables panel clones every value per frame
`routine_debugger.rs:908`
`variable.value.clone().unwrap_or_else(|| "NULL".into())` allocates a String per variable every
frame (values can be long text). Fix: `let shown: &str = variable.value.as_deref().unwrap_or("NULL");`.

## Resolution

Clear cancels pending box reads; loaded tables match the catalogue under the engine's identifier rules; a failed signature reload is reported; one source_editing module serves the view, routine and trigger editors; the debugger tab reloads when its session closes while loading; no per-frame clones. The view-rename finding was a false positive, kept as a regression test.
