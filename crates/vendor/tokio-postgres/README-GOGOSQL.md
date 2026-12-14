# tokio-postgres 0.7.19, patched for GoGoSql
This is the `tokio-postgres` crate 0.7.19 from crates.io (MIT/Apache-2.0, see the licence files),
used through `[patch.crates-io]` in the workspace `Cargo.toml`. Upstream reads the transaction
status every ReadyForQuery message carries and throws it away. The patch keeps it, so the
synchronous client (`crates/vendor/postgres`) can tell whether a transaction block is open on
the server, whatever opened it. Every other file is unchanged (benchmarks and tests left out).

## What changed
`src/codec.rs`
- `TransactionStatusHandle`: the status byte of the last ReadyForQuery, shared and atomic. The
  codec stores it while decoding.

`src/connection.rs`, `src/connect_raw.rs`, `src/lib.rs`
- `Connection::transaction_status_handle()`, the codec built with its handle, and the type
  exported from the crate root.
