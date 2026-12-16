# Preferences and accessibility

Preferences decide how GoGoSql looks and behaves: theme, scale and fonts, editor and grid
formatting, execution limits, keyboard shortcuts, privacy and the screen lock. GoGoSql can also
be used entirely from the keyboard and with a screen reader.

![Preferences](../screenshots/03-preferences.png)

## Preferences window

- **Where:** Tools > Preferences… (Ctrl+,).
- **How:** sections in a sidebar: General, Appearance, Editor, Results, Execution, Safety by
  environment, Keyboard, Privacy and security, Work sessions, and further sections for the
  assistant, MCP, external tools and plugins. **Search settings** filters the sections and
  highlights the matching options. Changes show at once; **Cancel** puts back only what the
  dialog changed, and **Save** writes only those settings, so a setting changed elsewhere while
  the dialog is open (a remembered answer, the privacy toggle) is kept.

## Theme and appearance
The whole interface follows one design system: dark is the default theme and light its faithful
translation; IBM Plex Sans for the interface and a monospace font for SQL and data (both bundled, OFL);
surfaces step down from the window to the work area (editor and result grid are the calmest);
**Run** is the only filled colour of a view (orange, dark text); a dialog's confirm is violet;
links, focus and the active tab's line are cyan; states (connected, warning, error, information)
are always said with a word or an icon on a soft tint; a connection's own colour shows only as a
3 px band on its document tabs, connection rows and the status bar, never as a fill. Text reaches
a 4.5:1 contrast on every surface in both themes, control borders and the focus ring 3:1.


- **Where:** Preferences > Appearance.
- **How:**
  - **Theme**: Dark, Light, Follow the system. Follow the system is the default; when the
    system states no preference (a plain X11 session, for one) it shows the dark theme, the
    design's default.
  - **High contrast** strengthens text and borders in either theme.
  - **Reduce motion** (off by default) makes every interface animation instant: dialogs
    fading and rising into place, toasts sliding in and out, accordion sections unfolding and
    the main area fading in when you switch work session (120 ms each, the longest any
    interface transition takes),
    hover and selection fills of buttons, list, sidebar and explorer rows and session cards
    (100 ms). Progress bars keep moving. Animations run only while something changes: an idle
    window draws nothing.
  - **Interface scale** from 0.75 to 2.0.
  - **Editor font file**: a `.ttf`/`.otf` font for the SQL editor (read in the background, at
    most 64 MiB, and checked with the renderer's own font parsers; the editor uses it as soon as
    it is read). A file that is not a TrueType or OpenType font (a text file, a web font, a
    truncated download) is not installed: the editor keeps its own bundled monospace font and the field shows
    "The editor font … is not used: …" with code GGS-PREF-0001, at start-up too.
  - **Explorer layout**: Default, Unified, Grouped, Selector, Columns, Tabs (also in the View
    menu).
- **Notes:** Preferences > General holds the interface **Language**. It also holds **Check for updates at start** (on by default; see [updates](updates.md)).

## Editor

- **Where:** Preferences > Editor.
- **How:** **Tab width**, **Insert spaces for Tab**, **Word wrap**, **Auto-complete while
  typing**, **Underline unknown tables and columns while typing**, **Editor font size** (8–32),
  **Show line numbers**.

## Results grid

- **Where:** Preferences > Results.
- **How:** **Date format** (strftime pattern, e.g. `%Y-%m-%d %H:%M:%S`), **NULL shown as**,
  **Thousands separator**, **Alternate row shading**,
  **Results one under the other**, **Colour values by type**, **Maximum rows
  per result** (only the rows fetched are capped; the statement runs as written; each SQL editor
  can override it from its header).
- **Notes:** a Date format with an invalid specifier (`%Q`, a lone `%`) is shown in red, in a red outline, with the
  reason on hover, and dates keep the standard format until it is fixed.

## Execution

