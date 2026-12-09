# Audit: Data: administration, debugger, jobs, plans (cycle 33)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 0 alta, 3 media, 2 bassa

Area A3, crates/gogosql-data/src: admin.rs, debugger.rs, debugger/emulated/mod.rs,
debugger/emulated/parse.rs, debugger/jdwp.rs, debugger/oracle.rs, jobs.rs, plan.rs, monitor.rs,
prerequisites.rs. Read-only; no build run.

## Findings

### M1 (MEDIA) Oracle rename of a view or sequence emits `RENAME "OWNER"."V" TO …`, which Oracle refuses
- admin.rs:1455 `(Engine::Oracle, K::View | K::Sequence) => Some(format!("RENAME {old} TO {new_q}"))`
  with `old = q(d, node)`. The Oracle catalogue always qualifies nodes with the owner
  (providers/oracle/src/catalog.rs:148 `node.qualified_name = Some(qualify(dialect, &owner, &name))`).
- Oracle's `RENAME` takes no schema: `RENAME "HR"."V" TO "V2"` fails with ORA-01765 ("specifying
  owner's name of the table is not allowed"). Renaming any view or sequence from the explorer on
  Oracle therefore always fails.
- Fix: write the bare name (`d.quote_identifier(&node.name)`) for `RENAME`. Because `RENAME` only
  works on the connected user's own objects, the action should be offered only when the node's
  owner is the current schema; for another schema, return `None` (shown disabled with its reason).
  Add a test with a qualified Oracle node.

### M2 (MEDIA) Guarded Oracle trigger replace reads the trigger name from a comment, and can drop the wrong trigger
- admin.rs:985-1002 `oracle_trigger_target` takes the first whitespace word equal to `TRIGGER`
  (case ignored) anywhere in the text. That includes comments, which `with_create_prefix`
  (admin.rs:1160) and `split_oracle_trigger` keep at the head of `create`.
- admin.rs:1057 uses it for `v_new_owner`/`v_new_name` in `oracle_guarded_trigger`.
- Failure scenario: an edited trigger begins with `-- audit trigger for orders`, is renamed, and
  its body does not compile. The block's handler runs
  `DROP TRIGGER "<owner>"."FOR"` (admin.rs:1063). That either raises ORA-04080, which hides the
  compile error and leaves the broken new trigger in place, or drops an unrelated trigger named
  `FOR`. Without a rename, `v_error` is read for the wrong name, so the message has no compile
  detail.
- Quoted names that hold spaces or dots (`"MY TRG"`, `"A.B"`) are also split wrongly, by
  `split_whitespace` and `splitn('.')`.
- Fix (one owner of the rule): drop `oracle_trigger_target` and take owner and name from the
  header reader already used for `renamed`
  (`gogosql_sql::routine_header::try_read_stored_trigger_name`, which skips trivia and handles
  quoting). Use it for both `create` and `drop`. Add tests: a leading comment containing
  "trigger", and a quoted name with a space.

### M3 (MEDIA) MySQL emulated debugger replaces a local variable's name in column positions, so valid routines fail
- debugger/emulated/mod.rs:192-220 `Compiler::sql` replaces every bare word that matches a local
  variable or parameter. The only skips are a word after or before `.` and a word before `(`.
  Column lists, `UPDATE … SET col =` targets and `AS` aliases are replaced too.
- Failure scenario:
  `CREATE PROCEDURE p(IN qty INT) BEGIN UPDATE stock SET qty = qty WHERE id = 1; END`
  - On the server: the left `qty` is the column and the right one is the parameter.
  - Emulated: the statement becomes `UPDATE stock SET @ggs_1_qty = @ggs_1_qty …`, a syntax
    error, and the debug run fails at that line.
  - `INSERT INTO t (qty) VALUES (qty)` and `SELECT x AS qty` break the same way.
- Readiness reports such a routine as Ready (`compile` succeeds), so the user only finds out
  mid-run.
- Fix: skip the replacement where MySQL reads a column name, not a variable:
  - the word after `AS`;
  - words inside the parenthesised column list right after `INSERT [INTO] tbl` / `REPLACE`;
  - the target before `=` in an `UPDATE … SET` list (and in `ON DUPLICATE KEY UPDATE`).
  Put this in `Compiler::sql` as one rule, with tests for each case.

### B1 (BASSA) DuckDB dependencies ignore the schema
- admin.rs:2173-2177: both branches filter `duckdb_constraints()` only on `table_name` /
  `referenced_table`.
