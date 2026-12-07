# Audit: Interface: query builder, debugger, object editor, reports, printing (cycle 2)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 2: UI documents (part 2)

Area: `crates/gogosql-ui/src/documents/{query_builder,routine_debugger,object_editor,reports,pdf_font,er_print}.rs`
and `crates/gogosql-ui/src/editor/code_view/{mod,cursors,edit,folding,history,widget}.rs`.
All files were read in full (there is no `object_editor/` submodule directory).

## Findings

**Summary**: 3 alta, 7 media, 8 bassa

### [ALTA] "New report" saved while a user report is selected deletes the selected report
`crates/gogosql-ui/src/documents/reports.rs:676-688` and `:581-601`

The toolbar's + button (`Reports_New`) sets `self.editing` to a blank report but leaves
`self.selected` unchanged. On Save, `editor_window` treats `self.selected` (when it is a user
report) as the report being edited: `original = selected.name`, then
`p.reports.retain(|r| &r.name != name)` removes it before pushing the new one.

Scenario: the user clicks their report "Sales", clicks +, types "Stock", saves → "Sales" is gone
from the preferences for good. The Delete button is also shown for the new, unsaved report
(`report.user` is `true` for new reports). Clicking it deletes "Sales".

Fix: carry the original name inside the editing state (`editing: Option<(Report, Option<String>)>`,
`None` for a new report), use that instead of `self.selected`, and show Delete only when an original
exists. Also compare trimmed names (`retain(|r| r.name != report.name)` at :591 compares the
untrimmed name while the trimmed one is pushed, so " Sales" saved next to "Sales" makes a
duplicate). Saving a new report under an existing name silently overwrites that report. Ask first,
or refuse. Add a unit test for the save/delete logic (extract it as a pure function over `Vec<UserReport>`).

### [ALTA] Query builder "Save as view" bakes the preview row limit into the view
`crates/gogosql-ui/src/documents/query_builder.rs:1124-1137` (with `QueryDesign::new` :184-190)

`view_name_dialog` wraps `self.sql` in `write_create_view`. `self.sql` is written from `to_query()`,
which includes `row_limit` while "Limit rows" is ticked. That option is ticked by default with 200
(`has_row_limit: true, row_limit: 200`). The CREATE VIEW therefore contains `LIMIT 200` /
`TOP (200)` / `FETCH FIRST 200 ROWS ONLY`.

Scenario: the user designs `customers JOIN orders`, clicks Save as view. The view silently returns
at most 200 rows forever, and every report built on it gives wrong results. On SQL Server, a design
with a sort and no limit produces `CREATE VIEW … ORDER BY` and fails instead.

Fix: write the view's SQL from a copy of the query with `row_limit = None` (and without ORDER BY
where the dialect forbids it in views), in one helper used by the view path. Add a test that the
CREATE VIEW text has no limit. Update `docs/features/er-diagram-and-query-builder.md`.

### [ALTA] Print / Export PDF dialog loads and scans every installed font on the UI thread
`crates/gogosql-ui/src/documents/er_print.rs:1062-1066` → `pdf_font.rs:659-723, 603-623, 902-926`

On its first frame, `PrintPanel::show` computes `missing` with `diagram_fonts(tables, show_schema)`
inside `get_or_insert_with`, on the interface thread. With any non-Latin-1 name, `PdfFonts::for_texts`
calls `choose()`. When the known fonts do not cover everything, `choose()` walks every font
directory (depth 5) and `std::fs::read`s every `.ttf/.otf/.ttc` file in full. The fallback loop does
it up to `MAX_FALLBACKS` (4) more times. Each `known.clone()` also copies the bundled fonts
(`Source::Bundled(..).load()` does `to_vec()`).

