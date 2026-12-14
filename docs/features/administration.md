# Server administration

These tools look after the server behind a connection: backups, users and privileges, sessions
and locks, configuration, logs and jobs. They use the engine's own SQL views and command-line
clients, show what will run before running it, and respect the connection's read-only and
production tags.

![Server properties](../screenshots/17-server-properties.png)

## Activity monitor

Charts the server's load, lists its sessions, locks, expensive queries and waits, and ends a
session when needed.

- **Where:** Database > Activity monitor; disabled, with the reason on hover, on engines that
  cannot list their sessions.
- **How:** five tabs, all read again on one interval (Every N s, or Manual with Refresh now):
  - **Overview:** three small charts over the last 120 refreshes — Connections (all and
    active), Transactions per second, and I/O per second (reads and writes), each with its latest
    values. The counters come from the engine's statistics views (`pg_stat_activity` and
    `pg_stat_database` — blocks read and rows written; `SHOW GLOBAL STATUS`; the SQL Server
    session, performance-counter and file-statistics views; `v$session` and `v$sysstat`) and are
    sampled on every refresh whatever the tab, so the history is there when the tab is opened.
    The monitor's own sampling query is not counted as an active session.
    The charts are drawn only while the monitor is on screen.
  - **Sessions:** the server's sessions; Filter sessions… narrows the list.
  - **Locks and blocking**, **Expensive queries**, **Waits:** the engine's views of the same
    names (see Server views below), refreshed with the monitor; a view the engine does not have
    is disabled with the reason.
- **Ending a session:** on Sessions, End session ends the selected one; on Locks and blocking,
  End blocking session ends the session holding the lock of the selected row. Both ask first and
  use the engine's own statement (`pg_terminate_backend`, `KILL CONNECTION`, `KILL`,
  `ALTER SYSTEM KILL SESSION 'sid,serial#'`). The button is disabled, with the reason on hover,
  on a read-only connection, on the other tabs, and where the engine cannot end the selected id.
- **Engines:** PostgreSQL, MySQL, SQL Server, Oracle.
- **Notes:** a login that cannot read the statistics views still sees the other tabs; the
  Overview then waits for samples. On SQLite and DuckDB the monitor says the engine does not
  list its sessions.

![Activity monitor on an engine without sessions](../screenshots/21-activity-unsupported.png)

## Server views: locks, sizes, variables, log, jobs

Ready-made queries over the engine's own views, opened in a SQL editor and run.

- **Where:** context menu on a schema or database > Server; the server log also from Database >
  Server log (for the active connection, disabled with the reason where the engine has none).
- **How:** Server variables, Database sizes, Table sizes, Locks and blocking, Users and roles,
  Server log, Scheduled jobs, Expensive queries, Waits, plus Row counts and sizes for the schema.
- **Engines:**

| Engine | Views |
|---|---|
| PostgreSQL, MySQL, SQL Server, Oracle | all nine |
| SQLite, DuckDB | Server variables, Database sizes, Table sizes |

- **Notes:** views that need server setup (pg_stat_statements, pgAgent, `pg_read_server_files`,
  the Oracle alert log, `SELECT_CATALOG_ROLE`…) check it first. What is missing is listed with
  a Fix… button that runs the statements needed, or the exact commands to copy for a DBA when a
  restart is required; Open anyway skips the check. The PostgreSQL server log shows the last
  1000 lines of the last MiB of the current log file, newest first, so a large log is never read
  whole; it needs the log written to a file the login can find (`pg_current_logfile()`), and says
  so when it is not.

## Server variables

- **Where:** the Variables tab of Database > Server properties…; also context menu on a schema or
  database > Server > Server variables, and Set server variable….
- **How:** the Variables tab lists the variables (Filter variables narrows them); select one, type
  the New value and Set value: the statement (`SET`, `SET GLOBAL`, `ALTER SYSTEM SET`, `PRAGMA`,
  `sp_configure`…) is shown before it runs, with the acknowledgement the connection's safety
  rules ask for (Production by default). Set server variable… takes `name = value` the same way.
- **Engines:** setting a variable on PostgreSQL, MySQL, SQL Server, Oracle, SQLite and DuckDB;
  elsewhere Set value is disabled with the reason. Once the statement has run, the Variables
  tab reads the variables again, so the new value shows.

## Backup and restore

