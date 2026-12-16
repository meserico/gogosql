# ER diagram and query builder

The ER diagram draws tables and their foreign keys from the catalogue, so you can read a schema
at a glance, document it, and sketch new relationships. The query builder writes a SELECT for you
from tables you drop on a canvas, and can read an existing SELECT back for visual editing.

![ER diagram](../screenshots/15-er-diagram.png)

## Opening an ER diagram

- **Where:** Database > ER diagram; context menu on a schema or database > ER diagram; context
  menu on a table > ER diagram; on a multi-selection of tables > ER diagram.
- **How:** each table is a box with its columns and keys; each foreign key is a line between two
  boxes. Boxes are laid out automatically and can be dragged; the canvas pans and zooms (Zoom in,
  Zoom out, Fit). Read again reloads the tables: the boxes already drawn stay where they are,
  tables new to the diagram are placed below them, and the selected table stays selected.
- **Notes:** tables and foreign-key references are matched by the engine's own name rule, so two tables differing only in case (PostgreSQL, Oracle, MySQL) stay two boxes; columns are matched by the same rule, so `"Id"` and `id` are two rows where the engine tells them apart; at most 150 tables are drawn; the diagram says how many were left out (with Neighbours, also the tables of a schema past the first 300, which are not searched). A dark-theme
  view is in [22-er-diagram-dark](../screenshots/22-er-diagram-dark.png).

## Keyboard and screen readers

- **How:** Tab reaches the tables of the diagram; the arrow keys move from one table to the next
  (wrapping around), and the table reached is selected and brought into view. Screen readers
  announce each table with its name, column count and columns (type, primary key, the table a
  column references, nullable), and each relationship as "Relationship name: table (columns)
  references table (columns)". Notes are reached with Tab too, even out of view; Enter opens the
  focused note for editing. Header colour in the toolbar sets the selected table's colour, and
  in edit mode Link to adds a foreign key from the selected table without a drag. Escape closes
  the note editor, the Add column form and the Print / Export PDF window.

## Neighbours

- **Where:** View menu of the diagram > Neighbours (FK hops): N…, when the diagram was opened
  from selected tables; it asks the number.
- **How:** adds the tables reachable through foreign keys, from 0 to 5 hops away. The diagram is
  read again once the number is accepted, and the connection's cached catalogue is kept (only
  Refresh reads it anew). The
  value is kept with the diagram in the work session.

## View options

- **Where:** View menu of the diagram.
- **How:** notation Simple lines, Crow's foot or IDEF1X; Key columns only to hide the other
  columns. Auto layout, in the toolbar, puts the boxes back in place.

## Layout, notes and colours

- **Where:** Layout menu of the diagram; right-click on a table.
- **How:** Save layout… and Open layout… store the box positions, notes and colours in a file.
  Add note places a free-text note on the canvas (Delete note removes it). Header colour gives a
  table its own colour; **Custom colour…** opens the colour picker (the one work sessions use:
  presets, recent colours, spectrum, hex and RGB) on the table's colour, and OK applies it;
  Default colour resets it.
- **Notes:** notes and colours live only in a layout file: once they differ from the last layout
  saved or opened, closing the diagram asks first.

## Edit mode

Sketch relationships and new tables from the diagram; nothing changes until you apply it.

