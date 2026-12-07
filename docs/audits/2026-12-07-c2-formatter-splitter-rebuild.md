# Audit: gogosql-sql formatter, splitter, SQLite rebuild (cycle 2)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 2: gogosql-sql, gogosql-core (tasks), gogosql-abstractions

## Findings

**Summary**: 1 alta, 1 media, 1 bassa

Cycle-1 fixes checked in this area: `strip_check`/`unquote` multibyte panics (now one `lex::unquote_identifier`, with tests), duplicated unquote helpers (merged), `normalize_number` huge exponents (bounded at 400, tested): all correct. Re-checked without new findings: splitter routine scan (linear, depth via `block_step`), dollar tags, DELIMITER directive, CancellationToken parent/child registration (no leak, no lost wake), task scheduler completion ordering, query_writer LIKE escaping and quoting, `replace_ci`/`starts_with_ci` boundaries, completion qualifier slicing, sqlcmd substitution.

### [ALTA] Formatter merges batch-separator and directive lines into SQL, changing what runs
`crates/gogosql-sql/src/formatter.rs:101-230` (used on the whole buffer by `crates/gogosql-ui/src/documents/sql_editor.rs:252`, and by object/trigger editors)

The formatter tokenizes the buffer and rebuilds all whitespace, but it knows nothing about lines that only mean something when they stand alone: the batch separator (`GO`, `splitter_options().batch_separator_word`), MySQL `DELIMITER x`, Oracle's `/` line after a PL/SQL block, and SQLCMD `:setvar`/`:r` lines. Each of these is an ordinary word/punctuation token and goes through `append_space`.

Failure: on SQL Server, `SELECT 1\nGO\nSELECT 2` formats to `SELECT\n    1 GO\nSELECT 2` (no `;` to reset the line): `GO` is now a column alias, the two batches become one, and a script that needed the separator (CREATE PROCEDURE followed by more statements) now creates a procedure containing the following statements. On MySQL, `DELIMITER $$` gets glued to the previous/next tokens, so the splitter no longer sees the directive and the routine is split at its inner semicolons. On Oracle, `END;\n/\nCREATE …` becomes `/ CREATE …`.

Fix: have the formatter split first with `splitter::split` (or tokenize with knowledge of `SplitterOptions`) and treat separator / directive lines as verbatim, line-owning tokens: format each statement on its own, then emit the separator line unchanged between them. Add tests for GO, DELIMITER, `/` and `:setvar`.

### [MEDIA] SQLite table rebuild "checks" foreign keys but commits anyway
`crates/gogosql-sql/src/ddl.rs:1516-1521`

`rebuild_table` emits `PRAGMA foreign_key_check(t);` right before `COMMIT;`, and the doc comment says the keys are "checked before commit". `foreign_key_check` never raises an error: it returns a result set of violating rows. Nothing in the workspace reads that result (`grep foreign_key_check` finds only this line), so the script proceeds to `COMMIT` and `PRAGMA foreign_keys = ON` even when the rebuilt table now violates references (e.g. a renamed/retyped key column, or rows copied into a table whose new FK no longer matches).

Failure: user changes a column type in the designer on a SQLite table with FKs; the rebuild leaves orphan rows; the check's rows are discarded and the change is committed silently with broken integrity.

Fix: make the check fail the transaction: e.g. replace it with a statement that errors when violations exist (`SELECT RAISE(ABORT, …)` is only valid in triggers, so use a guarded construct such as `CREATE TEMP TABLE …` + a CHECK, or have the executor treat a non-empty result of a statement marked "must be empty" as an error and roll back). Alternatively return the check as a distinct step that the DDL runner evaluates before sending COMMIT. Add a test that a violating rebuild does not commit.

### [BASSA] Batch-separator probe scans backwards at every byte
`crates/gogosql-sql/src/splitter.rs:155-158, 545-547, 563-573`

With a batch separator configured (SQL Server), `try_match_batch_separator` runs for every ordinary byte and calls `is_at_line_start` first, which walks back over whitespace to the previous newline. In a run of N spaces/tabs every byte costs O(N), i.e. O(N²) per indentation run (and for `DELIMITER` the same probe on every `d`/`D`). Harmless for normal indentation, quadratic for large whitespace blocks (pasted fixed-width data).

Fix: test `matches_ci_at(sql, index, separator)` before `is_at_line_start`, or keep a `line_start_only_whitespace` flag updated in the main loop instead of rescanning.

## Resolution

All 3 fixed: the formatter formats statement by statement through the splitter and writes `GO`, `DELIMITER`, Oracle `/` and SQLCMD lines back as typed; the SQLite rebuild raises `GGS-SQLITE-0001` with the violating rows and rolls back, and the connection's `foreign_keys` setting is restored when a script stops early (driver Memento hooks `script_started`/`script_finished`); separator detection is linear.
