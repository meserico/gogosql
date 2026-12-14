# Results and data editing

Query results and table data open in the same grid. It shows rows fast, filters, groups and
measures them, copies them in many formats and, when the engine says which table the rows come
from, edits them with every change previewed as SQL before it is applied.

![The results grid](../screenshots/07-results.png)

## The results grid

A virtualised table with row numbers, NULL shown distinctly, numbers right-aligned and resizable
columns. Cells use the bundled monospace font (equal-width figures) in 24 px rows; the header shows each
column's name above a quieter band with its type; NULL is italic and faint; with **Colour values
by type** numbers, dates and booleans (true green, false muted) take their own colours; an
edited, unsaved cell is tinted orange with an orange line on its left; selected cells take the
violet selection tint and the cell holding the cursor a 2 px cyan outline.

- **Where:** results area of a SQL editor, and the data editor.
- **How:**
  - "Search the rows shown" filters the rows already read ("N of M rows").
  - Column header menu: Sort ascending, Sort descending, Original order, Size columns to content.
    The sort orders NULL first, then booleans, numbers, dates and times, intervals, text (ignoring
    case) and binary values, so a column mixing kinds (SQLite) or holding NaN sorts consistently.
    Sorting, from the header or its menu, clears the selection (it would cover other rows). A view of
more than 50,000 rows is sorted in the background: the rows stay as they were until the sorted
order is ready.
  - The header shows a pencil (editable) or a lock (read-only) and the column's type. In a
    narrow column the name is cut short with "…" to leave room for the type, and the type is
    left out before the name would get narrower than a few letters; the two never overlap (the
    same rule holds for column types in the ER diagram, the query builder and the explorer).
  - "First N rows only" warns when the result was cut at the row limit.
  - PostgreSQL `money` is shown with the number of decimals of the session's `lc_monetary`
    (none for yen, three for the Bahraini dinar), asked for each result that holds money.
  - Intervals are shown as `d.hh:mm:ss` when that text reads back as the same value; otherwise
    in words (`1 year 2 months 3 days 04:05:06`, `25:00:00`), so 25 hours are never shown, and
    written back, as 1 day and 1 hour.

## Load more rows

Read more of a result than the row limit allowed.

- **Where:** bottom of the grid: Load more, Load all.
- **How:** a single plain query cut at the row limit keeps its result open, and Load more / Load
  all read the next rows from it: the statement does not run again and the rows already shown,
  and their edits, stay (rows added in the grid keep their place and their values, after the
  rows read). A result kept open this way is editable by the same rules as any other: on SQL
  Server, whose cursor fetches do not say which table the rows come from, the source of the
  columns is asked of the server for the statement before the cursor opens (not inside an open
  transaction), and the status column the server adds to each fetched row is never shown. When
  the result could not stay open, Load more / Load all run the statement again
  with a higher limit (Load all reads at most 1,000,000 rows, the most a grid holds, and says so:
  "The grid holds at most 1000000 rows. Export writes the whole result."); that replaces the rows, so the buttons are disabled while edits are
  pending ("apply or revert the pending changes first"). When an open result was closed meanwhile
  (another statement ran), the statement runs again and pending edits are carried to the new rows
  by their key; any that cannot be matched are reported. While changes are being applied both
  buttons are disabled ("Changes are being applied; make this edit again once they are
  written."), and rows read again meanwhile (a page of the data editor, a reload already under
  way) wait for the Apply to end and replace the rows only then, so the changes written always
  land on the rows they were made on. How the result stays open depends on the engine:
  - PostgreSQL: a `DECLARE … CURSOR`, inside the user's transaction or one of its own.
  - SQL Server: an API cursor (`sp_cursoropen` / `sp_cursorfetch`).
  - Oracle: the statement's result set stays open and is fetched further.
  - SQLite: no statement stays open between pages, because an open one would hold the
    database's read lock and block every other writer of the file. Each page prepares the query
    again, steps past the rows already shown and reads the next ones, so a page reflects the
    data as it is when it is read: rows written in between can shift what the next page shows.
  - DuckDB: the query runs in streaming mode and its chunks are read as asked. `TIME_NS`
    values are shown with their nanoseconds.
  - MySQL and MariaDB: the rows the server is still sending are read as asked. A query that
    fails is reported with its error and is not run a second time.
  - ODBC: the statement's cursor stays open and is fetched further.
