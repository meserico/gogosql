# Audit: Transfer, tunnels and plugins (cycle 15)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 15: transfer, tunnel, plugins

Scope: `wc -l` of the area is 16,720 lines. Read in full: `crates/gogosql-transfer/src/` service.rs
(1-2672), db_copy.rs (1-1233), insertable.rs, encoding.rs, errors.rs, saved.rs, spool.rs, copy.rs,
lib.rs, colors.rs, endpoint.rs, catalogue.rs, registry.rs, format.rs, text.rs, inference.rs,
formats/{mod, sheet_stream, excel, ods 1-1114, csv, fixed_width, json 1-898, parquet 1-1105,
sql_insert, xml, html, markdown}; `crates/gogosql-tunnel/src/` lib.rs (1-786), socks.rs,
ssh_config.rs (1-200). `crates/gogosql-plugins/src/` store.rs 1-420, host.rs 470-680 (drive,
hand_over, run_with_deadline, instantiate) plus a grep of host.rs/manifest.rs/ui.rs for
unwrap/index/casts. **Not read line by line**: ssh_config.rs 200-291 (include glob + tests),
store.rs 420-569 (tests), host.rs 1-470 and 680-1406, manifest.rs (368), ui.rs (271), lib.rs of
plugins. Outside the area: gogosql-data admin.rs `upsert` (2620-2660), session.rs 1065-1110,
oracle catalog.rs 365-412.

Cycle 11 fixes verified as holding: Excel/Calc imports stream through `SheetStream` (bounded
1024-row channel, reader thread stops when the source is dropped); strict UTF-8 (`encoding::decode`)
in CSV, fixed width, JSON records, ODS attributes, XML names, Parquet text; Parquet integer/boolean
decisions exact on digits (`to_unscaled`/`decimal_integer`); jump hosts use `jump_credentials`,
never the target's; plugin state bound to a SHA-256 fingerprint of module+manifest
(`PluginState::for_module`), store saved before files are swapped; plugin runs carry a
`CancellationToken` checked between fuel slices, before resumes and passed (as a child with a
deadline watchdog) to each query, with a per-run query cap. Also holding: constraint guard before
prepare, insertable columns for scripts/copies, coded transfer errors, token-based dependency
ordering, rejected-rows checks before DDL, unsigned time-span parts, markdown backslashes, SOCKS
ATYP 1/4, ODS case-insensitive one-pass sheet choice.

## Summary: 1 alta, 9 media, 9 bassa

### [ALTA] Oracle `NUMBER(*, s)` (every INTEGER column) is copied as SMALLINT
`crates/gogosql-transfer/src/db_copy.rs:104-112` (`args_of`), `:177-184`. The Oracle catalogue
spells INTEGER as `NUMBER(*, 0)` (`providers/oracle/src/catalog.rs:400`). `args_of` drops the
unparsable `*` with `filter_map`, so the arguments become `[0]` and `[p] if *p <= 4` maps it to
`TypeFamily::SmallInt`; `NUMBER(*, 2)` becomes `[2]`, also SmallInt, losing its fraction.
Scenario: copy an Oracle table with `id INTEGER` to PostgreSQL: target column `SMALLINT`, the
first id above 32767 fails the copy (MySQL non-strict clamps it silently); `price NUMBER(*,2)`
becomes an integer column and every cent is lost. Fix: parse arguments positionally (`*` ->
`None`, keep positions), map `NUMBER(*, 0)` to `Decimal(38,0)` and `NUMBER(*, s)` to
`Decimal(38, s)`; test both.

### [MEDIA] Upsert copy into a PostgreSQL ALWAYS identity fails; two upsert builders own the same rule
`db_copy.rs:784-790, 823-832` vs `:933-1041`; `gogosql-data/src/admin.rs:2626`. With upsert on,
`split_always_identities` keeps the ALWAYS identity column (PostgreSQL has the override clause) but
the row goes through `admin.upsert`, which never writes `OVERRIDING SYSTEM VALUE`: every row fails
"cannot insert a non-DEFAULT value into column id". Besides, `db_copy::upsert_sql` (import) and
`ObjectAdmin::upsert` (copy, data scripts) duplicate the per-engine INSERT/ON CONFLICT/MERGE
builder (CLAUDE.md rule 5). Fix: one upsert builder (in admin) taking columns, keys, values and the
optional overriding clause; copy and import both call it.

