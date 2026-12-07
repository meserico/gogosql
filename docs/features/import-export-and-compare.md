# Import, export, transfer and compare

This area moves data in and out of GoGoSql and between databases, and compares schemas and data
across connections. Wizards show a summary of what will happen and write nothing until you
confirm; transfers and comparisons run in the background with a live log.

![Export wizard](../screenshots/11-export-wizard.png)

## Export data

- **Where:** Tools > Export Data…; context menu on a table or view > Export Data…; on a
  multi-selection > Export Data….
- **How:**
  - What to export: a whole table or view, several tables and views (filter, Select all /
    Select none), or the result of a query.
  - Content: Data, Structure (DDL), or Structure and data.
  - Formats: CSV / delimited text, Excel workbook, LibreOffice Calc, JSON, XML, Parquet,
    Fixed-width text, HTML table, Markdown table, SQL INSERT script. Each has its own settings
    (separator, encoding, header row, text for NULL, formula protection, sheet name, JSON layout,
    rows per statement, target table…).
  - Several objects: one file per object in a folder, one file per object in a ZIP archive, or
    every object in one file (a sheet per object in a workbook, a block per object in a script).
  - File name template with `{table} {connection} {date} {time} {timestamp}`.
  - Row limit (zero exports every row), skip files that already exist, carry on when one object
    fails, also copy the file's text to the clipboard.
  - The Summary page lists everything before you press Export.
- **Notes:** a file already there is replaced only once the new one is complete.

## Repeatable exports and export history

![Recent exports](../screenshots/19-export-history.png)

- **Where:** last step of the export wizard > Save as repeatable task; Tools > Recent exports….
- **How:** a saved export keeps its choices under a name, to run again by hand or from a
  scheduled task (see [Administration](administration.md)). Recent exports lists the exports that
  ran, newest first; Repeat opens the wizard on its summary with the same choices.

## Import data

![Import wizard](../screenshots/12-import-wizard.png)

- **Where:** Tools > Import Data…; context menu on a table > Import Data…; drag a file from the
  desktop onto a table or schema in the explorer.
- **How:**
  - Read from CSV, Excel, LibreOffice Calc, JSON, XML, Parquet or fixed-width text, with a
    preview.
  - Destination: an existing table, or a new table shaped after the file, with column types
    proposed from the data and an editable CREATE TABLE (Regenerate rebuilds it).
  - Column mapping from file columns to table columns.
  - Existing rows: add the rows, or replace every row in the table (asks first; stronger warning
    on production).
  - Update if exists (upsert): choose key columns; rows whose key exists are updated.
  - If a row is rejected: stop at the first failing row, or skip failing rows and report them,
    optionally writing them with the reason to a rejected rows CSV.
  - During the import: disable constraint checks, indexes (rebuilt afterwards) or triggers, where
    the engine allows it.
- **Notes:** Save definition… stores every choice in a `.ggsimport` file; Tools > Open import
  definition… and Tools > Recent imports… run an import again.

## Transfer data between databases

Copies tables from one connection to another, of the same engine or a different one.

- **Where:** context menu on a table > Transfer data to…; on a multi-selection > Transfer data
  to…; context menu on a schema or database > Compare, transfer and document > Transfer data to…;
  drag tables from the explorer (one, or a multi-selection) onto another connection, in the
  Connections panel or on its row or schema in the explorer.
- **How:**
  - Choose the target connection and schema.
  - Mapping of tables and columns, with names and types translated for the target engine (all
    editable); the DDL to run on the target is shown.
  - Target table: Create, Append, Empty first, or Drop and create.
  - Source filter (WHERE), Commit every N rows, Disable foreign-key checks while loading, and
    Update rows whose key exists (upsert).
  - The copy runs table by table with a live log.
- **Notes:** a production target needs an explicit acknowledgement. Dropped tables open the
  dialog with the connection they were dropped on as the target (and the schema, when dropped on
  a schema); a saved connection that is not open is connected first. Read-only connections and
  the tables' own connection take no drop.

## Run SQL file

- **Where:** context menu on a schema or database > Backup and restore > Run SQL file….
- **How:** runs a script file (for example a dump) on the connection. With "Continue after errors
  and report them" every statement is tried and the dialog ends with "N succeeded, M failed" and
  the errors.
- **Notes:** not available on read-only connections.

## Compare schemas

- **Where:** Database > Compare schemas…; context menu on a schema or database > Compare,
  transfer and document > Compare schemas….
- **How:**
  - Source: a Connection and its Schema (empty: the default one), or a DDL script file; Target:
    any open connection and its schema. From the Database menu both start on the connection in
    front; from the explorer the source is the schema clicked.
  - Ignore: Whitespace, Comments, Case, Column order, Collation, Permissions (grants, revokes
    and ownership). Whitespace, Case and Column order are on by default. What is ignored makes
    no difference in the status and writes no statement in the script; a different column order,
    when not ignored, marks a table Different without a statement (the target keeps its order).
  - Exclude objects: name patterns separated by commas, with `*` and `?` (`tmp_*, audit_log`),
    left out of the comparison and of the script.
  - Choose the object kinds: tables, views, materialized views, procedures, functions, sequences
    and triggers.
  - Each object is Identical, Different, Only in source or Only in target; Hide identical keeps
    the list short.
  - Selecting an object shows source and target DDL side by side, differences highlighted, and the
    statements that bring the target in line.
  - Tick the objects to include in the Migration script; "Drop what is only in the target" adds
    the drops. Apply to target, Open in editor or Save script….
- **Notes:** tables are compared across engines (types translated); other objects are compared by
  their CREATE scripts and only between connections of the same engine. A DDL file is read for
  CREATE TABLE and CREATE INDEX only; other statements are ignored and counted.

## Compare data

- **Where:** context menu on a table > Compare data….
- **How:** choose the target connection and table; rows are matched by primary key. The result
  counts rows to insert, update and delete; tick Insert, Update, Delete to build the sync script,
  then Apply to target or Open in editor.
- **Notes:** the table needs a primary key. Two result grids can also be compared from the
  results area (key columns, ignored columns, numeric tolerance, only differences).

## Deployment cart

Collects objects from several connections and deploys them together.

- **Where:** context menu on any object (except databases and schemas) > Add to deployment cart;
  the Deployment cart panel opens.
- **How:**
  - For each object choose DDL and/or Data, with an optional WHERE filter for the data.
  - Script before and Script after run around the deployment.
  - Export script writes one deployment script; Copy to connection deploys everything to a
    target; Compare compares the cart's tables with a connection's.
  - Save the cart to a file, Open a cart file, Empty the cart. The cart is kept between launches.

## Schema documentation

- **Where:** context menu on a schema or database > Compare, transfer and document > Generate
  HTML documentation.
- **How:** writes one self-contained HTML page listing every table with its columns, keys,
  indexes and foreign keys (linked to the tables they reference), and opens it in the browser.

## Sample data generator

- **Where:** context menu on a table > Generate sample data….
- **How:** choose how many rows; GoGoSql proposes plausible values per column (names, e-mail
  addresses, cities, phone numbers, dates, numbers, text sized to the column) and draws foreign
  key values from the rows the referenced tables really hold. The INSERTs are previewed, then run.
- **Notes:** not available on read-only connections.