- **Closing:** the cursor closes when its result tab or editor closes, when anything else runs
  on the connection (another statement, a write from the grid, a script), and when a
  transaction is committed or rolled back. On PostgreSQL, SQL Server, Oracle and SQLite browsing
  the explorer and completion leave it open. MySQL, MariaDB, DuckDB and ODBC can do nothing else
  on the connection while a result is pending, so there those reads close it first, and Load
  more then runs the statement again (the keep-alive ping skips a connection with an open
  result) (a plain read is
  stopped on the MySQL server rather than sent to the end, inside a transaction too, where the
  kill ends that read only); on ODBC only reads that reach the
  driver do, so opening the Tables and Views folders keeps the cursor. An ODBC driver that reports a single active statement per connection has its cursor closed before any other command, so Load more says the result was run again. The ODBC behaviour is
  checked live through the PostgreSQL ODBC driver.
- **Limits:** the command timeout and Stop cover opening the result (the server's execution,
  sorts and aggregates included) as well as each read. On the engines that keep the result in
  the client library (Oracle, SQLite, DuckDB, ODBC), a statement that fails
  while it is opened reports its error at once and is never run a second time.
- **Notes:** when the result was not read through a cursor (several statements, a procedure
  call, a write) or the cursor was closed meanwhile, the statement runs again with a larger
  limit and the Messages panel says so ("This result was not read through a cursor…" or "The
  result's cursor was closed…").

## Copy and Copy as

Copy cells, rows or the selection in the format the destination needs.

- **Where:** cell context menu > Copy value, Copy selection, Copy as.
- **How:**
  - Formats: tab-separated text, CSV, JSON, Markdown table, SQL INSERT, HTML, XML, `IN (…)` list.
    In XML a value holding control characters XML cannot carry is written as the hex of its
    UTF-8 bytes, in an element marked `encoding="hex"`. In JSON a repeated column name gets a
    suffix (`id`, `id_2`), so no column is lost.
  - "Advanced copy…": Separator, quote values (When needed, Always, Text only, Never), column
    names first, row numbers, text for NULL. An empty separator quotes only values holding the
    quote or a line break.
  - Ctrl+C, Copy selection and Copy as format a selection of up to 50,000 cells at once; a
    larger one is formatted in the background and lands on the clipboard when ready. A copy
    larger than 64 MB is refused with "The copy is larger than 64 MB and was not placed on the
    clipboard: export the rows to a file instead." (`GGS-TRF-0043`).
- "Export…" in the grid opens the export wizard on the result's query (any export format).

## Record view

One row turned on its side, a column per line, editable where the grid is, with previous/next.

- **Where:** "Record view (Tab)" button in the grid bar, or Tab in the grid.

## Selection aggregates

Count, Distinct, NULLs and, for numbers, Sum, Average, Minimum, Maximum and Median of the selected
cells.

- **Where:** status line under the grid (count, sum, average) and the side panel's "Selection
  aggregates".
- **Notes:** Distinct tells values apart by their full content (binary values byte by byte;
  numbers, dates and times by value, without formatting them). A selection of up to 50,000 cells
  is summed at once; a larger one is summed in the background ("Summing the selected cells…",
  with a spinner in the status line and the side panel), and changing the selection meanwhile
  cancels it.

## Column filters and quick filters

Filter rows by conditions on columns.

- **Where:** "Column filters" bar; cell context menu > Quick filter; column header > Filter on
  this column.
- **How:**
  - Operators: =, ≠, <, ≤, >, ≥, IN, BETWEEN, LIKE, contains, starts with, ends with, NULL.
  - Several conditions joined by All (AND) or Any (OR); "Preview SQL" shows the WHERE clause.
  - Quick filter from a cell value, "Values from the clipboard" or "Most frequent values"
    (top 30 of the column, counted again only when the rows shown change). The clipboard is read
    in the background; when it holds no text the footer says "The clipboard holds no text that
    could be read". "Paste as new rows" reads it the same way.
  - "Save filter" keeps a named filter per table; "Saved filters" reapplies it.
  - "Condition" and "Filter on this column" add a condition on the first shown column (or the
    column clicked) with no value: a condition whose operator takes a value filters nothing,
    in the grid and in the WHERE clause, until one is typed.
- **Notes:** in the results grid filters apply to the rows already read; in the data editor "Use
  the column filter as WHERE (read on the server)" adds the filter to the WHERE already typed
  (`(typed) AND (filter)`, each part closed on its own line, so a `--` comment in the typed WHERE
  never swallows the rest), so the server returns the rows the grid showed. One rule decides case, in the grid and in the
  WHERE clause alike: on a text column every test (=, ≠, <, ≤, >, ≥, IN, BETWEEN, LIKE, contains,
  starts with, ends with) ignores case and is written `LOWER(column) … LOWER(…)`, so the server
  returns the rows the grid showed; numeric columns compare numbers (a value that is not a plain
  finite number, such as `inf`, is quoted); other columns (dates, times…) compare their text
  exactly; contains, starts with, ends with and LIKE on a column that is not text read it as text
  first through the engine's cast (`CAST(column AS TEXT)` on PostgreSQL and SQLite, `VARCHAR` on
  DuckDB, `CHAR` on MySQL, `NVARCHAR(MAX)` on SQL Server, `TO_CHAR` on Oracle). An empty IN list
  matches nothing (`1 = 0`) and an empty NOT IN every non-NULL value. IN lists are separated by commas; a value holding a comma or a quote is written in
  single quotes (`'a,b'`, `'it''s'`), as "Values from the clipboard" does. A group clicked in
  "Grouping" filters on its full values (NULL as IS NULL). Contains, starts with and
  ends with match their text literally: `%`, `_` (and `[` on SQL Server) are escaped with
  `ESCAPE '!'`; LIKE keeps them as wildcards. Every value is written as one quoted literal of the
  connection's engine.

