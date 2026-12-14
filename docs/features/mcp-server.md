# MCP server for AI agents

GoGoSql can lend its tools to an AI agent through the Model Context Protocol: the agent lists
connections, browses objects, runs queries, compares schemas and more, always within the powers
you grant. The server is **off by default**, and every power that writes is off until you turn
it on.

## Turning it on

Open **Preferences ▸ MCP server** and pick a mode other than **Disabled**. The mode decides what
an agent may do (see [Modes and powers](#modes-and-powers)); then connect the agent in one of two
ways:

| | stdio | HTTP |
|---|---|---|
| GoGoSql window needed | no | yes |
| Connections | the saved ones, opened on demand | the ones open in the app |
| Writes | the mode plus `--allow-writes` | the mode plus your approval for each statement |
| Authentication | none needed: the agent starts the process | an access token |

stdio suits coding agents that work on their own; HTTP suits working side by side with an agent
while you watch the app.

### stdio: the agent starts GoGoSql

```
gogosql --mcp-stdio [--connection NAME]... [--allow-writes] [--max-rows N]
```

The agent starts GoGoSql as a child process and talks to it over standard input and output. No
window and no port open. The tools use the **saved connections** of the work session the window
had in front last (passwords come from the system keychain); each opens on first use and closes
when the agent ends the process.

- **`--connection NAME`** (also `-c NAME` or `--connection=NAME`; repeatable) narrows the connections the preferences allow. It never
  widens them: a connection must be allowed by both. Both lists are matched against the saved
  connections, so a name on one side and an id on the other still meet.
- **`--allow-writes`** keeps the powers that write. Without it they are dropped from the mode:
  nobody is there to approve a statement, so starting with the flag is the approval.
- **`--max-rows N`** lowers the row cap of the preferences; a larger number keeps the cap of
  the preferences.
- With the mode set to **Disabled** the process exits with an error.
- `GOGOSQL_DATA_DIR` picks another profile folder, as for the app. Logs go to standard error
  and the log file; standard output carries only protocol messages.

Claude Code:

```
claude mcp add gogosql -- /path/to/gogosql --mcp-stdio --connection "Sales (dev)"
```

or, shared with a project, in `.mcp.json`:

```json
{
  "mcpServers": {
    "gogosql": {
      "command": "/path/to/gogosql",
      "args": ["--mcp-stdio", "--connection", "Sales (dev)"]
    }
  }
}
```

Claude Desktop, in `claude_desktop_config.json` (Settings ▸ Developer ▸ Edit config):

```json
{
  "mcpServers": {
    "gogosql": {
      "command": "C:\\Program Files\\GoGoSql\\gogosql.exe",
      "args": ["--mcp-stdio"]
    }
  }
}
```

Any other agent that starts a stdio MCP server works the same way. On Windows the release build
is a windowed program, and it still uses the pipes of the agent that starts it.

### HTTP: the agent talks to the running app

With a mode chosen, the app listens on `http://127.0.0.1:7431/mcp` (the port can be changed).
Every request must carry the access token as `Authorization: Bearer <token>`: **Copy access
token** in the preferences copies the token the running server holds (the button is disabled
while the server is off); it is kept in the system keychain. The keychain is read once, in the
background, when the server is turned on. A token that is missing is created and stored; a
keychain that cannot be read leaves the stored token as it is, keeps the server off with
"The MCP access token could not be read from the system keychain…" (`GGS-MCP-0003`) and tries
again every 10 seconds. A port retry reuses the token in hand without reading the keychain.
**New token** writes a fresh token to the keychain in the background; only once it is stored does
the running server switch to it ("Access token replaced. Give the new one to your clients."). If
the keychain refuses it, the server keeps the old token, which is still the stored one, and
"The new MCP access token could not be saved in the system keychain. The server keeps the old
token." (`GGS-MCP-0003`) is shown. Requests from web pages
of other sites are refused. **Accept connections from other computers** listens on every network
interface; leave it off unless you need it. Switching it waits for the old listener to close
before opening the new one, and a port still held elsewhere is tried again every second.
At most 32 requests are handled at once (more are answered "503"); the request line and headers
must fit in 16 KiB and a request must arrive within 30 seconds.

```
claude mcp add --transport http gogosql http://127.0.0.1:7431/mcp \
  --header "Authorization: Bearer <token>"
```

Here the tools use the connections **open in the app**, and every statement that writes waits
for you to click **Run it** in an approval window; it is refused after five minutes, and the
window closes by itself as soon as the call stops (its time limit passed or the client
disconnected). Only one
approval window is shown at a time, the oldest request first; when several wait it says
"Request 1 of N", and the next appears once this one is answered.

### Files

Every tool that reads or writes a file (`import_csv`, its preview included, `export_query`,
`backup`, `restore`) follows one rule, for reading as for writing, with `--allow-writes` too: the
path must be absolute, without `..`, and end in an extension the tool expects (`import_csv`:
`.csv`, `.tsv`, `.txt`; `export_query`: `.csv`, `.json`, `.txt`; `backup` and `restore`: the
engine's backup extension, `.sql`, `.bak` on SQL Server, `.db` on SQLite, none for a DuckDB
export folder). A file on this machine is then resolved where it really is (the file for a read,
which must exist; the folder for a write), so another spelling of the same place
(`/proc/self/root/…`, another letter case on Windows and macOS, a linked folder) is judged by
its target, and refused when:

- it is a hidden file, or inside a hidden folder of the home folder (`~/.ssh`, `~/.config`);
  the system's temporary folder is not held to the folder rule even where the home holds it
  (Windows), so a hidden file is still refused there but a `.tmp…` folder is not;
- it is inside the app's own data folder (`GOGOSQL_DATA_DIR` when set), the platform's
  configuration, data and cache folders (`%APPDATA%` and `%LOCALAPPDATA%` on Windows) or the
  system configuration (`/etc`, `%ProgramData%`, `%SystemRoot%`);
- the file itself is a symbolic link, the path is a device or verbatim path (`\\?\…`,
  `\\.\…`), or it cannot be resolved.

The user approves the access first: the window starts with "Read <path>" or "Write <path>" (the
resolved path, and whether an existing file is replaced). Once approved, the path is checked
again just before the tool touches it; if it became a link or now resolves elsewhere, the call
is refused ("the file changed after it was approved"). The activity log records the path.

### Time limits

Every call has a time limit, and stops with "Stopped after N seconds." when it passes: five
minutes for most tools, 30 minutes for `transfer_table`, `import_csv`, `export_query` and
`data_compare`, one hour for `backup` and `restore`. The limit also stops a statement waiting on
a lock in the session the editor shares (the copy's writes included). Catalogue walks
(`browse`, `list_objects`, `describe_table`, `object_ddl`, `schema_compare`, `er_diagram` and the
table lookups of the other tools) stop between catalogue reads. Turning the MCP server off
stops every call still running, and so does an HTTP client that closes its connection
("Stopped: the MCP server was stopped or the client went away."). A stdio server keeps working
after its input is closed (a client may send its requests and close the pipe at once); each
call still ends at its limit.

## Modes and powers

| Mode | What the agent may do |
|---|---|
| **Disabled** | nothing: neither transport starts |
| **Read-only** | read data and read metadata and DDL |
| **Read-write** | the above, plus INSERT, UPDATE, DELETE, MERGE/UPSERT, TRUNCATE, CREATE, ALTER, DROP, executing functions, transaction control, row locking |
| **Administrator** | every power, the engine-specific ones included |
| **Custom** | each power on or off; it starts from the mode in force when you pick it |

The general powers are: read data, read metadata and DDL, INSERT, UPDATE, DELETE, MERGE/UPSERT,
TRUNCATE, CREATE, ALTER, DROP, GRANT/REVOKE with users and roles, execute functions, transaction
control, import and export files, backup and restore, session management (kill), maintenance
(VACUUM, ANALYZE, REINDEX, DBCC CHECK…), server configuration, and row locking.

The destructive commands of each engine are separate powers, off except in Administrator:

| Engine | Powers |
|---|---|
| PostgreSQL | DROP DATABASE, ALTER SYSTEM, ending or cancelling backends, COPY … PROGRAM |
| SQL Server | DROP DATABASE, SHUTDOWN, DBCC commands that change things, xp_cmdshell, sp_configure / RECONFIGURE, BACKUP / RESTORE |
| MySQL, MariaDB | DROP DATABASE / SCHEMA, SET GLOBAL / PERSIST, LOAD DATA, FLUSH, KILL |
| Oracle | DROP USER … CASCADE, PURGE, FLASHBACK, ALTER SYSTEM, SHUTDOWN / STARTUP |
| SQLite | ATTACH / DETACH, VACUUM INTO, PRAGMA statements that write or act (any PRAGMA not on the known read-only list) |
| DuckDB | ATTACH / DETACH, COPY … TO (`COPY FROM DATABASE a TO b` needs Create and Insert instead), INSTALL / LOAD of extensions, EXPORT DATABASE |
| ODBC | statements GoGoSql cannot recognise |

### Stored procedures, anonymous blocks and dynamic SQL

They can do anything, and GoGoSql cannot see inside them, so they follow one rule in **every**
mode, Administrator included: while **Allow executing write procedures** is off (the default),
they are refused. Turning it on grants nothing by itself: a procedure call also needs *execute
functions*, INSERT, UPDATE and DELETE, and an anonymous block or dynamic SQL needs every power,
the engine-specific ones included (the string may call `xp_cmdshell` or drop a database). So
Read-only still refuses them all, and Read-write runs procedure calls only.

| Engine | Refused while the option is off |
|---|---|
| SQL Server | `EXEC`, `EXECUTE`, `sp_executesql`, `EXEC('…')`, a procedure named alone at the start of a batch. A bare name is looked up in the catalogue: a procedure is treated as `EXEC`; anything else, or a name that cannot be resolved, is refused even with the option on. Read-only system procedures (`sp_help`, `sp_who`, `sp_columns`…) pass as metadata reads only under their system name: bare, bracketed, or qualified by `sys` or `master` (`app.sp_help` is a user procedure). |
| PostgreSQL | `CALL`, `DO`, `PREPARE` / `EXECUTE`, `dblink*` |
| MySQL, MariaDB | `CALL`, `PREPARE` |
| Oracle | `CALL`, `EXEC`, anonymous `BEGIN … END` / `DECLARE` blocks, `EXECUTE IMMEDIATE`, `DBMS_SQL`, functions declared `PRAGMA AUTONOMOUS_TRANSACTION`, and wrapped (obfuscated) user routines, whose pragma cannot be seen |
| DuckDB | `CALL` |
| SQLite | `load_extension` |
| ODBC | `CALL`, `EXEC`, `{call …}` |

Creating a procedure, function, package, type or macro only stores it: what it does is checked
when it is called. A trigger, a MySQL scheduled event or a PostgreSQL rule runs with no call, so
its body counts as run now. A body made of plain statements (a T-SQL trigger's batch, a SQLite
trigger's `BEGIN … END`, a MySQL trigger or event, single-statement or `[label:] BEGIN … END`,
a PostgreSQL rule's single command) needs the powers of those statements; the header's event
words (`AFTER INSERT`) need none. Flow control inside a MySQL `BEGIN … END` (`IF`, `WHILE`,
`CASE`, `LOOP`) is refused as an unrecognised statement. A PostgreSQL trigger needs *execute
functions* for the function it runs. A procedural body (PL/SQL, a PostgreSQL rule with several
commands) is treated as an anonymous block. `ALTER` without a body (`ALTER TRIGGER
… DISABLE`, `ALTER EVENT … DISABLE`) needs *ALTER* only.

DuckDB's `PIVOT` and `UNPIVOT` statements are reads; a file they scan needs *Import/export files*.

## What keeps an agent in bounds

- **Every statement is read in full.** GoGoSql splits the text with the dialect of the
  connection and reads every word of every statement, so batches without semicolons, CTEs that
  modify data, `EXPLAIN ANALYZE`, `SELECT … INTO`, `INTO OUTFILE`, file-reading functions,
  sequences, comments and string literals are all classified correctly. A statement it does not
  recognise is refused, and a refusal names the missing power. The powers a text needs are
  those of all its statements together: no statement ends the reading of the text, a
  statement's own rule never skips what follows it, and words that only belong to a clause
  (`ON DELETE CASCADE`, `FOR UPDATE`, `ON DUPLICATE KEY UPDATE`, `WITH ROLLBACK IMMEDIATE`) are
  exempt only in that clause's complete shape, never because of the word that comes next. A
  number glued to a word (`1DELETE`, `1.DELETE`, `0x1DELETE`) is read as the number and the
  word, as SQL Server and PostgreSQL read it. After a routine's body (a MySQL `BEGIN … END`,
  PostgreSQL `BEGIN ATOMIC … END`, a SQLite trigger), what the text still holds is read as
  statements of their own. Input it cannot read at all
  (a lone bracket, a statement cut short, an unterminated string, comment or quote) is refused
  as well.
- **Text is read as the server reads it.** One lexer owns the rules of every engine: on MySQL and
  MariaDB `--` is a comment only when a space follows it (`5--1` is a subtraction), `/*! … */` is
  an executable comment whose body is classified as code, and `"…"` is a string with backslash
  escapes; Oracle's `q'[…]'` / `nq'{…}'` quoting is one literal with any delimiter; PostgreSQL's
  and DuckDB's `E'…'` strings, `$tag$` bodies and nested `/* /* */ */` comments are read as their
  servers read them, and any character outside ASCII belongs to a name or a dollar tag
  (`$€$…$€$`, `x€$a$`). Where a session setting can change the reading (`ANSI_QUOTES` and
  `NO_BACKSLASH_ESCAPES` on MySQL, `standard_conforming_strings` on PostgreSQL), the text is
  classified under every reading and needs the powers of all of them. An ODBC connection is read
  with the rules of the engine its driver names (a SQL Server driver gets the T-SQL batch
  rules); for an engine GoGoSql does not know, the text is classified under the readings and
  statement rules of every engine.
- **What cannot be read for certain is refused.** A carriage return not followed by a line
  feed (engines disagree on whether it ends a line comment), whitespace outside ASCII, a NUL
  character, `UESCAPE`, and MySQL's versioned or MariaDB-only executable comments
  (`/*!50100 … */`, `/*M! … */`, code or comment depending on the server) are refused as
  unrecognised input.
- **PRAGMA is a read only when it is known to be one.** SQLite and DuckDB pragmas that only report
  a value (`PRAGMA user_version`, `table_info(t)`, `database_size`…) are metadata reads; any other
  (`optimize`, `wal_checkpoint`, `force_checkpoint`, `foreign_keys(0)`, `= value`, a name it does
  not know) needs the PRAGMA-writing or server-configuration power. The read-only connection check
  uses the same rule.
- **Functions are read by their real name.** A call is classified by its unquoted, schema-aware
  name, so `"pg_read_file"(…)`, `` `load_file`(…) `` and `pg_catalog."pg_read_file"(…)` need the
  same powers as the bare names. A built-in name counts as built-in only unqualified or qualified
  by the engine's own schema (`pg_catalog`, `sys`, `main`), and, when quoted, only written the
  way the server stores it (lower case on PostgreSQL, upper case on Oracle, never on the other
  engines): `app.lower(x)`, `"Lower"(x)` and Oracle's `"abs"(1)` are user functions and need
  *execute functions*. Changing the schema search path (`SET search_path`, `SET SCHEMA`) lets an
  unqualified name reach a user function, so it needs *execute functions* and is refused in
  Read-only mode.
- **Queries inside DDL are read.** The query of `CREATE TABLE … AS` (and MySQL's
  `CREATE TABLE … SELECT` without `AS`), of a view or a materialized view (`CREATE` or
  `ALTER VIEW`), and every expression of a definition (column defaults, `CHECK`, generated
  columns, `ALTER COLUMN … USING`, index expressions) are classified like any query, so the
  functions they call need their powers. Only column types and the structural words of a
  definition are not calls.
- **DuckDB file sources.** A string in a table position (`FROM 'data.parquet'`, `JOIN 'x.csv'`,
  `DESCRIBE 'x.csv'`, `SUMMARIZE 'x.csv'`), or a quoted name that looks like a path
  (`FROM "data.csv"`, `FROM "/home/u/x"`), reads a file and needs the file-access power, like
  `read_csv(…)`, `read_ndjson_auto(…)`, `parquet_metadata(…)`, `sqlite_scan(…)`, `st_read(…)`, `st_readosm(…)`, `st_readshp(…)`,
  `delta_scan(…)` or `iceberg_scan(…)`; so does `SHOW 'x.csv'`. MySQL's `TABLE t INTO OUTFILE` needs it too, and so does SQLite's `fsdir(…)`.
- **One list of special functions.** The guard and the read-only connection check share one
  table of functions that do more than compute a value: SQL from a string or another connection
  (`dblink*`, `query_to_xml`, Oracle's `DBMS_SQL`, `DBMS_XMLGEN`, `UTL_FILE`, `UTL_HTTP`…) is
  dynamic SQL; server files (`pg_read_file`, `pg_ls_logdir`, `pg_file_write`, `lo_export`,
  `LOAD_FILE`, `fn_get_audit_file`, `fn_xe_file_target_read_file`…) need file access; large
  objects, sequences and advisory locks need the power of what they change; `pg_notify` and
  `pg_logical_emit_message` write, `pg_stat_reset*` and index maintenance functions need
  maintenance, backup control needs backup and restore, and replication slots and WAL control
  need server configuration. A record-returning
  call with a column list (`dblink(…) AS (x int)`) is a call, not a CTE header.
- **Every statement of a T-SQL batch.** After a `SELECT`, the statements T-SQL runs without a
  separator (`RESTORE`, `BACKUP`, `KILL`, `CHECKPOINT`, `SETUSER`, `SET …`, `DISABLE TRIGGER`,
  `WRITETEXT`, `SEND`, `RECEIVE`…) are each classified. `EXECUTE AS LOGIN / USER` needs the
  security power. `DISCARD` resets the session like `RESET`, and `EXPLAIN ANALYZE … INTO`
  creates its table.
- **Reads cannot write behind its back.** A statement that only reads runs in a transaction that
  is rolled back, read-only where the engine allows it. It is refused (`GGS-MCP-0001`) while the
  user has a transaction open on the connection, an implicit one included (MySQL after
  `SET autocommit = 0`, SQL Server after `SET IMPLICIT_TRANSACTIONS ON`): beginning its own
  would commit or roll back the user's work. The check is made while the connection is held,
  so a script cannot begin a transaction in between. The closing ROLLBACK is sent even when the
  read is cancelled or stopped; if it fails, the connection is dropped (which ends the
  transaction on the server) and reopened on the next use, never left inside the read's
  transaction. Looking up a bare SQL Server name and checking Oracle functions for autonomous
  transactions are catalogue reads: they leave the user's open result cursors alone. Refusing is
  the rule on every engine: a savepoint cannot make a read read-only, and running the read inside
  the user's transaction would leave only the classifier between a function and the user's data.
  What the read's wrapper changes on the connection is put back afterwards: MySQL's client
  character set and collation as they were before `SET NAMES utf8mb4`, SQLite's `query_only` as
  it was (it stays on for a connection tagged read-only). On Oracle the read-only transaction is
  never committed away by the driver, so a write inside it fails on the server (ORA-01456).
- **One transaction state for the editor and MCP clients.** Every statement an MCP client runs
  outside a read wrapper (writes, transaction control) goes through the same steps as the
  editor's: in manual-commit mode a transaction is begun before the first statement that can
  change something, and stays pending (with the pending indicator) until the user commits or
  rolls back; `BEGIN`, `START TRANSACTION`, `COMMIT` and `ROLLBACK` sent by an MCP client move the
  pending indicator as the editor's do, so a later MCP read is refused rather than ending that
  transaction, and closing the app rolls it back. When the work of a read wrapper could not be
  closed and the connection is dropped, a transaction pending on it is reported as lost
  (`GGS-TX-0002`): MCP calls are refused with it until the user's next run, Commit or Rollback
  in the app reports it and reconnects. A `SET sql_mode` or `SET time_zone` an MCP
  client runs on MySQL or MariaDB (or a procedure it calls that runs one) has the connection's
  string and time rules read again before anything else uses the connection, as after the
  editor's own statements, so grid writes and imports never escape text with stale rules.

  | Engine | How a read runs | What is still possible |
  |---|---|---|
  | PostgreSQL | read-only transaction, rolled back | extensions that open their own connection are blocked by name only (`dblink*`) |
  | MySQL, MariaDB | `SET NAMES utf8mb4`, then a read-only transaction, rolled back; the character set variables are restored | non-transactional and temporary tables can still be written |
  | Oracle | read-only transaction, rolled back | functions with autonomous transactions, and wrapped routines outside `SYS`, are refused beforehand: every name of the statement is checked in the case the server stores it (a function without parameters is called without brackets), and so is everything a named view depends on |
  | SQL Server | transaction, rolled back | extended procedures and OPENQUERY are not covered |
  | SQLite | transaction with `PRAGMA query_only` on, rolled back (and `query_only` back to what it was) | functions cannot write |
  | DuckDB | transaction, rolled back | functions cannot write |
  | ODBC | the connection is switched to read-only for the read, and back after it; if switching back fails the connection is dropped and reopened on the next use | some drivers take it as a hint; the settings page shows what each driver answered |

- **Locking reads** (`SELECT … FOR UPDATE`, `FOR SHARE`, `LOCK IN SHARE MODE`, `UPDLOCK` and
  similar hints) need only the row-locking power, never UPDATE. They run in a transaction that is
  rolled back, which releases the locks.
- **Removing is dropping.** `ALTER TABLE … DROP COLUMN / CONSTRAINT / INDEX / PARTITION` needs
  both ALTER and DROP, so a Custom mode with ALTER but not DROP can add and change columns but not
  remove them. `ALTER COLUMN … DROP DEFAULT / NOT NULL` needs ALTER only.
- **Session settings.** `SET ROLE`, `SET SESSION ROLE`, `SET LOCAL ROLE`,
  `SET SESSION AUTHORIZATION`, `SET PASSWORD` and `SET DEFAULT ROLE` need the security power;
  `SET GLOBAL / PERSIST`, `SET RESOURCE GROUP` and settings that change how the server reads
  text or bypasses integrity (`SET NAMES`, `SET CHARACTER SET`, `character_set_client`,
  `collation_connection`, `client_encoding`, `standard_conforming_strings`, `backslash_quote`,
  `session_replication_role`, `foreign_key_checks`…) need server configuration; a setting that
  changes transactions or read-only mode (`transaction_read_only`, `autocommit`…) needs
  transaction control, however it is written (quoted, `U&"…"` with Unicode escapes, or as
  `@@SESSION.name` / `@@name`). Every assignment of a MySQL `SET` is read
  (`SET @a = 1, GLOBAL x = 1` needs server configuration). Other `SET` statements count as reads.
- **Server statements.** MySQL `INSTALL` / `UNINSTALL PLUGIN` or `COMPONENT`, `RESET MASTER`,
  `RESET REPLICA`, `START REPLICA` / `GROUP_REPLICATION` need server configuration; `RENAME USER`
  needs the security power. DuckDB `INSTALL` / `LOAD` need the extensions power.
- **Follows the session in front.** Inside the window the server works on the work session in
  front: its saved connections and the connections open in it. Switching session hands the
  server the other session's connections; connections parked in another session are not
  reachable until you switch back. The preferences (mode, powers, allowed names) are shared.
- **Allowed connections.** *Connections MCP clients may use* is a menu of the saved connections,
  each with a check box; with none ticked it reads *All connections* and every connection is
  allowed. A name kept in the list that matches no saved connection stays listed so it can be
  cleared.
- **Read-only connections stay read-only**, whatever the mode. They use the same classifier: a
  statement runs on one only when nothing in it needs a writing power (transaction statements
  aside), runs a procedure or dynamic SQL, could lift the read-only mode (`READ WRITE`), or sets
  anything but a harmless session setting (search path, time zone, timeouts, output formats,
  user variables).
- **Approval.** Over HTTP, anything that writes waits for **Run it**, also on production
  connections and whatever the mode.
- **Pending transactions.** A read is refused, with the reason, when the connection has a
  transaction open in the app, instead of running outside the safety transaction.
- **Rows per query** caps every result.
- **Every call is logged**: in the activity list of the preferences, and in the log file for
  stdio. With "Don't keep statements with passwords in the history" on (the default), a
  statement carrying a password is logged as "(a statement with a password, not logged)",
  by the same rule the history uses. In privacy mode the activity list masks the client's
  address and the names of the open connections.

## Tools

An agent sees only the tools whose powers are granted, and each call is checked again.

| Tool | Needs | What it does |
|---|---|---|
| `list_connections`, `connect`, `disconnect` | metadata | the connections (stdio opens and closes saved ones) |
| `browse` | metadata | the object tree, one level at a time |
| `list_objects`, `describe_table`, `object_ddl`, `search_objects` | metadata | objects, definitions, CREATE scripts, search by name |
| `search_data` | read data | rows where a column contains a text: every column but binary, JSON and XML ones is read as text by the engine's dialect (a uuid or number column too), case is ignored, and `%` and `_` in the text match only themselves |
| `run_query` | read data, plus the powers of each statement | runs SQL, paged with `offset` (at most 100 000) and `limit` |
| `explain` | read data | the execution plan, without running the statement, within the MCP command timeout (120 s) |
| `classify_sql` | metadata | the powers a SQL text needs, and whether it would run |
| `apply_ddl` | the powers of each statement | the table designer: preview, then apply |
| `edit_rows` | the powers of each statement | grid edits in one transaction; each UPDATE or DELETE must touch exactly one row; optional detection of rows changed meanwhile; preview, then apply; values are taken as JSON gives them (only `null` is NULL, `""` is an empty text, a string that spells the column's type exactly is bound as that type); a `where` column outside the key is refused (its expected value goes in `original`); each statement runs within the MCP command timeout (120 s) |
| `export_query` | read data, files | streams a read to a CSV or JSON file through the app's export service, from a read-only connection of its own; statements that write are refused. The path follows the file rule above |
| `import_csv` | files, INSERT (DELETE to replace, UPDATE to upsert) | import a CSV file, columns matched by name, in one transaction; preview (the first 20 rows, after the user approves reading the file), then apply |
| `schema_compare` | metadata | compares two schemas and returns the synchronisation script, without running it |
| `data_compare` | read data | compares two tables by key, with numeric tolerance and ignored columns; counts, sample keys and the synchronisation script, without running it |
| `transfer_table` | read data, INSERT (and TRUNCATE, CREATE, DROP, UPDATE, MERGE by option) | copies a table between connections, also between engines; preview, then apply |
| `admin_view` | metadata (read data too for locks, log and expensive queries, which hold statement texts) | server variables, sizes, locks, users and roles, log, jobs, expensive queries, waits |
| `list_sessions`, `kill_session` | metadata, session management | the activity monitor; the approval window shows the exact statement the engine runs, and an id the engine rejects is refused before asking |
| `backup`, `restore` | backup and restore (restore also DROP, CREATE, INSERT) | preview, then apply; the path follows the file rule above (on SQL Server it is a path on the server) |
| `grant` | security | GRANT and REVOKE; preview, then apply |
| `query_history`, `saved_queries`, `work_sessions` | read data, metadata | the app's history, saved queries and snippets, workspaces, limited to the connections the allow-list (and `--connection`) lets through |
| `er_diagram` | metadata | an ER diagram of a schema, as SVG |
