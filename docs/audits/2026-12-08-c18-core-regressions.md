# Audit: Regressions from cycles 15 to 17 in data, SQL and persistence (cycle 18)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 18: regression audit of cycles 15-17 in gogosql-data, gogosql-sql, gogosql-persistence, gogosql-abstractions

## Summary: 0 alta, 2 media, 5 bassa

Covered: every non-test file in `git diff --stat e945fe3~1 HEAD` for the four crates (session.rs, admin.rs, jobs.rs, provider.rs, driver.rs, connection.rs, execution.rs, transfer.rs, connections.rs, secrets.rs, json.rs, settings.rs, workspace.rs, history.rs, query_history.rs, window.rs, classifier.rs, ddl_reader.rs, dialect.rs, formatter.rs, mcp_guard.rs, query_reader.rs, splitter.rs, view_statement.rs). testing.rs and the test modules were only skimmed.

Checked and found sound: Gate drop refresh (no lock inversion: `dialect()` and `server_info()` return clones, so the dialect write under the connection mutex has no reverse order); no double refresh (`follow_dialect` clears the server report after reading, so the following Gate drop is a no-op); keep-alive reopen taking the lifetime token before spawning; `needs_own_transaction` refusal for Agent jobs; XACT_ABORT restore in `agent_transaction`; `FallbackSecretStore` fail-closed delete; `write_atomic_with` restricted temp mode and parent sync; `mask_secrets` linear scan; splitter delimiter tracking; `commented_out`; `Upsert` builder; `is_decimal_syntax`; view `OR REPLACE` token reading; query_reader `row_count`/aggregate alias.

### [MEDIA] Load-time migration silently destroys a connection-string password when it cannot be kept
`crates/gogosql-persistence/src/connections.rs:70-85` (load) with `:94` and `:117-142` (save)

`load()` rewrites every entry whose `ConnectionString` still holds `Pwd=`/`Password=` by calling `save(&descriptor)`. `save` strips the pair from the text in every case, but stores it only when `keep` (`remember_passwords && secrets.is_available()`) is true and `secrets.set` succeeds. Otherwise it deletes the key, and the file is still written without the password.
Scenario: a user on Linux with no keyring daemon, or with "Remember passwords" off, or with a locked keychain that refuses `set`, upgrades. On the first start, every ODBC password that was working from the file is gone for good. The user took no action, and the only record is a `tracing::warn`. Unlike the explicit save in the connection editor, the user never asked for this.
Fix: migrate only when the secret store accepted every pair. Add a `save_with` mode for migration that writes the file only if every `keep_secret` succeeded and `keep` is true. Otherwise leave the entry as it is and retry on the next load.

### [MEDIA] `classify` now tokenizes the whole statement to read its first word (performance regression)
`crates/gogosql-sql/src/classifier.rs:174-191` (`read_leading_keyword`)

The old `skip_leading_trivia` read only the leading prefix. The new code calls `tokenize(text, options)`, which builds a `Vec<Token>` of the entire statement, then takes the first significant token. `splitter::add_statement` calls `classify` for every statement it splits (splitter.rs:255). A multi-megabyte `INSERT … VALUES …` is therefore tokenized a second time with a full allocation just to read `INSERT`. This goes against CLAUDE.md rule 4, and session.rs already has a prefix-growing `leading_words` written to avoid exactly this cost. `leading_keyword` (no options) pays the same cost.
Fix: tokenize a growing prefix, as `leading_words` does in session.rs (256 bytes, doubling until a significant word is found and not cut by the prefix end), or stop the tokenizer at the first significant token.

### [BASSA] Formatter keeps lowercase keywords after FROM/JOIN/INTO/UPDATE/TABLE
`crates/gogosql-sql/src/formatter.rs:48, 227-268`

Every word after one of `NAME_INTRODUCERS` is now treated as a name, keywords included. So `drop table if exists t` formats as `DROP TABLE if EXISTS t`. The same happens to `create table if not exists`, `alter table only`, `select … from only t`, `select … into temp t`, `select … into outfile`, `join lateral` and `fetch next from c`. These are wrong-cased keywords in formatted output.
Fix: keep a short list of words that may follow an introducer as keywords (`IF`, `ONLY`, `LATERAL`, `TEMP`, `TEMPORARY`, `UNLOGGED`, `OUTFILE`, `DUMPFILE`, `NEXT`), or treat the word as a name only when the token after it is not itself a keyword continuation. Add a test.

### [BASSA] `sp_rename` in the ALTER template uses a non-Unicode literal
`crates/gogosql-data/src/admin.rs:1241-1248, 1327-1330`

The fix moved the name into `standard_literal`, which writes `'…'`. On SQL Server a varchar literal goes through the database code page, so a table or column named in Cyrillic, CJK and similar scripts turns into `?`. Once uncommented, the template renames the wrong object or fails. The name is also built by bare `schema.table.column` concatenation, so a name containing `.` or `]` is ambiguous to `sp_rename`.
Fix: use `gogosql_sql::dialect::unicode_literal(d, …)` and build the object name from `d.quote_identifier` parts (`[schema].[table].[col]`).

### [BASSA] `SettingsStore` sequence counter is dead state
`crates/gogosql-persistence/src/settings.rs:33, 51, 67, 85-87`

`save_gate` became `Mutex<u64>` and is incremented on every load and save, but the value is never read anywhere. The doc comment ("counting the changes") describes a feature that does not exist.
Fix: go back to `Mutex<()>`, or expose the counter if a caller needs it.

### [BASSA] Load-time migration can overwrite a concurrent save (lost update)
`crates/gogosql-persistence/src/connections.rs:66-85`

`load()` reads the file under the gate, releases it, and later calls `save(&descriptor)` with the descriptor it read earlier. A save of the same connection from another thread in between (for example the connection editor saving while the explorer reloads) is overwritten by the stale copy.
Fix: migrate under one gate hold. Rewrite the file once inside `load` with all migrated entries, re-reading it under the gate.

### [BASSA] Gate drop runs catalogue SQL with no cancellation and no bound
`crates/gogosql-data/src/session.rs:64-70` (`Gate::drop` → `refresh_dialect` → `dialect_for_connection`)

When the server reported a variable change, every gate release re-reads the dialect with plain queries that no token covers. This includes releases on error and cancel paths, and the keep-alive and metadata readers. If the connection hangs right after a cancelled batch, the drop blocks while holding the connection mutex, and the user's Cancel cannot stop it. Only MySQL reports changes, so exposure is limited.
Fix: in `follow_dialect` skip the re-read when the connection is not alive. Run `dialect_for_connection` with the driver's command timeout, or mark the dialect stale and re-read it at the next `enter` under that command's cancel token.

## Not covered
Nothing left in the listed files. `crates/gogosql-data/src/session/tests.rs` and `testing.rs` (test-only) were not reviewed in depth.

## Resolution

All 7 fixed: connection-string passwords leave the file only once the keychain holds them, under the store's write lock; the leading keyword is read lazily from a streaming tokenizer; the formatter keeps keyword case for IF, ONLY, TEMP and the like; sp_rename lines use N'' literals and quoted names; an unused settings counter removed; the dialect re-read is bounded by a timeout and the session's cancel, and a failed read is retried at the next use.
