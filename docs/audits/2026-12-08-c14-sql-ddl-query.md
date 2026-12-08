# Audit: SQL: DDL generation, query reader and writer, dialects (cycle 14)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 14: gogosql-sql DDL, readers, writer, dialect, formatter and helpers

Area: `crates/gogosql-sql/src/` ddl.rs (2781 lines), ddl_reader.rs (1009), query_reader.rs (1213),
query_writer.rs (1029), dialect.rs (938), formatter.rs (544), completion.rs (383), references.rs (550),
view_statement.rs (337), routine_header.rs (161), directives.rs (436), sqlcmd.rs (568).

Read in full with the Read tool: ddl.rs 1-500, 500-1100, 1100-1700, 1699-2198, 2198-2781;
ddl_reader.rs 1-520, 520-1009; query_reader.rs 1-450, 450-900, 900-1213; query_writer.rs 1-520,
520-1029; dialect.rs 1-480, 480-938; formatter.rs 1-544; completion.rs 1-383; references.rs 1-550;
view_statement.rs 1-337; routine_header.rs 1-161; directives.rs 1-436; sqlcmd.rs 1-568. Nothing
was left unread. I also checked the callers where a finding depends on them (object_editor.rs view
and routine save, the SQL Server catalogue's `OBJECT_DEFINITION`, the SQLite catalogue's dependents,
the MySQL routine replace, schema_compare.rs's use of `ddl_reader::read`).

Identifier quoting (`Dialect::quote_identifier` doubles the closing quote), literal escaping
(`escape_literal`, `pattern`, `in_list`), and the SQLite guard's `'` escaping are correct. Earlier
fixes in this area (formatter separator lines, the rebuild FK guard, view rename without parts,
the HAVING star aggregate, the EXISTS/OR reader, the SQLCMD bounds and codes, the ddl_reader panics)
are in place and covered by tests.

## Summary: 0 alta, 7 media, 4 bassa

### [MEDIA] View statements opening with a comment or carrying view options cannot be saved (SQL Server)
`crates/gogosql-sql/src/view_statement.rs:22-58` (`try_parse`)

`try_parse` requires the trimmed text to start with `CREATE`/`ALTER`, and requires `AS` straight
after the name (or the column list). SQL Server's `OBJECT_DEFINITION` (used by
`providers/sqlserver/src/catalog.rs:640`) returns the stored text as written. That text often
starts with a comment block (`-- =====\n-- Author: …\nCREATE VIEW …`) or has
`WITH SCHEMABINDING` / `ENCRYPTION` / `VIEW_METADATA` between the name and `AS`. In those cases
`try_parse` returns `None`. `object_editor::view_save_script` then sends the text as written: a
plain `CREATE VIEW` for a view that already exists. Every save fails with "There is already an
object named …", and renaming is refused. PostgreSQL `CREATE VIEW v WITH (security_barrier) AS` is
refused the same way. Routines already skip leading comments because they read their opening
through the tokenizer (`dialect.rs::routine_opening`).

Failure scenario: a SQL Server view created with a header comment, or a schema-bound view, is
opened in the view editor and saved. The server rejects the save and the change cannot be made
from the editor.

Fix: read the opening with the tokenizer (comments skipped and kept as a prefix). Accept an
options clause between the name and `AS` (`WITH <word>[, <word>…]` or `WITH ( … )`), keep it in
`ViewStatementParts` and write it back in `write` and `Dialect::write_view_statement`. Add tests
for a commented header and for `WITH SCHEMABINDING`.

### [MEDIA] Routine header and opening are read with ANSI lexical rules, so a MySQL `#` comment can turn an edit into a "rename"
`crates/gogosql-sql/src/routine_header.rs:69` (`tokenize(body, None)`),
`crates/gogosql-sql/src/dialect.rs:495` (`routine_opening`), used by
`Dialect::write_routine_replace` (`dialect.rs:344-358`) and `object_editor.rs:773`

`read_header` masks comments and literals to avoid reading a header written in a comment, but it
tokenizes with `None` (ANSI rules). Under ANSI rules MySQL's `#` comments are not comments, and
backslash-escaped quotes (`'it\'s'`) end the literal early. Take a MySQL body such as
`# was CREATE PROCEDURE old_p\nCREATE PROCEDURE p() …`. The header regex finds `old_p`, and
`write_routine_replace` treats the save as a rename. `as_plain_create` also uses the ANSI
`routine_opening`, so it sees `#` as the first word and leaves the body as is. The result is a
script of `CREATE PROCEDURE p …` (fails: already exists) followed by `DROP PROCEDURE p`. With
"stop at first error" the save just fails confusingly. With errors ignored, the routine is dropped.
After a successful save, the editor also "follows" the wrong name (`follow_rename`).

Fix: pass the dialect's `splitter_options()` to `try_read_stored_name`, `try_read_name` and
`routine_opening`. The dialect has them at every call site. Add a MySQL test with a `#` comment
holding a header.

### [MEDIA] ddl_reader drops every column clause written after an inline REFERENCES
`crates/gogosql-sql/src/ddl_reader.rs:303-312` (`read_column`)

On `REFERENCES`, `read_column` reads the key and then sets `i = item.len()`, ending the column.
Anything after it is lost, for example `NOT NULL`, `DEFAULT …` or `UNIQUE` in
`p INT REFERENCES parent (id) ON DELETE CASCADE NOT NULL` (the same shape the module's own
stored-table test uses). Schema compare (`admin/schema_compare.rs:473`) reads a DDL file with this
function as the source and generates ALTERs for the target. The column is read as nullable without
its default, so the compare reports a false difference and scripts `DROP NOT NULL` / `DROP DEFAULT`
on the live table.

Fix: advance past the reference instead of ending the column. Find the end of the
`REFERENCES name (cols) [MATCH …] [ON DELETE …] [ON UPDATE …] [[NOT] DEFERRABLE [INITIALLY …]]`
clause and continue the loop from there (or let `references` return the tokens it used). Add a
test with `NOT NULL` and `DEFAULT` after an inline reference.

### [MEDIA] Query builder reader turns numbers and keywords into column references
`crates/gogosql-sql/src/query_reader.rs:585-592` (`column_ref`), used by `condition` (756),
`aggregate_or_column` (627-656) and GROUP BY (399-410)

The tokenizer returns numbers and bare keywords as `Word` tokens. `read_name` accepts any `Word`,
so `column_ref` reads `1`, `NULL` or `CURRENT_DATE` as a column of the default source.
`SELECT a.x FROM t a WHERE 1 = 1 AND a.y = 2` (a very common generated pattern) loads a filter on
column `1`. `SELECT a.x, 0 AS flag FROM t a` loads a projection of column `0`. Nothing is added to
`unsupported`, so the builder claims the whole query was read. The writer then emits
`"a"."1" = 1`, which the engine rejects. A `1.5` constant is split into alias `1`, column `5`.

Fix: in `read_name` (or `column_ref`), accept a `Word` only when it starts like an identifier (not
a digit) and is not a value keyword (`NULL`, `TRUE`, `FALSE`, `CURRENT_*`, …). Any other word ends
the read, so the condition or projection is reported as unsupported. Add tests for `WHERE 1 = 1`
and `SELECT 0 AS flag`.

### [MEDIA] Query builder reader silently re-targets ORDER BY positions and drops `*`, and loses the database of a three-part name
`crates/gogosql-sql/src/query_reader.rs:599-601`, `921-935`, `421-427`

1. A bare `*` next to other projections is skipped with `continue` (599-601) and never reported.
   `SELECT *, a.x FROM t a` becomes `SELECT a.x`.
2. `ORDER BY n` is mapped to `query.projections.get(n - 1)` (921-935), but that list holds only the
   projections that were read. In `SELECT upper(a.x), a.y FROM t a ORDER BY 1`, the expression is
   reported as unsupported, but `ORDER BY 1` is silently read as `ORDER BY a.y`. The sort itself is
   not reported.
3. `read_source` accepts three-part names and keeps only the last two (`db.dbo.t` becomes schema
   `dbo`, table `t`), and reports nothing. `QuerySource` has no catalogue, so the rewritten query
   reads `dbo.t` of the current database. That can be wrong rows, not an error.

Failure scenario: a user opens an existing query in the builder, sees no unsupported fragments,
and saves or runs it. It sorts by another column, or reads another database's table.

Fix: report a `*` that sits beside other projections. Count positions over the original
select-list items, so `ORDER BY n` is read only when item `n` was read as a plain column, and is
reported otherwise. Treat a three-part source as unsupported, or add a catalogue to `QuerySource`
and write it through `qualified_name_in`. Add tests for each case.

### [MEDIA] IN lists drop an empty-string value
`crates/gogosql-sql/src/query_writer.rs:423-429` (`in_list`)

`split_list` turns the quoted `''` into an empty item, which `in_list` then removes with
`.filter(|v| !v.is_empty())`. The filter is meant only for blanks between commas.
`a IN ('', 'x')` (read back by `query_reader::condition`, or typed in the builder) is written as
`IN ('x')`, and the rows with an empty string silently disappear from the result.

Fix: have `split_list` return whether each item was quoted, and drop only unquoted blank items.
Add a round-trip test for `IN ('', 'x')`.

### [MEDIA] Table rebuild does not report a new NOT NULL column without a default
`crates/gogosql-sql/src/ddl.rs:1716-1757` (`ansi::rebuild_table`)

The ALTER path reports `Ddl_NotNullColumnNeedsDefault` for a new NOT NULL column with no default
(`append_add_column`, 1893-1898). The rebuild path (SQLite always for column changes, SQLite and
DuckDB for constraint and key changes) leaves the new column out of `INSERT … SELECT` and reports
nothing. The copy then fails on the first row with "NOT NULL constraint failed". By that point the
script has run `PRAGMA foreign_keys = OFF; BEGIN TRANSACTION;`, dropped the dependent views and
created the `…__ggs_rebuild` table. With stop-on-error, the session is left inside an open
transaction with foreign keys switched off.

Fix: in `rebuild_table`, report `Ddl_NotNullColumnNeedsDefault` for every new non-computed,
non-identity column that is NOT NULL without a default, as the ALTER path does. Better, refuse the
script (return only the limitation) when the table is not known to be empty, so the failure is
never half-run. Add a test.

### [BASSA] Misplaced doc comments in ddl.rs
`crates/gogosql-sql/src/ddl.rs:572-573`, `787-788`, `868-869`

- "Whether two indexes would produce the same statement." sits above `constraints_match`, while
  `indexes_match` (694) has no doc.
- "Whether the engine can write the key's MATCH and deferral; reports each one it cannot." sits
  above `foreign_key_match_unsupported` instead of `foreign_key_options_supported` (803).
- "The default ("base") body of every hook, callable from an override." documents the
  `SQLITE_FOREIGN_KEY_VIOLATION` constant instead of `pub mod ansi` (913).

Fix: move each comment to the item it describes.

### [BASSA] `comments_in_column_clause` clones the whole table for every changed comment
`crates/gogosql-sql/src/ddl.rs:473-486`

For each column whose comment changed, the probe clones the full `TableDefinition` (every column,
index, key, constraint, the stored index statements and the dependent views' SQL) only to replace
`columns` with one entry. `generate_alter` runs again as the design is edited, so a wide table with
many comment edits pays one full clone per column. Lines 1051 and 1124 clone the table the same
way.

Fix: build the probe once per `generate_alter`, from a `TableDefinition` holding only the name,
the schema and one column (`..Default::default()`), and reuse it. Do the same in the two
`only = modified.clone()` sites.

### [BASSA] Completion scope ignores the dialect's lexical rules
`crates/gogosql-sql/src/completion.rs:126`, `266`

`read_sources` and the semicolon cache tokenize with `None` (ANSI). On MySQL, a `;` inside a
`# comment` or inside `'it\'s;'` is taken as a statement end. The caret's statement is then cut in
the wrong place, and completion offers the columns of the wrong tables, or none.

Fix: pass the dialect's `SplitterOptions` into `read_sources` and include them in the cache key.

### [BASSA] `read_table_constraints` gives a CONSTRAINT name to a later CHECK
`crates/gogosql-sql/src/ddl_reader.rs:575-625`

The pending `name` is cleared only by `PRIMARY`, `REFERENCES` or `FOREIGN`. In
`a INT CONSTRAINT nn NOT NULL CHECK (a > 0)`, the name belongs to the NOT NULL constraint, but the
CHECK is read as `nn`. The next SQLite rebuild then writes `CONSTRAINT "nn" CHECK (a > 0)`, a name
the user never gave that check.

Fix: clear `name` on every constraint keyword that does not consume it (`NOT`, `NULL`, `DEFAULT`,
`COLLATE`, `GENERATED`, `AS`). Add a test.

## Resolution

All 11 fixed: one header scanner over the session dialect's lexer for views, routines, triggers and completion; view comments and options kept and written by one function; a routine edit never drops without a certain rename; clauses after an inline REFERENCES kept; literals and keywords never read as columns, ORDER BY n by position, three-part names kept, empty strings kept in IN lists; table rebuilds report a NOT NULL column without default up front, are atomic and roll back on failure, and are refused while the user's own transaction is open (GGS-SES-0010).
