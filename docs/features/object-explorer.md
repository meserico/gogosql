# Object explorer and database objects

The Object explorer shows the catalogue of every open connection as a tree: databases, schemas,
tables, views, routines, triggers, sequences, indexes and packages. From its context menus you
open data, write scripts, design and edit objects, and run maintenance. Every action that changes
the server shows its SQL first and asks before it runs.

Commands that belong to one engine only are not in the main menus: the context menu of a
connection or database offers them only when its engine supports them, and acts on that
connection — LISTEN / NOTIFY on PostgreSQL, Query Store and Databases in the tree… on SQL
Server.

![Object explorer with the Properties panel](../screenshots/08-explorer-properties.png)

## Browsing the tree

The tree loads each level on demand and keeps what it read until you refresh it.

- **Where:** View > Object explorer; Database > Refresh metadata; context menu > Refresh on any
  node with children.
- **How:**
  - Click a node to show it in the Properties panel; double-click a table to open its data, a
    view to select its first rows, a routine or package to open its editor.
  - Drag a node onto a SQL editor to drop its name there.
  - Drag a file from the desktop onto a table or schema to open the import wizard for it.
  - Context menu > Copy name copies the qualified name.
  - Rows are 22 px, indented 16 px per level, with no stripes or borders: hover and selection
    tint the row, and the selected row shows a 2 px cyan bar on its left while the tree has the
    keyboard. Icons are coloured by kind: databases blue, tables cyan, views violet, functions,
    procedures and triggers magenta, keys and indexes amber, folders, schemas and columns muted.
    Row counts and column types sit on the right in small monospace.
  - The connection picker and the New connection… and Query on several servers… buttons sit above
    the tree.
  - Every tree indents by the same step, whatever the row: a connection's objects are one level
    right of the connection, also when it sits in a folder.
  - The dot before a connection is filled green while it is open and an empty grey ring while
    it is not; the environment is shown by the band on the row's left and its badge, never by
    the dot.
- **Notes:** on SQL Server the Users and Roles folders beside the schemas list the database's
  users and roles with their type, and a table's foreign keys name the referenced table with
  its schema. Only the rows in view are drawn, so a schema of thousands of tables scrolls as
  smoothly as a small one; the list of rows is worked out again only when a level is read, a
  node opens or closes, or the filter or view options change.

## Databases of a SQL Server connection
A SQL Server connection opens one database (the **Database** field of the connection, `master`
when empty). The tree shows it as the first database node, in bold and open from the start,
with its schemas, Users and Roles below; further databases of the same server can be listed
after it.

- **Where:** context menu on the connection (Connections panel, the layouts that list
  connections) or on its first database node > **Databases in the tree…**; context menu on a
  listed database > **Remove from tree**. Also in the command palette for a SQL Server
  connection. **Show all databases** is also a check box in the connection editor's General
  tab.
- **How:**
  - **Databases in the tree…** opens "Databases in the tree": every database of the server that
    is online and that the login can open (`sys.databases`, `HAS_DBACCESS`), read in the
    background. The connection's own database is first, ticked and greyed ("main (the
    connection's database)"): it is always listed. The databases listed now are ticked: tick
    one to list it, untick one to hide it again. **Search databases** narrows the list; **OK**
    saves the choice, **Cancel** leaves it as it was.
  - **Show all databases** (at the top of the dialog, and in the connection editor; off for a
    new connection) lists every database the login can open under the connection, the
    connection's own first and in bold, the others by name, including those created later
    (refresh the tree to see them). While it is on, the ticks in the dialog are greyed and kept
    for when it is turned off again.
  - **Remove from tree** only hides the database: nothing changes on the server. The
    connection's own database cannot be removed, and no database while **Show all databases**
    is on.
  - The list and **Show all databases** are saved with the connection, so they come back after
    a restart; they are kept when the connection is edited, duplicated, exported and imported.
  - Everything started from a node of a listed database works on that database: New query
    opens an editor positioned on it, and data, Script as, the table designer, view, routine
    and trigger editors, Properties, ER diagram, Generate scripts, export and import, row
    counts and the cart all use it. Copy name and dropping the node on an editor write the
    name with its database (`[sales].[dbo].[orders]`).
  - The SQL editor's connection list shows the databases opened this way under their
    connection, as "Connection (database)"; a restored work session, a reopened closed tab
    and a query opened from the history go back to their database.
  - **Drop database…** on a listed database runs through the connection. The explorer's own
    connection to that database closes first (unless a command or a transaction is running on
    it, which the drop then reports as "in use") and stays closed until the drop has run or the
    dialog is closed, so nothing in the tree opens it again meanwhile. On the connection's own
    database the entry is disabled ("The connection uses this database: drop it from a
    connection to another database.").
  - Find on the server searches the listed databases too, and names the database of each hit.
- **Notes:** a listed database is read through a connection of its own to that database, opened
  the first time it is used and closed with the connection, so the database of your editors'
  session never changes behind them. Whatever else reads the database while that connection is
  still opening (the tree, row counts, the Properties panel) waits for it instead of failing. A database that no longer exists or can no longer be
  opened shows the server's own message, with its code, and Retry (which tries to
  open it again) when expanded, and the rest of the tree works as before.
  Favourites saved before the database level existed move under the connection's own database.
  Hide system objects never hides a database listed under the connection.

