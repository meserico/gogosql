# Audit: MCP guard, SQL readers, core, abstractions (cycle 2)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 2: gogosql-sql (rest), gogosql-core events/notifications/errors, gogosql-abstractions

Files read in full: `crates/gogosql-sql/src/{mcp_guard.rs, mcp_guard/tests.rs (skimmed), ddl_reader.rs, query_reader.rs, name_resolver.rs, references.rs, classifier.rs, tokenizer.rs, completion.rs, sqlcmd.rs, query_writer.rs, dialect.rs}`, `crates/gogosql-core/src/{events.rs, notifications.rs, errors.rs}`, `crates/gogosql-abstractions/src/*`.
Cycle-1 fixes in this area checked: the MCP `SET` privilege rule, `strip_check` char boundaries, the shared `lex::unquote_identifier`. All look correct. The keyword lists that use binary search are sorted and have tests.

## Findings

**Summary**: 6 alta, 7 media, 5 bassa

### [ALTA] MCP guard panics on `(` alone or `ALTER OR`: an MCP client can crash the classifier
`crates/gogosql-sql/src/mcp_guard.rs:214-220` and `:576`, `:611`
- `run()` skips the leading `(`/`{` tokens and then reads `self.tokens[lead]` when `w(lead)` is empty. For the statement `(` (or `((`, `{`), `lead == tokens.len()`, so the index is out of bounds and the code panics.
- `object()` jumps `j += 2` past `OR`. For `ALTER OR` it returns `j = 3` with `words.len() == 2`, so `self.words[j..]` (lines 576 and 611) panics because the slice starts past the end.
- Scenario: an MCP client sends `query` with `(` or `ALTER OR`. `mcp_exec::classify`, called from `gogosql-ui/src/workspace/mcp_tools/ops.rs`, panics on remote input.
- Fix: use `self.tokens.get(lead).map_or("(", |t| t.text)` and `self.words.get(j..).unwrap_or(&[])`, or clamp `j` to `len` in `object()`. Add a fuzz-style test over truncated statements.

### [ALTA] MCP guard: a quoted function name skips every function rule (Files, Dynamic, ServerConfig, ExecuteFunctions)
`crates/gogosql-sql/src/mcp_guard.rs:384-385, 418`
- In `scan()`, every non-word token has `word == ""`, and the arm `"" => {}` comes before `_ if !ddl && self.punct(i + 1, "(") => self.function(...)`.
- So a call written with a quoted name is never classified: `"pg_read_file"('/etc/passwd')` on PostgreSQL, `` `load_file`('/etc/passwd') `` on MySQL, `"dblink_exec"(...)`, `pg_catalog."pg_read_file"(...)`, and any quoted user function.
- Scenario: in the Read-only MCP mode, `SELECT "pg_read_file"('/etc/passwd')` needs only `ReadData` and runs, bypassing the `Files` power. `SELECT "dblink_exec"('…','DROP TABLE t')` bypasses `Dynamic`, and dblink writes on another connection that the read-only transaction does not protect.
- Fix: when a `QuotedIdentifier` (or a word ending in `.` followed by one) is followed by `(`, build the name from the unquoted parts (`lex::identifier_body`) and send it through `function()`. Add tests for the quoted and backticked forms.

### [ALTA] MCP guard: functions inside CREATE TABLE … AS SELECT / CREATE MATERIALIZED VIEW are not checked
`crates/gogosql-sql/src/mcp_guard.rs:418, 569` (`Scan::Ddl`)
- `create()` returns `Scan::Ddl` for tables and views. `Scan::Ddl` turns off `function()` on the grounds that "function calls are not run". That holds for a view, but CTAS, `CREATE MATERIALIZED VIEW` (PostgreSQL fills it at once) and DuckDB `CREATE TABLE t AS SELECT * FROM read_csv(...)` do run the query.
- Scenario: with Create granted (the Read-write preset), `CREATE TABLE x AS SELECT pg_read_file('/etc/passwd')` or `… dblink_exec(...)` needs only `Create`. That bypasses `Files` and `Dynamic`, and the file's content is then readable.
- Fix: in `create()`, when the object is TABLE or MATERIALIZED VIEW and an `AS` is followed by SELECT/WITH/VALUES/`(`, scan from there with `Scan::Full`. Add tests.

