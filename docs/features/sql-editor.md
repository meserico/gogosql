# SQL editor

The SQL editor is where scripts are written and run against a connection. It runs a statement,
a selection or a whole script, streams each statement's outcome into its own results tab, and
helps while typing with completion, hover cards, templates, folding and multiple carets.

![The SQL editor with a script and its results](../screenshots/02-sql-editor.png)

## Running statements

Run the statement under the caret, the selection, or the whole script. Outcomes appear in the
results area as soon as they are known, so a long script fills in as it runs.

- **Where:** Query menu, editor header buttons: **Execute (F5)** is the one filled (orange)
  button of the toolbar, with a filled play glyph; the arrow beside it (**Other ways to run**)
  opens Execute current statement, Execute whole script, Execute selection and Run in a new
  results tab; **Explain query** beside it is outlined in
  violet. The editor colours keywords (semi-bold), functions, types, strings, numbers,
  parameters (`:id`, `@name`, `$1`, `?`) and comments (italic).
- **How:**

  | Command | Shortcut | Runs |
  |---|---|---|
  | Execute | F5 | the selection, or the whole script when nothing is selected |
  | Execute selection | Ctrl+F5 | only the selected text |
  | Execute current statement | Ctrl+Enter | the statement under the caret |
  | Execute whole script | Ctrl+Shift+Enter | the whole text, whatever is selected |
  | Cancel execution | Shift+F5 | stops the run |

- **How a script is sent:** SQL Server gets it batch by batch, each one whole, divided only at
  `GO` lines: variables, `IF`, `WHILE` and `TRY` span its statements, and after an error the
  server decides whether the batch goes on. `GO n` runs its batch n times. An object that must be
  alone in its batch (`CREATE VIEW`, `CREATE PROCEDURE`…) gets one of its own even without `GO`.
  The other engines get the statements one after the other. Script files, scheduled scripts,
  reports, dashboards and start-up SQL follow the same rule; in a script file, a batch larger
  than 4 MB goes statement by statement. Execute current statement always sends one statement.

- The statement that Ctrl+Enter would run is underlined in the editor as the caret moves.
- The connection list in the editor header ignores a new choice while a run or an EXPLAIN is
  still working, so its outcome always belongs to the connection it ran on.
- **Notes:** a cancelled run keeps the results already received. Cancel execution and the
  command timeout stop the command on every engine and show it as cancelled, never as an error;
  a timeout reports "The command did not finish within N seconds and was cancelled.". The
  interrupt is sent from a background thread, so the window never waits for a server that does
  not answer. On SQL
  Server, stopping a command resets the connection: the next command reconnects to the database
  chosen with `USE`, and says that session settings (SET options) and temporary tables were lost. Running a script that opens
  straight on a production connection asks first ("Run on production?") with "Run anyway" or
  "Open without running".

## Row limit per editor

Each editor can fetch more or fewer rows per result than the global preference.

- **Where:** the rows list in the editor header, next to the snippets and search buttons.
- **How:** **Rows: default (n)** follows Preferences > Results > **Maximum rows per result**;
  **Rows: 100**, **Rows: 1000**, **Rows: 10000**, **Rows: 100000** or **Rows: 1000000** set this
  editor's own limit, and the number box beside the list takes any value from 1 to 1,000,000.
- **Notes:** the limit is saved with the editor in the work session and comes back with it.

## Manual commit and rollback

Each editor can switch off auto-commit, so changes stay in an open transaction until you decide.

- **Where:** "Auto-commit" check box in the editor header, with Commit and Rollback buttons.
- **How:** clear "Auto-commit"; run your statements; press Commit or Rollback.
- **When the transaction opens:** before the first statement that may change something, judged
  on the whole text with the same reading as the MCP guard: a write anywhere in a SQL Server
  batch (`DECLARE …` then `UPDATE …`), `EXPLAIN ANALYZE DELETE`, a write behind a MySQL `#`
  comment. A statement that cannot be read for certain opens it too.
