# Audit: Providers: MySQL and Oracle (cycle 35)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 35 — A7: MySQL and Oracle providers

## Summary: 0 alta, 2 media, 5 bassa

## Findings

### [MEDIA] MySQL: a zoned value bound as a parameter is stored in its own offset, not the session zone
`crates/providers/mysql/src/value.rs:283-284` — `Value::DateTimeTz(dt) => date_value(&dt.naive_local())`.
The same value written as a literal goes through `MySqlDialect::datetime_tz_literal`
(`dialect.rs:378-408`), which converts the instant to the session zone (`FROM_UNIXTIME`, or the
`SessionZone` rules outside the TIMESTAMP range). The two paths disagree.
Scenario: copy a PostgreSQL `timestamptz` column into a MySQL `DATETIME` through the transfer
service (which binds `@p0…`, `gogosql-transfer/src/service.rs:649`, and does no conversion of
its own). The source session is Europe/Rome, so `2024-06-01 10:00+02:00` arrives. With a MySQL
session in UTC the copy stores `10:00`; "Generate INSERT" / script-based copy of the same row
stores `08:00`. Rows from one source end up an hour or two apart depending on the path.
The comment ("the instant is written in the offset it was read in") assumes the value was read
from MySQL, but MySQL never produces `DateTimeTz` (`kind_of` maps every temporal to `DateTime`).
Fix (one owner of the rule): keep the session's `SessionZone` on `MySqlConnection` (read at
connect, refreshed when `take_session_variables_changed` reports `time_zone`), and have the bind
path convert with `SessionZone::local`, the same helper the dialect uses; with the zone unknown,
rewrite that placeholder as `FROM_UNIXTIME(?)` with the epoch bound (inside the range), as the
literal path does.

