# tiberius 0.12.3, patched for GoGoSql

This is tiberius 0.12.3 from crates.io (MIT/Apache-2.0, see the licence files), used through
`[patch.crates-io]` in the workspace `Cargo.toml`. Upstream 0.12.3 builds its rustls client with
`with_no_client_auth()` and offers no way to check the server certificate other than the
system roots, one CA file, or no check at all. The patch adds two `Config` methods and the
fixes listed below; every other file is unchanged.

## What changed

`src/client/config.rs`
- `Config` gains a `tls_extras: TlsExtras` field (default: empty).
- `Config::client_certificate(chain: Vec<Vec<u8>>, private_key: Vec<u8>)`: certificate chain
  (DER, leaf first) and private key (DER: PKCS#8, PKCS#1 or SEC1) sent when the server asks
  for a client certificate (rustls `with_client_auth_cert`).
- `Config::server_certificate_check(ServerCertificateCheck)`: a callback given the server's
  end-entity certificate (DER) that accepts or refuses it, replacing chain validation (the
  handshake signatures are still verified by rustls against that certificate). GoGoSql uses it
  to pin the SHA-256 fingerprint. When set, a host name that is not a valid DNS name falls back to
  a placeholder as with `trust_cert()`, and the system roots are not loaded.
- `pub type ServerCertificateCheck = Arc<dyn Fn(&[u8]) -> Result<(), String> + Send + Sync>`.

`src/lib.rs`: re-exports `ServerCertificateCheck`.

`src/client/tls_stream/rustls_tls_stream.rs`: `finish_client_auth` replaces the three
`with_no_client_auth()` calls; `CheckedCertVerifier` is installed when a check is set.
With the system roots (no CA file, no check, certificate trusted only through them), a system
without root certificates, or one whose store cannot be read, fails the connection with
`Error::Tls` instead of panicking (upstream `expect`ed and `assert`ed).

`Cargo.toml`: the `[[test]]` targets and `readme` key were removed with the files they point
to (tests, examples, CI files, docker files), and `deprecated` warnings are allowed so the
untouched upstream code builds quietly as a path dependency.

`src/tds/stream/token.rs`: the stream returns the first error of a batch only; the later ones are
printed on the `tiberius::tds::info` target as `code: message (line)`, so they reach the user.

`src/tds/codec/token/token_env_change.rs`: the `Database` change is printed as `from '<old>'
to '<new>'`; upstream swapped the two, and the SQL Server driver reads the new database from it.

`src/tds/codec/column_data/money.rs`: `money` and `smallmoney` decode to an exact
`ColumnData::Numeric` with scale 4 (the raw scaled integer) instead of an `f64` divided by
10 000, which lost the last digits above about 9×10^11. NULL is still `ColumnData::F64(None)`.

The native-tls / OpenSSL backend is not patched (GoGoSql builds tiberius with `rustls` only).

`src/sql_browser/tokio.rs`: `connect_named` tries the resolved addresses in a staggered race
(RFC 8305: each started 250 ms after the previous, the first to connect wins; `futures-util`
gains its `alloc` feature for `FuturesUnordered`). Upstream tried them one by one, so an
address that never answers (`localhost` resolving to `::1` first while the server listens on
IPv4 only) used up the whole connection timeout. When every address fails, the last error is
returned instead of a bare "Could not resolve server host".

## Upgrading

Copy the new release from `~/.cargo/registry/src/*/tiberius-<version>`, re-apply the changes
above (search for `GoGoSql patch`), and bump the `=0.12.3` pin in
`crates/providers/sqlserver/Cargo.toml`. If upstream gains client certificates and custom
verifiers, drop the patch and this folder.

`src/client/connection.rs`, `src/tds/codec/pre_login.rs`, `src/error.rs`, `src/client/config.rs`:
a failed TLS handshake of the login is `Error::TlsHandshake { server_requires, message }`
(upstream: a bare `Io` "tls handshake eof"), `server_requires` being the server's ENCRYPT_REQ
answer, so the caller can retry without TLS or explain the failure. The prelogin negotiation
skips TLS when either side has none (upstream tried a handshake when the client said
"off" and the server "not supported", and when the client said "not supported" and the server
"off"), and returns an error instead of panicking when the server refuses the requested level.
`Config::get_encryption()` reads the configured level. `server_requires` is also true when the
server answers ENCRYPT_ON to a client that sent ENCRYPT_OFF (SQL Server forcing encryption
answers ENCRYPT_REQ, checked live; ON there means the same). The
error carries `certificate_rejected`: the rustls verifier refused the server's certificate
(`rustls_tls_stream.rs::handshake_error`; the fingerprint check reports
`CertificateError::Other`), so the caller never retries without TLS.
`Config::requires_tls_login()` is true with a CA file, a certificate check or a client
certificate; such a configuration refuses a server that offers no TLS with
`Error::TlsUnavailable`. `Client::login_encrypted()` tells whether the login went through TLS.

