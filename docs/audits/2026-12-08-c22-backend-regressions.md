# Audit: Data, transfer and plugins: regressions from cycles 20 and 21 (cycle 22)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 22: regression audit of cycles 20-21 outside gogosql-ui

## Summary: 1 alta, 1 media, 2 bassa

### [ALTA] Oracle ACL hint grants the callback host, but the probe still tests 127.0.0.1, so readiness never clears
`crates/gogosql-data/src/debugger/oracle.rs:352` (probe gets `callback_host`), `:303-308` (hint), `:397-400` (probe)

Cycle 21 narrowed the hint from `host => '*'` to `host => '<callback_host>'` (the client address from `target_identity`, for example `10.0.0.5`). The readiness probe that decides whether the ACL is missing still runs `DBMS_DEBUG_JDWP.CONNECT_TCP('127.0.0.1', 1)`. Failure scenario: a remote Oracle server with no jdwp ACE. Readiness shows "Debugger_OracleNoAcl" with the new hint. The DBA runs it, which grants jdwp to 10.0.0.5 only. The probe connects to 127.0.0.1 again, still gets ORA-24247, and readiness stays NoAcl, so debugging can never start. The old `'*'` hint covered 127.0.0.1, so this is a regression. The unit test checks only the hint text.
Fix: probe with the same host as the hint and the real `CONNECT_TCP` (`sql_literal(&p.callback_host)` against a closed port), so one value is the single source for probe, hint and run. Add a test that the probe statement names `callback_host`.

### [MEDIA] error_codes_are_unique misses most codes: only `Error_` keys count for the helper and nearest-literal forms
`crates/gogosql-core/tests/error_codes_are_unique.rs:48-52` (`is_key`), `:66-95`

`is_key` accepts only literals starting with `Error_`. `ErrorDetail::new(..)` chains are read whatever the key, but the helper forms `helper("Key","GGS-…")` and `helper("GGS-…","Key")` and the nearest-literal fallback are not. `crates/gogosql-data/src/errors.rs` builds all its about 50 codes as `error("DataError_…", "GGS-SES-…")`. About 30 more pairs use `Debugger_`, `Admin_`, `Schedule_`, `Settings_`, `Assistant_`… keys. `pairs` drops all of them silently ("no key in reach"). Two more gaps:
- codes stored in a const (`diagnostics.rs:124 STATEMENT_FAILED_CODE = "GGS-DB-0002"`) are never paired;
- the statement cut at the last `{` also cuts inside format literals (`.arg(format!("{x}"))` before `.code(..)`), so the chain's key is lost.

Failure scenario: two `DataError_*` helpers given the same `GGS-SES-nnnn` pass the test.
Fix: take as a key any identifier-like literal (`[A-Za-z]+_[A-Za-z0-9_]+`) that exists in `en.json` (load the keys once). Also treat a code literal with no key in reach as a failure unless it is on an allow-list of comparisons and consts, and skip `{` inside string literals when finding the statement start. Add test cases for `error("DataError_X", "GGS-…")` and for a format literal.

### [BASSA] Emulated T-SQL debugger: FETCH leaves @@ROWCOUNT at the OPEN's row count
`crates/gogosql-data/src/debugger/emulated/mod.rs:1011-1078` (Op::Open runs the cursor query through `exec`, which is tracked; Op::Fetch never touches `run.scope`)

In T-SQL, FETCH sets `@@ROWCOUNT` (1 when a row was fetched, 0 at the end). Here OPEN records the cursor SELECT's row count (for example 500), and FETCH emulated from memory leaves it there. A routine with `FETCH NEXT … INTO …; IF @@ROWCOUNT = 0 BREAK` never breaks in the debugger, so it does different work than on the server, which is the thing ScopeState was added to prevent.
Fix: in Op::Fetch set `self.run.scope.rowcount = 1` or `0`. Decide what OPEN should leave and run its query untracked if it should not change the scope. Add a test next to the other ScopeState tests.

### [BASSA] ScopeState::substitute rewrites the function names inside string literals and comments
`crates/gogosql-data/src/debugger/emulated/mod.rs:727-740` (blind `replace_ci` for `@@ROWCOUNT`, `ROWCOUNT_BIG()`, `@@ERROR`, `SCOPE_IDENTITY()`, and the older `@@FETCH_STATUS`)

`PRINT 'check @@ERROR'` prints `check (0)` in the debugger. `INSERT INTO log VALUES ('SCOPE_IDENTITY() was …')` stores the rewritten text. Also `ROWCOUNT_BIG ( )` written with spaces is not replaced and then answers for the wrong batch.
Fix: substitute on the tokens from `parse::tokenize`, skipping string and comment tokens and matching `ROWCOUNT_BIG`/`SCOPE_IDENTITY` followed by `(` `)` tokens.

## Checked, no finding
- `execute_counted` default (`own_count`, last Affected) and the SQL Server override (`; SELECT CAST(@@ROWCOUNT AS bigint)`, last row set), and how writer.rs uses them.
- Password command process groups: `process_group(0)` with `kill -KILL -- -pid` and `taskkill /T`, a bounded wait for the output pipes, the cancel path.
- Bounded debugger outcomes (`keep_rows`: no underflow, set and row caps, dropped-row note; MessageLog). `routine_readings`/`locate`, `parse_call` OUTPUT, the MySQL `--` comment rule, quoted names with doubled quotes.
- JDWP: reply timeouts, no limit while waiting for a stop, cancel honoured after accept.
- ZIP streaming: `ArchiveEntry` adapter; the sink is dropped before `abort_file`, so nothing is written after the rewind; `Arc::try_unwrap`; truncation at the end of the central directory after `into_inner`.
- `write_script` per-table sink: dropped (flushed) inside the closure before `set_len`/seek. `TableData::plan` reads the insertable columns and probes identity columns.
- `pump_blocks`: committed-only progress, the writer's error first.
- `args_of`: negative scale, `MAX`; the precision is clamped later by `render_family`.
- ODS: the `<text:s>` budget charge; `paragraph` slices only at ASCII bytes, so it is UTF-8 safe.
- JSON non-object records; parquet Date32; XML attribute cache; markdown NULL.
- PluginError conversion; `read_text_prefix` (lossy, so a cut character is safe); `reserve_output` before the copy.
- SOCKS version checks; monitor's exclusion of its own session; the shared LIKE escaping (`like_contains`); schema completion.

## Not reviewed (context limit)
Next file to start from: `crates/gogosql-data/src/testing.rs`. Then:
- `crates/gogosql-abstractions/src/transfer.rs`
- `crates/gogosql-transfer/src/{catalogue.rs, errors.rs, format.rs, text.rs}`
- `crates/gogosql-transfer/src/formats/{csv,excel,fixed_width,html,sheet_stream}.rs`
- `crates/gogosql-plugins/src/{errors.rs (only partly read), manifest.rs, store.rs, ui.rs}`
- the `crates/gogosql-it/tests/*` changes, and the localization JSON diffs (not checked for the same key set in all five files)
- completion's `relation_columns`: the column order of the `Detail_Columns` table (name, type) across providers was not checked

## Resolution

All 4 fixed: the Oracle readiness probe and the ACL hint use the same callback host; the error-code uniqueness test reads Rust tokens, any localization key from en.json, codes held in constants and format strings; FETCH sets the emulated @@ROWCOUNT; scope-function substitution is token-aware.
