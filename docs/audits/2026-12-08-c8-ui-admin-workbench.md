# Audit: Interface: administration tools and workbench (cycle 8)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 8: crates/gogosql-ui/src/admin and crates/gogosql-ui/src/workbench

## Summary: 3 alta, 6 media, 7 bassa

Coverage: every file of both folders was read in full (13,583 lines). Most files were read
whole in one pass. schema_compare.rs was read in the ranges 1-700, 700-1400, 1400-1960 and
1960-2410. scheduler.rs was read as 1-500 and 500-986, explorer_menu.rs as 1-620 and 620-1212,
and prefs.rs whole. No file was left unread.

Cycle 4 fixes (c4-ui-workbench-admin): most still hold. These were checked: the bounded RunLog,
streamed large scripts with progress and Stop, the cached backup, job, sequence and transfer
previews, the Production acknowledgement for package compile, the bounded, virtual and
cancellable multi-query, fake-data keys that continue from MAX, schema-compare rows marked
unreadable, the scheduler's confirmations and the reaped child processes. Two of these fixes
are incomplete:
- The password masking in the users dialog is undone by the run log (ALTA 2).
- The scheduler's cache of saved exports added a re-entrant lock (ALTA 1).

---

### [ALTA] Scheduler deadlocks the UI thread when an Export task falls due
`crates/gogosql-ui/src/admin/scheduler.rs:187` and `:385`

`tick()` takes `let mut s = SCHEDULER.lock()` and holds it for the whole function. It calls
`start(state, &task)` at line 249 with the lock still held. For `TaskAction::Export`, `start`
calls `saved_list(&mut SCHEDULER.lock(), state)` at line 385. `parking_lot::Mutex` is not
re-entrant, so the UI thread blocks on itself for good. This was introduced with the
saved-exports cache in f3f9351.

Failure: the user creates a scheduled task of kind "Saved export" and presses Run now, or waits
until it is due, or starts the app while a missed one is pending. The next frame never returns
and the whole application freezes. No test covers it, because tick is never run with an Export
task.

Fix: make `start` take the saved list, or the `&mut Scheduler`, from its caller. One way is to
pass `&mut s` from `tick` and call `saved_list(s, state)` there. Another is to collect the due
tasks with their saved exports first, drop the lock, then start them. Add a unit test that
ticks a due Export task.

### [ALTA] A masked password is shown in clear in the run log of the apply dialog
`crates/gogosql-ui/src/admin/apply_sql.rs:420-476` (`describe`), together with
`users.rs:433-458`

