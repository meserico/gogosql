# Audit: Providers: PostgreSQL, MySQL, SQL Server (light pass)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Findings

**Summary**: 0 alta, 1 media, 1 bassa

Scope: crates/providers/postgresql, mysql, sqlserver (src + tests). Light pass: grep for unwrap/expect/slicing/unsafe/format!-built SQL, then read each hit. Most hits are in `#[cfg(test)]` code or are safe (`mysql::Row::unwrap()` is the row-to-values method, not an Option unwrap; slicing in `scaled_to_text`, `plan.rs` and the header lexers uses ASCII-found byte offsets; identifiers go through `quote_identifier`; LISTEN/NOTIFY channel and payload are quoted; KILL ids are integers).

### [MEDIA] MySQL cursor lifetime extended to 'static via unsafe
`crates/providers/mysql/src/driver.rs:505`
`&mut *self.conn` is cast to `&'static mut Conn` so the `QueryResult` cursor can be stored next to the connection. Soundness depends only on field order (`cursor` before `conn`) and on every method calling `end_cursor()` before touching `conn`. Any future method that reaches `self.conn` without first calling `end_cursor()` creates two live `&mut Conn` (UB, protocol desync: "commands out of sync" or reading another statement's rows). Nothing enforces it at compile time. CLAUDE.md allows `unsafe` only when a driver needs it; this is a self-referential struct workaround.
Fix: make the connection reachable only through an accessor that ends the cursor first (e.g. `fn conn(&mut self) -> &mut Conn { self.end_cursor(); &mut self.conn }`, with `conn` private to that helper), or use a self-referential crate (`ouroboros`/`self_cell`) so the borrow is checked; add a test that interleaves fetch-more with a catalogue call.

### [BASSA] SQL Server "replace in place" ignores a leading comment
`crates/providers/sqlserver/src/dialect.rs:181-189`
`write_routine_replace_in_place` checks only `body.trim_start()` for `CREATE`. A body starting with a comment header (`-- author ...\nCREATE PROCEDURE ...`, common in scripted routines) is returned unchanged, so running it fails with "There is already an object named ..." (error 2714) instead of altering it. Also `trimmed[...]` drops the leading whitespace, harmless.
Fix: skip leading comments/whitespace with the shared lexer before testing the keyword (as the MySQL `HeaderLexer::skip_space` does), and add a unit test with a commented header.

## Resolution

MEDIA fixed: the MySQL connection and its cursor live in a private `session::Session` (Proxy) whose `conn()` closes any open cursor first; live test added. BASSA fixed: SQL Server CREATE→ALTER finds the first significant token with the shared tokenizer, keeping comment headers. Extra bug found and fixed: MySQL warnings after a SELECT were lost (now read from `Conn::warnings()`).