### [ALTA] MCP guard: DuckDB reads files through a literal in FROM without the Files power
`crates/gogosql-sql/src/mcp_guard.rs:384-419, 874-879`
- DuckDB treats a string literal in a table position as a file scan: `SELECT * FROM '/etc/passwd'`, `FROM 'data.parquet'`, `FROM 's3://…'`.
- The guard asks for `Files` only for `read_csv(...)` and similar functions. A literal after FROM/JOIN is ignored (literal tokens have `word == ""`).
- Scenario: in Read-only mode on a DuckDB connection, `SELECT * FROM '/home/user/.ssh/id_rsa'` needs only `ReadData` and returns the file.
- Fix: on `McpEngine::DuckDb`, a `Literal` token right after `FROM`, `JOIN` or a `,` in a FROM list needs `P::Files`. Also cover `COPY … FROM 'x'` (already handled) and `DESCRIBE 'file'` / `SUMMARIZE 'file'`.

### [ALTA] MCP guard: a schema-qualified user function named like a built-in skips ExecuteFunctions and the Oracle autonomous-transaction check
`crates/gogosql-sql/src/mcp_guard.rs:453, 475-481`
- `function()` looks up `bare` (the last dotted part) in `BUILTINS` and returns without recording the call. So `app.upper(x)`, `hr.count(x)` or `util.replace(a,b,c)` count as built-ins, are not added to `req.functions`, and never trigger `ExecuteFunctions`.
- Scenario: on Oracle, `SELECT app.lower(name) FROM dual` calls a user function declared `PRAGMA AUTONOMOUS_TRANSACTION` that deletes and commits. The engine check that relies on `functions` (the autonomous-transaction lookup) never sees it, and the Read-only mode runs it.
- Fix: treat a name as a built-in only when it is unqualified or qualified by the engine's system schema (`pg_catalog`, `sys`, `SYS`, `main`). Otherwise record it as a user function.

### [ALTA] ddl_reader panics on short or malformed CREATE TABLE / CREATE INDEX statements
`crates/gogosql-sql/src/ddl_reader.rs:337-340, 444-447, 454-457`
- `read_create_table`: `if IF { i += 3 }` and then `&tokens[i..]`. `CREATE TABLE IF;` has `i = 5` with 3 tokens, so the slice panics.
- `read_create_index`: `name_at += 3` and then `&tokens[name_at..on]`. `CREATE INDEX IF ON t(a)` gives `[5..3]` and panics. `at += 2` after `USING` and then `&tokens[at..]`: `CREATE INDEX i ON t USING` panics.
- `read_table_constraints` was already changed to `tokens.get(i..)`, but these two functions were not.
- Scenario: the schema compare loads a DDL file that holds a half-written statement, and the app crashes.
- Fix: use `tokens.get(i..)?` / `tokens.get(name_at..on)` everywhere. Add a test that feeds every prefix of a sample script to `read()`.

### [MEDIA] Query builder reader changes the meaning of WHERE when EXISTS is combined with OR
`crates/gogosql-sql/src/query_reader.rs:600-614` with `query_writer.rs:284-294`
- `read_where` pulls every EXISTS term that is not preceded by OR into a semi-join. The writer always ANDs semi-joins after the filters.
- `WHERE EXISTS (SELECT … ) OR a = 1` becomes `WHERE a = 1 AND EXISTS (…)`. The first condition's `is_or` flag is dropped.
- `WHERE a = 1 OR b = 2 AND EXISTS (…)` becomes `(a = 1 OR b = 2) AND EXISTS (…)`.
- Scenario: the user opens an existing query in the visual builder, saves or runs it, and gets different rows with no "unsupported" notice.
- Fix: extract semi-joins only when every top-level connector is AND. Otherwise report the EXISTS term as unsupported. Add round-trip tests.

