# duckdb 1.20001.0, patched for GoGoSql

This is the `duckdb` crate 1.20001.0 from crates.io (MIT), used through `[patch.crates-io]` in
the workspace `Cargo.toml`. Upstream reads every cell through an Arrow type match that ends in
`unreachable!`, and its case for a nanosecond time is commented out, so selecting a `TIME_NS`
value panicked inside the driver and failed the whole query. Every other file is unchanged (the
crate's tests, examples and dev-dependencies are left out).

## What changed

`src/row.rs`
- `DataType::Time64(TimeUnit::Nanosecond)` is read as `ValueRef::Time64(TimeUnit::Nanosecond, …)`.
