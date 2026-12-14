# oracle 0.6.3, patched for GoGoSql

This is the `oracle` crate 0.6.3 from crates.io (UPL-1.0/Apache-2.0), used through
`[patch.crates-io]` in the workspace `Cargo.toml`. Upstream has no way to fetch a native JSON
(Oracle 21c) or a VECTOR (Oracle 23ai) column: defining one fails the whole query with
"unsupported Oracle type". Every other file is unchanged (the crate's tests and examples are left
out).

## What changed

`src/sql_type/oracle_type.rs`
- `OracleType::Vector`, read from `DPI_ORACLE_TYPE_VECTOR`, shown as `VECTOR`.
- `OracleType::Json` and `OracleType::Vector` are defined as long text
  (`DPI_ORACLE_TYPE_LONG_VARCHAR`), which the client converts them to, so their values are read
  as text.
- `src/lib.rs`: allows the lints newer compilers raise on the unchanged upstream code.