## Filter and find

- **Where:** the Filter objects box above the tree; the Find on the server button next to it.
- **How:** the filter narrows what is already loaded. Find on the server searches the whole
  catalogue on the server and lists the matches; click one to reveal it in the tree.
- **Notes:** on engines that cannot be searched, the filter only looks at loaded objects.

## View options, favourites and hidden objects

- **Where:** the View options button above the tree; context menu > Add to favourites / Remove
  from favourites.
- **How:**
  - Show row counts and sizes: shows them next to the tables.
  - Hide system objects.
  - Favourites only: shows just the objects you marked as favourites.
  - Hide objects matching…: asks name patterns such as `tmp_*, *_old` (separated by commas or
    semicolons), prefilled with and saved for the connection in front. `*` and `?` are wildcards and case is ignored; a pattern without wildcards
    hides every name containing it. Schema compare's exclusions use the same matcher, but there
    a pattern without wildcards must match the whole name.

## Explorer layouts

The connections and their objects can be arranged in six ways; switching keeps everything already
read or opened.

- **Where:** View > Explorer layout; also in Preferences.
- **Welcome:** a "Welcome to GoGoSql" dialog lists the six layouts, each with a drawn miniature
  of the window and a one-line explanation; "Use this layout" (or Enter, or a double click)
  applies the chosen one, "Not now" or Escape keeps the current one, which is preselected. Arrow
  keys, Home and End move the choice. It opens by itself once per profile, after the first work
  session is loaded (profiles from before it existed see it once too; the `welcomeShown` setting
  records it), and again from Help > Welcome… or View > Explorer layout > Choose with preview….
- **How:**

| Layout | What you see |
|---|---|
| Default layout | Separate Connections and Object explorer panels |
| Unified layout | One tree: your folders, the connections, then each connection's objects |
| Grouped layout | One collapsible header per connection with its tree inside |
| Selector layout | A drop-down of the active connection above its tree |
| Columns layout | Columns per level, with the selected object's details below |
| Tabs layout | One tab per open connection above its tree |

