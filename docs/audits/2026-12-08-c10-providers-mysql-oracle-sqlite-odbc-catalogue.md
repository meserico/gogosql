# Audit: Providers: MySQL, Oracle, SQLite, ODBC catalogue and DDL (cycle 10)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 10: providers B, part 2 (non-driver files of MySQL/MariaDB, Oracle, SQLite, ODBC)

Read in full with the Read tool:
- mysql: catalog.rs 1-606, ddl.rs 1-539, dialect.rs 1-498, params.rs 1-303, plan.rs 1-327,
  scripter.rs 1-108, errors.rs 1-51, tests.rs 1-738.
- oracle: catalog.rs 1-500 and 500-992, ddl.rs 1-292, dialect.rs 1-523, plan.rs 1-323,
  provider.rs 1-456, scripter.rs 1-203, source.rs 1-650, util.rs 1-27, lib.rs 1-31.
- sqlite: catalog.rs 1-565, ddl.rs 1-105, dialect.rs 1-297, errors.rs 1-69, lib.rs 1-141,
  plan.rs 1-53, scripter.rs 1-77, tests.rs 1-650, 650-1300 and 1300-1947.
- odbc: catalog.rs 1-495, ddl.rs 1-53, errors.rs 1-29, ffi.rs 1-315, scripter.rs 1-37,
  tests.rs 1-656.
- Supporting reads: `gogosql-sql/src/ddl.rs` (`ansi::rebuild_table` 1561-1625,
  `append_foreign_key_changes` 1249-1310, `describes_foreign_key` 739-764, `drop_index_statement`
  1436-1446, `rename_table_statement` 1732-1742), `gogosql-sql/src/dialect.rs::as_plain_create`.

The findings of `c10-providers-b.md` are not repeated (the test-only `design_column` wrapper among them).
I checked the earlier fixes in these files, and they are correct: the MySQL MODIFY of a generated column
keeps NOT NULL, MySQL/MariaDB defaults are read per the 10.2.7 rule, Oracle 11g uses ROWNUM in previews,
the query builder and paging, the Oracle ROWID rewrite maps offsets back, SQLite stored indexes are
replayed on a rebuild, implicit SQLite FK targets resolve to the parent key, and ODBC unnamed FK rows are
grouped by KEY_SEQ.

## Summary: 1 alta, 2 media, 2 bassa

### [ALTA] SQLite: generated columns are invisible to the catalogue, and a table rebuild drops them
`crates/providers/sqlite/src/catalog.rs:77-83, 122-125, 463-497` (`load_columns`, `read_column_table`,
`table_definition`)

Every column read uses `PRAGMA table_info`. That pragma leaves out generated columns. I checked this
against SQLite 3.54: for `CREATE TABLE t(a INTEGER PRIMARY KEY, b INT, g INT GENERATED ALWAYS AS (b*2)
STORED, v INT AS (b+1))`, `table_info` returns only `a` and `b`. `table_xinfo` returns all four, with
`hidden` = 3 (stored) and 2 (virtual).
- The tree and the detail page do not show the columns.
- The designer's `TableDefinition` does not have them. A design change that forces a rebuild (changing a
  column's type or nullability, a CHECK/UNIQUE/FK change) runs `ansi::rebuild_table`. That function
  creates `t__ggs_rebuild` from `modified.columns`, copies the rows, drops `t` and renames. `g` and `v`
  are gone afterwards. The stored indexes are then replayed, so an index on a generated column fails,
  and so does any view or trigger that uses the column. If the views come back, they fail on their
  first read. The rebuild already handles `computed_expression` (it leaves computed columns out of the
  INSERT ... SELECT), so only the reader is missing.

Failure scenario: open a table with a generated column in the designer, change any column from TEXT to
INTEGER, and click Apply. The generated column is deleted from the schema with no warning.

Fix: read columns from `pragma_table_xinfo` and skip only `hidden = 1` (virtual-table hidden columns).
For `hidden` 2/3, take the generation expression from the stored CREATE TABLE (through
`gogosql_sql::ddl_reader`, which already parses it for constraints). Set `computed_expression`, and set
`is_computed_stored = (hidden == 3)`. In the tree and detail, show them with a generated
annotation. Add a test that rebuilds a table with a stored and a virtual generated column and checks
that both, and an index on one of them, survive.

### [MEDIA] SQLite: a rebuild silently drops column collations, table options and FK deferral
`crates/providers/sqlite/src/catalog.rs:463-552`, `crates/providers/sqlite/src/ddl.rs:41-51`

The rebuilt table is generated from the `TableDefinition`. The reader fills that definition from
`PRAGMA table_info` (declared type only), `pragma_foreign_key_list` and the parsed CHECK/UNIQUE constraints.
The following are in the stored CREATE TABLE and are neither read nor carried into the rebuild:
- `COLLATE NOCASE` (or any collation) on a column. `table_info` reports `TEXT` for
  `name TEXT COLLATE NOCASE`. Comparisons, `ORDER BY`, and a UNIQUE constraint on that column turn
  case-sensitive after the rebuild, so duplicate rows that differ only by case can then be inserted.
  An earlier audit fixed collation only for indexes (c3).