### [MEDIA] Oracle: killed or timed-out sessions are not recognised as lost
`crates/providers/oracle/src/driver.rs:725-731` — only ORA-03113/03114/03135 and DPI-1010/1080
set `CONNECTION_LOST_SQLSTATE`. ORA-00028 (your session has been killed), ORA-01012 (not logged
on), ORA-02396 (exceeded maximum idle time), ORA-12537/ORA-12547 (TNS connection closed / lost
contact) arrive with `sql_state: None`. Since Oracle has no `error_scope` override,
`standard_error_scope` treats `Database { sql_state: None }` as `ErrorScope::Statement`.
Scenario: a transfer into Oracle with "skip bad rows" is running when a DBA kills the session
(`ALTER SYSTEM KILL SESSION`, the app's own activity monitor included). The first statement
fails with ORA-00028, every later one with ORA-01012; each is counted as a bad row and skipped,
and the job reports thousands of row errors instead of stopping on a lost connection. The
editor likewise shows the error without the reconnect path.
Fix: extend the lost-code list in `translate` (00028, 01012, 02396, 12537, 12547, 12570, 03113,
03114, 03135), kept in one named constant next to `MISSING_CLIENT_DPI_CODES`. Add a unit test
for `standard_error_scope(translate(..))` on one of them.

### [BASSA] Misplaced doc comment on `MySqlHooks::sequences_query`
`crates/providers/mysql/src/catalog.rs:31-33` — the first two lines ("MariaDB reports a
system-versioned table as SYSTEM VERSIONED, and such a table was missing from the tree
altogether.") describe `base_table_types` (line 41) but sit on `sequences_query`. Move them.

### [BASSA] Stacked doc comments on `Dialect::column_rules`
`crates/gogosql-sql/src/dialect.rs:429-435` (the trait behind the new `column_rules` overrides) —
the doc of `identifier_rules` ("How the engine matches identifiers: the one rule for 'is this the
same name' …") is placed above `column_rules`, followed by `column_rules`' own doc, and
`identifier_rules` (line 437) has none. Rustdoc shows both paragraphs on `column_rules`. Move the
first paragraph onto `identifier_rules`.

### [BASSA] MySQL: system schema list written twice
`crates/providers/mysql/src/catalog.rs:234,239` hard-code
`('mysql','information_schema','performance_schema','sys')` in `find_objects`, while
`MySqlHooks::system_schemas` (line 28) owns the same list (rule 5). Build the `NOT IN` from
`system_schemas()`.

### [BASSA] Oracle: system owner list written twice, and incomplete
`crates/providers/oracle/src/catalog.rs:537-538` and `557-558` repeat the same 16-owner `NOT IN`
list. It also misses common maintained accounts (`OJVMSYS`, `DBSFWUSER`, `GSMCATUSER`,
`REMOTE_SCHEDULER_AGENT`, `SYSBACKUP`, `APEX_*`, …), so they show up as schemas on 19c/23ai. Fix:
one constant/helper, preferably `owner IN (SELECT username FROM all_users WHERE
oracle_maintained = 'N')` on 12c+, falling back to the list on 11g (ORA-00904, which
`is_missing_dictionary_object` already detects).

### [BASSA] MySQL: `read_design_columns` asks the server for its version on every table read
`crates/providers/mysql/src/catalog.rs:404-408` — one `SELECT VERSION()` round trip per
`table_definition`, though the session's dialect already says whether it is MariaDB
(`is_mariadb_dialect`). Only the 10.2.7 threshold needs the version. Fix: carry the "quotes
defaults" fact on the dialect (it is chosen per server in `dialect_for_connection`) and read it
from there (rule 4).

## Checked, no problem
- MySQL `error_scope` override (`dialect.rs:307-326`): 1364/1366/1411/3819 are the row errors
  MySQL sends under HY000. Other row errors (1048, 1062, 1406, 1452, 1292, 1690, MariaDB 4025)
  carry 22xxx/23xxx and already land in Statement. Lock wait timeout (1205, HY000) stays
  Session, which is the conservative choice.
- MySQL `column_rules` = CASE_INSENSITIVE and `identifier_rules` = EXACT. This is correct for
  column names. Table names are EXACT, which is right on Linux servers (documented).
- MySQL driver: `Session` proxy and the `unsafe` cursor lifetime (field order, every `conn()`
  call drops the cursor first); `end_cursor`, `absorb_late_kill`, and the `CancelWatch::finish`
  lock (an interrupt that has started finishes before `finish` returns); `affected_rows` read
  before `next()`; the row-limit kill applies to plain reads only; Preferred falls back to no TLS
  and keeps the plain opts for KILL and key-size side connections; `kill_session_sql` accepts
  only digits.
- `params.rs`: rewrite/skip lexers slice only at ASCII boundaries; `is_plain_read` is
  conservative.
- MySQL DDL: MODIFY/CHANGE restate the whole column (generated, comment, AUTO_INCREMENT);
  constraint and index drops use MySQL syntax.
- MySQL value conversion: zero dates are kept as text; years out of range are sent as text; BIT,
  TIME and unsigned values are handled.
- Oracle driver: `bounded` decorator, call timeout leads to `broken`, `undo_failed` and
  `must_roll_back`, the FOR UPDATE commit, `in_users_text` offset mapping, interval overflow
  shown as text. Savepoints run through `DriverConnection::execute` with default options: safe,
  because the session only uses savepoints when a `begin()` set `in_transaction` (Oracle has no
  `TxEffect::Begin` statement path).
- Oracle `source.rs` single-table reader, ROWID rewrite and offset mapping, `origins` matching.
- Oracle dialect: CLOB pieces at char boundaries; large BLOB PL/SQL block (scan skips quotes and
  comments; hex pieces fit PL/SQL literals); TZ literal; ROWNUM before 12c.
- Oracle DDL MODIFY restates only what changed; plan reader statement id, cleanup, and the
  statistics_level whitelist; `DBMS_METADATA` scripter is bound, not interpolated;
  `kill_session_sql` accepts only numbers; connect-descriptor values are validated.

## Files read
mysql: driver.rs, dialect.rs, catalog.rs, ddl.rs, lib.rs, params.rs, value.rs, keys.rs,
errors.rs, plan.rs, scripter.rs (non-test parts).
oracle: driver.rs, dialect.rs, catalog.rs, ddl.rs, provider.rs, source.rs, plan.rs, scripter.rs,
util.rs, lib.rs (non-test parts).

## Files left
None (mysql/src/tests.rs and the `#[cfg(test)]` modules skipped as the brief asked).

## Resolution

Fixed with tests: MySQL binds zoned values in the session zone (bind_zone.rs); Oracle treats killed and timed-out sessions as lost (CONNECTION_LOST_ORA_CODES); doc comments placed; MySQL search uses system_schemas(); Oracle asks the server for its own accounts on 12c+; MySQL table definitions reuse the known server version.