- **Where:** Preferences > Execution.
- **How:** **Statement timeout (0 = none)** in seconds; **Warn about UPDATE/DELETE without
  WHERE**. The timeout bounds every statement you start: editor runs, data editor pages, grid
  helpers (foreign-key descriptions, Load more) and panels. Per-environment safety rules are described in [Connections](connections.md).

## Keyboard shortcuts

Every main command can be rebound, starting from a preset.

- **Where:** Preferences > Keyboard.
- **How:**
  - **Preset**: GoGoSql (the defaults), "F5 to run", "Alt+X script", "Ctrl+Alt+L format".
    "F5 to run" cancels with Alt+Break; a binding written as "Break" or "Pause" is the
    Pause/Break key.
  - The editor's **Switch database** (Ctrl+9), **Switch schema** (Ctrl+0) and **Duplicate line**
    (Ctrl+Shift+D) are rebindable like the other commands.
  - The result grid's keys have their own entries, from "Grid: undo" to "Grid: delete rows"
    (undo, redo and its second key Ctrl+Y, find, replace, Tab for the record view, F2 and Enter
    to edit a cell, Delete for rows). Rebinding them never changes the SQL editor's keys that
    share the same default, and the other way round.
  - Each command shows its key; click it and **Press keys…** to record a new one, or **Reset**
    to go back to the default (saved like any other change, and undone by **Cancel**). A command can be left **(none)**. The key pressed while
    recording is only recorded: it does not also run its current command.
  - A key given to two commands of the same scope (the grid's keys apart from the rest) shows
    "Same key as …" beside both. No preset gives one key twice: "Alt+X script" moves Reset
    layout to Ctrl+Alt+Shift+R, "Ctrl+Alt+L format" moves Lock to Ctrl+Alt+Shift+L and New
    connection to Ctrl+Alt+Shift+N.
  - Menus show the keys in force.
  - When one shortcut contains another (Ctrl+Alt+L and Ctrl+L), the one with more modifiers
    wins: Ctrl+Alt+L locks, it never runs Explain.
- **Notes:** on macOS Ctrl is Cmd and Alt is Option.

## External tools

Programs of your own, started from the editor with the connection and the text in front.

- **Where:** Preferences > **Extensions**; the **Extensions** menu runs them and **Configure
  tools…** opens this section.
- **How:**
  - **Add tool**, then **Name**, **Program**, **Arguments (one per line)** and **Working
    folder**. The program is started directly, never through a shell. In the arguments
    `${connection}`, `${provider}`, `${host}`, `${port}`, `${database}`, `${user}`,
    `${selection}` (the selection, or the whole text), `${text}` and `${file}` are replaced, in
    one pass: a value that itself contains `${…}` is passed as written.
    Passwords are never offered.
  - **Send the selection to standard input** writes the selection to the program.
  - **Output**: **SQL editor** (a new editor with the output), **Grid (CSV)** (a window with the
    output read as CSV: comma, semicolon or tab, quoted fields; only the rows in view are drawn,
    and **Copy all** copies it as tab-separated text) or **Notification**.
- **Notes:** a program running longer than 300 s is stopped. Output beyond 16 MiB is cut, with
  "[Output cut at 16 MiB]" at its end; the program still runs to its end. **Remove tool** deletes
  one. A program that exits while a process it started still holds its output open is
  reported 2 seconds after it exits, with the output read by then.

## Packs

- **Where:** Preferences > **Extensions**: **Export pack…** and **Import pack…**.
- **How:** a pack is a `*.gogosql-pack.json` file with the external tools, the editor templates
  and the user reports. Importing merges templates and reports by name at once: an item with the
  same name is replaced, the others are added ("3 items imported."). External tools are programs
  the app starts, so a pack never adds or changes one on its own: the tools it would add or
  change are listed under "The pack also adds or changes these external tools (programs the app
  starts). They were not applied:", one line per tool with the program it starts ("psql starts
  powershell"); **Apply them too** takes them, **Keep mine** leaves the list as it was. The file
  is built, written and read in the background. A file that is not a pack is refused with "The
  file is not a GoGoSql extension pack."; one that is not valid JSON with "The file is not a
  valid extensions pack." (`GGS-SET-0002`) and the parser's message.

