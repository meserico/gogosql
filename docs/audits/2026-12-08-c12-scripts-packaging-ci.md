# Audit: Support scripts, packaging and CI (cycle 12)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 12: support scripts, packaging, CI, Cargo manifests, README

Files read in full: scripts/dev-databases.py (1-113), scripts/integration-tests.py (1-320, 320-630),
scripts/it_areas.py (1-317), scripts/test_it_areas.py (1-185), scripts/screenshots.py (1-248),
gogosql-cmd.py (1-400, 400-767), installer/windows/gogosql.iss (1-88), installer/macos/Info.plist,
installer/macos/entitlements.plist, installer/linux/build-appimage.py (1-147), the .desktop and
metainfo.xml, .github/workflows/release.yml (1-202), every Cargo.toml (workspace, crates, providers,
vendor/egui_dock, vendor/mysql, vendor/tiberius, example plugin), crates/gogosql-ui/build.rs,
crates/vendor/mysql/build.rs, README.md (1-226). Also checked: libduckdb-sys 1.20001 build_linked.rs
(DUCKDB_LIB_DIR wins over the download, so CI links the verified library), ODPI-C dpiOci.c load list,
the Instant Client zip's central directory, Cargo.lock patch status (all three patches used),
`python -m unittest discover scripts` (24 tests OK), `integration-tests.py --area connect --plan`.

Earlier fixes verified correct: checksummed appimagetool/libduckdb, atomic download caches,
`ci-env` tag/version check and NUMERIC_VERSION, pinned actions and per-job permissions, tag reuse
refusal, `git add --update` only, prerequisite tests wired in with prefixes, AppImage refusing to
build without unixODBC, `it` engine choices from `it_areas.ALL_ENGINES`, safe tar extraction fallback.

## Summary: 0 alta, 3 media, 6 bassa

### [MEDIA] Downloaded Oracle Instant Client loses its symlinks, so the Oracle tests cannot load the client on a fresh machine
`scripts/integration-tests.py:281-288` (`extract`), used by `oracle_client` at 297-328

`zipfile.ZipFile.extract` does not create symbolic links: an entry whose mode is `S_IFLNK` is
written as a regular file whose content is the link target. The current Linux basic-lite zip
(`instantclient_23_26`) stores `libclntsh.so`, `libclntsh.so.{10,11,12,18,19,20,21,22}.1`,
`libclntshcore.so*` and `libocci.so*` as symlinks (verified by reading the zip's central
directory). After extraction they are 17-byte text files (chmod 0777 by the loop). ODPI-C
(`oracle-0.6.3/odpi/src/dpiOci.c:512-518`) tries only `libclntsh.so`, `.19.1`, `.18.1`, `.12.1`,
`.11.1`, `.20.1`, `.21.1` - all of them text files now, and `libclntsh.so.23.1` (the only real
file) is not in its list. Scenario: on any Linux host without a cached client (CI-less new
machine, cleared `~/.cache`), every Oracle live test fails with "DPI-1047 cannot locate a 64-bit
Oracle Client library: invalid ELF header". The developer's current cache has real symlinks
(created some other way), which masks the bug.
Fix: in `extract`, when `stat.S_ISLNK(info.external_attr >> 16)`, read the entry's content and
create `os.symlink(target, path)` (check the target stays inside the folder) instead of
`zf.extract`; add a unit test with a small zip holding a symlink entry.

### [MEDIA] Server-affecting files map to no integration area
`scripts/it_areas.py:96-167` (RULES)

Mapping every tracked file through `classify` shows these select nothing:
- `crates/vendor/mysql/**` - the patched MySQL driver (connect timeouts on a live connection,
  `src/io/mod.rs`, `src/conn/mod.rs`). `crates/vendor/tiberius/*` has a `["*"]` rule; mysql has
  none. A change to the vendored driver runs no MySQL/MariaDB test at all.
- `crates/gogosql-sql/src/callee.rs` - the routine-name reader the MCP guard uses
  (`mcp_guard.rs`) to refuse dangerous calls; the `mcp_*` live tests (postgres.rs:533, 611,
  mariadb.rs:96, 133, odbc.rs:60) never run when it changes.
- `crates/gogosql-providers/src/lib.rs` - the engine registry every connection goes through.
Scenario: `python gogosql-cmd.py it` after editing `callee.rs` reports "nothing to run: the changes
touch no area a live test covers", and a bypass of the MCP guard ships untested against servers.
Fix: add `("crates/vendor/mysql/*", ...)` selecting mysql and mariadb (route it like a provider
folder: `PROVIDER_ENGINE`-style map for vendor folders, or a rule plus engine list),
`("crates/gogosql-sql/src/callee.rs", ["mcp", "*"-classifier areas])`,
`("crates/gogosql-providers/*", ["*"])`; add a test in `scripts/test_it_areas.py` that every file
under `crates/vendor/*` (except egui_dock), `crates/gogosql-sql/src`, `crates/gogosql-data/src`
and `crates/gogosql-providers` is either mapped or in an explicit "server-neutral" list, so a new
file cannot silently fall out.

