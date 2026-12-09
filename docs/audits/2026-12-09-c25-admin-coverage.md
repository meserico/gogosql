# Audit: Administration: data compare, apply SQL, fake data, transfer, coverage pass (cycle 25)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 1 alta, 3 media, 2 bassa

Files read completely (largest first): admin/apply_sql.rs (1068), admin/data_compare.rs (947), admin/fake_data.rs (892), admin/transfer.rs (615), admin/jobs.rs (571), admin/multi_query.rs (548), admin/er_export.rs (404), admin/package_editor.rs (346), admin/docs.rs (341), admin/data_compare/script.rs (98), admin/mod.rs (53). data_compare/sorted_rows.rs excluded as briefed. Nothing left unread.

Earlier fixes checked and found correct: compare dialogs apply to the compared target (`compared` / `stale` in data_compare.rs), multi-query goes through `safety::gate` per connection plus a read-only check, a script read for an older outcome is dropped on a new run (`self.reading = None` in `DataCompare::run`), package editor RunSignal / NotRun on close (Drop for ApplySql), secret scrubbing of partial quotes (`SecretMask::secrets`), equal numeric keys (`sorted_rows::same_value` also used for non-key values).

### [ALTA] Transfer data accepts the source connection as target: Truncate / Recreate destroy the source table before it is read
`crates/gogosql-ui/src/admin/transfer.rs:383-396` (target combo), `:231-287` (start); `crates/gogosql-transfer/src/db_copy.rs:405-438` (`prepare_statements`), `:343-371` (`plan_table`).
The drag-and-drop path refuses the tables' own connection (`same` check at transfer.rs:128-133), but the Target combo in the dialog lists every session except read-only ones, the source included. `plan_table` keeps the source name as `target_name`, and with the Target schema box empty `target_schema` is `None`, so the target table name is unqualified and resolves to the default schema, the schema the source table is in most of the time (`public`, `dbo`, `main`, the user's schema). The prepare step then runs on that same table before the source is streamed.
Scenario: right-click a table in `public` and choose Transfer data. Pick the same connection as Target, leave the schema empty, choose "Truncate" (or "Recreate") and press Run. The source table is emptied (or dropped and created again empty), then 0 rows are copied. The data is lost. On a Development connection nothing asks first.
Fix: one rule in the dialog. Leave the source session out of the combo, or disable it with a reason. If copies inside one connection must stay possible (into another schema), refuse Run whenever any included map's qualified target equals its source table on the same session, compared with the dialect's identifier rules. Add a kittest that selects the source as target and checks that Run is disabled.

### [MEDIA] Data compare: a sync script between 1 and 32 MiB is judged a structure change, so the target's rules can refuse it, while a larger one passes
`crates/gogosql-ui/src/admin/data_compare.rs:545-547` against `:555-568`; `crates/gogosql-ui/src/admin/apply_sql.rs:462-475`.
The spooled path (over `MAX_SCRIPT_BYTES`, 32 MiB) sets `.operation(Operation { data: true, .. })`. The `ForApply::Whole` path calls `ApplySql::new(target, …, sql)` without an operation. When that text is over `LARGE_SCRIPT_BYTES` (1 MiB), `ApplySql::new` turns it into a `large` script, and `operation_now` returns `structure: true, data: true` for any large script.
Scenario: a target connection whose rules block structure changes but allow data changes. A compare producing a 5 MiB INSERT/UPDATE script gets "Apply" refused as a structure change. The same compare with 40 MiB of changes is allowed. Small scripts are classified correctly by splitting.
Fix: set `.operation(Operation { data: true, ..Default::default() })` once for both arms. Build the dialog first and attach the operation in one place, instead of in the Spooled arm only.

