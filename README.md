# GoGoSql

> [!WARNING]
> **GoGoSql is still under active development.** Features, settings and file formats may change
> between releases, and bugs are to be expected. Try it on test or development databases first,
> keep backups, and be careful before running it against production data.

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
Windows, Linux and macOS; write `python3` instead of `python` where that is the name). On
Linux also the development packages for unixODBC, OpenSSL, xkbcommon and GTK 3 (`unixodbc-dev libssl-dev libxkbcommon-dev libgtk-3-dev` on Debian/Ubuntu).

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

Live tests are grouped by area and engine, and `--changed` starts only the servers and areas a
change can affect. Details (areas, optional servers, cross-engine copies, ODBC, containers) are in
[docs/development/testing.md](docs/development/testing.md).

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
python scripts/dev-databases.py up postgres sqlserver   # only some of them, to save memory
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
python gogosql-cmd.py sign-sums    # sign artifacts/SHA256SUMS with the update key (minisign)
python gogosql-cmd.py screenshots  # regenerate docs/screenshots (or a few: ... screenshots er 05-find)
python scripts/icons.py            # render every icon from the masters in assets/icon/
```

Pushing a version tag (`v1.2.3`) starts the release workflow, which builds and publishes a Windows
installer, AppImages for Linux x86_64 and aarch64 (with `.zsync` files for AppImage update tools), and signed dmgs for macOS (Apple Silicon and
Intel), with a minisign-signed `SHA256SUMS` the in-app updater checks. It never runs on ordinary commits. Packaging requirements, signing secrets, pre-release
rules and screenshots are in [docs/development/releasing.md](docs/development/releasing.md).

## Layout

| Path | What it holds |
|---|---|
| `crates/gogosql-abstractions` | Plain data and small traits shared by everything |
| `crates/gogosql-sql` | Dialects, tokenizer, splitter, classifier, formatter, completion, DDL, name resolution |
| `crates/gogosql-data` | Sessions, connection manager, catalogue, scripting, plans, debugger, MCP execution |
| `crates/providers/*` | One engine each: SQLite, PostgreSQL, SQL Server, MySQL, Oracle, DuckDB, ODBC |
| `crates/gogosql-transfer` | File formats and the transfer service |
| `crates/gogosql-core` | Notifications, background tasks, paths, logging, error codes |
| `crates/gogosql-persistence` | JSON stores and the secret store |
| `crates/gogosql-localization` | Strings in five languages (`resources/*.json`) |
| `crates/gogosql-plugins` | The plugin host |
| `crates/gogosql-update` | Application updates from the GitHub releases |
| `crates/gogosql-tunnel` | SSH tunnels and SOCKS proxies for connections |
| `crates/gogosql-providers` | The registry of every engine |
| `crates/gogosql-ui` | The interface |
| `crates/gogosql-app` | The `gogosql` executable |
| `crates/gogosql-it` | Integration tests against real servers |
| `crates/vendor` | Patched copies of seven dependencies (`tiberius`, `egui_dock`, `mysql`, `oracle`, `duckdb`, `postgres`, `tokio-postgres`) |
| `assets`, `installer` | Icons, installer and AppImage files |
| `dev`, `scripts` | Development databases and integration tests (Python scripts) |
| `docs` | Feature descriptions, roadmap, architecture and plugin API ([index](docs/README.md)) |

## License

GoGoSql is free software under the [GNU General Public License v3.0 or later](LICENSE).