- With `main.orders` and `staging.orders`, the Dependencies view of one table lists the foreign
  keys of the other.
- Fix: add `schema_name = {schema or 'main'}` to both branches. The referenced side has no schema
  column in `duckdb_constraints()`, so filter it through `schema_name` of the referencing row, or
  join `duckdb_tables()`.

### B2 (BASSA) SQL Server Agent jobs: the schedule column misdescribes weekly and monthly schedules
- jobs.rs:555: the `CASE` maps every schedule with `freq_subday_type` not 4/8 to
  `'every <freq_interval> days'`, even when `freq_type` is 8 (weekly; `freq_interval` is a day
  bitmask) or 16/32 (monthly).
- A weekly Monday job made outside the app is listed as "every 2 days".
- Fix: branch on `freq_type` first (4 daily, 8 weekly, 16/32 monthly, 1 once, 64/128 at start or
  idle). For the forms the editor cannot write, show "custom".

## Checked, no problem
- admin.rs
  - `set_variable`: name restricted to `[A-Za-z0-9_.]`; values that are not bare words go
    through the engine literal (MySQL text goes through `mysql_text_literal`, safe with or
    without NO_BACKSLASH_ESCAPES).
  - `column_grants_query`, `sequence_query`, `table_statistics_query`, `table_counts_query`:
    every name is a literal or quoted identifier.
  - Every `NativeCommand`:
    - the password goes in the environment;
    - `display()` masks it;
    - `--` stops option parsing before names (mysqldump, pg_restore);
    - `pg_dbname` quoting is right;
    - `sqlite_shell_argument` quoting is right.
  - `Upsert` keeps column, key and value counts in line.
  - `commented_out` also handles a bare `\r`.
  - `file_name_part` strips path separators and leading dots.
  - `oracle_text_expression` chunks stay under the PL/SQL literal limit, on char boundaries, and
    the q-quote delimiter choice is safe.
  - `with_create_prefix` and `split_oracle_trigger` work as written.
  - Role memberships: the stored or folded account is a literal; the own-roles fallback is
    limited to the connected account.
- debugger.rs: the worker and target threads never block the UI. Stop when not paused
  interrupts both connections. Drop sends Stop. `settle` is bounded (5 s). The UI reads
  `snapshot()` only when `revision` changes. PG ids are checked as digits before any SQL.
- emulated/mod.rs
  - Kept rows/sets (`MAX_KEPT_ROWS`/`SETS`) and cursor size (`MAX_CURSOR_ROWS`) are bounded.
  - A truncated cursor is refused rather than ended early.
  - Stop token is checked between steps.
  - MySQL user variables are cleaned up after Stop.
  - T-SQL scope functions are substituted by token (string literals and comments untouched).
- emulated/parse.rs: the tokenizer cannot panic on multibyte input (Punct takes the char's
  length); the unterminated-quote and comment paths are bounded.
- jdwp.rs: lengths and counts from the wire are bounded by the remaining bytes. Id sizes are
  limited to 1..=8. The event queue is capped. Packet reads grow with the bytes received.
- oracle.rs: the listener binds one address, peers are checked, attach times out, replies time
  out, the interrupt shuts the socket, and Drop detaches with VM_DISPOSE.
- jobs.rs: every name and body is a literal. The `$gogosql_job$` quote is guarded. pg_cron name
  clash is guarded. The Agent transaction restores XACT_ABORT. pgAgent jobs are addressed by
  jobid.
- plan.rs: cleanup statements run with a fresh token and bounded timeout after a failure; the
  plan tree has a cycle guard.
- monitor.rs: negative rates are clamped; MySQL's own thread is subtracted.
- prerequisites.rs: checks avoid functions the login cannot execute.
- Localization: every key referenced in these files is present in all five resource files
  (checked by script).

## Files read
admin.rs (whole file except the test module), debugger.rs, debugger/emulated/mod.rs,
debugger/emulated/parse.rs, debugger/jdwp.rs, debugger/oracle.rs, jobs.rs, plan.rs, monitor.rs,
prerequisites.rs. Test modules were skipped; all non-test code was read.

## Files left
None.

## Resolution

Fixed with tests: Oracle view and sequence renames name the object without its owner and check the owner is the connected user; the guarded Oracle trigger replace reads the name through the shared trigger-header reader; the MySQL emulated debugger leaves column positions (AS aliases, INSERT column lists, UPDATE SET targets) alone; DuckDB dependencies are filtered by schema; SQL Server Agent schedules are described by their frequency type.