- **Where:** the Edit button in the diagram toolbar.
- **How:**
  - Drag from one table to another to add a foreign key to the target's primary key; the line
    is drawn at once and the change joins the pending changes of the table. An existing column
    named after the referenced table and key (`customers_id`, `customersid` or the key's own
    name) is used unless another key of the table already uses it, otherwise one is added
    (`customers_id`, then `customers_id2` for a second link to the same table) and shown in the
    box as pending. The key is named `fk_<table>_<referenced table>`, numbered when the table
    already has that name. The script comes from the engine's DDL generator, written for each
    table from all of its pending changes together (DuckDB and SQLite rebuild the table once,
    keeping every key and column proposed on it). When the engine cannot add the key, or the target has no primary
    key, the link is refused with a "Foreign key not added" notice that gives the reason.
  - Add column (with a table selected) opens a row above the canvas: Name, Type (the engine's
    types, or any typed), Nullable and Default; Add puts the column in the table's box, marked
    as pending, and joins the table's pending changes. A name the table already has is refused.
  - Apply pending (N, the number of columns and keys proposed), or Ctrl+S, shows the script and runs it after confirmation; once it ran,
    the list empties and the diagram is read again with the boxes where they were. Discard
    pending changes drops the list and the added columns and lines. Refresh keeps the pending
    changes drawn. Every time the diagram is read again the pending changes are compared with
    what the server has: when the script stopped on an error after statements that stayed
    applied (DDL that is not transactional), the diagram is read again at once and the columns
    and keys already created leave the list, so the next Apply pending runs only what is left. Closing the diagram with pending
    changes asks first.
  - New table and Design table open the table designer.
- **Notes:** the usual safety rules apply: read-only connections cannot run the script, and
  production connections ask for an explicit acknowledgement.

## Export, copy and print