- **Notes:** grid changes cannot be saved while the transaction is pending: commit or roll back
  first. Stop interrupts a Commit or Rollback that waits on the server. When the connection was
  lost with the transaction open, the next run, Commit or Rollback says the server rolled it back
  (`GGS-TX-0002`) and the command after it reconnects; until then completion, the explorer,
  monitors and MCP get the same error, so none of them can reconnect over the loss unseen. With auto-commit left on, a transaction the engine keeps open by
  itself counts as pending too: MySQL after `SET autocommit = 0` and SQL Server after
  `SET IMPLICIT_TRANSACTIONS ON`. After each run the server is asked (`@@autocommit`;
  `@@TRANCOUNT` and `@@OPTIONS`), so a mode set by a procedure or by the SQL run after
  connecting is seen as well; any change then enables Commit and Rollback, the quit warning
  lists it and idle disconnect leaves the connection alone. A grid save made in such a mode
  while nothing is pending runs as the engine's own transaction (no savepoint, which SQL Server
  refuses outside a transaction) and stays pending until Commit.

## Run options: stop on error, commit every N

Controls what a script does when a statement fails and how often it commits.

- **Where:** Query > Run options.
- **How:**
  - "Stop at the first error" (on by default); off, the error is recorded and the script goes on.
  - "Commit every N statements": in manual-commit mode only; 0 leaves the transaction to you.
  On SQL Server both count batches, the unit the server runs.

## Results in tabs or one under the other
The results of a run are shown one at a time, in tabs, or all together, stacked in the order they
arrived with one scroll bar at the side.

![Results one under the other](../screenshots/26-results-stacked.png)

- **Where:** the two buttons at the right end of the results area, **Results one under the other**
  and **Results in tabs**; Query menu; Preferences > Results > **Results one under the other**.
- **How:** stacked, each result is as tall as its rows need, up to three quarters of the area; a
  longer one scrolls inside. A click in a result selects it: the one toolbar on top acts on the
  grid selected last, whose name is beside the buttons.
- **Notes:** the choice holds for every editor and is remembered. Switching loses nothing: rows
  loaded, edits and the result in front stay. A new run starts from the top, and the first error
  is scrolled into view.

## Results tabs, titles and pinning

A script gets a tab per grid and one **Script outcome** tab for everything else. A single
statement shows its own outcome: a grid, rows affected, a schema change, messages or an error
card that links back to the statement.

- **Where:** results area under the editor; Query > Run in a new results tab.
- **How:**
  - "Script outcome" has a line per outcome (rows affected, schema changes, messages, errors),
    each with a link to its statement, and Copy for all of them. The first error also opens its
    card in front; the later ones are only in this list.
  - The grids of a SQL Server batch can be edited, read further and exported when each belongs
    for certain to one plain query of the batch. With variables or control flow, "Load more" and
    Export run the batch again only when it changes nothing; otherwise they say so.
  - A `-- title: Monthly totals` comment above a statement names its result tab.
  - A messages tab lays out only the lines in view (each on one line, the whole message on
    hover), so a batch printing tens of thousands of messages stays smooth. A command keeps
    at most 10,000 server messages (PostgreSQL notices, SQL Server PRINT and informational
    errors) and ends with "N more server messages were not kept."; on SQL Server at most 10,000
    row counts are listed one by one, the rest added up in "N more statements changed M rows;
    their counts are not listed one by one."
  - "Pin: keep this result on the next run" keeps a tab when the script runs again.
  - "Run in a new results tab" keeps all current tabs and adds the new results beside them. The
    choice belongs to that run alone, through the values window, the SQLCMD expansion and any
    confirmation; a run that never starts leaves the next ordinary run unchanged.
  - An error card has "Go to the statement (line N)".

## Parameters and variables

Scripts can hold placeholders that are filled in before the statement reaches the engine.

- **Where:** asked automatically when running; Query > Parameters and variables (which also
  offers Save values, to remember the values without running).
- **How:**
  - Recognised forms: `:name`, `?` (numbered in order), `&var` / `&&var`, `${var}`.
  - Each value is written as Text, Number, "SQL as typed" or NULL. A negative number is
    written in brackets (`(-5)`), so it never forms `--` with a minus before it.
  - Values are remembered for the next run. Once Run is pressed they are used for that run, a
    confirmation the connection asks for on the way included: the window is not shown twice.
    When that confirmation is declined, the next Run asks for the values again.
  - The values belong to the text the window was opened for: when the text changes while the
    window is open, Run finds the placeholders again and a new one gets its own row before
    anything runs; a placeholder without a value never reaches the engine.
  - On SQLite and DuckDB, which bind parameters by name, a statement that still names one
    without a value is refused before it runs ("No value was supplied for the parameters: …",
    `GGS-SES-0011`).
