# GoGoSql

A desktop SQL IDE for many engines at once: SQLite, PostgreSQL, SQL Server and Azure SQL, MySQL
and MariaDB, Oracle, DuckDB, and anything else reachable through ODBC. One frameless window with
docking panels, several connections open side by side, and an interface in English, Italian,
Spanish, French and German.

Written in Rust (edition 2024) with egui and egui_dock, and developed with
[Claude](https://claude.com/product/claude-code), Anthropic's AI model, through Claude Code.

![The main window](docs/screenshots/01-main-window.png)

## What it does

- **Work sessions at the centre**: each project or customer keeps its own tabs, connections and
  layout. A start page of session cards, a session selector in the title bar, a Sessions panel
  and a colour per session (on the title bar, the status bar and the window title) always show
  where you are; switching keeps everything open.
- **SQL editor** per tab, bound to its own connection: highlighting, completion, folding,
  multi-cursor, formatting, parameters, run the statement at the caret, the selection or the
  whole script, explain plans, manual or automatic commit.
- **Results** as an editable grid (with write-back and concurrent-change detection), charts,
  value viewers and comparison of two result sets.
- **Object explorer** with six layouts, properties, DDL scripting, table designer, view and routine
  editors, and a routine debugger.
- **Import and export** in CSV, JSON, Excel, LibreOffice Calc, XML, Parquet, fixed-width text,
  Markdown and SQL scripts, with a history that repeats them.
- **Administration**: schema and data compare, backup and restore, users and roles, activity
  monitor, scheduled jobs, ER diagrams with printing.
- **MCP server** for AI agents, off by default, with read-only, read-write, administrator and
  custom modes (see [the MCP guide](docs/features/mcp-server.md)).
- **Plugins** in a WebAssembly sandbox (see [Plugins](docs/features/plugins.md)).

Every feature is described in [docs/features](docs/README.md); what is still missing is in
the [roadmap](docs/roadmap.md).

## Build and run

Requires a stable Rust toolchain and Python 3.9 or newer for the support scripts (they run on
Windows, Linux and macOS; write `python3` instead of `python` where that is the name). On Linux also the development packages for unixODBC, OpenSSL,
xkbcommon and GTK 3 (`unixodbc-dev libssl-dev libxkbcommon-dev libgtk-3-dev` on Debian/Ubuntu).

```bash
cargo run -p gogosql-app
```

DuckDB is never compiled from source: the build downloads the official prebuilt `libduckdb`.
On Linux the debug executable finds it through `LD_LIBRARY_PATH`:

```bash
cargo build -p gogosql-app
LD_LIBRARY_PATH=$(dirname $(find target/debug/build -name 'libduckdb.so*' | head -1)) \
  target/debug/gogosql
```

The DuckDB C++ code is large: keep `CARGO_BUILD_JOBS=4` on machines with little memory.

## Tests

```bash
cargo test --workspace                 # unit and headless UI tests
python gogosql-cmd.py it                      # only the areas your changes touch
python gogosql-cmd.py it --plan               # what that would run, starting nothing
python gogosql-cmd.py it oracle odbc          # only some engines: postgres mssql mysql oracle odbc postgres96 mariadb
python scripts/integration-tests.py           # everything, against real servers in containers
python scripts/integration-tests.py postgres  # or only some engines: postgres mssql mysql oracle odbc postgres96 mariadb
python scripts/integration-tests.py --area cursor --area admin   # or only some areas
```

The integration tests are grouped by area: connect, cursor, metadata, data_edit, ddl, admin,
transfer, debugger, mcp, schema_compare, data_compare, plan. The live interface tests of
`crates/gogosql-ui/tests/` (`it_schema_compare.rs`, `it_data_compare.rs`, `it_object_editor.rs`) run per engine too; their
SQLite and DuckDB cases need no server and run with `cargo test`. `--changed [BASE]` (what
`gogosql-cmd.py it` uses) reads the files changed since BASE (default: the last commit; uncommitted and new files
included) and starts only the engines and runs only the tests those changes can affect: a
provider file selects its engine, a data-layer file the areas it serves, a shared file
everything, and a change no live test can notice (interface, translations, documents) starts no
server. The map from files and test names to areas is in `scripts/it_areas.py`, and
`scripts/test_it_areas.py` tests it (`python -m unittest discover scripts`, also run by
`gogosql-cmd.py check`): every live test must belong to an area and to an engine, and every
source file of the crates that talk to a server (`gogosql-data`, `gogosql-sql`,
`gogosql-providers`, `gogosql-tunnel`, `gogosql-transfer`, the vendored `mysql` and `tiberius`
drivers) must select some area or be listed in `SERVER_NEUTRAL`. A change to a vendored driver
runs every area of its engines (`mysql` also runs `mariadb`). The downloaded Oracle Instant Client
is unpacked keeping its library symlinks, and the SQL Server TLS key lives in an owner-only
temporary folder removed when the run ends. The scripts colour their output only on a terminal
and never when `NO_COLOR` is set.

Each engine runs its own test file of `crates/gogosql-it/tests/` plus its tests in the shared
files: `prerequisites.rs` (the setup checks and one-click fixes of the administration views,
area `connect`) runs `prerequisite_postgresql_*` on the PostgreSQL container and
`prerequisite_oracle_*` on the Oracle one.

Copies between engines (`crates/gogosql-it/tests/transfer_engines.rs`, area `transfer`) need two
servers at once: each test is named `transfer_<source>_to_<target>_…`, and after the engines' own
tests the script starts every server a test names (SQLite and DuckDB need none) together, runs
it, and stops them (`CROSS_ENGINE_TEST_FILES` in `scripts/it_areas.py`). They copy a table with a
wide set of column types (Oracle to PostgreSQL, SQL Server to PostgreSQL and DuckDB, PostgreSQL to
MySQL and SQLite, MySQL to SQL Server) and check the target's column types and values.

`postgres96` is an optional older server (image `postgres:9.6`, container
`gogosql-it-postgres96`, port 55496) for the PostgreSQL provider's version-gated catalogue code:
no `pg_sequence`, no identity or generated columns. Its tests (`crates/gogosql-it/tests/postgres96.rs`)
connect, read the object tree, read a `serial` column in the table designer and script a table and
a sequence with Script as CREATE, running the scripts back. It is not in the default run: it runs
when named, or with `--changed` when the provider's `catalog.rs`, `ddl.rs`, `scripter.rs` or `driver.rs` (or its
own test file) changes (`EXTRA_SERVER_ENGINES` in `scripts/it_areas.py`).

