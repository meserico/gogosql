# Audit: Providers: Oracle and MySQL dialects, DDL and plans, coverage pass (cycle 19)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 19 audit: Oracle dialect/ddl/plan/scripter/lib/util, MySQL dialect/plan

Files read completely (test modules skipped): oracle/src/lib.rs 1-31, util.rs 1-27, dialect.rs 1-491,
ddl.rs 1-144, plan.rs 1-278, scripter.rs 1-107; mysql/src/dialect.rs 1-653, plan.rs 1-250. Nothing left.

## Summary: 0 alta, 1 media, 1 bassa

### [MEDIA] `is_mariadb_dialect` misses every MariaDB session whose time zone is known
`crates/providers/mysql/src/dialect.rs:132-144` and `:179-186`; used at `crates/providers/mysql/src/plan.rs:39`.

`is_mariadb_dialect` tells MariaDB apart by comparing the dialect's address with the two shared
MariaDB statics, and its doc comment says "the provider hands out only the shared instances". That is
no longer true: `MySqlDialect::for_session` (called by the provider, `lib.rs:334`) allocates a fresh
`Arc<MySqlDialect>` whenever the session zone is not `Unknown`, i.e. for any server whose
`@@session.time_zone` is an offset (`+00:00`) or a named zone, or `SYSTEM` with `system_time_zone`
= `UTC` (the usual container setup). For those sessions `is_mariadb_dialect` returns false.

Failure: on such a MariaDB session, "Explain analyze" sends MySQL's `EXPLAIN ANALYZE <stmt>` instead
of `ANALYZE FORMAT=JSON <stmt>`; the result is either an error or tabular text that
`build_tree_plan` cannot read, so the analyzed plan has no tree / no actual figures. The IT
`connect_reads_the_server_as_mariadb` (`crates/gogosql-it/tests/mariadb.rs:49`) asserts the same
helper and would fail for a UTC-zoned server.

Fix: drop the pointer trick. Ask the dialect itself: e.g. downcast via an `as_any()` on `Dialect`, or
expose a `Dialect` hook (`fn engine_variant(&self) -> Option<&'static str>` / `is_mariadb`) that
`MySqlDialect` answers from its `mariadb` field; update the doc comment and add a unit test with
`for_session(true, true, SessionZone::parse("UTC", ""))`.

### [BASSA] `large_blobs_in_plsql` can panic on non-ASCII text outside quotes
`crates/providers/oracle/src/dialect.rs:46-77`.

The scan advances byte by byte (`i += 1`) and, whenever it is outside a quote, evaluates
`statement[i..].starts_with(...)` in the match guards. If `i` lands inside a multi-byte UTF-8
character outside quotes/comments (e.g. an unquoted identifier or keyword-position text such as
`INSERT INTO tabellà ...` in a statement that also carries a large-BLOB mark), slicing at a
non-char boundary panics. Only statements containing `/*ggs:blob*/` reach the loop, so it is rare
(generated statements quote identifiers), but it is a panic on input.

Fix: compare on bytes (`bytes[i..].starts_with(opening.as_bytes())`, `b"--"`, `b"/*"`) instead of
slicing the `str`, or iterate with `char_indices`; add a test with a non-ASCII unquoted word.

## Checked, no finding
Oracle: literal splitting at char boundaries (TO_CLOB pieces), typed date/time literals, ROWID quoting,
pre-12c dialect selection, DDL MODIFY only restating changed parts, DBMS_METADATA binds, plan
statement-id handling and cleanup on every path, statistics_level restore (V$PARAMETER is session-level),
per-start division of actual figures, util `int`/`text`. MySQL: backslash escaping per sql_mode,
TIMESTAMP range / twin-year path, scratch-name length, header lexer (char-boundary safe), MariaDB
OR REPLACE, tree parser depth/estimates, format-refusal fallback codes.

## Resolution

Both fixed: the dialect carries its server flavour (Dialect::server_flavour), so MariaDB sessions bound to a time zone still get MariaDB's analyzed plan, with a live test; the Oracle long-BLOB scanner works on bytes and survives non-ASCII text outside quotes.
