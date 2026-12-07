# Audit: Interface: overlays and dialogs (cycle 4)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 4: crates/gogosql-ui/src/overlays/

Read fully: mod.rs, about.rs, confirmation.rs, connection_editor.rs, connections_io.rs, local_history.rs,
lock.rs, palette.rs, panes.rs, password_prompt.rs, preferences.rs, search.rs, server_properties.rs,
sql_preview.rs, transfer_history.rs, wizard.rs, work_sessions.rs.
NOT read: export_wizard.rs and import_wizard.rs (covered by the cycle-3 transfer-wizards audit,
docs/audits/2026-12-07-c3-transfer-wizards.md). Only a grep hit is noted for import_wizard.rs:1708.

## Summary: 0 alta, 9 media, 7 bassa

### [MEDIA] Connection editor: Test and Connect drop the typed password for "Ask every time" connections
`connection_editor.rs:220-232` (`descriptor()`), used by `start_test` (:247) and `start_connect` (:263).
`descriptor()` removes the password parameter whenever `Session.PasswordSource` is not `Saved`. That rule
is right for *saving*, but the same descriptor is handed to `manager.test`/`manager.connect`, which open
the session directly (the password prompt only lives in `app/work.rs:1033` for `AppCommand::Connect`).
Scenario: new PostgreSQL connection, Password source = Ask, password typed, press Test -> the server
gets no password, authentication fails; Connect fails the same way, and no prompt appears.
Fix: one owner for the rule - build the runtime descriptor with the typed password and strip it only in
the descriptor written by `save_connection` (or route Connect through `AppCommand::Connect` so the prompt
is used). Add a unit test.

