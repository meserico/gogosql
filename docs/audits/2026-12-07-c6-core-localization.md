# Audit: Core, abstractions, localization, app (cycle 6)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 6: gogosql-core, gogosql-abstractions, gogosql-localization (src), gogosql-app

Files read in full (wc -l total 7700 lines):
- gogosql-core: src/tasks.rs 1-400, 400-710; errors.rs 1-293; notifications.rs 1-266; events.rs 1-160; paths.rs 1-138; logging.rs 1-90; clock.rs 1-50; lib.rs 1-25; tests/no_tool_references.rs 1-140; tests/no_legacy_references.rs 1-96; tests/common/mod.rs 1-34.
- gogosql-abstractions: value.rs 1-528; execution.rs 1-521; connection_options.rs 1-585; transfer.rs 1-469; connection.rs 1-326; mcp_permissions.rs 1-324; extended_settings.rs 1-313; tasks.rs 1-307; design.rs 1-352; query.rs 1-271; diagnostics.rs 1-199; metadata.rs 1-196; plan.rs 1-84; notifications.rs 1-59; splitter.rs 1-57; settings.rs 1-40; lib.rs 1-41.
- gogosql-localization: src/lib.rs 1-394; format.rs 1-489; plural.rs 1-98. Resources checked by script (key sets, duplicates, references).
- gogosql-app: src/main.rs 1-45, Cargo.toml.

Earlier fixes re-checked and still holding: masked `Debug` of `ConnectionDescriptor`/`SshOptions`/`ProxyOptions` (connection.rs:98-121, connection_options.rs:245-281); `strip_check` non-ASCII safety (design.rs:185-204, tests 344-351); I/O fallback keeps the caller's key with a code (errors.rs:30-57, 108-138); notification snapshot shared per change (notifications.rs:99-109, 169-171); event bus doc now says handlers are held strongly (events.rs:1-6); child-token unregistration and the `on_cancel` race (abstractions tasks.rs:116-125, 187-201); progress wake throttling (core tasks.rs:364-386); `args_os` lossy conversion in main.rs; `Pending` cancels on drop (gogosql-ui/src/tasks.rs:20, the c4 TaskHandle finding); `GO n` repeats without copies (`ExecutionRequest::repeats`). Localization key sets: 2626 keys in each of the five files, none missing, none extra, no duplicate keys.

## Summary: 0 alta, 3 media, 10 bassa

### [MEDIA] A failed start of the Windows release build is invisible and not logged
`crates/gogosql-app/src/main.rs:8, 15-17`; `crates/gogosql-ui/src/lib.rs:58-113`

The release build uses `windows_subsystem = "windows"`, so it has no console. When `gogosql_ui::run()` fails (eframe cannot create a GL/wgpu context, no display, bad driver), the reason goes only to `eprintln!`, which goes nowhere. It is not written to the log file either: `run()` returns the error without a `tracing::error!`, and the logging guard is dropped when `run()` returns, before `main` prints.
Scenario: on a Windows VM without OpenGL 2+ the user double-clicks GoGoSql; nothing appears, and the log in `%APPDATA%\GoGoSql\logs` has only "starting".
Fix: log the failure inside `run()` (`tracing::error!` before returning, while the guard is alive) and, on Windows, also show it in a native message box (the `rfd` crate the UI already uses for file dialogs has `MessageDialog`). Localize the text (the culture is known by then). Add a unit test for the error path that does not need a window.

### [MEDIA] Every localized label allocates and locks on every frame
`crates/gogosql-localization/src/lib.rs:97-113` (`tr`/`lookup`), `131-138` (`trf`), `142-157` (`localize_argument`), `172-174` (`current_culture`); called through `crates/gogosql-ui/src/i18n.rs:4-17`

`tr` takes the culture `RwLock`, does a hash lookup and clones the `String` every time. The UI calls `t()`/`tf()` for each label of each frame. `trf` adds one allocation per argument (`tf` turns them into `String`s), one more per argument in `localize_argument` (plus a second table lookup per argument that contains `_`), and allocates the culture code (`current_culture()` returns a `String`). A busy screen (grid header, menus, explorer, status bar) does thousands of small allocations per frame, which breaks rule 4.
Fix: the tables live in a `'static` `OnceLock`, so `lookup` can return `&'static str` with no clone. Make `tr` return `&'static str` (or `Cow<'static, str>` for the key-as-fallback case), make `current_culture` return `&'static str`, and in `trf` translate an argument only when it looks like a key, borrowing it otherwise. Keep `String` only where text is built. Add a test that `tr` returns the same pointer twice.

