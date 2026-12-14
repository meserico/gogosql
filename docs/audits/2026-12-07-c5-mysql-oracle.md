# Audit: Providers: MySQL and Oracle (cycle 5)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 5: providers/mysql and providers/oracle

Files read in full (Read tool; test modules at the end of files were read too, except `mysql/src/tests.rs`):
- mysql: driver.rs 1-400, 400-713; params.rs 1-304; value.rs 1-400 (339-531 is the test module); lib.rs 1-329; dialect.rs 1-498; errors.rs 1-51; plan.rs 1-203; scripter.rs 1-108; catalog.rs 1-400, 400-606; ddl.rs 1-535.
- oracle: driver.rs 1-450, 450-889; source.rs 1-420, 420-589; provider.rs 1-421; catalog.rs 1-400, 400-800, 800-992; dialect.rs 1-502; plan.rs 1-323; scripter.rs 1-203; ddl.rs 1-292; util.rs 1-27; lib.rs 1-31.

Earlier fixes (docs/audits/2026-12-07-c2-oracle-mysql.md) checked and still in place: the MySQL cursor watch covers execution;
`killed` + `absorb_late_kill` for late kills; the AUTO_INCREMENT identity; Oracle Stop during the dictionary lookup; the ROWID
`list_end` insertion point; the ROWNUM-outside object search; comment removal on both engines; GGS-ORA-0003/0004 split; quoting
MySQL character defaults; `DEFINER = CURRENT_USER()` in the header lexer.

## Summary: 0 alta, 4 media, 4 bassa

### [MEDIA] MySQL: restating a generated column drops its NOT NULL
`crates/providers/mysql/src/ddl.rs:101-110`. The generated-column branch of `column_clause` writes
`name type GENERATED ALWAYS AS (expr) STORED|VIRTUAL` and never adds the nullability. The ordinary branch goes through
`ansi::column_clause`, which adds it. `append_alter_column` / `append_computed_column_change` use this clause in
`MODIFY COLUMN`, which replaces the whole definition.
Scenario: `total DECIMAL(10,2) GENERATED ALWAYS AS (a*b) STORED NOT NULL`. If the user edits its expression or comment in the
designer, the script runs `MODIFY COLUMN ... STORED`, and the column quietly becomes nullable. CREATE TABLE loses the constraint
the same way.
Fix: add ` NOT NULL` after the STORED/VIRTUAL keyword when `!column.is_nullable`. Extend
`a_generated_column_with_its_expression_is_restated` to cover it.

