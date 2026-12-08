# Audit: Transfer, SSH tunnel and plugins (cycle 11)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 11: transfer, tunnel, plugins

Scope read in full (Read/cat, every line): `crates/gogosql-transfer/src/` (lib, colors, copy,
endpoint, catalogue, registry, spool, saved, encoding, format, inference, text, db_copy 1-1003,
service 1-2538, formats/{mod, csv, excel, fixed_width, html, json 1-872, markdown, ods 1-977,
parquet 1-1050, sql_insert, xml}), `crates/gogosql-tunnel/src/` (lib 1-703, socks, ssh_config),
`crates/gogosql-plugins/src/` (lib, manifest, store, ui, host 1-1170). Not read in full (outside
the area, only the parts cited): `crates/gogosql-ui/src/workspace/plugins.rs` (lines 270-360,
718-800), `crates/gogosql-data/src/admin.rs` (truncate, identity_insert).

Cycle 7 fixes verified as holding: rejected-rows file (create_new, removed only when created),
Parquet zoned timestamps (UTC flag both ways), strict UTF-8/Latin-1 for CSV and fixed width, Excel
dates outside 1900-9999 as text, bounded measured fixed widths, typed ODS cells, 200-row type
sample from the import's own source, generic "drop and create" probe, HUGEINT/UBIGINT, History
sheet reserved, `first_rows` saturating, JSON/XML preview row limit, coded read-only refusal,
coded fixed-width width error, exact-name-first target column types, SSH `Include`, reserved
plugin id `plugins`. Two are incomplete (findings 4 and 11).

## Summary: 0 alta, 10 media, 7 bassa

### [MEDIA] Database copy truncates or drops the target before switching constraint checks off
`crates/gogosql-transfer/src/db_copy.rs:531` (prepare) vs `:565-643` (toggle off).
`run_prepare_statements` runs `TRUNCATE TABLE` / `DELETE FROM` (SQLite) / `DROP TABLE` first; the
"disable constraints" toggle is read and applied only afterwards. Scenario: copy into MySQL table
`customers`, mode Truncate, "disable constraints" ticked, `orders` references `customers`: the
TRUNCATE fails with ER 1701 (checks still on), although the option exists precisely for this; the
same for SQLite `DELETE FROM` with `foreign_keys = ON` and for Recreate's `DROP TABLE` on MySQL.
Fix: read the previous state and switch checks off before `run_prepare_statements`, and restore in
every exit path (one guard owning off/restore).

### [MEDIA] Script with data and database copy insert into generated, rowversion and ALWAYS-identity columns
`crates/gogosql-transfer/src/service.rs:2306-2308` (`SELECT * FROM {source}` → INSERT of every
column), `db_copy.rs:321-331` (only `computed_expression` filtered). The script's data section
writes INSERTs for computed/generated columns (SQL Server computed, PostgreSQL/MySQL `GENERATED
... STORED`), SQL Server `rowversion`, and `GENERATED ALWAYS AS IDENTITY` (PostgreSQL, Oracle), all
of which the engine refuses. The table design is already in hand (`table.definition`). Scenario:
"Structure and data" of a PostgreSQL table with `total numeric GENERATED ALWAYS AS (a*b) STORED`:
the script stops at the first INSERT ("cannot insert a non-DEFAULT value into column total").
Same-engine copy of a SQL Server table with a rowversion column fails the same way. Fix: build the
SELECT/INSERT column list from the definition, leaving computed and rowversion columns out, and
use `OVERRIDING SYSTEM VALUE` (PostgreSQL) or the engine's equivalent for ALWAYS identities; one
shared helper for copy and script.

### [MEDIA] Excel and Calc imports still load the whole sheet into memory (c1 "importers stream" fix incomplete)
`crates/gogosql-transfer/src/formats/excel.rs:214` (`worksheet_range` of the whole sheet),
`formats/ods.rs:463-507` (`read_rows` collects every row into `Vec<Vec<String>>`). Only the
preview stops early; a full import materializes the sheet (calamine `Data` per cell, or one
`String` per ODS cell, up to the 50M-cell/1 GiB budget). Scenario: importing a 1M-row x 30-column
xlsx needs several GB before the first row is inserted, on a 19 GB machine already running the
app. Fix: drive both readers incrementally (calamine `worksheet_cells_reader` handing rows as
they complete; ODS `read_rows` turned into a pull iterator over the XML) for import and preview
alike, so one code path owns the reading.

