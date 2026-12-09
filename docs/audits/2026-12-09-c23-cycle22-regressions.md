# Audit: Interface: regressions from cycle 22 (cycle 23)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 0 alta, 1 media, 2 bassa

Area: regression audit of cycle 22 (3b78704..b430e61), then crates/gogosql-ui/src/overlays/ (partial, see end).

### [MEDIA] Dashboard: a variable change reviews each tile separately; queued confirmations overwrite `asked`, so accepting one runs the wrong tile and a tile never runs
`crates/gogosql-ui/src/documents/dashboard.rs:502-517` (`variable_changed` calls `self.refresh(k, state)` per tile), `:362`, `:366-391` (`refresh_tiles` sets `self.asked`), `:1307-1315` (`execute`).

Cycle 22 made `refresh_tiles` review a batch of tiles together and remember the batch in `asked`, but `variable_changed` still loops over tiles and calls `refresh(k)` one at a time. Each call runs its own `safety::review`. Each one queues its own confirmation (key = that one tile's run) and replaces `self.asked`.
Scenario: a connection with "confirm all statements" and tiles 0 and 1 that use `$region`. The user changes `$region`. `refresh(0)` gives Asked: asked=[0], confirmation A (key0). `refresh(1)` gives Asked: asked=[1], confirmation B (key1). The user accepts A: ApproveNextRun(key0) plus ExecuteForced, then `execute` runs asked=[1]. Its key is key1, not key0, so the bypass is spent for nothing and a third confirmation is queued. Tile 0 never refreshes with the new value. The same happens when a dashboard with query-backed variables opens: `refresh_all` asks once, then every variable that finishes loading (`poll_variables` → `variable_changed`, `:1145-1147`) asks again per tile. That gives 1 + N dialogs. With a refusal rule you also get one "blocked" notification per tile.
Fix: in `variable_changed`, collect the indices of the affected tiles (cancelling their pending runs) and call `self.refresh_tiles(&indices, state)` once. In the `ui` loop, gather all changed variables of a frame before refreshing. Add a kittest that changes a variable used by two tiles under a confirm-all connection and checks for one confirmation and that both tiles run after accepting.

### [BASSA] Monitor/dashboard: an accepted confirmation leaves auto-refresh paused, and the toolbar does not say why
`crates/gogosql-ui/src/documents/monitor.rs:229-234`, `dashboard.rs:381-384`, `monitor.rs:559`, `dashboard.rs:1307`.
`run_all`/`refresh_tiles` set `paused = true` on Asked/Refused, so the timer does not re-ask on every tick. `execute` (reached through ExecuteForced after the user accepts) runs once but never clears `paused`. Accepting a run on a timed monitor or dashboard therefore stops it silently. The user must spot that the Pause button turned into Resume, and pressing Resume asks again on the next tick, then pauses again. Under "confirm all" the timer cannot work at all, and nothing tells the user that.
Fix: own the rule in one place. Either show a short localized hint next to Resume ("Paused: the connection asks before each run"), or, when the run was Asked and then accepted, keep it paused but set a reason field rendered in the toolbar. Document the behaviour in docs/features/charts-and-reports.md (and the monitor's feature file).

### [BASSA] Reports: a refused run leaves the earlier result and selection on screen with no inline error
`crates/gogosql-ui/src/documents/reports.rs:553-562`.
On `Verdict::Refused`, `start` returns before `self.stop()`. The previous report's result and `selected` stay visible as if they belonged to the report just picked. Only the transient notification tells the user it was blocked. The editor and the monitor do not have this problem: the monitor sets no lanes, and the editor shows nothing new.
Fix: on Refused, call `self.stop()` and set `self.error` to the blocked message (or keep the old result but clear `selected`), so the page never shows another report's rows under the new selection.

### Checked, no finding
- `safety::review`/`approval_key`: the multi-run key hashes the session id, the statement count and the texts. The bypass is taken once and refusals still win over it. `approve` keeps its old contract.
- `query::UserRun`: split once and run as reviewed; the reviewed statements are the ones started (monitor, reports, dashboard).
- app.rs ExecuteForced routing to `Document::execute` for non-editor pages. Reports `execute` runs only `asked`; `stop()` clears it.
- routine_debugger `Stage::Closed`: the connection list is read only on a revision change, the values are kept, and Reconnect sends `AppCommand::Connect`.
- studio.rs `qualifier` uses the catalogue name; oracle `probe_statement` goes through `sql_literal`.
- emulated `ScopeState::substitute` is token-based (no replacement inside literals or comments); `fetched`; the cursor read uses `exec_in_scope(.., false)`.
- plugins: `DuplicateId` is checked before the other setting checks, `save_state` maps to SaveFailed, `named_error` keeps the code, and `BrokenLines` is cached by source and culture.
- overlays: grep pass over every file for unwrap/expect/indexing/colour literals/clone hot spots. The indexing in export_wizard.rs:220 and :935 is guarded by the length checks, and the palette object search results are cleared on each search. Nothing new found.

### Not covered (left for a later pass)
A full line-by-line read of overlays was not done. Remaining, largest first: import_wizard.rs (2752), export_wizard.rs (2084), connection_editor.rs (986), server_properties.rs (671), transfer_history.rs (657), search.rs (600), palette.rs (521), mod.rs (383), connections_io.rs (378), local_history.rs (371), preferences.rs (339), wizard.rs (321), panes.rs (257), confirmation.rs, lock.rs, work_sessions.rs, sql_preview.rs, password_prompt.rs, about.rs.

## Resolution

All 3 fixed: a variable change or opening a dashboard refreshes its tiles in one run with one confirmation (a query-backed variable waits for its choices); monitor and dashboard share one AutoRefresh that shows why it paused, offers Resume, and asks once per timer start; a refused report clears the old result and says why in the page.