`mariadb` is an optional extra server of the MySQL provider (image `mariadb:11`, container
`gogosql-it-mariadb`, port 53307) for its MariaDB-only code. Its tests
(`crates/gogosql-it/tests/mariadb.rs`) connect, check the server is read as MariaDB, and run
Explain and Explain analyze (MariaDB's `ANALYZE FORMAT=JSON`). It is not in the default run: it
runs when named, or with `--changed` when the provider's `plan.rs` or `dialect.rs` (or its own
test file) changes.

The integration tests use podman, or docker when podman is missing (`CONTAINER_ENGINE` picks
one). The Oracle tests need Instant Client: it is downloaded once on Linux and Windows; on macOS
point `ORACLE_CLIENT_DIR` at an installed copy. `GOGOSQL_IT_KEEP=1` leaves the containers running.
The PostgreSQL image is built from `scripts/it/postgres-pldebugger.Containerfile` (pldebugger,
pg_cron and pgAgent, whose daemon the image's entrypoint starts next to the server) and SQL
Server runs with its Agent enabled, so the scheduled-job tests (`--area admin`) create, run and
drop real jobs on every engine.

The `odbc` engine (Linux hosts only) needs no ODBC driver on the host: a PostgreSQL server
container is started, the `odbc` test binary is built on the host, and it runs inside a runner
container built from `scripts/it/odbc.Containerfile` (Debian with unixODBC and the PostgreSQL
ODBC driver) that shares the server's network and mounts the binary read-only.

The UI tests drive the real widgets headlessly (egui_kittest) and also check that every widget
has an accessible name. A guard test keeps project documents and code comments free of the names
of other SQL tools.

## Files and logs

- **Profile folder** (settings, connections, history, work sessions): `%APPDATA%\GoGoSql` on
  Windows, `$XDG_CONFIG_HOME/GoGoSql` (or `~/.config/GoGoSql`) on Linux and macOS.
- **Logs**: the `logs` folder inside the profile, one file per day, the newest 14 kept. If the
  window cannot open, the reason is written there (and shown in a message box on Windows).
- `GOGOSQL_DATA_DIR=<folder>` uses another profile folder, so tests, screenshots and scripted
  runs never touch your own settings.
- `GOGOSQL_LOG=<filter>` sets what is logged, as a `tracing` filter (for example `debug` or
  `gogosql_data=trace,info`).

## Databases for trying it by hand

```bash
python scripts/dev-databases.py up     # PostgreSQL, MySQL, MariaDB, SQL Server, Oracle, seeded
python scripts/dev-databases.py info   # connection parameters
python scripts/dev-databases.py down   # stop and remove them
```

Each server gets the same sample "shop" database, generated by `dev/seed/generate.py` with rows
chosen to exercise the client (accents, emoji, line breaks, NULLs, binary and JSON values, a
table large enough to hit the row cap). The ports are bound to 127.0.0.1 only. It uses podman,
or docker when podman is missing (`CONTAINER_ENGINE` picks one).

## Versions, packages and releases

`gogosql-cmd.py` does the release chores; run it without arguments for a menu.

```bash
python gogosql-cmd.py check        # fmt, clippy and tests, as before a release
python gogosql-cmd.py bump patch   # or minor / major; --push commits, tags and pushes
python gogosql-cmd.py ci-env linux-amd64   # what the release workflow runs before building
python gogosql-cmd.py package      # the package for this system
python gogosql-cmd.py screenshots  # regenerate docs/screenshots (or a few: ... screenshots er 05-find)
```

The screenshots come from `scripts/screenshots.py` (also usable on its own; `--list` shows them):
it builds the app with the `demo` feature, opens a sample SQLite database and lets each scripted
scenario photograph its own window, in a throwaway profile. It needs a desktop session; on Linux
a virtual display works too (`DISPLAY=:99` with Xvfb running).

`bump --push` (and the menu's **Release through the CI**) lists the changes to tracked files and
asks before committing them with the version (`bump` also adds the version to the AppStream
release list in `installer/linux/com.meserico.gogosql.metainfo.xml`); untracked files are never added. It refuses a
version whose tag already exists, since pushing an old tag again starts no release.

Packaging downloads the prebuilt `libduckdb` matching `Cargo.lock` into `target/duckdb/` and, on
Linux, a pinned `appimagetool`; both are checked against the SHA-256 kept in the scripts
(`DuckDb.SHA256` in `gogosql-cmd.py`, `TOOL_SHA256` in `installer/linux/build-appimage.py`), so
updating the `duckdb` crate needs the new release's digests there. The AppImage ships unixODBC:
building it needs `libodbc.so.2` and `libltdl.so.7` installed (`unixodbc-dev` on Debian/Ubuntu,
`unixODBC-devel` on Fedora) and `patchelf`, which gives the bundled libraries the rpath `$ORIGIN`:
the AppImage sets no `LD_LIBRARY_PATH`, so the programs the app starts load the host's libraries. A pre-release version (`1.2.0-rc.1`) keeps its suffix in file names;
the Windows version resource and the macOS bundle version get `1.2.0`.

Pushing a version tag (`v1.2.3`) starts the release workflow, which builds and publishes:

| System | Package |
|---|---|
| Windows x64 | Inno Setup installer |
| Linux x86_64 and aarch64 | AppImage |
| macOS Apple Silicon and Intel | signed and notarized dmg, one per architecture |

The application id is `com.meserico.gogosql` (macOS bundle, Linux desktop entry and window).
The macOS signing needs four organization secrets: `APPLE_CERTIFICATE_P12` (base64),
`APPLE_CERTIFICATE_PASSWORD`, `APPLE_ID` and `APPLE_GOGOSQL_PASSWORD` (an app-specific
password); the signing identity and team id are read from the certificate.

Each build job runs `gogosql-cmd.py ci-env <platform>` first: it takes the version from
`Cargo.toml` and fails when the pushed tag names another one, and fetches the verified
`libduckdb`. The workflow's actions are pinned to commit SHAs, and only the job that publishes
the release may write to the repository. A tag with a pre-release suffix (`v1.2.0-rc.1`) is
published as a pre-release and never becomes the Latest release.

It never runs on ordinary commits.

## Layout

| Path | What it holds |
|---|---|
| `crates/gogosql-abstractions` | Plain data and small traits shared by everything |
| `crates/gogosql-sql` | Dialects, tokenizer, splitter, classifier, formatter, completion, DDL, name resolution |
| `crates/gogosql-data` | Sessions, connection manager, catalogue, scripting, plans, debugger, MCP execution |
| `crates/providers/*` | One engine each: SQLite, PostgreSQL, SQL Server, MySQL, Oracle, DuckDB, ODBC |
| `crates/gogosql-transfer` | File formats and the transfer service |
| `crates/gogosql-core` | Event bus, notifications, background tasks, paths, logging |
| `crates/gogosql-persistence` | JSON stores and the secret store |
| `crates/gogosql-localization` | Strings in five languages (`resources/*.json`) |
| `crates/gogosql-plugins` | The plugin host |
| `crates/gogosql-tunnel` | SSH tunnels and SOCKS proxies for connections |
| `crates/gogosql-providers` | The registry of every engine |
| `crates/gogosql-ui` | The interface |
| `crates/gogosql-app` | The `gogosql` executable |
| `crates/gogosql-it` | Integration tests against real servers |
| `crates/vendor` | Patched copies of three dependencies (`tiberius`, `egui_dock`, `mysql`) |
| `assets`, `installer` | Icons, installer and AppImage files |
| `dev`, `scripts` | Development databases and integration tests (Python scripts) |
| `docs` | Feature descriptions, roadmap, architecture and plugin API ([index](docs/README.md)) |

## Project rules

- Every colour comes from `crates/gogosql-ui/src/theme.rs`.
- Documents and code comments never name other SQL tools: they describe the behaviour itself.
- Gang-of-Four patterns where they fit, and speed and memory first.