### [MEDIA] I/O errors lose their kind, so timeouts and denied access are guessed from English text
`crates/gogosql-abstractions/src/diagnostics.rs:114-115, 168-172`; `crates/gogosql-core/src/errors.rs:30-50`

`From<std::io::Error>` keeps only `to_string()`. `FallbackExceptionTranslator` then looks for "timed out", "timeout", "denied", "permission" and "out of memory" in that text. OS error text is in the system language: on an Italian Windows a denied file reads "Accesso negato. (os error 5)", so it is not recognized (it gets the generic `GGS-GEN-0003` and no "access denied" advice). The other way round, any I/O message that mentions those words (a custom `io::Error::other` naming a file such as `permissions.csv`) is reported as `Error_AccessDenied`.
Fix: carry the kind: `GgsError::Io { kind: std::io::ErrorKind, message: String }` (or a small `IoKind` enum, since the crate must stay serde-light), set in `From<io::Error>`, and match on `ErrorKind::TimedOut | PermissionDenied | OutOfMemory` in the translator. Remove the text matching. Update the existing test (`io_errors_are_described_by_the_fallback_translator`) and add one with a non-English message.

### [BASSA] About 90 localization keys are never used, in all five files
`crates/gogosql-localization/resources/*.json`; `crates/gogosql-localization/src/lib.rs:325-393` only checks the other direction

A script that collects every key-shaped string literal in the `.rs` files (and allows for the `format!` prefixes `ColumnType_`, `Enum_*_`, `Sessions_Color_`) finds about 90 keys nothing references. Examples: `Phase2_NotAvailable` ("{0} is not available in this version yet."), `Phase2_NotAvailableTitle`, `Menu_App_Hide/HideOthers/Quit/ShowAll`, `StatusBar_Ready`, `Status_OpenLogs`, `Settings_Title`, `Settings_LoadFailed`, `Language_English…German`, `View_Drop*`/`View_Dropping`/`View_FormatFailed`, `Routine_Drop*`/`Routine_ApplyChanges`/`Routine_OpenSource`, `Debugger_Unsupported_MySql/Oracle/SqlServer`, `Query_Diagram`, `Query_NewQuery`, `Dashboard_Title`, `Plan_Cost`, `Plan_Failed`, `Common_Details`, `Wizard_Finish`, `Error_ConnectionFailed`, `Transaction_Failed`, most `Info_*` hint keys (`Info_Export_*`, `Info_Import_*`, `Info_Designer_*`, `Info_Wizard_*`). Translators maintain them in five languages, and some describe features that are gone.
Fix: check each one (some may be shown through a computed key the script missed), delete the dead ones from all five files, and add a test, beside `every_key_referenced_by_the_crates_exists`, that fails on an English key no source file names (with an explicit list of the computed prefixes).

### [BASSA] The event bus and `ShellEnvironment` are dead code; the architecture document still lists the bus
`crates/gogosql-core/src/events.rs` (whole file), `crates/gogosql-core/src/paths.rs:256-279`, `crates/gogosql-ui/src/state.rs:36, 104`; `docs/development/architecture.md:43`

