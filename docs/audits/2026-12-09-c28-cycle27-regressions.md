# Audit: Regressions from cycle 27 (cycle 28)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 28: regression audit of cycle 27 (babc671..6718f73, crates)

## Summary: 0 alta, 2 media, 2 bassa

### [MEDIA] copies_into_source folds the profile's default-schema option, but the session applies it quoted (exact): mixed-case schema lets a destructive copy hit the source
`crates/gogosql-transfer/src/db_copy.rs:704-710` (with `crates/gogosql-abstractions/src/connection.rs` `default_schema`, `crates/gogosql-data/src/connection_setup.rs:265-269`).
`after_connect` runs `default_schema_sql(.., schema.trim(), quote_identifier)`: PostgreSQL `SET search_path TO "Archive"`, Oracle `ALTER SESSION SET CURRENT_SCHEMA = "hr"`, so the option is used **exactly**. `copies_into_source` instead maps every `default_schema()` through `rules.stored(..)`, folding `Archive` to `archive` (PG) or `hr` to `HR` (Oracle). The comment "The profile spells its default schema as the engine reads it unquoted" is wrong for the option.
Scenario: two PostgreSQL profiles of one database, target profile has Default schema `Archive`; copy `"Archive".orders` to target with no schema typed, name `orders`, "drop/empty target". `names_source(FOLD_LOWER, Some("archive"))` compares `archive` vs `Archive` case-sensitively: false, guard skipped, the source table is emptied/dropped while being read. Same on Oracle with a lower-case quoted schema option.
Fix: `default_schema` should say how each value is spelled: the option is exact (no fold); only the fallbacks that the engine reads unquoted (Oracle `Username`) are folded. E.g. return an enum/`(String, folds: bool)` or fold inside `default_schema` for the Username case only, and drop the blanket `rules.stored` in `copies_into_source`. Add a test with a mixed-case option.

### [MEDIA] SQLite `file:` URI and plain path to the same file are judged different databases
`crates/gogosql-abstractions/src/connection.rs:443-458` `normal_path` (used for `DataSource` in `may_share_database`).
The SQLite driver opens with `SQLITE_OPEN_URI` (`crates/providers/sqlite/src/driver.rs:55`), so `file:/data/a.db`, `file:///data/a.db`, `file:a.db?mode=rw` and `/data/a.db` / `a.db` all open the same file. `normal_path` treats `file:/data/a.db` as a relative path (`<cwd>/file:/data/a.db`), so the two profiles compare as different, `may_share_database` returns false, and the copy-into-source guard is skipped (data loss through drop/empty target). The doc comment promises "conservative".
Fix: in `normal_path` (or a SQLite-aware step), strip a case-insensitive `file:` prefix, an optional `//` authority (`localhost` or empty), and the `?query`/`#fragment`, percent-decode the path, then normalise; test `file:///x/a.db` vs `/x/a.db` and `file:a.db?mode=rw` vs `./a.db`.

### [BASSA] Explorer toolbar right-to-left layout reverses the keyboard Tab order
`crates/gogosql-ui/src/tools/explorer.rs:579-634`.
Widgets are now added Multi-query, View menu, New connection, Refresh, then the connection picker; the visual order is unchanged, but egui's focus order follows creation order, so Tab goes from the rightmost button leftwards and reaches the connection picker last (it was first).
Fix: keep right-to-left placement but reserve the button strip width first (e.g. compute width of the four buttons and lay out left-to-right with the combo width = available - strip), or allocate the combo rect first with `ui.allocate_ui_at_rect` after measuring; extend `ui_explorer_toolbar.rs` with a focus-order check.

### [BASSA] New-session card focus ring not updated with the session cards
`crates/gogosql-ui/src/shell/sessions_page.rs:367-372`.
Session cards now draw the ring at `rect.expand(3.0)` with `CARD_RADIUS + 3` (concentric corners); the New session card still uses `rect.expand(2.0)` with the card's own radius, so its ring corners do not follow the card and differ from the neighbours. Fix: one helper painting the focus ring for both cards.

## Checked, no finding
- `account_identifier` / `written_account` on PostgreSQL, Oracle, SQL Server: typed unquoted folds, typed quoted exact, picked names round-trip (`Bob` -> `"Bob"`, names with spaces, quotes, `[`, dots are quoted and escaped by `quote_identifier`; no injection). MySQL/MariaDB paths keep `mysql_account`/literals; `written_account` is a no-op under `EXACT`. Role reads map through `written` on both primary and Oracle fallback; fallback errors map to GGS-ADM-0201 and cancellation is preserved.
- `may_share_database`: per-connection check (SQLite memory, DuckDB) after the same-id check; MySQL database excluded; disjoint parameter sets now count as "may meet".
- `search.rs walk_source` cut logic, `extensions.rs stop()`/`wait_error` (key in all five locales), `panes.rs contains_folded`, `connection_editor.rs` paired rows, `sessions_page.rs` keyboard flag (page rebuilt on open).

## Resolution

All 4 fixed: the default-schema option and MySQL's database are compared exactly, only Oracle's user-name fallback is folded; SQLite file: URIs are normalised to the file they name; the explorer picker comes first in Tab order while the toolbar keeps its buttons inside the panel; the new-session card shares the session cards' focus ring.