- **Where:** Export as menu of the diagram; Print….
- **How:**
  - Save as PNG…, Save as SVG…, Export PDF…. Every picture shows what the canvas shows: the
    notation (Simple lines, Crow's foot, IDEF1X), the header colours and the notes. The PNG
    fits the diagram into the view, takes it and puts the view back; when the diagram does not
    fit even at the smallest zoom, it says the picture is cut ("Picture cut") and suggests SVG or
    PDF. Save as PNG… is unavailable while the Print / Export PDF window is open, so the
    window never ends up in the picture.
  - Text formats, saved to a file or copied (Copy as …): Mermaid, PlantUML, Graphviz DOT and
    draw.io (the draw.io file keeps the boxes where you placed them). Names holding quotes,
    braces or line breaks are escaped in every format, so the file always opens. Each table's
    identifier in Mermaid, PlantUML and DOT is made from its position and its name, and its
    label shows `schema.name`, so tables whose names differ only in punctuation, non-Latin
    letters or schema stay distinct. In Mermaid a column name that its identifier would make
    equal to another one's gets a number (`a_b_2`), and a column whose identifier differs from
    its name keeps the real name in the attribute's comment.
  - Print… chooses printer, paper (A4, A3, Letter, Legal, named in the interface language),
    orientation, copies, and either Fit to one page or a scale with tiling over several pages.
    The PDF holds the diagram once, as a drawing every page places and clips, so a diagram
    tiled over many pages does not grow the file page by page.
- **Notes:** when no print spooler is found, or when the default printer is used and the
  spooler cannot print (no default destination), the diagram is opened as a PDF to print from
  the viewer; a failure on a chosen printer is reported. On Windows without SumatraPDF the PDF
  goes to the PDF application's own print command, which prints one copy: when more were asked
  for, the notice says so. The helper programs run without opening a console window. When the dialog opens, the fonts for
  text beyond Latin-1 are chosen in the background ("Checking the fonts for the diagram's
  text…"), each installed font read once, and the export or print button waits for them; the
  job then reuses them; when the diagram's text changes while the window is open (a refresh,
  a note), they are chosen again. Every print writes its own temporary file. Building the PDF, writing the files and sending them to the printer run in the
  background (they show in the Task center), so the window stays responsive; a print failure
  carries the code `GGS-ER-0001`, a file that is not a layout `GGS-ER-0002`.

## References graph

- **Where:** Properties panel > References tab of a table.
- **How:** shows the foreign keys that leave the table and those that point at it from other
  tables of the same schema (a key counts only when its table and schema are this table's).
  On SQL Server, PostgreSQL, MySQL, MariaDB and Oracle the keys pointing at the table are read
  with one query of the catalogue, whatever the size of the schema; on the other engines every
  table of the schema is read, in the background, and switching object stops the reading. The
  same reading serves the result grid's "Rows referencing this one…".

## Query builder

![Query builder](../screenshots/14-query-builder.png)

- **Where:** File > New visual query; context menu on a table or view > Build a query…; New view…
  > With the query builder.
- **How:**
  - Add tables and views from the list (with a filter) to the Diagram; drag a column onto another
    table to join them. A box shows 14 columns at a time: the mouse wheel over a box with more
    scrolls its list (a thin bar shows where), and a join to a column scrolled out of view meets
    the box at its top or bottom edge.
  - A schema or folder the login cannot list is skipped, with "N schemas or folders could not be
    listed…"; the tables found elsewhere stay in the list.
  - Joins: Inner, Left, Right, Full, Cross, Exists (semi-join) and Not exists (anti-join).
  - Columns grid: show, alias, aggregate (Count, Count distinct, Sum, Average, Minimum, Maximum),
    condition and value, Or conditions, sort and sort order.
  - Removing a table also removes its columns, joins and the Having conditions on its columns.
  - Having conditions (on "*" only Count is offered; any other aggregate needs a column, and the
    writer refuses one on "*" rather than turning it into COUNT(*)), Distinct rows only, Limit rows (written in the engine's own syntax: `LIMIT`,
    `TOP`, `FETCH FIRST`, or on Oracle before 12c the whole query wrapped in `WHERE ROWNUM <= n`).
    The limit always covers the whole result: a combined query on SQL Server is wrapped as
    `SELECT TOP (n) * FROM (…) AS q`, and read back the same way.
  - Combined queries: add UNION / INTERSECT / EXCEPT queries.
  - The Generated SQL updates as you edit; Run, Open in editor or Save as view. It stands beside
    the diagram, or under it when the tab is narrow.
  - Save as view writes the CREATE VIEW without the Limit rows value (a preview setting) and
    without the sorts, since a view has no order.
  - A query not yet kept (by Open in editor) is unsaved work: closing the builder asks
    "Save changes to "Query builder"?", and **Save** opens the query in a new SQL editor before
    the builder closes.
- **Notes:** warnings point out cross joins, filters or sorts on ungrouped columns, and combined
  queries with a different number of columns. A dark-theme view is in
  [23-query-builder-dark](../screenshots/23-query-builder-dark.png).

## Load SQL into the builder

- **Where:** Load SQL in the query builder.
- **How:** paste a SELECT: tables, joins, EXISTS, filters, grouping, HAVING, sorting and UNION are
  read back into the builder.
- **Notes:** parts that cannot be represented are listed and left out; text that is not a SELECT
  is refused. An EXISTS becomes a semi-join only when the WHERE joins its conditions with AND
  alone; next to an OR it is listed as not representable, so the meaning never changes.
  Literals are read with the connection's rules (MySQL backslash escapes and `"…"` strings,
  PostgreSQL `E'…'`), so values survive the round trip. A LIKE pattern holding an unescaped
  wildcard of the engine (`%`, `_`, and `[` on SQL Server) or a backslash without `ESCAPE` is
  listed as not representable, as are `TOP n PERCENT`, `WITH TIES` and a `TOP` in the first part
  of a combined query (it limits that part only). Numbers, parameters and value keywords
  (`NULL`, `TRUE`, `CURRENT_DATE`…) are never read as columns: `WHERE 1 = 1` or `SELECT 0 AS
  flag` is listed as not representable. A `*` next to other columns is listed too (a lone `*`
  is every column). `ORDER BY n` counts the statement's own select-list items and is read only
  when item `n` was read as a plain column, otherwise it is listed; so is a sort by the alias of
  an aggregate (`ORDER BY cnt`). Only `LIMIT n` and `FETCH FIRST|NEXT n ROWS ONLY` become the row
  limit: `FETCH … PERCENT` and `WITH TIES` are listed. A three-part source
  (`db.dbo.t`) keeps its database; `db..t` is listed. An empty string in an IN list
  (`IN ('', 'x')`) is kept as a value.