### [MEDIA] Transfer history "Repeat" opens a saved connection bypassing the password prompt
`transfer_history.rs:150-156` (`connect`), used at :176 and :200. `manager.connect` is called directly
with the saved descriptor; an "Ask every time" connection has no password stored, so the repeat fails
with an authentication error instead of asking. Same root as the finding above (connect paths that skip
`AppCommand::Connect`'s prompt): give the prompt a single entry point that returns the session.

### [MEDIA] Search overlay: hits are opened against whichever connection is selected now
`search.rs:391-408` (session combo, never disabled, never clears hits) and `:505-529`.
Hits belong to the session the search ran on, but a click uses `self.session.clone()`. Scenario: search
data on "prod", switch the combo to "dev", click a hit -> `OpenDataFiltered` runs the prod table name and
filter on dev (wrong table or an error); a running search also keeps going on the old session.
Fix: store the searched session with the results (or clear hits and cancel on change; disable the combo
while busy).

### [MEDIA] Search overlay: Close leaves the search running on the server
`search.rs:540-542`. The Close button returns `Close` without cancelling `self.running`; only Escape
(`cancel`, :548) cancels. `Pending` has no `Drop` (tasks.rs), so the task keeps issuing
`SELECT COUNT(*) ... LIKE` over every table of the database after the dialog is gone.
Same in `server_properties.rs` (no `cancel` override at all; its reads also ignore the cancel token at
:193) and `palette.rs:428-430` (choosing with the mouse leaves object searches running).
Fix: call `self.cancel(state)` on every close path (or make the host call `cancel` on any close).

### [MEDIA] Preferences overwrites `settings.ext` every frame and saves the whole `ext` block
`preferences.rs:210` (`state.settings.ext = self.edited.ext.clone()` each frame) and `merge_changes`
(:131-154), which compares only top-level keys - `ext` (not flattened, abstractions/settings.rs:16) is one
key. Two effects: (1) a full clone of `ExtendedSettings` (BTreeMap of shortcuts, Vec of external tools,
many strings) per frame (rule 4); (2) anything written to `ext` while the dialog is open is reverted
next frame and on Save, contradicting the "anything else that moved is kept" comment. Concrete: a
reconnect prompt answered with "Remember" (`app/work.rs:1920`, `reconnect_answer`) or a privacy toggle
while Preferences is open is lost. Cancel (`restore`, :52) likewise overwrites all of `settings`.
Fix: apply live preview only on change; merge field-wise inside `ext` (flatten in the diff), and make
Cancel restore only what the dialog changed.

### [MEDIA] PBKDF2 and file I/O on the UI thread (connections export/import, lock screen)
`connections_io.rs:41-83` (`finish`): `export_connections`/`import_connections` with a passphrase run
PBKDF2 with 310 000 rounds (persistence/workspace.rs:208) plus `std::fs::write`/`read`, on the UI
thread. `lock.rs:73-86`: `verify_salted_hash` (100 000 rounds) on the UI thread and then
`std::thread::sleep` up to 1.5 s per wrong PIN. The window freezes (notably in debug builds), against
"the interface never blocks". Fix: run both on the task service and poll; do the back-off as a
deadline (disable the button until `time >= retry_at`) instead of sleeping.

### [MEDIA] Check boxes without an accessible name
`work_sessions.rs:48` (`ui.checkbox(chosen, "")`, connection name drawn as a separate label),
`wizard.rs:196` (`ui.checkbox(&mut on, "")` for Boolean format settings; the name is in the other grid
column). Screen readers announce an unnamed check box. (import_wizard.rs:1708 has the same pattern; out
of this audit's scope.) Fix: pass the label to the checkbox or set `widget_info` with the label; extend
`tests/combo_accessible_names.rs` (or a sibling) to catch `checkbox(_, "")`.

### [MEDIA] Per-frame rebuilding of large lists
- `palette.rs:306-320` `matches()` every frame: `to_lowercase` + `Vec<char>` per entry for every
  tab/command/bookmark/connection/saved query/object, then clones up to 60 `Entry`s (with
  `MetadataNode`, `Bookmark`, descriptors). Recompute only when the query or the entry set changes.
- `search.rs:477` clones every `Hit` (including data-search `detail`, the whole OR-joined WHERE text)
  each frame.
- `server_properties.rs:236-244` lower-cases every cell of every row per frame to filter (table sizes can
  be thousands of rows); `facts()` is rebuilt every frame (:530).
- `transfer_history.rs:353-375` rebuilds title/details/date strings for every history entry per frame.
Rule 4 ("no heavy work or allocation per frame"). Fix: cache the filtered/derived rows, invalidate on
query or data change.

### [MEDIA] Errors shown as raw `to_string()` instead of the translated, coded message
`search.rs:368`, `server_properties.rs:208`, `connections_io.rs:66,122`. The connection editor uses
`state.reporter.translate(...)` + `error_text`; these dialogs show the untranslated English Display text
without the GGS code, against "errors carry a code and a localization key".
Fix: route through `state.reporter.translate` (shared helper).

### [BASSA] White glyph colour hard-coded outside theme.rs
`about.rs:31` `Color32::WHITE` for the app glyph on the gradient tile. Rule 1. Add a token (e.g.
`on_title_bar`) to theme.rs.

### [BASSA] Dead variable kept alive
`connection_editor.rs:383` `let p = Palette::of(...)` and `:491` `let _ = p;` - unused. Remove both.

### [BASSA] "Remember my answer" ignored for "Reconnect chosen"
`work_sessions.rs:87-92` sends `remember: None` even when the box is ticked, silently. Either disable
the check box's effect visibly for that button or remember "chosen" (or hide the option).

### [BASSA] "No results" shown before any search ran
`search.rs:478` shows `Search_NoResults` as soon as text is typed (hits empty, nothing running). Track a
`searched` flag.

### [BASSA] Data search hides per-table query failures
`search.rs:221-225`: a failing `COUNT(*)` (cast not allowed for a type, permission denied) becomes count 0;
the user sees "no results" with no hint some tables were not searched. Count failures and show them.

### [BASSA] Local history: failure to keep the replaced text is swallowed
`local_history.rs:182` `let _ = state.stores.local_history.add(...)` (also sync disk write on the UI
thread) - the comment promises the restore can be undone from here; if the write fails the user is not
told. Report the error (`state.report`).

### [BASSA] Small synchronous reads on the UI thread at dialog open
`palette.rs:212` (`bookmarks.load()`), `local_history.rs:31` (`revisions()` directory listing),
`transfer_history.rs:238,250,295` (history load and `import_definition::read`). Usually small, but on a
slow/network profile folder the UI stalls. Move to background tasks like the saved-query listing.

## Earlier fixes checked
- c2 "Text fields without an accessible name": the overlays read here now name every TextEdit
  (`name_field` / `keyboard::named` / `widget_info`) - correct.
- c3 "Saved-query palette reads every .sql file": now reads only `KEYWORD_LINES` lines on a background
  thread, with a test - correct.
- c2 data-search LIKE literal: `contains_pattern` now escapes via the dialect with `ESCAPE '!'`, tested -
  correct.

## Resolution

All 16 fixed: typed passwords used by Test/Connect but never saved for Ask connections; Repeat goes through the normal connect and prompt; search hits keep their connection; closing a dialog cancels its work; preferences merge field by field and Cancel restores only what changed; PBKDF2 and the PIN check off the UI thread with a non-blocking back-off; named check boxes with a guard test; cached lists; coded errors; theme token for the title bar glyph.
