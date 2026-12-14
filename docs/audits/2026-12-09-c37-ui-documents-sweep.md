# Audit: Interface documents: sweep (cycle 37)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 0 alta, 0 media, 3 bassa

Method: pattern sweeps across every non-test file in crates/gogosql-ui/src/documents, then targeted reads (budget-limited: the area is about 25k lines).
The sweeps covered colours, fs/blocking calls, unwrap/expect/panic, unnamed widgets, literal strings, session calls outside spawn, per-frame sort/lowercase and request_focus.

### BASSA-1 query_builder.rs:1238: view-name dialog calls request_focus every frame
`view_name_dialog` calls `r.request_focus()` on every frame. Keyboard focus can never leave the name field, so Tab cannot reach OK or Cancel. Enter and Esc still work.
The SQL editor's own prompts focus only once, through the one-shot flag `prompt.focus` (sql_editor/studio.rs:1005).
Fix: use the same one-shot pattern. Store a `focus: bool` next to `view_name`, set it when the dialog opens, and consume it with `std::mem::take`.

### BASSA-2 query_builder.rs:910-918 and 943-953: catalogue loads ignore cancellation
`add` and `start_load` spawn `|_, _|` closures that never check the cancel token. The comment at 954 says "dropping that one's `Pending` cancels it". In fact the old task keeps reading `table_definition` for every table named in the statement until it finishes, and only its result is thrown away.
Fix: take `cancel` and call `cancel.check()?` before each `table_definition`, as er_diagram.rs:432/1140 and table_designer.rs:1065 do.

### BASSA-3 reports.rs:747, dashboard.rs:1024: hint text not localized
The literals `"bar x=month y=total"` and `"line x=at y=value"` are used as hint_text. They are chart-directive syntax examples, so they may be meant to stay untranslated. If so, a short comment should say that. Otherwise, move them to a localization key.

## Checked, no problem
- Colours: no `Color32::from_*` or hex literals in the area.
- UI-thread blocking: every `std::fs` and session catalogue/execute call runs inside `state.spawn`/threads: studio SavedOp, sqlcmd expand, reports list_dashboards, data_editor, object_editor, trigger_editor, table_designer, er_diagram and routine_debugger breakpoint store.
  - `pdf_font` installed_fonts is reached only from export work.
  - `list_sql_files` is called from a spawn in studio.rs:1876. It is also called from overlays/palette.rs, which is outside this area and was not verified.
- Auto-commit, Commit and Rollback in sql_editor.rs:501-536 are spawned. The session getters only take a short mutex.
- data_editor: paging, LoadMore and Apply are all gated by `reload_blocked`. Cross-page edits are kept through `restore`. Open in editor and Export go through `AppCommand`.
- Accessible names: every TextEdit, DragValue, Slider and Checkbox found is wrapped in `name_field`, `labelled_by` or `widget_info`, or carries a label.
- No `todo!`/`unimplemented!`/`panic!` outside tests. Non-test `expect` at pdf_font.rs:257 is guarded by a check in the constructor.
- Filter needles are lowercased once per frame against precomputed lowered caches (studio picker, reports, activity_monitor). This is negligible.

## Files read
Pattern sweeps covered all files.
- Targeted reads: data_editor.rs (ui and paging), sql_editor.rs (toolbar and transactions), sql_editor/studio.rs (I/O, prompts, picker), object_editor.rs, trigger_editor.rs and table_designer.rs (load paths, named fields), query_builder.rs (loads, view dialog), er_diagram.rs (loads, forms), reports.rs (listing), routine_debugger.rs (breakpoint store), pdf_font.rs (font scan), er_print.rs (controls).

## Files left (not read in full)
table_designer.rs, object_editor.rs, sql_editor.rs, sql_editor/studio.rs, query_builder.rs, er_diagram.rs, er_print.rs, dashboard.rs, reports.rs, routine_debugger.rs, monitor.rs, activity_monitor.rs, query_store.rs, canvas.rs, snapshot.rs, welcome.rs, mod.rs, plugin_panel.rs, source_editing.rs, sql_editor/source_map.rs.

## Resolution

Fixed: the query builder's view-name field takes focus once; its table loads check the cancel token; chart hints are localized.