### [MEDIA] JSON import replaces invalid UTF-8 without a word (c7 strict-decoding fix incomplete)
`crates/gogosql-transfer/src/formats/json.rs:479` (`String::from_utf8_lossy(&self.value)` before
parsing); likewise Parquet text columns `formats/parquet.rs:865`, ODS attribute values
`formats/ods.rs:142`, XML original column names `formats/xml.rs:256`. Cycle 7 made CSV and fixed
width fail with GGS-TRF-0003 on bytes that are not UTF-8; a Latin-1 JSON file instead imports with
U+FFFD in place of every accented letter and reports success. Fix: decode strictly through
`encoding::decode` (with the record's byte offset) in all four places.

### [MEDIA] Parquet export rounds decimals into integer and boolean columns through f64
`crates/gogosql-transfer/src/formats/parquet.rs:158-163, 232, 236-239`. `accepts(Int64, Decimal)`
checks `d.parse::<f64>().fract() == 0`, and `to_i64` converts through f64. Scenario: an Oracle
`NUMBER(19)` column (kind Int, values delivered as `Value::Decimal`) holding
`9007199254740993` is written as `9007199254740992`; `"3.0000000000000001"` is accepted as an
integer and written as 3; `"1.0000000000000001"` passes as boolean `true`. Silent wrong values,
the case c3 meant to close. Fix: test and convert with `parse_decimal` / i128 (exact integer part,
all-zero fraction), never via f64.

### [MEDIA] SSH jump hosts are authenticated with the target host's password and key
`crates/gogosql-tunnel/src/lib.rs:637-643` (`through(..., &jump_hop, options)`),
`authenticate` at `:472-557`. Every hop uses the connection's `SshOptions` (auth method,
password, key file, passphrase). Scenario: password authentication to `db-gw` through bastion
`jump.example`: the db-gw password is sent to the bastion first (credential disclosure to another
host), and a bastion with different credentials cannot be used at all; docs/features/connections.md
describes jump hosts without saying so. Fix: a jump hop authenticates with agent / its
`IdentityFile`s (and its own credentials when the user gives them in new jump-host fields); the
target's password is never offered to a jump host. Tests and docs with it.

### [MEDIA] A plugin upgrade can run with its old consents and more permissions than reviewed
`crates/gogosql-plugins/src/store.rs:193-207` (module and manifest overwritten in place),
`:210-246` (only `register` disables it), `:143-158` (reload takes state by id alone).
`prepare_install` replaces `<id>.wasm`/`<id>.json` before the state is changed; if the app exits
or `save()` fails between the two, `plugins.json` still says enabled with the old consents, and the
next start loads the new module with them, whatever new permissions (e.g. `query`) it declares.
The same happens when a newer `<id>.wasm` is dropped into the folder by hand. Fix: store the
granted permission set in `PluginState`; on reload and register, a manifest asking for more than
was granted loads disabled with its consents dropped (the rule `register` states, owned in one
place).

### [MEDIA] A plugin run cannot be stopped, and its queries do not count against its budget
`crates/gogosql-plugins/src/host.rs:479-536` (`drive` has no cancellation), with
`crates/gogosql-ui/src/workspace/plugins.rs:744` (each plugin query runs with a fresh
`CancellationToken::new()`). The deadline is moved on by the time each query takes, and fuel only
counts guest instructions. Scenario: a plugin looping `query("SELECT ... big join")` keeps the
connection busy indefinitely, and a single slow query from a plugin cannot be stopped; the jobs
list has no Stop. Fix: a `CancellationToken` in `Invocation`, checked in `drive` before each resume
and passed to the query function; a Stop action (an `AppCommand`) on plugin jobs; optionally a cap
on queries per run.

