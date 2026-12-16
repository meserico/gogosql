# Import, export, transfer and compare

This area moves data in and out of GoGoSql and between databases, and compares schemas and data
across connections. Wizards show a summary of what will happen and write nothing until you
confirm; transfers and comparisons run in the background with a live log.

![Export wizard](../screenshots/11-export-wizard.png)

## Export data

- **Where:** Tools > Export data…; context menu on a table or view > Export data…; on a
  multi-selection > Export data….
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
    Each object streams straight into its archive entry, with nothing staged on disk; an object
    that fails part-way is taken back out of the archive.
  - File name template with `{table} {connection} {date} {time} {timestamp}`. For several
    objects the destination is a folder or archive: `{table}` expands to nothing there, the
    other variables as usual. `{table}` is the object's `schema.name` (dots become `_`) and is
    empty for a query; the wizard and saved or scheduled exports expand it by the same rule, so a
    repeated export writes the same file. The overwrite question is asked about the expanded
    path.
  - Row limit (zero exports every row), skip files that already exist, carry on when one object
    fails, also copy the file's text to the clipboard (offered only for one file in a text
    format, not for a workbook, Parquet, a script or an archive; read in the background; a file
    over 32 MB is not copied and the task reports why).
  - The Summary page lists everything before you press Export. Repeating an export whose format
    is no longer offered (a plugin's, removed since) names it in the summary ("… is no longer
    available: choose a format") instead of using another one.
  - The object list lays out only the rows on screen, so a catalogue of tens of thousands of
    tables scrolls as freely as a short one.
- **Notes:** rows are read from the server and written in batches on every engine, so a large
  table is never held in memory whole. A file already there is replaced only once the new one is complete. File names for
  several objects never use a name Windows reserves for a device (`CON`, `NUL`, `COM1`…): such a
  name gets a `_` after it; the `{table}` of a template follows the same rule. A SQL INSERT
  script of a table inserts into its schema-qualified name, also when several tables go into one
  script; a dot inside a table's own name stays part of it. A part of a typed table name that is
  already quoted (`"a.b"`, `[a.b]`, `` `a.b` ``) is kept as written only when every closing quote
  inside it is doubled; otherwise the whole part is quoted again, so a name cannot end the
  statement. On Oracle a text longer than the
  4000 bytes a literal may hold is written as a concatenation of `TO_CLOB` pieces, and an
  INSERT holding a binary value over 2000 bytes becomes a PL/SQL block (ended by a `/` line)
  that builds the value with `DBMS_LOB.APPEND` and then inserts it. The same holds for Copy as SQL INSERT, the shopping cart's INSERT script, the generated test data and data copies into Oracle. A script with Structure and data on SQL
  Server switches `IDENTITY_INSERT` on and off around the rows of a table with an identity
  column. Its INSERTs leave out the columns the engine computes (computed and generated
  columns, SQL Server `rowversion`); an identity generated `ALWAYS` keeps its values with
  `OVERRIDING SYSTEM VALUE` on PostgreSQL and is left out (numbered anew) on Oracle, which has
  no such clause. The same rule holds for a table the engine gives only as CREATE text: its
  columns are then read from the catalogue. Tables, views and routines are ordered by what they
  use: each definition is read once for the names it mentions, so a schema of thousands of views
  is ordered at once. An object that cannot be scripted (its definition, its DROP or its rows)
  is named with its reason in a `--` comment where it would have been, and in the summary with a
  coded, translated reason; the rest of the script is still written, and a table whose rows fail
  half-way keeps none of them in the script.
  The rows of a SQL INSERT statement are separated by the same line ending as the rest of the
  file, and a Markdown cell escapes backslashes before pipes. The HTML and Markdown tables show a missing value as `NULL` (the HTML one in muted italics), so it never looks like empty text. Fixed-width widths are whole numbers kept between 1 and 65535 (a width that is not a
  number, such as `1O`, is refused and named); columns past the declared widths are measured
  from the data (the rows wait in a temporary file, not in memory) and are bounded the same way,
  longer values being cut, and more widths than columns is refused. CSV and fixed-width text
  are written in the chosen Encoding (utf-8, utf-8-bom, latin1); a character Latin-1 cannot
  hold stops the export with an error naming it rather than becoming `?`. Formula protection in
  CSV also covers values starting with a tab or a carriage return, and the header row. An XML
  element name keeps only the characters XML allows in a name (`m²` becomes `<m_ name="m²">`). Excel cells hold numbers,
  booleans, dates and times as such; a date Excel cannot hold (before 1900 or after 9999, such
  as the `0001-01-01` placeholder) is written as its ISO text. A table named `History`, a name
  Excel reserves, gets the sheet `History (2)`. LibreOffice Calc cells are typed the same way
  (numbers, dates, times, booleans; a number with more than 15 significant digits stays text).
  Both sheet formats refuse a table wider than 16,384 columns or taller than 1,048,576 rows
  instead of writing a file the spreadsheet opens truncated. Every comment of a written script
  (Structure, Structure and data, the per-table titles of an INSERT script) has its line
  breaks (CR, LF and the Unicode line separators) replaced, so an object or connection name
  can never end a comment and become SQL.
  Parquet keeps an integer or boolean column only when every value fits it exactly, decided on
  the decimal digits and never through a floating-point number (1.5, 2 or
  `3.0000000000000001` turn the column to text rather than being rounded, and
  `9007199254740993` is written as itself), and a decimal column of up to 38 digits is written
  exactly as a Parquet decimal; a value that cannot be written unchanged stops the
  export with an error naming the column and the value; a timestamp with a time zone is stored
  as its instant in UTC and read back as a timestamp with an offset, so importing it into a
  `timestamptz` column gives the same instant whatever the session's time zone. A Parquet export
  can be cancelled while the file is being written.

## Repeatable exports and export history

![Recent exports](../screenshots/19-export-history.png)

- **Where:** last step of the export wizard > Save as repeatable task; the switch at the top of
  the export wizard (Tools > Export data…) > **Recent exports (N)**; the import wizard has the
  same switch, **Recent imports (N)**. There are no separate history entries in the menus.
- **How:** a saved export keeps its choices under a name (written in the background), to run
  again by hand or from a scheduled task. The button is enabled only when the export could
  run (its tooltip names what is missing: a format, a destination, objects, a whole-number row
  limit); saving again from the same wizard updates the task ("Update repeatable task")
  instead of adding another (see [Administration](administration.md)). Each transfer wizard
  opens on **New export** / **New import**; the other side of its switch, Recent exports (with
  the count, read in the background when the wizard opens), lists the exports that
  ran, newest first, as cards with **Repeat** and **Remove from the history**, and **Clear the
  history** and **Close** below. The switch is off while a transfer runs or a repeat waits for
  its connection. Repeat loads the export into the same wizard, back on its steps: on its summary with the same choices (on the destination step
  instead when objects that are gone leave one file where there were several, so the old
  folder or archive path is not used as a file). When the
  export's connection is saved but not open, Repeat opens it the usual way (asking for the
  password of an **Ask every time** connection, without opening an editor) and the wizard
  loads it once it is open; when the connection is neither open nor saved, "Connection no
  longer available" says so and the history stays up (for an import, "Connection not found",
  and the import still loads, for you to choose the connection); the list itself is read in the background, and **Remove from the history**
  and **Clear the history** rewrite the history file in the background too (Clear the history
  asks first, "Clear the history?", since it cannot be undone), as does the entry
  each finished export and import adds. With privacy mode on, the connection names in the
  history are masked. An export or import made on a database added to a SQL Server
  connection's tree (see [Object explorer](object-explorer.md#databases-of-a-sql-server-connection))
  keeps that database: Repeat opens the wizard on it again. When the database is no longer in
  the tree, "Database no longer in the tree" says so and names it; an export is then not
  reopened, and an import opens without a connection, for you to choose one.

