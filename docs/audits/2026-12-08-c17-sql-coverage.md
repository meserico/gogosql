# Audit: SQL: guard, classifier, readers, formatter, coverage pass (cycle 17)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 17 (coverage pass): gogosql-sql lexer, guard, classifier and the rest

## Summary: 1 alta, 4 media, 3 bassa

### [ALTA] Manual-commit mode is bypassed by statements whose kind is read from the leading word only
`crates/gogosql-sql/src/classifier.rs:37-60, 161-194` with `crates/gogosql-data/src/session.rs:1462-1478` (`needs_transaction`) and `:1446-1456` (`begin_if_manual`)

`begin_if_manual` opens the user's transaction only when `needs_transaction` says so, and that
reads `StatementInfo::kind` from `classifier::classify`, which looks only at the leading word
(plus a top-level `INTO` / data-modifying CTE scan for queries). Everything else is missed:

- T-SQL batches need no separator: `DECLARE @n int = 5\nUPDATE t SET x = @n` leads with
  `DECLARE` -> `Other` -> no BEGIN; `PRINT 'x'\nDELETE FROM t` likewise; `SELECT 1\nDELETE FROM t`
  is `Query`.
- `EXPLAIN ANALYZE DELETE FROM t` (PostgreSQL, which runs the DELETE) is `Query`.
- `skip_leading_trivia` knows only `--` and `/* */`: on MySQL `# note\nDELETE FROM t` has an empty
  leading keyword -> `Other` -> no BEGIN.
- a statement opening with `(` (`(SELECT …) ` aside) or `{`.

Scenario: the user switches to manual commit to review changes, runs a T-SQL batch
`DECLARE @cutoff date = '2020-01-01'; DELETE FROM orders WHERE d < @cutoff` (one GO batch). No
transaction is opened, the DELETE autocommits, and Rollback does nothing: data loss in the mode
whose whole point is to prevent it. `track_transaction` also misses the pending state for the same
reason.

Fix: decide "may change something" in one place, the shared MCP guard reading
(`mcp_guard::classify(text, engine, options).writes()` / `!is_read()`), which already reads every
statement of a batch, comments of every dialect and EXPLAIN ANALYZE; use it in
`needs_transaction` (and for the implicit-transaction pending state) instead of the leading-word
kind. At least make `classify` lex with the dialect's tokenizer (so `#` comments are skipped) and
read the whole batch on T-SQL. Add session tests for the three shapes above.

### [MEDIA] DuckDB `COPY FROM DATABASE a TO b` is classified as an export, not as a write
`crates/gogosql-sql/src/mcp_guard.rs:1804-1830` (`copy`)

