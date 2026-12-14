# Audit: DDL generation, core and persistence, coverage pass (cycle 17)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 17: ddl.rs (non-test, except 1800-1886), gogosql-core, gogosql-persistence

Coverage: `crates/gogosql-sql/src/ddl.rs` 1-1799 and 1887-2124. The test module runs from 2125 to the end, so it was skipped as the brief asked. `crates/gogosql-core/src/*` read in full (clock, errors, lib, logging, notifications, paths, tasks). `crates/gogosql-persistence/src/*` read in full (connections, errors, history, lib, query_history, scheduler, settings, window, workspace), plus json.rs 255-443 and secrets.rs 1-100 and 560-834. Nothing was left unread.

## Summary: 0 alta, 1 media, 4 bassa

### [MEDIA] A password inside the ODBC connection string is written in plain text to connections.json (and to exports without secrets)
`crates/gogosql-persistence/src/connections.rs:76-114`, `crates/gogosql-ui/src/stores.rs:264-280`, `crates/providers/odbc/src/lib.rs:217-226`, `crates/gogosql-persistence/src/workspace.rs:329-340`

The secret resolver sends only parameters of kind `Password` plus `SECRET_OPTION_NAMES` to the secret store. ODBC's `ConnectionString` parameter is an ordinary text parameter, and its hint ("Use this instead of a DSN to pass driver options directly") invites `Driver=…;Uid=u;Pwd=secret;`. That value goes verbatim into `connections.json`. `export_connections(include_secrets = false)` also leaves it in, so a "without passwords" export still carries the password. The Debug masking added in cycle 6 does not cover persistence.

Scenario: a user types `DSN=prod;PWD=hunter2` in the ODBC connection string. `hunter2` ends up in plain text in `~/.config/GoGoSql/connections.json` and in every shared export.

Fix: give the provider a way to declare secret parts of a composite parameter. For example, a provider hook that splits `Pwd`/`Password` keys out of the connection string on save, keeps them in the secret store under `connection/<id>/ConnectionString.Pwd`, and merges them back in `restore_secrets`. Use the same hook in `export_connections` when `include_secrets` is false. Add a test showing that the file never holds the value.

### [BASSA] `mask_secrets` is quadratic on bare matches
`crates/gogosql-persistence/src/query_history.rs:149-165`

For every bare value matched after PASSWORD, PWD, SECRET or IDENTIFIED, `inside_literal(sql, start)` counts every quote from byte 0 to the match. A script with k such matches and n bytes costs O(n·k), and `carries_secret` runs it a second time. The cost lands on the store-writer thread (`stores.rs:217`), so a large dump with many `password = @p` or `SELECT password FROM …` lines can stall history writes for minutes. The full text is masked before `cap_text` cuts it to 64 KiB.

Fix: compute the literal state incrementally. Walk the matches in order and keep a running quote count from the previous match end. Also consider masking only the part `cap_text` keeps (cap first with some margin, then mask).

### [BASSA] Settings listeners can end on an older value than `current()` and the file
`crates/gogosql-persistence/src/settings.rs:79-90`

`save` releases `save_gate` before `raise`. With two concurrent saves A then B, B can raise before A, so subscribers (the localization culture, for example) see B and then A. The file and `current()` hold B, but listeners end on A. The doc comment promises that the last save wins.

Fix: raise while still holding the gate (listeners are cheap and do not call back into `save`), or stamp each save with a sequence number and skip stale raises.

### [BASSA] `NotificationService::changed` drops the snapshot outside the edit's lock
`crates/gogosql-core/src/notifications.rs:392-410, 489-491`

`notify`, `mark_as_read`, `mark_all_as_read` and `clear` edit `state` and release the lock. `changed()` then takes the lock again to clear `snapshot`. A reader in between gets the snapshot cached before the edit, while `version()` has not moved yet. The window is transient, but the reader can store that version and then skip the rebuild, depending on read order. It also takes the lock twice per change.

Fix: set `state.snapshot = None` inside the same locked block that edits the entries, and bump the version before releasing the lock.

### [BASSA] `to_pretty_bytes` deep-clones the whole JSON tree before stripping nulls
`crates/gogosql-persistence/src/json.rs:258-260`

Each caller (settings, window, the export and import histories) already owns the `Value` it passes by reference. `strip_nulls(value.clone())` copies the whole tree on every write. `unwrap_or_default()` would also write an empty file if serialisation ever failed.

Fix: take `Value` by value (`to_pretty_bytes(value: Value)`) and return `serde_json::Result<Vec<u8>>`, mapped to `file_failed` by the callers.

## Checked and found correct
- ddl.rs: the FK, index and constraint phase ordering, unnamed FK handling, column pairing (`column_sources`), the comment and identity restatement logic, the SQLite FK guard (the table name is escaped), `dependent_views` (the lowercase byte offsets are consistent), `needs_default_to_add` and the rowid alias. The ANSI hooks quote every identifier.
- Earlier fixes still in place: the history files are set aside rather than overwritten (`JsonFile`), the shared scheduler and bookmark stores serialise their changes, secret names are kept for uninstalled providers, imported connections lose their executable options, the PIN compare runs in constant time, the query history is capped in bytes and in count, and progress wakes are throttled.
- core/tasks.rs: panics are caught, a failed thread spawn is reported, and the completed list is bounded. The logging filter prefix `gogosql` matches every crate target.

## Resolution

All 5 fixed: passwords inside connection strings go to the secret store (whole strings when they cannot be parsed), with migration of earlier files and removal from password-free exports; secret masking in history is linear; settings listeners hear changes in order; notification edits update their snapshot under one lock; JSON files are serialized without a copy and never written empty.
