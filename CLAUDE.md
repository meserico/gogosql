# GoGoSql: notes for Claude

GoGoSql is a desktop SQL IDE for many engines at once: SQLite, PostgreSQL, SQL Server and Azure
SQL, MySQL and MariaDB, Oracle, DuckDB, and anything reachable through ODBC. It is a single
frameless window with docking panels, written in Rust (edition 2024) on eframe/egui 0.38 and
egui_dock, with an interface in English, Italian, Spanish, French and German.

## Where to read first

| File | What it holds |
|---|---|
| [README.md](README.md) | Build, run, the main commands; details in `docs/development/testing.md` and `releasing.md` |
| [docs/README.md](docs/README.md) | Index of every document |
| [docs/features/](docs/features/) | What the app does today, one file per area |
| [docs/development/architecture.md](docs/development/architecture.md) | Crates, design patterns, code rules |
| [docs/development/plugin-api.md](docs/development/plugin-api.md) | Plugin manifest, ABI, limits |
| [docs/roadmap.md](docs/roadmap.md) | Gaps still being built (empty when all is done) |
| [docs/audits/index.md](docs/audits/index.md) | Code audits: one file per audit with findings and fixes |
| [crates/gogosql-ui/ARCHITECTURE.md](crates/gogosql-ui/ARCHITECTURE.md) | Map of the interface crate |

## Talking to the user

- **Answer in Italian.** Code, code comments, doc comments, commit messages and the documents in
  `docs/` are in English.
- Commit and push **only when asked**. Work directly on `main`: never create branches.
- **Every limit or missing piece you find is built at once, never deferred.** This is a rule of
  the user's: a gap noticed in the code, in a review, in an agent's report or while writing
  documentation is implemented in the same task, with tests, translations and documentation. Do
  not list it as "not implemented" and do not park it in a roadmap.
- That includes limits that look impossible: patch or vendor the dependency, emulate the
  feature, automate a UI test instead of asking for manual testing. Give up on one only after a
  real attempt, and tell the user what was tried and why it cannot be done.

## Rules for the code

These are the user's rules. Follow them in every change, and repeat them in every brief given to
a subagent.

1. **Colours come only from `crates/gogosql-ui/src/theme.rs`.** No `Color32::from_rgb` or hex
   value anywhere else, export and print palettes included: add a named token to `theme.rs`
   instead. Changing the palette must stay a one-file change.
2. **Never name other SQL tools, database GUIs or IDEs** (the products GoGoSql took ideas from)
   in any `*.md` file or code comment: describe the behaviour itself. Engine names, the engines'
   command-line clients the app runs (`psql`, `sqlcmd`, `mysqldump`…) and "SQLCMD mode" are fine.
   `crates/gogosql-core/tests/no_tool_references.rs` enforces it: extend its list, never weaken it.
3. **Use the Gang-of-Four design patterns** as shown in the Rust catalogue at
   <https://refactoring.guru/design-patterns/rust>, wherever they fit naturally, and name the
   pattern in a doc comment where it is used (for example `**Strategy** (GoF): …`). The ones the
   project expects:

   | Pattern | Use it for |
   |---|---|
   | Abstract Factory | one `DatabaseProvider` per engine |
   | Template Method | dialects and DDL generation: shared steps, engine-specific hooks |
   | Strategy | interchangeable algorithms: formats, formatting, layouts |
   | Adapter | engine drivers behind `DriverConnection`, stores over persistence |
   | Builder | queries, connection strings, table definitions |
   | Observer / Mediator | change notifications (`subscribe`, version counters); `AppState` and the command queue |
   | Command | every user action (`AppCommand`) |
   | State | documents and sessions |
   | Composite | trees (object explorer) |
   | Chain of Responsibility | translating driver errors |
   | Decorator / Proxy | caching, guarded execution, tunnels |
   | Memento | undo, snapshots, layouts |
   | Facade | services (`AppState`) |
   | Singleton | localization |
   | Iterator | batches of rows |

   Where each is used today is listed in the architecture document. A pattern is a means, not a
   goal: do not force one where plain code is clearer.
4. **Speed and memory come first**, always: stream instead of buffering, borrow instead of
   cloning, no heavy work or allocation per frame (cache layouts, recompute on change), bounded
   caches, I/O on background threads, efficient data structures.
5. **Restructure rather than patch.** When a behaviour changes or a problem is fixed, change the
   design so one place owns the rule: shared types and helpers, the old path and any now-dead
   option, key or test removed. Do not scatter special cases across files to make it work.
6. **Support scripts are Python and run on Windows, Linux and macOS**, as `scripts/*.py`,
   `installer/linux/build-appimage.py` and `gogosql-cmd.py` do: `pathlib`, `subprocess` with
   argument lists (never a shell string), `shutil.which`, podman or docker chosen at run time. A
   step that only makes sense on one system fails elsewhere with a clear message. No new `.sh`,
   `.ps1` or `.bat` files.
7. **Keep README.md current, and short.** Any change to commands, scripts, requirements, folders,
   packages or release steps updates the README in the same change; details go to
   `docs/development/testing.md` or `releasing.md`, not the README.
8. **Keep the feature documents and the roadmap current, always.** Every change, small fixes
   included, updates them in the same change. A feature added or changed updates its file in
   `docs/features/`; a gap you close leaves `docs/roadmap.md`. Describe only what the code
   does, using the exact English labels from `crates/gogosql-localization/resources/en.json`.

And the conventions the code already keeps:

- **The interface never blocks.** Queries, catalogue reads, connections and scripts run as
  background tasks polled once per frame.
