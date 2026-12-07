# Audit: Interface: overlays and dialogs (cycle 8)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 8: crates/gogosql-ui/src/overlays/ (except export_wizard.rs, import_wizard.rs)

Read fully with the Read tool: mod.rs 1-389, about.rs 1-83, confirmation.rs 1-133, connection_editor.rs
1-937, connections_io.rs 1-294, local_history.rs 1-224, lock.rs 1-126, palette.rs 1-519, panes.rs 1-257,
password_prompt.rs 1-93, preferences.rs 1-311, search.rs 1-638, server_properties.rs 1-649,
sql_preview.rs 1-96, transfer_history.rs 1-575, wizard.rs 1-320, work_sessions.rs 1-112 (5756 lines).
I also read the code these files depend on where a finding turned on it: stores.rs `kept_descriptor`,
results/file_io.rs `read_limited`, pref_sections.rs shortcuts, the dialects' `cast_to_text`, and
commands.rs/app.rs for `CloseOverlay`.

## Summary: 0 alta, 4 media, 6 bassa

### [MEDIA] Preferences: a removed map entry is never merged, so "Reset" on a shortcut is lost
`preferences.rs:163-180` (`merge_objects`), used by the preview (:239), Save (:247) and Cancel (:61).
`merge_objects` only walks the keys of `after`. A key that is in `before` but missing from `after` is
never removed from `merged`. `ExtendedSettings::shortcuts` is a `BTreeMap`, and the Keys section's
**Reset** button (`pref_sections.rs:548`, `ext.shortcuts.remove(id)`) removes an entry.
Scenario: the user binds Ctrl+K to a command and saves. Later they open Preferences, press Reset on
that row and then Save. `edited` has no entry, but `original` and `state.settings` both still have it,
so the custom binding survives the preview and the save. The reset never takes effect. Importing a
settings file that has fewer shortcuts fails the same way.
Fix: in `merge_objects`, after the loop, remove from `merged` every key that is in `before` but not in
`after`. Add a test next to `saving_keeps_extended_settings_changed_elsewhere` that removes a shortcut.

### [MEDIA] Local history: Restore is enabled after a failed read and empties the editor
`local_history.rs:75-86` and `:195-213`. When the revision read fails, `poll_reading` sets `text` to
`""`, for example when the revision was pruned or deleted after the listing, or is larger than
`MAX_LOAD_BYTES` (`read_limited` returns `Error_FileTooLarge`). `selected` stays `Some` and `reading`
becomes `None`, so **Restore** stays enabled. A click sends `ReplaceEditorText(document, "")`, which
replaces the whole editor text with nothing (the user has to undo it in the editor).
Fix: keep the read outcome, for example `text: Option<String>` or a `failed` flag. Enable Restore and
Copy only after a successful read, and show the error in the pane.

