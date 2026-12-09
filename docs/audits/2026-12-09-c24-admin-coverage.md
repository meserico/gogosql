# Audit: Administration: users, schema compare, scheduler, coverage pass (cycle 24)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 24 audit: crates/gogosql-ui/src/admin (coverage pass)

## Summary: 0 alta, 2 media, 6 bassa

### Coverage
Read completely: users.rs (1-827), explorer_menu.rs (1-1252), script_stream.rs (1-396), terminal.rs (1-129),
backup.rs (1-675), scheduler.rs (1-1268), schema_compare.rs (1-2394; non-test code complete, tests 2395-2802 not read).
NOT read (left for the next pass): schema_compare.rs tests 2395-2802, data_compare.rs (947), data_compare/script.rs (98),
apply_sql.rs (1068), package_editor.rs (346), fake_data.rs (892), multi_query.rs (548), transfer.rs (615), jobs.rs (571),
er_export.rs (404), docs.rs (341), mod.rs (53).
Checked against docs/audits (c23 workspace-admin): nothing below repeats a fixed item.

### [MEDIA] "Copy user" grants the source account itself, not its roles
`crates/gogosql-ui/src/admin/users.rs:500-510` (+ `crates/gogosql-data/src/admin.rs:2386-2398`)
The doc (`docs/features/administration.md:107`, "copies roles from another account") and the comment say the new login
gets the source's role memberships, but the code runs `grant_role(source, new)`, i.e. it grants the *source account as a
role*. SQL Server: `ALTER ROLE [alice] ADD MEMBER [bob]` fails (a login/user is not a database role). Oracle: `GRANT alice TO bob`
fails (alice is a user, not a role). PostgreSQL: bob becomes a member of alice and inherits *everything* alice holds,
including ownership rights on alice's objects and `SET ROLE alice`: far more than "copy the roles" (privilege escalation the
user did not ask for). MySQL 8: grants alice's account as a role, same over-grant.
Fix: read the source's role memberships per engine (a `role_memberships_query` on `ObjectAdmin`, background read like
the account list) and emit one `grant_role(role, new)` per role; add a test per engine of the generated statements.

### [MEDIA] "Ignore collation" removes the punctuation glued to the collation name
`crates/gogosql-ui/src/admin/schema_compare.rs:185-208`
`strip_collation` drops the whole whitespace-delimited token after `COLLATE`, so `a text COLLATE "C",` loses the comma and
`... COLLATE "C")` loses the parenthesis. Comparing a view/routine/materialized view whose source has
`(a text COLLATE "C", b int)` against a target `(a text, b int)` normalizes to `(a text b int)` vs `(a text, b int)`: shown
Different with the option on, and its drop+create is checked into the migration script. The existing test only covers a
name followed by whitespace.
Fix: end the name at whitespace or at `,` `)` `;` outside its quotes (quoted names may contain them); test the comma and
parenthesis cases.

### [BASSA] Scheduler caches keyed on the number of saved connections miss a rename
`crates/gogosql-ui/src/admin/scheduler.rs:707-711` and `:1064-1066`
The Task Center rows (`describe` writes connection names) and the editor's connection list are rebuilt only when the
scheduler version, privacy mode or `saved_connections.len()` changes. Renaming a saved connection keeps the old name in
"Backup of X"/"Script on X" and in the editor combo until another change. Fix: key on a connections version counter
(or a hash of ids+names) kept by the connection store.

### [BASSA] Object lists split on every comma, quoted names included
`crates/gogosql-ui/src/admin/users.rs:149, 356-360, 378-382, 478-483`
`grant_on` joins the qualified names with ", " and every reader splits on `,`; a table quoted as `"s"."a,b"` becomes two
broken objects in the GRANT, `grants_target` sees two objects (no column grants shown) and `problem` says "one table only".
Fix: one quote-aware list splitter (the `split_name` reader already knows the quotes) used by all four places.

### [BASSA] Compare from a DDL file lists excluded tables as unreadable
`crates/gogosql-ui/src/admin/schema_compare.rs:497-505`
`compare_file` passes `collect_tables(...)` to `definitions` without the exclusion filter `compare_live_with` applies
(`kept`), so a target table matching "Exclude" that cannot be read still shows as an Error row and in the unreadable count.
Fix: share the filtered collection between the two paths.

### [BASSA] The side-by-side diff runs an O(n*m) LCS on the UI thread
`crates/gogosql-ui/src/admin/schema_compare.rs:1367-1393, 1977-1996`
Selecting a row computes `line_diff` in the frame: up to 4,000,000 cells (a 16 MB `u32` table) plus one normalized
`String` per line; two 2,000-line routine bodies stall the frame noticeably. Fix: compute the selected view on a background
task (show a spinner), or use a linear-space diff (Myers) and a lower fallback limit.

### [BASSA] A migration script save chosen after the target changed is silently dropped
`crates/gogosql-ui/src/admin/schema_compare.rs:2022-2037`
If the Target box is changed (rows become stale) while the save dialog is open, the chosen path is ignored with no
message. Fix: capture the engine and the statements when the dialog is opened, or show `Compare_TargetChanged` as the error.

### [BASSA] A column-order-only "Different" table row has an enabled check box that does nothing
`crates/gogosql-ui/src/admin/schema_compare.rs:1665-1677` with `Row::syncable` (`:106`)
The row is Different with an empty script and `include = false`; the check box is enabled (`syncable`), ticking it adds no
statement and the Apply count does not move. Fix: make `syncable` require a non-empty script (or disable with a hover reason
"column order is kept").

### Earlier fixes checked
Scheduler load failure no longer wipes the file (persistence refuses the save while the file is unread); terminal password
stays in the environment / owner-only self-deleting script on macOS; `NativeCommand::display` masks env values; backup
`run_native` kills and reaps on error; script streaming keeps offsets/lines and carried DELIMITER correct with non-ASCII.

## Resolution

All 8 fixed: Copy user reads the source account's role memberships through the provider and grants those roles (disabled with a reason where an engine cannot list them), with live tests on four engines; strip_collation keeps punctuation; scheduler names follow the connection store revision; object lists split on quotes; Exclude applies to DDL-file compares; the line diff runs in the background; a path picked after the target changed is refused with a reason; order-only differences are disabled with a reason. Saved exports replace an entry with the same id.