### [MEDIA] MySQL: a connection attempt to a server that never sends its greeting hangs forever, and Cancel cannot stop it
`crates/providers/mysql/src/lib.rs:130-176`. Only `tcp_connect_timeout(15s)` is set. No read or write timeout covers the
handshake, and `connect` checks `cancel` only before and after the blocking `Conn::new`. The same happens on reconnect
(`gogosql-data/src/session.rs:777`).
Scenario: a MySQL connection pointed at a port that accepts TCP and then waits for the client (an HTTPS port, or an SSH
tunnel whose far end is down). The handshake read blocks forever. Each attempt leaks a background thread and a socket. On
reconnect, the session's worker is stuck behind it.
Fix: set `read_timeout`/`write_timeout` (for example 15 s) in the Opts used to connect, then clear them on the live
connection (`Conn::set_read_timeout`/`set_write_timeout`, or the stream's setters). Queries stay unbounded except by the
command timeout. Add a unit test using a local `TcpListener` that never writes.

### [MEDIA] MySQL plan reader: Explain analyze on MariaDB sends MySQL-only syntax
`crates/providers/mysql/src/plan.rs:20-44`. `explain_with` always sends `EXPLAIN ANALYZE <stmt>`, and `supports_analyze()` is
`true` for every server. MariaDB's statement for this is `ANALYZE <stmt>` (`ANALYZE FORMAT=JSON <stmt>`), and its plan has no
tree format. There is no MariaDB branch and no fallback. `docs/features/execution-plans.md:16-17` promises Explain analyze on
"MySQL/MariaDB". No live test exercises it on MariaDB (grep shows none), so this needs one live run to confirm. MariaDB's
documented syntax says it fails with 1064.
Scenario: Query > Explain analyze on a MariaDB connection. Expected: a parse error instead of a plan.
Fix: pick the form from the dialect, which is `MySqlDialect::is_mariadb()` (downcast, or a hook on the reader). On
MariaDB, run `ANALYZE <stmt>` and render its tabular result (r_rows / r_total_time_ms columns) as text, or read
`ANALYZE FORMAT=JSON` into nodes. Add a MariaDB live test in the `mysql` IT area.

### [MEDIA] Oracle 11g: the query builder and the server panel use FETCH FIRST
`crates/providers/oracle/src/dialect.rs:95-97`. `row_limit_placement()` returns `TrailingFetchFirst` even for the
`pre_12c` instance. Only `build_row_limited_select` and `page_row_limit` account for 11g. `gogosql-sql/src/query_writer.rs:53,82`
(the visual query builder's row limit) and `gogosql-ui/src/overlays/server_properties.rs:80` still read
`row_limit_placement()`.
Scenario: on Oracle 11.2, a query built with a row limit is written `... FETCH FIRST n ROWS ONLY` and fails with ORA-00933.
Server properties also states a limit syntax the server does not have.
Fix: add a `RowLimitPlacement` variant for a wrapping ROWNUM limit (`SELECT * FROM (<query>) WHERE ROWNUM <= n`), owned by
the query writer and `build_row_limited_select`. Return it from the 11g dialect. Remove the special case in
`build_row_limited_select` and show the right text in Server properties.

### [BASSA] Oracle: an error's position is wrong when ROWID was appended to the query
`crates/providers/oracle/src/driver.rs:336-347` together with `translate` at 555-575. When `needs_rowid` holds, the statement
sent to the server is `source::with_rowid(sql, ...)`. That text adds `, q.ROWID` and may expand a bare `*` into `q.*`. The
server's parse offset (`db.offset()`) is relative to this rewritten text, but it is reported as a position in the user's text.
Scenario: `SELECT * FROM no_pk_table WHERE bad_col = 1` returns ORA-00904. The editor underlines a spot shifted by the
length of the inserted text (`t.`, plus `, t.ROWID`), not `bad_col`.
Fix: return the insertion points from `with_rowid` and map an offset after them back by the inserted lengths before building
`GgsError::Database.position`. A failure inside the inserted text maps to `list_end`. Add a unit test.

### [BASSA] Oracle: a long INTERVAL DAY TO SECOND reads as NULL
`crates/providers/oracle/src/driver.rs:532-535`. `d.num_microseconds()` overflows for intervals longer than about 106,751
days (an INTERVAL DAY(9) can hold 999,999,999 days). The result `None` becomes `Value::Null`, so a non-null value shows as
NULL and would be written back as NULL.
Fix: when the conversion overflows, fall back to `Value::Text(value.to_string())`, as is already done for types that cannot
be converted. Add a unit test of the fallback.

### [BASSA] Oracle: host and service are pasted raw into the connect descriptor
`crates/providers/oracle/src/provider.rs:96-98`. `HOST`, `PORT` (validated) and `SERVICE_NAME`/`SID` are inserted unchecked
into `(DESCRIPTION=...(HOST={host})...({target}={service}))`. A value containing `(`, `)` or `=` breaks the descriptor,
or adds elements to it, for example in a connection imported from a URL or a shared workspace.
Scenario: a host typed as `db)(PORT=1` or with a stray parenthesis gives an obscure TNS parse error, or reaches a different
address than the one the form shows.
Fix: refuse host and service values containing `()=` or whitespace with `configuration_error` (GGS-ORA-0005), as the port
already is. Add a test case to `a_sid_and_a_tns_alias_are_honoured`.

### [BASSA] MySQL header lexer: `--` without a following space is read as a comment
`crates/providers/mysql/src/dialect.rs:422`. `skip_space` treats any `--` as a line comment. MySQL needs whitespace or a
control character after `--`, as `params.rs:26-27` already checks.
Scenario: a header such as `CREATE DEFINER=x--y ...` is rare, but in that case the scratch-name rename lands in the wrong
place or falls back to the unprotected DROP+CREATE.
Fix: use the same rule as `params.rs`: `--` followed by whitespace or the end of input. A shared helper would keep the two
from drifting apart.

## Resolution

All 8 fixed: generated columns keep NOT NULL; the vendored mysql crate gains handshake timeouts so a silent server no longer hangs a connect; MariaDB EXPLAIN ANALYZE uses ANALYZE FORMAT=JSON, verified on a new optional MariaDB 11 live server; Oracle 11g row limits wrap with ROWNUM from one place; Oracle error offsets map back past the inserted ROWID; long DAY TO SECOND intervals read as text; descriptor values validated; one dash-comment rule.
