# Audit: Scripts, CI, installers, docs

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit r4: tooling, packaging, CI, gogosql-app, gogosql-it, docs

## Findings

**Summary**: 0 alta, 6 media, 9 bassa

### [MEDIA] Live tests in `crates/gogosql-it/tests/prerequisites.rs` are never run by any script
`scripts/integration-tests.py:307-376`, `crates/gogosql-it/tests/prerequisites.rs:63,170`

`test_engine` only runs `cargo test -p gogosql-it --test <engine>` for the engine files
(`postgres`, `mssql`, `mysql`, `oracle`, `odbc`). `prerequisites.rs` holds two `#[ignore]`d live
tests (`postgresql_reports_and_fixes_its_setup`, `oracle_reports_and_fixes_the_catalogue_and_alert_log_grants`)
that expect servers on ports 55433 / 51523, which no script starts. `it_areas.py:76` maps
`gogosql-data/src/prerequisites.rs` to `connect`/`debugger`, so `gogosql-cmd.py it` reports that
area as covered while the tests that actually exercise that file never run. `warn_unmapped` only
scans engine files, so the names (which match no area) are not even warned about. README does not
mention them either.
Scenario: a regression in the one-click setup fixes for pg_stat_statements/pgAgent or the Oracle
alert-log grants passes `gogosql-cmd.py it` green.
Fix: make the script start the needed servers (or reuse the engine containers, passing the ports
through `GOGOSQL_IT_PREREQ_*`) and run `--test prerequisites` with the postgres/oracle pairs; give
the tests names that an area pattern matches (e.g. `prerequisite_*` already matches `connect`'s
`*prerequisite*`); extend `warn_unmapped` to every test file; document it in README.

### [MEDIA] AppImage silently ships without unixODBC when the build host lacks it
`installer/linux/build-appimage.py:83-86`

`system_library()` returns `None` when `libodbc.so.2` / `libltdl.so.7` are not in the loader cache,
and the loop just skips them. The comment says they are shipped "so the app starts without it"; the
release binary links `libodbc.so.2`, so an AppImage built locally on a machine without unixODBC
(`gogosql-cmd.py linux`) builds fine but fails to start on any target without unixODBC (loader
error, no window). Only the CI is safe because it installs `unixodbc-dev`.
Fix: `fail()` when a bundled library is not found, naming the package to install.

### [MEDIA] `appimagetool` downloaded from the moving `continuous` tag and executed unverified
`installer/linux/build-appimage.py:24-27,100-104`

The packager downloads `appimagetool-<arch>.AppImage` from the `continuous` release (contents change
at any time) and runs it, with no pinned version and no checksum. Same for libduckdb in
`gogosql-cmd.py:161-172` and in `release.yml` (`curl | tar`), which is at least versioned but not
hashed. A compromised or broken upstream asset goes straight into a signed release; builds are not
reproducible.
Fix: pin a tagged appimagetool release and verify a SHA-256 kept next to the URL (and the same for
the DuckDB archives, keyed by version/platform).

### [MEDIA] Release CI hard-codes the DuckDB version and never checks the tag against Cargo.toml
`.github/workflows/release.yml:18-20,31-32,...`

`DUCKDB_VERSION: v2.0.1` is a second copy of a rule `gogosql-cmd.py` (`DuckDb.version`, line 154)
derives from `Cargo.lock`. Updating the `duckdb` crate without touching the YAML links the release
against a mismatched libduckdb (ABI mismatch, crash or link error only discovered at release time).
Also `VERSION` is read from Cargo.toml, not from the tag: pushing `v0.6.0` while Cargo.toml says
`0.5.0` publishes a `v0.6.0` release whose files are named `GoGoSql-0.5.0-*`.
Fix (one owner of the rule, CLAUDE.md rule 5): have the workflow call a small `gogosql-cmd.py`
subcommand (e.g. `duckdb-version` / `version`) instead of the literal and the `grep`, and fail the
job when `v$VERSION != $GITHUB_REF_NAME` on tag builds.

### [MEDIA] `commit_and_tag` silently reuses an existing tag pointing at another commit
`gogosql-cmd.py:382-393`, reached from `release_through_ci` ("keep x.y.z") and `bump --push`

If `vX.Y.Z` already exists locally (an earlier release), the new "Version X.Y.Z" commit is made
with `git add --all`, the tag creation is skipped, and the old tag is pushed again. GitHub sees no
new tag, so no release CI starts; the message still says "GitHub Actions is building the release".
Scenario: menu > "Release through the CI" > "keep 0.5.0" after 0.5.0 was already released: every
pending change is committed and pushed to main, and nothing is released.
Fix: if the tag exists and does not point at HEAD, fail with a clear message (or refuse "keep" when
the tag already exists).

### [MEDIA] Pre-release versions break the Windows installer and differ between local and CI mac builds
`gogosql-cmd.py:366`, `installer/windows/gogosql.iss:58`, `release.yml:47,131`

`ProjectVersion.write` accepts `1.2.0-rc.1` and strips the suffix only for the `.iss` default. But
`WindowsPackager.build` and the CI pass the full version as `/DVersion=`, which also feeds
`VersionInfoVersion` - Inno Setup rejects a non-numeric version there, so the installer build fails.
On macOS the local packager strips the suffix for `CFBundleShortVersionString`
(`gogosql-cmd.py:293`) but the CI `sed` writes the full version, producing an invalid bundle
version string only in CI builds.
Fix: one helper that yields the numeric version for metadata fields (pass e.g. `/DNumericVersion=`
for `VersionInfoVersion`, use it in the CI Info.plist too), keep the full version for file names.