## Import data

![Import wizard](../screenshots/12-import-wizard.png)

- **Where:** Tools > Import data…; context menu on a table > Import data…; drag a file from the
  desktop onto a table or schema in the explorer.
- **How:**
  - Read from CSV, Excel, LibreOffice Calc, JSON, XML, Parquet or fixed-width text, with a
    preview; the preview of an Excel or Calc sheet reads only its first rows, not the whole
    sheet, and the preview of a JSON or XML file collects column names from the rows it reads
    only. CSV and fixed-width text are read in the chosen Encoding; a line that is not valid
    UTF-8 stops the read with an error naming the line and suggesting the latin1 encoding,
    instead of storing replacement characters. JSON, XML, LibreOffice Calc and Parquet text,
    which is UTF-8 by definition, follows the same rule: bytes that are not UTF-8 stop the read
    with the same coded error (`GGS-TRF-0003`), naming the byte or the row.
  - The sheet of an Excel or Calc file is the one named in Sheet name, matched ignoring case
    (`Data` finds `data`), else the first sheet; a Calc file is read once to choose it.
  - Destination: an existing table, or a new table shaped after the file, with column types
    proposed from the data and an editable CREATE TABLE (Regenerate rebuilds it). Each file
    column keeps its own type by position, so two columns whose names differ only by case
    (`code`, `Code`) get the types chosen for each, also when an import is restored. The types are
    proposed from up to 10,000 rows read in the background with the preview (20 of them are
    shown), so a value that first appears further down still decides the type. Timestamps with
    an offset propose the engine's zoned type (`timestamptz`, `datetimeoffset`,
    `TIMESTAMP WITH TIME ZONE`).
  - Column mapping from file columns to table columns; only the rows in view are laid out, so
    a file with hundreds of columns maps as quickly as a small one. Going Back from the Summary
    and changing the mapping or the table name writes the CREATE TABLE again; going Back and
    Next without a change keeps the edited one, and an edited CREATE that starts with a comment
    is still the one run. A CREATE TABLE preview still being written when the mapping changes
    is dropped when it arrives, and the import never runs a statement written for another
    mapping.
  - Existing rows: add the rows, or replace every row in the table (asks first; stronger warning
    on production).
  - Update if exists (upsert): choose key columns; rows whose key exists are updated.
  - Columns the target computes itself (computed and generated columns, SQL Server
    `rowversion`) are not offered on the mapping page and are left out of the import, even
    when the file names them (a file exported from the same table); an identity generated
    `ALWAYS` keeps the file's values on PostgreSQL (`OVERRIDING SYSTEM VALUE`, in an upsert
    too) and is left out on Oracle. A target named with its database (`otherdb.dbo.t` on SQL
    Server) is read from that database's catalogue.
  - Header names: a blank one becomes `columnN`, and names spelled alike ignoring case get
    `_2`, `_3`… (CSV, fixed-width text, Excel, Calc, JSON keys, XML elements and Parquet
    columns alike). XML cells of different namespaces with one local name (`<a:x>`, `<b:x>`)
    are two columns (`x`, `x_2`). A CSV row with more non-empty fields than the columns set by
    the first row stops the read naming its line (`GGS-TRF-0042`), rather than losing its last
    values. The CSV delimiter must be one
    ASCII character other than a letter, a digit, the quote or a line break, for reading and
    writing alike (`GGS-TRF-0024`).
  - Numbers are kept exact: a JSON number of any length (up to 1000 digits on each side of the
    point) is read as a decimal, never rounded through a double; a JSON escape that is a lone
    surrogate stops the read with `GGS-TRF-0031`.
  - If a row is rejected: stop at the first failing row, or skip failing rows and report them
    (a row's own error is told from one that ends the session by the engine's rule: on MySQL
    and MariaDB by the error number as well, on ODBC every general `HY000` error is a row's unless the driver reports the connection
    dead),
    optionally writing them with the reason to a rejected rows CSV (row number, reason, then the
    mapped file columns, in mapping order). Choosing to skip proposes a name next to the source
    that no file holds yet (`orders_rejected.csv`, then `orders_rejected_2.csv`…), and the Summary
    shows it. The file is always a new one: an existing file is refused with "already exists and
    was left untouched", unless it was chosen with Browse…, whose dialog asks before replacing
    it; the file being imported is never accepted. An empty file is removed at the end only when
    the import created it. The wizard compares the two paths as written (`./orders.csv` and
  `orders.csv` are the same file), and the import compares the resolved files again before it
  opens anything. The file is written as rows are skipped; the result keeps the first
    1000 reasons and counts the rest. A failure to write the file never hides the import's own
    error. These refusals come before the new table is created and before the statements run
    before the import.
  - During the import: disable constraint checks, indexes (rebuilt afterwards) or triggers, where
    the engine allows it. Checks that can fail at once (no upsert on the engine, replacing every
    row while skipping bad ones without savepoints) run before the new table is created and
    before anything is disabled; once something is, it is switched back on however the import
    ends, cancelled or failed. A new table the import created is dropped again when the import
    fails or is cancelled. Each value is converted for the type of its own target column, found
    by its exact name first (`ID` and `id` may be two columns).
  - Every JSON record must be an object of named values: an array or a lone value has no names
    to map, so the read stops with `GGS-TRF-0034` naming the record rather than importing it as
    an empty row. A JSON record longer than 256 MB is refused (`GGS-TRF-0040`), since a record is
    held whole while it is read. A LibreOffice Calc row expanded past 256 MB by repeated cells or by runs of
    spaces (`text:s`) is refused (`GGS-TRF-0020`). Parquet writes date columns as dates (its
    DATE type). A Parquet decimal column whose scale is negative, above its precision or above
    76 is refused (`GGS-TRF-0041`). An Excel cell past the last row or column a worksheet holds
    (1,048,576 rows, 16,384 columns) stops the read (`GGS-TRF-0019`, `GGS-TRF-0018`). If the
    background reader of an Excel or Calc sheet stops before the end of the sheet, the read
    fails (`GGS-TRF-0039`) rather than importing the rows read so far as the whole sheet.
  - Files are read as a stream: JSON and XML hold one record at a time, Parquet reads the
    columns of a row group together a batch of rows at a time (and the preview stops at its
    rows),
    and Excel and LibreOffice Calc sheets are read row by row in the background (a first pass
    finds the header and the width, a second hands the rows over), for the preview and the
    import alike, so a million-row sheet never sits in memory; the type sample is read once and
    reused by the import. A Parquet file whose row count
    does not match its columns is refused as damaged. A LibreOffice Calc sheet, like an Excel
    one, starts at its first row and column holding a value (empty rows and columns above and
    left of the table are a gap, not data or header); it keeps long runs of empty cells in
    place, streams repeated rows one at a time, and is refused (`GGS-TRF-0020`) only when the
    repeated cells of one row would expand it to more than 256 MB of text.
  - A target that cannot be read because of a lost connection is reported as such, never taken
    for a table to create. A file dropped on a schema proposes a table named after the file,
    dots included (`sales.2024.csv` gives `sales.2024`).
