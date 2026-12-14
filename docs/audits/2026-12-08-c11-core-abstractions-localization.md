# Audit: Core, abstractions and localization, full read (cycle 11)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 11: gogosql-core, gogosql-localization, gogosql-abstractions (full read)

Files read completely with the Read tool (line ranges):

- gogosql-core/src: tasks.rs 1-400, 400-711; errors.rs 1-321; notifications.rs 1-267; paths.rs 1-114; logging.rs 1-91; clock.rs 1-51; lib.rs 1-24
- gogosql-localization/src: lib.rs 1-400, 400-540; format.rs 1-400, 400-503; plural.rs 1-99
- gogosql-abstractions/src: connection_options.rs 1-400, 400-631; connection.rs 1-394; execution.rs 1-400, 400-562; value.rs 1-400, 400-542; transfer.rs 1-472; design.rs 1-464; mcp_permissions.rs 1-325; extended_settings.rs 1-314; query.rs 1-312; tasks.rs 1-308; diagnostics.rs 1-225; splitter.rs 1-203; metadata.rs 1-197; settings.rs 1-137; plan.rs 1-85; notifications.rs 1-60; lib.rs 1-42
- resources/*.json checked with a script: all five files have the same 2628 keys, no duplicates, no empty values, placeholder indices `{n}` match English in every language, no unbalanced braces. Five values hold literal braces (`{table}`, `${name}`, `{call …}`): all are shown with `t()` only, so they are fine today.

Earlier fixes checked: lock-free lookups (OK), I/O error kinds (OK), single boolean reader for connection options (OK, but see the last finding), plural `#` grouping (OK), run_count/runs agreement (OK), ODBC connection-string masking (incomplete, first finding).

## Summary: 0 alta, 2 media, 8 bassa

### [MEDIA] Connection-string masking leaks part of a password that contains `}}`
`crates/gogosql-abstractions/src/connection.rs:111-118`

`mask_connection_string` ends a braced value at the first `}` and then at the next `;`. ODBC writes a `}` inside a braced value as `}}`. For `PWD={ab}};cd};UID=u` (password `ab};cd`) the masked span is `{ab}}`; scanning resumes at `cd};UID=u`, whose key `cd};UID` is not secret, so the `Debug` output (the logs) reads `PWD=***;cd};UID=u` and shows the end of the password. The cycle-6 fix covered only the simple braced case.

Fix: scan the braced value with the ODBC rule (`}}` is a literal `}`, a single `}` closes it) and add a test with `}}` and `;` inside the password.

### [MEDIA] An imported settings file can turn on the assistant, schema sending and auto-run without being held back
`crates/gogosql-abstractions/src/settings.rs:78-99` (`GuardedSetting::differs` / `copy`)

`AssistantAddress` guards only `ai.base_url` and `ai.provider`. `ai.enabled`, `ai.send_schema` (table and column names sent with every question) and `ai.auto_run_reads` (generated statements run without asking) are applied silently by an import. A shared settings file can therefore start sending the user's schema to the AI provider and let generated statements run, and nothing is listed for the user to decide. `remember_passwords` is also not guarded.

Fix: guard `ai.enabled`, `ai.send_schema` and `ai.auto_run_reads` (a new `GuardedSetting::Assistant`, or extend the existing one), with label keys in all five files, and decide the same for `remember_passwords`. Extend the import test.

### [BASSA] Composite formatter: `D`/`X` on a value they cannot format print the letter, custom patterns misread literal text, and most of the engine is unused
`crates/gogosql-localization/src/format.rs:247-274, 349-356`

- `{0:D}` with `1.5` and `{0:X}` with `-1` fall through to `custom(number, "D")`. That pattern has no digit placeholder, so the output is the literal `D` or `X` instead of the value.
- `custom` finds the end of the numeric core with `rfind` over `0 # . ,`, so a comma or dot in the trailing text (`0 rows, done`) is taken as part of the core and the text between is lost.
- The string tables use only `{n:N0}` and `{n:N2}`, and `format_composite` has no other caller. `D`, `X`, `P`, `G`, custom patterns and alignment (about 200 lines) exist only for their own tests.

Fix: per rule 5, drop what is unused (keep `N`, `F`, plural), or else return the argument unchanged when a standard specifier does not apply and limit the core to a contiguous run of placeholders.

### [BASSA] A plural `#` with a fractional count keeps the invariant `.`
`crates/gogosql-localization/src/format.rs:116-122`

Only an integer count goes through `N0`. Any other count is written raw, so `1.5` stays `1.5` in it/es/fr/de where `1,5` is expected. Fix: format a fractional count with the culture's decimal separator (`format_value(count, "G", culture)`).

### [BASSA] `Grid_ValueBytes` in Italian neither groups nor pluralizes
`crates/gogosql-localization/resources/it.json` (`Grid_ValueBytes` = `{0} byte`)

The other four languages use `{0, plural, … {# …}}`, which groups the count. Italian prints `1234567 byte` where English prints `1,234,567 bytes`. Fix: `{0, plural, one {# byte} other {# byte}}`.

### [BASSA] An interval without months shows hours of 24 or more as days, so a re-typed value changes meaning
`crates/gogosql-abstractions/src/value.rs:300-303, 377-399`

`Display` turns `days/micros` into one total and writes `d.hh:mm:ss`. A PostgreSQL `'25:00:00'` (0 days, 25 h) shows as `1.01:00:00`, and `Interval::parse` reads that back as 1 day + 1 h. PostgreSQL keeps these apart: they differ across a DST change. A cell edited or pasted from what the grid showed, or a text export read back by an import, writes a different value. Fix: when `days` and `micros` do not fit the clock form exactly (micros ≥ 24 h, or the two signs differ), write `to_words()` as is already done with months. Add a round-trip test for `Interval::new(0, 0, 25h)`.

### [BASSA] The SSH host-key policy fails open on any spelling other than `Strict`
`crates/gogosql-abstractions/src/connection_options.rs:322-323`

`accept_new_host_keys = parameter != "Strict"` is case-sensitive, so `strict` or `STRICT` in a hand-edited or imported connections file quietly means AcceptNew. Fix: compare with `eq_ignore_ascii_case` (an enum with its own `parse`, like the other options, is better).

### [BASSA] `FormatOptions::flag` is a second boolean reader
`crates/gogosql-abstractions/src/transfer.rs:134-144`

It repeats the spellings of `connection_options::parse_bool`, which cycle 6 made the single reader. Fix: call `crate::connection_options::parse_bool(v).unwrap_or(fallback)`.

### [BASSA] The template test checks only plural values
`crates/gogosql-localization/src/lib.rs:251-264`

`every_template_is_well_formed` formats only values containing `, plural,`. A plain value with a stray `{`/`}` or a literal `{table}` makes `trf` silently return the raw template. Fix: format every value that has a `{n}` placeholder, and assert that values with literal braces are never passed to `trf`/`tf` (or require them escaped as `{{ }}`).

### [BASSA] Garbled doc comment on the data folder
`crates/gogosql-core/src/paths.rs:9-10`

"…the XDG folder on every Unix, not to `~/Library/Application Support`." The sentence is broken and the line is over-long. Fix: rewrite it (macOS also uses `~/.config/GoGoSql`, not `~/Library/Application Support`).

## Checked and found correct

- Task scheduler: state, slot and condvar ordering. `try_take` cannot see a finished state before the result is stored, and `wait` cannot miss the notify.
- Bounded completed history (100), throttled progress wakes, panic capture, a failure to spawn the thread reported as a fault.
- `CancellationToken`: `on_cancel` and `cancel` lose nothing under a race. A child unregisters from its parent on drop with no deadlock, because the parent takes its callbacks out before running them.
- Notification centre: capacity trim keeps the unread count right, snapshot invalidation is safe, toasts nobody drained stay bounded.
- Error chain: the lock is snapshotted before translators run, and classification uses the I/O kind, never the text.
- `strip_check`/`encloses` stay on character boundaries. `parse_hex_color`, `parse_version`, base64 padding and `parse_clock_span` cannot panic on any input.
- `ExecutionRequest::segments` clamps overlapping repeats. MCP power bits are distinct, and `GENERAL` covers bits 0-18.
- Plural categories match CLDR for the five cultures.

## Resolution

All 10 fixed: one ODBC-rule connection-string reader shared by masking and the ODBC provider, so `}}` never leaks a password fragment; the assistant settings and remember-passwords are guarded on import, and a test fails when a settings field is not classified; the formatter reduced to the formats in use; culture separator in plural counts; intervals shown only in a form that reads back exactly; case-insensitive host-key policy; one boolean reader; stronger template tests.