## Export and import of settings

- **Where:** Preferences, footer: **Export settings…** and **Import settings…**.
- **How:** the settings go to a JSON file, written and read in the background; the file is
  replaced whole or not at all, and a failure is shown with its code (`GGS-SET-0003` when the
  settings cannot be written as JSON). Imported
  settings show in the window and are kept only when you save. Security settings that the file
  would change are held back and listed under "The file also changes these security settings.
  They were not applied:": **MCP server (mode, powers, remote access, allowed connections)**,
  **Assistant: on or off, provider and address (where the API key is sent), sending the schema,
  running generated reads without asking**, **Remember connection passwords in the system
  keychain**, **External tools (programs
  the app starts)**, **Lock PIN**, **Safety rules per environment and the warning about writes
  without WHERE**, **History privacy and privacy mode** and **Idle lock and idle disconnection
  timers**; under the external tools, each tool the file adds or changes is listed with the
  program it starts. **Apply them too** takes them from the file; **Keep mine**
  leaves the current values. A file that is not valid settings JSON is refused with "The file is
  not a valid GoGoSql settings file." (`GGS-SET-0001`) and the parser's message. If a file job stops without an answer, "The file operation stopped
  unexpectedly. Try again." is shown and the buttons are usable again. An API key that the system
  keychain refuses on **Save** is reported as "The API key could not be saved in the system
  keychain", with the keychain's message.

## Keyboard navigation

The whole application works without a mouse.

- **Where / How:**
  | Action | Keys |
  |---|---|
  | Move the focus to the next panel | Ctrl+F7 |
  | Move inside a panel | Tab, Shift+Tab, arrows |
  | Context menu of the focused item (explorer node, grid cell…) | Shift+F10, Menu key |
  | Open anything | Ctrl+P |

## Screen readers

Controls carry names for assistive technology: explorer nodes are announced as tree items with
their caption, grid cells with their column name and value, every combo box with its label, and
the ER diagram's tables (name, columns, keys) and relationships, which Tab and the arrow keys
reach.

## Lock with PIN and idle disconnect

- **Where:** Preferences > Privacy and security; Tools > Lock now (Ctrl+Alt+L) once a PIN is set.
- **How:**
  - **Set PIN** (at least 4 characters) / **Remove PIN**. The PIN is stored as a salted, iterated hash, computed in the background (a spinner shows meanwhile), and checked in constant time; when the system gives no random bytes for the salt, Set PIN shows the coded error (`GGS-SEC-0003`) and keeps the old PIN. It is a
    convenience lock for an unattended window, not protection of the data: a short PIN read from
    a copied settings file can be found by trying them all.
  - **Lock after idle** (minutes, 0 = never) covers the window until the PIN is typed: an
    opaque cover hides the whole workspace from the first frame, with the lock card (PIN field
    and **Unlock**) drawn on top of it. The PIN
    is checked in the background; after a wrong one **Unlock** stays disabled a little longer
    each time (up to 1.5 seconds), while the window keeps drawing.
  - **Disconnect after idle** (minutes, 0 = never) closes idle connections; their tabs stay open
    and reconnect on use. A connection still running something (a query, a script, an export)
    or holding an open transaction is left open.
  - While the window is locked, notifications wait behind the cover and appear once it is
    unlocked. So does any dialog opened meanwhile (a quit confirmation when the window is
    closed, a scheduled job's question): it waits underneath the lock screen and shows after the
    PIN.

## Where settings and logs are kept

Settings live in the profile folder: `%APPDATA%\GoGoSql` on Windows, `$XDG_CONFIG_HOME/GoGoSql`
(or `~/.config/GoGoSql`) on Linux and macOS; `GOGOSQL_DATA_DIR` points the application at another
folder. The `logs` folder inside it keeps one file per day, the newest 14; `GOGOSQL_LOG` sets the
log filter. A window that cannot open writes the reason to the log and, on Windows, shows it in a
message box ("GoGoSql could not open its window: …").
