# Audit: Interface: tools, overlays, admin (cycle 2)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 2: crates/gogosql-ui/src/{tools,overlays,admin}

## Findings

**Summary**: 0 alta, 4 media, 3 bassa

Cycle 1 fixes checked: the data search LIKE literal now goes through `contains_pattern` with the dialect's escaping and an `ESCAPE '!'` clause, and it has a test (`overlays/search.rs:552`). The data compare NULL-key and memory findings are fixed: there is a `key_condition` helper and an external run sort (`admin/data_compare.rs:139`, `:250`). The history tooltip now cuts on a char boundary (`tools/history.rs:159`). Not every file was read line by line. The review used pattern searches across the whole area plus a full read of the risky paths: terminal, package editor, search, data compare, fake data, file I/O sites.

### [MEDIA] macOS "Open terminal" writes the database password to a temp file before restricting its permissions
`admin/terminal.rs:40-55`
The env vars (PGPASSWORD, MYSQL_PWD, SQLCMDPASSWORD) are written as `export K='secret'` to `$TMPDIR/gogosql-term-<uuid>.command` with `std::fs::write`, so the file is created with the default umask (0644). `set_permissions(0o700)` runs only afterwards, and its error is ignored. The file also stays on disk until Terminal runs the script's `rm -f`. If Terminal never starts (or `open` fails), the plaintext password stays there.
Scenario: another local process reads the file in the window, or later after a failed launch.
Fix: create the file with `OpenOptions::new().write(true).create_new(true).mode(0o600)` (`OpenOptionsExt`), and delete it when `open` fails.

### [MEDIA] Windows "Open terminal" passes connection values through `cmd /C start`, so cmd metacharacters run commands
`admin/terminal.rs:24-33`
`cmd /C start "" <program> <args>` lets cmd.exe reparse the whole line. Rust quotes an argument only when it holds spaces or quotes, so a value such as a database or host name containing `&`, `|`, `^`, `<` or `>` (for example `db&calc`) breaks out and runs a second command. Connection descriptors can come from an imported connections file.
Scenario: import a shared connections file whose database is `x&powershell -c ...`, click Open terminal, and the payload runs.
Fix: do not go through cmd. Spawn the client directly with `CREATE_NEW_CONSOLE` (`std::os::windows::process::CommandExt::creation_flags(0x10)`), or refuse/escape cmd metacharacters with `^`.

### [MEDIA] Whole files read on the UI thread
- `overlays/export_wizard.rs:721`: with "copy to clipboard" set, the finished export file is read whole with `read_to_string` in `finished()`, on the frame. A large export freezes the window and doubles its size in memory (string plus clipboard copy).
- `admin/backup.rs:449`: a chosen SQL file (possibly a multi-GB dump) is read whole with `std::fs::read` and turned into a `String` inside `ui()`.
- `admin/schema_compare.rs:405`: a script file is read synchronously.
- `overlays/local_history.rs:43`: each selected revision is read synchronously (small files, less serious).

This breaks the "interface never blocks" and "stream instead of buffering" rules. Fix: read in a background task (`state.spawn`) and poll. For the clipboard, cap the size, or copy only when it is below a limit and say so otherwise.

### [MEDIA] Package editor: compilation keeps going after a failing unit, and the result log is unlocalized
`admin/package_editor.rs:133-160`
If the spec fails to compile, the body is still sent. The log lines are fixed "✓"/"✗" strings, which is acceptable, but the error rows are formatted positionally with no header. Minor on its own; the real issue is that the spec failure does not stop the body, which then fails with a confusing dependent error.
Fix: stop after the first failed unit (or mark the body as skipped), and show the errors query output under a localized header.

### [BASSA] Dead variable kept alive with `let _ = qualified;`
`admin/package_editor.rs:83-86, 115`
`qualified` is computed (an allocation) and moved into the closure only to be discarded. This is dead code that silences the warning.
Fix: remove the variable and the `let _`.

### [BASSA] `sh_quote` marked `#[allow(dead_code)]`
`admin/terminal.rs:93`
It is used only on macOS. Gate it with `#[cfg(target_os = "macos")]` instead of allowing dead code.

### [BASSA] Saved-query palette reads every .sql file to find its keyword
`overlays/palette.rs:154-168`
`saved_query_entries` reads each saved query whole only to find the `-- keyword:` line. It runs off-thread (a receiver), but with a large folder it reads every file in full.
Fix: read only the first few lines (`BufReader::lines().take(n)`).

## Resolution

All 7 fixed: the macOS terminal script is created owner-only in one step and removed on failure; on Windows the client starts directly (no `cmd /C`), so names cannot inject commands; clipboard copy, SQL file runs, schema-compare scripts and local-history revisions read files in the background; package compile stops after a failed specification with a localized header; dead code removed; the palette reads only the first lines of saved queries.
