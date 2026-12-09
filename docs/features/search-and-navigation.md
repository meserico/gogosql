# Search and navigation

Ways to find things and move around quickly: one search box for everything, text search in
table data and in object definitions, bookmarks, tab and panel shortcuts, and the local history
of `.sql` files.

## Open anything

One fuzzy search over everything you can open.

- **Where:** View > Open anything… (Ctrl+P).
- **How:** type part of a name; results are labelled Tab, Command, Connection, Saved query,
  bookmark or object. Open tabs, application commands and saved connections match at once;
  bookmarks and saved queries (the `.sql` files of the saved queries folder, shown by their
  path in it plus their `-- keyword:` when they have one) join as soon as they are read from
  disk in the background; the objects of every open connection are searched on the servers in
  the background ("Searching the servers…"), and those searches stop when the palette closes.
  Commands of one engine only (LISTEN / NOTIFY, Query Store, SQLCMD mode, Explain analyze) are
  listed only when the active connection's engine supports them.
  Enter opens the selected entry; a saved query opens in a new editor on the active
  connection, or brings the editor that already holds it to the front. With privacy mode on,
  a bookmark's label and connection name show masked, as in the Bookmarks panel; the
  connection keeps the short tag of its id, as in every other list.

## Search in data

Looks for a text in every text-like column of many tables at once.

- **Where:** Database > Search in data… (Ctrl+Alt+F); also in Open anything.
- **How:** **Text to find**, optional **Schema (all)** and **Tables containing…** filters,
  **Match case**, then **Search**. The search runs as a cancellable task; each table with
  matches shows how many rows match, and opening it shows the table filtered to those rows.
  Results belong to the connection they were found on: the connection cannot be changed while
  a search runs, and choosing another one clears them. **No matches** appears only once a
  search has finished without any. Tables whose query failed (a column type the engine cannot
  cast, no permission) are counted and reported under the search. Closing the dialog in any
  way stops a search still running. The connection list offers the open connections; when the
  chosen one closes, **Search** is disabled and its tooltip says why.
- **Case:** each column is read as text the way its engine spells it (the same cast the rest of
  the app uses, ODBC included). Without **Match case**, the column and the text are folded to
  lower case the same way, for every letter, not only ASCII ones: on SQLite, whose built-in
  `LOWER` folds only ASCII letters, each connection the app opens registers its own
  Unicode-aware lower-case function, used only by this search, so `müller` finds `MÜLLER`.
  This is lower-casing, not full case folding: `straße` finds `STRAßE` but not `STRASSE`.
- **Notes:** needs an open connection; it runs one `LIKE` query per table, so large databases
  take time. The text is matched literally: `%`, `_` and quotes in it are escaped for the
  engine, never read as wildcards or SQL.

## Search in definitions

Looks for a text in the source of views, routines and triggers.

- **Where:** Database > Search in definitions…; also in Open anything.
- **How:** same filters as Search in data; a result opens the object's definition. The
  objects are collected from the catalogue, at most 5000 of them; a typed schema is applied
  while collecting, so only that schema's objects count. A search that reached the limit says
  so under the results ("Only the first 5000 objects were searched: narrow the search with a
  schema.").
- **Engines:** engines that expose view, routine and trigger definitions.

## Bookmarks

Keeps database objects and lines of `.sql` scripts for quick return.

- **Where:** View > Toggle bookmark (Ctrl+F2) on the caret line; **Add bookmark** in the
  object explorer's context menu of any object; View > Bookmarks for the panel; bookmarks also
  appear in Open anything.
- **How:** the panel lists bookmarks with a filter ("Filter bookmarks…") and a remove button,
  each with the connection it belongs to; a click opens a bookmark (once, even on a double
  click); opening a script bookmark opens the file at that
  line; opening an object bookmark selects its connection in the explorer, opens a table or
  view's data and shows the object's properties. When the connection is not open it is opened
  first ("Connecting… open the bookmark again once connected.").
- **Notes:** a script must be saved to a file first; the same object is bookmarked only once
  ("This object is already bookmarked").

## Tabs and panels from the keyboard

- **Where / How:**
  | Action | Shortcut |
  |---|---|
  | Reopen closed tab (File menu) | Ctrl+Shift+T |
  | Go to tab 1…9 | Alt+1 … Alt+9 |
  | Next panel (View menu) | Ctrl+F7 |
- **Notes:** the last 30 closed tabs are kept, with their state, and reopen in reverse order.
  Go to tab 1…9 can be rebound in Preferences > Keyboard like every other shortcut.

## Local history

Revisions of a `.sql` file, kept every time it is saved and while it is edited.

- **Where:** File > Local history (Ctrl+Alt+H), for the editor in front; also in Open anything.
- **How:** pick a revision to see it beside the current text with the lines added and removed;
  **Copy** or **Restore into editor**. Both are enabled only once the revision has been read;
  a revision that cannot be read (removed since the list was shown, or too large) shows the
  error in place of its text, and a revision folder that cannot be listed shows the error
  instead of an empty history. Only the lines in view are laid out, however long the
  revision; reading it, comparing it with the current text and indexing its lines happen in
  the background, so the window never stalls on a large revision. Restoring can be undone and leaves the file untouched
  until you save; the text it replaces is kept as a revision too (written in the background, a
  failure reported in a notification). A revision is also kept while you edit, once the text has been left alone
  for 20 seconds after a change (written in the background; a text equal to the newest
  revision is not kept twice). The newest 50 revisions per file are kept in the app data.
- **Notes:** only for scripts saved to a file.