### [MEDIA] Import writes into generated, rowversion and ALWAYS identity columns
`service.rs:607-623` and `insert_statement` `:1849-1867`. The insertable-columns rule c11 added is
used by scripts and copies only. Importing a file exported from the same table (name mapping by
default) maps every column, including PostgreSQL `GENERATED ALWAYS AS IDENTITY`, computed columns
and SQL Server `rowversion`; the first INSERT fails. Fix: read the target definition (or the
always-identity probe and catalogue) in `import`, drop derived columns from the mappings (shown in
the wizard as not importable) and add the override clause, through `crate::insertable`.

### [MEDIA] Structure scripts put object and connection names into `--` comments unsanitized
`service.rs:2233` (`endpoint.descriptor().display_name`) and `:2243` (`name_of(&objects[*index])`).
The failure reason is stripped of line breaks, the name is not (sql_insert.rs:262 does strip its
titles). A quoted identifier may contain a newline: a view named `"x\nDROP TABLE orders;--"` that
the engine cannot script yields a comment line followed by an executable `DROP TABLE orders;` in a
script the user then runs. Fix: one `comment_text()` helper (strip CR/LF/U+2028) used for every
comment the script writer and the INSERT sink emit.

### [MEDIA] Calc import takes its header from a leading blank row and keeps leading blank columns
`formats/ods.rs:252-281` (empty rows held back, then emitted before the first data row),
`:474-478` (`first_row` = first row handed out), `:562-570`. A sheet whose first row is empty (a
title gap, common) has `first_row = []`: the columns are named `column1..n`, the real header becomes
a data row, and the empty row is skipped as the "header". Excel's reader starts at the first row and
column holding a value (`excel.rs:209-230`), so the same sheet imports differently from .xlsx and
.ods. Fix: drop empty rows before the first non-empty row in `OdsReader` (and offset by the first
non-empty column), matching the Excel bounds; test with a leading empty row and column.

### [MEDIA] Parquet reading holds a whole row group in memory and ignores the preview limit
`formats/parquet.rs:988-1026`, `open_source` `:65-79` ignores `context.row_limit`. Each row group
is decoded fully, column by column, then transposed into `Vec<DataRow>`. Files written by other
tools commonly have row groups of 1M+ rows: a 50-column group is several GB of `Value`s, and the
wizard's 50-row preview pays the same. Fix: read all column readers of a group in lockstep in
bounded steps (`READ_STEP_ROWS` or the batch size) producing rows as they go, and stop at
`row_limit`.

### [MEDIA] Every host of a ProxyJump chain gets the same jump credentials
`crates/gogosql-tunnel/src/lib.rs:455-460, 691-696`. `jump_credentials` is one value for all
jumps: with `ProxyJump a,b` and password authentication, a's password is sent to b (credential
disclosure to another host, the case c11 closed for the target), and a chain whose hosts have
different passwords cannot work. Fix: password/key-file credentials apply only to the first jump
(or per-jump credentials in the descriptor); later hops use agent/IdentityFile only; doc and test.

### [MEDIA] Exact decimals stop at 29 digits: JSON import rounds through f64, Parquet export falls back to text
`text.rs:255-318` (`parse_decimal` limit of a 96-bit decimal), used by `formats/json.rs:314-323`
and `parquet.rs:191-219`. A JSON number with more than 29 significant or 28 fractional digits
(e.g. a PostgreSQL `numeric(38,0)` id from another tool) fails `parse_decimal` and becomes
`Value::Float`, silently rounded on import. On export, a `NUMERIC(38,x)` column with such values
cannot be `to_unscaled` although the Parquet column is precision 38, so the whole column turns to
text. Fix: an exact decimal parser up to 38 digits (i128) for these paths; keep longer JSON numbers
as `Value::Decimal` text, never f64.

