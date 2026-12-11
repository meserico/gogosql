# Architecture

GoGoSql is a Rust workspace (edition 2024): a desktop app built on eframe/egui with egui_dock,
over a set of crates that know nothing about the interface. This page describes how the pieces
fit and the rules the code keeps. The interface crate has its own map in
[crates/gogosql-ui/ARCHITECTURE.md](../../crates/gogosql-ui/ARCHITECTURE.md).

## Crates

Dependencies go downward: a crate uses only those listed above it.

| Crate | Role |
|---|---|
| `gogosql-abstractions` | Plain data and small traits shared by every crate: values, results, metadata nodes, table definitions, errors (`GgsError`, codes `GGS-xxx-nnnn`), cancellation, task context, transfer types, history entries, settings |
| `gogosql-sql` | SQL without a server: the `Dialect` trait, the lexer (the one owner of every engine's quoting and comment rules), tokenizer, splitter, classifier, formatter, completion scope, name resolution, DDL generation, the MCP statement guard (which also decides what a read-only connection may run), with the one table of special functions and the one `SET` rule it shares |
| `gogosql-core` | Notifications, background tasks, error reporter, app paths, logging |
| `gogosql-persistence` | JSON stores and the secret store (system keychain) |
| `gogosql-localization` | The strings, in English, Italian, Spanish, French and German (`resources/*.json`, embedded at compile time) |
| `gogosql-tunnel` | SSH local forwards and SOCKS5 proxies in front of a connection |
| `gogosql-data` | `DriverConnection`, `DatabaseProvider`, catalogue reader, object scripter, plan reader, sessions, connection manager, grid writer, debugger, the guarded MCP executor |
| `providers/*` | One engine each (SQLite, PostgreSQL, SQL Server, MySQL/MariaDB, Oracle, DuckDB, ODBC); each exports `provider() -> Arc<dyn DatabaseProvider>` |
| `gogosql-providers` | The registry of every engine |
| `gogosql-transfer` | File formats and the import/export and copy services |
| `gogosql-plugins` | The WebAssembly plugin host ([plugin API](plugin-api.md)) |
| `gogosql-update` | Application updates: the latest GitHub release, the package for this system, the minisign-signed `SHA256SUMS` check and the per-system install ([updates](../features/updates.md)) |
| `gogosql-ui` | The interface |
| `gogosql-app` | The `gogosql` executable: the window, or the MCP server with `--mcp-stdio` |
| `gogosql-it` | Integration tests against real servers (`scripts/integration-tests.py`) |
| `vendor/*` | Patched copies of `egui_dock`, `tiberius`, `mysql`, `oracle`, `duckdb`, `postgres` and `tokio-postgres` |

## Design patterns

The code uses the Gang-of-Four patterns, as shown in the Rust catalogue at
<https://refactoring.guru/design-patterns/rust>, where they fit, and names each one in a doc
comment where it is used. Where they are used today:

| Pattern | Where |
|---|---|
| Abstract Factory | one `DatabaseProvider` per engine (`gogosql-data`) |
| Template Method | object editors, wizards, the history store, the history view inside the export and import wizards (`HistoryPanel` over `TransferRecord`), the schema compare of scripted objects (`diff_scripted`, the definitions read through a supplied scripter) |
| Adapter | engine drivers, the secret store, the interface's stores, the export and import history stores behind `HistoryFile`, the seekable import file as the Parquet reader's chunk source |
| Strategy | the update's release source (`ReleaseSource`) and install kind (`InstallKind`), the package name per system (`Platform`), export formats, query parameters, ER layouts, each engine's connection string reader (`DatabaseProvider::import_connection_string`) |
| Builder | the query builder, charts |
| Observer | the connection manager's listeners (`ConnectionManager::subscribe`), a session's state listeners (`subscribe_state`), the settings store's change listeners (`subscribe`); the core services' `version()` counters the interface polls once per frame |
| Mediator | `AppState` and the command queue: views never act on each other, they queue an `AppCommand` that the application dispatches |
| Command | every user action is an `AppCommand`; SQL applied from admin tools; the writes queued to the stores' background writer (`StoreWrite`) |
| State | the application update (`updates::Phase`), open documents, sessions, the quit in progress (`QuitState`), the plugin store being opened or held by a job (`plugins::Slot`) |
| Composite | the explorer tree of a connection that lists several databases: the connection's session answers for every node, handing a database's nodes to that database's session (`gogosql_data::session::databases`) |
| Chain of Responsibility | translating driver errors into `GgsError` |
| Decorator | connection setup (startup SQL, keep-alive), the command limits (timeout and Stop) around every driver call (`gogosql_data::cancel::guarded` and `CancelWatch`, shared by PostgreSQL, MySQL, SQLite and DuckDB; Oracle bounds its calls the same way with its call timeout), the import source that replays its type sample |
| Proxy | the explorer's database sessions (`Session::database_session`: one per database added under a SQL Server connection, made and opened on first use, closed with the connection), the guarded MCP executor, plugin panels, SSH tunnels, the MySQL session that owns the connection and its open cursor, the ODBC statement handle published for Stop, the plugin host's compiled-module cache, the SQL editor's laid-out text (kept per text revision), the SQL Server Entra ID sign-in that renews the access token before each login (`EntraSignIn`), the persistence `JsonFile` that never saves over a store file it could not read, the selection aggregates summed in the background (`RunningAggregates`, cancelled when dropped) |
| Memento | the transfer history entries a wizard restores itself from (`overlays::transfer_history`), the dock layout and its minimized tool panels (`egui_dock::MinimizedTab`), document snapshots, undo of grid edits, the edits a grid Apply sent (`ResultGrid::begin_apply`, folded by `mark_applied`), the connection settings a script may switch off (`DriverConnection::script_started`, put back by `script_finished` when it stops early), the plugin choices written by the background writer (`gogosql_plugins::StateSnapshot`) |
| Facade | `AppState`, the persistence crate, the updater (`gogosql_update::Updater`) |
| Singleton | localization, fonts, preferences |
| Iterator | the statements of a large script read a window at a time (`admin::script_stream::StatementStream`); the rows of an Excel or Calc sheet streamed from a reader thread (`formats::sheet_stream::SheetStream`) and the pull parser over a Calc `content.xml` (`formats::ods::OdsReader`) |
| Factory Method | the coded errors of imports, exports and copies, each built by its `TransferError` variant (`gogosql_transfer::errors`); the update errors (`GGS-UPD-nnnn`, `gogosql_update::UpdateError`) |

## Rules the code keeps

- **Colours come only from `crates/gogosql-ui/src/theme.rs`**, export and print palettes
  included: no literal hex or RGB values anywhere else.
- **Speed and memory first.** Stream instead of buffering; no needless clones or allocations in
  per-frame code.
- **Animations go through `crates/gogosql-ui/src/motion.rs`**: it owns the durations (`Speed`
  tokens, 100 to 180 ms), the ease-out curve and the "Reduce motion" switch (stored as egui's
  `animation_time`, so egui's own widgets honour it). It sits on egui's animation manager, which
  repaints only while a value moves; window chrome, grids and editors carry no animation.
- **Nothing blocks the interface.** Queries, catalogue reads, connections and scripts run as
  background tasks, polled once per frame.
- **Every visible string is localized**, with each new key added to all five resource files.
  A string that shows a count picks its words with a plural placeholder,
  `{0, plural, one {# row} other {# rows}}`: the branch is chosen by the CLDR cardinal rules of
  the current language (`gogosql-localization/src/plural.rs`: `one` is 1 in English, German,
  Italian and Spanish, 0 and 1 in French; `many` exists for exact millions in Italian, Spanish
  and French and falls back to `other` when a string has no such branch), `#` stands for the
  count, an `=N` branch matches one exact value, and `other` is required. Callers pass the plain
  number to `tf`; one key covers every count, so no code branches on "1". A test formats every
  plural string in every language, so a malformed one fails the build.
- **Every widget has an accessible name**; a test walks the interface to check it.
- **Documents and comments describe behaviour** and never name other SQL tools; a test fails if
  one does.
- **Errors carry a stable code** (`GGS-xxx-nnnn`) and a localization key.
- No `todo!()`, `unimplemented!()` or panics on user input. No `unsafe` unless a driver needs it.
- Comments explain *why*. Doc comments are in English.

## Building and testing

See the [README](../../README.md) for the commands. In short: `cargo test --workspace` runs the
unit tests and the headless interface tests; `scripts/integration-tests.py` runs the engine tests
against servers in containers (ODBC through the PostgreSQL ODBC driver, run inside a runner
container so the host needs no driver); `gogosql-cmd.py check` runs formatting, clippy and tests as before
a release. DuckDB is linked against the official prebuilt library, never compiled. On machines
with little memory keep `CARGO_BUILD_JOBS=4`.
