# mysql 28.0.4, patched for GoGoSql

This is the `mysql` crate 28.0.4 from crates.io (MIT/Apache-2.0, see the licence files), used
through `[patch.crates-io]` in the workspace `Cargo.toml`. Upstream sets one read and write
timeout for the whole life of a connection, so a bound on the handshake (a server that accepts
TCP and never sends its greeting) would also cut every long query. The patch lets the timeouts be
changed on a live connection; every other file is unchanged.

## What changed

`src/io/mod.rs`
- `Stream::set_timeouts(read, write)`: sets the timeouts of the socket under the stream (plain,
  TLS, Unix socket or named pipe).
- `TcpStream::socket()`: the TCP socket under a plain or encrypted stream.

`src/conn/mod.rs`
- `Conn::set_timeouts(read, write)`: the same on a live connection. GoGoSql connects with a
  15-second bound and lifts it once the handshake is done.
