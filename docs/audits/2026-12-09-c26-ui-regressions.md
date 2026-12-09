# Audit: Interface: regressions from cycles 23 to 25 (cycle 26)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 0 alta, 1 media, 4 bassa

Area: regression audit of the cycle 23-25 changes in `crates/gogosql-ui/src` (`git diff b430e61 HEAD`).
Reviewed: query.rs AutoRefresh/Hold, dashboard.rs (FirstRun, variables_changed, refresh_on_load), monitor.rs,
reports.rs refusal, toasts.rs pool (+ test), users.rs (role memberships, object_list, can_copy; the SQL of
`role_memberships_query` quotes the account as a literal), schema_compare.rs (line-diff task, order_only,
collation_name_len, compared_tables), import_wizard.rs (preview fingerprint, create_statement_to_run),
export_wizard.rs (restore_exported, Save/Update task), cart.rs carries_data, transfer.rs writes_into_source,
mcp.rs wait_for_approval / log_revision, mcp_stdio.rs session race, mcp_tools.rs approve_file(+recheck),
files.rs recheck, explorer_layouts.rs, assistant.rs asked_on, bookmarks.rs / workspace::bookmark_names,
app.rs SetExplorerLayout, search.rs walk_source (head only).

Not reviewed in depth (context limit): overlays/search.rs (rest), tools/properties.rs, tools/connections.rs
(FolderEdit), tools/history.rs, tools/activity.rs, admin/scheduler.rs, overlays/connections_io.rs,
server_properties.rs, panes.rs, palette.rs, work_sessions.rs, workspace/extensions.rs, mcp_settings.rs,
pref_sections.rs, ai.rs, mcp_tools/ops.rs (beyond the approve calls), engine_tests.rs, and the small
diffs (lock.rs, password_prompt.rs, preferences.rs, local_history.rs, sessions_page.rs, titlebar.rs,
connection_editor.rs, explorer.rs, state.rs). fake_data ParentDraws and apply_sql ran_atomic are not in
gogosql-ui/src (no diff there).

### [MEDIA] Auto-refresh approval is lost whenever a tile/lane is still running at a tick
`crates/gogosql-ui/src/workbench/query.rs:126-141` with `documents/dashboard.rs:388-399` and
`documents/monitor.rs:217-219`.
`AutoRefresh::review` lets a tick through only when `approval_key(runs)` equals the key accepted. Both
callers drop from `runs` every tile/lane whose previous query is still pending. So when one tile (or one
lane) is slower than the interval, the tick's run set differs from the approved one, the key differs, the
confirmation is queued again and the timer goes to `Hold::Confirming`. The same happens after the user
accepted a confirmation that covered only `self.asked` (a subset), then the next tick runs all tiles.
Scenario: dashboard on a Production connection with "confirm" rules, refresh every 5 s, one tile takes
7 s: every other tick re-asks and the timer stops with the "paused" banner, defeating cycle 23's fix.
Fix: approve per run rather than per batch (store the set of approved per-run keys, i.e. session id +
statements of each `UserRun`, and let a tick through when every run in it is in the set), or compute the
key over the full tile/lane list rather than the subset that is idle.

### [BASSA] `Row::order_only` does not check the row is a table
`crates/gogosql-ui/src/admin/schema_compare.rs:113-115`.
Any `Different` row with an empty script and no deferred statements counts as "order only": e.g. a
non-table object whose `create(...)` returns nothing (line ~1072, `statements.extend(create(..))`), or a
table whose ALTER statements were all filtered by `options.script`. Its checkbox is disabled with the
hover "Compare_OrderOnly", which states a wrong reason. Fix: add `self.kind == MetadataNodeKind::Table`
and carry an explicit `reordered` flag from the comparison instead of inferring it.

### [BASSA] Line-diff task failure shows an empty diff silently
`crates/gogosql-ui/src/admin/schema_compare.rs` (diff view: `v.lines = Some(done.unwrap_or_default())`).
If the background `line_diff` task fails or is cancelled (Task Center cancel), the pane shows an empty
comparison with no message, indistinguishable from two empty DDLs. Fix: keep the error and show it
(localized) in place of the diff. Also the task ignores its cancel token, so a cancelled LCS on two long
bodies keeps running to the end; check the token between rows of the LCS table.

### [BASSA] Bookmark connection names in privacy mode lose the per-connection tag
`crates/gogosql-ui/src/workspace/mod.rs:244-252`.
`bookmark_names` masks the connection with `private_text` (bare mask), while every other list uses
`stored_connection_name` (mask + 4-char id tag) so connections stay distinguishable. In privacy mode all
bookmarks show the same connection text. Fix: use `stored_connection_name(&b.connection_name, id)` when
`b.connection_id` is `Some`, falling back to `private_text`.

### [BASSA] Assistant: a failed catalogue read now fails the whole question
`crates/gogosql-ui/src/tools/assistant.rs:50,96`.
The c25 fix (schema read swallowed errors) propagates any `collect_tables` error, so on a connection whose
catalogue read is denied the assistant cannot be used at all, while before it asked without the schema.
Fix: propagate only cancellation (`cancel.check()?`); on other errors send the question with a note that
the schema could not be read (and show that note in the panel).

## Resolution

All 5 fixed: AutoRefresh approves per run (each tile's or lane's session and statements), so a slow tile no longer re-asks; order-only applies to tables; a failed or cancelled line diff says so and honours its token; privacy-mode bookmarks keep their id tag; the assistant asks without the schema when its read fails and stops only on cancellation.