### [MEDIA] Fake data: a foreign-key column that is also a key or unique gets random parent values, so the generated rows collide
`crates/gogosql-ui/src/admin/fake_data.rs:541-550, 579-588`.
When a column is filled from a parent tuple (`source = Some((k, i))`), that branch is taken before any uniqueness handling. `unique` and counting are ignored, and `picked[k]` is a random index with repetition.
Scenario: a junction table `order_items(order_id, product_id)` with `PRIMARY KEY(order_id, product_id)` and both columns as foreign keys, or a 1:1 child whose PK is also its FK. With 100 rows and a parent holding 50 keys, duplicates are almost certain. The INSERT script fails on the first duplicate key (stop on error) or loses rows ("continue after errors"). Junction tables are a common target for test data.
Fix: in `generate`, when a FK-fed column is unique (or part of the PK or a unique index), draw parent tuples without repetition. For a composite key, draw distinct combinations, for example by walking a shuffled index or the cartesian product of the FKs involved. Refuse with a coded error (like GGS-ADM-0103) when `count` exceeds the distinct tuples or combinations available. Add a unit test with a two-FK composite PK.

### [MEDIA] "Apply directly": an edited atomic script that fails half-way is treated as rolled back, so the explorer is not refreshed and `on_partial` is not sent
`crates/gogosql-ui/src/admin/apply_sql.rs:784-786, 813`, against `:621-623`.
`start` runs atomically only while the prepared text is unchanged (`self.atomic && prepared shown == self.sql`). An edited text runs as an ordinary script. The result handling uses `rolled_back = self.rollback_on_error || self.atomic`, the builder flag, not what actually ran. So after an edited atomic dialog fails with earlier statements committed, `partly_applied` is false: no `InvalidateExplorer`, no `after_partial`. The `Err` arm also skips `after_partial`.
Scenario: change a pg_cron job (the job editor sets `.atomic(true)`), edit the shown SQL in the apply dialog, and the second statement fails. The first statement (for example the unschedule) stayed applied, but the Jobs node and the caller's state still show the old job.
Fix: record when the run starts whether it really ran atomically (store the effective `atomic` next to `running`, or in `RunOutcome`), and use that value in both result arms.

### [BASSA] Spooled compare preview can stop part-way through a statement and then go on with the next kind
`crates/gogosql-ui/src/admin/data_compare.rs:397-403`; `data_compare/script.rs:70-85`.
`read_into_limited` trims a cut that falls inside a multi-byte character back to the last valid boundary, so `preview.len()` can end a few bytes below `PREVIEW_BYTES`. The loop's `preview.len() >= PREVIEW_BYTES` test then fails and the next part (updates or inserts) is appended right after a truncated statement. The preview is no longer a prefix of the script.
Scenario: deletes with non-ASCII key text whose 64 KiB cut lands inside a character. The preview shows a partial DELETE followed directly by an `UPDATE …`.
Fix: make `read_into_limited` return whether it stopped early (room exhausted) and break on that, rather than comparing lengths.

### [BASSA] Fake data `unique_text` can repeat values in narrow columns after 4096 rows
`crates/gogosql-ui/src/admin/fake_data.rs:162-183, 150-158`.
When the column is narrower than the mark, only the last `limit` characters of `{token}{row:x}` are kept. The token is base 36 and can end in a hex digit, so the 3-hex-digit mark of one row plus the token's last character can equal the 4-hex-digit mark of a later row. Example with limit 4 and a token ending in `1`: row 0x234 gives `1234`, and row 0x1234 gives `1234` too.
Scenario: a `CHAR(4)` unique code column with more than 4096 generated rows can produce a duplicate.
Fix: when the column cannot hold the whole mark, use a fixed-width row number (zero-padded to what `limit` allows). Refuse a count that does not fit in that width, as `counted_max` does for numbers.

## Resolution

All 6 fixed: db_copy refuses a copy into its own source table (GGS-TRF-0038) on every path; data-compare scripts are classified by statement kind; fake data draws distinct parents for foreign-key keys, overlapping sets included, refusing with GGS-ADM-0110 when they run out; apply SQL decides 'rolled back' from how the run really went; previews keep whole statements; narrow unique text uses a fixed-width counter and refuses when full (GGS-ADM-0109).
