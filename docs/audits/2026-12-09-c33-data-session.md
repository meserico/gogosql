# Audit: Data: sessions, drivers, catalogue and MCP execution (cycle 33)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit c33 A4: gogosql-data session and core

## Summary: 0 alta, 1 media, 2 bassa

## Findings

### [MEDIA] Non-cancellable catalogue reads wait on a busy connection with no time limit

`crates/gogosql-data/src/session.rs:2336-2338, 2360-2362, 2469-2471, 2490-2492` call their
`*_cancellable` twins with `CancellationToken::none()`. Those twins go through
`with_reader_cancellable` (`:921-937`), which uses `enter(cancel)` (`:659`), meaning
`enter_within(cancel, None)`. That call has **no deadline**, and a `none()` token never cancels it.
So `roots()`, `children()`, `table_definition()` and `find_objects()` wait for as long as
something else holds the gate. This contradicts `GATE_WAIT` (`:100-103`: "catalogue reads ...
wait for a busy connection before giving up with an error instead of hanging the caller for
ever"). `detail()`, `routine_definition()` and `script()` go through `with_reader` and are
bounded, so the rule is applied unevenly.

How it fails: the user runs a 10-minute query. Meanwhile:
- the editor's completion worker (`completion.rs:304`, `:452` through `objects`/`collect`) blocks
  for the whole 10 minutes;
- the properties panel, ER diagram, query builder, table designer and search overlay tasks
  (`gogosql-ui/src/tools/properties.rs:206`, `documents/er_diagram.rs:433`,
  `query_builder.rs:916`, `overlays/search.rs:295`, ...) each hold a background task for the same
  time and cannot be stopped.

There is a related problem in `find_objects_cancellable` (`:2497-2523`). Its doc says `cancel`
stops "the walk to each hit's node". In fact `locate` (`:2541`, `:2557`, `:2579`) uses the
non-cancellable `roots()`/`children()`, so a search made stale by more typing can still wait for
ever on the gate. In the same way, `roots_cancellable` and `children_cancellable` reach
`jobs_folder`/`job_nodes` (`:2351`, `:2374`, `:2443`), which run through `with_reader` and ignore
the caller's token.

Fix (restructure): one gate rule for token-less work. Make `with_reader_cancellable` and
`with_connection_cancellable` bound the wait with `GATE_WAIT` whenever the token can never cancel.
Alternatively, have the plain `roots`/`children`/`table_definition`/`find_objects` call
`with_reader` (bounded) instead of their `*_cancellable` twins. Also thread `cancel` through
`locate`, `jobs_folder` and `job_nodes` (as `children_cancellable(.., cancel)` and a
cancellable `with_reader`).

### [BASSA] The one-shot "transaction lost" report goes to whichever caller touches the session first

`session.rs:764-770`: `reopen_if_lost` swaps `lost_transaction` to false and returns
GGS-TX-0002 to the **first** caller, whoever it is. Callers that discard the error lose the report
for good:
- `gogosql-ui/src/documents/activity_monitor.rs:274-275`: `with_connection(..).ok()`;
- the completion worker: `code_editor.rs:1449`, logged at debug only;
- `job_flavours`: `session.rs:2395-2397`, `unwrap_or_default`.

After that, the next execute reconnects silently, and the user never learns that their pending
transaction was rolled back. UI callers mostly check `is_open()` first, so today this needs a race:
the session must break between that check and the background read. The design is still fragile.

Fix: make the loss a piece of session state, published to state listeners (Observer) and cleared
by the UI once shown, instead of a token that any `reopen_if_lost` caller can consume. At
minimum, have catalogue/background paths (`with_reader*`, and `with_connection` called from
monitors) return `session_not_open` without consuming the flag.

### [BASSA] Misplaced and garbled doc comments in session.rs

- `:157-161`: the doc for `leading_words` ("The first `count` words of a statement ...") sits on
  `may_change`, merged with that function's own line. `leading_words` (`:170`) has no doc at all.
- `:2048`: "commits what is pending, as as is customary" (repeated "as").
- `:2422-2426`: the doc for `job_nodes` ("The jobs of every scheduler named by the Jobs folder
  ...") is fused onto `listed_jobs`, and `job_nodes` (`:2435`) has none.

Fix: move each doc to its function.

## Checked, no problem

- Gate and lifecycle: single-flight `open_under`; close during open (lifetime token, re-checked
  under the gate); `close_requested` hand-off; rollback of a pending transaction on close, on
  replacement and in `Drop`; keep-alive uses `try_lock`, a bounded ping, and skips sessions with
  open cursors; reconnect thread is single and runs under the lifetime.
- Transaction tracking: `transaction_effect` (BEGIN TRY / PL/SQL blocks excluded, partial
  ROLLBACK TO / ROLLBACK TRAN name); the implicit modes; `apply_server`; savepoint/implicit/manual/
  auto paths of `run_in_transaction_held`; a failed commit keeps the transaction pending.
- Read-only guard: `execute_statement`, `explain_with` with analyze, `kill_session`,
  `writer::apply_limited`, `identity::resolve` (read-only wins).
- Cursors: SQL and native paths, savepoint protection inside a user transaction, cursor
  transaction end, closing before writes/reads that would end them, `forget_connection_state` as
  the single owner.
- ReconnectAndRetry holds back errors until a success; it never retries over a lost transaction
  or after anything succeeded.
- writer.rs: bound parameters with the dialect's placeholders; exact-one-row rule (-1 tolerated);
  null-safe concurrency check matched by identifier rules; non-comparable types skipped.
- mcp_exec.rs: wrapper refused inside a user/implicit transaction (checked under the gate);
  close runs with its own token and timeout; connection discarded when close or ODBC reset fails;
  MySQL charset and SQLite `query_only` restored; Oracle autonomous/wrapped check chunked under
  the 1000-item IN limit; quotes escaped in every literal.
- connection_setup.rs: password command (no stdin, process-group kill, timeout covers pipe
  drain, cancel); tunnel reuse; host,port / host\instance handling.
- cancel.rs: one timer thread plus fixed workers, heap pruned, `finish` waits for an in-flight
  interrupt, degraded path when threads are refused.
- errors.rs: every key used in errors.rs, session.rs and writer.rs exists in all 5 locale files
  (script check); every error carries a GGS code.
- identity.rs: composite-key completeness, multiple-table detection by catalogue.schema.table,
  duplicate column writable once.
- information_schema.rs: catalogue filter on every relation/column/PK/FK query; overloads by
  specific name; MySQL overrides the default `foreign_key_query` (the `PRIMARY` name clash does not
  apply); type spelling.
- completion.rs: bounded walk (64 listings, 20k objects, depth 3), TTL cache, Arc sharing,
  allocation-free prefix test.
- No colours, no tool names, no `todo!`/`unimplemented!`/`unsafe` in the area.

## Files read

session.rs, information_schema.rs, writer.rs, mcp_exec.rs, completion.rs, driver.rs,
connection_setup.rs, diagnostics.rs, errors.rs, identity.rs, cancel.rs, provider.rs, manager.rs,
testing.rs, text_search.rs, scripting.rs, messages.rs, registry.rs, lib.rs (all in full).

## Files left

None.

## Resolution

Fixed with tests: every catalogue read gives up after GATE_WAIT with GGS-SES-0001, the token reaches locate and the job readers; the lost-transaction report stays set until the user's own work delivers it (has_lost_transaction); misplaced doc comments fixed.