### [MEDIA] Known limit: MySQL dialect re-read only after the batch
`crates/gogosql-data/src/session.rs:1079-1088` with `providers/mysql/src/lib.rs:321`.
`statement_changes_dialect` is checked over the batch text, and the dialect (time zone, sql_mode
such as ANSI_QUOTES / NO_BACKSLASH_ESCAPES) is read again only after `run_batch` returns. Later
statements of the same batch are formatted/parsed with the old dialect; a `SET time_zone` or
`SET sql_mode` executed inside a stored procedure, a prepared statement or `init_connect` is never
detected at all. Scenario: `SET time_zone='+09:00'; SELECT ts_col ...` in one run shows the second
result in the old zone; `CALL setup()` that sets `ANSI_QUOTES` leaves literal quoting wrong for the
session. Robust design: make the dialect state server-driven instead of text-driven: (1) read
`@@session.time_zone`, `@@session.sql_mode` (and `@@character_set_results`) with a cheap check
after **every statement** that the provider flags as possibly changing session state
(`SET`, `CALL`, `EXECUTE`, `USE`, `RESET`), not after the batch, re-binding the dialect before the
next statement; (2) better, use MySQL's session-state tracking (`session_track_system_variables =
time_zone,sql_mode` with `CLIENT_SESSION_TRACK`): the OK packet of any statement, including those
inside procedures, reports the change, and the driver adapter raises a "session variables changed"
event the session applies at once; (3) keep the dialect as an immutable snapshot per statement
(**State** pattern on the session), so formatting and result decoding always use the state current
at that statement. Tests: batch `SET time_zone; SELECT NOW()` and a procedure setting sql_mode.

### [MEDIA] CSV and fixed-width headers are not made unique
`formats/csv.rs:171-177`, `fixed_width.rs:182-194`. The sheet readers pass headers through
`unique_names`; CSV and fixed width keep duplicates and blanks as they are (an empty CSV header
stays `""`). A file with two `id` columns gives two mappings to the same target column (INSERT
names it twice, refused), and the mapping page keys columns by name. Fix: run every reader's
header through the one `unique_names` rule (blank -> `columnN`).

### [BASSA] CSV export accepts any delimiter
`csv.rs:246`. The reader refuses a non-ASCII delimiter; the writer takes any character, including
`"`, CR/LF or a letter, producing a file nothing reads back. Fix: validate in one place for both
(ASCII, not quote, not line break).

### [BASSA] Excel reader looks each header cell up linearly; `clip` allocates per cell
`excel.rs:231-241` (`header.iter().find` per column, O(width^2), 268M comparisons for a stray cell
at XFD), `:496-502` (`clip` counts chars and copies every string). Fix: index header by column
(Vec sized `width`), `clip` returning `Cow` and checking `len() <= MAX_CELL_TEXT` first.

### [BASSA] ODS expansion budget still applies now that sheets stream
`ods.rs:36-39, 263-277`. Rows are no longer held, yet a legitimate sheet storing 1M identical rows
x 60 cells by repeat count (60M cells) is refused with GGS-TRF-0020 though it streams in constant
memory. Fix: bound only per-row expansion (columns x bytes of one row), not the sheet total.

### [BASSA] Calc export does not check the sheet limits Excel's export enforces
`ods.rs:729-815`. More than 16,384 columns or 1,048,576 rows are written without error; Calc opens
the file truncated. Fix: share the limit check with `excel.rs:350-397`.

### [BASSA] JSON lone surrogates become U+FFFD silently
`json.rs:280`. Contradicts the strict-decoding rule. Fix: refuse with GGS-TRF-0031 naming the byte.

### [BASSA] Negative nanosecond timestamps truncate toward zero
`parquet.rs:732-738`. `value / -unit` rounds pre-1970 nanosecond values up by 1 µs. Fix:
`div_euclid`.

### [BASSA] Agent authentication of the target does not fall back to IdentityFiles
`tunnel/src/lib.rs:589-609`. Only jump hosts try `key_candidates` after the agent; the target with
an `IdentityFile` in `~/.ssh/config` and no agent fails, unlike OpenSSH. Fix: same fallback for
both roles.

### [BASSA] `SheetStream::schema` leaves the stream unfinished after "rows before columns"
`sheet_stream.rs:86-88`. `finished` is not set, so a later `read_batch` blocks on the reader. Fix:
set `finished = true`.

### [BASSA] Plugin state of a module that fails to load is lost at the next save
`plugins/src/store.rs:245-253`. `snapshot` writes only loaded plugins; a plugin listed in `broken`
(e.g. a sidecar manifest temporarily unreadable) loses its consents and export limit as soon as any
other plugin's state is saved. Fix: keep unmatched stored states in the snapshot.

## Resolution

All 19 fixed, plus the plugin files read in full afterwards: Oracle NUMBER(*,s) copied with its precision and scale; one upsert builder with OVERRIDING SYSTEM VALUE; imports skip derived columns; one sanitiser for script comments; Calc and Excel read the same header; Parquet streams in bounded steps; per-hop jump credentials; exact decimals beyond 29 digits; unique headers in every format; MySQL session-state tracking so the dialect follows SET and procedure changes per statement and after a cursor closes; stricter delimiters, sheet limits and JSON surrogates; plugin state of broken modules kept.
