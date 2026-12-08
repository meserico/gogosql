# Audit: Interface: workspace, safety and plugins (cycle 17)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 17: workspace / results / workbench

Coverage note: this was a targeted pass, not a full read of all 31,204 lines. Read in full:
`workspace/safety.rs`, `workspace/mcp_tools/files.rs`, the cycle 14-16 diffs in this area
(`results/copy.rs`, `results/referenced.rs`, `workbench/shared.rs`, `workspace/mcp_tools/ops.rs`,
`workspace/safety.rs`). Read in part: `workspace/plugins.rs` (370-420, 876-980, 1095-1115),
`workspace/mcp_settings.rs` (120-140), `workspace/extensions.rs` (35-55), `app/work.rs`
(unbounded-warning cache, command filter). Not read: the rest of `results/` (grid.rs, grid_tools.rs,
chart.rs, value_viewer.rs, ...), `workbench/` other than shared.rs, `widgets.rs`, `gestures.rs`,
`workspace/mcp.rs`, `mcp_stdio.rs`, `mcp_tools.rs`, `pref_sections.rs`, `connection_form.rs`,
`url.rs`, `keymap.rs`, `menus.rs`. These still need a full pass.

## Summary: 0 alta, 1 media, 3 bassa

### [MEDIA] The typed-run gate and the operation gate disagree on unclassified statements
`crates/gogosql-ui/src/workspace/safety.rs:182-198` against `:285-295` (`Operation::of_kinds`).

Cycle 16 made `gate`/`Operation` "the one place that reads the rules", but `approve()` (every
editor run and EXPLAIN ANALYZE) still applies the blocks with its own code. `Operation::of_kinds`
treats `StatementKind::Other` as a structure change (fail-closed). `approve()` checks only
`SchemaChange` for `block_structure` and only `DataModification` for `block_data_edit`.
`StatementKind::Other` covers every statement whose leading word the classifier does not know:
`EXEC`/`EXECUTE`/`CALL`/`DO`, anonymous `DECLARE … BEGIN` blocks, and an empty leading keyword.

Failure scenario: on a connection with "Block structure changes" and "Block data edits" turned
on, `EXEC dbo.drop_everything` or `CALL purge_rows()` typed in the editor runs, because it is
classified `Other`. Sent through "Apply directly", the multi-query dialog or the scheduler, the
same text is refused. The blocks are bypassed exactly where the user types SQL.

Fix: build `approve()` on the shared gate. Its refusal becomes `Operation::of_kinds(kinds)` with
`scripts: statements.len() > 1`, and `Gate::of(op, &rules).refusal`. Only the
`ConfirmStatements::All` and unbounded-write extras stay in `approve()`. Add a test that `EXEC p`
is refused under `block_structure` in both paths.

### [BASSA] Connection names bypass privacy mode in plugin dialogs and pickers
- `crates/gogosql-ui/src/workspace/plugins.rs:897`: the `Safety_BlockedScripts` error uses
  `descriptor().display_name`.
- `plugins.rs:933` and `plugins.rs:957`: the consent message and the production acknowledgement
  use it.
- `plugins.rs:1105`: the per-plugin connection list in the preferences uses it.
- `crates/gogosql-ui/src/workspace/mcp_settings.rs:136`: the allowed-connections checkboxes use it.

Cycles 14-16 moved the safety messages to `crate::workspace::connection_name`, which masks the
name in privacy mode, but these places were missed.

Failure scenario: with privacy mode on (for example while screen-sharing), running a plugin with
Query permission shows the real connection name in the consent dialog.

Fix: use `connection_name(d)` for every shown name. `mcp_settings` matches the allow list by
name, so keep the stored key as `display_name` but show the masked label.

### [BASSA] Unbounded-write marks are not recomputed when the session dialect changes
`crates/gogosql-ui/src/app/work.rs:1414-1419` and `:1451-1456` (`UnboundedKey`).

Cycle 16 made the session dialect change at runtime: it is refreshed at the connection gate, and
MySQL session-state tracking updates it per statement (`gogosql-data/src/session.rs:532,1155`).
The marks are keyed only on document, text revision, session id and the preference.

Failure scenario: a MySQL session runs `SET sql_mode='ANSI_QUOTES'` or `NO_BACKSLASH_ESCAPES`.
The editor keeps the "UPDATE without WHERE" gutter marks computed under the old lexing until the
text is edited. The run-time check in `approve()` recomputes, so this does not affect safety,
only the hint while typing.

Fix: add a dialect identity to the key, `Arc::as_ptr(&session.dialect()) as *const () as usize`,
or a dialect generation counter on `Session` (**Observer**).

### [BASSA] The plugin preferences rebuild a map of every connection on each frame
`crates/gogosql-ui/src/workspace/plugins.rs:1102-1106`.

`preferences_ui` collects `state.saved_connections` into a fresh
`HashMap<String, String>`, cloning every id and name, on each repaint while the Plugins
preferences section is open. This is per-frame allocation (rule 4).

Fix: cache it in `PluginsView`, keyed on the saved-connections version counter. Or look names up
lazily only for the connections a plugin was granted.

## Previous fixes checked
- Cycle 16 `Gate` / `Operation::data` / `of_kinds`: correct for the dialogs that use it
  (apply_sql, multi_query, scheduler, transfer, backup, fake_data, data_compare, cart).
  `approve_operation` now asks only when the operation writes, which is intended. The gap is the
  MEDIA finding above.
- MCP file policy (`mcp_tools/files.rs`): absolute path, no `..`, hidden names and home dot
  folders, protected folders, symlink refusal, device paths and case folding are all handled and
  tested. No regression found.
- `workbench/shared.rs` keyword-rescan loop and `results/copy.rs` TSV and SQL statement ending:
  correct.

## Resolution

All 4 fixed: typed runs take their refusal from the one safety gate, so EXEC, CALL and anonymous blocks count as structure changes; privacy names in plugin consent, plugin and MCP preferences; the unbounded-write marks follow the dialect; the plugin preferences cache their connection map.
