# Audit: Interface: documents (cycle 12)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 12: crates/gogosql-ui/src/documents/

## Summary: 1 alta, 2 media, 4 bassa

Read completely (Read tool, line ranges):
- table_designer.rs 1-700, 700-1449, 1450-2125 (whole file)
- object_editor.rs 1-600, 600-1193 (whole file)
- sql_editor.rs 1-700, 700-1311 (whole file)
- data_editor.rs 1-500, 500-988 (whole file)
- trigger_editor.rs 1-371 (whole file)

NOT read in this cycle (area too large, ~17k lines): activity_monitor.rs, canvas.rs, dashboard.rs,
er_diagram.rs, er_print.rs, mod.rs, monitor.rs, pdf_font.rs, plugin_panel.rs, query_builder.rs,
query_store.rs, reports.rs, routine_debugger.rs, snapshot.rs, welcome.rs,
sql_editor/source_map.rs, sql_editor/studio.rs.

### [ALTA] Renaming a column of a composite primary key reorders the key
`crates/gogosql-ui/src/documents/table_designer.rs:980-987, 1838-1849, 493-506, 429-439`

Every keystroke in a column's name box makes `columns_ui` return `changed`, and the caller then
runs `design.sync_key_order()` (and `refresh` runs it again). `sync_key_order` drops from
`key_order` every name no longer among the key columns and appends the new names at the end. The
rename is only propagated by `rename_column(old, new)` when the box loses focus, but by then the
old name has already been removed from `key_order`, so `rename_column` finds nothing to rename.

Scenario: table with PRIMARY KEY (a, b). The user renames `a` to `x`. After the first keystroke
`key_order` is `[b, x…]`; on focus loss it stays `[b, x]`. The generated ALTER drops and recreates
the primary key as (b, x): a silently different key (different clustering/index order, different
FK target column order) is applied with the rename.

Fix: make `sync_key_order` position-preserving per column row (e.g. track key membership by row
index / `original.name`, or rename the `key_order` entry in place as the name box changes, using
the name stored in `renaming`), rather than relying on the focus-lost rename. Add a unit test:
composite key, rename the first column via the same sequence the UI does (edit name, sync, then
rename_column) and assert the order is kept.

### [MEDIA] A case-only rename of a view or routine is saved but the tab does not follow it
`crates/gogosql-ui/src/documents/object_editor.rs:155-158, 282, 362-365, 740-742`

`ViewEditorDocument::is_renaming` compares names case-sensitively (`orders` -> `Orders` is a
rename, so the script creates `"Orders"` and drops `"orders"`), but `follow_rename` returns early
when `new_name.eq_ignore_ascii_case(&node.name)`. On engines with case-sensitive quoted
identifiers (PostgreSQL, Oracle, SQLite views via quoted names), the view is now `"Orders"` while
the tab's node still says `orders`: the title is stale, the snapshot restores a tab pointing at a
view that no longer exists, and the next save writes `write_view_replace(.., "orders", ..)`
against the dropped name. The same early return affects routines and triggers renamed by case
(lines 740-742, trigger_editor.rs:152-156). The test at object_editor.rs:1156-1158 enshrines the
wrong behaviour.

Fix: decide "is a rename" in one place with the same rule used to write the script (exact
comparison, as the quoted identifier is exact), and let `follow_rename` compare exactly; update
the test.

### [MEDIA] Data editor exports an unqualified table name when the node has no qualified name
`crates/gogosql-ui/src/documents/data_editor.rs:713-725` vs `270-275`

The grid shows and reads the table through `self.table()`, which falls back to
`dialect.qualified_name(schema, name)`. The Export event instead falls back to
`self.node.name` alone. For a node without `qualified_name` in a non-default schema (e.g.
`sales.orders` on PostgreSQL with `public` first in the search path, or `dbo` vs another schema on
SQL Server), the export reads a different (same-named) table or fails, while the editor shows the
right one.

Fix: use `self.table()` for `ExportSource::Table::qualified_name` (one owner of the name).

### [BASSA] Trigger editor re-parses the whole definition several times per frame
`crates/gogosql-ui/src/documents/trigger_editor.rs:91-97, 104, 269, 297`

`replacement()` (which calls `admin().trigger_replace(text, …)` and allocates the statements) is
evaluated every frame at line 269 and again inside `can_save()` at line 297, plus a full text
compare in `has_changes()`. On a long trigger body this is per-frame parsing and allocation,
against rule 4 (cache, recompute on change).

Fix: cache the `TriggerReplace` keyed on the editor's text revision (or recompute only when
`output.changed`), and reuse it for `can_save` and the hint.

### [BASSA] A view whose name contains a dot can never be saved
`crates/gogosql-ui/src/documents/object_editor.rs:175-184, 265, 289-294`

`load` sets `self.name` to the unquoted name from the statement. A view legitimately named with a
dot (`CREATE VIEW "a.b"`) gets `Validation_ViewNamePlain` from `view_name_error`, so `can_save` is
false even when the user only edits the query and never touches the name.

Fix: apply the dotted-name check only when the name differs from `original_name` (i.e. when the
user is renaming).

### [BASSA] A trailing line comment in the WHERE box breaks "Use grid filter"
`crates/gogosql-ui/src/documents/data_editor.rs:967-973, 611`

`page_sql` puts the filter on its own line, so `a = 1 -- note` works when typed. `combine_filters`
then writes `(a = 1 -- note) AND (amount > 100)` on one line: the comment swallows the closing
bracket and the grid condition, and the reload fails with a syntax error.

Fix: join with newlines, e.g. `format!("({t}\n) AND ({g})")`, and add a test case with `--`.

### [BASSA] Column grid declares 10 columns but draws 9
`crates/gogosql-ui/src/documents/table_designer.rs:950, 957-966`

`egui::Grid::new("designer_columns").num_columns(10)` while the header and each row have 9 cells
(Stored sits inside the Computed cell). Harmless today, but the striping/width bookkeeping is for a
column that never exists; set it to 9 (or derive from `FIELD_KEYS`).

## Checked, no finding
- Earlier fixes: view rename refused when the statement could not be split (`can_rename`,
  `view_save_script` without parts) are correct and tested; designer apply signal re-reads the
  table under its new name; script galley cached per revision/theme/width; field accessible names
  cached per row; trigger editor reload keeps typed text.
- `strip_auto_increment` slices with ASCII-lowercased positions: safe on non-ASCII.
- Data editor paging: `paging()` is the single owner for SQL and skip/fetch; off-page edits merge
  into the snapshot correctly.
- SQL editor: selection offsets converted char->byte before slicing; streamed results drained per
  frame; grid apply uses the session that produced the grid.

## Resolution

All 7 fixed, plus the files the audit did not read (read in full by the fixer, about 20 more defects fixed): designer columns have stable ids, so renaming a key column never reorders the key; one identifier rule per dialect decides case-only renames for views, routines and triggers (live test on PostgreSQL) and ER table matching; data editor export uses the qualified table; filters combined on separate lines; query builder drops HAVING rows of a removed table; deleting a saved query asks first; reports and Query Store cancel old work on a connection switch; accessible names; localized ER caption.
