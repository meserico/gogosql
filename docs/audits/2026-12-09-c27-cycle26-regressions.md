# Audit: Data and transfer: regressions from cycle 26 (cycle 27)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 27: regression audit of cycle 26 (c920170..babc671, crates)

## Summary: 1 alta, 2 media, 3 bassa

### [ALTA] "Copy user" folds the source account but every other users-dialog statement quotes it as typed: roles of the wrong account are copied
`crates/gogosql-data/src/admin.rs` `role_memberships_query` (PostgreSql/Oracle arms, `folded(account)`), vs `EngineAdmin::grantee` (`d.quote_identifier(grantee.trim())`, ~2812) and `crates/gogosql-ui/src/admin/users.rs:763-771` (the source picker fills `self.role` with the stored name from the catalogue).
The cycle-26 fix folds an unquoted source name through `IdentifierRules::stored`, but the dialog writes every name it creates/grants quoted (`quote_identifier` does not fold), and the "…" picker inserts names exactly as the catalogue stores them. So:
- PostgreSQL: the list shows `Bob` (created by this dialog, quoted). Picking it as the "Copy user" source reads the roles of `bob`. If `bob` exists, the new user receives `bob`'s roles (privilege leak); otherwise it silently gets none.
- Oracle: a user created here as `app` is stored lowercase `app`; the source `app` folds to `APP` → wrong/no account; and the own-roles fallback compares `SELECT USER` against the folded name, so it also misses.
Fix: one rule for account names in the users dialog. Either treat what is typed/picked as the stored name everywhere (drop the folding in the reader, matching `grantee`), or fold everywhere (grantee and reader both via `IdentifierRules::stored`, the picker inserting quoted names when folding would change them). Add a test with a mixed-case PG account picked from the list.

### [MEDIA] may_share_database misses the same MySQL/MariaDB server reached with another default database: a destructive copy can hit the source
`crates/gogosql-abstractions/src/connection.rs` `may_share_database` (`"Database"` in `ENDPOINT_PARAMETERS`), used by `crates/gogosql-transfer/src/db_copy.rs` `copies_into_source`.
On MySQL/MariaDB the `Database` parameter is only the default schema; one server reaches all of them. Profile A (`Host=db, Database=shop`) and profile B (`Host=db, Database=crm`): copying `shop.orders` from A to B with target schema `shop`, name `orders`, and "drop/empty target" writes into the source table, but `may_share_database` returns false at the `Database` mismatch, so the guard is skipped and Run stays enabled.
Fix: let the provider say which parameters identify the database vs only a default (e.g. skip `Database` for the MySQL provider and compare against the source table's schema instead); add a unit test with two MySQL profiles differing only in `Database`.

### [MEDIA] Endpoint match has no common key between equivalent spellings: false negatives (Oracle TNS vs host/service, ODBC DSN vs connection string, SQLite relative paths, shared-cache memory)
`crates/gogosql-abstractions/src/connection.rs` `may_share_database` / `is_private_memory` / `normal_path`.
Two profiles reaching one database with different parameter sets share no non-empty key, so `any` stays false and the answer is "different": Oracle `TnsAlias=PROD` vs `Host=dbhost, ServiceName=PROD`; ODBC `Dsn=Shop` vs `ConnectionString=DSN=Shop;…`; SQLite `./data/a.db` vs `/home/u/proj/data/a.db` (lexical only); SQLite `file::memory:?cache=shared` (shared across connections of the process) treated as private. Each lets a copy into the source table through. The doc comment claims "conservative", but disjoint keys resolve to the non-conservative answer.
Fix: when both sides are the same engine and the endpoint cannot be compared (disjoint keys, relative path, shared-cache URI), answer "may share" (conservative) or resolve on the background thread (canonicalize paths, parse DSN out of the connection string); only answer false on a positive mismatch.

### [BASSA] Oracle: unqualified copy between two users of one service is always refused
`crates/gogosql-transfer/src/db_copy.rs` `session_default_schema` / `names_source`.
On Oracle an unqualified name lands in the connected user's schema, but with no `DefaultSchema` set the default is `None`, so `same_schema` is "unknown → same" and copying `SCOTT.ORDERS` to profile `HR` (same host/service) as `ORDERS` disables Run though it is a legitimate copy. Fix: for Oracle fall back to the profile's user name folded by `IdentifierRules` (likewise PostgreSQL can assume `public` only if no search_path is set; leave unknown there).

### [BASSA] Oracle own-roles fallback leaks a raw error instead of GGS-ADM-0201
`crates/gogosql-data/src/admin.rs` `read_role_memberships`: `c.query_strings(own.current_user, &[])?` and the final `return c.query_strings(&own.query, &[])` propagate driver errors unwrapped, so the user sees a raw ORA error rather than the documented `GGS-ADM-0201` reason. Fix: map non-cancel errors of both fallback statements through `role_memberships_unreadable`.

### [BASSA] Over-long doc comment line / misplaced doc comment
`crates/gogosql-ui/src/workspace/mod.rs:243` doc line exceeds 100 columns (rustfmt does not wrap it). `crates/gogosql-data/src/admin.rs`: the new `is_mariadb` + `RoleMembershipsQuery` block was inserted between `mysql_text_literal`'s doc comment ("A MySQL text literal that reads the same…") and the function, so that doc now attaches to `is_mariadb` (two `///` paragraphs) and `mysql_text_literal` has none. Fix: move the block above the doc comment; wrap the line.

## Checked, no finding
- `AutoRefresh::review` per-run approval: blocks are evaluated on every run in `safety::review` regardless of the bypass; per-run keys include session id and statement texts, so a changed statement or new tile is asked about alone; the whole-run bypass key is consumed in the same call; set bounded (`MAX_APPROVED`), cleared on toggle/restart/refusal. No slip found.
- `line_diff` cancel: checked once per row, Err shown localized (`Compare_DiffFailed`); `order_only` limited to tables.
- `bookmark_names` tag: uses `masked_name` with the connection id; falls back to mask without id.
- `AssistantTool::add_schema`: only cancellation stops; note localized, cleared on new question.
- MariaDB `grant_role` / `roles_mapping` reader and MySQL `role_edges` reader quoting.

## Left unchecked
- Localization JSON values for the three new keys (only presence by diffstat), docs/features updates for cycle 26.

## Resolution

All 6 fixed: one account-name rule for the users dialog (picked names are exact through written_account, typed ones fold), with a live PostgreSQL test for "Bob" next to bob; may_share_database ignores MySQL/MariaDB database values and lets the typed schema or the new default_schema decide; profiles differ only when a parameter set on both sides differs, SQLite paths are normalised and shared-cache memory counts as shared; an Oracle target defaults to the profile's user; Oracle fallback failures map to GGS-ADM-0201; two doc comments fixed.