- **Notes:** placeholders inside strings, comments and quoted identifiers are left alone, and so
  are array slice bounds (`arr[1:n]`, `arr[:n]`).

## Result format hints in comments

A comment tells the editor to show a result as text instead of a grid.

- **How:** put `/*csv*/`, `/*json*/`, `/*insert*/`, `/*html*/`, `/*xml*/` or `/*text*/` right
  after SELECT or before the statement; the result opens as text in that format.
- **Notes:** the text is written in the background; the tab shows at most the first 1,048,576
  characters ("Showing the first … characters; Copy takes the whole text") and Copy takes all of
  it. The text holds every row of the result: rows the grid would fetch with "Load more" are
  read too, up to 1,000,000, and the server-side cursor is closed once they are read (also when
  the tab closes first). A result cut short says "Only the first … rows are written: the result
  has more". A `/*json*/` that cannot be written says "The text could not be written: …". Internal
  columns the engine adds for editing (Oracle's ROWID) are left out, as in the grid, and
  `/*insert*/` names the table as the grid's "Copy as" does: qualified and quoted by the
  engine's dialect. Hints are read
  from comments only and never change what the engine runs. A
  `-- chart:` comment draws a chart instead (see Charts and reports).

## Completion

Suggestions for keywords, schemas, tables, views and columns while typing.

- **Where:** automatic while typing; Ctrl+Space on demand.
- **How:**
  - Columns of a table, view or materialized view are offered after its alias (`o.` lists the
    columns of `orders o`) and, unqualified, for what the statement reads from. Schemas are
    offered by name, and after a schema (`hr.`) its tables and views; an alias spelled like a
    schema wins. The
    statement around the caret is found with the engine's own comment and string rules, so a
    `;` inside a MySQL `#` comment or a `'it\'s;'` string does not end it.
  - Saved queries with a `-- keyword: name` line expand when you type the name and Tab. The
    expansion is the query without that header line (a line of the same shape further down is
    kept); the folder is scanned in the background without following links. A query saved while
    a scan runs is picked up by a second scan once the first ends.
  - Query > Expand * into columns replaces `SELECT *` under the caret with the column list.
    When the text changes while the columns are read, nothing is replaced ("The text changed
    while the columns were read, so nothing was replaced. Try again.").
  - Query > Suggest JOINs proposes JOIN clauses from the foreign keys of the tables in use. Each
    suggested alias differs from the tables and aliases of the statement and from the other
    suggestions (`cus`, then `cus1`, `cus2`…).
  - With more than one table, Expand * qualifies each column with the table's alias, or with
    its name as the catalogue stores it, quoted for the engine, when it has none
    (`"Order Lines"."id"`; `FROM Orders` on PostgreSQL gives `"orders"."id"`, never the typed
    spelling quoted); Suggest JOINs does the same. Switching the connection, database or schema drops the lookups still running
    (Expand *, Suggest JOINs, Ctrl+click, hover cards), so none of them acts on the new one.

## Hover cards and Ctrl+click

Rest the pointer on a table or view name to see its kind (Table, View…, in the interface's
language), columns, types, keys and foreign keys; Ctrl+click opens the object.

- **Where:** editor, while connected.

## Error diagnostics

A statement that fails is underlined with a wavy line; the pointer over it shows the error.

- **How:** when the engine says where the error is, only that word, quoted name or character
  is underlined: PostgreSQL and Oracle report a position, SQLite the offset of a syntax error,
  DuckDB the line and column of its `LINE n:` caret, SQL Server the line (and the name its
  message quotes, such as `Invalid object name 'x'`), MySQL and MariaDB the `near '…' at line n`
  of a syntax error. Otherwise the whole failing statement is marked.
- **Notes:** the underline clears on the next run or the next edit. The position is mapped back
  to the text as typed: after parameters were replaced by their values the underline still
  falls on the right word. A statement of an expanded SQLCMD script, or text edited while the
  run was going, is not underlined (the error card still shows it).

## Unknown tables and columns

Names the connection's catalogue does not know are underlined in amber while you type; the
pointer over one shows "Unknown table or view 'x' on this connection" or "Unknown column 'c' in
't'".

- **Where:** editor, while connected; turned off with Preferences > Editor > **Underline
  unknown tables and columns while typing**.
- **How:** the check runs in the background once typing pauses for 0.7 s, against the same
  catalogue cache completion uses. Tables after FROM, JOIN, UPDATE and INSERT INTO are checked;
  columns are checked when written as `alias.column` or `table.column`, through the aliases of
  the statement.
- **Notes:** to avoid false alarms nothing is flagged that cannot be placed for certain: common
  table expressions, tables and views the same script creates, temporary tables (`#t`), table
  variables (`@t`), derived tables, table functions, names in other databases (three parts),
  schemas the catalogue does not list, the engines' own dictionaries (`sys`,
  `information_schema`, `pg_catalog`, `USER_`/`ALL_`/`DBA_` views, `sqlite_` tables, `DUAL`),
  statements other than SELECT, WITH, INSERT, UPDATE and DELETE, and unqualified columns.
  Tables are flagged only when the catalogue could be read in full (very large servers are
  read partially).

## Templates, macros and snippets

Reusable text inserted by a trigger word, a shortcut or a menu.

- **Where:** Snippets button in the editor header (built-in skeletons: SELECT, JOIN, GROUP BY,
  INSERT, UPDATE, DELETE, CREATE TABLE, CREATE INDEX, CTE, CASE, BEGIN … COMMIT);
  Query > Templates and macros for your own.
- **How:**
  - Each template has a Name, a Trigger, a body and an optional Shortcut (e.g. `Ctrl+Alt+1`).
  - Type the trigger and press Tab to expand it.
  - In the body, `${name:default}` are tab stops, `${cursor}` the final caret, and `$SELECTION$`
    the text selected when a macro runs.
  - A Preview shows the result.
  - Save is disabled while a Shortcut cannot be read ("Not a shortcut (e.g. Ctrl+Alt+1)" is shown under
    it), so a macro is never saved with a shortcut that would not fire.

## Outline and saved queries

A side panel with the outline of the script and your library of saved queries.

- **Where:** Query > Outline and saved queries.
- **How:**
  - Outline: the script's statements and CTEs; it follows the caret, a click jumps there.
  - Saved: `.sql` files kept in folders (`folder/name`); "Save the editor's text", "Insert at the
    caret", Delete (after "Delete the saved query?" is confirmed). The file always ends in `.sql` (`report.2024` is saved as `report.2024.sql`),
    so every saved query is listed. Saves, inserts and deletes run one at a time in the order
    asked; one asked while another runs waits for it rather than being dropped. A click opens the query; a query already open in an editor
    is brought to the front instead of opening twice. A `-- keyword: name` line makes the query expand from its name + Tab.
  - Saving under a name that exists asks "Replace the saved query?" first. A name may only hold
    plain folder and file names (no drive, `..` or `:`), so it always stays in the saved
    queries folder; otherwise "Use a plain name, with folders separated by /" is shown.
  - The folder is listed, and files written, read and deleted, in the background; a failure is
    reported with code GGS-EDIT-0001.

## Database and schema switcher

Change the current database or schema of the editor's connection without leaving the keyboard.

- **Where:** Query > Switch database (Ctrl+9 by default), Switch schema (Ctrl+0 by default);
  editor header menu. The menu shows the shortcut as set in Preferences > Keyboard.
- **Notes:** an engine that cannot switch on an open session says so. After a switch the hover
  cards and the unknown table and column warnings are dropped and the names are checked again
  against the new database or schema.

## Editing aids

| Feature | Where / shortcut |
|---|---|
| Find / Replace (match case, replace all) | Ctrl+F / Ctrl+H, Edit menu |
| Go to Line | Ctrl+G |
| Toggle comment | Ctrl+/ |
| Make uppercase / Make lowercase | Ctrl+Shift+U / Ctrl+Shift+L |
| Format SQL | Ctrl+Shift+F |
| Duplicate line | Ctrl+Shift+D |
| Insert UUID | Query menu |
| Add caret above / below | Ctrl+Alt+Up / Ctrl+Alt+Down |
| Add next occurrence to selection | Ctrl+D |
| Fold / Unfold | Ctrl+Alt+[ / Ctrl+Alt+] |
| Fold all / Unfold all | Ctrl+Alt+M / Ctrl+Alt+J |
| Toggle bookmark on a line | Ctrl+F2 |

![Find and replace in the editor](../screenshots/05-find.png)

- Foldable regions: `BEGIN … END`, `CASE … END`, brackets over several lines, block comments.
  Keywords match in any case. Scripts larger than 512 KB (the syntax colouring limit) have no
  fold regions, so typing in a large dump stays fast.
- Screen readers get the editor's text as one run per visible row (and the selection's rows);
  the whole text is sent again when it changes or the editor gains focus, and kept on the
  editor's node every frame only up to 64 KiB. The line numbers and selected line breaks are
  painted for the visible rows only.
