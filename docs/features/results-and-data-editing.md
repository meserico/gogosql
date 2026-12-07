# Results and data editing

Query results and table data open in the same grid. It shows rows fast, filters, groups and
measures them, copies them in many formats and, when the engine says which table the rows come
from, edits them with every change previewed as SQL before it is applied.

![The results grid](../screenshots/07-results.png)

## The results grid

A virtualised table with row numbers, NULL shown distinctly, numbers right-aligned and resizable
columns.

- **Where:** results area of a SQL editor, and the data editor.
- **How:**
  - "Search the rows shown" filters the rows already read ("N of M rows").
  - Column header menu: Sort ascending, Sort descending, Original order, Size columns to content.
  - The header shows a pencil (editable) or a lock (read-only) and the column's type.
  - "First N rows only" warns when the result was cut at the row limit.

## Load more rows

Read more of a result than the row limit allowed.

- **Where:** bottom of the grid: Load more, Load all.
- **How:** a single plain query cut at the row limit keeps its result open, and Load more / Load
  all read the next rows from it: the statement does not run again and the rows already shown,
  and their edits, stay. How the result stays open depends on the engine:
  - PostgreSQL: a `DECLARE … CURSOR`, inside the user's transaction or one of its own.
  - SQL Server: an API cursor (`sp_cursoropen` / `sp_cursorfetch`).
  - Oracle: the statement's result set stays open and is fetched further.
  - SQLite: the prepared statement stays open and is stepped further.
  - DuckDB: the query runs in streaming mode and its chunks are read as asked.
  - MySQL and MariaDB: the rows the server is still sending are read as asked. A query that
    fails is reported with its error and is not run a second time.
  - ODBC: the statement's cursor stays open and is fetched further.
- **Closing:** the cursor closes when its result tab or editor closes, when anything else runs
  on the connection (another statement, a write from the grid, a script), and when a
  transaction is committed or rolled back. On PostgreSQL, SQL Server, Oracle and SQLite browsing
  the explorer and completion leave it open. MySQL, MariaDB, DuckDB and ODBC can do nothing else
  on the connection while a result is pending, so there those reads close it (a plain read is
  stopped on the MySQL server rather than sent to the end); on ODBC only reads that reach the
  driver do, so opening the Tables and Views folders keeps the cursor. The ODBC behaviour is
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
  - "Advanced copy…": Separator, quote values (When needed, Always, Text only, Never), column
    names first, row numbers, text for NULL.
- "Export…" in the grid opens the export wizard on the result's query (any export format).

## Record view

One row turned on its side, a column per line, editable where the grid is, with previous/next.

- **Where:** "Record view (Tab)" button in the grid bar, or Tab in the grid.

## Selection aggregates

Count, Distinct, NULLs and, for numbers, Sum, Average, Minimum, Maximum and Median of the selected
cells.

- **Where:** status line under the grid (count, sum, average) and the side panel's "Selection
  aggregates".

## Column filters and quick filters

Filter rows by conditions on columns.

- **Where:** "Column filters" bar; cell context menu > Quick filter; column header > Filter on
  this column.
- **How:**
  - Operators: =, ≠, <, ≤, >, ≥, IN, BETWEEN, LIKE, contains, starts with, ends with, NULL.
  - Several conditions joined by All (AND) or Any (OR); "Preview SQL" shows the WHERE clause.
  - Quick filter from a cell value, "Values from the clipboard" or "Most frequent values"
    (top 30 of the column).
  - "Save filter" keeps a named filter per table; "Saved filters" reapplies it.
- **Notes:** in the results grid filters apply to the rows already read; in the data editor "Use
  the column filter as WHERE (read on the server)". Text tests (LIKE, contains, starts with, ends
  with) ignore case in the grid, and the WHERE clause written from them compares
  `LOWER(column) LIKE LOWER(…)`, so the server returns the same rows. Contains, starts with and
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
    them with a search box.
  - Format: Default, Thousands separated, Percent, Hexadecimal, Unix time (s), Unix time (ms),
    Check boxes for booleans.

## Colours and heatmap

- **Where:** column header menu > Heatmap; cell context menu > Colour rows > Rows with this value;
  Clear colours.
- **How:** a heatmap shades a numeric column by value; colouring by value tints every row holding
  that value.

