# Audit: Interface: overlays, coverage pass (cycle 15)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 16 — UI overlays (coverage pass)

Files read completely (Read tool, line ranges):
- connection_editor.rs 1-957
- import_wizard.rs 1-2628
- export_wizard.rs 1-2069
- server_properties.rs 1-647
- transfer_history.rs 1-634
- palette.rs 1-521
- search.rs 1-599
- preferences.rs 1-339
- local_history.rs 1-326
- connections_io.rs 1-306
- wizard.rs 1-321
- panes.rs 1-257
- work_sessions.rs 1-111
- confirmation.rs 1-133
- sql_preview.rs 1-96
- about.rs 1-83

Nothing left unread in the assigned list (mod.rs, lock.rs, password_prompt.rs were not assigned).

## Summary: 0 alta, 2 media, 8 bassa

### [MEDIA] Local history decodes, line-indexes and diffs a revision of up to 256 MB on the UI thread
`crates/gogosql-ui/src/overlays/local_history.rs:110-119` (and `:94-98`, `:149-170`)

The revision bytes are read in the background (`spawn_read` with `MAX_LOAD_BYTES` = 256 MB). But `apply_read` runs in `poll_reading`, which is called from `ui()`. It then does three full passes on the interface thread: `String::from_utf8` (validation, or a lossy copy), `line_changes` (a `HashMap<&str, i64>` over every line of the revision and of the current text), and `line_starts`. This breaks the "interface never blocks / heavy work off the UI thread" rule.

Scenario: a `.sql` file of a few hundred MB (a data dump opened in the editor) has revisions. Selecting a revision freezes the window for seconds while it hashes millions of lines. Each click on another revision does it again.

Fix: do the decode, `line_changes(&text, &current)` and `line_starts` inside the background task. Return a `(String, (usize, usize), Vec<usize>)` and pass an `Arc<str>` of the current text so it is not cloned per read. Add a unit test for the task's result shape.

### [MEDIA] CREATE TABLE types of a new import table are matched by source name, not by column position
`crates/gogosql-ui/src/overlays/import_wizard.rs:606-620` (`target_columns`), `:548-567` (`apply_pending_columns`), `:718-721` (`columns_summary`); consumer `crates/gogosql-transfer/src/service.rs:1807-1822` (`create_table_statement`)

`target_columns()` names every `InferredColumn` after `m.source_column`. `create_table_statement` then finds the type for each mapping with `inferred.iter().find(|c| c.name.eq_ignore_ascii_case(&mapping.source_column))`. When two file columns differ only by case (`Id`/`ID`, `Value`/`value`, common in CSV exports), both declarations get the first column's type. That is the case even when the user chose a different type for the second one in the mapping grid. `apply_pending_columns` makes the same case-insensitive match, so a restored definition gives both columns the first saved mapping. `columns_summary` shows the type of the first exact match.

Scenario: a CSV with header `code,Code`, where the first is an INTEGER and the second is TEXT. The user sets `Code` → `VARCHAR(20)`. The generated (and executed) CREATE TABLE declares both as INTEGER, and the import then rejects or truncates every text value of the second column.

Fix: key everything by `source_index`, which `ColumnMapping` and `ColumnMappingRow` already carry. Give `InferredColumn` the source index, or send the type with each `ColumnMapping`. Match by index in `create_table_statement`, `apply_pending_columns` (with a fallback to the name for older definitions) and `columns_summary`. Add a test with two case-variant headers.

### [BASSA] Recent exports / Recent imports "Clear the history" deletes without asking
`crates/gogosql-ui/src/overlays/transfer_history.rs:533-542`

`write(state, None)` runs straight from the button. The query history's "Clear history" asks first (docs/features/sql-editor.md:295), so this destructive action is inconsistent and cannot be undone. The single-entry Delete is also immediate.
Fix: send a `Confirmation` (with `signal`, as the wizards do) before `write(state, None)`, and document it in import-export-and-compare.md.

### [BASSA] Connection export passphrase: minimum length counted in bytes, not confirmed, and kept after use
`crates/gogosql-ui/src/overlays/connections_io.rs:254`, `:36`, `:64`

