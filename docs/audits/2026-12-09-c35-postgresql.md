# Audit: Providers: PostgreSQL (cycle 35)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 35, A6 part 1: crates/providers/postgresql/src

## Summary: 1 alta, 3 media, 2 bassa

### [ALTA] A failed text-rendering wrap aborts the user's open transaction
`driver.rs:186-206` (`prepare_reading`), `params.rs:114` (`text_rendering`).
When a result holds a type without a binary decoder (`tid`, `regclass`, `point`, ...), the statement is wrapped as `WITH ggs_text(...) AS (<stmt>) SELECT ...` and prepared again. If that prepare fails, the code falls back to the simple protocol. That fallback works only outside a transaction. Inside one, a failed Parse puts the transaction into the aborted state (25P02), so the fallback fails too, and everything done earlier in the transaction is lost.
Example: `BEGIN; INSERT ...; WITH d AS (DELETE FROM t RETURNING ctid) SELECT * FROM d;`. `ctid` is `tid`, so the statement gets wrapped. The server rejects the wrap ("WITH clause containing a data-modifying statement must be at the top level"), and the user's INSERT can only be rolled back. The same happens for a DML `RETURNING` on a table with rules, and for any other wrap the server refuses.
The `is_multiple_commands` fallback (`driver.rs:232`, `:312`) has the same exposure: a prepare refused with 42601 inside a transaction aborts it before `run_simple` runs.
Fix: one rule in `prepare_reading`. Do not wrap a statement that contains a data-modifying CTE (decide this from the tokens). When the connection is in a transaction, wrap the trial prepares (the wrap and the multi-command probe) in `SAVEPOINT ggs_probe` / `ROLLBACK TO SAVEPOINT ggs_probe` / `RELEASE`. The driver can learn the state from `options.in_transaction`. Add an IT in the area's live tests.

### [MEDIA] The designer and "Script as Create" silently drop or change PostgreSQL indexes
`catalog.rs:808-840` (`read_indexes`).
Some indexes are filtered out with no `read_only_reason`: expression indexes, partial indexes, and indexes with `INCLUDE` columns on 11+ (`indnkeyatts = indnatts`). The model has `read_only_reason` exactly so such indexes are "reported instead of being dropped silently", and it has `included_columns` for INCLUDE.
`pg_am` is never read, so GIN, GiST, BRIN and hash indexes come back as plain btree definitions. The scripter (`scripter.rs`, table Create via `read_table_definition`) then writes `CREATE INDEX` without `USING gin`, and a designer edit that recreates the index changes its method. NULLS FIRST/LAST (`indoption & 2`) is also ignored.
Fix: read every non-constraint index along with `am.amname`, `indnkeyatts`, `indexprs`/`indpred` and `pg_get_indexdef`. Fill `included_columns`. Mark expression, partial and non-btree indexes (or carry the method in `IndexKind`) with `read_only_reason` so they are shown and kept, never recreated narrower.

### [MEDIA] TLS setup errors are English-only, with no GGS code
`tls.rs:52, 65, 71, 77, 85, 106, 111, 171`.
Every failure goes through `GgsError::other(format!("..."))`: an unreadable CA, file or key, a refused identity, PEM with no certificate, or a bad EC key. Each is a visible connect error, yet none is localized and none carries a `GGS-PG-nnnn` code, unlike `errors.rs` (0001-0006).
Fix: add `errors::tls_*` constructors (`ErrorDetail::new("Error_PgTls...").arg(path).code("GGS-PG-0007"...)`), with keys in all 5 locale files, and keep the library text as `technical`.

### [MEDIA] The simple-protocol fallback buffers the whole result despite max_rows
`driver.rs:438-499` (`run_simple`), `:265-287` (`stream_simple`).
`client.simple_query` reads every row into memory before `max_rows` is applied. `stream_simple` then hands over rows that are already fully buffered. This path is used by `Reading::Simple`, meaning any statement that cannot be wrapped (`FETCH`, `SHOW`, `CALL` ..., or a refused wrap) and holds a non-binary type. A `FETCH ALL` from a cursor over a big table with a `point` or `tsvector` column therefore loads everything, and so does a streamed export through that path. This breaks rule 4.
Fix: use `simple_query_raw` (postgres 0.19 offers a streaming iterator over `SimpleQueryMessage`s; otherwise go through the `RowStream` equivalent). Stop collecting at `max_rows`, and batch straight into `on_batch` in `stream_simple`.

### [BASSA] Error positions are wrong on the inlined simple path
`driver.rs:229-230` and `:309-310`. `run_simple(&inlined, ...)` reports positions within the text with literals inlined (`params::inline_named`), but no `remap_position` is applied. After a parameter, the editor highlights the wrong place.
Fix: have `inline_named` return its `Replacement`s (it already shares `rewrite_named_with`) and remap the same way as the prepared path.

### [BASSA] Require/Prefer ignore a CA file the user set
`tls.rs:40-44`. With `sslmode=require`, libpq verifies the chain once a root certificate is given (it behaves as verify-ca). Here a CA file set together with Require is loaded but never enforced (`danger_accept_invalid_certs(true)`), so the user believes the server is authenticated.
Fix: when `files.ca` is not empty and the mode is Require, check the chain (behave as VerifyCa), or have the form warn. Document whichever is chosen in docs/features/connections.md.

## Checked, no problem
- value.rs: bounds on numeric, array (ndim, dims, product, capacity), range, composite, inet and bits; infinity dates; 24:00 time; jsonb version byte; money scale per result; `uses_money` recursion; parameters as text.
- driver.rs: cancel/timeout watch; notices kept on error; relation cache bounded and cleared after writes; `map_error` turns character positions into bytes; max_rows cancel only for plain reads outside a transaction.
- catalog.rs: `gate_columns` strings match the templates exactly (pg_sequence join, start/step, attidentity, attgenerated); pre-11 routines; specific_name = `name_oid`; LIKE escapes.
- params.rs: tokenizer-based rewrite; `original_offset`; `is_plain_read`/`calls_a_function`; read-only guard delegated to the shared classifier.
- lib.rs: port validation coded; read-only through session options; `kill_session_sql` digits only.
- listener.rs: bounded list, channel quoting, NOTIFY by parameters, thread exits on drop/closed.
- dialect.rs: escape-string literals and bytea; interval words. ddl.rs: MATCH options. plan.rs: JSON parsing, no panics. scripter.rs: identity args for drop/create, pre-10 sequence path. util.rs, errors.rs fine.

## Files read
catalog, ddl, dialect, driver, errors, lib, listener, params, plan, scripter, tls, util, value (non-test code in full).

## Files left
None (tests.rs and the in-file test modules were skipped, as the brief asks).

## Resolution

Fixed with tests: a data-modifying WITH is never wrapped, and trial prepares run under a savepoint whenever the server itself reports an open transaction (vendored postgres and tokio-postgres expose ReadyForQuery's status); indexes are read with access method, expressions, INCLUDE, NULLS ordering and predicates, or kept as-is (Ddl_IndexKeptAsIs); TLS errors carry GGS-PG-0007..0014; the simple protocol streams and stops at max_rows; inlined errors are remapped; a CA file with Require/Prefer checks the chain.