On DuckDB any COPY containing the word `TO` needs only `DuckCopyTo, Files, ReadData`. `COPY FROM
DATABASE src TO dst` copies every table, view, sequence and its rows of `src` into the attached
database `dst` (which may be the connection's own database): it creates objects and inserts
rows, and touches no file. An MCP client granted "read + copy to files" can create and fill tables
without `Create`/`Insert`; with `dst` = the current database it can overwrite nothing but adds
objects the user never allowed, and `Requirement::writes()` depends on whether DuckCopyTo counts
as a write power.

Fix: in `copy`, when the words after COPY are `FROM DATABASE`, need `Create, Insert` (and
`ReadData`), not `DuckCopyTo/Files`. Add a test.

### [MEDIA] Query builder reader turns `ORDER BY <aggregate alias>` into a sort on a column of the FROM table
`crates/gogosql-sql/src/query_reader.rs:1006-1021` (`read_order`)

A one-word ORDER BY item is first matched to a projection's output alias, but the match is
dropped when that projection is aggregated (`.filter(|p| p.aggregate == None)`), and the code then
falls back to `column_ref(body, default_alias)`, which reads the alias as a bare column of the
first source. `SELECT dept, COUNT(*) AS cnt FROM emp GROUP BY dept ORDER BY cnt DESC` loads as a
sort on `emp.cnt`; the writer emits `ORDER BY "emp"."cnt" DESC`: an error, or, when `emp` has a
column `cnt`, a query that silently sorts by something else. Nothing is reported as unsupported.

Fix: when the word names an output alias of any projection (aggregated or not), never fall back
to `column_ref`; report the item as unsupported when it cannot be held. Add a reader test.

### [MEDIA] `FETCH FIRST n PERCENT` / `WITH TIES` read as a plain row count
`crates/gogosql-sql/src/query_reader.rs:408-417`

The TOP path refuses `TOP n PERCENT` and `WITH TIES` (lines 351-361), but the LIMIT/FETCH clause
takes the first number in its body whatever follows: Oracle/PostgreSQL/SQL Server
`FETCH FIRST 10 PERCENT ROWS ONLY` becomes a 10-row limit, and `FETCH FIRST 5 ROWS WITH TIES`
loses its ties, with nothing in `unsupported`. Opening such a query in the builder and running it
returns different rows. Fix: accept only `FETCH {FIRST|NEXT} n {ROW|ROWS} ONLY` and `LIMIT n`
exactly; anything else goes to `skip`. Share the shape check with the TOP branch.

### [BASSA] Keyword case rewrites identifiers that happen to be keywords
`crates/gogosql-sql/src/formatter.rs:256-285`

`is_keyword` is a plain word-list lookup, so a table or alias named like a non-reserved keyword
(MySQL list: `TEXT`, `ENGINE`, `ENUM`, `COMMIT`, `SIGNED`, `DELIMITER`…) is upper- or
lower-cased. On MySQL/Linux (and SQL Server with a case-sensitive collation) table names and
table aliases are case-sensitive, so `SELECT * FROM Text` formats to `SELECT * FROM TEXT`, a
different (or missing) table; the module doc promises that only keywords are rewritten "and the
case of anything that is not a keyword" is kept. Fix: do not re-case a word in a name position
(after FROM/JOIN/INTO/UPDATE/TABLE, before `.`/after `.`), or only re-case when the dialect's
`identifier_rules()` fold case.

### [BASSA] `format_literal` pastes a `Value::Decimal` into SQL unchecked
`crates/gogosql-sql/src/dialect.rs:332`

`Value::Decimal(d) => d.clone()` trusts the text. The grid builds a Decimal from user input when
`trimmed.parse::<f64>()` succeeds (`crates/gogosql-ui/src/results/grid.rs:2198-2203`), which also
accepts `inf`, `NaN`, `infinity`, `1e999`. Typing `nan` in a numeric cell writes
`UPDATE t SET price = nan …`: an error, or, if the table has a column called `nan`/`infinity`, a
silent copy of that column. Fix: in `format_literal`, write a Decimal through `normalize_number`
(or an equivalent digits-only check) and fall back to a quoted literal; make the grid accept only
finite decimal syntax.

### [MEDIA] DDL file reader gives every `character varying` / `character(n)` column an empty type
`crates/gogosql-sql/src/ddl_reader.rs:228-266` (`COLUMN_STOPWORDS`, `read_column`)

`CHARACTER` is a column stopword (for MySQL's `CHARACTER SET`), and the type is read "to the first
column keyword at depth 0" starting right after the name. For `name character varying(100) NOT
NULL` (the form `pg_dump` writes for every varchar) or `code CHARACTER(3)` the very first type
token is the stopword, so `type_name` is `""`. Comparing a PostgreSQL schema file with a live
database then reports a type change on every such column, and a sync script built from the file
side would alter them to an empty type. No test covers it.

Fix: treat `CHARACTER` as a stopword only when followed by `SET` (as `read_column`'s own MySQL
case needs), i.e. check `t.is("CHARACTER") && next.is("SET")`; add tests for `character
varying(100)`, `character(3)` and `VARCHAR(10) CHARACTER SET utf8mb4`.

### [BASSA] `UNIQUE NULLS NOT DISTINCT (cols)` gets the index name `DISTINCT`
`crates/gogosql-sql/src/ddl_reader.rs:441-458`

The MySQL inline-name rule takes the token before `(` as the index name whenever it is not KEY or
INDEX. PostgreSQL 15's `UNIQUE NULLS NOT DISTINCT (a)` therefore names the constraint `DISTINCT`,
and the compare shows a rename that is not there. Fix: take an inline name only for the shapes
`UNIQUE [KEY|INDEX] name (` / `KEY|INDEX name (` (name directly after the keyword), not any
token before the bracket.

## Coverage

Read in full with the Read tool (non-test code):
- `mcp_guard.rs` 1-2389 (keyword tables read, not skimmed); `mcp_guard/tests.rs` (1700 lines) only
  grepped for COPY cases, **not read**.
- `classifier.rs` 1-493 (tests included).
- `splitter.rs` 1-539 (tests 539-801 **not read**).
- `lexer.rs` 1-609 (tests included).
- `tokenizer.rs` 1-484 (tests included).
- `formatter.rs` 1-389 (tests 390-544 **not read**).
- `completion.rs` 1-319 (tests 320-407 **not read**).
- `dialect.rs` 1-675 (tests 676-975 **not read**).
- `query_writer.rs` 1-610 (tests 610-1039 **not read**).
- `query_reader.rs` 1-1117 (rest of `is_reserved` and tests 1118-1350 **not read**).
- `ddl_reader.rs` 1-929 (tests 930-1088 **not read**).

**Not read at all: `ddl.rs` (2878 lines).** Stopped at this file boundary for context. A
follow-up must read `ddl.rs` in full (note: `ddl.rs:1813-1879` passes statements through
`lexer::terminate`, worth checking with Oracle's empty terminator, which trims a PL/SQL `END;`).

Checked and found correct: the cycle 9-16 fixes in the lexer (lone CR, executable comments,
readings, non-ASCII tags), the guard's T-SQL lead detection, references/grant claiming,
`significant_for_checks`, `normalize_number` bounds, the completion cache key (options hashed).

## Resolution

All 8 fixed: the manual-commit transaction opens from a whole-statement read (classifier::may_change, the same as the read-only check), failing safe, with live tests on PostgreSQL and SQL Server; the first word is found with the dialect tokenizer; DuckDB COPY FROM DATABASE needs create and insert; aggregate aliases and FETCH PERCENT or WITH TIES reported as not loaded; character varying read with its type; the formatter keeps table-name case; non-decimal values never written bare, and the grid refuses nan and inf; UNIQUE NULLS NOT DISTINCT keeps its name.
