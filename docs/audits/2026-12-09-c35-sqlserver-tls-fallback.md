# Audit: Providers: SQL Server TLS fallback (cycle 35)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 0 alta, 1 media, 1 bassa

Scope covered: the new SQL Server TLS fallback (driver.rs connect_tds / plaintext_fallback / connect_routed,
provider.rs config(), vendored tiberius connection.rs tls_handshake + pre_login.rs negotiation) and a
panic/unwrap/credential-logging sweep of both crates. Full file-by-file reading NOT done (see Files left).

### MEDIA 1 — Plaintext retry also fires when certificate verification fails (pin / CA defeated)
crates/providers/sqlserver/src/driver.rs:607-629; vendor/tiberius/src/client/connection.rs:458-466.
`TlsHandshake` wraps every TLS error, including certificate rejection by `server_certificate_check`
(pinned SHA-256 fingerprint, provider.rs:333) or by `trust_cert_ca` (CA file, provider.rs:328).
With Encrypt off, a host presenting the wrong certificate makes connect_tds retry with
`EncryptionLevel::NotSupported`, and the login packet (SQL login + password) goes in clear to the very
endpoint that just failed identity verification. The user's explicit pin/CA is silently overridden.
Fix: own the rule in one place — only allow the fallback when no identity check was configured
(no fingerprint, no CA file, no client cert), or have the patched tiberius distinguish
"protocol/cipher refused" from "certificate rejected" (e.g. `TlsHandshake { certificate_rejected }`)
and never fall back on the latter. Add a unit test next to
`plaintext_fallback_only_when_encryption_is_off_and_not_required`.

### BASSA 1 — Silent downgrade: the user is never told the session is unencrypted
driver.rs:610 only emits `tracing::warn!`. The connection then runs fully in plaintext (password
included) with no visible sign. Fix: return a flag from connect_tds and surface a localized notice
(status bar / connection info, all 5 locale files), or a per-connection "allow plaintext fallback" option.

## Checked, no problem
- Fallback limited to Encrypt=Off and server not ENCRYPT_REQ; Required never falls back (test covers).
- Retry restarts from the original host, so Azure routing is redone; whole retry stays inside CONNECT_TIMEOUT (driver.rs:117).
- Logged error text is the TLS/IO message only; no credentials in tracing or GgsError technical text.
- Against an active MITM, Off was already downgradable via a NOT_SUP prelogin answer; finding MEDIA 1 is about
  defeating an explicitly configured pin/CA, which that path does not bypass... (the NOT_SUP path also skips TLS,
  so the pin is likewise unenforced there — same fix should make pin/CA imply at least a TLS login).
- unwrap/expect/panic/[0] hits in both crates are all in #[cfg(test)] code.

## Files read
sqlserver/src/driver.rs (connect path 600-660, errors 1235-1270), sqlserver/src/provider.rs (280-340),
vendored tiberius connection.rs (120-175, 430-480), pre_login.rs (60-90); grep sweeps of all files.

## Files left (not read in full)
postgresql/src: catalog.rs, ddl.rs, dialect.rs, driver.rs, errors.rs, lib.rs, listener.rs, params.rs, plan.rs,
scripter.rs, tls.rs, util.rs, value.rs.
sqlserver/src: catalog.rs, credentials.rs, ddl.rs, dialect.rs, driver.rs (rest), lib.rs, plan.rs, provider.rs (rest),
scripter.rs, tap.rs, util.rs, values.rs.

## Resolution

Fixed with tests: a configured CA file, fingerprint or client certificate requires TLS for the login (Config::requires_tls_login), a rejected certificate is told apart and never falls back (GGS-MSSQL-0008), a server without TLS is refused when identity is checked (GGS-MSSQL-0009); a forcing server is recognised from REQ or ON; a plaintext login shows a 'Connection not secure' notice. The rest of PostgreSQL and SQL Server carries over.
