# Audit: Interface: documents and editor (cycle 2)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 2: crates/gogosql-ui/src/documents/ and editor/

## Findings

**Summary**: 1 alta, 1 media, 3 bassa

Coverage note: the area is about 24,000 lines. These were read fully or in the relevant parts:
editor/text_ops.rs, editor/highlight.rs (span/highlight section), editor/code_editor.rs
(lines 100-460, 520-860, 1215-1300), editor/code_view/widget.rs (show, 215-330),
editor/decorations.rs (error_span), documents/dashboard.rs (load/save, 120-260),
documents/data_editor.rs (page_sql), documents/query_store.rs (act),
documents/sql_editor.rs (statements_for), documents/sql_editor/studio.rs (use_statement, cycle-1
offset fix), documents/er_diagram.rs (FK script 860-930), documents/er_print.rs (cycle-1 background
fix), documents/table_designer.rs (strip_auto_increment). The rest of the area was only checked
with targeted greps (unwrap/expect, slicing, SQL format!, Color32, literal labels):
query_builder.rs, routine_debugger.rs, object_editor.rs, reports.rs, monitor.rs,
activity_monitor.rs, trigger_editor.rs, pdf_font.rs, snapshot.rs, canvas.rs, welcome.rs,
plugin_panel.rs, mod.rs, code_view/{edit,folding,history,cursors}.rs, snippets.rs. A later pass
should read them fully.

Cycle-1 fixes checked and correct: the stale chart offset is clamped with `floor_char_boundary`
(studio.rs:1777), and ER print/export runs as background tasks (er_print.rs:871, 914, 1104).

### [ALTA] New dashboards with the same name overwrite each other's file
`crates/gogosql-ui/src/documents/dashboard.rs:214-232`

When a dashboard has no path yet, `save` builds the path from the name. It replaces every
character that is not alphanumeric, `-` or `_` with `_`, and then writes without checking
whether the file exists. Every new dashboard starts as `t("Dashboard_Untitled")`.
Failure scenario: the user creates dashboard A and saves it. They then create dashboard B and
save it without renaming it. B silently replaces A's JSON. Names that differ only in punctuation,
such as "Sales 2026" and "Sales/2026", collide the same way. A name made only of punctuation
gives a file named `_.json` or similar.
Fix: on first save, pick a free file name (add a numeric suffix while `exists()`), or ask the
user before overwriting. Run the check inside the background write, and add a test.

### [MEDIA] The editor clones the whole highlighted layout and the buffer on every frame
`crates/gogosql-ui/src/editor/code_editor.rs:617-650`, `editor/code_view/widget.rs:245-259, 302-306`

The highlighter closure hashes the full text on every frame. On a cache hit it still returns
`job.clone()`, a deep copy of the `LayoutJob` (the whole text `String` plus one section per token).
egui then hashes that job again in `layout_job`. While the editor has focus, `show` also makes two
more full copies of the text every frame (`before = text.clone()` and `layout_text = text.clone()`).
`show` also runs `line_col`, `chars().count()`, `caret_byte` and `matching_bracket` over the whole
buffer each frame. On a multi-megabyte script this costs several full-buffer copies and scans per
repaint, even when nothing changed. That breaks rule 4 ("no heavy work or allocation per frame").
Fix: cache the `Arc<Galley>` (or keep the job behind an `Arc`) keyed by a revision counter
that is bumped on edits, instead of hashing the text. Compare by revision instead of cloning the
text before key handling. Cache the char count and the caret line/column per revision.

### [BASSA] Hard-coded `Color32::WHITE` outside theme.rs
`crates/gogosql-ui/src/documents/welcome.rs:73`, `documents/query_builder.rs:1391`

The welcome logo glyph and the query-builder checkbox tick are painted with `Color32::WHITE`
directly. That breaks rule 1 (colours only from theme.rs): a palette change will not reach them.
Fix: use a named token, for example the existing `theme::TITLE_BAR_TEXT`, or add an
`ON_ACCENT` token.

### [BASSA] The macros list is cloned every frame while the editor has focus
`crates/gogosql-ui/src/editor/code_editor.rs:548`

`let macros = self.decorations.macros.clone();` runs every focused frame only to work around
the borrow, allocating every shortcut and body string each time.
Fix: check the shortcuts first (collect the index of the one pressed, if any), then clone only
that body.

### [BASSA] The completion popup filters by lowercasing every item every frame
`crates/gogosql-ui/src/editor/code_editor.rs:1277-1296`

While the popup is open, `visible_items` rebuilds the typed prefix and calls `to_lowercase()` on
up to 200 item texts every frame.
Fix: store each item's lowercase text once when the popup is built, and recompute the visible list
only when the caret or the text changes.

## Resolution

All 5 fixed: a new dashboard never replaces an existing file (`spawn_write_new` reserves a free name); the SQL editor keeps a revision counter and reuses its laid-out text instead of hashing and copying it every frame (test added); theme colours; macros and completion filtering no longer recomputed per frame.
