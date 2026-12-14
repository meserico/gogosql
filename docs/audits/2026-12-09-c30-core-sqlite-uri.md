# Audit: Core: SQLite URI query keys (cycle 30)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 0 alta, 1 media, 1 bassa

Scope covered: regression review of `git show ef109fc -- crates` (SqliteUri parser in
crates/gogosql-abstractions/src/connection.rs, its use in crates/providers/sqlite/src/lib.rs).
The full read of the four crates was NOT done (see Files left).

### MEDIA-1 SqliteUri reads query keys case-insensitively; SQLite does not
crates/gogosql-abstractions/src/connection.rs:510 (`key.eq_ignore_ascii_case(name)`).
SQLite's URI parser (sqlite3ParseUri) matches the `vfs`, `mode` and `cache` keys with an exact,
case-sensitive compare; an unknown key such as `MODE` is ignored and handed to the VFS. So
`file:data/a.db?MODE=memory` opens the FILE data/a.db, but `SqliteUri::parse` says
`memory = true, shared = false`. Effects:
- `is_private_memory_source` (providers/sqlite/src/lib.rs:117) returns true ->
  `database_is_per_connection` true -> `may_share_database(.., per_connection=true)` returns
  false against a profile on `data/a.db`, so the same-database copy guard is bypassed
  (copy source and target are the same file; the guard believes they cannot meet).
- `normal_path` returns `memory:data/a.db` even with per_connection false, same false negative.
The same holds for value case: SQLite compares `memory`/`shared`/`memdb` exactly too (a wrong
case value makes the open fail with "no such access mode"/"no such cache mode"/"no such vfs",
so values are less dangerous, but reading them case-insensitively is still wrong).
Fix: compare keys and values with `==` in `SqliteUri::parse` (one place owns it now), and add
test cases `?MODE=memory` -> not memory, `?vfs=MEMDB` -> not memory. Note the existing test
`file:x?vfs=MEMDB` asserts `memory`, which encodes the wrong behaviour; update it.

### BASSA-1 Query keys are not percent-decoded
connection.rs:507-511: values go through `percent_decode`, keys do not. SQLite decodes `%XX`
in the whole query (keys too), so `file:a.db?mo%64e=memory` is in-memory for SQLite but a file
for the parser. Failure direction is conservative (guard over-refuses: treated as file a.db),
so only cosmetic/consistency. Fix: decode the key before comparing.

## Checked, no problem
- Scheme `file:` now case-sensitive: matches SQLite (memcmp).
- `#` stripped before `?` split; `file:///C:/x.db` drive handling preserved; `localhost`
  authority dropped; malformed `%` kept; invalid UTF-8 -> U+FFFD, no panic (slicing uses
  `find('/')` byte index on ASCII `/`, char-boundary safe).
- memdb shared rule (`/`-prefixed name) matches SQLite's memdb VFS.
- Provider `is_private_memory_source` empty / `:memory:` paths kept; behaviour otherwise
  equivalent to the removed code except the intended memdb addition.

## Files read
- git diff ef109fc (connection.rs parser + tests, sqlite/src/lib.rs)
- crates/gogosql-abstractions/src/connection.rs:340-560
- crates/providers/sqlite/src/lib.rs:95-160

## Files left (not read in full; out of budget this run)
All other files under crates/gogosql-abstractions/src, crates/gogosql-core/src,
crates/gogosql-localization/src, crates/gogosql-persistence/src (~13k lines), notably
persistence/secrets.rs, connections.rs, workspace.rs, query_history.rs, json.rs,
core/tasks.rs, errors.rs, localization/lib.rs, format.rs, abstractions/execution.rs,
connection_options.rs, value.rs, transfer.rs. Re-dispatch for these.

## Resolution

Fixed: SqliteUri compares query keys and values exactly and percent-decodes keys, as SQLite does; the wrong vfs=MEMDB test now uses vfs=memdb, with tests for MODE=memory, mo%64e=memory and repeated keys.