## Grouping

Group the rows by one or more columns with counts and percentages.

- **Where:** side panel "Grouping"; column menu > Group by this column.
- **How:** pick the columns; "Only duplicates" keeps groups with more than one row; click a group
  to filter the grid to it.

## Column tools and formats

- **Where:** column header menu; Columns manager.
- **How:**
  - Hide column, Pin to the left / Unpin, move Left / Right, Show all columns; "Columns" lists
    them with a search box. Left / Right, and Move up / Move down in "Columns", follow one rule:
    they swap the column with its visible neighbour (hidden columns are skipped, and a hidden
    column cannot be moved); a pinned column moves among the pinned ones and never crosses into
    the unpinned ones.
  - Format: Default, Thousands separated, Percent, Hexadecimal, Unix time (s), Unix time (ms),
    Check boxes for booleans.

## Colours and heatmap

- **Where:** column header menu > Heatmap; cell context menu > Colour rows > Rows with this value;
  Clear colours.
- **How:** a heatmap shades a numeric column by value; colouring by value tints every row holding
  that value.
- **Notes:** the heatmap's range is the smallest and largest value of the rows shown, worked out
  again after every filter, sort or edit.

## Find and replace in results

- **Where:** "Find and replace (Ctrl+F / Ctrl+H)" in the grid bar.
- **Notes:** replace works only on editable cells of rows not marked for deletion, and becomes
  pending changes. Replace checks that the current match still matches the find text and options;
  when it no longer does, it moves to the next match instead of writing, and the next Replace
  writes that one. Find next and previous walk the cells from the current match and stop at the
  next one. Cells are matched where they lie, never copied or lowercased whole. On a view of
  more than 50,000 cells, Find, Replace All, "Grouping" and "Top values" run in the background
  (a progress bar shows meanwhile) and the window stays responsive. Such a run stops when what
  it was for changes (the rows, the columns shown, the find text or options, the replacement)
  or when its find bar, panel or menu closes; nothing it found is then applied. "Top values"
  lists the most frequent values first, equal counts in value order. A replacement that empties a
  text writes an empty text, never NULL.

