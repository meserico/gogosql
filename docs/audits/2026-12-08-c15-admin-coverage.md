# Audit: Interface: admin dialogs and demo, coverage pass (cycle 15)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 16 coverage audit: admin dialogs (part) and app/demo.rs

Files read completely with the Read tool (line ranges):
- admin/mod.rs 1-53, loader.rs 1-104, terminal.rs 1-129, run_log.rs 1-184
- admin/data_compare.rs 1-918, data_compare/script.rs 1-98, data_compare/sorted_rows.rs 1-458
- admin/apply_sql.rs 1-974 (as it stood; another agent is editing it), backup.rs 1-659 (same), scheduler.rs 1-1138 (same)
- admin/script_stream.rs 1-426, docs.rs 1-286, er_export.rs 1-368, explorer_menu.rs 1-1212
- admin/multi_query.rs 1-425, package_editor.rs 1-339, prerequisites.rs 1-250, sequence.rs 1-414
- admin/schema_compare.rs 1-2650, users.rs 1-819, app/demo.rs 1-362

Nothing left unread.

## Summary: 2 alta, 8 media, 11 bassa

### [ALTA] Compare dialogs apply the script to whatever target is selected now, not the target that was compared
`admin/schema_compare.rs:1669-1671, 1975-2016`; `admin/data_compare.rs:559-561, 702-713`

Both dialogs look up `target` from the combo box on every frame. The comparison's rows or `Outcome` are kept when the user picks another connection afterwards. Apply to target, Open in editor and Save script then use the newly selected session.
Failure: compare dev against staging (a table only in staging, "Drop what is only in the target" ticked), then pick prod in the Target combo and press Apply. The staging migration (ALTERs, DROP TABLE) goes to prod. Data compare does the same with its INSERT/UPDATE/DELETE sync script. A schema compare from a DDL file behaves the same way.
Fix: store the compared target's id, and its engine for `render_script`, with the result (`rows` / `outcome`). Clear the result, or disable Apply/Open/Save with a reason, when the selected target, the target schema or the target table differs from the one compared. Add a kittest that switches the target after a compare.

### [ALTA] Query on several servers bypasses the connection safety rules
`admin/multi_query.rs:242-289`

The worker checks only `is_read_only`. It never calls `safety::gate` or `safety::approve`, which the editor (`documents/sql_editor.rs:368`), `ApplySql`, transfer and the cart all go through. So it skips the Production write confirmation, the rule that refuses structure changes or data changes, the "UPDATE/DELETE without WHERE" warning and the query timeout.
Failure: tick five connections, two of them Production with "confirm writes" and one with "block structure changes", and run `DELETE FROM orders`. It runs on every server with no question asked.
Fix: before spawning, classify the statements per target dialect and run `safety::gate` for each chosen session. Refuse the blocked ones with the gate's reason (as an error row). For the confirm ones, require an acknowledgement checkbox (like `ApplySql`) or route through `safety::approve`. Apply `safety::timeout_seconds` to `CommandOptions`. Add a test.

### [MEDIA] Scheduled SQL-script tasks ignore the connection safety rules
`admin/scheduler.rs:505-520`

A scheduled script on a private session checks only `is_read_only`. A connection whose rules refuse structure changes, imports or data changes still gets them every night. The editor would have refused the same script.
Fix: in `start`, compute the `Operation` of the script with the same classification `ApplySql::operation_now` uses (a file source counts as structure plus data, as a large script does). Refuse a task the gate refuses (`refusal`), with a coded error recorded in the run log. Confirmation rules cannot be asked unattended: either refuse those too, or require an explicit "allowed unattended on this connection" acknowledgement stored with the task when it is saved in `ScheduleEditor`.

### [MEDIA] Package editor locks up when the compile dialog is closed without running, and reports "compiled" when nothing compiled
`admin/package_editor.rs:140-147, 211-229, 323`; `admin/apply_sql.rs:685-688`

