# Audit: Data and transfer: regressions from cycles 23 to 25 (cycle 26)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 1 alta, 2 media, 2 bassa

Scope: `git diff b430e61 HEAD -- crates ':!crates/gogosql-ui'`. All five localization files share one key set (2792 keys each, symmetric difference 0). zeroize dependency wiring is fine. errors.rs GGS-TRF-0038 is fine.

### [ALTA] MariaDB: "Grant role" regressed and "Copy user" cannot read roles
`crates/gogosql-data/src/admin.rs:2397` (grant_role) and `:2417-2424` (role_memberships_query); engine mapping at `:118` (`"mysql" | "mariadb" => Self::MySql`).
- `grant_role` now emits `GRANT 'reader'@'%' TO 'bob'@'%'`. MariaDB roles have no host part (`CREATE ROLE 'x'` creates a hostless role, stored in `mysql.user` with `is_role='Y'`), so `'reader'@'%'` names a non-existent user/role and the GRANT fails. Before cycle 25 it was `GRANT 'reader' TO ...`, which worked on MariaDB. Regression for every Grant-role use on MariaDB, not only Copy user.
- `role_memberships_query` reads `mysql.role_edges`, a MySQL 8 table. MariaDB keeps memberships in `mysql.roles_mapping` (`User`, `Host`, `Role`); the query fails with "table doesn't exist", so Copy user on MariaDB always shows `Admin_User_CopyRolesFailed`.
- Not caught because `crates/gogosql-it/tests/mariadb.rs` has no role-copy test (only mysql.rs does).
Fix: give the admin a MariaDB flavour (server version / product read from the session, or a separate `Engine::MariaDb` in admin). MariaDB: `GRANT <quoted role> TO <account>` and `SELECT Role FROM mysql.roles_mapping WHERE User = .. AND Host = .. AND Admin_option IN ('N','Y') ORDER BY 1` (or `information_schema.APPLICABLE_ROLES` for current user only). Add `admin_copy_user_grants_the_source_roles` to mariadb.rs.

### [MEDIA] Oracle role read uses DBA view and does not fold the account name
`crates/gogosql-data/src/admin.rs:2429-2432`.
- `dba_role_privs` needs SELECT_CATALOG_ROLE/DBA; a user with only CREATE USER/GRANT ANY ROLE gets ORA-00942 and Copy user fails, though it could grant.
- `grantee = 'scott'` compares against stored upper-case `SCOTT`; an account typed in lower case (as Oracle itself accepts unquoted) reads zero roles and the dialog says "no roles" (`Admin_User_CopyNoRoles`), so the copy silently gets none. The IT test passes only because it uses `IT_COPY_SRC` in upper case.
Fix: fold unquoted names to upper case through the engine's `IdentifierRules` (strip quotes when quoted), and fall back to / prefer a view the grantor can read (e.g. try `dba_role_privs`, report a clear localized reason on ORA-00942). Same folding question applies to PostgreSQL (unquoted `Bob` is created as `bob`, but the query compares `'Bob'` literally) — fold per the dialect rules for both.

### [MEDIA] copies_into_source compares case-insensitively on case-sensitive engines
`crates/gogosql-transfer/src/db_copy.rs:700-708`.
`eq_ignore_ascii_case` on schema and name: on PostgreSQL (quoted identifiers), Oracle quoted names, SQLite/DuckDB are not, but PG `"Orders"` and `orders` are two distinct tables. Copying `public."Orders"` to `public.orders` on the same connection is refused by `copy_table` (GGS-TRF-0038) and Run is disabled in the dialog, blocking a legitimate copy. Conversely a case-sensitive MySQL (lower_case_table_names=0) has the same false positive.
Fix: compare through the dialect's identifier rules (fold unquoted per engine, exact for quoted/case-sensitive), in one helper used by `names_source`; extend the unit test with a PG mixed-case pair.

### [BASSA] Unqualified target assumed to land in the source schema
`crates/gogosql-transfer/src/db_copy.rs:701-702`.
With no target schema typed the check treats the target as the source schema. If the source table is in `archive` and the connection's default schema is `public`, copying `archive.orders` to unqualified `orders` writes to `public.orders`, yet it is refused. Conservative (no data loss) but blocks a valid copy. Fix: resolve the empty schema to the target session's current/default schema before comparing.

### [BASSA] Same database through two saved connections is not detected
`crates/gogosql-transfer/src/db_copy.rs:690`. Identity is `descriptor().id`; two connection profiles to the same server/database pass the check, and a Drop/Truncate-target copy empties the source before reading. Fix: also compare the engine plus normalized host/port/database (or database server identity read at connect) when ids differ.

### Left unchecked
gogosql-it test files read only as far as the role-copy scenario (common/mod.rs, mysql.rs, oracle.rs); postgres.rs and mssql.rs role tests not read line by line. SQL Server query (`N'..'` via standard_literal) and PG quoting verified correct; MySQL literal quoting via mysql_text_literal is injection-safe.

## Resolution

All 5 fixed: MariaDB grants bare role names and reads mysql.roles_mapping (MARIADB_FLAVOUR now in gogosql-sql), with a live test; role memberships are read through one per-engine helper, folding account names on Oracle and PostgreSQL, with an Oracle fallback to user_role_privs and GGS-ADM-0201 otherwise; copies_into_source compares under the target's identifier rules and its default schema; ConnectionDescriptor::may_share_database catches the same database behind two saved connections.
