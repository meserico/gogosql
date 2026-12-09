# Audit: Regressions from cycle 28 and the release tooling (cycle 29)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 0 alta, 0 media, 1 bassa

Scope: `git diff 6718f73 ad31a71 -- crates gogosql-cmd.py .github scripts` (connection.rs, db_copy.rs, explorer.rs, sessions_page.rs, gogosql-cmd.py, release.yml). All changed non-test files read with surrounding functions.

### [BASSA] `uri_file_path` reads some non-file sources as the file, refusing legitimate copies
`crates/gogosql-abstractions/src/connection.rs:466` (uri_file_path), used by `normal_path`.
- The scheme is matched case-insensitively, but SQLite recognises only lowercase `file:` (`strncmp`); `FILE:a.db` is opened as a literal file named `FILE:a.db` yet compared as `a.db`.
- The query is dropped wholesale, so `file:a.db?mode=memory` (an in-memory database, not the file) compares equal to `a.db`. The same goes for `?vfs=memdb`.
Scenario: copying from `a.db` into a profile whose DataSource is `file:a.db?mode=memory&cache=shared` is refused as "copies into source". This only errs toward refusing, so no data is lost.
Fix: match `file:` case-sensitively, and treat `mode=memory` (and `vfs=memdb`) like the existing in-memory branch.

### Checked, no finding
- `default_schema(fold_unquoted)`: Oracle `Username` is folded, while the option and MySQL `Database` stay exact. The `copies_into_source` caller passes `rules.stored`. Correct.
- `uri_file_path`: slicing is safe (`get(..5)` guards the boundary, and `find('/')` lands on an ASCII byte). Bad `%` escapes pass through literally, and invalid UTF-8 becomes U+FFFD without a panic. A `/C:` drive is handled. A UNC authority is dropped (`file://host/share/x`), but SQLite rejects non-localhost authorities by default, so the connection cannot open and a destructive copy is impossible. No false negative found that would let a copy hit its source.
- explorer `toolbar_reserve`: one f32 per frame and no allocation beyond what existed before. On the first frame the estimate is 6×(interact+spacing), and the next frame converges, because the reserve doesn't depend on picker_width. At widths below about 40 px plus the reserve the buttons are clipped by the panel, the same as the previous right-to-left layout.
- sessions_page `focus_ring`: a single helper. The New-session card's radius is CARD_RADIUS, so the ring stays concentric. Colours come from the palette.
- gogosql-cmd.py `DuckDb.fetch`: `LIBRARY_FILES` covers .so/.dylib/duckdb.lib. A partial folder is removed and downloaded again, and extraction is staged then renamed. A concurrent run can make `rename` fail if another process wins, which gives a clear exception and no corruption.
- release.yml hdiutil: `du -sm` doesn't follow the `/Applications` symlink, and the arithmetic is integer and positive. Under `bash -e` the `if` guards the failing command, the third attempt does `exit 1` explicitly, and success `break`s.
- docs/features/object-explorer.md still matches the toolbar.
Nothing left unread.

## Resolution

Fixed: one SqliteUri parser, shared by the copy guard and the SQLite provider, reads only lowercase file: as a URI and treats mode=memory and vfs=memdb as in-memory (shared only with cache=shared or a /-named memdb), so an in-memory database never matches the file its name spells.
