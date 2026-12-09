# postgres 0.19.15, patched for GoGoSql
This is the `postgres` crate 0.19.15 from crates.io (MIT/Apache-2.0, see the licence files), used
through `[patch.crates-io]` in the workspace `Cargo.toml`. Upstream's synchronous client reads a
whole simple-protocol response into memory before returning it, so a row limit could only be
applied after every row had arrived. The patch adds a streaming variant; every other file is
unchanged (the benchmarks were left out).

## What changed
`src/simple_query_iter.rs` (new)
- `SimpleQueryIter`: a fallible iterator over the `SimpleQueryMessage`s of one simple query,
  read as they arrive.

`src/client.rs`, `src/lib.rs`
- `Client::simple_query_iter(query)`, and the type exported from the crate root.
- `Client::transaction_status()` and the `TransactionStatus` enum: whether the session is idle, in
  a transaction block or in a failed one, from the server's last ReadyForQuery (read through the
  patched `tokio-postgres`, see `crates/vendor/tokio-postgres/README-GOGOSQL.md`).
- `src/connection.rs`: keeps the transaction status handle of the async connection.
