# Audit: Interface shell and explorer menu, coverage pass (cycle 25)

Date: 2026-12-09. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 25: shell/ and the explorer menus outside tools/

Read completely: `shell/titlebar.rs` 1-575, `shell/sessions_page.rs` 1-473, `shell/toasts.rs` 1-381,
`shell/statusbar.rs` 1-170, `shell/resize.rs` 1-99, `shell/window_frame.rs` 1-53, `shell/mod.rs` 1-26,
`admin/explorer_menu.rs` 1-1252 (the only object-explorer source outside `tools/`; no `tree*` or
`object_explorer/` exists). Also checked: `app/work.rs` 225-245 and 2030-2120 (session handlers),
`gogosql-data/src/admin.rs` 436-466 and 1479-1506 (`set_variable`, `drop_object`), `admin/apply_sql.rs`
read-only guard (line 533), egui 0.38 `memory/mod.rs` `Areas::end_pass`.

## Summary: 0 alta, 1 media, 3 bassa

### [MEDIA] Every toast leaves a permanent egui area behind: unbounded memory and per-frame sort cost

`crates/gogosql-ui/src/shell/toasts.rs:202,208` (`Id::unique(("toast", toast.entry.id))` + `egui::Area::new(id)`)

Each toast is drawn in its own `egui::Area` keyed by the notification's UUID. egui 0.38 never forgets
an area: `Areas` keeps its `areas` map and its `order: Vec<LayerId>` forever, and `Areas::end_pass`
(egui `memory/mod.rs:1452-1494`) sorts `order` and rebuilds `order_map` from it **every frame**. Nothing in
the app removes them (no `areas_mut` call anywhere).

Scenario: a day-long session with the scheduler, auto-refreshing dashboards or many query
notifications shows thousands of toasts; each adds a layer that stays in memory and in the per-frame
sort/hash rebuild and in `layer_id_at` hit testing, for the life of the process. Violates rule 4
(bounded caches, no growing per-frame work).

Fix: draw the whole stack in one `Area` with a fixed id (e.g. `Id::new("toast_stack")`, `Order::Tooltip`),
laying the toasts out inside it with per-toast `ui.interact` ids (`id.with(entry.id)`) for the card and
close button; or use a fixed pool of slot ids. Add a unit/kittest test that pushes many toasts and
checks the number of layers in `ctx.memory(|m| m.areas().order())` stays bounded.

### [BASSA] Escape on the sessions page hides the page instead of cancelling a pending deletion

`crates/gogosql-ui/src/shell/sessions_page.rs:71-77` (and `257-269`)

The page-level Escape is skipped while renaming or creating, but not while a card shows the delete
confirmation (`confirm_delete`). Pressing Escape on "Delete this session?" closes the whole page
(`HideWorkSessions`), whereas the user expected Escape to mean "Cancel" as it does
in the rename and new-session fields. Fix: when `confirm_delete.is_some()`, consume Escape to clear it
instead of hiding the page (one rule: Escape closes the innermost open mode). Add a kittest case.

### [BASSA] Explorer layout changed from the View menu bypasses the command queue

`crates/gogosql-ui/src/shell/titlebar.rs:312-323` (also `workspace/pref_sections.rs:318`)

The title bar writes `state.settings.ext.explorer_layout` and calls `save_settings()` directly, against
the convention "Every user action is an `AppCommand`"; the same mutation is duplicated in the preferences
section and in `app/work.rs:240` (restore). Fix: one `AppCommand::SetExplorerLayout(ExplorerLayout)`
handled in one place (save settings, record it on the active work session, show the explorer), used by
the menu and preferences.

### [BASSA] Bulk "Export" ignores views-only selections and its enabled rule disagrees with its sources

`crates/gogosql-ui/src/admin/explorer_menu.rs:788-812`

The entry is enabled only when the selection contains a table (`!tables.is_empty()`), but the sources it
passes are every relation (`is_relation()`, views included). Selecting only views (or materialized
views) shows Export disabled with "Admin_NotSupported" although the export wizard can export views; a
mixed selection exports the views too. Fix: compute the relation list once and use it both for
`enabled` and for `sources`.

## Previous fixes re-checked

- Toast texts cached per language version (`toasts.rs:40-54`): correct.
- `tasks.active_count()` in the status bar (`statusbar.rs:114`): no Vec built, correct.
- Toast order `Tooltip` over dialogs, caption-button/indicator accessible names, resize handle names:
  present and correct.
- `admin_view_command` shared by the title bar Server Log and the Server menu: correct.
- Destructive explorer actions go through `ApplySql`, whose read-only guard (`apply_sql.rs:533`) blocks
  them unless `read_only_ok`: correct.

## Resolution

All 4 fixed: toasts reuse a fixed pool of areas; Escape cancels a pending session deletion first; the explorer layout goes through AppCommand::SetExplorerLayout and one AppState setter; bulk Export follows one rule for tables, views and materialized views.
