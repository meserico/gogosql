# Audit: Interface: code view, keymap, preferences and connection form (cycle 9)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 9: code view, keymap, menus, connection form, sessions view, prefs

Files read completely (Read tool, line ranges):
- crates/gogosql-ui/src/editor/code_view/widget.rs 1-460, 461-920, 921-1375
- crates/gogosql-ui/src/editor/code_view/edit.rs 1-480, 481-948
- crates/gogosql-ui/src/editor/code_view/folding.rs 1-523
- crates/gogosql-ui/src/editor/code_view/cursors.rs 1-195
- crates/gogosql-ui/src/editor/highlight.rs 1-306
- crates/gogosql-ui/src/workspace/keymap.rs 1-309
- crates/gogosql-ui/src/workspace/menus.rs 1-338
- crates/gogosql-ui/src/workbench/menus.rs 1-162
- crates/gogosql-ui/src/workspace/keyboard.rs 1-111
- crates/gogosql-ui/src/workspace/connection_form.rs 1-563
- crates/gogosql-ui/src/workspace/sessions_view.rs 1-181
- crates/gogosql-ui/src/workspace/prefs.rs 1-158
- crates/gogosql-ui/src/workbench/prefs.rs 1-562
(also checked: epaint-0.38.0 text/family.rs, egui-0.38 data/key.rs, egui-winit key mapping, pref_sections.rs 255-285, theme.rs palettes)

## Summary: 1 alta, 4 media, 5 bassa

### [ALTA] A non-font editor font file panics the app, at every start
`crates/gogosql-ui/src/workspace/prefs.rs:63-78` (with `pref_sections.rs:262-270`)

`poll_font` puts whatever bytes the file holds into `FontData::from_owned` and calls `ctx.set_fonts`. epaint 0.38 panics when a face does not parse (`epaint-0.38.0/src/text/family.rs:50-51`: `panic!("Error parsing {:?} TTF/OTF font file: {err}")`). The path is a free-text field (Preferences ▸ Appearance ▸ editor font file) applied on every keystroke, and it is saved in the settings.
Scenario: the user types or pastes `/home/u/notes.txt`, a `.woff2`, a truncated download, or any existing non-font file. The app panics on the next frame. Because the path is persisted, it panics again at every start-up, until the user edits the settings JSON by hand.
Fix: check the bytes on the background job before installing them (parse with the `ttf-parser`/`skrifa` that egui already pulls in, or `ab_glyph::FontRef::try_from_slice`), and return `Err` (with a localized message shown in the preferences) for invalid data. Only install fonts that parse. Add a test that feeds garbage bytes.

### [MEDIA] The "Break"/"Pause" key maps to F24: the F5 preset's Cancel never fires
`crates/gogosql-ui/src/workspace/keymap.rs:253` (preset at :139)

`parse` maps `"break" | "pause"` to `Key::F24`. egui 0.38 has `Key::Pause` (egui `data/key.rs:299`), and egui-winit maps the Pause/Break key to it (`lib.rs:1680,1834`). So the `Keymap_PresetF5` binding `cancel = "Alt+Break"` installs Alt+F24, which no keyboard sends. The menu also shows "Alt+F24".
Fix: map `"break" | "pause"` to `Key::Pause`, and add a test that `parse("Alt+Break")` gives `Key::Pause`.

### [MEDIA] Folding tokenizes the whole buffer on every edit, past the highlight limit
`crates/gogosql-ui/src/editor/code_view/folding.rs:38-57,181-186`; called from `widget.rs:187,211,421,439`

`highlight.rs:12-15` caps colouring at `HIGHLIGHT_LIMIT` (512 KiB) and says that "the editor's other whole-text scans … stop at the same size". `Folding::update` → `fold_regions` does not. It runs `tokenize` over the full text, counts chars and builds `line_ends`, and allocates an uppercase `String` per word token, on every keystroke and every outside edit.
Scenario: the user opens a 5 MB dump and types. Each key retokenizes 5 MB on the UI thread, which is exactly the lag the highlight limit was added to prevent.
Fix: stop `fold_regions` at `HIGHLIGHT_LIMIT` (no regions past it, as there are no colours past it), or tokenize incrementally. Compare words with `eq_ignore_ascii_case` instead of `to_ascii_uppercase`.

### [MEDIA] Workbench preferences that cannot be read are later overwritten with defaults
`crates/gogosql-ui/src/workbench/prefs.rs:194-209`

