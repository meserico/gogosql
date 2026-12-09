# Audit: SQL: MCP guard, server-run bodies (cycle 30)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 1 alta, 0 media, 1 bassa

Area A2, cycle 30: crates/gogosql-sql/src. I only got through part of the area (see "Files left").

### [ALTA] Bodies of MySQL events and of triggers run with no call, but the guard counts them as "stored, not run"

Where: crates/gogosql-sql/src/mcp_guard.rs:1426-1429 (`create`: `"TRIGGER"` and, when not T-SQL, `"EVENT"` / `"RULE"` go to `self.body(j, ctx)`), and 1673-1676 (`alter` does the same for TRIGGER and EVENT). The only power added is `P::Create` (or `P::Alter`). The test `creating_routines_does_not_run_them` (mcp_guard/tests.rs:349-353) states this as intended for triggers.

Failure scenario (the Read-write preset, mcp_permissions.rs:43-57, grants Create but not MyDropDatabase, Security, MySetGlobal or the procedure option):
- MySQL, the event scheduler is on by default in 8.x:
  `CREATE EVENT e ON SCHEDULE AT CURRENT_TIMESTAMP DO DROP DATABASE prod`
  The guard asks only for Create, so it is accepted. The server runs the body about a second later as the definer. It works the same with `DO GRANT ALL ON *.* TO x`, `DO SET GLOBAL …`, `DO CALL p()` or `DO BEGIN … PREPARE … END`. That gets around every engine-specific power and the "Allow executing write procedures" option, with no call statement at all.
- SQL Server: `CREATE TRIGGER tr ON t AFTER INSERT AS EXEC xp_cmdshell '…'`, then `INSERT INTO t …`. That needs Create and Insert only, yet it runs a procedure and MsXpCmdshell. A DDL trigger such as `CREATE TRIGGER d ON DATABASE FOR CREATE_TABLE AS DROP …` needs Create only.
- MySQL, SQLite and PostgreSQL triggers (with `CREATE RULE … DO ALSO …` on PostgreSQL) work the same way: Create plus one ordinary DML statement runs whatever the body holds.

Suggested fix (restructure): split routine objects into two groups.
1. Objects run only by an explicit call (PROCEDURE, FUNCTION, PACKAGE, TYPE, MACRO). These keep today's "stored" rule, because the call itself is gated.
2. Objects the server runs by itself (TRIGGER, EVENT, RULE). For these, the body counts as run now. Either classify the body's statements with the same `Statement` scan and add up their requirement, or, when the body cannot be read for certain (a compound block, dynamic SQL), treat it as `block()`: procedure plus dynamic, which means every power and the procedure option.

Keep one table owning this split, used by both `create` and `alter`. Update `creating_routines_does_not_run_them` and docs/features/mcp*.md ("Stored procedures, anonymous blocks and dynamic SQL").

### [BASSA] DuckDB `PIVOT` / `UNPIVOT` statements are refused as unrecognised in every mode

Where: mcp_guard.rs:850-854 (the `other =>` arm). `lead()` has no rule for `PIVOT` or `UNPIVOT`, which DuckDB accepts as leading statements (`PIVOT cities ON year USING sum(population)`). They are pure reads, but the guard refuses them even in Administrator mode, because `check()` exempts unrecognised words only for ODBC. Since `requirement_may_change` sees an unrecognised word, the read-only check (classifier.rs:71-74) and `may_change` also treat them as writes.

Fix: add `"PIVOT" | "UNPIVOT" if self.on(McpEngine::DuckDb)` next to the `SELECT` rule (ReadData, with `from_list` set so that a file literal still needs Files). Add a test.

## Checked, no problem
- classifier.rs: `is_read_only_safe` and `may_change` both go through `mcp_guard::classify`. `lifts_read_only` misses `READ/**/WRITE`, but the guard catches it anyway, because `has_word(i, "WRITE")` works on lexed tokens and sets `outside_read_only`. `classify_by_top_level` is only the UI label, not a guard.
- mcp_guard.rs:
  - panics are caught (`catch_unwind`), and every lexical reading is classified;
  - unterminated input fails closed;
  - `starts_statement` / `lock_clause` / `upsert_update` / `references` claim words by the clause's full shape;
  - `exec_name` decides whether a T-SQL name is a system procedure (bare, `sys`, `master..`, `master.dbo/sys`), and `sp_executesql` counts as dynamic SQL;
  - `copy` handles PG `PROGRAM`/`STDIN`, DuckDB `FROM DATABASE`/`TO`, and other engines;
  - `drop` handles database and user powers per engine, including Oracle `CASCADE`;
  - `set` goes through `settings::set_effects`;
  - `BUILTINS`, `ORACLE_KEYWORDS` and `FROM_LIST_ENDS` are sorted where they are binary-searched; I spot-checked the order and found it correct.
- Nothing in these two files breaks a project rule: no colours, no product names, no wording about earlier implementations, and the GoF pattern is named (Chain of Responsibility).

## Files read
- crates/gogosql-sql/src/classifier.rs (full)
- crates/gogosql-sql/src/mcp_guard.rs (full; mcp_guard/tests.rs searched only for the trigger, routine-body and EVENT cases)

## Files left (not read)
lexer.rs, tokenizer.rs, lex.rs, splitter.rs, settings.rs, functions.rs, callee.rs, pragma.rs, ddl.rs, ddl_reader.rs, dialect.rs, query_reader.rs, query_writer.rs, name_resolver.rs, references.rs, sqlcmd.rs, formatter.rs, directives.rs, params.rs, completion.rs, view_statement.rs, routine_header.rs, header.rs, package_sync.rs, identifiers.rs, test_support.rs, lib.rs, mcp_guard/tests.rs (in full).

## Resolution

Fixed: one routine_kind table splits stored-until-called routines from server-run bodies (trigger, event, rule), whose bodies are classified as run now, or as an anonymous block when they cannot be read for certain; ALTER EVENT SESSION has no body; DuckDB PIVOT/UNPIVOT are reads. Tests per engine and docs/features/mcp-server.md updated.
