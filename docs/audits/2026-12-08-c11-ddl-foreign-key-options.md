# Audit: DDL: foreign-key MATCH and SQLite stored options (cycle 11)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 11: core, abstractions, localization, DDL generator and reader

Scope note: this pass covered `crates/gogosql-sql/src/ddl.rs` in the areas cycle 10 changed (lines 195-240, 530-610, 780-830, 895-1170, 1225-1430, 1515-1575), `ddl_reader.rs` lines 1-120 and 700-959, `gogosql-abstractions/src/design.rs` (ForeignKeyMatch/Deferral/TableStorage), and a grep sweep of abstractions/core/localization for unwrap/expect/indexing. It was NOT a full line-by-line read of every file in the area.

## Summary: 0 alta, 1 media, 2 bassa

### [MEDIA] The designer offers MATCH PARTIAL on PostgreSQL, which rejects it
- `crates/gogosql-abstractions/src/design.rs:169` (`ForeignKeyMatch::ALL` includes `Partial`)
- `crates/gogosql-ui/src/documents/table_designer.rs:1473` (the combo box lists `ForeignKeyMatch::ALL` for every engine)
- `crates/providers/postgresql/src/ddl.rs:52` (`foreign_key_match_unsupported` returns `None`)
- `crates/gogosql-sql/src/ddl.rs:1259` (`foreign_key_clause` writes `MATCH PARTIAL`)
- `docs/features/object-explorer.md:153` says PostgreSQL takes "Simple, Full, Partial"

**Problem:** PostgreSQL parses `MATCH PARTIAL` and then fails with `MATCH PARTIAL not yet implemented` (SQLSTATE 0A000). The hook only says yes or no for the whole MATCH clause, not for each kind.
**Scenario:** On PostgreSQL the user picks Match = Partial and clicks Apply. The preview shows the script without any warning, and running it fails.
**Fix:** Replace the yes/no hook with a per-engine list such as `fn foreign_key_matches(&self) -> &'static [ForeignKeyMatch]` (PostgreSQL: Simple and Full; SQLite: all three), or with a per-kind reason. The designer combo shows only those kinds. `foreign_key_options_supported` reports a kind that is not in the list with a new localization key, added to all five files. Update the feature doc, and add a test for the PostgreSQL generator.

### [BASSA] The scan for the storage options reads every token after the column list
- `crates/gogosql-sql/src/ddl_reader.rs:719-724`

**Problem:** The loop goes over `tokens[close + 1..]` to the end of the statement, without stopping at the first token that is not an option.
**Scenario:** This is mostly harmless, because SQLite stores only the CREATE TABLE text. But a statement read from a file with text after the closing parenthesis (a trailing comment word or a second clause) can set `strict` or `without_rowid` by mistake.
**Fix:** Read only the comma-separated option list right after `)`: `WITHOUT ROWID` and `STRICT`, stopping at `;` or at any other token.

### [BASSA] `push_stored_key` reads only the table name after REFERENCES
- `crates/gogosql-sql/src/ddl_reader.rs:784`

**Problem:** It keeps only the table name and drops the schema. Two keys that point at tables with the same name in different attached schemas cannot be told apart when stored keys are matched to catalogue keys.
**Scenario:** This only matters for SQLite with attached databases, where the stored keys are matched by referenced table.
**Fix:** Keep the schema as well, and compare by the qualified name.

## Resolution

All 3 fixed: each engine lists the MATCH kinds it accepts and the designer offers only those (PostgreSQL: Simple and Full), an unsupported kind is a limitation; storage options read only from the option list after the column list; referenced schema kept for SQLite foreign keys. This pass read only the cycle-10 changes; the full read of the crates is the next audit.
