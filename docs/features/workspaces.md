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
    its saved connections and tabs, the names of its saved connections (masked in privacy mode;
    a connection moved to another session counts there at once) and when it was
    last used ("Used today", "Used yesterday", "Used 3 days ago", or the date).
  - A click on a card, or Enter on it with the keyboard, opens the session.
  - The card's menu (the **Session actions** button or a right click): **Open**, **Rename**,
    **Duplicate**, **Change colour**, **Delete**. Delete asks first, stating what goes with the
    session ("Delete this work session, its 2 tabs and its 3 saved connections (and their
    passwords)?"), and is not offered for the session in front; Escape cancels that question
    first, and only a second Escape leaves the page. Deleting closes the connections the session
    kept open and forgets its saved connections with their stored passwords.
  - **Duplicate** copies the session's tabs and its saved connections and folders: the copies
    get new ids (their passwords copied through the system secret store), and the copied tabs
    use the copies.
  - The **New session** card asks for a name and a colour (the first colour no session uses is
    preselected), with a **Custom colour…** swatch after the eight that opens the colour
    picker, and **Copy connections from** (a combo box: **None (start empty)** or one of the
    sessions); **Create** opens the new session: empty, or with a copy of that session's saved
    connections and folders (new ids, passwords copied through the system secret store, never
    into a file).
- **Notes:** every card and button can be reached with Tab and has an accessible name. The page
  reads the sessions from memory: nothing is read from disk while it is shown. Opening a
  document while the page is shown (for example from a menu) opens the last session first.

## Welcome tab
- **Where:** a work session with no other tab: at the first start, in a new session, and as soon
  as the last tab of a session is closed. Help > Welcome… shows the explorer layouts instead.
- **How:** the logo, **New connection…** (the one emphasized action) and **New query**; the
  **Saved connections** of the session as cards, up to six, each with its engine and environment,
  opened with a click (**All connections** shows the rest in the Connections panel); **What
  you can do**: cards that each say what they do and open it with a click: **Open a script**
  (File > Open), **Open anything** (Ctrl+P), **Query history**, **Work sessions**, **Import
  connections** and **Preferences**; and the shortcuts worth knowing on the first day.
- **Notes:** closing the welcome tab while it is the only one opens it again: a session always
  shows a tab.

## Session selector in the title bar

- **Where:** the pill right of the menus: the session's colour dot, its name and a chevron.
- **How:** a click lists the sessions (the current one ticked, each with its colour dot); a
  click on one switches to it. Below: **New session…**, **All sessions…** and **Rename…** (the
  current session, renamed on its card). The rest of the title bar still moves the window.

## Sessions panel

- **Where:** View > Sessions; in the default layout it has its own group at the top of the left
  column, above Object explorer and Connections.
- **How:**
  - A tree with each session (colour, name, a tick on the current one); unfolding one shows the
    number of connections and tabs, its saved connections and its tabs.
  - Double-click a session to switch to it, or a tab to switch to its session and bring the tab
    to the front.
  - Right click a session: **Open**, **New connection…**, **Rename…**, **Duplicate**, **Change
    colour**, **Delete…** (asked on the session's card). **New connection…** on another session
    switches to it first, so the connection is saved there.
  - Drag a connection onto another session to move it there; right click a connection for
    **Move to session**.
  - The **New session…**, **New connection…** (saved in the session in front) and **All
    sessions…** buttons at the top.

## Moving a connection to another session
- **Where:** **Move to session** in a saved connection's context menu (Object explorer,
  Connections panel, Sessions panel); dragging a connection onto a session in the Sessions
  panel.