- The bracket matching the one at the caret is highlighted. Brackets are read with the
  connection's SQL rules, so one inside a MySQL `#` comment, a backtick name or a PostgreSQL
  `$$` body is not paired; scripts larger than 512 KB (the syntax colouring limit) are not
  scanned for pairs.
- The Go to Line bar (Ctrl+G) closes with Escape only while its own box has the focus.
- The Find, Replace with and go-to-line fields carry accessible names ("Find", "Replace with",
  and the "Line (1–N):" label) for screen readers.
- In the completion list, Up and Down wrap around the entries shown.
- Undo keeps up to 500 steps and at most 64 MiB of changed text; past either, the oldest steps
  are dropped.
- Edit > Paste reads the clipboard in the background, so a slow clipboard owner never freezes
  the window; the text is pasted at every caret when it arrives.
- Typing, deleting, caret moves, Copy and Cut read only the lines they touch: a large script is
  never copied whole per key press or per frame of a box drag.
- The colours follow the connection: when it changes (or the editor connects), keywords and
  comments are coloured again with the new engine's rules at once, without waiting for an edit.

## Formatter options

Format SQL lays a statement out one clause per line; its style is configurable.

- **Where:** Query > Formatter options.
- **How:** Keywords (UPPER CASE, lower case, As written), Indent, Commas (Inline, Trailing,
  Leading), with a Before / After preview. The preview formats the first 16 KiB of the sample
  ("The preview shows the first 16 KiB of the sample." when it is longer); Save writes only these
  three options.