- **Where:** context menu on a schema or database > Backup and restore > Backup, Restore.
- **How:** choose the file, then Schema only or Data only (ticking one unticks the other),
  Compressed / custom format, and Drop objects before creating them (restore: Drop existing objects first). "What will run" shows the
  command with the password masked; the tool's output streams into the log as it arrives, one
  line per newline or carriage return (a redrawn progress bar gives one line each time), each
  line cut at 4 KB. When the tool cannot be watched any more the run fails and the tool is
  stopped, never left running. The SQL Server BACKUP and RESTORE statements stop on Cancel. The
  log keeps the first 500 and the last 2000 lines.
- **Engines:**

| Engine | Backup | Restore |
|---|---|---|
| PostgreSQL | pg_dump | pg_restore or psql |
| MySQL | mysqldump | mysql |
| SQL Server | BACKUP DATABASE | RESTORE DATABASE |
| SQLite | VACUUM INTO | sqlite3 |
| DuckDB | EXPORT DATABASE | IMPORT DATABASE |

- **Notes:** the password travels in the tool's environment, never on its command line. The tool
  connects as the session did: through its SSH tunnel or proxy, with the password its password
  command gave. Oracle and generic ODBC connections have no backup here. A database name is
  always passed to the tools as a name (never read as an option or a connection string), the
  sqlite3 restore takes file paths holding quotes, and the default backup file name replaces the
  characters a file name cannot hold.

## Users and roles

- **Where:** context menu on a schema or database > Server > Users and roles….
- **How:** pick an action: Create user, Create role, Change password, Drop user, Grant
  privileges, Revoke privileges, Grant role, Copy user (the new account is granted the roles another account is a member of: they are read
  from the server and listed as "Roles granted to the new account: …" before the preview; the
  source account itself is never granted. Every action reads account and role names one way: a typed
  unquoted name is folded as the engine stores it (lower case on PostgreSQL, upper case on
  Oracle), a quoted one is kept exactly, and a name picked from the server's list is written
  quoted when folding would change it, so `"Bob"` is never taken for `bob`; MariaDB
  reads its roles from `mysql.roles_mapping` and grants a role by its bare name, MySQL from
  `mysql.role_edges` as `role@host`. On Oracle the roles come from `dba_role_privs`, or, for a
  user who cannot read it copying their own account, from `user_role_privs`; otherwise the
  dialog shows "The source account's roles could not be read: …" with the reason
  (`GGS-ADM-0201`). On PostgreSQL, MySQL and MariaDB, SQL Server and
  Oracle; elsewhere Copy user is disabled with "This engine cannot list an account's roles, so a
  user cannot be copied."). Object lists are split on commas outside quotes, so a table named
  `"a,b"` stays one object. The
  account is chosen from the server's list; privileges are ticked; objects are left empty for
  global privileges or listed by name; With grant option is available. Grant and Revoke can be
  narrowed to Columns of one table (`GRANT SELECT (a, b) ON t`): started on a table, its
  columns are ticked from a list; otherwise they are typed, comma-separated. Only SELECT,
  INSERT, UPDATE and REFERENCES apply to columns (SQL Server: SELECT, UPDATE and REFERENCES).
  When the objects name one table, Existing column grants lists, read in the background, who
  holds which privilege on which columns of it (Refresh reads it again); choosing a user or
  role that holds some pre-ticks those privileges and columns, and each row's Revoke button
  previews the `REVOKE` of that privilege on those columns (on Oracle, from the whole table),
  always on the table the list was read for, even if the objects text was edited since.
  Closing the dialog stops the read of the grants. When the account list or the table's
  columns cannot be read, the coded error shows under the title and the names can still be
  typed.
  The statements are previewed, then run. In the preview a password is shown as `********`: the
  text cannot be edited, Copy and Open in editor are disabled ("The text holds a password…"),
  and the real statement runs as prepared. The run log, its errors included, shows the masked
  statements too: the password never appears on screen. Passwords and names are written as literals the way
  the connection's dialect writes them (on MySQL a backslash is escaped unless the session runs
  with `NO_BACKSLASH_ESCAPES`), so no character can end the literal early. A password Oracle
  cannot take (one with a double quote) is never changed to fit: no statement is built for it, Preview SQL stays disabled and the form says why.
- **Engines:** PostgreSQL, MySQL, SQL Server, Oracle, and generic ODBC (table privileges only).
  Column privileges on PostgreSQL, MySQL and SQL Server (which grants INSERT only on the whole
  table); Oracle grants INSERT, UPDATE and
  REFERENCES on columns and revokes them only from the whole table; SQLite and DuckDB have none.
  What cannot be done is said under the list and the preview stays disabled.

