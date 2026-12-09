# Work sessions are the centre of GoGoSql

A work session is a named set of open tabs, open connections and panel layout: one per project or
customer. GoGoSql is organised around them. Every start opens on the sessions page, the
session in front is always visible (title bar, status bar, window title, Sessions panel), and
switching between sessions closes nothing: each one is found exactly as you left it, also the
next time GoGoSql starts.

![The work sessions page](../screenshots/25-sessions.png)

## The work sessions page

The start screen and the place where sessions are managed.

- **Where:** shown every time GoGoSql starts, with the last session's card already selected, so
  Enter carries on where you left off; at any time from the title-bar selector (**All sessions…**), File > Work sessions… (Ctrl+Alt+S), the
  session name in the status bar, the Sessions panel, or "Work sessions…" in Open anything
  (Ctrl+P). It covers the main area; **Back to the current session** (or Esc) returns to the tabs.
- **How:**
  - One card per session: its colour, its name (**Current** on the one in front), the number of
    connections and tabs, the names of its connections (masked in privacy mode) and when it was
    last used ("Used today", "Used yesterday", "Used 3 days ago", or the date).
  - A click on a card, or Enter on it with the keyboard, opens the session.
  - The card's menu (the **Session actions** button or a right click): **Open**, **Rename**,
    **Duplicate**, **Change colour**, **Delete**. Delete asks first ("Delete this work session and
    its tabs?") and is not offered for the session in front; Escape cancels that question first,
    and only a second Escape leaves the page.
  - The **New session** card asks for a name and a colour (the first colour no session uses is
    preselected); **Create** opens the new, empty session.
- **Notes:** every card and button can be reached with Tab and has an accessible name. The page
  reads the sessions from memory: nothing is read from disk while it is shown. Opening a
  document while the page is shown (for example from a menu) opens the last session first.

## Session selector in the title bar

- **Where:** the pill right of the menus: the session's colour dot, its name and a chevron.
- **How:** a click lists the sessions (the current one ticked, each with its colour dot); a
  click on one switches to it. Below: **New session…**, **All sessions…** and **Rename…** (the
  current session, renamed on its card). The rest of the title bar still moves the window.

## Sessions panel

- **Where:** View > Sessions; in the default layout it has its own group at the top of the left
  column, above Object Explorer and Connections.
- **How:**
  - A tree with each session (colour, name, a tick on the current one); unfolding one shows the
    number of connections and tabs, its connections and its tabs.
  - Double-click a session to switch to it, or a tab to switch to its session and bring the tab
    to the front.
  - Right click a session: **Open**, **Rename…**, **Duplicate**, **Change colour**, **Delete…**
    (asked on the session's card).
  - The **New session…** and **All sessions…** buttons at the top.

## Session colour

- Each session has one of eight colours (Blue, Teal, Green, Amber, Orange, Red, Pink, Violet),
  lighter in the dark theme. A new or duplicated session takes the first colour no other session
  uses; sessions saved by older versions get one by position.
- The colour draws a thin strip along the bottom of the title bar (with a faint hairline above it,
  so every colour stays visible on the title bar's blue), rings the title-bar selector,
  tints the session's segment at the left of the status bar (a click on it shows every session)
  and marks the session's card and tree entry.
- The window title (taskbar) reads "GoGoSql — <session name>".
- Change it from a card's or the panel's **Change colour**.

## What a session keeps

- **How:**
  - Switching keeps the session you leave as it is; the tabs of the new one come back.
  - A session keeps the open documents with their state (SQL text and caret, unsaved text
    included, connection of each editor, data editor filters and pending grid edits, the
    object of each designer, ER diagram, query builder, activity monitor, debugger,
    dashboards with their unsaved tiles, monitors with their query and connections, and Query
    Store with its view), the tab in front, the panel layout and the explorer layout.
- **Notes:** the active work session cannot be deleted. The first session is called "Default".
  When the sessions file cannot be read at start (another program holds it), each save first
  tries the file again: while it is still unreadable the save is refused (`GGS-STORE-0002`) and a
  notification says so once, so the sessions in it are not lost; once it can be read again, what
  it holds is set aside as `work-sessions.json.unreadable-<time>` before the new state is
  written. A damaged file is set aside the same way. Bookmarks, the query history, the export
  and import histories, the saved connections, the window placement, scheduled tasks, saved
  exports, the preferences, the kept deployment cart (`deployment-cart.json`), the explorer's
  favourites, hidden patterns and folders (`explorer.json`) and `workbench.json` (templates,
  reports, saved filters, virtual keys, run and formatter options) follow the same rule: each file has one store for the whole
  process, so a failed read is remembered by every later save of that file. The MCP server reads
  the work sessions, bookmarks and query history through the window's own stores, so it always
  sees what the window wrote. Adding or removing a bookmark, and adding a saved export, read and
  write the file as one step, so two changes at once (the window and an MCP client) both land.
  Two preference saves at once leave the file and the settings in use agreeing on the last one.
  Every one of these files is read and written in the background, never while a frame waits:
  the preferences, the explorer's file and the panel layout (written atomically at exit, so a
  kill never leaves half a file) included. A kept cart or explorer file that cannot be read is
  reported ("The kept deployment cart could not be read…", "The explorer preferences could not
  be read…").

## Reconnecting a session's connections

- **Where:** Preferences > Work sessions: **When a session opens** (Ask, Reconnect all,
  Don't connect).
- **How:** when the session you open used connections that are not open, GoGoSql asks:
  **Reconnect all**, **Reconnect selected** (tick the ones you want) or **Don't connect**.
  **Remember my answer** stores the choice in the preference above; a remembered answer is all
  or none, so **Reconnect selected** is disabled while the box is ticked.
- A restored SQL editor only ever takes the connection it was saved with: whichever connection
  answers first, an editor waiting for another one stays unconnected until its own opens, so a
  script written for one server never lands on another.
- Reopen closed tab (Ctrl+Shift+T) on a tab whose connection was deleted shows "The tab cannot
  be reopened" (a SQL editor still reopens, unconnected).

## Unsaved work

Unsaved scripts are never lost, and modified tabs are marked.

- **Where:** document tabs; the quit and close questions.
- **How:**
  - A dot (`•`) before a tab's title marks unsaved text or uncommitted changes (grid edits,
    open transactions, designers).
  - Scripts never saved to a file are kept in the app data and come back next time; you decide
    later whether to save them.
  - On quit, GoGoSql only asks about what cannot come back live: open transactions, result
    grid edits never applied to the database, and unapplied designer changes, listed by name.
    Data editor edits not yet applied travel with the work session and come back with the tab,
    so they are not asked about.
  - Result grid edits are not a transaction, so they are asked about first and never
    "committed": **Review edits** stops the quit and brings the first edited tab to the front,
    where the grid's Apply and Revert decide; **Discard edits and quit** forgets them and quits
    (**Discard edits and continue** when a transaction is open too, which is asked about next).
  - With an open transaction the choice is **Commit and quit** or **Roll back and quit** (the
    other listed changes are discarded either way); without one it is **Discard and quit**. The
    commit or rollback runs in the background; if it fails the quit stops and the error is
    shown. Closing the window again while the question is open asks nothing more.
  - Quitting (File > Exit or closing the window) saves the work session and closes the
    connections in the background; the window closes when they are closed, or after 5 seconds
    when a server does not answer.
  - Scripts are opened and saved in the background ("Opening …", "Saving …" in the task
    list). A save writes a temporary file beside the script and then replaces it, so a full
    disk or a dropped network share never leaves a truncated script. Scripts larger than 32 MB
    are not opened in the editor, whether from File > Open, a bookmark or Open anything.
    A script is read as UTF-8 (a byte-order mark dropped) or as UTF-16 when it starts with a
    UTF-16 byte-order mark; any other encoding is refused with "The script is not UTF-8 or
    UTF-16 text (invalid byte at offset …)" (`GGS-SCR-0001`). Run SQL file, restores and
    scheduled scripts read files by the same rule.
  - Closing a single modified tab asks first ("Unsaved changes").
- **Notes:** a data editor's restored pending edits are dropped, with a message, when their row
  or column no longer exists.