`compile` stores `self.compiled = Some(flag)` and opens `ApplySql`. Only `ApplySql` raises the flag, and only when a run ends. If the user closes or escapes the apply dialog without running, the flag is never raised: `can` stays false forever, so Compile is permanently disabled. `request_repaint_after(120ms)` also keeps the app repainting about 8 times a second for as long as the editor is open.
When the run is cancelled or fails before reaching the server (refused, connection lost), `finished` is still raised. `read_errors` then finds no rows in `ALL_ERRORS` and shows "✓ Package compiled".
Fix: give `ApplySql` an outcome signal that also fires on close without run (for example a shared `Arc<AtomicU8>` holding NotRun/Failed/Ok, set in `Overlay::cancel` and on the Close button). The editor clears `compiled` on NotRun and reports the failure instead of reading `ALL_ERRORS` when the run did not succeed. Add a kittest that closes the apply dialog and checks Compile is enabled again.

### [MEDIA] Secrets leak through partial statement quotes in driver errors
`admin/apply_sql.rs:74-84, 108-121, 602, 713`

`SecretMask::scrub` replaces only whole real statements (`out.contains(core(real))`). Drivers usually quote a fragment of the statement. MySQL says "…near 'IDENTIFIED BY 'S3cret!'' at line 1"; PostgreSQL says `syntax error at or near "…"` with a context line. That fragment is not the whole statement, so the password reaches the run log, the copy of the log and the error text. In the `Err` branch at line 713 the outcome is `RunOutcome::default()`, with no mask at all.
Failure: Users and roles > Create user on MySQL with a password the server rejects for a policy reason or a syntax quirk. The log shows the plain password.
Fix: let `SecretMask` also carry the secret values themselves (the password the users form typed). Have `scrub` replace every occurrence of each secret, and of its SQL-escaped spelling (`'` doubled), whatever surrounds it. Build the error-branch outcome with `RunOutcome::masked(self.mask.clone().unwrap_or_default())`. Extend `the_preview_masks_the_password_and_runs_the_real_one` with an error that quotes only a fragment.

### [MEDIA] Run SQL file silently corrupts non-UTF-8 scripts and keeps a UTF-8 BOM
`admin/backup.rs:513-517`; `admin/script_stream.rs:155, 166-195`