## Value viewer

A cell in full, for what the grid cannot show.

- **Where:** cell context menu > View value.
- **How:** views Text, JSON (pretty-printed), Tree (JSON with "Search keys and values"), XML
  (formatted), Hex, Image (PNG, JPEG, GIF, WebP, BMP) and Geometry.
- The views are prepared in the background (the JSON is parsed once). Text, JSON and XML show at
  most the first 1,048,576 characters and Hex the first 64 KiB, with a note when the value is
  longer ("Only the first 65536 bytes are shown in hex. Copy and Save to file take the whole
  value."); the XML view stops indenting past 64 levels (unclosed HTML tags such as `<br>`). The
  Tree shows the first 5000 items of an array, then "… N more items"; its search is worked out
  once per text typed; Copy and "Save value to file…" (also in the viewer) always take the whole value.
- "Load from file…" and "Save value to file…" for BLOBs and long text. Both run in the
  background (they show in the Task center); a file larger than 256 MB is refused with the error
  `GGS-GRID-0003`, and a value is saved through a temporary file renamed into place. When the
  rows change while the file is chosen or read (another page, an apply, an undo), nothing is
  written and the grid says so.
- Images are decoded in the background, up to 8192 pixels per side; a larger or damaged image
  shows "The image cannot be shown: it is damaged or larger than 8192 pixels per side."
- Geometry draws WKT shapes (POINT, LINESTRING, POLYGON, MULTI- forms, MULTIPOINT with or
  without parentheses around each point, and GEOMETRYCOLLECTION,
  with SRID) and binary geometries: WKB and EWKB (PostGIS `geometry` and `geography`, as hex text
  or bytes, with Z/M coordinates and SRID; DuckDB spatial WKB), the SQL Server `geometry` and
  `geography` native serialization (geography points are read latitude first), MySQL's internal
  format (SRID prefix + WKB), SpatiaLite blobs (compressed ones too) and GeoPackage blobs. The
  format recognised and the SRID are shown above the drawing. Optional "Map background" draws map
  tiles behind longitude/latitude shapes. Points with an infinite or NaN coordinate are left out;
  vertex dots are drawn for shapes of up to 2000 points, and the projected shape, drawn as one
  mesh made once, is kept until the viewer is resized.
- **Notes:** map tiles are off by default; nothing is downloaded until you turn them on and give
  a tile URL. The last 256 tiles are kept in memory; a tile that failed to download is tried
  again after 30 seconds.

## Editing data

Results of a single table edit in place; changes are held as pending until applied.

- **Where:** grid; cell context menu; grid bar.
- **How:**
  - Edit value, Add row, Delete row, Duplicate rows, "Paste as new rows" (tab-separated text from
    a spreadsheet; a cell in double quotes may hold tabs, line breaks and `""` for a quote, as
    spreadsheets copy it).
  - Set value on many cells: Set to NULL, DEFAULT, NOW(), Empty text.
  - "Write an SQL expression (\func)" stores a SQL expression instead of a literal.
  - Undo (Ctrl+Z) / Redo (Ctrl+Y or Ctrl+Shift+Z) of pending edits; Discard changes. The
    history keeps up to 200 steps and at most a million edited cells across them (the oldest
    steps go first). The grid's keys (Undo, Redo, Find, Replace, Tab, F2 / Enter to edit,
    Delete) follow the keyboard preferences.
  - Escape leaves a cell editor, in the grid or the record view, without keeping what was typed.
  - "Preview SQL" shows the statements; "Apply changes" runs them. Stop interrupts a write that
    waits, for example on a row another session has locked, and each statement is bounded by
    the command timeout (Preferences); either way the whole set is rolled back.
  - While changes are being applied the grid takes no edit: typing, Set value, Replace, Undo
    and the like are refused with "Changes are being applied; make this edit again once they
    are written.". A file read ("Load from file…") or a clipboard read ("Paste as new rows") that
    lands meanwhile waits for the apply to end and is then used on the same row. Only the
    changes the apply sent become the rows; anything else stays pending.
