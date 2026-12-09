# Audit: Interface tools: cart, assistant, connections, history, coverage pass (cycle 25)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 25: crates/gogosql-ui/src/tools/ (coverage pass)

Coverage: every non-test line of `tools/` was read in full (7640 lines): explorer.rs (2179),
explorer_layouts.rs (1367), cart.rs (1058), properties.rs (616), connections.rs (606),
activity.rs (550), pg_listen.rs (328), history.rs (243), assistant.rs (233), bookmarks.rs (161),
sessions.rs (124), name_pattern.rs (112), mod.rs (63). Earlier findings for this area (cycles 4, 9,
12, 13, 15, 17, 23, 24) were checked against the code and are fixed; none is repeated.
**Not covered (context limit):** `crates/gogosql-ui/src/shell/` and any other explorer folder.

## Summary: 0 alta, 3 media, 12 bassa

### [MEDIA] Cart compare turns a failed read of the target table into "only in the cart" + CREATE TABLE
`tools/cart.rs:518`: `existing.and_then(|n| target.table_definition(&n).ok().flatten())`.
The table exists on the target (it was found in `collect_tables`), but any error reading its
definition (permission, timeout, dropped connection) is discarded and the match falls into the
`None` arm: the output says "only in the cart" and emits `CREATE TABLE` for a table that exists.
Scenario: user without rights on one table's catalogue rows compares, runs the script, it fails
or (with different quoting/case) creates a duplicate table. Fix: propagate the error with `?`
(or write an error comment line for that table), and keep "only in cart" for `existing == None`.

### [MEDIA] Cart "Data" on views/materialized views means three different things
`tools/cart.rs:879` (Data checkbox for every `is_relation()`), `:293` (script), `:388-395`
(`copy_operation`), `:423-464` (`copy_to`).
- Export script writes `INSERT INTO <view> ...` rows for a view with Data.
- `copy_operation` declares `import: true` for it, so a target with **Block imports** refuses the
  copy, or a confirming target asks, for data that will never be written.
- `copy_to` only copies data for `MetadataNodeKind::Table`; for a view with Data and no DDL nothing
  happens and nothing is logged; with DDL only the view DDL runs. The user believes rows were copied.
Fix: one rule in one place: offer Data only for tables (and have `copy_operation`/script use the
same predicate), or copy view rows into a table of the same name and log it; never skip silently.

### [MEDIA] Assistant auto-runs the generated SQL on whatever connection is active when the answer arrives
`tools/assistant.rs:73-74` (session captured for engine/schema at ask time) vs `:125-135`
(session looked up again from `state.active_session` at answer time).
Scenario: ask "count orders" with connection A (PostgreSQL schema sent), switch tab to connection
B while waiting; the answer, written for A's schema and dialect, opens and runs on B. Same for
"Open in editor" (`:209`). Fix: keep the asked session id in the tool (`self.asked_for`) and use it
for both; if it closed, open without running.

### [BASSA] Properties > References: incoming keys ignore `referenced_schema`
`tools/properties.rs:211`: only `referenced_table.eq_ignore_ascii_case(&n.name)` is checked.
A table of schema `s` referencing `other.t` is drawn as pointing at `s.t`. Fix: also require
`f.referenced_schema.as_deref().is_none_or(|rs| Some(rs) == n.schema_name.as_deref())`
(case per dialect), and add a test.

### [BASSA] Properties > References stops at 500 tables without saying so
`tools/properties.rs:204`: `tables.iter().take(500)`; in a larger schema incoming references are
silently missing. Fix: return a "truncated" flag and show a localized note under the graph.

### [BASSA] The "Move to folder" text is shared by every connection's menu
`tools/connections.rs:430,540-549` (`self.folder_edit`), `tools/explorer_layouts.rs:432,1219`
(`layout_view.folder_edit`). Text typed in A's menu and closed without OK appears in B's menu
and is applied to B on OK. The same defect was fixed for "Rename folder" (`rename_folder_entry`
keys the text by folder); apply the same rule: `Option<(Uuid, String)>` reset when the id differs.

### [BASSA] Connections panel: per-row linear session lookup and a stale comment
`tools/connections.rs:241-242, 316, 332, 370`: `open_of` scans all sessions for every row each
frame, while the comment at `:370` says "Looked up once per frame by the caller, not once per
row". Fix: store the session index per row in `SavedView` (it already rebuilds on `sessions_key`).

### [BASSA] New-folder field steals focus every frame and any Escape cancels it
`tools/explorer_layouts.rs:561, 569`: `r.request_focus()` runs on every frame, so the filter box
and other fields cannot be focused while the field is open; `key_pressed(Escape)` is read
globally, so closing any popup with Escape also discards the typed folder. Fix: request focus only
on the frame the field opens, and check Escape only when `r.has_focus()`/`lost_focus()`.

### [BASSA] Renaming a user folder onto an existing one duplicates it in explorer.json
`tools/explorer_layouts.rs:664-670`: every renamed entry is replaced in place, so renaming `a`
to an existing `b` leaves `b` twice in `prefs.folders` (saved). Fix: dedup (`sort` + `dedup`, or
`retain` on a seen set) before `save`.

### [BASSA] Columns layout hides a failed root read
`tools/explorer.rs:529-531` sets `roots = Some(vec![])` on a root error; `explorer_layouts.rs:1237-1267`
only shows errors for levels whose nodes are `None`, so level 0 shows an empty column with no
error and no Retry (the other layouts at least print the error). Fix: in the columns layout,
check `tree.errors.get(ROOT)` for level 0 and draw the error column with Retry.

### [BASSA] Misplaced doc comment
`tools/explorer.rs:1223-1225`: "What double-clicking an object does…" is attached to
`package_name`; `open_command` (`:1251`) has no doc. Move the two lines.

### [BASSA] Assistant: Explain buttons look enabled while busy; schema read swallows errors
`tools/assistant.rs:178-183`: clicks are ignored while a question runs but the buttons stay
enabled (Write SQL is disabled). `:48`: `collect_tables(...).unwrap_or_default()` turns a
cancellation or catalogue failure into an empty schema sent to the model. Fix: use
`button_enabled(!busy)` and `?` on `collect_tables`.

### [BASSA] History tooltip: error text neither redacted nor bounded
`tools/history.rs:163-166`: the meta line masks the connection name in privacy mode, but the
error tooltip shows `item.error` raw (server/host names in driver messages) and uncut, while the
SQL branch is cut to 1200 characters. Fix: `redact_sessions` + same cut for the error.

### [BASSA] Messages tool rows unbounded for one long message
`tools/activity.rs:394-411`: `MESSAGES_CAP` bounds messages, but each line of a message becomes a
`MessageRow`; one message with hundreds of thousands of lines (a server PRINT loop collected in
one message, a long plan) makes the deque grow without bound. Fix: cap lines per message (e.g.
2000 with a localized "… N more lines" row) or cap total rows.

### [BASSA] Explorer row counts query not cancellable
`tools/explorer.rs:1079-1080`: `worker.with_connection(|c| c.query(&sql, &[]))`. `Tree::reset`
cancels the pending, but the query keeps the session connection busy until it ends (large
catalogues on SQL Server/Oracle). Fix: `with_connection_cancellable(cancel, …)` with the task's
token, as the other metadata reads do.

## Resolution

All 15 fixed: an unreadable cart target is a comment, never a CREATE; views carry no data through one carries_data rule; assistant answers stay on the session they were asked on; references match schemas and say when capped; Move to folder is per connection; folder renames merge; the Columns layout shows errors with Retry; history tooltips are redacted and cut; messages cap their lines; row counts can be cancelled.
