# Audit: SQL views, secret store and atomic writes (cycle 17)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 17: gogosql-sql, gogosql-persistence, gogosql-core

## Summary: 0 alta, 2 media, 2 bassa

Coverage note (honest scope): this pass did not read all 25.7k lines. It read in full
`gogosql-sql/src/header.rs`, `routine_header.rs`, `view_statement.rs` (parser and writer),
`splitter.rs` lines 55-230 and the DELIMITER matcher, `dialect.rs` `as_plain_create` /
`replace_ci` / `starts_with_ci`, `gogosql-persistence/src/json.rs` lines 1-260 and
`secrets.rs` lines 100-560, plus the full cycle 14-16 diff of the area (`git diff b85f980 HEAD`).
**Not read:** lexer.rs, tokenizer.rs, classifier.rs, formatter.rs, ddl.rs, ddl_reader.rs,
query_reader.rs, query_writer.rs, mcp_guard*.rs, completion.rs, the rest of dialect.rs and of
splitter.rs, every other persistence store (connections, workspace, history, query_history,
scheduler, settings, window) and all of gogosql-core. A follow-up audit should cover them.

### [MEDIA] Deleting a password does not stop the earlier store from handing it back
`crates/gogosql-persistence/src/secrets.rs:205-210` (with `:440-452`, `:189-200`)

`FallbackSecretStore::delete` only logs when the earlier store fails to delete, then deletes from
the primary and returns `Ok`. `get` then finds nothing in the primary and falls through to the
earlier store, which still holds the secret. `SecretToolStore::delete` even documents that it
reports a failed `clear` "so a fallback store does not hand the forgotten password back", but the
fallback swallows that error.

Scenario (Linux, keyring + secret-tool both available): the user clears a saved password; `secret-tool
clear` fails (locked collection, D-Bus hiccup). The keyring item is removed, the UI says it is
forgotten, and the next connect silently uses the old password from secret-tool. Same on Windows
with the DPAPI file if its flush fails.

Fix: propagate the earlier store's delete error (delete from the primary first, then return the
earlier error if any), or remember deleted keys in the fallback so `get` does not fall through for
them. Add a test with a fake earlier store whose `delete` fails.

### [MEDIA] `OR REPLACE` written with extra whitespace or a comment is kept as a modifier and doubled on write
`crates/gogosql-sql/src/view_statement.rs:57` and `:138-145` (`strip_replace_words`)

The cycle 14 rewrite reads the opening with the token scanner, but the replace words are still
stripped from the raw text with `starts_with_ci(modifiers, "OR REPLACE")`, which needs exactly one
space. `CREATE OR  REPLACE VIEW v AS …`, `CREATE OR\nREPLACE VIEW …` or `CREATE /* x */ OR REPLACE
VIEW …` keep `OR  REPLACE` (or `/* x */ OR REPLACE`) in `modifiers`; `write_as(parts, "CREATE OR
REPLACE VIEW", …)` then produces `CREATE OR REPLACE OR  REPLACE VIEW v …`, a syntax error when the
user saves or renames the view (same with `OR ALTER` on SQL Server).

Fix: take the words with the scanner (`s.take_words(&["OR","REPLACE"]) || s.take_words(&["OR","ALTER"])`)
right after CREATE/ALTER and start `modifiers` after them, deleting `strip_replace_words`; add tests
for the double-space, newline and comment spellings.

### [BASSA] Atomic write creates the temporary file with default permissions before copying the old ones
`crates/gogosql-persistence/src/json.rs:161-171`

The temporary file is created with the process umask (usually 0644), filled and synced, and only
then given the replaced file's permissions. A store the user restricted to 0600 (connections,
history with query text) is world-readable on disk for the duration of the write, and the
restriction is lost if the process dies between write and rename (the `.tmp` stays). Fix: read
the destination's permissions first and create the temporary with them (`OpenOptions` +
`std::os::unix::fs::OpenOptionsExt::mode` on Unix, set before writing elsewhere).

### [BASSA] Atomic write does not sync the directory after the rename
`crates/gogosql-persistence/src/json.rs:174`

On Linux/macOS the rename is not durable until the parent directory is fsynced; after a power loss
the file can revert to the previous version (or, on some filesystems, be empty) even though the
save reported success. Fix: on Unix, open the parent directory and `sync_all()` it after the
rename (ignore errors on platforms that refuse it).

## Checked and found correct
- `HeaderScanner::take_name` / `take_bracketed` (no underflow: bracketing always starts at `(`).
- `routine_header::read_header`: only the opening counts, dialect comments honoured, DEFINER skip bounded.
- `split_with_delimiters`: the delimiter vector stays the same length as the statements at every flush; directive and batch-separator branches record the delimiter before it changes.
- `JsonFile` unread gate and `set_aside` naming.

## Resolution

All 4 fixed: a failed delete in the earlier secret store is reported and never read back; OR REPLACE and OR ALTER read with the header scanner, whatever the spacing or comments; temporary files are created with the restricted mode and the directory is synced after the rename.