### [BASSA] `gogosql-cmd.py it` cannot select the `odbc` engine
`gogosql-cmd.py:508`

`choices=["postgres", "mssql", "mysql", "oracle"]` while `integration-tests.py` and README
(line 65) support `odbc`. `python gogosql-cmd.py it odbc` is rejected by argparse.
Fix: take the list from `it_areas.ENGINES` (import it) so there is one source.

### [BASSA] Linux packager requires `curl`, which nothing uses
`gogosql-cmd.py:218`

`LinuxPackager.build` fails if `curl` is missing, but downloads use `urllib` (`DuckDb.fetch`,
`build-appimage.py`). A machine without curl cannot package for no reason.
Fix: drop the `require("curl")`.

### [BASSA] `tarfile.extractall(filter="data")` needs a newer Python than README states
`gogosql-cmd.py:171`, `README.md:39`

README says Python 3.9 or newer; the `filter` argument exists only from 3.12 (and backports in
3.9.17+/3.10.12+/3.11.4+). On e.g. 3.9.2 / 3.10.6 (Debian 11, Ubuntu 22.04 stock) packaging dies
with `TypeError` after the download.
Fix: state the real minimum in README, or fall back when `tarfile.data_filter` is missing (with a
manual path check).

### [BASSA] Interrupted downloads leave a broken cache that is reused forever
`gogosql-cmd.py:161-172`, `scripts/integration-tests.py:280-291`

`DuckDb.fetch` creates the target folder and extracts directly into it; an extraction interrupted
after the first `*duckdb.*` file is written is treated as complete next time. `oracle_client`
extracts into the cache and `find_client` takes any `instantclient_*` folder, so a half-extracted
client is used on every later run (Oracle tests fail with loader errors).
Fix: extract into a temporary sibling folder and rename it into place only on success.

### [BASSA] `gogosql` panics on a non-UTF-8 command-line argument
`crates/gogosql-app/src/main.rs:11`

`std::env::args()` panics if any argument is not valid Unicode (possible on Linux/macOS with a file
name in an older 8-bit encoding, e.g. from a launcher). The panic happens before the window opens.
Fix: use `std::env::args_os()` and `to_string_lossy()` (or skip non-UTF-8 arguments) before
looking for `--mcp-stdio`.

### [BASSA] Integration runs always compile the `gogosql-ui` schema-compare test
`scripts/integration-tests.py:486-488`

`main` builds `gogosql-ui --test it_schema_compare` even when the plan contains only MySQL, Oracle
or ODBC, or no `schema_compare` area. That is the heaviest crate of the workspace: minutes of
compile and several GB of RAM spent for nothing (CLAUDE.md rule 4, build-RAM note).
Fix: build it only when `any(runs_schema_compare(e, plan[e]) ...)`.

### [BASSA] `bump --push` / "Release through the CI" commit every untracked file
`gogosql-cmd.py:384,568`

`git add --all` stages every untracked, non-ignored file (scratch files, a local `.env`, a
`.claude/settings.local.json`, which `.gitignore` does not cover) into a public repository's main
branch, with no listing or confirmation.
Fix: show `git status --short` and ask before committing (or add only tracked changes with
`git add -u` plus the version files), and add common secret files to `.gitignore`.

### [BASSA] Release workflow grants `contents: write` to every job and uses unpinned actions
`.github/workflows/release.yml:15-16`

Build jobs that compile third-party crates run with a write token; only the `release` job needs it.
Actions are referenced by moving tags (`@v4`, `@v2`, `@stable`).
Fix: `permissions: contents: read` at top level and `contents: write` only on the `release` job;
pin actions to commit SHAs.

### [BASSA] No tests for `scripts/it_areas.py` selection logic
`scripts/it_areas.py:140-200`

`classify`/`select`/`tests_for` decide which live tests run on every change (the project's only
gate for engine code), with first-match rule ordering and engine-name stem tricks, but nothing tests
them; a wrong rule silently skips coverage (see the prerequisites finding).
Fix: a small `unittest` module (run by `gogosql-cmd.py check`) covering provider files, the
first-match order, engine stems and unmapped files.

### [BASSA] Docs: `-c` short form of `--connection` undocumented
`crates/gogosql-ui/src/workspace/mcp_stdio.rs:45`, `docs/features/mcp-server.md:34`

The parser accepts `-c NAME`; the feature document lists only `--connection NAME`. (The other
feature-document labels sampled, e.g. **Rows: default (n)**, **Copy access token**, row-limit
presets 100-1,000,000 and the MCP port 7431, match `en.json` and the code; the roadmap is empty
and consistent.)
Fix: mention `-c` in the document.

## Resolution

All 15 fixed: prerequisite live tests wired in; AppImage refuses to build without unixODBC; appimagetool and libduckdb verified by SHA-256; `gogosql-cmd.py ci-env` derives versions and checks the tag; existing tags are never reused; pre-release versions packaged; actions pinned and write permission only on the release job; `bump` stages only tracked files; atomic download caches; non-UTF-8 arguments.