Nothing calls `EventBus::publish` or `subscribe` outside the file's own tests: `AppState.events` is built and never read. `ShellEnvironment` (`uses_system_menu_bar`, `draws_own_caption_buttons`) is exported and never used. The architecture document still says the Observer/Mediator pattern lives in "the event bus (`gogosql-core`)".
Fix (rule 5): delete `events.rs`, the `AppState.events` field and `ShellEnvironment`, or route the existing ad-hoc observers (`ConnectionManager::subscribe`, the settings store's `subscribe`) through the bus. Then update architecture.md to say where Observer is really used.

### [BASSA] References to the earlier implementation slip past the guard test
Five comments (in `gogosql-abstractions/src/value.rs`, `gogosql-localization/src/lib.rs`, `gogosql-core/src/logging.rs`, `providers/mysql/src/value.rs`, `providers/sqlserver/src/driver.rs`) named types, libraries and settings of the earlier implementation instead of describing the behaviour.
`crates/gogosql-core/tests/no_legacy_references.rs:12-23` has no entry for these terms.
Fix: rewrite the comments to describe the behaviour, and add those names to `FORBIDDEN_EXACT`. Also check the planning wording in the module docs of several modules.

### [BASSA] Query builder enum labels allocate per row per frame
`crates/gogosql-abstractions/src/query.rs:88-90, 106-108, 133-135`; used in `crates/gogosql-ui/src/documents/query_builder.rs:1004, 1033, 1045, 1584, 1621, 1649`
`FilterOperator::key`, `QueryValueKind::key` and `AggregateFunction::key` build the key with `format!("…{self:?}")` every call. The builder calls them for every combo of every row on every frame.
Fix: return `&'static str` from a `match`, as `JoinKind::key` already does.

### [BASSA] Connection options read booleans three different ways; a safety override written as "1" is ignored
`crates/gogosql-abstractions/src/connection_options.rs:94-103` (`flag`: true/1/yes), `456-462` (`bool_of`: only "true"), `306-309` (`Ssh.UseConfig`: only "true")
A hand-edited or imported connection with `Safety.BlockData=1` or `Safety.ConfirmGrid=yes` gets the value `false`, the environment's (looser) default, while `Ssh.Enabled=1` is honoured. For a safety rule this fails open.
Fix: one `parse_bool(&str) -> Option<bool>` helper (true/1/yes/on, false/0/no/off), used by `flag`, `bool_of` and `Ssh.UseConfig`. Add a unit test.

### [BASSA] `Debug` masking misses a password inside an ODBC connection string
`crates/gogosql-abstractions/src/connection.rs:82-96`
`is_secret_name` decides by the parameter name. The ODBC provider's `ConnectionString` parameter (`crates/providers/odbc/src/lib.rs:35`) often holds `PWD=…`, and its value would be printed in clear by a `?descriptor`. No log prints it today.
Fix: for parameters named `*ConnectionString*`, mask the values of `PWD`/`Password`/`*Secret*`/`*Token*` keys inside the `key=value;` text (or mask the whole value). Extend `debug_masks_secrets`.

### [BASSA] Plural `#` writes the count without the culture's grouping
`crates/gogosql-localization/src/format.rs:110`
Inside a plural branch, `#` writes the argument as it came. A large count therefore reads "1234567 rows" (`Results_RowCount` in the status bar and grid footer, `Admin_RowsAffected`), while the templates that use `{0:N0}` read "1,234,567" / "1.234.567".
Fix: write `#` as `format_value(count, "N0", culture)` when the count is an integer (keep the text for a non-number), and update `counts_agree_in_every_language` to expect the grouped forms.

### [BASSA] The README does not document `GOGOSQL_DATA_DIR`, `GOGOSQL_LOG` or where data and logs live
`crates/gogosql-core/src/logging.rs:87-92`, `crates/gogosql-core/src/paths.rs:172-254`, `crates/gogosql-ui/src/lib.rs:60-63`; `README.md`
The profile folder (`%APPDATA%\GoGoSql`, `$XDG_CONFIG_HOME` or `~/.config/GoGoSql`), the `logs` folder with 14 daily files, the `GOGOSQL_LOG` filter variable and the `GOGOSQL_DATA_DIR` override appear in no user document (only `mcp-server.md` mentions `GOGOSQL_DATA_DIR`). Rule 7.
Fix: add a short "Files and logs" section to the README (and to `docs/features/preferences.md` if that is where users look for it).

### [BASSA] `run_count` and `runs` disagree on malformed repeats
`crates/gogosql-abstractions/src/execution.rs:73-80` vs `83-112`
`runs()` clamps each repeat to the statements and to the end of the previous one. `run_count()` adds `count * (times - 1)` without clamping, so overlapping or out-of-range repeats inflate the progress total (`gogosql-data/src/session.rs:921`). Today only `sqlcmd.rs` builds repeats, and it builds them well-formed.
Fix: compute `run_count` from the same clamped segments (one private `segments()` helper used by both), and add a test with an overlapping repeat.

### [BASSA] Misplaced doc comment in the task service
`crates/gogosql-core/src/tasks.rs:223-229`
"Snapshots of the running tasks, in start order." sits on `active_count` above that function's own doc line, and `active()` has no doc at all.
Fix: move the line onto `active()`.

## Resolution

All 13 fixed: a start failure is logged and shown in a message box on Windows; lock-free, allocation-free label lookups; I/O errors keep their kind and OS code; 90 unused keys removed with a test against new ones; the dead event bus removed and the architecture document corrected; more earlier-implementation words guarded; one boolean reader for connection options; ODBC connection strings masked; grouped plural counts; README documents the profile folder and logs.
