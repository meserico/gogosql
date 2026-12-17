# Connections

Connections are the saved servers and files GoGoSql opens. The connection editor holds the
engine's own fields plus tabs for tunnels, certificates, session options, safety rules and
appearance. Each connection belongs to an environment (Development, Staging, Production) whose
safety rules decide what must be confirmed or is refused.

![The connection editor](../screenshots/04-connection-editor.png)

## Connection editor

Creates or edits a saved connection. A dot in the editor's sidebar marks every tab that holds
settings different from the defaults.

- **Where:** Database > New connection… (Ctrl+Shift+N); Edit in a connection's context menu in
  the Connections panel.
- **How:** tabs: the engine's own fields, **SSH tunnel**, **SOCKS proxy**, **SSL certificates**,
  **Session**, **Safety & environment**, **Appearance and URL**.
- **Notes:** the editor also offers **Open read-only**. The Connections panel menu has Connect,
  Disconnect, Duplicate and Forget (removes the connection and its stored password; a
  connection that is open is disconnected first, and the question says so). Saving,
  moving, renaming and forgetting a connection, and reloading the list, run in the background
  ("Saving the connections" in the Task center), one batch after another, so a locked system
  keyring never freezes the window; the list updates when the change has landed. A password
  is removed from the system keyring and from where earlier versions kept it; when that older
  place refuses, the failure is reported and the old copy is never read back.

## Folders and colours

Saved connections can be grouped in folders and given their own colour.

- **Where:** Appearance and URL tab (**Folder**, **Colour**); the Connections panel and every
  explorer layout that lists connections (folder and connection context menus, drag and drop);
  **New folder** on the toolbar of the unified and grouped layouts.
