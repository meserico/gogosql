# Audit: gogosql-sql, gogosql-abstractions, gogosql-core, gogosql-persistence, gogosql-localization

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit r2: core crates (gogosql-sql, -abstractions, -core, -persistence, -localization)

## Findings

**Summary**: 3 alta, 3 media, 3 bassa

### [ALTA] MCP guard lets privilege/password/read-only changes through `SET` as a plain read
`crates/gogosql-sql/src/mcp_guard.rs:654-698` (`Statement::set`)

Only `SET GLOBAL/PERSIST/@@GLOBAL…`, `SET ROLE` and `SET SESSION AUTHORIZATION` are recognised as
sensitive, and the transaction words are matched only as exact bare words. Everything else falls to
`P::ReadData`, so a read-only MCP mode accepts:
- MySQL `SET PASSWORD FOR 'app'@'%' = 'x'` (changes another account's password) and
  `SET DEFAULT ROLE ALL TO u` (changes a user's grants): first word `PASSWORD` / `DEFAULT` → ReadData.
- PostgreSQL `SET SESSION ROLE admin` / `SET LOCAL ROLE admin`: first word is `SESSION`/`LOCAL`
  and the second is not `AUTHORIZATION` → ReadData (privilege switch with read power only).
- PostgreSQL `SET "default_transaction_read_only" = off`: the quoted name is not a `Word`
  token, so `words` holds `""` and `touches_tx` is false → ReadData.
- MySQL `SET @@SESSION.transaction_read_only = 0` / `SET @@transaction_read_only = 0`: the
  tokenizer keeps `@@SESSION.TRANSACTION_READ_ONLY` as one word, which is not in the list → ReadData.

Scenario: an agent connected in read-only mode resets a user's password or turns the session's
read-only flag off, then writes. Fix: handle `PASSWORD`, `DEFAULT ROLE`, `[SESSION|LOCAL] ROLE`
as `P::Security`; compare the setting name after stripping `@@SESSION.`/`@@LOCAL.`/`@@` and
quotes (use the token text for quoted identifiers); fail closed (unrecognised) for unknown
`SET` forms on engines where `SET` can change privileges. Add cases to `mcp_guard/tests.rs`.

### [ALTA] Query-history masking misses `N'…'` (and other prefixed) literals: passwords stored in plain text
`crates/gogosql-persistence/src/query_history.rs:76-99` (`mask_secrets`), `:103-109` (`carries_secret`)

After `PASSWORD|SECRET|PWD … =`, the value alternative `[^\s;,)'"]+` matches the bare `N` of
`N'secret'`; the value is "bare" and the keyword is not IDENTIFIED, so the match is returned
unchanged. `carries_secret` then only catches it when `CREDENTIAL` also matches
(CREATE/ALTER USER|LOGIN|ROLE). So with the default `history_skip_secrets = true`:
- `CREATE MASTER KEY ENCRYPTION BY PASSWORD = N'S3cret!'`
- `CREATE DATABASE SCOPED CREDENTIAL c WITH IDENTITY = 'u', SECRET = N'S3cret!'`
are neither skipped nor masked, and land verbatim in `query-history.json`. Connection strings
inside literals (`'…;Pwd=secret;…'` in OPENROWSET/OPENDATASOURCE) are also kept, since a bare
value after `PWD=` is never masked. Fix: accept an optional literal prefix (`N`, `E`, `_utf8…`)
before the quote in the value group and mask it; treat `PWD=`/`Password=` bare values inside
string literals as secrets; add tests for each form.

### [ALTA] `strip_check` slices at non-character boundaries: panic on non-ASCII CHECK expressions
`crates/gogosql-abstractions/src/design.rs:185-199`

`s[..5]` (when `s.len() >= 5`) and `s[s.len() - suffix.len()..]` index bytes without checking
`is_char_boundary`. A check condition from the catalogue such as `città IS NOT NULL` (Oracle/
SQLite unquoted column; `à` spans bytes 4-5) panics on `s[..5]`; a condition whose last 10-11
bytes cut a multibyte character (e.g. `nome <> 'perché'`-like literals) panics on the suffix test.
Called by `TableConstraintDefinition::check`, i.e. whenever a table with such a constraint is
loaded into the designer. Fix: use `s.get(..5)` / `s.get(s.len()-n..)` (or
`dialect::starts_with_ci`-style helpers that check boundaries) and add a non-ASCII test.

### [MEDIA] `unquote` of an unterminated quoted name panics on a trailing multibyte char (unknown-names check)
`crates/gogosql-sql/src/references.rs:172-179`; same pattern in `crates/gogosql-sql/src/name_resolver.rs:212-214` (`Tok::name`) and `:246-249` (dollar body)

The tokenizer returns an unterminated `"…`/`` `… ``/`[…` as a `QuotedIdentifier` running to the
end of the text. `unquote` checks only the first byte and slices `[1..len-1]`, so the text
`SELECT * FROM "città` (the user is still typing the closing quote at the end of the buffer)
cuts `à` in half and panics. The check runs in `gogosql_data::completion::unknown_names` after a
typing pause; the task framework catches the panic, but each pause produces a "task failed"
error and the diagnostics stop. In `name_resolver`, the dollar-body slice
`t.text[tag..len-tag]` likewise panics on an unterminated `$$…` ending inside a multibyte
char (`$$èa`), and assumes the closing tag without checking it. Fix: one shared
`unquote` helper (there are five copies: references, name_resolver, ddl_reader, query_reader,
routine_header, view_statement) that requires the matching closing quote, and for dollar bodies
require `text.ends_with(tag)`.

### [MEDIA] Query history clones the whole 5000-entry list on every executed statement
`crates/gogosql-persistence/src/query_history.rs:198-224` (`change`), `:145-155` (`add`)

`change` does `entries.clone()` (every entry with its SQL string) before every edit, including the
deferred-write path where nothing is written to disk, then `insert(0, …)` shifts the vector.
Running a script of thousands of statements copies up to 5000 entries per statement on the
writer thread (O(n·m) allocation). Fix: edit in place when the write is deferred; only clone (or
serialize from the edited data and roll back on failure) when the file is actually written; use a
`VecDeque` for newest-first insertion.

### [MEDIA] Connection import/export errors are unlocalized and carry no error code
`crates/gogosql-persistence/src/workspace.rs:262-277`, `:317-331`

"Wrong passphrase, or the file is damaged.", "The file is encrypted: a passphrase is needed.",
"Not a connection export: …", "The file is not an encrypted GoGoSql export." are raw English
`GgsError::other` strings shown to the user, against the rule that errors carry a
`GGS-xxx-nnnn` code and a localization key. Fix: return `GgsError::detailed(ErrorDetail::new(<key>))`
with codes and add the keys to all five resource files.

### [BASSA] Parameter kind "Number" accepts `inf`/`NaN`/`infinity`
`crates/gogosql-sql/src/params.rs:47-55`

`t.parse::<f64>().is_ok()` accepts `inf`, `NaN`, `infinity`, which are then spliced raw into the
SQL and read by the engine as column names (error or wrong result). Fix: also require
`is_finite()` (or a numeric-literal regex) and test it.

### [BASSA] PIN hash compared non-constant-time; 4-digit PINs brute-forceable regardless
`crates/gogosql-persistence/src/workspace.rs:343-363`

`verify_salted_hash` uses `==` on hex strings, and with 100k PBKDF2 rounds a 4-digit PIN from a
copied settings file falls in seconds. Low impact (local lock), but worth a constant-time compare
(`subtle`) and documenting that the PIN is a convenience lock, not protection.

### [BASSA] Duplicated identifier `unquote` helpers with diverging rules
`references.rs:172`, `name_resolver.rs:212`, `ddl_reader.rs:34`, `query_reader.rs:53`,
`routine_header.rs:42`, `view_statement.rs:89`

Six implementations: some un-double inner quotes (`query_reader`), some don't, some check the
closing quote, one doesn't (the panic above). CLAUDE.md rule 5 (one place owns the rule):
move a single `unquote_identifier` into `lex.rs` and use it everywhere.

## Checked, no issue found
Localization: all five resource files have the same 2353 keys and identical `{n}` placeholders.
Secret stores (keyring, secret-tool via argument lists and stdin, DPAPI with `LocalFree`),
atomic JSON writes and set-aside of damaged files, AES-GCM export format, tokenizer/splitter
byte indexing, completion caret clamping, sqlcmd substitution, task panic catching, logging setup.

## Resolution

All 9 fixed: MCP guard classifies every listed `SET` bypass; history masking covers prefixed literals and connection strings in literals; `strip_check` and `unquote` are char-boundary safe with one shared helper (`lex::unquote_identifier`, seven copies removed); history cache is a `VecDeque` edited in place; import/export errors are coded (GGS-IMP-0001..4); non-finite numbers rejected; PIN compared in constant time and documented as a convenience lock.
