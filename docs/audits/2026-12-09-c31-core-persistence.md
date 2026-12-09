# Audit: Core, persistence and localization, continued (cycle 31)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 31, A1 continuation: abstractions, core, localization, persistence (rest)

## Summary: 0 alta, 1 media, 3 bassa

## Findings

### [MEDIA] Exported files bypass the one atomic write; a second, weaker copy lives in transfer.rs
- `crates/gogosql-persistence/src/json.rs` (doc of `write_atomic`) says "the stores, the editor's scripts and **every exported file** go through it". They do not:
  - `crates/gogosql-ui/src/overlays/connections_io.rs:115` `std::fs::write(&path, bytes)?` (connection export)
  - `crates/gogosql-ui/src/admin/docs.rs:254` (documentation HTML), `crates/gogosql-ui/src/admin/schema_compare.rs:2122` (sync script), `crates/gogosql-ui/src/workspace/extensions.rs:682` (JSON)
  - `crates/gogosql-abstractions/src/transfer.rs:463` (import definition) has its own temp+rename: no `sync_all`, no parent sync, permissions of the replaced file not kept, temp named via `with_extension` (replaces the extension).
- Scenario: user overwrites an earlier connection export / sync script on a full disk or a dropped network share: the old file is truncated and the new one half written; both lost. The import definition can be lost on power failure (rename before data is on disk).
- Fix (restructure): move `write_atomic`/`write_atomic_with` down to a crate every caller can reach (e.g. `gogosql-core` or `gogosql-abstractions`), re-export from persistence, delete the transfer.rs copy, and route the four UI writes through it.

### [BASSA] Task failures built in tasks.rs carry no error code and duplicate the reporter's fallback
- `crates/gogosql-core/src/tasks.rs:456-463`: when no translator matches, `build_failure` makes `ErrorDetail::new("Error_BackgroundTaskFailed")` with no `.code(..)`, and drops `sql_state`/`engine_error_code` of a `GgsError::Database`. `ErrorReporter::translate` (`errors.rs:108-138`) already owns that fallback (with `GGS-GEN-0000`/`GGS-GEN-0003` and the SQL state). Panics (line 416) end here too.
- Scenario: a task fails with an untranslated I/O or database error: the Activity panel/toast shows no `GGS-` code, against the "errors carry a code" rule; the engine's SQLSTATE is lost.
- Fix: `reporter.translate(error, "Error_BackgroundTaskFailed", task.correlation_id)` then push the title arg when the key is the fallback (or give `translate` an args parameter), so one place owns the fallback.

### [BASSA] `localize_argument` translates user data that looks like a key
- `crates/gogosql-localization/src/lib.rs:184-203`: every `trf` argument with `_`, no space, < 80 chars that is a catalogue key is replaced by its translation. Arguments are also object names, file names, column names.
- Scenario: a table named `Common_Cancel` / `Grid_Copy` (any of the 2796 keys) shows in an error or summary as "Cancel"/"Copy" (localized), i.e. a wrong object name in a message.
- Fix: make key-arguments explicit (e.g. a typed arg `Arg::Key`/`Arg::Text`, or a reserved prefix used by `ErrorDetail::arg_key`) instead of guessing.

### [BASSA] DPAPI store keeps an unsaved secret in its cache after a failed flush
- `crates/gogosql-persistence/src/secrets.rs` (`WindowsDpapiSecretStore::set`/`delete`, ~line 500): the cache map is mutated before `flush`; on a write failure the error is returned but the cache keeps the new value (or the deletion), so later `get` in the same session disagrees with disk.
- Fix: edit a clone and swap it in only after `flush` succeeds (as `BookmarkStore::change` does).

## Checked, no problem
- json.rs: `JsonFile` gate (unreadable file never overwritten, set aside on recovery), atomic write with fsync + parent sync + perms, PascalCase/opaque handling.
- connections.rs: string-secret migration under the gate, secret cleanup on delete and on dropped pairs, environment read tolerant of numbers/strings.
- workspace.rs: bookmark cache swap after save, local history retention (KEEP=50), AES-GCM export with PBKDF2 310k, import strips `EXECUTABLE_OPTION_NAMES` and turns `Command` password source into `Ask`; export without secrets strips secret params and connection-string passwords (UI passes `SECRET_OPTION_NAMES`).
- query_history.rs: bounded by count and 32 MiB, per-entry cap, masking, throttled flush with `flush()` called by the store writer (`gogosql-ui/src/stores.rs:374`) and on Drop; consistent lock order cache -> flush_state. Bare (unquoted) values after PASSWORD not masked is a recorded decision.
- secrets.rs: keyring verify-after-set, Fallback store tombstones, lazy store choice, secret-tool stderr drained on a thread.
- tasks.rs: panic caught, cancel only when cancellable and running, completed list capped at 100, progress wakes throttled.
- errors.rs: translator chain sorted by order, read lock not held during translation.
- Localization: all 5 resources have the same 2796 keys, and the same placeholder indices per key; format.rs plural/`#`/N/F/G formatting correct.
- connection_options.rs, value.rs (Interval parse/Display), execution.rs (`segments`/`runs`) reviewed: no defect.

## Files read
persistence: secrets.rs, json.rs, connections.rs, workspace.rs, query_history.rs (non-test parts).
core: tasks.rs, errors.rs. localization: lib.rs, format.rs, resources key/placeholder check.
abstractions: connection_options.rs, value.rs (lines 1-317), execution.rs (lines 1-425); transfer.rs 440-470 only.

## Files left
persistence: history.rs, scheduler.rs, settings.rs, window.rs, lib.rs, errors.rs.
abstractions: rest of value.rs (317+), execution.rs (425+), transfer.rs (most), connection.rs outside 340-600.
localization: plural.rs.

## Resolution

Fixed: one atomic write in gogosql-abstractions (atomic_file.rs) used by every export and the import definition; background task failures go through ErrorReporter with a code; key arguments are marked explicitly instead of guessed; the DPAPI store swaps its cache only after a successful write.