Only a JSON parse error copies the file to `.json.bak`. Any `read_to_string` error (`Err(_) => Prefs::default()`) silently falls back to defaults, including invalid UTF-8 (`InvalidData`), permission denied and transient I/O errors. The next `save()` (any template, filter or report change, or a run-options save) then replaces `workbench.json` atomically with the defaults.
Scenario: the file holds one invalid UTF-8 byte (edited by hand in another encoding, or partly synced). The user's templates, reports, saved filters and virtual keys are lost with no backup.
Fix: treat every error other than `NotFound` like a parse error. Copy the file aside (or refuse to save until a successful load), and log it.

### [MEDIA] With accessibility active, the editor copies the whole buffer twice and rebuilds every row's node each frame
`crates/gogosql-ui/src/editor/code_view/widget.rs:631,646-652`

`response.widget_info(|| WidgetInfo::text_edit(enabled, &self.last_text, text, ""))` is evaluated every frame while AccessKit is on. `text_edit` stores owned copies of the previous and current text. `update_accesskit_for_text_widget` builds nodes for every galley row each frame.
Scenario: a screen-reader user opens a multi-megabyte script. Each frame allocates two copies of the buffer and a node per row, which breaks rule 4 (no heavy work per frame).
Fix: send the value only when `revision` changed (keep the last revision announced). Limit the per-row nodes to the visible rows, or rebuild them only on revision or layout change.

### [BASSA] The gutter and selected line-break painting walk every galley row every frame
`crates/gogosql-ui/src/editor/code_view/widget.rs:1137-1202, 1267-1283`

`gutter` loops over all `galley.rows` per frame to find the visible ones. `paint_selected_newlines` walks rows up to the selection end, so all rows after Ctrl+A. On 100k-line buffers this is O(rows) per frame.
Fix: find the first visible row with `partition_point` on `row.pos.y` (rows are sorted), keep the running char offset from the cached layout (or cache row start offsets in `LaidOut`), and stop at the clip bottom.

### [BASSA] Backspace/Delete with merging carets picks the wrong primary
`crates/gogosql-ui/src/editor/code_view/edit.rs:247-262`

After overlapping ranges merge, `primary = cursors.primary_index().min(merged.len() - 1)` uses the old index into the unmerged list. Example: carets at 1, 2 and 9 with the primary at index 1 (offset 2), and Ctrl+Backspace merges the first two. The primary becomes index 1, the caret at the old offset 9. The view, status bar and find bar then follow the wrong caret.
Fix: track which merged range holds the old primary's range (as `Cursors::normalize` does), and add a test.

### [BASSA] Comment italics are chosen by colour equality, not token kind
`crates/gogosql-ui/src/editor/highlight.rs:264`

`if color == palette.syntax_comment { italics }`. Any palette where another token colour equals `syntax_comment` would italicize those tokens too. No palette collides today, but the high-contrast palettes already share values between foreground, identifier and punctuation.
Fix: carry an `italic` flag (or the `TokenKind`) in the span tuple.

### [BASSA] The connection form clones values and the whole parameter map each frame
`crates/gogosql-ui/src/workspace/connection_form.rs:37,442,464,485,554-563`

Every `text()` row clones its value into a `String` per frame. The Session tab builds `descriptor_view(v)` twice per frame, and each call clones the whole parameter map, secrets included.
Fix: read `ReconnectPolicy`/`PasswordSource` from the map directly (a `&Values` overload), or build the view once per frame. Edit through `v.entry(k).or_default()` instead of cloning.

### [BASSA] The formatter preview formats on the UI thread at every change of the sample
`crates/gogosql-ui/src/workbench/prefs.rs:484-509`

The cache key includes the editable sample, so every keystroke in the "before" box runs `format_with` synchronously on the UI thread. A large pasted script stalls the dialog. The Save handlers also clone the whole `Prefs` snapshot (templates, reports, filters) to copy two or three fields (`:393`, `:548`).
Fix: cap the preview sample size (or format on a background task polled per frame), and copy only the needed fields on Save.

## Notes (verified, no finding)
- The cursor normalization, IME preedit and clear, undo/restore revision bumps, the `fold_job` byte mapping and the `DisplayMap` round trips are correct. The existing tests cover them.
- `sessions_view::color_of`/`Palette::session` take the colour modulo the count, so a hand-edited colour index cannot panic.
- Keymap: no two non-grid bindable actions share a default shortcut, so `OVERRIDES` keyed by default is unambiguous.

## Resolution

All 10 fixed: an editor font is validated with the parsers egui uses before it is installed, so a bad file can never crash the app (GGS-PREF-0001); Break maps to the Pause key; folding has the highlighting size limit; workbench.json goes through the shared JSON file rule (set aside, never overwritten); accessibility nodes only for visible rows; row index for the gutter; primary caret kept on merged deletes; italics from the token kind; the connection form edits in place; the formatter preview is bounded.