The layouts that list connections show the connection folders nested (unified and grouped as
a tree, the columns layout's first column and the selector's drop-down indented). **New
folder** on the unified and grouped toolbars asks the name of a top-level folder. Folders are
created, renamed, moved and deleted from their context menu and by drag and drop, as described
in [Connections](connections.md#folders-and-colours).

The Columns layout draws only the rows in view of each column, so a schema of thousands of
objects scrolls as freely as the default tree. A level that could not be read shows the error
with Retry, as the tree does, the connection's first level included. A connection opened from a layout shows "Connecting…" until it
is open; a failed connect or a cancelled password prompt clears it. Refresh drops row counts
still being read and stops their query, so old counts never come back into the refreshed tree. Its Details pane shows Name, Type (the localized
kind of object), Schema and Qualified name.

## Properties panel

Shows the selected object in tabs.

- **Where:** click a node, or context menu > Properties; View > Properties.
- **How:**
  - **General:** columns (type, nullable, default, key), indexes and foreign keys.
  - **Statistics:** row count, size and engine statistics of a table or view.
  - **Dependencies:** what the object depends on and what depends on it.
  - **DDL:** the CREATE script with a commented DROP above it; Open in editor copies it to a
    SQL editor. Every line of the DROP is commented out (as is every line of the ALTER template
    of Script as), also after a line break inside an object's name, so none of it runs.
  - **References:** a graph of the foreign keys going out of and coming into the table.
- **Notes:** objects other than tables and views show General and DDL only.

## Opening data and querying from the tree

- **Where:** context menu on a table or view.
- **How:**
  - New query opens an editor on the connection.
  - Select first rows runs a SELECT of the first rows.
  - Edit data (tables) opens the data editor, with a WHERE filter, an ORDER BY box and paging.
  - Build a query… opens the query builder with the object already in it.
  - Export data… and Import data… open the wizards on that object.

## Script as

![Explorer context menu](../screenshots/09-explorer-menu.png)

- **Where:** context menu > Script as CREATE / Script as DROP on any scriptable object; on tables
  also context menu > Script as.
- **How:** Script as on a table offers INSERT, UPDATE, DELETE, SELECT with columns,
  MERGE / upsert, CREATE with commented DROP, ALTER (open designer) and Open in table designer.
  The script opens in a new SQL editor; nothing runs.
- **Notes:** MERGE / upsert is not available on generic ODBC connections.

## Table designer

Creates a table or changes an existing one, and applies the change directly.

![Table designer](../screenshots/13-table-designer.png)

- **Where:** context menu on a table > Design table; context menu on a schema or database >
  New table….
- **How:**
  - **Header:** the table's name as "schema.table". Click it to edit the name in place, or
    use **Rename…** (with **Schema** for a table not created yet, and **New name**). On the
    right, **Script** puts the script in a SQL editor ("Open in editor"), and
    **Apply (n changes)…** runs it after a preview (asking first on a production connection).
    With nothing changed it reads **Apply…** and is disabled with the reason ("The design
    changes nothing yet, so there is no script to open.").
  - **Tabs:** **Columns**, **Keys & indexes**, **Foreign keys**, **CHECK / UNIQUE
    constraints**, **Comment and options**. Each list tab shows a list on the left and the
    selected item's form on the right, with a resizable split; on a narrow window the form
    goes under the list. Up and Down move through a list (Tab moves into the form), Delete
    removes the selected item, Alt+Up and Alt+Down move a column, as dragging its row does.
  - **Columns:** a read-only list with a key icon, Name, Type (`nvarchar(60)`), Nullable
    (Yes / No) and Default; **Add column** below it. The form has the column's name and
    groups: **Type** (a type box, with **Length**, **Precision** and **Scale** shown only for
    the types that take them), **Values** (**Primary key**, **Allow NULL**, **Default**,
    **Computed**, and **Stored (persisted)** where the engine lets a computed column be
    stored or not), **Identity** (**Auto-increment**, with **First value** and **Step** where
    the engine takes them; hidden on an engine that numbers no column) and **Other**
    (**Comment**, and **Collation** where a column can have a collation of its own), then Move
  up, Move down and **Remove this column**. **Collation** is an editable list of the engine's
  collations, read once per connection in the background (SQL Server `sys.fn_helpcollations()`,
  PostgreSQL `pg_collation` for the database's encoding, MySQL and MariaDB
  `information_schema.collations`, SQLite `pragma_collation_list`, DuckDB `pragma_collations()`,
  Oracle 12.2+ the linguistic sorts with their `_CI` and `_AI` forms); typing narrows the list
  (at most 200 shown). It shows only a collation that is the column's own, one that differs
  from the default: on SQL Server the database's collation, on PostgreSQL the type's, on MySQL
  and MariaDB the table's, on Oracle the table's default collation, on SQLite and DuckDB
  anything but `BINARY` written in the table's statement. Empty means the default. It is
  written as `COLLATE` in CREATE TABLE and ADD COLUMN (quoted as an identifier on PostgreSQL);
  a change is written as `ALTER COLUMN … type COLLATE … NULL|NOT NULL` on SQL Server (emptied:
  `COLLATE DATABASE_DEFAULT`), `ALTER COLUMN … TYPE … COLLATE …` on PostgreSQL (emptied:
  `COLLATE "default"`), `MODIFY COLUMN` restating the column on MySQL and MariaDB,
  `MODIFY (column type COLLATE …)` on Oracle (emptied: `COLLATE USING_NLS_COMP`), and a
  rebuild of the table on SQLite and DuckDB. On Oracle a column takes a collation only from 12.2
  with `MAX_STRING_SIZE = EXTENDED`, read from `v$parameter` when the session opens (or, when
  that view cannot be read, by asking for a `VARCHAR2(4001)`); otherwise the field is disabled
  with "This server does not accept a collation on a column: it needs Oracle 12.2 or later with
  MAX_STRING_SIZE = EXTENDED." and the script reports the same instead of writing `COLLATE`. ODBC connections have no Collation field: the
  driver's catalogue reports none.
  - **Keys & indexes:** the primary key first ("Primary key (id)"), then each index
    ("ix_orders_1 · UNIQUE (customer, note DESC)"). The primary key's form lists its columns
    in key order, moved, removed and added there (the order decides how rows are sorted and
    searched). An index's form has **Index name**, **Kind** (Index, Unique index; FULLTEXT and
    SPATIAL kept as read), its **Columns** in order with ASC/DESC, and the **Included columns
    (INCLUDE)** kept as read (SQL Server, PostgreSQL). With no index the list says "No index
    other than the primary key." beside **Add index**.
  - **Foreign keys:** each row reads as a sentence, for example "fk_line: order_id →
    orders(id) · on delete: refuse". The form has **Constraint name**, **Referenced table**
    (schema and table), the column pairs (a column of this table → a referenced column, whose
    choices are the referenced table's columns, read in the background once its name is
    typed: "Reading the referenced table's columns…"), **On delete**, **On update**, and
    **Check** and **Match** only on the engines that have them.
  - **CHECK / UNIQUE constraints:** **Add CHECK** and **Add UNIQUE** below the list ("No
    CHECK or UNIQUE constraints." when empty); the form has **Kind**, **Name** and
    **Expression / columns**. A new one is named `ck_<table>_<n>` or `uq_<table>_<n>` with the
    first number no other constraint of the table holds, so adding one after a removal never
    repeats a name.
  - **Comment and options:** **Table comment**, **Storage** (only where the engine has it) and
    the engine's options (storage engine and collation on MySQL, tablespace on PostgreSQL and
    Oracle).
  - **Change marks:** on an existing table, an added item carries a "new" badge, a modified one
    an accent bar on its left, and a removed one is struck through with **Undo** until the
    changes are applied ("Removed: it is dropped when the changes are applied."); an item
    added and removed before Apply simply goes. A screen reader hears the mark with the row
    ("name varchar(20), modified").
  - **Changes (n):** a collapsible panel at the bottom with the generated script, highlighted
    like the editor, and what the engine cannot express. It is hidden while the design changes
    nothing.
  - The key, the indexes and the foreign keys refer to each column by its row, not its name:
    renaming a column (even the first of a composite primary key) keeps the key order, the
    index and foreign key columns, and the script writes only the rename. Once the script has
    run, the designer reads the table back under the name the design gives it, so a renamed
    table stays open under its new name and a new table becomes an existing one: the next
    Apply alters it instead of creating it again. When the script stops on an error after
    statements that stayed applied (DDL is not transactional on MySQL, MariaDB and Oracle,
    or any script not run as one unit), the designer reads the table again (under its new
    name, or the old one if the rename did not run) and keeps your design, now compared with
    what the server has: "The script stopped partway. The table was read again: the script now
    holds only the changes still to apply." The next Apply runs only what is left. While the
    Apply dialog is open the design can still be edited, but Apply is disabled ("The Apply
    dialog for this script is already open."), so one script is never queued twice; edits made
    meanwhile are kept once the script ran, compared with the table read back, and stay in the
    script for the next Apply. When the table cannot be read again, the design stays as it was
    with "The table could not be read again: the script may repeat what already ran." Names used
    twice are found with the engine's identifier rule, so two quoted names differing only in
    case are two names where the engine keeps case. A table read that is replaced by another (a
    reload after Apply) is cancelled. A new table that was only opened (with the `id` column it
    proposes) closes without asking; once anything is edited, closing asks first.
  - Every field of the column form is named for screen readers after its caption and the
    column (for example "Allow NULL, column id"), and every part of an index or pair of a
    foreign key after its place and its index or key ("Column, part 2 of ix_orders_1",
    "Order, part 2 of ix_orders_1"). Two designers open side by side keep their own
    drop-downs, splits and scroll positions.
- **Notes:** the designer explains what an engine cannot express. Column comments are read
  back from the catalogue and written on every engine that keeps them: `COMMENT ON COLUMN` on
  PostgreSQL, Oracle and DuckDB, the `COMMENT` clause of the column on MySQL, and the
  `MS_Description` extended property on SQL Server (added, updated or dropped through
  `sp_addextendedproperty`, `sp_updateextendedproperty` and `sp_dropextendedproperty`). A
  new column's comment is written with the column, and a comment changed in the same save as the
  column's type, nullability or default is written too. Clearing a comment removes it (`IS NULL` on
  PostgreSQL and DuckDB, `IS ''` on Oracle, the column restated without `COMMENT` on MySQL).
  SQLite has no column comments: a comment typed there is reported as a limitation. On SQL
  Server a default is a named constraint: changing or removing a default, changing the type of
  a column that has one, or dropping such a column first drops its constraint under the name
  `sys.default_constraints` reports when the script runs, and a new default is added back as
  `DF_<table>_<column>`. On MySQL an existing AUTO_INCREMENT column is
  read as auto-increment, and ticking or unticking it restates the column with `MODIFY
  COLUMN`; on the other engines a change of auto-increment on an existing column is reported
  as a limitation. On SQLite, whose ALTER TABLE
  only adds, drops and renames columns, any other change (a column's type, nullability, default
  or auto-increment, a foreign key, a CHECK or UNIQUE constraint) rebuilds the table in one
  transaction: a new table is created, the rows are copied across, the old table is dropped and
  the new one renamed, with foreign keys switched off around it and checked before commit. The views, triggers and indexes come back from the statements SQLite kept for them (a trigger is found whatever letter case its ON clause gave the table name); one ending in a line comment gets its `;` on a line of its own, so the next statement of the rebuild is not swallowed by the comment. The indexes the design leaves unchanged are created again from the statement the engine kept for them, so partial (`WHERE`), expression and collated indexes come back exactly (also on DuckDB, whose rebuild keeps expression indexes and generated columns: their expressions are read from the statement DuckDB kept for the table, and the rebuilt table, and any table rebuilt with it, computes them again); an index changed in the designer is written from its design, and when that design cannot carry its WHERE clause, expressions or collations the designer says so before Apply. A foreign key declared as `REFERENCES parent` with no column list is read as pointing at the parent's primary key. Generated columns (stored and virtual) are read with their expression and shown in the tree and the details with `GENERATED STORED` or `GENERATED VIRTUAL`; a rebuild writes them back with each column's `COLLATE`, read from the statement SQLite kept for the table. The Options tab has **Without row id (WITHOUT ROWID)** and **Strict types (STRICT)**, read from that statement; changing either rebuilds the table. Each foreign key has **Check** (At once, Deferrable, initially immediate, Deferred to commit) and **Match** (Simple, Full, Partial): SQLite takes both with all three kinds, PostgreSQL both (read from `pg_constraint`) with Match limited to Simple and Full, since PostgreSQL refuses Partial, Oracle the deferral only; elsewhere they are not offered (and the Options tab has no storage section), and a kind the engine refuses is reported before Apply as "This engine does not accept this MATCH kind on foreign keys." A new NOT NULL column with no default cannot be filled for the rows already there, so the designer reports it ("Column '…' rejects nulls but has no default…") and writes no script until a default is given (or the column allows nulls); a SQLite `INTEGER PRIMARY KEY` column, filled by the engine, is exempt. The rows are copied with `INSERT OR ROLLBACK`, so a row the new table refuses (NOT NULL, CHECK, UNIQUE, a STRICT type) rolls the whole transaction back at once instead of leaving it open. Apply runs a rebuild script (from the table designer or the ER diagram, on SQLite and DuckDB) as one unit: it stops at the first error of any statement (a new UNIQUE index meeting a duplicate, say), rolls the transaction back and puts the foreign-key switch back, so a failed rebuild never leaves a transaction open. With a transaction of your own still open on the connection, Apply refuses the rebuild before running anything ("This script runs in a transaction of its own and is undone whole if it fails: commit or roll back the open transaction first", `GGS-SES-0010`), so your pending work is never committed or rolled back by it. If a row of the table, or a row pointing at it, then breaks a foreign key, the whole transaction is rolled back and the error (`GGS-SQLITE-0001`) gives the count and lists the first rows. A script that stops before its end (this one, or any script run from an editor) never leaves foreign keys off: the connection puts back the setting it had when the script started, at once or as soon as a transaction the failure left open is committed or rolled back. On Oracle an index another user owns on the table keeps its owner: it is dropped and created again in that user's schema. Every index keeps what makes it what it is: on MySQL and MariaDB a FULLTEXT index (with its `WITH PARSER`) or a SPATIAL index shows its kind beside the name instead of Unique, a prefix part shows its length after the column (`(10)`), and an expression part (MySQL 8 functional indexes, ODBC drivers that report the expression) shows its expression in place of the column choice; all of them are written back as read by Apply, schema compare and copy. An index with a part the ODBC driver does not describe, or with a filter condition, is shown read-only with the reason ("The index \"…\" has a part the driver does not describe, so it is kept as it is and cannot be changed here.", or the same for a filter condition) and is never dropped or rebuilt by a change of design; it can still be removed. On PostgreSQL an expression part is read as the engine writes it and the columns stored beside the key as `INCLUDE`; an index using another access method than B-tree (GIN, GiST, BRIN, hash…), a `WHERE` condition, a NULLS ordering other than the default, or a non-default operator class or collation is shown read-only ("The index \"…\" uses an access method, a WHERE condition, a NULLS ordering, an operator class or a collation the designer does not write, so it is kept as it is and cannot be changed here.") and never rebuilt narrower. On ODBC connections the existing CHECK constraints cannot be read, and the
  constraints tab says so (see [ODBC connections](connections.md#odbc-connections)). A dark-theme
  view is in
  [24-table-designer-dark](../screenshots/24-table-designer-dark.png).

## View editor

![View editor](../screenshots/16-view-editor.png)

- **Where:** context menu on a view > Edit view…; context menu on a schema > New view….
- **How:** you edit the query the view stands for; the CREATE VIEW around it is written for you.
  Save view (Ctrl+S) applies it; saving under another name renames the view. Whether a name
  differing only in case is another name follows the engine's own rule (PostgreSQL folds
  unquoted names to lower case, Oracle to upper case, MySQL compares them as written, the
  others ignore case); the same rule decides the script and which object the tab follows
  afterwards, for views, routines and triggers alike. A view whose name holds a dot stays
  saveable; only a changed name is checked. The statement is read with the engine's own comment
  and quoting rules: comments written above it (SQL Server keeps them in the stored text, MySQL
  `#` lines included) and the view options between the name and AS (SQL Server's
  `WITH SCHEMABINDING`, `ENCRYPTION`, `VIEW_METADATA`, PostgreSQL's `WITH (…)`) are kept and
  written back on save. Format lays out
  the query. New view… asks whether to write the statement by hand or with the query builder.
- **Notes:** on a connection tagged production, saving asks for confirmation, and what runs is
  the text and name confirmed, whatever is typed while the question is open. A disabled Save
  says why when hovered ("Nothing changed since the last save.", "The text is empty.", "A save
  is running.", or what is wrong with the name), in the view, routine and trigger editors
  alike. A definition the editor cannot split into its CREATE VIEW and query is shown whole and saved exactly as
  written; its name field is then disabled ("The statement could not be split into name and
  query, so the name is edited in the statement text…"), so a save never drops the view it just
  wrote. SQLite has no CREATE OR
  REPLACE VIEW, so the view is dropped and created again; the new definition is first tried as
  a temporary view, so one with an error stops the save before the old view is dropped.

![New view](../screenshots/20-new-view.png)

## Routine editor

- **Where:** context menu on a procedure or function > Open routine; double-click; context menu
  on a schema > New routine… (a function or a procedure).
- **How:** edit the definition and Save (Ctrl+S) to write it to the database. The Parameters
  form builds a call from the values you type: Open the call in an editor, or Run it there.
  A function returning a value is called with `SELECT f(…)`; on SQL Server a table-valued
  function is read with `SELECT * FROM f(…)`.
- **Notes:** saving on a production connection asks first; a read-only connection refuses. A
  body whose own opening `CREATE … PROCEDURE|FUNCTION name` names another routine is a rename
  (created under the new name, the old one dropped after). Only the statement's opening counts,
  read with the engine's comment rules: a header inside a comment (`--`, `/* */`, MySQL `#`), a
  string, or further down the body is never taken for the name, and a body that does not open
  with a header is saved in place, so nothing is dropped unless the rename is certain.
  After a save the parameters are read again, and Save waits for that read ("The definition is
  being read again after the last save."), so a second save never writes from a stale name or
  parameter list; if that read fails, the form keeps the previous parameters and an error
  notification says the definition could not be read, and if the routine is not found again a
  warning says "… was saved, but it could not be read again: the form shows the earlier
  signature."

## Routine debugger

Steps through a stored routine line by line.

- **Where:** context menu on a procedure or function > Debug….
- **How:** enter the input parameters, then Start debugging. Set breakpoints in the gutter, use
  Continue, Step over, Step into, Stop and Restart. The Call stack, Variables (double-click a value
  to change it) and Result are shown beside the source. Breakpoints are remembered per routine;
  the file is read in the background and Start debugging waits until it is. Arguments are
  marked "argument" in Variables. Long sources stay smooth: only the lines in view are drawn,
  and the source is split into lines again only when the debugger's state changes, so a routine
  recompiled with a change of the same length is shown as it is now.
  If the routine's definition cannot be read, the debugger says so instead of waiting.
  When its connection is closed the debugger stops and says "The connection of this debugger
  is closed. Reconnect to read the routine again."; **Reconnect** connects it again, and the
  routine is read again as soon as a session of that connection is open, keeping the values
  typed in.
- **Keys** (while the debugger tab is in front; the toolbar tooltips show the keys in force):
  Step into F11, Step over F10, Continue F5, Stop Shift+F5. Step into and Step over can be
  rebound in Preferences > Keyboard; Continue and Stop follow the keys of Execute and Cancel
  Execution. Keys do nothing while a variable value is being edited.
- **Engines:**
  - PostgreSQL: PL/pgSQL through the pldebugger extension (`pldbgapi`, `plugin_debugger` in
    `shared_preload_libraries`). A login that cannot read `shared_preload_libraries` is told to
    get `pg_read_all_settings`.
  - Oracle: needs `DEBUG CONNECT SESSION`, the JDWP network ACL and the routine compiled for
    debugging; packaged routines are reached by stepping into them. The database session
    connects back to GoGoSql: GoGoSql listens on one TCP port (any free one, or
    `GOGOSQL_DEBUG_CALLBACK_PORT`) for up to two minutes, at the address the server calls
    (`GOGOSQL_DEBUG_CALLBACK_HOST`, by default the client address the server sees). The
    listener binds only one local address: `GOGOSQL_DEBUG_BIND_ADDRESS` when set (`0.0.0.0`
    for every interface), otherwise the callback address when it belongs to this computer, or
    the interface that leads to the database server. Only a connection from the database host
    (its resolved addresses; for a server on this computer, such as a local container, any
    address of this computer) is accepted; others are closed and the wait goes on.
    `GOGOSQL_DEBUG_PEER_ADDRESS` (comma-separated) replaces the allowed addresses, and with a
    TNS alias, whose host is unknown, any peer is accepted. When the ACL is missing, the
    suggested fix grants `jdwp` to that callback address only, the same address the readiness
    check probes, so applying the fix clears the check. Commands to the attached session
    wait at most 30 seconds for an answer (the wait for the next stop has no limit), so closing
    the debugger never hangs on a vanished server; Stop is honoured even while the session is
    attaching.
  - MySQL / MariaDB and SQL Server: an emulated debugger that runs the body statement by statement
    on one session; calls to other routines run whole, and unsupported constructs are reported
    with their line. On MySQL a local variable named like a column stays a column where MySQL
    reads one (an `UPDATE … SET` target, an INSERT column list, an alias after `AS`). The statements really run: their changes are real, and Stop leaves them
    half done. Stop ends a run that is continuing toward a breakpoint at the next statement,
    also in a loop that never reaches one. A cursor is read whole when it is opened; one returning more than 100,000 rows
    stops the run with an error rather than ending its loop early. On SQL Server each statement
    runs as a batch of its own, and `@@ROWCOUNT`, `ROWCOUNT_BIG()`, `@@ERROR` and
    `SCOPE_IDENTITY()` are read right after every statement of the routine and carried to the
    next ones, so they answer as in the routine (a FETCH sets `@@ROWCOUNT` to 1, or 0 past the
    end; text in strings and comments is left as written). The result keeps at most 10,000 rows over at
    most 100 result sets, and 10,000 server messages, for the whole run; what is left out is
    counted ("{0} more result rows of the run were not kept."). A routine the debugger cannot run
    names the line of the first unsupported construct, with the routine's text on that line.
    A schema or database whose name holds a dot is found as well.
- **Notes:** when something is missing, the debugger shows the exact statements to run. Errors
  are shown with their code (`GGS-DBG-…`).

## Oracle packages

- **Where:** context menu on a package routine > Open package; context menu on a schema >
  Schema and database > New package.
- **How:** Specification and Body are edited side by side. Load reads a package by name, Compile
  sends both to the apply dialog every administration change uses: it shows them, asks on a
  Production connection, refuses on a read-only one and runs the specification first; when it
  fails the body is not run. Once the run ends, the editor lists "Compiled without errors." or,
  under "Compilation errors (type, line:column, text):", the engine's errors; a run that failed
  says "The compile run failed: see the apply dialog's log.", and closing the apply dialog
  without running gives Compile back at once. Sync body adds a
  stub for every procedure and function the specification declares and the body lacks (quoted
  names included; headings inside comments and strings are ignored).
- **Engines:** Oracle.

## Sequences and triggers

- **Where:** context menu on a schema or database > Schema and database > New sequence…;
  context menu on a table > New trigger; context menu on a sequence > Edit sequence; context
  menu on a trigger > Edit trigger (a double-click opens them too).
- **How:**
  - New sequence… asks for name, start, increment, minimum, maximum, cache and cycle, with a SQL
    preview. New trigger opens a trigger template for the table in a SQL editor.
  - Edit sequence reads the sequence's settings and shows its Last value; change Increment,
    Minimum, Maximum, Cache, Cycle, or type a value in Restart with. The Statement below the form
    is the ALTER SEQUENCE with only what changed; Preview SQL runs it after confirmation. A box
    holding something that is not a number says "A number box holds something that is not a
    number." instead of a statement, and an Increment of 0 says "The increment cannot be 0.".
  - Edit trigger opens the trigger's definition in its own tab. Save (Ctrl+S) shows the
    statements first and runs them after confirmation; a line under the toolbar says how this
    engine replaces the trigger: CREATE OR REPLACE TRIGGER on Oracle (a definition that does not
    compile is refused and the old trigger put back), CREATE OR ALTER TRIGGER on
    SQL Server (renaming it in the text creates the new one and drops the old), DROP and CREATE
    in one transaction on PostgreSQL and SQLite (a definition that fails leaves the old trigger
    in place), DROP and CREATE on MySQL and MariaDB, which commit each DDL statement on their
    own. Where the trigger's DROP could not be read, Save is disabled with "This text cannot be
    written back as the trigger (the trigger's current definition is needed to replace it)."
- **Engines:** new sequences on PostgreSQL, SQL Server, Oracle and DuckDB; Edit sequence on
  PostgreSQL, SQL Server, Oracle and MariaDB (DuckDB has no ALTER SEQUENCE: the entry is
  disabled with the reason). Trigger templates and Edit trigger on PostgreSQL, MySQL, SQL Server,
  Oracle and SQLite. On SQL Server and Oracle each schema has a Triggers folder listing its
  triggers (renaming one in the text also works on Oracle: the new one is created, the old
  dropped). After a save that renamed the trigger, the tab, its reload and the next save follow
  the new name.
- **Notes:** a production connection asks for an explicit acknowledgement before running; a
  read-only one cannot run the statements.

## Rename, empty and drop

- **Where:** context menu on a table, view, sequence, routine, trigger or index > Rename…,
  Empty (TRUNCATE)… (tables), Drop…; on a view also Delete view…, on a routine Delete routine….
- **How:** each opens the statement in a dialog where you can read and edit it before running.
  Drop lets you type `CASCADE` to drop dependent objects too (PostgreSQL, DuckDB, Oracle).
- **Notes:** destructive actions are labelled "Run — cannot be undone"; where the connection's
  safety rules confirm writes (Production by default) you must tick "I understand this changes …
  (…)"; a rule that blocks structure or data changes disables the run with the reason; a
  read-only connection cannot run them. Renaming is not available for every object on every engine (the entry says so on hover). On Oracle a view or sequence is renamed with `RENAME`, which works only on
  the connected user's own objects: one in another schema fails with that reason, never renaming
  an object of the same name in your own schema.

## Constraints and table options

- **Where:** context menu on a table > Constraints and options.
- **How:** Add CHECK constraint…, Add UNIQUE constraint…, Table comment…, Table options… (type
  `engine; collation`, or a tablespace).
- **Engines:** on SQLite, Add CHECK constraint… opens the table designer, whose Apply rebuilds
  the table with the constraint, and Add UNIQUE constraint… creates a unique index (as on
  DuckDB); DuckDB cannot add a CHECK constraint to an existing table (the entry says so). The
  engine and collation of Table options must be plain names (letters, digits, `_`). Table comments on PostgreSQL, MySQL,
  SQL Server, Oracle and DuckDB; table options on MySQL, PostgreSQL and Oracle.

## Create and drop schemas and databases

- **Where:** context menu on a schema or database > Schema and database.
- **How:** Create schema…, Drop schema…, Rename… (schema), Create database…, Drop database….
- **Engines:** schemas on PostgreSQL, SQL Server, DuckDB and MySQL (where a schema is a
  database); on Oracle a schema is a user, created from Users and roles…. Databases on PostgreSQL,
  MySQL and SQL Server. Unsupported entries are disabled with the reason on hover.

## Maintenance

- **Where:** context menu on a table, or on a multi-selection of tables > Maintenance.
- **How:** the statements are previewed, then run; with several tables you can continue after
  errors and get a report. An operation none of the selected objects supports is disabled.
  Drop on a multi-selection is disabled when no selected object can be dropped; otherwise the
  title names only the objects that will be dropped, and the message lists the others as
  "Skipped, this engine cannot drop them here: …".

| Engine | Operations |
|---|---|
| PostgreSQL | Analyze, Vacuum, Vacuum full, Reindex |
| MySQL | Analyze, Optimize, Check, Repair, Checksum |
| SQL Server | Update statistics, Rebuild indexes, Reorganize indexes, Check |
| Oracle | Analyze, Check, Rebuild indexes |
| SQLite | Analyze, Vacuum, Reindex, Check |
| DuckDB | Analyze, Vacuum |

## Materialized views

- **Where:** context menu on a materialized view > Refresh materialized view.
- **Engines:** PostgreSQL, Oracle.

## Statistics and dependencies

- **Where:** context menu on a table or view > Statistics, Dependencies and dependents.
- **How:** opens the engine's statistics or dependency query in a SQL editor and runs it.
- **Engines:** statistics on all engines except SQLite and generic ODBC; dependencies on all except
  generic ODBC.

## Multi-selection and bulk actions

- **Where:** Ctrl-click (Cmd-click on macOS) nodes, then right-click one of them.
- **How:** the menu shows how many objects are selected and offers Script CREATE of the
  selection, Export data…, Transfer data to…, ER diagram, Maintenance, Engine; collation (MySQL),
  Move to schema… (PostgreSQL, DuckDB, SQL Server, MySQL), Empty (TRUNCATE)… and Drop….
- **Notes:** each action runs over every selected object and reports failures one by one.
  Export data… exports every table, view and materialized view in the selection and is enabled
  as soon as there is one; otherwise it is disabled with "Pick at least one table or view.".

## Generate scripts

![Generate scripts](../screenshots/18-generate-scripts.png)

- **Where:** Database > Generate scripts…; context menu on a schema or database > Generate
  Scripts….
- **How:** the export wizard opens on Structure (DDL): pick the tables, views and routines, choose
  whether to include indexes, foreign keys and a DROP before each CREATE, and write one script or
  one file per object.

## Grant permissions and deployment cart

- **Where:** context menu on a table, view, routine or sequence > Grant permissions…; context menu
  on any object > Add to deployment cart.
- **How:** see [Administration](administration.md) for permissions and
  [Import, export and compare](import-export-and-compare.md) for the cart.
- **Busy connection:** while a statement holds the connection, reading the catalogue (expanding a
  node, the search, completion, properties) waits at most 30 seconds, then reports the connection
  as busy (`GGS-SES-0001`) instead of waiting for the statement to end.