`self.passphrase.len() >= 6` counts UTF-8 bytes, so three accented letters pass the "6 characters" minimum. There is also no second "confirm passphrase" field, so a typo makes the encrypted export, passwords included, unrecoverable. The `String` stays in the overlay until it closes and is cloned into the task without zeroizing.
Fix: use `chars().count()`, add a confirmation field for export (localized, all five files), and clear the passphrase once the task starts.

### [BASSA] Hidden connection parameters are saved with the connection
`crates/gogosql-ui/src/overlays/connection_editor.rs:221-241`

`descriptor()` keeps every non-empty value in `self.values`, including fields that `is_shown` now hides. For example, after switching sign-in from Entra ID back to SQL login, the Entra fields stay in the descriptor. They are saved, exported by Connections I/O, and passed to the driver.
Fix: filter `values` through `is_shown(&self.params, p)` when building the descriptor (the shown set is already cached in `derived`).

### [BASSA] Revision restore drops its `Pending` instead of detaching it
`crates/gogosql-ui/src/overlays/local_history.rs:287`

`let _kept = state.spawn(...)` drops the `Pending` at once. `Pending::drop` cancels, so the "keep the replaced text" write survives only because the task is `not_cancellable`. Every other fire-and-forget site uses `.detach()`.
Fix: `.detach()`.

### [BASSA] Server properties: the variables list is not read again after Set
`crates/gogosql-ui/src/overlays/server_properties.rs:450-462`

After the `ApplySql` dialog runs `SET …`, the Variables tab still shows the old value until the user presses Refresh, so the change looks as if it failed.
Fix: have ApplySql raise a completion flag (as `Confirmation::signal` does), and read `variables` again when it is set.

### [BASSA] Rejected-rows file vs source check compares paths literally
`crates/gogosql-ui/src/overlays/import_wizard.rs:458-464`

`Path::new(rejected) == Path::new(source)` misses `./f.csv` vs `f.csv`, and Windows case differences. If the rejected path came from the save dialog (`rejected_overwrite = true`) and names the source under another spelling, the import truncates the file it is reading.
Fix: compare canonicalized paths (canonicalize the parent dir off the UI thread, or in the import service before opening), and refuse there too.

### [BASSA] Per-frame allocations in wizard and dialog steps
- import_wizard.rs:1748: `t(&format!("Enum_ImportConflictPolicy_{policy:?}"))` every frame.
- import_wizard.rs:1880 and :2013: `duplicate_targets()` (lower-cased `String`s and two `HashSet`s) plus `mapping_errors()` (which calls it again) every frame of the mapping step.
- export_wizard.rs:1576-1578: `missing.join(", ")` + `tf` every frame of the summary.
- server_properties.rs:246: `refilter` lower-cases the filter every frame of each table before the cache check.
- connection_editor.rs:406: `value.to_lowercase()` per boolean field per frame. connection_editor.rs:509-515: `values_key` hashes the whole value map every frame.

Fix: cache these with the data they derive from (for example duplicates recomputed when the mapping changes, and the missing line built with the summary), and compare the filter before lowering it.

### [BASSA] Dangling comment in the export format step
`crates/gogosql-ui/src/overlays/export_wizard.rs:1272`

"A path proposed for the old format's extension is proposed again." sits after the last statement of the `if changed` block, with no code under it. The behaviour actually lives in `enter(STEP_DESTINATION)` → `propose_path`.
Fix: move the sentence to `propose_path`, or delete it.

## Checked and found correct
- The import and export overwrite/replace confirmations use a signal flag and an off-thread existence check.
- The import restore chain (probe → preview → target → mapping → summary) and the stale-CREATE fingerprint.
- `has_statement` and `is_type_name` reject injected type text.
- `split_name`/`qualify_target` quote each part once.
- Preferences memento merge, including removed shortcuts.
- Palette and search cancel their tasks on Drop.
- Connection editor abandoned connects are handed to the shell.
- Colours come from the Palette only, and the combos are named.

## Resolution

All 10 fixed: local history decodes and diffs in the background; import column types matched by source position; history Clear asks first; the export passphrase is counted in characters, confirmed and zeroed; hidden connection fields are not saved; server variables reread after Set; per-frame work removed from the wizards and dialogs.
