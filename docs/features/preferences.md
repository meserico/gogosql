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
  highlights the matching options.

## Theme and appearance

- **Where:** Preferences > Appearance.
- **How:**
  - **Theme**: Follow the system, Light, Dark.
  - **High contrast** strengthens text and borders in either theme.
  - **Reduce motion** (off by default) makes every interface animation instant: dialogs
    fading and rising into place (180 ms), toasts sliding in and out (180 ms), accordion
    sections unfolding and the main area fading in when you switch work session (150 ms),
    hover and selection fills of buttons, list, sidebar and explorer rows and session cards
    (100 ms). Progress bars keep moving. Animations run only while something changes: an idle
    window draws nothing.
  - **Interface scale** from 0.75 to 2.0.
  - **Editor font file**: a `.ttf`/`.otf` font for the SQL editor.
  - **Explorer layout**: Default, Unified, Grouped, Selector, Columns, Tabs (also in the View
    menu).
- **Notes:** Preferences > General holds the interface **Language**.

## Editor

- **Where:** Preferences > Editor.
- **How:** **Tab width**, **Insert spaces for Tab**, **Word wrap**, **Auto-complete while
  typing**, **Underline unknown tables and columns while typing**, **Editor font size** (8–32),
  **Show line numbers**.

## Results grid

- **Where:** Preferences > Results.
- **How:** **Date format** (strftime pattern, e.g. `%Y-%m-%d %H:%M:%S`), **NULL shown as**,
  **Thousands separator**, **Alternate row shading**, **Colour values by type**, **Maximum rows
  per result** (only the rows fetched are capped; the statement runs as written; each SQL editor
  can override it from its header).

## Execution

- **Where:** Preferences > Execution.
- **How:** **Statement timeout (0 = none)** in seconds; **Warn about UPDATE/DELETE without
  WHERE**. Per-environment safety rules are described in [Connections](connections.md).

## Keyboard shortcuts

Every main command can be rebound, starting from a preset.

- **Where:** Preferences > Keyboard.
- **How:**
  - **Preset**: GoGoSql (the defaults), "F5 to run", "Alt+X script", "Ctrl+Alt+L format".
  - Each command shows its key; click it and **Press keys…** to record a new one, or **Reset**
    to go back to the default. A command can be left **(none)**.
  - Menus show the keys in force.
  - When one shortcut contains another (Ctrl+Alt+L and Ctrl+L), the one with more modifiers
    wins: Ctrl+Alt+L locks, it never runs Explain.
- **Notes:** on macOS Ctrl is Cmd and Alt is Option.

## Export and import of settings

- **Where:** Preferences, footer: **Export settings…** and **Import settings…**.
- **How:** the settings go to a JSON file. Imported settings show in the window and are kept
  only when you save.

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
  - **Set PIN** (at least 4 characters) / **Remove PIN**. The PIN is stored as a salted, iterated hash and checked in constant time. It is a
    convenience lock for an unattended window, not protection of the data: a short PIN read from
    a copied settings file can be found by trying them all.
  - **Lock after idle** (minutes, 0 = never) covers the window until the PIN is typed.
  - **Disconnect after idle** (minutes, 0 = never) closes idle connections; their tabs stay open
    and reconnect on use. A connection still running something (a query, a script, an export)
    or holding an open transaction is left open.
  - While the window is locked, notifications wait behind the cover and appear once it is
    unlocked.