### [MEDIA] Release workflow publishes a pre-release tag as a normal, "Latest" release
`.github/workflows/release.yml:199-202`

`softprops/action-gh-release` is called without `prerelease`. `ProjectVersion.write` accepts
`1.2.0-rc.1`, `bump --push` tags `v1.2.0-rc.1`, and the CI publishes it as a full release that
GitHub marks Latest. Only the local `gogosql-cmd.py release --prerelease` path can mark it.
Scenario: a release candidate pushed through "Release through the CI" becomes the download every
user gets from the Latest release link.
Fix: export `PRERELEASE=true|false` from `ci-env` (true when the version has a `-` suffix, the
same rule as `ProjectVersion.numeric`), pass `prerelease: ${{ env.PRERELEASE }}` (and
`make_latest: ${{ env.PRERELEASE != 'true' }}`) in the release job (which then needs a checkout
and `ci-env`, or derive it from `github.ref_name` containing `-`).

### [BASSA] Every SQL Server start leaks a temp folder holding a world-readable private key
`scripts/integration-tests.py:113-151, 469-475`

`mssql_tls()` creates a new `tempfile.mkdtemp()` on every call and overwrites the global
`tls_dir`; `cleanup` removes only the last one. SQL Server is started once in `run_pair` and again
in `run_cross` (it was stopped in between) whenever a cross-engine test needs it, so the first
folder (with `server.key` chmod 0644, folder 0755) stays in /tmp forever.
Fix: create the folder once (reuse it if `tls_dir` is set) or keep a list of created folders and
remove them all in `cleanup`.

### [BASSA] AppImage launcher leaks its `LD_LIBRARY_PATH` to every program the app starts
`installer/linux/build-appimage.py:48-52`

`AppRun` exports `LD_LIBRARY_PATH=$here/usr/lib:…`, which every child inherits: `psql`, `sqlcmd`,
`mysqldump`, the user's shell in the terminal panel. They then load the bundled libodbc/libltdl
(from the Ubuntu 22.04 build host) instead of the host's, e.g. `sqlcmd` with the host's
msodbcsql against an older unixODBC. The variable is only needed so the bundled `libodbc.so.2`
finds `libltdl.so.7` (RUNPATH is not transitive).
Fix: give the bundled libodbc an rpath `$ORIGIN` (`patchelf --set-rpath`, checked like the other
tools) and drop the export, or have AppRun save the original value (`GOGOSQL_ORIG_LD_LIBRARY_PATH`)
and the app's process launcher restore it for children.

### [BASSA] AppStream metadata carries a stale release list that `bump` never updates
`installer/linux/com.meserico.gogosql.metainfo.xml:49-54`, `gogosql-cmd.py:144-156`

The only `<release>` is `0.1.13` (2026-09-21) while the workspace is 0.5.0; software centres
reading the AppImage's metainfo show 0.1.13 as the latest version. `ProjectVersion.write` updates
Cargo.toml, Cargo.lock and the .iss default, not this file.
Fix: have `ProjectVersion.write` prepend a `<release version=… date=…/>` (and list the metainfo in
`files()`), or generate the `<releases>` block in `build-appimage.py` from the version argument.

### [BASSA] Unused dmg background assets with hard-coded colours
`assets/dmg/background.html:17-68`, `assets/dmg/background.tiff`, `README.md:218`

Neither `MacPackager.disk_image` nor the CI `DMG` step uses a background (plain `hdiutil create`),
so these files are dead; `background.html` holds hex colours (`#FDFBFF`, `#2E1065`, `#8B5CF6`…)
outside `theme.rs` (CLAUDE.md rule 1). README still lists "dmg background".
Fix: delete `assets/dmg/` and the README mention, or actually apply the background in one shared
dmg step (and take its colours from the theme tokens).

### [BASSA] README inaccuracies against the scripts and manifests
`README.md:99, 217`

- Line 217: "Patched copies of two dependencies" - `[patch.crates-io]` patches three (tiberius,
  egui_dock, mysql).
- Line 99: `postgres96` is said to run when `catalog.rs`, `ddl.rs` or `scripter.rs` changes;
  `EXTRA_SERVER_ENGINES` (it_areas.py:31) also lists `driver.rs`.
Fix: correct both lines (rule 7).

### [BASSA] `gogosql-cmd.py` prints ANSI escapes unconditionally
`gogosql-cmd.py:53, 59`

`Console.step/fail` always emit `\033[1;34m…`, also when output is redirected (CI logs, files) or
on a Windows console without VT mode, where they appear as `←[1;34m`. `integration-tests.py:94`
already disables them unless stderr is a TTY and not Windows.
Fix: one helper deciding colour from `isatty()` (and `os.name`), shared by both scripts.

## Resolution

All 9 fixed: Instant Client symlinks recreated safely; every server-affecting source file mapped to a live-test area, enforced by a test; pre-release tags published as pre-releases, never Latest; private TLS folder removed after a run; the AppImage no longer exports LD_LIBRARY_PATH (bundled ODBC libraries carry an $ORIGIN rpath); bump updates the AppStream release list; unused dmg assets removed; README corrected; colour output only on a terminal without NO_COLOR.
