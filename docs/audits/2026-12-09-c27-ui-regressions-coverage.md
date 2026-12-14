# Audit: Interface: remaining regressions from cycles 23 to 25 (cycle 27)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 27 – UI regressions 2 (cycle 23-25 changes not reviewed in cycle 26)

## Summary: 0 alta, 0 media, 3 bassa

Reviewed in full (diff `b430e61..c920170` plus surrounding functions): overlays/search.rs (walk_source, search_source, Found/cut display), tools/properties.rs, tools/connections.rs, tools/history.rs, tools/activity.rs, admin/scheduler.rs, overlays/connections_io.rs, server_properties.rs, panes.rs, palette.rs, work_sessions.rs, workspace/extensions.rs, mcp_settings.rs, pref_sections.rs, ai.rs, workspace/mcp_tools/ops.rs (split_name, approve_file_write callers), lock.rs, password_prompt.rs, preferences.rs, local_history.rs, sessions_page.rs, titlebar.rs (+ SetExplorerLayout handler in app.rs, state.rs set_explorer_layout), connection_editor.rs, explorer.rs. All new localization keys (Props_ReferencesTruncated, Search_ResultsCut, Messages_MoreLines, Tools_NoProgram, Tools_SpawnFailed, Tools_TimedOut) exist in all five files. saved_connections_rev is bumped by both mutators; `Id::unique` in mcp_settings is deterministic (cache works). Nothing left unreviewed.

### [BASSA] Source search reports "cut" when exactly the cap was reached
`crates/gogosql-ui/src/overlays/search.rs:226-230` (walk_source)

The cap test runs at the entry of every node, before the node kind is looked at. Once `found.len() == SOURCE_OBJECT_CAP`, visiting any further node — an empty folder, a table with no triggers, even a schema the filter would skip — raises `cut`, although no object was actually dropped.
Scenario: a catalogue with exactly 5000 views followed by one table without triggers: the dialog says "Only the first 5000 objects were searched" while every object was searched.
Fix: raise `cut` only when an object would be pushed past the cap (move the check into the View/Procedure/... arm: `if found.len() >= CAP { *cut = true; return Ok(()) }` before `push`), and keep an early return for containers once `cut` is set. Extend the test with an exact-cap tree.

### [BASSA] A `try_wait` failure is reported as "could not be started"
`crates/gogosql-ui/src/workspace/extensions.rs:248-255` (execute)

The `Err(e)` arm of `child.try_wait()` reuses `Tools_SpawnFailed` / `GGS-EXT-0002` ("{0} could not be started."), but the process did start; the failure is while waiting for it (and the child is neither killed nor reaped on that path, so it may keep running).
Fix: a separate key/code (e.g. `Tools_WaitFailed`, `GGS-EXT-0004`) in all five locale files, and `let _ = child.kill(); let _ = child.wait();` before returning.

### [BASSA] `contains_folded` is not equivalent to `to_lowercase().contains` for multi-char lowercase expansions
`crates/gogosql-ui/src/overlays/panes.rs:264-271`

Matches can only start at a character boundary of the original text, so a needle that begins inside a multi-character lowercase expansion is missed (e.g. text "İstanbul" lowercases to "i\u{307}stanbul"; needle "\u{307}st" matches with `to_lowercase().contains` but not with `contains_folded`). The doc comment and the test claim equivalence. Practically harmless for settings labels.
Fix: also try starting offsets inside each char's `to_lowercase()` expansion (iterate over `(char_index, k)` skipping `k` folded chars), or narrow the doc comment to "matches from a character start"; add the case to the test.

## Resolution

All 3 fixed: the definitions search notes a cut only when an object was really left out; a tool whose wait fails reports GGS-EXT-0004 and is stopped and reaped; contains_folded matches to_lowercase().contains exactly, falling back for non-ASCII text. Fixed alongside, from the user's review of the running app: the explorer toolbar lays its buttons out from the right so nothing runs past the panel and the empty state is centred; the current session's card has one outline and no top band, the focus ring showing only after keyboard navigation; paired connection fields fit their card (each with a test where the layout is measurable).
