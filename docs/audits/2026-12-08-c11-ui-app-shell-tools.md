# Audit: Interface: app, shell, tools and Oracle jobs (cycle 11)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 11 — UI app shell (app.rs, app/, shell/, tools/, commands.rs, gestures.rs, state.rs) + Oracle job race

## Summary: 0 alta, 2 media, 4 bassa

Coverage note (honest): read in full app.rs 286-1123 (save/open files, sessions, poll_background,
dispatch, quit sequence), app/work.rs 1270-1590 (frame, attach_sessions, unbounded warning, idle,
idle_transactions), gestures.rs shortcut table, state.rs sessions helpers, tools/cart.rs 1-200,
tools/history.rs 150-180, tools/explorer.rs prefs load; the Oracle job code in
gogosql-data/src/jobs.rs (create/run_now/drop) and gogosql-it/tests/common/mod.rs `job_scenario`.
NOT read in full: app.rs 1-285 and 1124-1525, app/demo.rs, app/work.rs 1-1269 and 1590-2286,
shell/*, tools/ other than the parts above, commands.rs (grep only). The rest of the area was
covered only by pattern greps (unwrap/expect/slicing/Color32/fs/lock), which found nothing else.

### [MEDIA] Oracle job: drop and run-now race with a run the scheduler already started (ORA-27478)
`crates/gogosql-data/src/jobs.rs:634-645` (create), `:831-834` (run_now), `:864-867` (drop);
test `crates/gogosql-it/tests/common/mod.rs:995-1031`.

`CREATE_JOB` is issued with `enabled => TRUE`, a `repeat_interval` and **no `start_date`**: Oracle
then starts the job at once (start = creation/enable time). The scenario also re-enables the job
(`set_enabled(true)`) just before "run now", which again makes it due immediately. So when
`RUN_JOB(..., use_current_session => FALSE)` is sent, the scheduler's own run can already be in
progress -> ORA-27478 "job is running". Likewise `drop` emits `DBMS_SCHEDULER.DROP_JOB(job_name => ...)`
**without `force => TRUE`**, which fails with ORA-27478 whenever any run is in flight — e.g. the
background run that "run now" just started (the test only waits until the row appears, i.e. while
the job's transaction may still be finishing). The rename path already uses `force => TRUE`; drop
does not.

Scenario in the app: user creates an enabled Oracle job, then presses Run now or Delete within the
first seconds (or while a long job runs) -> error ORA-27478, job not run/not deleted. In the IT it
shows up as an intermittent failure of `job_scheduler_lifecycle`.

Fix: `drop` -> `DBMS_SCHEDULER.DROP_JOB(job_name => ..., force => TRUE)` (or `STOP_JOB(force=>TRUE)`
then drop, behind a confirmation that says a running job is stopped); `run_now` -> translate
ORA-27478 into a localized "already running" message (Chain of Responsibility error translator)
instead of a raw error, and/or `start_date => SYSTIMESTAMP + small offset` is NOT a fix by itself.
In the test: create the job disabled (or disable it before "run now"), wait for the run to finish
(`all_scheduler_running_jobs` empty) before dropping, and add a unit test asserting the drop SQL
carries `force => TRUE`.

### [MEDIA] Forgetting / reloading connections does keychain and file I/O on the UI thread
`crates/gogosql-ui/src/app.rs:728-750`

`DeleteConnectionConfirmed` calls `stores.delete_connection(id)`, which (persistence
`connections.rs:138-147`) deletes the password from the system secret store — on Linux a D-Bus
Secret Service call that can block for seconds or wait on an unlock prompt — and rewrites the
connections file, all inside `dispatch` on the UI thread. `ReloadSavedConnections` (sent by the
connection editor, import, the connections panel) reads and parses the connections file
synchronously too. This breaks "the interface never blocks". Scenario: locked keyring -> Forget
connection freezes the whole window until the prompt is answered/time-outs.
Fix: run delete+reload as one background task (`state.spawn`) and swap `saved_connections` when it
lands (as `connection_saver` already does for saves).

### [BASSA] `AppState::sessions()` allocates a Vec and takes the manager lock several times per frame
`crates/gogosql-ui/src/state.rs:151-155`, called every frame from `app.rs:615`,
`tools/explorer.rs:500`, `tools/connections.rs:218`, `shell/titlebar.rs:574`.
Each call clones the `Vec<Arc<Session>>` and filters it; the comment at app.rs:611 claims a reused
set, but the source Vec is still freshly allocated. Fix: cache the filtered list keyed on a
manager version counter (Observer) and hand out a slice/`Arc<[Arc<Session>]>`.

### [BASSA] Dock layout written non-atomically at exit
`crates/gogosql-ui/src/app.rs:274-282` uses `std::fs::write`; a crash/kill during exit leaves a
truncated `layout` file and the next run silently falls back to the default layout. Use
`gogosql_persistence::write_atomic` like `write_editor` does (or the stores' background writer).

### [BASSA] An unreadable kept cart is overwritten by the next save
`crates/gogosql-ui/src/tools/cart.rs:72-82, 90-107`: when `Cart::load_from` fails (corrupt file or
a newer format), `loaded` becomes true and the in-memory cart is later flushed over the file,
discarding the user's saved cart without notice. Fix: on a load error, report it (GGS code +
localized key) and move the old file aside (`.bak`) before the first write.

### [BASSA] Explorer preferences read synchronously on the UI thread
`crates/gogosql-ui/src/tools/explorer.rs:165-170, 511, 612`: `std::fs::read` of `explorer.json`
during the first frame of the explorer. Small file, but it is the only store in the area not loaded
in the background; load it with the other stores at startup or via `state.spawn`.

## Resolution

All 6 fixed, plus 14 found while completing the reading: Oracle jobs are dropped and disabled with force and ORA-27478 is translated (GGS-ORA-0006), the live test waits for running jobs (three clean runs); saving, forgetting and reloading connections and saving preferences run in the background; the session list is cached; atomic layout write; the cart and explorer.json follow the shared file rule; no zombie launcher; renamed connections refresh titles; one bookmark open per double click; privacy names in pickers.