`UsersAndRoles::preview` shows the statement with `********`, marks it `.sensitive()`, and runs
the real statements as prepared. When they run, `RunOutcome::record` → `describe` writes
`first_line(&statement.text)` for every result, success and error alike. That statement text is
the real one. The log then shows something like `✓ CREATE USER "alice" WITH PASSWORD
'Sup3r-secret!'`, and the label can be selected and copied. The sensitive flag only protects
the text box, not the log. This defeats the cycle 4 fix ("passwords masked in the users
preview").

Failure: Create user, Change password or Copy user, then Run. The new password appears in plain
text under the summary. Anyone looking at the screen, or a screen share, sees it.

Fix: carry `sensitive` into the run. One option is for `RunOutcome::record` to log the
statement's index, or the masked shown text, instead of `statement.text` when sensitive.
Another is to pass the masked statements in parallel and log those. Extend
`the_preview_masks_the_password_and_runs_the_real_one` to check the log text as well.

### [ALTA] Streamed-script `DELIMITER` scan panics on non-ASCII text (MySQL/MariaDB)
`crates/gogosql-ui/src/admin/script_stream.rs:201`

`delimiter_after` runs on every window for dialects that support the directive. For each line it
checks `line.len() > 10` and then slices `&line[..10]`. Byte 10 is not always a char boundary.
For example, in `SELECT 'aè…` the `è` takes bytes 9-10, so the slice panics.

Failure: on a MySQL or MariaDB connection, Run SQL file (a dump larger than 1 MiB), any large
generated script, or a scheduled SQL script task. The first line whose 10th byte falls inside a
multi-byte character, which is common in Italian, German or French data, panics the background
task. The run aborts part way through, with some statements already applied.

Fix: use `line.get(..10).is_some_and(|h| h.eq_ignore_ascii_case("DELIMITER "))` and
`line.get(10..)`. A better fix: the scan also differs from the splitter's
`try_match_delimiter_directive`, because it matches `DELIMITER` lines inside strings and
comments too. Have the splitter return the delimiter in force at a given offset, so one place
owns the rule (Restructure rule). Add a test with a non-ASCII line on a MySQL dialect.

### [MEDIA] Schema compare proposes DROP TABLE for a source table whose definition was not read
`crates/gogosql-ui/src/admin/schema_compare.rs:1315-1326` (`definitions`) and `:1488-1510`

`definitions` silently skips a node whose `table_definition` returns `Ok(None)`. Scripted objects
became `Status::Error` rows in cycle 4, but tables were left out of that fix. A source table that
cannot be described is therefore missing from `source_defs`. If the target has it, the table
comes out as `OnlyTarget` with `DROP TABLE` (checked when "Include drops" is on). This is the
same data-loss pattern cycle 4 fixed for views and routines.

Failure: a source table the provider cannot describe (permissions, an unsupported kind, or a
catalogue row gone between listing and reading) with "Include drops" checked. Apply drops the
target table.

Fix: have `definitions` return the unread nodes. Turn each one into a `Row::unreadable(Table,
...)` and exclude it from the "only in target" pass. Check `cancel` between tables while doing
it.

### [MEDIA] Fake data puts values up to 999 into TINYINT / NUMBER(2..4) columns, and dupes small keys
`crates/gogosql-ui/src/admin/fake_data.rs:159`

`TypeFamily::SmallInt` covers `tinyint`, `smallint`, `int2` and `number(p<=4)`. It always gets
`rng.below(1000)`. MySQL TINYINT is -128..127, SQL Server TINYINT is 0..255, and NUMBER(2) holds
at most 99. `is_counted_key` also leaves out SmallInt, so a SMALLINT or TINYINT primary key gets
random values that collide.

Failure: Generate fake data on a MySQL table with a `status TINYINT` column. About 87% of the
INSERTs fail with out-of-range errors. A table with a `TINYINT` primary key fails on duplicates.

Fix: derive the range from the type: tinyint 0..=127, number(p) below 10^p, smallint
0..=32767. Count SmallInt keys from `key_base` too.

### [MEDIA] Schema compare row check boxes have no accessible name
`crates/gogosql-ui/src/admin/schema_compare.rs:1734-1737`

`egui::Checkbox::without_text(&mut r.include)` is added with no name. `transfer.rs` names the
same kind of box with `accessible_name(...)`. This breaks the "every widget has an accessible
name" convention, and screen readers announce a bare check box for each object.

Fix: name it, for example `tf("Compare_IncludeObject", &[&r.name])`, with the key added in all
five locale files. Better, move transfer.rs's `accessible_name` helper into `widgets` and use it
in both places.

### [MEDIA] Schema compare draws every row and every diff line every frame
`crates/gogosql-ui/src/admin/schema_compare.rs:1722-1759` and `:1942-1965`

The object list uses `ScrollArea::vertical().show` over all rows and builds `Vec<bool> shown`
every frame. The DDL diff is an `egui::Grid` over all `lines`. Neither is virtualized
(`show_rows`), unlike RunLog and multi_query.

Failure: a database with thousands of objects, or a selected procedure with a long body (the
diff can reach thousands of lines), lays out thousands of labels each frame while the dialog is
open. The repaints while loading make it worse.

Fix: use `show_rows` with a fixed row height over a cached index of the shown rows, rebuilt when
`kinds` or `hide_identical` change. Do the same for the diff lines.

### [MEDIA] Scheduler and workbench preferences write files on the UI thread
`crates/gogosql-ui/src/admin/scheduler.rs:53-57, 108-114, 230, 281` and
`crates/gogosql-ui/src/workbench/prefs.rs:241-270`

`tick()` calls `save()` from the frame loop each time a run finishes. That serializes and writes
every task with every run's log, up to 2,500 log lines each. `upsert`, `remove`, `run_now`,
`save_exports` and `prefs::save`/`update` also write synchronously on the UI thread. This breaks
rule 4 ("I/O on background threads"); `add_saved_export` was already moved off the thread.

Failure: a slow or network profile folder, or a large task history, stalls a frame each time a
scheduled run ends.

Fix: snapshot the data under the lock and write it on the task service, or on a single writer
thread that keeps the order. The ordered `WRITER` pattern in prefs.rs can be reused.

### [MEDIA] Multi-query dialog: closing it does not cancel the run as the comment claims
`crates/gogosql-ui/src/admin/multi_query.rs:193-195, 296-298`

The comment says every server's command is interrupted "by Cancel or by closing the dialog".
The overlay does not implement `Overlay::cancel`, so Escape and the default cancel path rely on
the drop. The Close button returns `OverlayResult::Close` without cancelling. That works only if
`Pending`'s Drop is reached.

The threads also get a clone of the token. Dropping the Pending cancels the handle (tasks.rs:20),
but the per-server threads started with `std::thread::spawn` are never joined if the task
thread is gone. They are bounded by the cancel token, which is acceptable. The lack of an
explicit `cancel()` is still inconsistent with every other admin overlay (apply_sql, backup,
transfer, loader).

Failure: minor in practice, but the Escape behaviour depends on how the overlay is dropped.

Fix: implement `cancel()` as the other dialogs do. Cancel the running task on Close.

### [BASSA] `CompareOptions::excludes` re-parses the pattern list for every name
`crates/gogosql-ui/src/admin/schema_compare.rs:204-208`

`NamePattern::list(&self.exclude, ...)` is rebuilt on each call. It runs once per table and
object on both sides, and once more in `diff_with`. Parse the patterns once per comparison and
keep them in the options.

### [BASSA] Fake data builds every statement twice in memory
`crates/gogosql-ui/src/admin/fake_data.rs:405-411`

`generate` returns a `Vec<String>` of up to 100,000 INSERTs. These are then joined into one more
`String` (`statements.join(";\n") + ";"`), so the whole script exists twice in memory before
ApplySql streams it. Have `generate` write a single `String`, or hand ApplySql a
`ScriptSource::Text` built directly.

### [BASSA] Transfer: the column check box is named with the table key
`crates/gogosql-ui/src/admin/transfer.rs:454-456`

The per-column include box uses `tf("Transfer_IncludeTable", &[name])`, so a screen reader says
"include table <column>". Add a `Transfer_IncludeColumn` key in all five locale files.

### [BASSA] Unlocalized error text from the terminal launcher
`crates/gogosql-ui/src/admin/terminal.rs:466`

`"no terminal emulator found"` is shown to the user in the Admin_TerminalFailed dialog. Use a
localization key with an error code.

### [BASSA] PlantUML export writes raw names
`crates/gogosql-ui/src/admin/er_export.rs:135-149`

`entity "{}"` and the column lines use `d.name`, `c.name` and `c.type_name` unescaped. A name
with `"`, `}` or a newline produces an invalid `.puml`. Escape or quote them, as the Mermaid,
DOT and draw.io exporters do.

### [BASSA] A duplicate `Engine` enum in the workbench
`crates/gogosql-ui/src/workbench/mod.rs:116-137`

`workbench::Engine` and `engine_of` duplicate `gogosql_data::admin::Engine::of`, with string
matching on the provider id (7 call sites). This breaks the "one place owns the rule"
convention. Use `gogosql_data::admin::Engine` and remove the copy.

### [BASSA] Schema compare: inconsistent connection labels, and no feedback after Save script
`crates/gogosql-ui/src/admin/schema_compare.rs:1622-1633, 1823-1825`

The target combo lists `display_name` while the source combo and the selected text use
`connection_name`. A finished save gives no confirmation; only an error is shown, and a stale
error is never cleared by a later success. Use `connection_name` in both places. Show a success
notification, and clear `self.error` when a save starts.

## Resolution

All 16 fixed: the scheduler no longer re-takes its own lock (watchdog test); masked passwords stay masked in every log line through one SecretMask type; DELIMITER detection is byte-safe for non-ASCII scripts; unreadable source tables become error rows like other objects; fake data respects each numeric range and refuses when keys are exhausted; virtualized schema compare lists; background preference writes; multi-query cancels on close; escaped PlantUML names.