### [MEDIA] User-visible transfer errors carry no code and no localization key
CLAUDE.md: "Errors carry a code (GGS-xxx-nnnn) and a localization key". Plain English
`GgsError::other` reaching the user: `saved.rs:471` ("The export's format is not available."),
`service.rs:370, 419, 592-594, 608-611, 628-630`, `db_copy.rs:602, 683, 693, 711-713`,
`copy.rs:116`, the format errors (`excel.rs:339-342, 380-382`, `parquet.rs:499-501, 931-933`,
`fixed_width.rs:168-170, 342-346`, `xml.rs:78-80`). Scenario: an Italian user replaying a saved
export whose format is gone, or an import with no mappable column, reads an English sentence with
no code. Fix: `GgsError::detailed` with GGS-TRF codes and keys in all five resource files.

### [MEDIA] Script object ordering scans every definition against every other
`crates/gogosql-transfer/src/service.rs:2012-2023` with `order_by_dependencies` `:2062-2104`.
`visit` calls `depends_on(index, other)` for all pairs, and each call is a substring scan of the
whole definition (`mentions`). Scenario: scripting a schema with 2,000 views of ~3 KB is 4M scans,
about 12 GB of text, minutes of CPU before the first byte is written. Fix: tokenize each
definition once into a set of lower-cased identifiers and build the dependency edges by hash
lookup of the object names (O(total text)).

### [BASSA] The rejected-rows file is still refused after the table was created and the "before" statements ran (c7 fix incomplete)
`crates/gogosql-transfer/src/service.rs:633-689`; the comment at `:598` claims every refusable check
comes first. `RejectedRowsFile::create` (GGS-TRF-0001/0002) runs after `CREATE TABLE` and after the
before-statements. Fix: check `same_file` and existence before creating the table; open the file
where it is now.

### [BASSA] `parse_time_span` accepts negative components
`crates/gogosql-transfer/src/text.rs:358-367`. `"00:-5:00"` or `"1.-3:00:00"` parse
(`h`/`m`/`s` are `i64` and only checked against the upper bound), giving a wrong interval instead
of leaving the text for the engine to refuse. Fix: parse the parts as unsigned.

### [BASSA] SQL INSERT export mixes line endings
`crates/gogosql-transfer/src/formats/sql_insert.rs:197` joins rows with `",\n    "` while the
rest uses `NEW_LINE`; on Windows the file mixes CRLF and LF. Fix: join with `NEW_LINE`.

### [BASSA] Markdown cells do not escape backslashes
`crates/gogosql-transfer/src/formats/markdown.rs:61-66`. A value `a\|b` becomes `a\\|b`, which
renders a backslash and then a cell break. Fix: escape `\` before `|`.

### [BASSA] Plugin manifest accepts Windows device names and duplicate ids
`crates/gogosql-plugins/src/manifest.rs:160-216`. An id `con` or `aux.tools` gives
`con.wasm` / `aux.tools.wasm`, which Windows treats as a device; duplicate command ids or export
format ids are not refused and collide in menus. Fix: reuse `saved::safe_file_stem`'s device rule
(move it to a shared place) and refuse duplicates.

### [BASSA] SOCKS5 CONNECT always sends the address as a domain name
`crates/gogosql-tunnel/src/socks.rs:50`. An IPv4/IPv6 literal goes as ATYP 3; strict proxies
refuse `::1` or `10.0.0.5` as a name. Fix: ATYP 1/4 for parsed IP literals.

### [BASSA] ODS sheet lookup is case-sensitive and parses content.xml twice when the name is absent
`crates/gogosql-transfer/src/formats/ods.rs:214, 471-480`. Excel's reader matches the sheet name
ignoring case, ODS exactly; with the default "Data" and a file whose sheet is "data", ODS reads the
first sheet after a full extra parse. Fix: compare ignoring case, and pick the sheet in one pass.

## Resolution

All 17 fixed: a constraint guard switches checks off before targets are emptied or dropped and restores them on every path; one insertable-columns rule (generated, rowversion, ALWAYS identity with OVERRIDING SYSTEM VALUE) for scripts and copies; Excel and Calc imports stream through a bounded row channel; one strict UTF-8 decoder for every importer; exact Parquet decimal conversion; SSH jump hosts use only their own credentials (new jump-host fields); plugin builds are fingerprinted and upgraded disabled-then-swapped; plugin runs are cancellable through the StopPluginRun command with query time counted; every transfer error has a GGS-TRF code; dependency ordering through a word index; all low findings fixed.