### [MEDIA] Search in data spells its own text cast per engine instead of using the dialect
`search.rs:132-140` (`text_cast`), used at :225. This is a second per-engine switch on the provider id
string, next to `Dialect::cast_to_text`, which every provider already implements (dialect.rs:77 and the
providers' dialects). That breaks the rule that engine-specific behaviour goes through the provider,
and the two switches already disagree. ODBC and any other provider not listed fall to
`CAST(x AS TEXT)`, while the ODBC dialect gives `CAST(x AS VARCHAR(4000))`.
Scenario: Search in data over an ODBC connection to SQL Server builds
`LOWER(CAST(col AS TEXT)) LIKE …`. SQL Server rejects `LOWER` on `text`, so every table's `COUNT(*)`
fails and the dialog reports "N tables failed" with no hits.
Fix: delete `text_cast` and call `dialect.cast_to_text(&dialect.quote_identifier(&c.name))`. Add a
test that the search's condition uses the dialect cast.

### [MEDIA] The rule "a typed password is never saved" has no test
`stores.rs:119-139` (`kept_descriptor`). This is the cycle-4 fix for the connection editor: Test and
Connect now carry the typed password, and the store strips it on save. It is security-relevant, and
the cycle-4 finding asked for a unit test, but nothing in the workspace calls `kept_descriptor` from a
test or covers `save_connection` with an "Ask every time" descriptor. A later change, such as a new
save path that does not go through `save_connection`, or a password parameter renamed in a provider,
would write the password to `connections.json` without any test failing.
Fix: add unit tests. An Ask descriptor with a password loses it. A Saved one keeps it. A descriptor
without a password stays borrowed.

### [BASSA] `CloseOverlay` is dead, and its `pop_command` path would skip the dialog's `cancel`
`mod.rs:118-127`, `commands.rs:202`, `app.rs:869`. `AppCommand::CloseOverlay` is never built anywhere
in the workspace. If it were used, `pop_command` would remove the dialog without calling
`Overlay::cancel`. That would skip the Preferences restore of previewed settings, the password
prompt's `ConnectAbandoned`, the confirmation's `on_cancel` commands and the connection editor's
abandoned connect.
Fix: remove the command and `pop_command` (and its test lines), or make `pop_command` call
`overlay.cancel(state)` and honour its answer.

### [BASSA] Case-insensitive data search misses non-ASCII text on engines whose LOWER folds only ASCII
`search.rs:157-158` and `:229`. The pattern is lower-cased with Rust's Unicode `to_lowercase`, but the
column with the engine's `LOWER`. SQLite's built-in `LOWER` folds ASCII only.
Scenario: on SQLite, searching "MÜLLER" without Match case builds the pattern `%müller%`, but
`LOWER('MÜLLER')` is `'mÜller'`, so nothing is found.
Fix: on such engines lower only ASCII letters in the pattern (or ask the dialect how it folds case),
and add a note to the feature doc.

### [BASSA] Per-frame allocations still left in dialogs (rule 4)
- `work_sessions.rs:64-71` clones every `ConnectionDescriptor` twice per frame (`all`, `chosen`). Build
  the lists only when a button is clicked.
- `wizard.rs:204-208` builds a `Vec<String>` of allowed values for every Choice setting every frame.
  `widgets::combo` could take the `&'static str` slice.
- `local_history.rs:152` formats the date string of every revision per frame. Format it once, when
  the listing arrives.
- `server_properties.rs:264` (`self.sql(session)` builds the view query `String` for each table per
  frame), `:405` (`set_variable("x","1")` per frame) and `:422` (the SET statement rebuilt per frame).
  Cache support at construction and build the SQL on click.
- `search.rs:414` `state.sessions()` (a new Vec of Arcs) per frame. Use `wizard::OpenSessions`.

### [BASSA] Transfer history Delete and Clear write the history file on the UI thread
`transfer_history.rs:458-475` and `:501-512`. `stores.exports()/imports().delete/clear` rewrite the
history file synchronously in the frame. The cycle-4 fix moved the load to a task, but these writes
still stall the window on a slow or network profile folder. Run them on the task service, or through
the store's background writer as other stores do, and update the rows when they finish.

### [BASSA] Connections export/import: cancel does nothing, and imported saves run on the UI thread
`connections_io.rs:72` and `:95`: both tasks ignore the cancellation token (`move |_, _|`). The `Drop`
cancel (:169-175) therefore cannot stop an export: the file is still written after the dialog closes.
`:121-128`: `save_connection` for every imported connection runs synchronously in `finish`, so a large
import file stalls the frame. Check `cancel` before `std::fs::write`, and save the imported list in the
task.

### [BASSA] Search: Run stays enabled for a connection that has closed, and does nothing
`search.rs:78-80` and `:493`. `start` silently returns when the chosen session is no longer open, but
the button is enabled whenever `self.session.is_some()`.
Scenario: the user disconnects while the dialog is open, then presses Search: nothing happens and no
message appears. Disable the button with a reason (`on_disabled_hover_text`) when
`!session.is_open()`.

## Earlier fixes checked (cycle 4)
- Test/Connect use the typed password, and the store drops it on save (`kept_descriptor` in
  `save_connection`): correct, but untested (see above).
- Repeat goes through `W::Reconnect` and the shell's prompt (`transfer_history.rs:186-233`): correct.
- Search hits keep their session (`searched`), the combo is disabled while busy, and picking another
  connection clears the hits: correct.
- Closing cancels work: `Drop` on SearchOverlay, Palette, ServerProperties and ConnectionsIo, and
  `cancel` on ConnectionEditor: correct for Close/Escape/Enter. The one bypass, `pop_command`, is
  unused (see above).
- Preferences: the preview is applied only on change, and the merge works field by field inside
  `ext`: correct except for removed keys (see above).
- PBKDF2 off the UI thread (connections_io task, lock screen task), and the back-off is a deadline:
  correct.
- Named check boxes (`name_checkbox` in work_sessions and wizard): correct.
- Cached lists in palette, search (drawn under the lock), server_properties and transfer_history:
  correct.
- Coded errors through `overlays::error_message`: correct. `theme::ON_TITLE_BAR` in about.rs:
  correct. The dead `p` in connection_editor is gone. "Reconnect chosen" is disabled while Remember is
  ticked, with a reason. `searched` gates "No results". `failed` tables are counted. The local history
  write is off the UI thread. Small reads at open now run on tasks: correct.

## Resolution

All 10 fixed, plus the dashboards menu read of the first documents pass: shortcut resets survive the preferences merge; an unreadable local-history revision cannot be restored; search in data uses the dialect cast and case fold (SQLite folds Unicode through a registered function); tests for kept passwords; dead CloseOverlay path removed; history, export and import work in the background and stop on close; Search needs an open connection; one shared Engine enum.