- **How:**
  - Folders nest at any depth. The Folder field takes a path with `/` between the levels (for
    example `Clients/ACME`); a folder name itself never holds `/`.
  - Every tree shows the folders nested, subfolders first, then the connections; a folder's
    count includes the connections of the folders below it. Click a folder to open or close
    it: what is closed is remembered and shared by the Connections panel and the explorer.
  - A folder's context menu: **New query on this folder** (its connections, nested ones
    included), **New subfolder…**, **Rename…**, **Move to folder** (the hierarchy, and **Top
    level**; the folder itself and those below it are left out) and **Delete folder**.
  - A connection's **Move to session** (when there is more than one work session) lists the
    other sessions with their colour; see [Work sessions](workspaces.md#moving-a-connection-to-another-session).
  - A connection's **Move to folder** lists the folders as a tree, indented by level (the
    connection's own left out), **(no folder)** when it is in one, and **New folder…**, which
    asks the name of a new top-level folder and moves the connection there.
  - Names: an empty name, a name with `/` ("A folder name cannot hold "/".") and the name of a
    folder beside it, compared without case ("A folder with this name is already here."), are
    refused.
  - Drag a connection onto a folder (or onto another connection in it), or a folder onto
    another folder; drop on **Saved connections** (Connections panel) or below the list (explorer) for the
    top level. A folder never goes into itself or a folder below it.
  - Renaming or moving a folder carries everything inside it: connections, subfolders and
    empty folders, each keeping its own nesting.
  - **Delete folder** on an empty folder deletes it at once. A folder holding connections or
    subfolders asks first: **Delete the contents too** (after ticking "Forget the N
    connections inside, with their stored passwords"; the open ones are disconnected), **Move the contents to the top level**
    (each subfolder and connection keeps its own nesting), or **Cancel**.
  - The connections file stores each connection's folder as a list of names; a file from
    before (a `/`-separated `Ui.Folder` value) is read and rewritten on the next save. The
    empty and closed folders are kept with the work session (`work-sessions.json`).
  - Saved connections and folders belong to the work session in front: each session has its
    own (see [Work sessions](workspaces.md#what-a-session-keeps)).
  - The colour is a 3 px band, never a fill: at the left edge of the status bar, before the
    name on its document tabs, and at the left of its rows in the explorer and the Connections
    panel (not in high contrast). The name itself stays in the text colour.

## Databases listed in the explorer
The further databases a SQL Server connection lists in the object explorer, chosen with
**Databases in the tree…** (see [Object explorer](object-explorer.md#databases-of-a-sql-server-connection)),
are saved with the connection (as the `Ui.ExplorerDatabases` setting): editing the connection
keeps them, and so do Duplicate, export and import.

- **Show all databases**, a check box of the connection editor's General tab (SQL Server,
  PostgreSQL, MySQL and MariaDB; off for a new connection), is saved as the
  `Ui.ShowAllDatabases` setting:
  - SQL Server: lists every database the login can open under the connection, its own first and
    in bold; it can also be changed from the "Databases in the tree" dialog, and applies at once.
  - PostgreSQL: on, the tree gets the database level of SQL Server (the connection's database
    first, in bold and open, then every database the login can connect to:
    `pg_database`, not templates, `CONNECT` granted), each read through its own connection, and
    "Databases in the tree…" is offered; off, the tree shows the schemas of the connection's
    database, as before. It applies the next time the connection opens.
  - MySQL and MariaDB: a connection whose **Database** field names a database lists that one
    only while the box is off; on, it lists every database, its own in bold and open. A
    connection that names none lists every database either way. It applies the next time the
    connection opens.

## Importing a connection string
A connection string copied from an application's configuration fills the editor's fields.

- **Where:** **Import connection string…** under the engine picker in the connection editor's
  sidebar.
- **How:** paste the text into **Connection string**. It is read as you type, and the dialog
  shows the engine (**Engine: …**, or **The engine changes to …** when the text names another
  one), every keyword under **Recognised** with the field it fills, and every keyword left out
  under **Ignored** with why: **Unknown keyword**, **No matching setting** or **Value not
  understood**. **Apply** fills the form; **Cancel** or Escape closes the dialog and leaves the
  form as it was. A password goes to the **Password** field and from there to the secret store,
  as a typed one does.
- **Forms read:**
  - **SQL Server:** the `keyword=value;` form, keywords in any case and spacing, with their
    synonyms: `Server`, `Data Source`, `Addr`, `Address`, `Network Address` (with
    `host,port`, `host\instance` and the `tcp:` prefix); `Database`, `Initial Catalog`;
    `User ID`, `UID`, `User`; `Password`, `PWD`; `Integrated Security` and
    `Trusted_Connection` (`true`, `yes`, `SSPI`); `Encrypt` (`true`, `false`, `mandatory`,
    `optional`, `strict`); `TrustServerCertificate`; `ApplicationIntent=ReadOnly` (sets
    **Open read-only**); `Server Certificate` (the CA certificate);
    `Authentication=Active Directory Service Principal` (the certificate sign-in, with the
    `User ID` as the application id). The other sign-in methods, `MultiSubnetFailover`,
    `Connect Timeout`, pooling and the like are listed as having no matching setting. A value
    may be quoted with `'…'` or `"…"`, holding `;` and the quote doubled. `sqlserver://` and
    `mssql://` URIs are read too.
  - **PostgreSQL:** the `keyword=value;` form (`Host`, `Server`, `Port`, `Database`, `Username`,
    `User ID`, `Password`, `SSL Mode`, `Root Certificate`, `SSL Certificate`, `SSL Key`,
    `SSL Password`, `Search Path` with one schema) and `postgresql://` (`postgres://`, `pg://`)
    URIs with `sslmode`, `sslrootcert`, `sslcert` and `sslkey`.
  - **MySQL and MariaDB:** the `keyword=value;` forms (`Server`, `Host`, `Port`, `Database`, `User ID`,
    `Uid`, `Password`, `SslMode`, `SSL CA`, `SSL Cert`, `SSL Key`) and `mysql://`
    (`mariadb://`) URIs.
  - **Oracle:** the `keyword=value;` form, whose `Data Source` is an Easy Connect
    `[//]host[:port]/service`, a TNS descriptor or a tnsnames.ora alias (both go to **TNS
    alias**), with `User Id`, `Password` and `DBA Privilege`; `oracle://host:port/service` URIs.
  - **SQLite:** `Data Source` (`DataSource`, `Filename`) with `Mode`, `Read Only` and
    `FailIfMissing`; a `sqlite:///path` URI; a bare file path.
  - **DuckDB:** `Data Source` with `ACCESS_MODE=READ_ONLY` (sets **Open read-only**); a
    `duckdb:///path` URI; a bare file path.
  - **ODBC:** an ODBC string goes as written to **ODBC connection string**, without `UID` and
    `PWD`, which fill **User name** and **Password**; `DSN=…` alone fills **Data source name
    (DSN)**.
  - Every URI may take the SSH form described under Connection URLs.
- **Engine:** the chosen engine reads the text first. The editor switches engine when the text
  names another one beyond doubt (its URI scheme, a keyword only that engine uses, an
  `\instance`, an ODBC `Driver`, a file extension such as `.duckdb`), or when the chosen engine
  reads nothing and exactly one other does.
- **Errors:** `GGS-CONN-0010` the text breaks the `keyword=value;` form (the position is
  given); `GGS-CONN-0011` nothing was recognised; `GGS-CONN-0012` several engines read the text
  and none is the chosen one (choose the engine, then import again); `GGS-CONN-0009` the engine
  reads no connection strings (an engine added by a plugin).

## Connection URLs
A connection can be copied as a URL, and a URL is read back by **Import connection string…**.

- **Where:** Appearance and URL tab (**Copy URL**); Copy URL in the Connections panel context
  menu.
- **How:** schemes: `postgres://` (`postgresql`, `pg`), `mysql://` (`mariadb`),
  `sqlserver://` (`mssql`), `oracle://host:1521/service`, `sqlite:///path/file.db`,
  `duckdb:///path`. The SSH form puts the tunnel first:
  `postgres+ssh://sshuser@sshhost:22/user:pass@dbhost:5432/db`. TLS parameters (`sslmode`,
  `sslrootcert`, `sslcert`, `sslkey`) are written and read back. In the SSH form,
  `sshauth` (`password`, `key` or `agent`) and `sshkey` (the key file) keep the tunnel's sign-in
  across Copy URL and import; without them the tunnel uses the agent.
- **Notes:** Copy URL never includes the password. An IPv6 host is written in brackets
  (`[::1]`), and a SQLite or DuckDB path is percent-encoded where needed, so a copied URL reads
  back to the same settings.

## SSH tunnel

Reaches a database server through an SSH host.

- **Where:** SSH tunnel tab, **Connect through SSH**.
- **How:**
  - **Host**, **Port**, **User**; authentication by **Password**, **Key file** (with **Key
    passphrase**) or **SSH agent**.
  - **Read ~/.ssh/config** takes host, user, key and port from your SSH configuration; a
    **Port** typed in the connection, 22 included, wins over the configuration's.
  - **Jump host** goes through an intermediate host (`[user@]host[:port]`; an IPv6 host in
    brackets, `[::1]:2222`), or through several in turn when they are separated by commas
    (`a,b`), each reached through the one before it, as `ProxyJump` in the SSH configuration is.
  - In the SSH configuration, `HostName` and `IdentityFile` expand `%h`, `%n`, `%p`, `%r`, `%u`
    and `%%`. `Include` directives are read in place: a relative path is under `~/.ssh`, `~`
    is the home folder, `*` and `?` match file names (read in name order), includes nest
    up to 16 levels, and each file is read at most once. `Host` blocks and `Match` blocks with
    `all`, `host` (the configured host name) and `originalhost` (the name as typed) apply, each
    criterion negatable with `!` and taking comma-separated patterns; a `Match` block with any
    other criterion (`exec`, `user`, `localuser`, `canonical`, `final`, `tagged`…) is treated as
    not matching, and no command of the configuration is ever run. A jump host takes its own configured user, else the local user.
  - **Jump host authentication** sets how the first jump host signs in, separately from the
    target: **SSH agent and key files** (the default: the agent, then the jump host's
    `IdentityFile`s from the SSH configuration, else the usual key files of `~/.ssh`), **Key
    file** with **Jump host key file** and **Jump host key passphrase**, or **Password** with
    **Jump host password**. Every later host of a chain (`a,b`: b) signs in with the agent and
    its own key files only, so the first jump host's password or key is never sent to another
    host; the target's password and key are never offered to a jump host either. The jump host
    password and passphrase are secrets, kept out of the connections file like the others.
  - With **SSH agent**, the target also falls back to its `IdentityFile`s (else the usual key
    files of `~/.ssh`) when the agent is missing or none of its keys is accepted.
  - **SSH keep-alive (s)** keeps idle tunnels open.
  - **Refuse unknown host keys** refuses hosts not already in the known hosts. Without it a new
    host is remembered on first use, but only when the known hosts file is missing or readable:
    one that cannot be read or parsed refuses the connection with the reason, and a changed key
    is always refused.
- **Engines:** network engines (PostgreSQL, MySQL/MariaDB, SQL Server, Oracle).
- **Notes:** a SQL Server named instance (`host\instance`) cannot be tunnelled; use `host,port`.
- **Connect timeout:** ODBC asks the driver for a 15-second login timeout. MySQL/MariaDB and Oracle give up on a server that does not answer after
  15 seconds, rather than waiting for the system's TCP timeout. On MySQL/MariaDB the bound also
  covers the handshake (a port that accepts the connection but never greets, such as an HTTPS
  port or a tunnel whose far end is down) and is lifted once connected, so queries are bounded
  only by the statement timeout. Oracle's host, port and service (or SID) are sent as a full
  connect descriptor with `CONNECT_TIMEOUT=15`; a bad port or role in the form, or a host or
  service holding parentheses, `=` or spaces, is reported as `GGS-ORA-0005`, a call that ran past
  its timeout as `GGS-ORA-0003`. On Oracle the statement timeout bounds the whole command, every fetch of a large read included: once it passes, the call is broken off and reported as timed out with the connection kept; the client's own call timeout, a little longer, only catches a round trip that never answers (and then the connection must be reopened). A PL/SQL block that fails while its result sets are read is rolled back outside a transaction; with an Oracle Client older than 12.1 its implicit result sets are not read. A `SELECT … FOR UPDATE` run outside a transaction that fails, is stopped or times out while its rows are fetched is rolled back as well, so the rows it locked are released at once.

## SOCKS proxy

Connects through a SOCKS5 proxy, alone or together with the SSH tunnel.

- **Where:** SOCKS proxy tab, **Connect through a SOCKS5 proxy**.
- **How:** a host name is sent to the proxy to resolve, as your network would; an IPv4 or IPv6
  address (`10.0.0.5`, `::1`) is sent as an address, which strict proxies require. A password
  without a user name, or an empty target host, is refused before connecting.
- **Engines:** network engines.

## SSL certificates

Client certificates and a custom certificate authority for encrypted connections.

- **Where:** SSL certificates tab; the TLS mode stays among the engine's own fields.
- **How:** **CA certificate**, **Client certificate**, **Key file**, **Key passphrase**. PEM
  files; MySQL client certificates must be PKCS#12 (`.p12`).
- **Engines:** PostgreSQL, MySQL/MariaDB, SQL Server.
- **Notes:** on SQL Server the CA file (PEM or DER) replaces "Trust server certificate", and
  **Server certificate SHA-256 fingerprint** pins the server certificate; the client
  certificate can be PEM with its key or `.pfx`/`.p12` with its password.
- **Notes:** on SQL Server, unticking **Encrypt connection** still sends the login over TLS when
  the server can do it, so the password stays protected. If that TLS handshake fails (a server
  offering only TLS 1.0/1.1, or a cipher that is refused) and the server does not insist on
  encryption, GoGoSql connects again without TLS: the login credentials and all traffic then
  travel unencrypted, which is what unticking the box asks for. Every login sent without TLS
  (after that retry, or to a server that offers no TLS) shows a "Connection not secure" warning
  and a line in Messages, on connecting and on **Test**. A server that insists on encryption
  (it answers "required", or "on" to a client that asked for none) gives "The server requires
  encryption, but the TLS handshake failed" (`GGS-MSSQL-0007`); with the box ticked a failed
  handshake gives "The TLS handshake with the server failed" (`GGS-MSSQL-0006`). Both name the
  probable causes and what to change (TLS 1.2 on the server, **Trust server certificate** or a
  CA file).
- **Notes:** on SQL Server a CA file, a **Server certificate SHA-256 fingerprint** or a
  **Client certificate** makes TLS mandatory for the login, ticked box or not: a refused server
  certificate gives "The server’s certificate was refused" (`GGS-MSSQL-0008`) and is never
  retried without TLS, and a server that offers no TLS gives "The server offers no TLS"
  (`GGS-MSSQL-0009`). The credentials never go to an endpoint whose identity was not checked.
- **Notes:** on PostgreSQL the client key may be PKCS#8, PKCS#1 (`BEGIN RSA PRIVATE KEY`) or
  SEC1 (`BEGIN EC PRIVATE KEY`), in **Key file** or in the **Client certificate** file itself
  (leave **Key file** empty). With the TLS mode **Require** or **Prefer** and a **CA
  certificate** set, the server's certificate chain must lead to that CA (the host name is not
  checked), as the engine's own client does once a root certificate is given; without a CA file
  those modes encrypt without judging the certificate. A TLS file that cannot be used stops the
  connection with its own message and code: "The TLS file … could not be read." (`GGS-PG-0007`),
  "The CA certificate … is not valid PEM." (`GGS-PG-0008`), "The client certificate or key … was
  refused." (`GGS-PG-0009`), "TLS could not be initialized." (`GGS-PG-0010`), "A TLS file is not
  valid PEM." (`GGS-PG-0011`), "No certificate was found in the client certificate file."
  (`GGS-PG-0012`), "No unencrypted private key was found in the key file or in the certificate
  file." (`GGS-PG-0013`), "The EC private key is not valid (it names no curve)." (`GGS-PG-0014`).
- **Notes:** a field the other choices hide (the Entra ID fields after switching back to a SQL
  login) is not saved, exported or passed to the driver.
- **Notes:** with **Authentication** set to **Entra ID service principal (certificate)**
  (SQL Server), the access token is requested with a 15-second limit and Cancel stops waiting
  for it; it is kept for the session and renewed before it expires, so a reconnect after Stop or
  a timeout in a long session signs in with a valid token. The **Entra ID authority** must be an
  `https://` address ("The Entra ID authority must be an https:// address", `GGS-MSSQL-0005`),
  so the signed sign-in request never travels in clear text. A PostgreSQL **Port** that is not a
  number from 1 to 65535 is refused ("'…' is not a port number (1 to 65535).", `GGS-PG-0006`)
  instead of connecting to 5432.

## Password source

Where the password comes from.

- **Where:** Session tab, **Password**.
- **How:**
  - **Saved in the keychain**: stored in the system's secure store. A connection remembers
    which of its parameters live there even while its provider is not installed, so deleting it
    still clears them; on Linux a `secret-tool clear` that fails is reported, so a password the
    user removed does not come back from an older store. A `Pwd=` or `Password=` pair typed
    inside the **ODBC connection string** is kept the same way: it is taken out of the text in
    the connections file, stored in the keychain and put back when the connection is read. A
    file saved by an earlier version with the password in the string is rewritten on the first
    start, once the keychain has taken the password; while passwords are not remembered, or the
    keychain refuses, the file is left as it was and nothing is lost. A string that cannot be parsed but names a password (`pwd=` or `password=`) is
    kept whole in the keychain, and the file keeps it empty.
    A connection that keeps its password but has none saved yet (or whose keychain entry is
    gone) asks for it when it opens, unless its sign-in takes none (SQL Server's Windows
    authentication); **Remember password**, ticked there, keeps it in the keychain so the next
    opening does not ask ("Kept in the system's secure store: the connection opens without
    asking next time."). It is disabled, with the reason, while **Remember passwords** is off
    in Preferences › General.
  - **Ask every time**: asked at each connect; used for that connection only, never saved.
    Ticking **Remember password** in that question switches the connection to keeping its
    password from then on.
    A password typed in the connection editor is used by **Test** and **Connect** and dropped
    when the connection is saved; with none typed, Connect asks for it. Every other way of
    opening the connection (the Connections panel, Open anything, repeating a transfer,
    reopening a work session) asks too, once: a second connect while the question is open
    waits for it.
  - **From a command**: the **Password command** runs in the shell and the first line it prints
    is used (handy for short-lived cloud tokens). It gets no input (a command that prompts fails
    at once), Cancel stops it, and one still running after 120 seconds is stopped with an error
    (`GGS-CONN-0002`), so a reconnect or the keep-alive never hangs on it. Stopping it stops
    every process it started as well (its process group on Linux and macOS, its process tree on
    Windows), and the wait for its output counts against the same 120 seconds, so a helper it
    left running in the background cannot hold the connect. On Windows the
    command goes to `cmd /C` exactly as typed, so a quoted program path
    (`"C:\Program Files\…\tool.exe" show entry`) works. Backups, restores and
    the native terminal use the password it gave and the connection's tunnel.
- **Notes:** Preferences > General > **Remember passwords** decides whether passwords are kept at
  all.

## Session options: default schema, startup SQL, keep-alive, reconnect

Options applied to every new connection to the server.

- **Where:** Session tab.
- **How:**
  - **Default schema**: made current after connecting (`SET search_path` on PostgreSQL, `USE`
    on MySQL and DuckDB, `ALTER SESSION SET CURRENT_SCHEMA` on Oracle). SQL Server has no
    session default schema, so there the field is labelled **Default database** and names the
    database `USE`d after connecting.
  - **SQL run after connecting**: any statements, run in order after connecting.
  - **Keep-alive (s)**: pings the idle connection at that interval. A ping that gets no answer
    within 5 seconds counts as a dropped connection, so a connection a firewall dropped silently
    is noticed instead of blocking the session; reconnecting it runs on its own thread, so the
    other connections keep being pinged meanwhile. A connection holding a result kept open for
    "Load more" is not pinged (it is in use).
  - **When the connection drops**: Never reconnect, Reconnect, or Reconnect and retry the
    statement. On Oracle a session killed by an administrator (ORA-00028),
    no longer logged on (ORA-01012), over its idle limit (ORA-02396) or cut by the network
    (ORA-03113, ORA-03114, ORA-03135, ORA-12537, ORA-12547, ORA-12570) counts as a dropped
    connection, so a copy that skips bad rows stops instead of skipping every row after it.
- **Notes:** if the connection drops with a transaction open, GoGoSql says the server rolled it
  back and reopens the connection on the next command. A dropped connection found by "Load
  more" is noticed there too. Reconnecting is done once at a time; a command or a catalogue
  read started while it is under way waits for it instead of failing ("The session must be open
  before anything can run on it."), and Disconnect wins over a
  reconnect still under way: the new connection (and its tunnel) is closed, never left open.

## Import and export of connections

Moves saved connections between machines.

- **Where:** Database > Export connections / Import connections; the Connections panel menu.
- **How:** tick the connections to export; **Include passwords** and **Encrypt with a
  passphrase** (at least 6 characters, counted as characters, AES-256-GCM) are optional; the
  passphrase is typed twice ("Type the passphrase again") and the dialog says when it is too
  short or the two differ. It is wiped from the dialog once the export or import starts. The file is JSON. Imported
  connections are added as new ones; type the passphrase if the file is encrypted. A file that
  cannot be read gives a coded error (`GGS-IMP-0001` not an encrypted export, `GGS-IMP-0002`
  wrong passphrase or damaged file, `GGS-IMP-0003` passphrase needed, `GGS-IMP-0004` not a
  connection export); writing an export can fail with `GGS-IMP-0005` (the connections could not
  be written), `GGS-SEC-0003` (no random bytes for the salt) or `GGS-SEC-0004` (encryption
  failed), shown in the dialog with its code. The passphrase key derivation, the file and the
  saving of imported connections are handled in the background, so the window keeps
  responding; closing the dialog during an export stops it before the file is written.
- **Notes:** passwords are left out by default, the `Pwd=` and `Password=` pairs of an ODBC
  connection string included (an unparsable string naming a password is left out whole); without
  encryption they are readable by anyone with the file. An export file can come from anyone, so nothing in it runs when you connect:
  on import the **Password command** and the **SQL run after connecting** are removed (a
  password taken from a command becomes **Ask every time**), and so is an ODBC connection
  string that makes the driver manager load or write a file of its choosing: a `Driver` or
  `Setup` naming a library by path or by library file (`.dll`, `.so`, `.dylib`), a `FileDSN`
  (whose own `Driver` could name any library) or a `SaveFile` (which writes the whole string,
  password included, to a path). The message after the import names
  the connections that had such settings ("Settings that run a command or SQL when connecting
  … were not imported for: …"); set them again by hand if you trust the file.

## Environments and safety rules

Every connection has an environment, and every environment has safety rules. A connection can
override them.

- **Where:** Preferences > **Safety by environment** (defaults per environment); the **Safety &
  environment** tab of the connection editor (**Environment** and overrides).
- **How:**
  - A change to a saved connection's name, colour, environment or safety rules applies at once to
    its open connection, and to the sessions of its other databases: editors, status bar and
    confirmations follow. Turning read-only on does too; turning it off, and any change to how
    the server is reached, needs a new connection.
  - **Confirm before running**: Never confirm, Confirm statements that change data, Confirm
    every statement. The dialog counts the statements and the writes and offers **Run anyway**,
    which lets through only the run it was asked about (same connection, same statements): a
    run that stops before it starts (the parameter window cancelled) leaves nothing approved.
    The same rules check SQL typed into a monitor, a report or a dashboard tile: a run on
    several connections is asked about once, in one dialog, and a block on any of them refuses
    the whole run. A monitor's or dashboard's timer stops when a refresh is refused or waits
    for the answer, so no tick asks again.
  - **Confirm grid edits** before saving changes made in the data grid.
  - **Auto-commit** default; with it off, the status bar shows "Manual commit on …".
  - **Roll back idle transactions after (s, 0 = never)**: a warning comes first, then the open
    transaction is rolled back. Idle time runs from the end of the last statement on the
    connection: any statement starts it over, and a connection running something is never
    idle.
  - **Block data editing**, **Block structure changes**, **Block scripts**, **Block imports**:
    the action is refused with "Not allowed on this connection".
  - A typed run follows the same rule as every operation: a statement GoGoSql cannot place
    (`EXEC`, `CALL`, an anonymous block) counts as a structure change, so Block structure
    changes refuses it.
  - The same rules gate every operation that is not a typed script: the "Apply directly"
    dialog (drops, renames, empties, the table designer's Apply, maintenance, jobs, sample data,
    a SQL dump import), Transfer data, Restore and the deployment cart's Copy to connection.
    What the dialog runs decides which block applies (structure changes, data changes,
    imports): the run button is disabled with the reason ("Changing structure is turned off for
    …", "Importing is turned off for …"). Where the rules confirm writes (Production by
    default) the dialog asks for "I understand this changes … (…)" before its run button
    enables; Transfer data asks again whenever the target changes.
  - **Detect concurrent changes**: saving a grid edit checks the row's other original values,
    so a row changed by someone else is reported instead of overwritten.
- **Notes:** on a Production connection, saving a routine is confirmed first.

## UPDATE/DELETE without WHERE warning

Statements that change every row are flagged while you type and again before they run.

- **Where:** status bar badge **UPDATE/DELETE without WHERE** for the editor in front; the
  execution confirmation lists their line numbers.
- **How:** turned on with Preferences > Execution > **Warn about UPDATE/DELETE without WHERE**.
- **Notes:** `WHERE CURRENT OF` counts as a WHERE. Only a WHERE of the statement itself counts,
  not one inside parentheses (a sub-query or a CTE): `WITH x AS (SELECT … WHERE …) DELETE FROM t`
  is flagged. Behind a `WITH`, the statement's own verb decides: `WITH … SELECT … FOR UPDATE` is
  a read and is not flagged. A data-modifying CTE is a write of its own:
  `WITH d AS (DELETE FROM orders RETURNING *) SELECT count(*) FROM d` is flagged, as is an
  `UPDATE … SET` inside a CTE without its own WHERE. Quoted names are not read as words: `[where]` on engines that
  quote with brackets (SQL Server, SQLite), `` `where` `` on engines that quote with backticks; a
  backslash-escaped quote (`'it\'s'`) stays inside its literal where the engine honours
  backslash escapes. The statement is read with the engine's own SQL tokenizer, so a WHERE
  inside a comment (`--`, `/* */`, nested comments, MySQL's `# …`) or a literal (dollar-quoted
  `$$…$$` included) does not count: `DELETE FROM orders # WHERE id = 5` is flagged.

## History safety and privacy mode

Keeps secrets out of the query history and hides connection details on screen.

- **Where:** Preferences > **Privacy and security**; View > Turn privacy mode on/off; the "Toggle
  privacy mode" command in Open anything.
- **How:**
  - **Don't keep statements with passwords in the history** leaves out whole statements such
    as `CREATE/ALTER USER … PASSWORD`, `CREATE LOGIN … PASSWORD`, `IDENTIFIED BY`,
    `SET PASSWORD`, `sp_password`, `sp_addlogin`. Other passwords are masked anyway: a
    literal after `PASSWORD`, `PWD` or `SECRET` (also written `N'…'`, `E'…'` or with a
    character set prefix), and `Pwd=` / `Password=` values inside a connection string written
    as a literal.
  - **Privacy mode** replaces connection names everywhere they are shown (explorer, connection
    lists and pickers, status bar, tab titles, server properties, messages, history (its error tooltips included), bookmarks,
    the export and import history, the export wizard, Compare data, Transfer data, Query on
    several servers, scheduled tasks, the deployment cart and its errors, the safety
    notifications and confirmations, the plugin consent and the plugins' connection list in the
    preferences, the MCP allowed-connections picker, and the Testing / Opening messages of the connection
    editor)
    with `•••••` followed by a four-character tag from the connection's id, so connections stay
    distinguishable; masks the host, port, user name, server, data source, DSN, service name
    and database fields (and the name) in the connection editor; hides the database name in
    server properties; and masks the hosts, ports and user names of open connections inside
    messages. Inside messages a value is masked only where it stands as a whole word, so a port
    such as `1` or a database named `db` does not mask the same letters inside other words. A **Privacy** badge shows in the status bar.

## ODBC connections

Reaches any engine that has an ODBC driver when GoGoSql has no native provider for it.

- **Where:** Database > New connection… > **Other database (ODBC)**; fields **Data source name
  (DSN)** and **ODBC connection string** (the connection string takes precedence), user name and
  password.
- **How:**
  - The identifier quote and the row-limit syntax are asked of the driver once connected; a
    backtick or bracket quote is also how the script splitter reads quoted names, so a `;` or
    `--` inside one does not end a statement.
  - The explorer lists **Tables** and **Views** (each annotated with its schema) and their
    columns, through the driver's catalogue functions, read in the wide (Unicode) encoding so
    a name in any code page and of any length is listed whole. Every catalogue read (a tree
    level, a table's design, its details) runs on a worker thread with published statements:
    Stop sends `SQLCancel` to it, and so does a 30-second deadline. When the driver has not
    ended the read 2 seconds later (one that runs its catalogue functions on statements of its
    own, as the PostgreSQL ODBC driver does, never passes the cancel on), the read is
    abandoned: the explorer gets the cancellation (or the timeout error) at once, the blocked
    call keeps its connection until the driver returns and then closes it, and the session
    reconnects on the next use. Key, index and foreign-key lookups pass an empty
    catalogue or schema as absent (any), not as "objects with none".
  - The connection shown in diagnostics masks every key that holds a secret (any key naming a
    password, passphrase, secret, token or credential).
  - **Design table** reads the columns (with length and precision), the primary key, the
    indexes (unique ones included) and the foreign keys from the driver's catalogue, and writes
    standard ALTER TABLE statements.
  - Results are editable when the driver reports which table and column each result column
    comes from and the table's primary key can be read; concurrent changes are detected as on
    the other engines. Sources and keys are read from the prepared statement before it runs, so
    a result kept open for "Load more" stays editable on drivers that allow one active
    statement per connection. That description is published like the statement itself: Stop
    and the command timeout reach it while the driver asks the server.
  - Foreign keys the driver reports without a name are told apart by their key sequence and
    referenced table, so each keeps its own columns.
    The designer leaves such a key alone when the design keeps it; changing or removing it is
    reported ("A foreign key to "…" has no name, so it cannot be changed or dropped here; it is
    left as it is.") rather than written as a drop by name. CHECK and UNIQUE constraints
    reported without a name are handled the same way ("A CHECK constraint has no name, so it
    cannot be changed or dropped here; it is left as it is.").
  - Every result of a command is read in order (`SQLMoreResults`): a procedure or batch that
    returns a row count before or after its row sets shows each of them, and an error a later
    statement raises fails the command instead of being lost. An export streams the first row
    set and still reads the results after it, so such an error is reported there too.
  - An index part on an expression is read with the expression the driver reports and written
    back as such; an index with a part the driver cannot spell, or with a filter condition, is
    kept read-only in the designer with the reason, never dropped or rebuilt narrower.
  - The server version is the driver's `SQL_DBMS_VER`. Through an Oracle driver, a server older
    than 12c gets `WHERE ROWNUM <= n` in previews (the rule the native Oracle provider uses) and
    pages capped by the row limit; statements written for Oracle carry no `;`.
  - The command timeout is asked of the driver (`SQL_ATTR_QUERY_TIMEOUT`) and also enforced by
    the client, which cancels the statement (`SQLCancel`) when it runs past it: a driver that
    refuses or ignores the attribute still runs and stops the command in time.
  - Driver failures carry the code `GGS-ODBC-0001` and a remedy chosen from the SQLSTATE (driver
    not installed, wrong user or password, unknown table or column). A connection string that
    cannot be parsed is `GGS-ODBC-0002`; neither a DSN nor a connection string is
    `GGS-ODBC-0003`.
- **Notes:**
  - The driver's catalogue has no CHECK constraints: the **CHECK / UNIQUE constraints** tab of
    an existing table says the existing ones are not listed (UNIQUE constraints appear among
    the indexes); new ones can still be added.
  - Changing the type, nullability or default of an existing column is reported by the designer
    rather than written, since engines disagree on the syntax.
  - A driver that does not say where result columns come from leaves results read-only, with
    the reason shown in the grid.
  - Checked live through the PostgreSQL ODBC driver.