Scenario: a diagram with a CJK or emoji column name on a machine with a few hundred fonts (or a
CJK `.ttc` of 20+ MB). The window freezes for seconds, or tens of seconds, when Print is opened.
This breaks "the interface never blocks" and contradicts the feature doc ("the window stays
responsive"). The job then does the whole scan again in the background.

Fix: compute the `PdfFonts` (and the missing list) in a background task when the panel opens, and
show a spinner or hint until it is ready. Reuse the result in the job instead of recomputing it.
Inside `for_texts`, scan the installed fonts once and keep the list. For fallbacks, prefer checking
coverage per face over re-reading every file per iteration.

### [MEDIA] Print falls into an error instead of the viewer when CUPS has no default printer
`crates/gogosql-ui/src/documents/er_print.rs:788-813`

When `lp` fails with a message, the loop goes on to `lpr`. When `lpr` then fails (same cause: "no
default destination"), it returns `Err` because `spooler == "lpr"`. The `xdg-open`/`open` fallback is
reached only when both binaries are missing. That contradicts the comment ("`lp` exists but there is
no default printer: the viewer can still print") and the feature doc.

Scenario: a Linux desktop with cups-client installed but no printer configured. Print shows
`Er_PrintFailed` and deletes the PDF instead of opening it in the viewer.

Fix: when a spooler exits non-zero with "no default destination" (or any failure while no printer
was chosen), fall through to the opener. Return `Err` only when a specific printer was named.
Extract the decision into a pure function and test it.

### [MEDIA] View editor cannot save a view whose definition the parser could not split
`crates/gogosql-ui/src/documents/object_editor.rs:223-237, 166-184`

When `view_statement::try_parse` fails, the editor shows the whole `CREATE VIEW … AS SELECT …` (by
design). On save, `build_view_statement(…, parts = None, …)` wraps it again:
`CREATE VIEW <name> AS\nCREATE VIEW <old> AS SELECT …`. `write_view_replace` then re-parses and
produces invalid SQL.

Scenario: a view whose CREATE text starts with something the reader does not handle (for example, a
comment or a SET option before CREATE). Every Save fails with an engine syntax error, so the editor
is effectively read-only for it. No data is lost, because `stop_on_error` is true.

Fix: when `parts` is `None`, treat the editor text as the complete statement. Send it to
`write_view_replace`/`write_view_rename` as is, without wrapping. Add a unit test.

### [MEDIA] Reports document rebuilds every report and reads the preferences every frame
`crates/gogosql-ui/src/documents/reports.rs:768, 353-374, 780-818`

`ui()` calls `self.reports()` every frame. That allocates every built-in report (about 10 long SQL
strings per engine) and clones the whole preferences snapshot (`prefs::snapshot().reports`). The
list then builds a `folders` Vec, clones each folder name, lowercases every name for the filter,
and clones a `Report` per click. This breaks rule 4 (no allocation per frame).

Fix: cache the list (built-ins per engine as `&'static` data, user reports refreshed when
`prefs` changes or after `editor_window` saves). Compute the filtered or grouped view only when
the filter or the list changes.

### [MEDIA] "Open dashboard" menu reads the directory on the UI thread every frame
`crates/gogosql-ui/src/documents/reports.rs:740-763`

While the menu is open, `std::fs::read_dir(dashboards_dir)` runs inside the menu closure every
frame. That is blocking I/O on the interface thread (slow on network or roaming profiles).

Fix: list the folder once when the menu opens (or in the background) and cache the list.

### [MEDIA] Built-in health report names and folders are not localized
`crates/gogosql-ui/src/documents/reports.rs:51-311`

Names and folders such as "Database sizes", "Largest tables", "Storage", "Performance" and
"Activity" are English literals shown in the report list and in the parameter-window title. That
breaks "every visible string is localized". "SQL" at :561 is acceptable, as is the chart hint.

Fix: give `builtin()` localization keys (`Reports_Builtin_DatabaseSizes`, `Reports_Folder_Storage`
…) in all five resource files, resolved with `t()` when shown. Keep identity on a stable id, not
on the translated name (`report_params` is keyed by `report.name` too).

### [MEDIA] Query builder: per-frame allocations and an unvirtualized table list
`crates/gogosql-ui/src/documents/query_builder.rs:1157-1186, 1233-1249, 913-936, 1369`

- `tables_panel` lays out every catalogue node each frame (no `show_rows`) and allocates
  `n.name.to_lowercase()` per node per frame. On a catalogue of tens of thousands of tables this is
  heavy every frame.
- `diagram` clones the alias and column name of every column into `column_rects` every frame,
  and calls `is_selected` (a linear scan of the outputs) per column.
- `having_and_unions` rebuilds `columns` (a `(String, String)` clone of every column), `aggregates`
  and `operators` every frame.

Fix: keep a lowercased index refreshed when `available` changes, and use `ScrollArea::show_rows`.
Borrow `&str` in `column_rects`. Precompute a `HashSet` of selected outputs once per frame (or on
change). Build the HAVING column list on `refresh()`.

### [MEDIA] Routine debugger source pane copies and lays out the whole routine every frame
`crates/gogosql-ui/src/documents/routine_debugger.rs:721-785`

`source_ui` clones the source (`.to_string()`) every frame, allocates `text.replace('\t', "    ")`
and `format!("{number:>4}")` for every line, and paints every line (no `show_rows`, no
clipping check). A 5,000-line package body re-lays-out 5,000 lines per frame while the debugger
repaints.

Fix: borrow the source, cache the tab-expanded lines per routine (they change only with
`snapshot.sources`), and use `ScrollArea::show_rows` with the fixed `row_height`. `scroll_to_line`
can use `row_height * (line - 1)`.

### [BASSA] Unlocalized "arg" marker in the debugger variables grid
`crates/gogosql-ui/src/documents/routine_debugger.rs:826-831`

`VariableClass::Argument => "arg"` is shown to the user. Use a localized key, or an icon with a
localized hover.

### [BASSA] Misplaced doc comment in the routine debugger
`crates/gogosql-ui/src/documents/routine_debugger.rs:922-934`

"A localization key when the text is one, else the text itself." sits above `shortcut()` instead of
`t_or_raw()`. Move it.

### [BASSA] Routine debugger: the definition is read on an untracked thread that can hang the spinner
`crates/gogosql-ui/src/documents/routine_debugger.rs:308-314, 491-523`

`std::thread::spawn` is used instead of `state.spawn`, so the read is not in the Task Center and
cannot be cancelled on close. If the thread dies, `try_recv` returns `Disconnected` forever and the
document spins forever (only `Ok` is handled). Use the task service, or handle `Disconnected` by
setting `load_error`.

### [BASSA] Routine/view editors: per-frame clones and formatting
`crates/gogosql-ui/src/documents/object_editor.rs:470, 951, 927, 736-741`; `routine_debugger.rs:591`

`dialect.splitter_options().clone()` every frame (both editors), `self.call()` (writing the routine
call) every frame, and `format!("{:?}")` plus `t(&format!(...))` per parameter per frame. Cache the
call text when the values or definition change, and borrow the splitter options.

### [BASSA] Routine editor does not cancel its reload task on close
`crates/gogosql-ui/src/documents/object_editor.rs:790-794`

`on_close` cancels `loading` but not `reloading` (started after every save). Cancel both.

### [BASSA] Print panel widget ids are not salted per document
`crates/gogosql-ui/src/documents/er_print.rs:967, 973, 1026`

`Id::unique("er_print_panel")`, `Grid::new("er_print_grid")` and `"er_print_printer"` are global.
Two ER documents with their print panels open share window and combo state. Salt them with the
document id.

### [BASSA] Temporary print file has a fixed, shared name
`crates/gogosql-ui/src/documents/er_print.rs:1131-1143`

`gogosql-er-<stem>.pdf` in the shared temp folder. Two prints of the same diagram in quick
succession (or two app instances) overwrite and delete each other's file while the viewer still
reads it. Add a unique suffix (pid plus counter, or a `tempfile` name).

### [BASSA] Code view: the whole buffer is re-tokenized up to twice per edit frame
`crates/gogosql-ui/src/editor/code_view/widget.rs:415-425, 432-434`; `edit.rs` (every edit collects `Vec<char>`)

After an edit followed in the same frame by Up/Down/PageUp/PageDown or Ctrl+Alt+Up/Down,
`relayout` runs `folding.update` (a full tokenize) and the unconditional `if changed {
folding.update }` at :433 runs it again. Every edit primitive in `edit.rs` also collects the full
buffer into `Vec<char>`, and `history::record` diffs the full text. That is several full passes and
allocations per keystroke on large scripts. Skip the second `update` when `relayout` already ran
for this revision (track the revision the regions were read at). In the longer term, pass the cached
`Lines` and a shared `Vec<char>` per revision to the edit functions.

Also noted, verified correct: the cycle-1 per-frame caching in `widget.rs` (`LayoutKey` plus
`probe` proxy, `lines` per revision, `outside_edits` gating `sync`) is consistent. The text is
mutated only through `CodeEditor::set_text` (which bumps `outside_edits`) and the view itself, so
undo diffs always match the buffer and `history::apply` cannot hit a non-char boundary. The fold
offset maps (`DisplayMap`), `Cursors::normalize`, `Lines::of` and the composite-glyph walk in
`pdf_font::components` are bounds-safe on malformed input.

## Resolution

All 18 fixed: saving or deleting a report only touches the report being edited (with a name check and a UI test); Save as view drops the preview limit and sorts; print fonts are chosen in the background from a coverage index; printing without a default printer opens the PDF; unsplittable views are saved as written; built-in report names localized; per-frame work cached in reports, query builder and the debugger.