- **Notes:** each UPDATE or DELETE must change exactly one row, counted for the statement
  itself: rows a trigger writes (an audit table, say) do not count, so a table with such a
  trigger stays editable; on SQL Server the count is the server's `@@ROWCOUNT` right after the
  statement. A row changed or deleted by someone else since it was read is not overwritten. The
  grid says why a result is read-only (computed columns, several tables, no key, read-only
  connection, or a driver that did not report which table the rows came from). On ODBC a result
  is editable when the driver names each column's base table and column. When the engine names
  the table's database (SQL Server, and ODBC for a database other than the current one), edits
  are written to `database.schema.table`, never to a same-named table of the current database.
  Table names are compared exactly as the engine reports them: a join of `"Orders"` and
  `orders` (two tables on a case-sensitive engine) is read-only. A key counts only when the
  result holds all of it: selecting one column of a two-column primary key leaves the result
  read-only ("no key"). The table a column comes from is asked of the engine only for a result
  shown in the grid, never for an export, a catalogue read or another internal query. On SQL
  Server a description the engine could not give (a lock wait, say) is asked again on the next
  run, and the description is never skipped because of a transaction that is not really open:
  the driver follows the transaction the server reports. A query is described whatever comments
  stand before it, and a batch that changes a table anywhere in it (CREATE, ALTER, DROP,
  `sp_rename`, USE) makes the next run ask again, so a changed key is never taken from an older
  description. Text inside strings and comments never counts as a `SET NOEXEC ON` or a
  `SHOWPLAN` switch. On PostgreSQL a value of a type read
  through its text form (`record`, `regclass` and the other `reg*` types, `point` and the other
  geometric types, `tsvector`, `pg_lsn`, an extension's type) is shown as PostgreSQL writes it,
  never as raw bytes. On Oracle a native `JSON` (21c) or `VECTOR` (23ai) column is read as its
  text, and a value with no text at all (a nested `CURSOR(…)`) shows its type, `(REF CURSOR)`. The key rule applies on every engine that edits results (PostgreSQL, SQL Server, Oracle, SQLite from its table
  information, MySQL/MariaDB from `information_schema` read once per table on a side
  connection, where each table's key size is read again after five minutes and at once after
  the session runs `ALTER`, `CREATE`, `DROP` or `RENAME`, ODBC from the driver's primary keys). A key column selected twice still counts
  once. On MySQL/MariaDB the side connection is opened when first needed and closed after a minute without a lookup; when the server refuses it
  (an account allowed a single connection), it is not tried again for a minute. On SQL Server
  the table information is asked after the statement with a 10-second lock timeout (or the
  statement's own, when shorter): a schema lock, Stop or an error there only leaves the result
  read-only, and the session (temporary tables, SET options) is kept. On ODBC the primary-key
  lookups run under the command timeout and Stop, like the statement itself.
  Running again with
  unapplied changes asks "Discard and run".

## Choosing a key and editing join results

When the engine reports no key, or the rows come from a join, choose which table to edit and the
columns that identify a row.

- **Where:** read-only notice > "Choose key…".
- **How:** pick the table and key columns; "Remember for this table" keeps the choice.
- **Notes:** non-unique columns would change more than one row: the change is stopped. The
  table name is always written quoted by the engine's dialect: a key chosen or remembered while
  the connection is closed waits for it ("The connection of these results is closed: the change
  cannot be applied." for a choice made then).

## Following foreign keys

- **Where:** foreign-key cells (marked) and the cell context menu.
- **How:**
  - A foreign-key cell whose key is set carries a small arrow in its bottom-right corner, "Open
    the referenced row in a new query": it opens a query tab on the same connection that runs
    `SELECT * FROM <referenced table> WHERE <referenced column> = <value>` (every column of a
    composite key; a production connection asks first, as every run there does). A key with a
    NULL part has no arrow.
  - "Foreign key labels", in the grid's toolbar of a result with foreign keys, shows or hides
    the referenced row's description beside each key value. It is off by default, and the
    descriptions are read from the server only while it is on.
  - "Show the linked record" shows the referenced row in a small window. The lookup leaves the
    grid's open cursor alone, so "Load more" still works afterwards. On a row whose key is NULL
    the entry is disabled: "The foreign key of this row is NULL: it points at no record."
  - "Open the referenced row's table" opens the data editor already filtered to it.
  - "Rows referencing this one…" lists the tables that point at the row and opens them filtered.
    The tables are found with one catalogue query on SQL Server, PostgreSQL, MySQL, MariaDB and
    Oracle; elsewhere every table of the schema is searched, in the background; closing the window, closing the
    grid or reading new rows stops the search, also in the middle of a catalogue read. A
    foreign key names a table by its exact name; another case matches only when no table has
    that exact name (`Orders` and `orders` are never mixed). A table whose key uses a column the result does
    not hold is listed greyed out ("The result does not hold every column of this key, so the
    referencing rows cannot be found"): it is never opened with a partial or empty filter. When
    the catalogue cannot be read the window says "The referencing tables could not be read".
  - "Next description column" shows a descriptive column of the referenced table beside the id
    (and turns "Foreign key labels" on).
    Descriptions are read for every distinct key value of the rows, 1,000 values per query, and
    for the rows "Load more" appends later.
- **Notes:** following a key only reads. Background reads of the grid (descriptions, referencing
  tables, foreign keys) stop when the grid closes or gets new rows. A cell of a row marked for
  deletion cannot be edited, from the keyboard, a double-click or a menu.

## Compare two results

- **Where:** results tab menu > Compare with.
- **How:** rows matched by key columns or by position; differences marked; "Numeric tolerance";
  "Ignore columns"; "Only differences"; summary "N same · N changed · N only left · N only right".
- **Notes:** the comparison runs as a background task (a spinner shows meanwhile, and it is
  listed in the Task center as "Comparing results"); a change of keys, ignored columns or
  tolerance cancels the comparison running and starts a new one; dragging the tolerance compares
  again when the drag ends. Key columns need not be unique: the rows of a key are paired in
  order (the first left row with the first right row, and so on), the rows left over are only
  left or only right, and the bar says how many left rows and how many right rows share their
  key with another. A key column the right result does not have is disabled in Key columns ("…
  has no column of the same name on the right, so it cannot match rows."); when the engine's key
  is such a column, rows are compared by position and the bar says "A key column is missing on
  the right: rows are compared by position.". With "Only differences" on, the rows shown are
  picked once per comparison, also when no row differs. Columns are matched by name; a column only the
  right result has is added at the end and counts as changed on matched rows. Binary values
  compare byte by byte and keys use the full value, never the shortened text shown. NaN equals
  NaN, and an infinity equals the same infinity, with or without a tolerance. Without a tolerance, integers and decimals compare digit by digit (ids past 2^53 and
  decimals with more than 15 digits are told apart; `7.50` equals `7.5`); a tolerance compares
  them as numbers.

## Data editor

A table's rows a page at a time.

- **Where:** Object explorer > table context menu.
- **How:** WHERE condition and ORDER BY typed in the bar; First, Previous, Next and Last page;
  "Open in a SQL editor" turns the current query into a script.
- **Notes:** apply or discard pending changes before loading other rows. While changes are
  being written, the page buttons, Refresh, Apply and "Use the grid's filter" are disabled
  ("Waiting for the changes being written"), so edits being written are never kept for the page
  and written a second time. Edits of a table whose rows the engine cannot find by key keep the
  page where it is ("Apply or discard the pending changes before loading other rows."): the
  column filter is then not moved into the WHERE either, so the bar never shows a WHERE that
  was not read.

![The data editor](../screenshots/10-data-editor.png)