### [MEDIA] SQLCMD `:r` recursion is unbounded: a path that grows escapes cycle detection (stack overflow)
`crates/gogosql-sql/src/sqlcmd.rs:107-126`
- Cycles are detected by comparing raw `PathBuf`s. `..` is never normalized and symlinks are not resolved. If `a.sql` contains `:r sub/../a.sql`, each level yields a new, longer path (`base/sub/../sub/../a.sql` …), so the check never matches.
- There is no depth limit, so `expand_into` recurses until the stack overflows and the process aborts. The main script is also never pushed onto `stack`.
- Fix: canonicalize the path (`std::fs::canonicalize`, falling back to the lexical path) before the check, push the editor file itself, and cap the include depth (for example 32) with a new `SqlcmdError::IncludeTooDeep`.

### [MEDIA] SQLCMD `GO n` duplicates the batch text n times (up to 10 000) in memory
`crates/gogosql-sql/src/sqlcmd.rs:163-172`
- `GO 10000` after a 1 MB batch builds a 10 GB `String` before anything runs. The caller in `studio.rs:627-630` then splits that string again on the UI thread.
- This breaks rule 4 (stream, do not buffer).
- Fix: keep the repeat count beside each batch (`Vec<(String, usize)>`) and let the runner loop. Never materialize the copies.

### [MEDIA] SQLCMD errors are unlocalized English with no error code; `:r` reads files on the UI thread
`crates/gogosql-sql/src/sqlcmd.rs:40-60`; caller `crates/gogosql-ui/src/documents/sql_editor/studio.rs:627-634`
- `SqlcmdError`'s `Display` text ("Line 3: the variable $(X) is not defined.") goes straight to `state.add_message`. It has no `GGS-xxx-nnnn` code and no localization key, which breaks the error-code and localization conventions.
- The expansion, including `std::fs::read_to_string` for every `:r`, runs synchronously in the frame.
- Fix: give each variant a localization key and a code (map to `ErrorDetail`). Run the expansion as a background task, like the other script I/O.

### [MEDIA] Read-only connection check misses writing functions called through a quoted name
`crates/gogosql-sql/src/classifier.rs:166-176`
- `writes_anywhere` matches `WRITING_FUNCTIONS` only on `TokenKind::Word`. `SELECT "dblink_exec"('…', 'DELETE …')` or `` SELECT `release_lock`(…) `` is therefore treated as read-only safe.
- dblink and openquery run on another session that the read-only transaction does not cover.
- Fix: also check `QuotedIdentifier` tokens through `lex::identifier_body`. Ideally share one "called function name" helper with `mcp_guard` so the two guards cannot drift apart again (rule 5).

### [MEDIA] Error funnel: the caller's fallback key is never used for any I/O error
`crates/gogosql-core/src/errors.rs:30-56, 102-110`
- `FallbackExceptionTranslator` answers every `GgsError::Io`: its last branch is `Error_IoFailure`. So `translate()` never reaches the caller's `fallback_key`, which contradicts the module doc.
- Scenario: `transfer_history.rs:301` reports a bad import-definition file with `"ImportDefinition_OpenFailed"`. The user instead sees the generic "I/O failure" plus the English technical text "The file is not an import definition." (`abstractions/src/transfer.rs:403-415`). That technical text is itself unlocalized.
- Fix: in the fallback translator, return `None` for the generic case so the caller's key wins, and keep only the timeout, denied and out-of-memory branches. Give the fallback path a default code (it currently logs `GGS-0000`).

### [MEDIA] Notifications panel clones the whole history (up to 500 entries) every frame
`crates/gogosql-core/src/notifications.rs:93-95`; callers `gogosql-ui/src/tools/activity.rs:160`, `gogosql-ui/src/shell/toasts.rs:153`
- `history()` deep-clones every `NotificationEntry`, including its `ErrorDetail` and strings. `activity::notifications` calls it on every frame while the panel is shown.
- `toasts.rs` clones all 500 entries just to test `is_empty()`.
- This breaks rule 4 (no allocation per frame).
- Fix: add `is_empty()` and a borrowing `with_history(|entries| …)`, or cache the snapshot in the UI keyed on `version()`.