- **Every user action is an `AppCommand`** (`crates/gogosql-ui/src/commands.rs`), with its
  shortcut in `gestures.rs`. Views never act on each other: they queue commands.
- **Every visible string is localized**, with each new key added to all five files in
  `crates/gogosql-localization/resources/`.
- **Every widget has an accessible name.** Combo boxes go through `widgets::combo` /
  `editable_combo` (which take a name) or `widgets::name_combo`;
  `crates/gogosql-ui/tests/combo_accessible_names.rs` checks it.
- **Errors carry a code** (`GGS-xxx-nnnn`) and a localization key.
- Engine-specific behaviour goes through the provider (catalogue, dialect, DDL). A command that
  belongs to some engines only (SQLCMD mode, LISTEN/NOTIFY…) does **not** go in the main menus:
  it lives in the context menu (right click) of the connection or database in the object
  explorer, and only for engines that support it (plus the editor's own toolbar/context menu when
  it acts on the editor). A general command that is just unavailable right now (no editor, no
  connection, busy) stays in the main menus, disabled, with the reason.
- No `todo!()`, `unimplemented!()` or panic on user input; no `unsafe` unless a driver needs it.
  Keep clippy clean.

## Building and testing

The machine has about 19 GB of RAM and the DuckDB C++ code is heavy, so:

- Always set `CARGO_BUILD_JOBS=4`.
- Never run two cargo commands at once (subagents included); serialize them, for example with
  `flock <lock file> cargo …`. Build only the crates being changed (`-p`) while working.
- DuckDB is never compiled: the build downloads the official prebuilt library. The debug
  executable on Linux needs it on `LD_LIBRARY_PATH` (see the README).

Before reporting work as done:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --features gogosql-app/demo   # no warnings
cargo test --workspace                       # unit and headless interface tests
```

- Interface changes get a test with `egui_kittest` in `crates/gogosql-ui/tests/` (see the
  existing `ui_*.rs` files), and a look at the real window when the change is visual: run the app
  on a virtual display (Xvfb) and take a screenshot.
- Engine changes run against real servers, **only for the areas the change touches**:
  `python gogosql-cmd.py it` (= `scripts/integration-tests.py --changed`; `--plan` shows what it
  would run). Never run the whole suite by default. Every live test's name must match an area in
  `scripts/it_areas.py`, and a new source file that changes server behaviour needs a rule there.
  Containers have fixed names: never start two runs at once (subagents serialize them with
  `flock <lock> python scripts/integration-tests.py …`).
- `python scripts/dev-databases.py up` starts seeded servers for trying the app by hand.
- `GOGOSQL_DATA_DIR=<folder>` gives the app a throwaway profile, so tests and screenshots never
  touch the user's settings.
- **Screenshots** in `docs/screenshots/` are regenerated with `python gogosql-cmd.py screenshots`
  (or `scripts/screenshots.py`), never taken by hand. A new screenshot needs a scenario in
  `crates/gogosql-ui/src/app/demo.rs` and an entry in the script's `SHOTS` list. Run it on a
  virtual display (Xvfb) so no window opens on the user's desktop, and look at the pictures
  before keeping them.

## Code audits

- Every audit gets its own file in `docs/audits/` (findings graded ALTA/MEDIA/BASSA, then a
  Resolution section saying how each was fixed), linked from `docs/audits/index.md`.
- Audits run by area, at most three at a time; every finding is fixed, low ones included; new
  audit cycles follow while any audit still finds MEDIA or ALTA. Commit and push at the end of
  each cycle.

## Working with subagents

- **At most three subagents at a time.**
- Each brief is complete on its own: the goal, the files it owns, the rules above, the build
  limits, and "do not commit". Give two agents different files, and check their work before
  reporting it: run the tests and read the diff.

## Interface notes

- **Menus hold only commands.** Never put a text field, an inline editor or an "OK" button inside
  a menu or context menu: "Rename…", "New folder…" and the like open a modal dialog. A submenu
  that picks a target (e.g. "Move to folder") lists the existing choices as items, plus a
  "New …" item that opens a modal.
- Overlay dialogs are drawn at `egui::Order::Middle`, so the popups of their combo boxes
  (Foreground) stay on top of them.
- Collapsible settings use the accordion in `crates/gogosql-ui/src/accordion.rs`: one section open
  at a time, remembered.
- On Linux the window is frameless and transparent: rounded corners and a soft shadow are drawn by
  `shell/window_frame.rs`, with no hard border.

## Releases

- `python gogosql-cmd.py bump patch|minor|major [--push]` sets the version; pushing a `v*` tag
  starts `.github/workflows/release.yml`. Nothing runs on ordinary commits.
- Packages: Windows x64 installer (Inno Setup); AppImage for Linux x86_64 and aarch64; two signed
  and notarized dmgs for macOS, Apple Silicon and Intel; `SHA256SUMS`.
- The application id is `com.meserico.gogosql`. The repository is `meserico/gogosql`.
- The macOS signing secrets live in the `meserico` organization: `APPLE_CERTIFICATE_P12`
  (base64), `APPLE_CERTIFICATE_PASSWORD`, `APPLE_ID`, `APPLE_GOGOSQL_PASSWORD`. The signing
  identity and the team id are read from the certificate, never stored as secrets.
- Update signing: one minisign key signs the updates of every `meserico` app. The organization
  secrets `UPDATE_SIGNING_KEY` (the encrypted private key file) and
  `UPDATE_SIGNING_KEY_PASSWORD` are visible to all public repositories; the public key (id
  `26F6B339156EB148`) is built into the app, which accepts an update only when
  `SHA256SUMS.minisig` verifies.
- Never commit secrets, and never put the user's personal data in a request to an outside service.