## Find and replace in results

- **Where:** "Find and replace (Ctrl+F / Ctrl+H)" in the grid bar.
- **Notes:** replace works only on editable cells and becomes pending changes.

## Value viewer

A cell in full, for what the grid cannot show.

- **Where:** cell context menu > View value.
- **How:** views Text, JSON (pretty-printed), Tree (JSON with "Search keys and values"), XML
  (formatted), Hex, Image (PNG, JPEG, GIF, WebP, BMP) and Geometry.
- "Load from file…" and "Save value to file…" for BLOBs and long text. Both run in the
  background (they show in the Task Center); a file larger than 256 MB is refused with the error
  `GGS-GRID-0003`, and a value is saved through a temporary file renamed into place.
- Images are decoded in the background, up to 8192 pixels per side; a larger or damaged image
  shows "The image cannot be shown: it is damaged or larger than 8192 pixels per side."
- Geometry draws WKT shapes (POINT, LINESTRING, POLYGON, MULTI- forms and GEOMETRYCOLLECTION,
  with SRID) and binary geometries: WKB and EWKB (PostGIS `geometry` and `geography`, as hex text
  or bytes, with Z/M coordinates and SRID; DuckDB spatial WKB), the SQL Server `geometry` and
  `geography` native serialization (geography points are read latitude first), MySQL's internal
  format (SRID prefix + WKB), SpatiaLite blobs (compressed ones too) and GeoPackage blobs. The
  format recognised and the SRID are shown above the drawing. Optional "Map background" draws map
  tiles behind longitude/latitude shapes.
- **Notes:** map tiles are off by default; nothing is downloaded until you turn them on and give
  a tile URL. The last 256 tiles are kept in memory; a tile that failed to download is tried
  again after 30 seconds.

## Editing data

Results of a single table edit in place; changes are held as pending until applied.

- **Where:** grid; cell context menu; grid bar.
- **How:**
  - Edit value, Add row, Delete row, Duplicate rows, "Paste as new rows" (tab-separated text from
    a spreadsheet).
  - Set value on many cells: Set to NULL, DEFAULT, NOW(), Empty text.
  - "Write an SQL expression (\func)" stores a SQL expression instead of a literal.
  - Undo (Ctrl+Z) / Redo (Ctrl+Y) of pending edits; Discard changes.
  - "Preview SQL" shows the statements; "Apply changes" runs them.
- **Notes:** a row changed or deleted by someone else since it was read is not overwritten. The
  grid says why a result is read-only (computed columns, several tables, no key, read-only
  connection, or a driver that did not report which table the rows came from). On ODBC a result
  is editable when the driver names each column's base table and column. When the engine names
  the table's database (SQL Server, and ODBC for a database other than the current one), edits
  are written to `database.schema.table`, never to a same-named table of the current database.
  Running again with
  unapplied changes asks "Discard and run".

## Choosing a key and editing join results

When the engine reports no key, or the rows come from a join, choose which table to edit and the
columns that identify a row.

- **Where:** read-only notice > "Choose key…".
- **How:** pick the table and key columns; "Remember for this table" keeps the choice.
- **Notes:** non-unique columns would change more than one row: the change is stopped.

## Following foreign keys

- **Where:** foreign-key cells (marked) and the cell context menu.
- **How:**
  - "Show the linked record" shows the referenced row in a small window.
  - "Open the referenced row's table" opens the data editor already filtered to it.
  - "Rows referencing this one…" lists the tables that point at the row and opens them filtered.
  - "Next description column" shows a descriptive column of the referenced table beside the id.
- **Notes:** following a key only reads.

## Compare two results

- **Where:** results tab menu > Compare with.
- **How:** rows matched by key columns or by position; differences marked; "Numeric tolerance";
  "Ignore columns"; "Only differences"; summary "N same · N changed · N only left · N only right".

## Data editor

A table's rows a page at a time.

- **Where:** Object Explorer > table context menu.
- **How:** WHERE condition and ORDER BY typed in the bar; First, Previous, Next and Last page;
  "Open in a SQL editor" turns the current query into a script.
- **Notes:** apply or discard pending changes before loading other rows.

![The data editor](../screenshots/10-data-editor.png)
