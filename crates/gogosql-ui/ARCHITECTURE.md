# gogosql-ui — architecture

The user interface is an eframe/egui application. `gogosql-app` only calls `gogosql_ui::run()`.

## Layout of the crate

| Module | What it holds |
| --- | --- |
| `app.rs` | `GoGoSqlApp`: window layout (title bar, dock, status bar, overlays, toasts), global shortcuts, background polling, and **the** `AppCommand` dispatcher. |
| `app/work.rs`, `app/work/scope.rs` | Work sessions (tabs, layout, switching, autosave); `scope` keeps each session's own saved connections (one file per session), folders and open connections apart: `AppState::sessions` lists the session in front only, `all_sessions` every one. |
| `commands.rs` | `AppCommand` (**Command** pattern): every user action as a value, including the phase-2 variants. |
| `state.rs` | `AppState` (**Facade**): services (sessions, tasks, notifications, error reporter, stores, settings) and the command queue. Every view receives `&mut AppState` and nothing else. |
| `docking.rs` | egui_dock integration: `Tab` (tool or document), default layout (left 24 %, bottom 26 %), `ShellTabViewer`. |
| `documents/` | `Document` trait (**State** pattern) and its implementations: `welcome`, `sql_editor`, `data_editor`. |
| `editor/` | The SQL text editor widget: `code_editor` (TextEdit + gutter + find/replace + go to line + async completion), `highlight` (colouring from `gogosql_sql::tokenizer`), `text_ops` (pure, tested), `snippets`. |
| `results/` | Results area: `ResultsPane` (tabs, pinning), `grid` (virtualised editable grid), `cards` (affected rows / schema change / messages / error), `plan`, `value_viewer`, `copy` (TSV/CSV/JSON/Markdown/INSERT). |
| `tools/` | Dock tools: explorer, connections (with `folders`: the nested connection folders, their tree, menus and drops), properties, task center / notifications / messages (`activity`), query history. |
| `overlays/` | In-window dialogs: `OverlayStack` + `Overlay` trait (a barrier dialog, the lock screen, stays on top of any pushed after it); confirmation, connection editor, preferences, about, SQL preview; the export and import wizards (`wizard.rs` frame, with a switch to the history view of `transfer_history.rs`). |
| `shell/` | Window chrome: title bar + menus, status bar, toasts, resize handles, the strips and sliding overlay of minimized tool panels. |
| `updates.rs` | The application update as the interface shows it: the check (start and Help), the card (available, downloading, ready, updated, failed), "Restart now"; the work is `gogosql_update`'s. |
| `phase2.rs` | Entry points of every phase-2 feature (currently an information toast). |
| `stores.rs` | **Adapter** over `gogosql_persistence`, with one background writer thread for the query history, local history, work sessions and the interface's small files (deployment cart, explorer preferences, bookmarks, window placement). |
| `script_files.rs` | Reading scripts within the editor's size limit and writing them atomically (both called from background tasks). |
| `theme.rs`, `fonts.rs`, `icons.rs`, `widgets.rs` | Look: the design system's role palette (dark default, light, high contrast), sizes, radii and type scale; IBM Plex Sans + a bundled monospace font (OFL); Phosphor icons; shared widgets (`AccentButton` for Run and dialog confirms, `IconButton`, cards, toolbars, status badges, overlines). |
| `motion.rs` | Animation durations, easing and the "Reduce motion" switch; every animated widget goes through it. |
| `gestures.rs`, `i18n.rs`, `tasks.rs`, `file_dialogs.rs` | Shortcuts, localization helpers, `Pending<T>` over `TaskHandle<T>`, non-blocking native file dialogs. |

## Rules the code keeps

* **Nothing blocks the UI thread.** Every catalogue read, query, connect, commit, script and apply
  runs on `BackgroundTaskService` (`AppState::spawn`) and is polled once per frame through
  `Pending<T>`. The services' wakers call `request_repaint`. Completion is the one exception: it
  runs on a plain thread so it does not flood the Task center.
* **Views never act on each other.** They queue an `AppCommand`; `app.rs` dispatches the queue at
  the end of the frame. Confirmations carry the commands to run on "yes".
* **Every visible string goes through `gogosql_localization`** (`i18n::t`, `tf`; counts use plural placeholders in the strings, see the architecture document). New keys are added
  to all five resource files.
* **Closing a document always goes through `AppCommand::CloseDocuments`** and `app/closing.rs`,
  so the unsaved-work question is asked in one place (tab X, middle-click, Close / Close others
  / Close all, Quit). A document reports `has_unsaved_work`, starts its own save with
  `save_work`, and reports `is_saving` / `poll_save`; the tab closes once the save landed.

## Adding a phase-2 feature

1. Write the document (`impl Document`) under `documents/` or the dialog (`impl Overlay`) under
   `overlays/`.
2. Replace the body of the matching function in `phase2.rs` so it returns
   `Phase2Outcome::Document(..)`, `Phase2Outcome::Overlay(..)` or `Phase2Outcome::Editor(..)`.
   The command, its menu entries and its context-menu entries already exist.
3. If the feature needs new menu entries, add an `AppCommand` variant, a `name()` arm, a dispatch
   arm in `app.rs`, and the entry in `shell/titlebar.rs` or the explorer's context menu.