## Grant permissions

- **Where:** context menu on a table, view, procedure, function or sequence > Grant
  permissions….
- **How:** opens Users and roles on the Grant action with the object already filled in: choose
  the grantee and privileges (and, for a table or view, the columns), preview the SQL, run it.
  The table's existing column grants are listed under the columns, pre-ticked for the chosen
  grantee and revocable from there.

## Query on several servers

- **Where:** context menu on a schema or database > Server > Query on several servers…; the button
  of the same name above the explorer tree; New query on this folder in the context menu of a
  connection folder (explorer and Connections tool), which ticks the folder's connections and
  connects those not yet open.
- **How:** tick the open connections, write one statement and Run on N connections. Each server
  runs it on its own thread; the rows come back as one table with a first column naming the
  server, and a server that failed adds a row with its error. Copy copies the table. Each server
  returns at most 2000 rows ("Only the first 2000 rows of each server are shown; more rows
  exist on: …"); Cancel, Close or Escape interrupts every server's command. The header is the
  first answering server's columns; a server that returns other columns is named under the
  table ("These servers returned other columns; their rows are fitted to the first server's
  columns: …") and each of its rows is padded or cut to the header's width.
- **Notes:** read-only connections refuse statements that change data, with the coded refusal
  `GGS-RO-0001` in that server's error row. Every connection's own safety rules judge the
  statement (by its own dialect): one whose rules refuse it gets the reason as its error row and
  is not run; where the rules ask first (writes on Production, an UPDATE or DELETE without
  WHERE), Run shows "Run it on …: their safety rules ask for confirmation", to tick before Run
  runs it. The statement timeout of the preferences applies on every server. Copy writes tab-
  separated text by the results grid's rule (tabs and line breaks inside a cell become spaces).
  Server names follow privacy mode.

## Native terminal

- **Where:** context menu on a schema or database > Server > Open terminal.
- **How:** starts the engine's command-line client in the platform's terminal, connected with the
  connection's parameters.
- **Engines:** psql (PostgreSQL), mysql (MySQL), sqlcmd (SQL Server), sqlplus (Oracle), sqlite3
  (SQLite), duckdb (DuckDB). The client must be installed. On Linux the first terminal emulator
  found is used; when none is installed the dialog says "No terminal emulator was found"
  (`GGS-ADMIN-0040`).
- **Notes:** the password is passed in the environment (PGPASSWORD, MYSQL_PWD, SQLCMDPASSWORD),
  never on the command line. On Windows the client opens in a console of its own, with no
  command interpreter between, so names holding `&` or `|` are passed literally. On macOS the
  variables reach Terminal through a script created readable by the user only, which deletes
  itself when it runs and is removed at once if Terminal cannot be started.

## Scheduled tasks

- **Where:** View > Task center, Scheduled tasks section > New scheduled task.
- **How:** the action is a Backup (connection, database, backup folder), a Saved export, or a SQL
  script (text, or a script file read at each run). Choose the First run (`YYYY-MM-DD HH:MM`) and
  Repeat: Once, Hourly, Daily, Weekly or Monthly. Daily, weekly and monthly runs keep their
  local time of day across daylight-saving changes; hourly runs step in UTC. Tasks can be enabled, edited, deleted, or run
  with Run now; each run keeps its log and a failure raises a notification. Delete asks for
  Confirm delete. A saved export that a task runs cannot be deleted ("This saved export is run
  by: …"). Saving a task in the editor keeps the runs recorded while the editor was open. A
  script file is read as it runs, a few MB at a time, never whole. The tasks, their runs and the
  saved exports are read once in the background when the application starts (a change made
  before then waits for them) and written to disk in the background, never while a frame is
  drawn; a saved export is added or deleted by reading the list again and changing only that
  entry, so a change made meanwhile elsewhere is kept. The Task center's rows are written once
  per change, not every frame.
- **Notes:** a monthly task runs on the First run's day of the month, on the last day of
  shorter months (a task on the 31st runs on 28 February, then on 31 March). A time skipped
  when the clocks go forward runs one hour later. Tasks run only while GoGoSql is open; a run missed while it was closed happens at the
  next launch, marked as missed. Runs use their own connection, never the one you are working in.
  A task belongs to the work session that owns its connection and runs whichever session is in
  front: its connection is read from that session's saved connections in the background
  (`GGS-SCHED-0001` when no session has it any more).
  A SQL script goes through the connection's safety rules when it starts: a rule that blocks
  what it does refuses the run (`GGS-SCHED-0005`), and a connection whose rules ask for
  confirmation first (Production by default) refuses a script that writes, since nobody is
  there to confirm (`GGS-SCHED-0006`); a script file counts as changing structure and data.
  The Task center wakes only for a task due (or while one runs), never on a fixed timer, and New
  scheduled task is offered once the saved exports have been read.

## Server properties

- **Where:** Database > Server properties…
- **How:** three tabs. General: read-only facts about the connection: product, version, engine,
  database, environment tag, read-only flag, and what the engine supports (numbered columns,
  column types offered, quoted names, statement terminator, row limit syntax: `WHERE ROWNUM <= n`
  on Oracle before 12c). Variables: the
  server variables, editable (see Server variables). Sizes: Database sizes and Table sizes, with
  Filter databases and tables and Refresh now. Each tab is read the first time it opens.
  Closing the dialog stops reads still running; a failed read shows its coded error in the tab.

## Scheduled jobs on the server

- **Where:** the Jobs folder at the end of a connection's tree in the explorer, shown where the
  server has a scheduler.
- **How:** the folder lists the jobs with their schedule (an Agent schedule the editor cannot write,
  weekly or monthly, reads as "custom"). New job… (folder context menu) and
  Edit job (job context menu, or double-click) open the job editor: Scheduler (when the server
  has more than one), Name, Enabled, Schedule (No schedule, Every N minutes/hours/days, a
  Scheduler expression, or Keep the current schedule when editing; No schedule on an existing
  job removes its schedule), Description, and the SQL to
  run; the statements are previewed as they are typed (built again only when a field changes) and
  Review and apply… shows them again, with the acknowledgement the connection's safety rules ask
  for. A job with no name or no SQL is refused before anything runs ("Type a name for the job.",
  "Type the SQL the job runs."). The job context menu also has
  Enable/Disable, Run now and Delete job (each previewed first). A change is all or nothing:
  SQL Server Agent's statements run in one transaction rolled back when one fails (a step
  database that does not exist leaves no half-made job), and pgAgent and pg_cron changes run in
  one transaction too. Statements edited in the Review and apply dialog run as an ordinary
  script instead: when one fails after others ran, the explorer is read again, since what ran
  stays applied. Since that transaction would end yours as well, saving an Agent job with a
  transaction of your own open on the connection is refused before anything runs ("This script
  runs in a transaction of its own and is undone whole if it fails: commit or roll back the open
  transaction first", `GGS-SES-0010`); the `XACT_ABORT` setting the Agent statements switch on is
  put back as it was afterwards, whether they succeeded or failed. Changing or removing an Agent job's schedule replaces every schedule
  attached to the job, whoever made it.
- **Engines:**

| Engine | Scheduler | Notes |
|---|---|---|
| SQL Server | SQL Server Agent (`msdb` jobs) | one T-SQL step; the editor shows its **Step database** (the current database for a new job, the step's own database when changing one) and runs the step there; intervals only |
| PostgreSQL | pgAgent, pg_cron (when installed) | pgAgent: intervals only, and no name, description or body may contain `$gogosql_job$`; jobs are addressed by their id, so two jobs sharing a name stay apart; pg_cron: no description, needs a schedule, a rename schedules the job under the new name before dropping the old one (a refused schedule leaves the old job), creating or renaming onto the name of another job is refused ("A pg_cron job with this name already exists: choose another name"; the server checks it too, since pg_cron would replace that job, and its refusal is shown as "A pg_cron job named … already exists. Choose another name.", code `GGS-PG-0003`), Run now runs its command in this session; a job scheduled without a name is listed under its id and is enabled, changed and dropped by it |
| MySQL, MariaDB | events | needs a schedule (No schedule is refused); Run now runs a single-statement body in this session (a `BEGIN … END` body only runs inside the event) |
| Oracle | `DBMS_SCHEDULER` | a statement is wrapped in a PL/SQL block; a job without a schedule (new, or after No schedule) is kept disabled and runs with Run now; a rename copies the job under the new name, changes the copy and drops the old job last, so a failure leaves the old job as it was; Disable lets a run in progress finish, and Delete job stops it, instead of failing because the job is running; Run now on a job the scheduler is already running is refused with "The scheduler job is already running." (`GGS-ORA-0006`) |
| SQLite, DuckDB | — | no Jobs folder |

- **Notes:** a read-only connection shows the jobs but not the actions that change them.
