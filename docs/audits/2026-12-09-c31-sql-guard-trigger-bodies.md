# Audit: SQL: MCP guard, trigger headers and compound bodies (cycle 31)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 31, A2 (rest of crates/gogosql-sql): uncommitted mcp_guard.rs change

## Summary: 0 alta, 2 media, 0 bassa

### MEDIA 1: trigger event words reset the statement and drop `run_from`, so the first body statement is read in the wrong context
- mcp_guard.rs:555-562 (run loop), 567-601 (`starts_statement`), 1514-1523 (`routine`).
- `routine()` sets `ctx.run_from = Some(k)` while the CREATE context is active. The At path no longer sets `ctx.body`, so the header words between the object keyword and `k` go through `starts_statement`. The trigger event words `INSERT` / `UPDATE` / `DELETE` (`AFTER INSERT ON t`, PG `RULE … ON INSERT TO t`) are in `NESTED_LEADS`, so they start a new statement: `lead(INSERT)` returns a fresh `Ctx` with `run_from == None`. When the loop reaches `k`, the body's first word is read as a token of a phantom INSERT statement rather than led.
- Failure cases (MySQL / SQLite; T-SQL is mostly covered by `sql_server_lead`):
  - `CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW REPLACE INTO u VALUES (1)`: REPLACE is not a nested lead, so `lead("REPLACE")` (line 716, Insert+Delete) never runs. **Delete is not required.** The same happens on SQLite with `… ON t BEGIN REPLACE INTO u …; END`.
  - MySQL `… FOR EACH ROW SELECT a INTO OUTFILE '/tmp/x' FROM t`: `into()` (line 1012) returns early because the lead is "INSERT" and the rules are not T-SQL. **Files is not required.**
  - Side effect: every such trigger also asks for a spurious `Insert` / `Update` / `Delete` from its event word.
- Only the first body statement is affected: after a `;`, `starts_statement` leads again.
- Fix: one place owns the trigger header. In `routine()`, on `RunBody::At(k)`, call `self.claim(j + 1..k, true, false)` so header words cannot lead. Do the same for the Absent case of the PG trigger (`EXECUTE`), which is already claimed. Add tests for the REPLACE and OUTFILE cases above and assert `!Insert` for `AFTER INSERT` headers.

### MEDIA 2: every MySQL trigger or event with a `BEGIN … END` body now needs every power
- mcp_guard.rs:1537-1545 (`plain` returns `Opaque` for `BEGIN` or `label:`) and 1524-1527 (Opaque leads to `block()`, which calls `dynamic()` and sets `McpPowers::ALL`).
- The removed test (tests.rs:346, `CREATE TRIGGER tr AFTER INSERT ON t FOR EACH ROW BEGIN DELETE FROM u; END`) shows the regression. The normal MySQL trigger form now requires all powers, engine-specific ones included, and sets `dynamic`/`procedure`. An MCP client granted Create plus Delete can no longer create any compound trigger or event.
- `body_end` / `compound_body_start` already find the matching END for MySQL compound bodies, so the body can be read for certain.
- Fix: treat a MySQL compound body like the SQLite one. Use `At(begin + 1)` with statements up to the matching END, and keep fail-closed for flow-control words, which `lead` already refuses as unrecognised (IF, WHILE, CASE, LOOP and REPEAT under MySQL hit the `other =>` arm). Keep `Opaque` only for `rules.any` and Oracle PL/SQL.

## Checked, no problem (the diff)
- T-SQL trigger bodies with GO: the splitter cuts batches before the guard. `AS` is found at top level, and `EXECUTE AS` is skipped (`wb(k,1) != "EXECUTE"`). `AS` followed by nothing or punctuation is Opaque. The nested BEGIN/END of a T-SQL body is read by the batch rules through `sql_server_lead`.
- A MySQL trigger followed by `;` and another statement: the At path leaves `block` false, so `starts_statement` leads after the top-level `;` (line 573). The Opaque path sets `block`, but it grants ALL powers anyway, so nothing is hidden.
- PG RULE: `DO ALSO ( … ; … )` makes `w(k)` empty, which is Opaque. `DO INSTEAD NOTHING` is Absent. `ALTER RULE`/`ALTER TRIGGER … RENAME` without DO or EXECUTE is Absent, which is correct for ALTER.
- PG trigger/event trigger: `EXECUTE FUNCTION f` records ExecuteFunctions and the callee, and EXECUTE is claimed.
- SQL Server `ALTER EVENT SESSION`: `routine_kind("EVENT", tsql)` is None, so the new `"EVENT"` arm runs, ordered after the routine arm.
- Oracle: CREATE TRIGGER is Opaque (fail closed). ALTER is Absent (`COMPILE`, `ENABLE`).
- DuckDB PIVOT/UNPIVOT as a lead and in the file-scan list: consistent with `from_list`.

## Files read
- mcp_guard.rs: the uncommitted diff, plus `run`, `starts_statement`, `lead` (head and tail), `into`, `create`, `body`/`body_end` (head), `block`, `Rules`.

## Files left (not read this cycle)
lexer.rs, tokenizer.rs, lex.rs, splitter.rs, settings.rs, functions.rs, callee.rs, pragma.rs, ddl.rs, ddl_reader.rs, dialect.rs, query_reader.rs, query_writer.rs, name_resolver.rs, references.rs, sqlcmd.rs, formatter.rs, directives.rs, params.rs, completion.rs, view_statement.rs, routine_header.rs, header.rs, package_sync.rs, identifiers.rs, lib.rs.

## Resolution

Fixed: trigger and rule headers are claimed so their event words cannot start a statement; MySQL and SQLite BEGIN ... END bodies are read statement by statement up to their END, flow control still refused. The other gogosql-sql files carry over to cycle 32.