- **Notes:** Save definition… stores every choice in a `.ggsimport` file (key columns for
  update if exists, the rejected rows file, what is disabled during the import and the edited
  CREATE TABLE included), written in the background, and so does the import history; the import wizard's Recent
  imports lists the imports that ran (Repeat, Remove from the history, Clear the history) and
  has **Open definition…**, which reads a `.ggsimport` file in the background and loads it into
  the wizard; both run an import again. Whether the file of
  a restored import is still there is asked in the background; when it is gone the wizard opens
  on its first step. A restored import never replaces an existing rejected rows file.

## Transfer data between databases

Copies tables from one connection to another, of the same engine or a different one.

- **Where:** context menu on a table > Transfer data to…; on a multi-selection > Transfer data
  to…; context menu on a schema or database > Compare, transfer and document > Transfer data to…;
  drag tables from the explorer (one, or a multi-selection) onto another connection, in the
  Connections panel or on its row or schema in the explorer.
- **How:**
  - Choose the target connection and schema. Leaving the schema box reads the mapping again
    only when the schema really changed, so edits to names and types are kept.
  - Mapping of tables and columns, with names and types translated for the target engine (all
    editable); the DDL to run on the target is shown. Types are recognised by whole words of
    their name (an `interval` or a `point` is not taken for a number; an unknown type becomes
    text), and a time of day keeps its microseconds on MySQL (`TIME(6)`). Rows go in several to
    an INSERT, or one per INSERT on engines that refuse a list of rows (Oracle before 23ai, and an
    engine behind ODBC that is not known to take one).
  - Target table: Create, Append, Empty first, or Drop and create (which also works when the
    table is not there yet, on every engine: through ODBC the table is looked for first).
  - Source filter (WHERE), Commit every N rows, Disable foreign-key checks while loading, and
    Update rows whose key exists (upsert). Upserts on every engine (and the Merge data script)
    are written by one builder; into a PostgreSQL identity generated `ALWAYS` it carries
    `OVERRIDING SYSTEM VALUE`.
  - The copy writes through a connection of its own to the target, opened from the same
    connection settings for the whole run and closed at its end: its transactions, switched-off
    checks and `IDENTITY_INSERT` never reach the connection the editor uses, nor a transaction
    left open there. A database that lives only in its connection (DuckDB, or SQLite in memory: the Memory mode, `:memory:`, or a `file:` URI with `mode=memory` or `vfs=memdb` not shared with `cache=shared`, or a `memdb` name starting with `/`)
    is written through the editor's connection instead, and refused while a transaction is open
    on it (`GGS-SES-0009`).
  - The copy runs table by table with a live log. Cancelling stops the source query too. Rows
    are read a batch at a time while the previous batch is written, so a large table is never
    held whole; the progress counts only the rows already committed in the target. A time with an offset copied to MySQL, written as a literal or bound as a parameter, is stored as that instant in the session's
    time zone, converted with that zone's rules at the value's own date (daylight saving time
    included): by the server inside the `TIMESTAMP` range, and outside it (before 1970 or after
    2038) by GoGoSql with the session's zone, read when the connection opens and again, before the next statement, after a `SET time_zone` (or `SET sql_mode`) changes it, a change made inside a stored procedure included (the server reports it through session-state tracking). A zone the client
    cannot name (a name the bundled time-zone database does not hold, or `SYSTEM` on a server
    whose system zone is only an abbreviation such as `EST`) is converted by the server, with the
    offset its own zone gives the same day and time of a year inside the range with the same
    calendar.
  - Disable foreign-key checks switches them off before the target is emptied or dropped (so
    Empty first and Drop and create work on a table other tables refer to, on SQLite, MySQL and
    PostgreSQL; SQL Server's switch belongs to the table and follows its creation), and returns
    them afterwards to what the session had, however the copy ends (on SQLite, MySQL and
    PostgreSQL); on SQL Server, re-enabling the constraints checks the copied rows, and
    a failure is reported instead of leaving them disabled.
  - On SQL Server, rows copied into a table with an identity column keep their values
    (`IDENTITY_INSERT` is switched on for the copy); on PostgreSQL they keep them in an identity
    generated `ALWAYS` too (`OVERRIDING SYSTEM VALUE`); on Oracle such a column is left out of
    the copy and numbered anew, as Oracle allows no explicit value in it. Computed and generated columns are not
    copied (the target computes its own), nor is a SQL Server `rowversion` copied into SQL
    Server; into another engine it is copied as binary data. Copying into an existing table
    reads the target's own catalogue the same way an import does: a column the target computes
    (a generated column, a computed column, a `rowversion`) is left out even when the source
    column is plain data. An upsert keyed on such a column (or on an Oracle identity generated
    `ALWAYS`) is refused before any row is written ("The upsert is keyed on column …, which the
    target table fills itself…", `GGS-TRF-0033`); the same holds for an import.
  - Type translation reads a type as its source engine means it: an Oracle `DATE` holds a time
    and becomes a timestamp, and a SQL Server `timestamp` (`rowversion`) is binary. It keeps time zones (`TIMESTAMP(6) WITH TIME ZONE`), keeps a time with a zone a
    time, maps unsigned 64-bit integers to `NUMERIC(20, 0)` (DuckDB `UBIGINT` included) and DuckDB `HUGEINT` to `NUMERIC(38, 0)`, Oracle `INTEGER` (`NUMBER(*, 0)`) to `NUMERIC(38, 0)` and `NUMBER(*, s)` to `NUMERIC(38, s)`, a MySQL `BIT(n)` wider than one bit
    to the number it holds (`BIGINT`, `NUMERIC(20, 0)` for 64 bits), SQL Server `money` and
    `smallmoney` to exact decimals with four places (`NUMERIC(19, 4)`, `NUMERIC(10, 4)`), keeps the scale of a decimal within its precision, and writes long MySQL text as
    `TEXT` beyond 1024 characters.
- **Notes:** a read-only target is refused with the same coded error as an import
  (`GGS-RO-0002`). Every error of an import, export or copy carries a `GGS-TRF` code and is
  shown in the interface language. The target's safety rules decide on the copy (it loads rows
  and, in every mode but Append, creates or drops tables): a blocked one disables Run with the
  reason, and one whose rules confirm writes (Production by default) needs the acknowledgement,
  asked again when the target changes. A target that cannot be connected after a drop says so
  ("The target connection could not be opened…") instead of waiting. Dropped tables open the
  dialog with the connection they were dropped on as the target (and the schema, when dropped on
  a schema); a saved connection that is not open is connected first. Read-only connections and
  the tables' own connection take no drop. A table that would be copied into itself (the
  target may reach the source's database, through the same connection or another one of the
  same engine whose host, port, database, service, alias, data source name, connection string
  or file (compared made absolute, `.` and `..` resolved, without case) cannot be told apart: a
  value set on one side only, or an endpoint spelled another way, counts as possibly the same;
  on MySQL and MariaDB the database is a schema of one server and is not compared; an
  in-memory database private to its connection is never shared, a shared-cache one is; file
  paths are compared made absolute, without case, a SQLite `file:` URI (lowercase scheme only, as SQLite reads it) as the path it names, and an in-memory URI only as the same in-memory name, never as a file. It
  names the same table in the same schema, matched by the target engine's identifier rules;
  with no schema typed, the target connection's default schema option exactly as written,
  else MySQL's default database or Oracle's user name folded to upper case, otherwise the
  source's) disables Run with the reason ("… would be copied into itself: choose another
  connection, schema or table name."), and the copy refuses it too (`GGS-TRF-0038`), so Empty
  first or Drop and create never empty the table being read.

## Run SQL file

- **Where:** context menu on a schema or database > Backup and restore > Run SQL file….
- **How:** runs a script file (for example a dump) on the connection. With "Continue after errors
  and report them" every statement is tried and the dialog ends with "N succeeded, M failed" and
  the errors. A file up to 1 MB is shown in the dialog and can be edited before it runs; a
  larger one shows "Large script (… MB): only the first 64 KB are shown", read-only, and runs
  straight from the file a few MB at a time, statement by statement (on SQL Server batch by
  batch), with a progress bar
  ("N statements run · P%") and Cancel. Copy and Open in editor are disabled for it. In every "run" dialog Open in editor is disabled while the statements run,
  so the run is never cut half-way.
- **Notes:** not available on read-only connections. The run log keeps the first 500 and the
  last 2000 lines, with a line saying how many were left out in between. A script file is
  decoded by the same rule as the SQL editor's: a UTF-8 byte-order mark is dropped, a UTF-16
  file (with its byte-order mark) is decoded, and anything else must be UTF-8; an invalid byte
  stops the read with "The script is not UTF-8 or UTF-16 text (invalid byte at offset …)"
  (`GGS-SCR-0001`), never replacing characters in the data. A `DELIMITER` line inside a string
  or a comment is not a directive. A run stopped by an error leaves the progress bar where it
  stopped.

## Compare schemas

- **Where:** Database > Compare schemas…; context menu on a schema or database > Compare,
  transfer and document > Compare schemas….
- **Layout:** the dialog "Compare schemas" opens with a one-line description, then two cards
  side by side, Source and Target, each with a label column (Connection, Schema / database)
  aligned in both; when the dialog is narrower than 640 points the cards stack. Between them
  "Swap source and target" trades connection and schema (only while the source is a
  connection). Under the cards, the Options accordion (collapsed at first, its state
  remembered) shows a summary such as "Object kinds: 7/7 · Ignored: 3". Compare is the accent
  button at the right under them; while it cannot run, the reason is written beside it
  ("Choose the source connection", "Choose the DDL script file", "Choose the target
  connection"), and while a comparison runs a spinner says "Loading…". The Objects list, the
  side-by-side DDL and the Migration script follow; before the first comparison a placeholder
  says "Choose the source and the target, then Compare: the objects that differ are listed
  here.", and a comparison that found nothing says "Neither side has objects of the chosen
  kinds.". The footer has Close on the left and Save script…, Open in editor and "Apply to
  target (N)" on the right; Apply is the accent button only when there is something to apply.
- **How:**
  - Source: the segmented choice Connection / DDL script. Connection: a connection and its
    Schema / database (empty: the default one). DDL script: the Script file chosen with
    Browse… (choosing DDL script with no file yet opens the dialog; cancelling it goes back to
    Connection), with the note "Only CREATE TABLE and CREATE INDEX statements are read; tables
    are compared with the target." (read
    with the target engine's lexical rules: a MySQL dump's backslash escapes and `#` comments,
    SQL Server's `GO`; column comments decoded with them; `character varying(n)` and
    `CHARACTER(n)` are types, `CHARACTER SET` a column clause); Target:
    any open connection and its schema. From the Database menu both start on the connection in
    front; from the explorer the source is the schema clicked.
  - Options > Ignore differences in: Whitespace, Comments, Case, Column order, Collation, Permissions (grants, revokes
    and ownership). Whitespace, Case and Column order are on by default. Case never applies to
    string literals: a view filtering on `'Active'` and one on `'active'` are Different. What is ignored makes
    no difference in the status and writes no statement in the script; a different column order,
    when not ignored, marks a table Different without a statement (the target keeps its order):
    its check box is disabled, with "Only the column order differs: the target keeps its order,
    so there is nothing to run." on hover. Ignoring collation removes each `COLLATE name`
    (bare, quoted or schema-qualified) and keeps the comma or parenthesis after it. A column
    whose own collation differs between the two tables makes them Different, and the script
    changes it with the engine's ALTER (see the table designer); with Collation ignored, or
    when the two connections are different engines (collation names are each engine's own),
    the target keeps its collation.
  - Options > Exclude objects: name patterns separated by commas, with `*` and `?` (`tmp_*, audit_log`),
    left out of the comparison and of the script, from a connection or a DDL file alike: an
    excluded table is never read, so it never shows as Unreadable either.
  - Options > Object kinds: Tables, Views, Materialized views, Stored procedures, Functions,
    Sequences and Triggers, with Select all and Select none; they filter the list and the script
    at once.
  - Each object is Identical, Different, Only in source or Only in target; Hide identical (over
    the Objects list, beside the counts) keeps the list short. An object whose definition cannot be read on either side (a missing grant,
    a timeout, an engine that cannot script it), a table included, is marked Unreadable, with the reason on hover
    and in the detail pane: it is never checked and never written in the script, so a definition
    that could not be read never drops the target's object.
  - Selecting an object shows source and target DDL side by side, differences highlighted, and the
    statements that bring the target in line. The line diff is worked out in the background (a
    spinner shows meanwhile) and kept while the object stays selected; it stops when cancelled in
    the Task center, and a diff that fails or is cancelled says "The definitions could not be
    compared line by line: …". Only tables are said to differ in column order alone.
  - Tick the objects to include in the Migration script; Options > Migration script >
    "Drop what is only in the target" adds the drops; its note "Objects found only in the target
    are dropped when the script runs." turns to the danger colour while it is on. Apply to target, Open in editor or Save script… (a notification says "The
    migration script was saved"). These always use the target the list was compared against:
    once the Target box or schema shows another one, they are disabled and "The target changed
    since this comparison: compare again to apply, open or save its script." is shown. A file
    chosen in the save dialog after the target changed is not written, and the same message says
    why.
  - A table only in the source is created without its foreign keys; the keys are added with
    `ALTER TABLE … ADD` after every table of the script is created, so a key to another new
    table finds it (a key to the source's own schema points at the target schema). The object list and the side-by-side DDL lay out only the
    lines in view, so thousands of objects or a long routine body stay fast.
- **Notes:** tables are compared across engines (types translated); other objects are compared by
  their CREATE scripts and only between connections of the same engine. A schema name is
  ignored only where it qualifies a name (`s.t`, `"s".t`, `[s].t`), never inside another
  identifier. Save script… writes the file in the background; Cancel in the Task center stops a
  comparison between steps. The MCP `schema_compare` tool reports the unreadable objects with
  their error. A DDL file is read for
  CREATE TABLE and CREATE INDEX only; other statements are ignored and counted. A column clause
  written after an inline `REFERENCES parent (id) [ON DELETE …]` (`NOT NULL`, `DEFAULT`,
  `UNIQUE`) is still the column's, and a `CONSTRAINT name` belongs only to the constraint right
  after it.

## Compare data

- **Where:** context menu on a table > Compare data….
- **How:** choose the target connection and table; rows are matched by primary key. The target
  table is taken as typed and split on its dots (`schema.table`, quoted parts kept whole), each
  part quoted for the target engine, so names with spaces or mixed case work. The result
  counts rows to insert, update and delete; tick Insert, Update, Delete to build the sync script,
  then Apply to target or Open in editor. Both use the connection and table the rows were
  compared against: once the Target box or table shows another one they are disabled, with "The
  target changed since this comparison…". Compare is disabled while a script is being read for
  a button.
- **Notes:** the table needs a primary key (`GGS-ADM-0105` otherwise). Both tables are read ordered by the key and
  compared as a streaming sorted merge, so memory stays bounded whatever their size: the rows
  pass through a sort on temporary files with one order of its own (NULL first, then numbers by
  value, then text by its bytes), which settles the engines' differences in NULL placement and
  collation, and a key the engine cannot order by is read unordered and sorted there. A NULL key
  value is its own value (not an empty text) and is found with `IS NULL` in the UPDATE and
  DELETE statements. Numbers are compared by value in one canonical spelling, keys and other
  columns alike: `7`, `7.00`, `7e0` and an integer 7 read on another engine are the same key and
  no UPDATE, and `-0` is `0`.
  The sync script is written to a temporary file as it is produced. Apply to target takes a
  script of any size: one larger than 32 MB is copied to a temporary file the apply dialog runs
  a window at a time (shown as a read-only preview). Open in editor refuses a script larger than
  32 MB with "The sync script is … MB; scripts larger than 32 MB cannot be opened in an editor"
  (`GGS-ADM-0106`). Whatever its size, the target's safety rules judge the script as the data
  change its INSERT, UPDATE and DELETE statements are, never as a change of structure. The
  preview of a large script stops between whole statements. Closing the dialog cancels a comparison still running. The MCP `data_compare` tool
  returns the counts and the first statements of the script. Two result grids can also be
  compared from the results area (key columns, ignored columns, numeric tolerance, only
  differences).

## Deployment cart

Collects objects from several connections and deploys them together.

- **Where:** context menu on any object (except databases and schemas) > Add to deployment cart;
  the Deployment cart panel opens.
- **How:**
  - For each object choose DDL and/or Data, with an optional WHERE filter for the data. Only
    tables carry data: on a view Data is disabled ("Only tables carry data: a view's rows come
    from its query."), and the script, Copy to connection and its safety check all follow that
    one rule.
  - Script before and Script after run around the deployment.
  - Export script writes one deployment script, reading the rows a batch at a time into a
    temporary file (it can be cancelled in the Task center); **Open in editor** opens it when it
    fits the editor's 32 MB limit ("Too large for the editor: save it to a file." otherwise) and
    **Save script** copies it to a file of your choice.
  - Copy to connection deploys everything to a target. The target's safety rules apply as to
    any other write: **Block structure changes** (when an object has DDL), **Block imports**
    (when a table has Data) and **Block scripts** (when Script before or Script after is set)
    refuse it with "Not allowed on this connection"; a target whose rules confirm writes
    (Production by default) asks first ("Copy the … objects of the cart to …?"). A read-only
    target is refused (`GGS-CART-0002`), and an object whose connection is not open stops the
    action (`GGS-CART-0001`). Script before, the objects, their data and Script after are all
    written through one connection of the action's own, as in Copy data, so none of it lands in
    a transaction left open in the editor.
  - Compare compares the cart's tables with a connection's: each table is listed as
    "only in the cart", "identical" or "different", with the script that would align it. A
    table the connection has but whose definition could not be read is listed as "could not be
    read" with the error, never as only in the cart.
  - Object and connection names written into the script's comments have their line breaks
    replaced, so a quoted name can never end a comment and become SQL.
  - Save the cart to a file, Open a cart file, Empty the cart. The cart is kept between launches;
    every file is read and written in the background (the kept cart once typing pauses).

## Schema documentation

- **Where:** context menu on a schema or database > Compare, transfer and document > Generate
  HTML documentation.
- **How:** writes one self-contained HTML page listing every table with its columns, keys,
  indexes and foreign keys (linked to the tables they reference, matched on schema and name), and
  opens it in the browser. Tables are titled `schema.name`, and each has its own anchor even
  when two names differ only in characters a link cannot hold. A schema without tables is
  refused ("No tables", `GGS-ADM-0104`).
  The headers are in the interface language; the page is written in the background, to the
  `docs` folder of the data folder, where only the five newest pages of each schema are kept.
  Cancel or closing the "working" dialog stops reading the tables.

## Sample data generator

- **Where:** context menu on a table > Generate sample data….
- **How:** choose how many rows; GoGoSql proposes plausible values per column (names, e-mail
  addresses, cities, phone numbers, dates, numbers, text sized to the column) and draws foreign
  key values from the rows the referenced tables really hold: a foreign key over several columns
  takes all of them from the same parent row, and at most 5000 parent keys are read per foreign
  key. Whole numbers stay within the column's type (TINYINT up to 127, or 255 unsigned;
  SMALLINT up to 32767; NUMBER(2) up to 99, and so on). An integer primary key, TINYINT and
  SMALLINT included, counts on from the largest key the table already holds and is never NULL;
  when the type cannot hold that many more keys the generator refuses ("The key column … cannot
  hold that many more rows", `GGS-ADM-0103`). A key the database fills (identity, or a default
  such as a sequence) is left out, so the rows insert next to existing ones. A text primary key
  and a text column of a unique index or UNIQUE constraint carry a mark made of a token
  drawn for the run and the row number (an e-mail address keeps its domain), so they repeat
  neither within a run nor across runs. A column too narrow for the whole mark gets the row
  number in base 36 at a fixed width after as much of the token as fits; one that cannot hold
  that many different values is refused ("The unique column … holds … characters, enough for …
  different values only", `GGS-ADM-0109`). A key, unique index or UNIQUE constraint whose
  columns all come from foreign keys never repeats its parent rows: one fed by a single foreign
  key draws each parent row once, one spread over several (a junction table's composite key)
  draws each combination once, and several such sets (overlapping ones included) each stay
  distinct on their own (a row is drawn again while any set would repeat); when the parents run out the generator says so ("The foreign key
  … must not repeat its parent rows, and the parent tables give only … different ones",
  `GGS-ADM-0110`). A number or date column of
  a unique index or UNIQUE constraint counts on from the largest value the table holds (whole
  numbers, the integer part of a decimal, days for dates and timestamps), under the same range
  check as keys. A decimal with no integer digit (`NUMERIC(2,2)`) gets fractions below one. The
  INSERTs are previewed, then run (more than 1 MB of them as a large script, see Run SQL file).
- **Notes:** not available on read-only connections; the rows are an import for the safety
  rules, so a connection that blocks imports refuses them.