- **How:**
  - The connection leaves its session's saved connections and joins the other's, with the same
    id, so its stored password goes with it untouched.
  - The tabs that work on it (SQL editors, data editors, designers and the others) go with it,
    as they are: unsaved text, results and pending edits included, whether each session is in
    front, open in the background or only saved.
  - An open connection stays open and moves too: the tabs go on running on it in the other
    session. The session it leaves no longer reopens it; the other one does.
  - It keeps its folder: the folder shows in the other session too.
  - A scheduled task on the connection follows it: it runs from the session that holds the
    connection now.
  - The move runs in the background ("Moving a connection"); a failure is reported ("The
    connection could not be moved") and leaves the connection where it was.

## Session colour

- Each session has one of eight colours (Blue, Teal, Green, Amber, Orange, Red, Pink, Violet),
  lighter in the dark theme. A new or duplicated session takes the first colour no other session
  uses; sessions saved by older versions get one by position.
- The colour fills the dot of the title-bar selector,
  tints the session's segment at the left of the status bar (a click on it shows every session)
  and marks the session's card and tree entry.
- The window title (taskbar) reads "GoGoSql — <session name>".
- Change it from a card's or the panel's **Change colour**.
- A custom colour (any RGB, kept as the user picked it in both themes) comes from the colour
  picker: a dialog titled "Choose a colour" with **Presets** (28 named swatches, in rows of
  seven), **Session colours** (the eight above), **Recent** (the last ten colours chosen with
  OK, kept in the settings), a saturation and brightness square and a **Hue** bar (both moved
  with the arrow keys once focused), **Hex** and red, green and blue fields, and the **Current**
  colour beside the **New** one (clicking Current puts it back). **OK** keeps the colour,
  **Cancel** or Escape closes it. Every swatch is named by its colour and hex value
  ("Coral (#FF7F66)").

## What a session keeps

- **Each session has its own connections.** Its saved connections (and their stored passwords,
  kept by connection), its connection folders (nested, empty and closed ones included), its
  open connections, its explorer layout and its tabs belong to it alone: the Object explorer,
  the Connections panel, Open anything, the connection pickers (schema and data compare,
  multi-server query, dashboards, reports, the transfer wizards), Export and Import connections
  and the MCP server all see the session in front only. A connection saved, imported or put in
  a folder lands in the session in front.
- **Switching** swaps the saved connections, folders and explorer layout. The connections the
  session you leave has open stay open (parked) but are not shown in the new one; they are
  there again when you switch back. Every connection belongs to the session in front when it
  was opened, whether from the explorer, the Connections panel or the connection editor's
  **Connect**, so it never shows in another session.
- **Parked connections in the status bar:** while other sessions keep connections open, the
  status bar shows an icon and their count ("2 connections open in other sessions", its
  accessible name); the tooltip lists them as "session → connection names", and a click opens
  the work sessions page, where you switch.
- **Files:** each session's saved connections are in `sessions/<session id>/connections.json`
  in the user data folder (written atomically, passwords in the system secret store). The
  connections saved before sessions had their own stay in the top-level `connections.json` and
  belong to the first session ("Default"), which the sessions file names as their owner; the
  folders the explorer kept in `explorer.json` go to that session too. A session's folders are
  kept in `work-sessions.json`, with its record.
- **Scheduled tasks** run whichever session is in front: each task records the session that
  owns its connection (the one in front when it was saved), and a due task reads its connection
  from that session's file in the background, then applies that connection's safety rules
  before it runs. Tasks saved before sessions had their own connections are given their
  session once, by looking their connection up across every session's file. The Task center
  names a task's connection even when another session owns it.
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
  favourites and hidden patterns (`explorer.json`) and `workbench.json` (templates,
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

## Where the tool panels are
- **By default:** Sessions, Object explorer and Connections in the left column; Properties, Task
  center, Notifications, Messages and Query history in the right one, whatever the layout of the
  object explorer. The editor and its results have the whole height between them.
- When the tabs of a panel group or of the documents do not fit, an arrow at each end of the bar
  (**Scroll tabs left**, **Scroll tabs right**) moves along them, as its scroll bar and the mouse
  wheel do; a tab that comes to the front is brought into view.
- **Notes:** a panel closed and shown again goes back to its column. A session saved with another
  arrangement keeps it; View > **Reset layout** brings the default back.

## Named panel layouts

![Manage layouts](../screenshots/27-panel-layouts.png)
Keep the panels as you arranged them under a name, and put them back at any time.

- **Where:** View > **Panel layouts**; Open anything (Ctrl+P) > Panel layouts.
- **How:**
  - **Save current layout as…** asks for a name and keeps where every panel is, its size, and
    which are minimized or closed.
  - Choosing a layout in the submenu arranges the panels that way around the open tabs.
  - **Manage layouts…** lists them all: **Apply**, **Replace with the current layout**,
    **Rename layout** and **Delete layout** (the last asks first, as replacing does).
- **Notes:** **Default** is built in: it can be applied, never changed or deleted, and no layout
  can take its name. Layouts belong to you, not to a session: every session can use them. They are
  saved, and exported, with the preferences.

## Minimized tool panels
- **Where:** the tabs of the tool panels (Object explorer, Connections, Sessions, Properties,
  Messages, Query history, Notifications and the others). Document tabs keep their close button.
- **How:**
  - A tool panel's tab shows **Minimize** in place of the close button. Its right-click menu
    offers **Minimize**, **Move** and **Close**.
  - **Move** picks the panel up as press-and-hold dragging does: it follows the pointer until a
    click drops it on a dock target; Escape cancels. Press-and-hold dragging works as before.
  - A minimized panel leaves the dock and becomes an icon on a thin strip along the edge it sat
    against (left, right or bottom). The icon is named after the panel (tooltip and screen
    readers) and can be reached with Tab.
  - Clicking the icon, or Enter on it, slides the panel over the workspace from that edge, as wide
    (or tall) as it was docked, without moving any other panel. Clicking the icon again, clicking
    the workspace outside it, or Escape hides it. Showing the panel from the View menu slides it
    out too.
  - **Dock** in the panel's header puts it back in its group (or in a new group along its edge
    when the group is gone). The icon's right-click menu offers **Restore** and **Close**.
- **Notes:** minimized panels and where they came from are saved with the panel layout (and with
  each work session's layout). **Reset layout** docks every panel again.

## Reconnecting a session's connections

- **Where:** Preferences > Work sessions: **When a session opens** (Ask, Reconnect all,
  Don't connect).
- **How:** when the session you open used connections that are not open, GoGoSql asks (once
  that session's saved connections are read, so the question lists its own connections):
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
  - Closing a tab with unsaved work asks first, however it is closed: its close button, a
    middle-click, or **Close**, **Close others** and **Close all** in the tab's right-click menu.
    For one tab the question is "Save changes to "…"?" with **Save**, **Don't save** and
    **Cancel**; for several it is "Save changes to N documents?", listing them, with **Save all**,
    **Discard all** and **Cancel**. Quitting asks the same way about the documents whose work
    would not come back (designers, builders, editors of views, routines and triggers,
    dashboards, reports, ER diagrams); deleting a work session lists its unsaved documents and
    asks before discarding them (**Discard all**).
  - What Save does depends on the document: a SQL editor writes its file (asking where when it
    has none); the Query builder opens its query in a new SQL editor; the table designer and the
    ER diagram's pending changes open the Apply dialog; view, routine and trigger editors save to
    the database; a dashboard writes its file; a report being edited is saved; an ER diagram's
    notes and colours ask where to save the layout. A data editor offers **Apply** instead of
    Save, writing its pending row edits. Saving runs in the background and the tab closes only
    once it succeeded: a failed or cancelled save (its own confirmation or Apply dialog closed
    without running included) leaves the tab open, showing the error. While it waits, the tab
    reads "… (saving…)" and its right-click menu offers **Cancel close**, which keeps the tab
    open (the save itself goes on).
- **Notes:** a data editor's restored pending edits are dropped, with a message, when their row
  or column no longer exists.