- **Notes:** only whitespace and keyword case change; literals, comments and identifiers stay as
  typed (a word right after `FROM`, `JOIN`, `INTO`, `UPDATE` or `TABLE` is a table name and keeps
  its case even when it is also a keyword). Each statement is laid out on its own, split with the engine's own rules; the lines
  between statements that only work alone (the `GO` batch separator, Oracle's `/` line, MySQL's
  `DELIMITER` directive, SQLCMD lines such as `:setvar` and `:r`) are written back exactly as
  typed, each on its own line. Two string constants written on separate lines stay on separate
  lines (PostgreSQL joins adjacent strings only across a line break).

## Drag from the object explorer

Drag an object from the Object explorer into the editor: its name is
inserted where it is dropped.

## Query history

Every statement that ran is recorded and searchable.

- **Where:** View > Query history.
- **How:** search by statement, connection or error; open an entry in a new editor; "Remove from
  history"; "Clear history" (asks first). Hovering an entry shows its statement, or its error
  (with connection names masked in privacy mode), cut to 1200 characters.
- **Limits:** the newest 5000 statements, and at most 32 MB of text in all (the oldest go
  first). A statement longer than 64 KB is kept cut, ending with `/* … truncated */`.

## Messages panel

What the engines and the application said, newest at the bottom.

- **Where:** View > Messages.
- **How:** Errors only, Copy all, Clear. Only the lines in view are drawn.
- **Limits:** a message shows at most 2000 lines, then "… N more lines"; Copy all copies the
  whole text.

## Query with its own connection

An editor with a dedicated connection to the same server: its transactions and session settings
do not affect other editors.

- **Where:** Query > New query with its own connection.
- **Notes:** the tab is titled "(own session)".

## SQLCMD mode

SQL Server scripts written for sqlcmd run in the editor.

- **Where:** the SQLCMD mode checkbox in the editor's More menu, shown only when the editor's
  connection is SQL Server (and while the mode is on); also in the Open anything (Ctrl+P)
  while a SQL Server connection is active. Turning it says whether the mode is now on or off.
