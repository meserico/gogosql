# Audit: Interface documents: monitor, dashboards, reports, printing, coverage pass (cycle 21)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 21 — documents (part 3): dashboard, reports, activity monitor, query store, monitor, snapshot, canvas, er_print, pdf_font, welcome, plugin_panel, mod

Files read completely (test modules skipped): mod.rs 1-183, plugin_panel.rs 1-57, welcome.rs 1-211,
canvas.rs 1-238, snapshot.rs 1-282, monitor.rs 1-579, activity_monitor.rs 1-749, query_store.rs 1-746,
dashboard.rs 1-1272, reports.rs 1-1086, er_print.rs 1-1249, pdf_font.rs 1-1206. Nothing left unread.
Earlier fixes checked: welcome shortcuts now go through `gestures::effective` (c8); dashboard
file name collision (`spawn_write_new`), tile pinned connection (no fallback), reports list cache,
background dashboard listing, print font scan on a background thread, salted print ids, unique temp
print file — all present and correct.

## Summary: 0 alta, 2 media, 6 bassa

### [MEDIA] Monitor compares display text, so blobs differing after byte 64 and NULL vs '' count as equal
`crates/gogosql-ui/src/documents/monitor.rs:70` and `:94` (`differences`)

Both the row key (by_key mode) and every cell comparison use `results::copy::display`, which
(a) truncates `Value::Bytes` to the first 64 bytes plus "…" (`results/copy.rs:71-76`), and
(b) renders `NULL` as the empty string, same as `Text("")`.
Failure: a monitor comparing a primary and a replica with `SELECT id, payload FROM t` where the
payload blob differs only after byte 64 reports "Same"; a column that is `NULL` on one server and
`''` on the other is not highlighted; in by_key mode a `NULL` key and an empty-string key are paired.
This is the monitor's whole purpose (spotting differences), so the answer is wrong.
Fix: compare the `Value`s themselves (or `full_text`/`to_invariant_string` with an explicit NULL
marker) in `differences`, and key rows by a value-based key (e.g. `Option<String>` from
`to_invariant_string`, which keeps NULL distinct); keep `display` only for `lane.cells`. Add tests
for a long blob and NULL vs ''.

### [MEDIA] Monitor runs on a hard-coded Ctrl+Enter instead of a `gestures.rs` shortcut
`crates/gogosql-ui/src/documents/monitor.rs:537-541`

`editor.has_focus() && i.modifiers.command && i.key_pressed(Key::Enter)` bypasses `gestures.rs`
(CLAUDE.md: every action's shortcut lives there and is user-remappable through `gestures::effective`).
Ctrl+Enter is the default of `gestures::EXECUTE_CURRENT`; a user who rebinds "Execute current" (or
binds Ctrl+Enter to something else) still gets the monitor run on Ctrl+Enter and not on their key.
Fix: test `gestures::effective(&gestures::EXECUTE_CURRENT)` (or a dedicated monitor gesture) via the
shared consume helper, like the other documents.

### [BASSA] Variable editor loses the typed choices query when the radio is toggled
`crates/gogosql-ui/src/documents/dashboard.rs:645-647`

`if !from_query { spec.query.clear(); }` runs every frame the window is open, not only on OK.
Switching "Choices" to fixed and back to query (to compare, or by mistake) erases the query text
typed so far. Fix: clear `spec.query` only when `done` and `!from_query`.

### [BASSA] Reports: a result arriving after another report was picked is shown with the wrong report's view
`crates/gogosql-ui/src/documents/reports.rs:507-520`, `601-616`

`run()` for a report with parameters sets `self.selected = Some(report)` and opens the prompt, but
does not cancel `self.pending`. When the previous report's query then finishes, `poll()` renders it
with `self.selected` (the new report): e.g. a grid result shown as a single "value", or charted with
the new report's directive; Export/Open in editor then name the new report while `ran_sql` is the
old one. Fix: cancel the pending run (and clear `shown`/`chart`) when another report is selected, or
keep the report a run belongs to inside the pending state and render with that.

### [BASSA] Stale / dead bits: unused parameters and a wrong comment
- `crates/gogosql-ui/src/documents/dashboard.rs:757,904` — `tile_ui` takes `state` only to `let _ = state;`;
  `:1227` `let _ = p;` keeps an unused palette alive. Remove the parameter and the binding.
- `crates/gogosql-ui/src/documents/activity_monitor.rs:36` — "two minutes at the default 1-second…
  30-second pace": the intervals are 2/5/10/30 s and the default is 5 s, so 120 samples are 10
  minutes by default (4 to 60 minutes). Fix the doc comment.

### [BASSA] Refresh interval list duplicated between dashboard and monitor
`crates/gogosql-ui/src/documents/dashboard.rs:1165` (`[0u64, 2, 5, 10, 30, 60, 300]` inline, hand-built
ComboBox) vs `crates/gogosql-ui/src/documents/monitor.rs:28` (`EVERY`, `widgets::combo`). Same rule in
two places (CLAUDE rule 5); a dashboard file with another `refreshSeconds` (e.g. 15) is accepted while a
restored monitor clamps to the list. Fix: one shared constant and `widgets::combo` in both, and
normalise a loaded dashboard's value like `MonitorDocument::restored` does.

### [BASSA] Sorts that allocate per comparison over potentially large lists
- `crates/gogosql-ui/src/documents/canvas.rs:234` — `found.sort_by_key(|n| n.name.to_lowercase())`
  allocates two strings per comparison; the comment above says a catalogue can hold tens of thousands
  of objects. Use `sort_by_cached_key`.
- `crates/gogosql-ui/src/documents/pdf_font.rs:1021` — `out.sort_by_key(|p| (style_penalty(p), p.clone()))`
  lowercases the name and clones the path per comparison over every installed font file (thousands on
  a desktop). Use `sort_by_cached_key`. (Background thread, so only time/memory, not UI blocking.)

### [BASSA] PDF stream `/Length` counts the end-of-line before `endstream`
`crates/gogosql-ui/src/documents/er_print.rs:540-541,551-553`; `pdf_font.rs:443-444,479-480,569-570`

Streams are written as `stream\n{content}\nendstream` with `/Length content.len() + 1`. The EOL before
`endstream` is not part of the stream data (PDF 32000-1 §7.3.8.1), so every content stream, glyph
procedure and ToUnicode CMap is declared one byte longer than it is. Viewers tolerate it, but strict
validators (PDF/A checkers, some print RIPs) flag the file. Fix: `/Length content.len()` everywhere
(one shared `stream_object(dict, bytes)` helper would own the rule; the FontFile2 stream already uses the
exact length).

## Resolution

All 8 fixed: the monitor compares full values (NULL is not empty text) and runs through every run shortcut via Document::execute; the variable editor keeps its query while toggling; picking a report with parameters stops the previous run; one refresh-interval list; cached sort keys; exact PDF stream lengths; dead code removed.