### [BASSA] MCP guard: dynamic SQL needs only the general powers, never the engine-specific ones
`crates/gogosql-sql/src/mcp_guard.rs:827-830`
- `dynamic()` adds `McpPowers::GENERAL` (bits 0-18). `EXEC('EXEC xp_cmdshell ''…''')` or `sp_executesql N'DROP DATABASE x'` therefore passes without `MsXpCmdshell` or `MsDropDatabase`, provided procedures are allowed. In Custom mode a user who granted every general power but left xp_cmdshell off is not protected.
- Fix: require `McpPowers::ALL` for dynamic SQL. Or, when the argument is a single plain literal, classify its unescaped content recursively and add that requirement.

### [BASSA] MCP guard: MySQL `TABLE t INTO OUTFILE` is not caught
`crates/gogosql-sql/src/mcp_guard.rs:434-440`
- `into()` reacts only when the lead word is `SELECT|WITH|FROM|VALUES|DECLARE|IF|WHILE`. MySQL 8.0.19+ accepts `TABLE t INTO OUTFILE '/tmp/x'`, which writes a file with only `ReadData`.
- Fix: add `"TABLE"` to the lead list. Add a test.

### [BASSA] SQLCMD `:!!` is listed as refused but never matched; other unknown directives go to the server
`crates/gogosql-sql/src/sqlcmd.rs:133-153`
- The guard requires `trimmed.as_bytes()[1].is_ascii_alphabetic()`, so `:!! cmd` skips the list and is sent to SQL Server as T-SQL. Any misspelled directive (`:setvra`) is passed through the same way.
- Fix: test `trimmed.starts_with(':')` followed by a letter or `!`, and refuse every directive that is not supported, not just a fixed list.

### [BASSA] `ConnectionDescriptor`, `SshOptions` and `ProxyOptions` derive `Debug` with passwords inside
`crates/gogosql-abstractions/src/connection.rs` (`ConnectionDescriptor.parameters`), `connection_options.rs:225, 273`
- No current log prints them (checked with grep), but a single `?descriptor` in a `tracing` call would write plaintext passwords and passphrases to the log.
- Fix: write a manual `Debug` that masks the `SECRET_PARAMETERS` keys and the `password`/`key_passphrase` fields.

### [BASSA] Small correctness and performance leftovers
- `crates/gogosql-sql/src/dialect.rs:164-176`: `write_routine_replace_in_place` matches only a single space. `CREATE  OR REPLACE FUNCTION` and `create or  alter` fall through to the bare `CREATE` branch and produce `CREATE OR REPLACE  OR REPLACE …`. Match the words through the tokenizer instead.
- `crates/gogosql-sql/src/completion.rs:233-249`: `statement_around` tokenizes the whole buffer on every completion request. With a multi-megabyte script that costs a full tokenization per keystroke. Tokenize only from the nearest earlier `;` candidate, or cache the result per buffer version.
- `crates/gogosql-sql/src/dialect.rs` `hex_upper`: allocates one `String` per byte (`format!("{b:02X}")`). Write into a pre-sized buffer for large blobs.
- `crates/gogosql-core/src/events.rs:3-6`: the doc says subscribers are "held weakly", but the bus holds each handler strongly until its `Subscription` is dropped. Fix the doc.

## Resolution

All 18 fixed. The MCP guard was restructured around one name reader (`callee.rs`): quoted and schema-qualified names, functions in CTAS/views/indexes, DuckDB file literals, bounds-checked indexing with a panic safety net, and a fuzz test. `ddl_reader` never panics. SQLCMD: unknown commands refused, include depth capped, coded errors, background expansion, and `GO n` repeats the batch in the runner (`ExecutionRequest::repeats`) instead of copying it. Coded fallback errors, notification snapshots, masked secrets in `Debug`.