- `WITHOUT ROWID` and `STRICT`. The table comes back as a rowid table without strict typing, which
  changes storage, and STRICT stops rejecting wrongly typed values.
- `DEFERRABLE INITIALLY DEFERRED` and `MATCH` on foreign keys: deferred keys become immediate,
  and transactions that relied on deferral then fail.

Failure scenario: a `users(email TEXT COLLATE NOCASE UNIQUE)` table gets a CHECK constraint added in the
designer. After Apply, `a@x.com` and `A@X.com` can both be inserted.

Fix: one place owns it. Either keep the column's collation and the table options on the design
(`ColumnDefinition.collation`, `TableDefinition` engine options) and have the SQLite
generator restate them, or have `needs_rebuild`/`rebuild_table` refuse with a limitation when the stored
statement holds something the design cannot restate. The tokenizer already reads that statement for
AUTOINCREMENT. Test: rebuild a STRICT, WITHOUT ROWID table with a NOCASE column and a deferred FK.

### [MEDIA] ODBC: a foreign key with no FK_NAME makes every design save emit `DROP CONSTRAINT ""`
`crates/providers/odbc/src/catalog.rs:261-298` with `crates/gogosql-sql/src/ddl.rs:1269-1302, 744-754`

`group_foreign_keys` builds an unnamed key (FK_NAME NULL, which the c7 audit says file drivers report) with
`name: ""` and `original_name: Some("")`. In `ansi::append_foreign_key_changes`, the empty
`original_name` is filtered out, so the key is never put in `kept`. `describes_foreign_key` then refuses
the modified copy (`Ddl_ForeignKeyIncomplete`, because the name is empty). In `BeforeColumns`, the original is
"dropped": `g.drop_foreign_key_statement(..)` emits `ALTER TABLE t DROP CONSTRAINT "";`.

Failure scenario: through an ODBC file driver, open a table that has an unnamed FK in the designer and add a
column. The script holds a bogus `DROP CONSTRAINT ""` and a "foreign key incomplete" limitation for a key
the user never touched. Applying it fails, or with a lenient driver the
statement errors and the save stops. Even `generate_alter(t, t)` with no change is not empty.

Fix: mark unnamed keys as not droppable or changeable (`original_name: None` plus a reader
limitation), and in `append_foreign_key_changes` match an unnamed original to an unchanged modified
key by content (`foreign_keys_match`), not by name. Add a unit test: a table with an unnamed FK read back
generates no statements.

### [BASSA] Oracle: an index owned by another schema is dropped under the table owner's name
`crates/providers/oracle/src/catalog.rs:276-356`, `crates/gogosql-sql/src/ddl.rs:1436-1446`

`OracleCatalog::indexes` deliberately reads indexes whose owner differs from the table's (`i.owner`,
column 6, joined through `c.index_owner = i.owner`), but it discards the owner. `IndexDefinition` has no
schema, and Oracle uses the default `ansi::drop_index_statement`, which writes
`DROP INDEX "<table owner>"."<index>"`. When the index belongs to another user, the drop fails with
ORA-01418, and the recreate (`CREATE INDEX "<index>" ON ...`) would put it in the current user's
schema.

Failure scenario: a DBA-created index `APPIDX.IX_T` on `APP.T`: changing it in the designer fails at
the DROP.

Fix: either read only `i.owner = i.table_owner` (and say so), or carry the owner on the index and
override `drop_index_statement`/`create_index_statement` for Oracle to qualify with it.

### [BASSA] MariaDB: in-place routine replace fails on a body that starts with a comment
`crates/providers/mysql/src/dialect.rs:314-315, 338-346`

For MariaDB, `write_routine_replace_in_place` returns `or_replace(body)`. `as_plain_create` only trims the
start, so a body that begins with `-- header comment\n` or `/* ... */` (the editor keeps whatever the user
typed above CREATE) does not start with `CREATE`. It is returned unchanged, and the plain `CREATE FUNCTION`
of an existing routine fails with "already exists". The MySQL path handles the same body, because
`HeaderLexer::skip_space` skips comments. Nothing is lost, but saving fails until the comment is removed.

Fix: find `CREATE` with the same `HeaderLexer` (skip comments, then `expect_word("CREATE")`) and insert
` OR REPLACE` at that offset. Add a test with a leading line comment and a block comment.

## Resolution

All 5 fixed: SQLite reads columns with table_xinfo, so generated columns are shown and survive a rebuild together with their indexes, column collations, STRICT, WITHOUT ROWID and foreign-key DEFERRABLE/MATCH (all now in the model and editable in the designer, disabled with the reason where an engine lacks them); unnamed ODBC foreign keys are matched by content and never dropped by an empty name; Oracle indexes carry their owner and are dropped owner-qualified; MariaDB CREATE OR REPLACE skips leading comments.