`read_script` decodes a whole (≤1 MB) file with `from_utf8_lossy`. `StatementStream::decode` turns every invalid byte of a large file into U+FFFD. A Latin-1 or Windows-1252 dump, or a UTF-16 script, therefore runs with `�` written into the data, and nothing warns. A UTF-8 BOM stays as `\u{FEFF}` at the start of the first statement, which PostgreSQL and others reject as a syntax error. The editor's reader (`script_files::read_script`) refuses non-UTF-8 instead, and c11 introduced "one strict UTF-8 decoder for every importer", so script files now follow two different rules.
Fix: one script-file decoder shared by `script_files`, `backup::read_script` and `StatementStream`. It strips a UTF-8 BOM, detects a UTF-16 BOM (decode it, or refuse with a coded error), and refuses invalid UTF-8 with a coded, localized error naming the byte offset (only the preview's cut tail may be trimmed). Tests for BOM, UTF-16 and Latin-1 input.

### [MEDIA] Schema compare "Ignore case" (on by default) also hides real differences in string literals
`admin/schema_compare.rs:249-251, 265-267, 280-292, 1003-1004`

`normalize` lowercases the whole definition, string literals included. Views, routines, triggers and column defaults that differ only in a literal's case are therefore Identical, and no statement is written.
Failure: a view `WHERE status = 'Active'` on the source and `'active'` on the target, or a default `'EUR'` against `'eur'`, shows as Identical with the default options. The migration leaves the target wrong.
Fix: lowercase only outside quoted literals. Walk the text with the dialect's tokenizer, as `retarget` and `safety::scopes` do, and keep string tokens as they are. Use the same helper in `same_expression`. Add a test.

### [MEDIA] Tables created by the schema migration lose their foreign keys
`admin/schema_compare.rs:1561-1566`

An "Only in source" table has `wanted.foreign_keys.clear()` and is created without them. No later statement adds them. Unlike the transfer's deferred FK step, nothing here re-creates the keys. The feature document (`docs/features/import-export-and-compare.md`, Compare schemas) does not mention it.
Failure: a schema compare that creates `order_lines` in the target leaves it without its FK to `orders`. Referential integrity is silently lost.
Fix: emit the cleared foreign keys as `ALTER TABLE … ADD CONSTRAINT … FOREIGN KEY` statements, through the target DDL generator's `generate_alter` from the FK-less table to the full one. Order them after every CREATE TABLE in `sync_statements` (a rank after tables), so references between new tables resolve. Test it and document it.

### [MEDIA] Background work started through LoadThen cannot be cancelled
`admin/loader.rs:21, 53-58, 65`; callers `admin/docs.rs:194-206`, `admin/explorer_menu.rs:731-760, 1194-1205`

The work closure has the signature `FnOnce() -> GgsResult<T>` and is spawned as `move |_, _| work()`, which throws the cancellation token away. Cancel, Escape or dropping the overlay cancel a token nobody reads. "Generate HTML documentation" on a schema of thousands of tables (one `table_definition` per table) keeps running to the end and holds the session. So do "Script as CREATE" for a large selection and the table walk for Transfer data.
Fix: change the closure to `FnOnce(&CancellationToken) -> GgsResult<T>`. Check the token between items in `docs::generate_command`, in bulk script create and in `collect_tables`, and pass it to `with_connection_cancellable` where a query runs.

### [MEDIA] Data compare treats equal numeric keys spelled differently as different rows
`admin/data_compare/sorted_rows.rs:63`; `admin/data_compare.rs:145-150`

`KeyPart::Number` breaks ties by the text, so `7` and `7.00` are two keys. Across engines this is common: PostgreSQL NUMERIC(10,2) gives `7.00`, SQLite gives `7`, and a float key may come back as `7.0`. Every row then shows up as one insert plus one delete. With the default insert/update ticked, applying the script fails on duplicate keys or creates duplicates in a table without a constraint. The document says "a number read as text on one side matches the same number on the other", which holds only for identical spellings.
Fix: compare numeric key parts by canonical decimal value (strip trailing fractional zeros, normalize `-0`, exponent form), not by text. Keep text only for non-numeric values. For non-key columns at tolerance 0, use the same canonical form so `7` against `7.00` is not an UPDATE. Add a cross-type test (Int against Decimal "7.00").

### [BASSA] Data compare: a script read for a previous result can open after a new comparison started
`admin/data_compare.rs:603-613, 702-713`

Compare stays enabled while `reading` is pending. When the old read finishes, it opens Apply or Editor for the previous outcome, and possibly another target.
Fix: disable Compare while `reading`, or drop `reading` (cancelling it) in `run`.

### [BASSA] Scheduler wakes the whole app every 5 s, even with no tasks
`admin/scheduler.rs:377-381`

`tick` always requests a repaint after 5 s, so an idle app with zero scheduled tasks redraws a full frame every 5 seconds forever, which costs battery and CPU (rule 4).
Fix: with no enabled tasks, request nothing. Otherwise request a repaint at the earliest `next_run` (capped), not a fixed 5 s.

### [BASSA] The task editor opened before the tasks were read shows no saved exports
`admin/scheduler.rs:700-706, 823, 842`

"New task" is drawn before `task_rows` reports loaded. `ScheduleEditor::new` takes `saved(state)` once, an empty list while loading, and never refreshes it. The Export action then says "no saved exports" even when there are some.
Fix: draw New only once loaded, or have the editor re-read `saved()` while `!is_loaded()`.

### [BASSA] Backup dialog: safety gate computed every frame; schema-only/data-only toggle fights the user
`admin/backup.rs:379-381, 402-414`

`safety::gate` (settings lookup and allocation) runs on every frame of a restore dialog; ApplySql caches it. Ticking "Data only" while "Schema only" is on unticks Data only again on the same frame, so the user cannot switch directly.
Fix: cache the gate as `ApplySql::gate` does. Untick the other box when one changes (`.changed()`) instead of always clearing `data_only`.

### [BASSA] Streamed script: 100 % progress after a stop on error; DELIMITER matched inside strings and comments
`admin/script_stream.rs:198-219, 336`

After `failed && stop_on_error`, `bytes_done` is set to `total`, so the bar reads 100 % for a run that stopped early. `delimiter_after` scans raw lines, so a string literal or a comment line beginning with `DELIMITER x` changes the delimiter carried into the next window. A whole-text split would not do that.
Fix: store `total` only on a full run. Take the delimiter from the splitter's own directive results (the statements of kind delimiter directive) rather than rescanning lines.

### [BASSA] Sequence editor allocates every frame; increment 0 is accepted
`admin/sequence.rs:141-151, 327-329`

`refresh_preview` builds a `PreviewKey` (a `SequenceSpec` clone and four `String` clones) every frame just to compare it (rule 4). `DragValue` for the increment accepts 0, which every engine rejects at run time.
Fix: compare against the cached key field by field without cloning, or bump a version on `changed()`. Refuse an increment of 0 in `refresh_preview` with a localized reason.

### [BASSA] Explorer menu: empty maintenance and bulk drop scripts
`admin/explorer_menu.rs:563-578, 682-694, 885-887`

When `maintenance` returns `None` for every node, the dialog gets the SQL `";"`, which passes `blocked_reason` (it is not blank) and runs an empty statement. Bulk Drop is always enabled. Nodes whose `drop_object` is `None` are silently skipped, yet their names stay in the dialog title, so the user believes they will be dropped.
Fix: return early, or disable the entry, when no statement was built. Build the title from the nodes that produced a statement, and list the skipped ones in the message.

### [BASSA] Demo mode blocks the UI thread and can hang forever
`app/demo.rs:79-84, 104-118, 192-199, 311-333`

`connections.connect`, `collect_tables` and `table_definition` run on the UI thread, against the rule that the interface never blocks. A scenario whose scripted step never succeeds (a renamed explorer row, a failed connection) never takes its screenshot, and the process never quits, so `scripts/screenshots.py` hangs.
Fix: run the connection and catalogue reads as background tasks polled in `step`. Add an overall deadline (for example 30 s) after which the run writes an error, exits with a failure code, and closes.

### [BASSA] Multi-query Copy writes cells with tabs or line breaks unescaped
`admin/multi_query.rs:302-307`

A value containing `\t` or `\n` breaks the copied table's rows and columns.
Fix: reuse the results grid's TSV copy (quote fields that hold tab, newline or quote).

### [BASSA] Mermaid export: column names collide or lose their letters
`admin/er_export.rs:137-146`

`ident` maps every non-ASCII-alphanumeric character to `_`. `città` and `citt_`, or `a-b` and `a_b`, become the same attribute, and non-Latin names become runs of `_`. Tables got a unique `table_id`, columns did not.
Fix: emit the attribute as `type name` with the name made unique (an index suffix on collision), and keep the real name in Mermaid's comment field (`"…"`) so it stays readable.

### [BASSA] Schema documentation: leftover double conversion, and pages pile up
`admin/docs.rs:101, 210-216`

`t("Docs_Comment").to_string().to_string()` converts twice. Every generation writes a new timestamped file under the data folder's `docs` directory, which nothing ever removes.
Fix: drop the extra `to_string`. Keep only the most recent N pages per title, or write to the temporary folder, and document it.

## Resolution

All 21 fixed: compare results keep the target they were compared against, and Apply, Open and Save use only it; the multi-server query passes every connection through the safety gate with a timeout; scheduled scripts use an unattended gate (GGS-SCHED-0005/0006); package compile reports its real outcome; secrets masked anywhere in error text; one streaming script decoder (GGS-SCR-0001); Ignore case leaves literals alone; migrated tables get their foreign keys afterwards; LoadThen work is cancellable; numeric keys compared canonically; plus scheduler, backup, streamed-script, sequence, explorer-menu, demo, Mermaid and HTML-docs fixes.