- **How:** `:setvar NAME value`, `$(NAME)`, `:r file`, `:on error exit|ignore` and `GO n` (run a
  batch n times, at most 10,000; `GO` and `GO n` may carry a trailing `-- comment`) are expanded on the client before the script runs, as a
  background task ("Expanding the SQLCMD script") because `:r` reads files. The expansion is
  made once per text: the values window or a confirmation on the way reuses it, and editing the
  text expands it again. When the expansion ends, the run starts in the editor that asked for
  it, even if another editor is active by then. `:r` paths are
  relative to the script's folder; a file that includes itself (under any path) or includes
  nested more than 32 deep is refused. Any other directive (`:connect`, `:!!`, a misspelt one)
  is refused rather than sent to the server. Errors carry a code (`GGS-SQLCMD-0001` undefined
  variable, `0002` include not readable, `0003` include cycle, `0004` includes too deep, `0005`
  directive not supported, `0006` `GO n` above 10,000). A `GO n` batch is kept once and the
  runner executes it n times in a row: every execution shows its own result, the progress
  counts each execution, Stop on error ends the remaining passes at the first failure, and
  Cancel stops between executions. Lines inside a block comment or a string that spans lines are
  text: a `GO`, `:r` or `:setvar` there is not a directive, and `$(NAME)` inside a comment is left
  as written.
- **Engines:** SQL Server.

## LISTEN / NOTIFY

Listen to PostgreSQL notification channels and send notifications.

- **Where:** object explorer, context menu of a PostgreSQL connection or database > LISTEN /
  NOTIFY, which opens the panel already listening on that connection; also in Open
  anything (Ctrl+P) while a PostgreSQL connection is active.
- **How:** choose a connection, Listen on a channel; each notification shows Time, Channel, PID
  and Payload; filter by channel or payload; Notify sends one; Stop listening (UNLISTEN).
- **Engines:** PostgreSQL.
- **Notes:** listening uses a connection of its own, so the session stays free for queries.
  The newest 10,000 notifications are kept; older ones are discarded and counted beside
  **Clear**. Notifications are taken in rounds of at most a quarter of a second (or 1,000
  notifications), so a channel that never falls silent still shows them as they come and Stop
  listening still takes effect. Notify sends the channel and payload as parameters (`pg_notify`), so any payload,
  quotes and backslashes included, arrives exactly as typed.

## Client statistics

Per-run measures to compare one version of a query with the previous one.

- **Where:** Query > Client statistics.
- **How:** total time, server time, statements, result sets, rows read and affected, round trips,
  bytes received (approx.) and errors for the last runs side by side, with the average.

## Assistant

- **Where:** Tools > Assistant (Ctrl+Shift+I). Off until turned on in Preferences > Assistant,
  with your own key or a local Ollama.
- **How:**
  - **Write SQL**, **Explain query** and **Explain error** send the request (with the editor's
    text as context when there is one) to the chosen assistant.
  - The table list is read, the API key is taken from the system keychain and the request is
    sent in one background task, "Asking the assistant" in the Task center: the window never
    waits, and **Cancel** (in the panel or the Task center) drops the question. When the
    schema cannot be read, the question is sent without it and the answer is headed by
    "Asked without the schema: it could not be read (…)."
  - Failures carry a code and a translated message: no API key (`GGS-AI-0001`), assistant not
    reachable (`GGS-AI-0002`), answer unreadable (`GGS-AI-0003`), an error status from the
    service (`GGS-AI-0004`), an answer that is not JSON (`GGS-AI-0005`).
  - In Preferences > Assistant the **API key** field is filled from the system keychain in the
    background (a spinner shows meanwhile); a keychain that cannot be read shows "The API key
    could not be read from the system keychain." (`GGS-AI-0006`) with the keychain's message and
    a **Retry** button, never an empty key.
  - **Open in a new editor** opens the SQL of the answer; a single read-only statement runs by
    itself when **Run generated reads automatically** is on: the text is split with the dialect
    of the connection the question was asked on and must pass the same check a read-only
    connection applies. An answer belongs to that connection: it runs and opens there even if
    another connection became active meanwhile, and opens without a connection (never runs) if
    that one was closed. Explain query and Explain error are disabled while a question runs.
