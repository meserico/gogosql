//! The MCP tools and the JSON-RPC dispatch, shared by the two transports: the HTTP server inside
//! the app (`mcp.rs`) and the headless `gogosql --mcp-stdio` mode (`mcp_stdio.rs`). Nothing here
//! touches the GUI: each transport supplies a [`McpHost`] that knows where sessions come from,
//! how a write is approved and where the activity log goes.
//!
//! Every tool declares the powers it needs ([`McpPowers`]); `tools/list` shows only the tools the
//! powers in force allow, and a call is checked again before it runs. SQL a tool runs goes
//! through [`gogosql_data::mcp_exec`], which classifies each statement and refuses what the
//! powers or the stored-procedure rule do not allow. The tools form a Command registry
//! ([`TOOLS`]) dispatched by name.

pub mod files;
mod ops;

use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, ConnectionEnvironment, McpPower, McpPowers,
    McpSettings, Value,
};
use gogosql_data::mcp_exec::{self, McpGrant};
use gogosql_data::{DriverResult, Session};
use serde_json::{Value as Json, json};
use std::sync::Arc;

pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// The stores the library tools read (work sessions, bookmarks, query history): the
/// application's own instances ([`crate::stores::Stores::library`]), never second ones over
/// the same files, so the tools see what the window wrote and a file the window could not read
/// stays guarded by the store that tried.
#[derive(Clone)]
pub struct Library {
    pub work: Arc<gogosql_persistence::WorkSessionStore>,
    pub bookmarks: Arc<gogosql_persistence::BookmarkStore>,
    pub history: Arc<gogosql_persistence::QueryHistoryStore>,
}

/// What a transport provides to the tools.
pub trait McpHost: Send + Sync {
    /// The settings in force (mode and powers, rows limit, allow-list).
    fn settings(&self) -> McpSettings;
    /// The connections offered by `list_connections`, already filtered by the allow-list.
    fn connections(&self) -> Vec<Json>;
    /// The session for a connection id or name, opening it if the transport does that; an
    /// opening stops with `cancel` (the call's deadline).
    fn session(&self, key: &str, cancel: &CancellationToken) -> Result<Arc<Session>, String>;
    /// Closes a connection the transport opened; the app leaves its own connections alone.
    fn disconnect(&self, _key: &str) -> Result<(), String> {
        Err("Connections open in the GoGoSql window are closed there.".into())
    }
    /// Asks the user to approve something that is not a read; `false` refuses it. The question
    /// is withdrawn (and refused) as soon as `cancel` is: the call's deadline passed or its
    /// client went away.
    fn approve(&self, connection: &str, sql: &str, cancel: &CancellationToken) -> bool;
    /// One line of the activity log.
    fn record(&self, peer: &str, tool: &str, detail: &str, outcome: &str);
    /// Whether statements carrying a password are kept out of the activity log (the
    /// "Don't keep statements with passwords" preference, the history's rule).
    fn skip_secrets(&self) -> bool {
        true
    }
    /// The text sent in `initialize`.
    fn instructions(&self) -> &'static str;
    /// Work sessions, bookmarks and history, where the transport has them.
    fn library(&self) -> Option<&Library> {
        None
    }
}

/// Whether the allow-list of the settings lets a connection through (an empty list allows all).
pub fn allowed(settings: &McpSettings, descriptor: &ConnectionDescriptor) -> bool {
    allowed_by_list(settings, Some(descriptor.id), &descriptor.display_name)
}

/// The one allow-list rule: an empty list allows all, otherwise an entry must name the
/// connection (case-insensitively) or carry its id.
fn allowed_by_list(settings: &McpSettings, id: Option<uuid::Uuid>, name: &str) -> bool {
    settings.allowed_connections.is_empty()
        || settings.allowed_connections.iter().any(|a| {
            let a = a.trim();
            (!name.is_empty() && a.eq_ignore_ascii_case(name))
                || id.is_some_and(|id| a == id.to_string())
        })
}

/// The `list_connections` entry of an open session.
pub fn session_json(s: &Session) -> Json {
    let d = s.descriptor();
    json!({
        "id": s.id().to_string(),
        "name": d.display_name,
        "engine": s.provider().id().to_string(),
        "environment": format!("{:?}", d.environment),
        "readOnly": d.is_read_only,
    })
}

/// One tool: its name, what it does, the powers it needs and its input schema.
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub powers: &'static [McpPower],
    /// `(name, JSON type, description, required)`.
    pub args: &'static [(&'static str, &'static str, &'static str, bool)],
}

impl Tool {
    pub fn needs(&self) -> McpPowers {
        McpPowers::of(self.powers)
    }
    fn schema(&self) -> Json {
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();
        for (name, kind, description, req) in self.args {
            let mut p = json!({"type": kind, "description": description});
            if *kind == "array" {
                p["items"] = json!({"type": "object"});
            }
            properties.insert((*name).into(), p);
            if *req {
                required.push(*name);
            }
        }
        json!({"type": "object", "properties": properties, "required": required})
    }
}

const CONN: (&str, &str, &str, bool) = (
    "connection",
    "string",
    "Connection id from list_connections (or its name)",
    true,
);
const SQL: (&str, &str, &str, bool) = ("sql", "string", "SQL text", true);
const TABLE: (&str, &str, &str, bool) = (
    "table",
    "string",
    "Table name, optionally schema-qualified",
    true,
);
const SCHEMA: (&str, &str, &str, bool) = ("schema", "string", "Schema name", false);
const APPLY: (&str, &str, &str, bool) = (
    "apply",
    "boolean",
    "false (default) returns the SQL and the powers it needs without running it",
    false,
);

use McpPower as P;

/// Every tool, in the order `tools/list` shows them.
pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_connections",
        description: "Lists the database connections GoGoSql offers.",
        powers: &[P::ReadMetadata],
        args: &[],
    },
    Tool {
        name: "connect",
        description: "Opens (or finds) a connection and describes it.",
        powers: &[P::ReadMetadata],
        args: &[CONN],
    },
    Tool {
        name: "disconnect",
        description: "Closes a connection this MCP server opened.",
        powers: &[P::ReadMetadata],
        args: &[CONN],
    },
    Tool {
        name: "browse",
        description: "The metadata tree: the roots of a connection, or the children of a node id.",
        powers: &[P::ReadMetadata],
        args: &[
            CONN,
            (
                "node",
                "string",
                "Node id from a previous browse; omit for the roots",
                false,
            ),
        ],
    },
    Tool {
        name: "list_objects",
        description: "Lists the tables and views of a connection, optionally in one schema and filtered by name.",
        powers: &[P::ReadMetadata],
        args: &[
            CONN,
            SCHEMA,
            (
                "filter",
                "string",
                "Case-insensitive substring of the name",
                false,
            ),
        ],
    },
    Tool {
        name: "describe_table",
        description: "Columns, primary key, indexes and foreign keys of a table.",
        powers: &[P::ReadMetadata],
        args: &[CONN, TABLE],
    },
    Tool {
        name: "object_ddl",
        description: "The CREATE script of an object (a table name or a node id from browse).",
        powers: &[P::ReadMetadata],
        args: &[
            CONN,
            ("table", "string", "Table name", false),
            ("node", "string", "Node id from browse", false),
        ],
    },
    Tool {
        name: "search_objects",
        description: "Finds objects whose name contains a text.",
        powers: &[P::ReadMetadata],
        args: &[CONN, ("text", "string", "Text to find", true)],
    },
    Tool {
        name: "search_data",
        description: "Finds rows of a table where any text column contains a text.",
        powers: &[P::ReadData],
        args: &[CONN, TABLE, ("text", "string", "Text to find", true)],
    },
    Tool {
        name: "run_query",
        description: "Runs SQL under the powers the user granted. Reads run in a read-only transaction; other statements need the matching power (and, in the app, approval). Results are paged with offset/limit.",
        powers: &[P::ReadData],
        args: &[
            CONN,
            SQL,
            ("offset", "integer", "Rows to skip in each result", false),
            (
                "limit",
                "integer",
                "Rows to return per result (capped by the preferences)",
                false,
            ),
        ],
    },
    Tool {
        name: "explain",
        description: "The execution plan of a statement (not run).",
        powers: &[P::ReadData],
        args: &[CONN, SQL],
    },
    Tool {
        name: "classify_sql",
        description: "Says which powers a SQL text needs and whether the current powers allow it, without running it.",
        powers: &[P::ReadMetadata],
        args: &[CONN, SQL],
    },
    Tool {
        name: "apply_ddl",
        description: "Table designer: previews DDL (the powers it needs) and, with apply=true, runs it.",
        powers: &[P::ReadMetadata],
        args: &[CONN, SQL, APPLY],
    },
    Tool {
        name: "edit_rows",
        description: "Grid edits through the app's grid writer: inserts, updates and deletes of a table's rows as bound statements in one transaction (each update/delete must touch exactly one row); previewed unless apply=true. Rows are found by the primary key given in `where`; with concurrency detection, an `original` object (the row as the client read it) makes a row changed by someone else since then a conflict instead of an overwrite.",
        powers: &[P::ReadData],
        args: &[
            CONN,
            TABLE,
            ("insert", "array", "Rows to insert: {column: value}", false),
            (
                "update",
                "array",
                "{where: {key column: value}, set: {column: value}, original?: {column: value as read}}",
                false,
            ),
            (
                "delete",
                "array",
                "{where: {key column: value}, original?: {column: value as read}} (or just the key object)",
                false,
            ),
            (
                "detectConcurrentChanges",
                "boolean",
                "Compare the other original values too (default true; needs `original`)",
                false,
            ),
            APPLY,
        ],
    },
    Tool {
        name: "export_query",
        description: "Runs a read and writes its rows to a CSV or JSON file on this computer.",
        powers: &[P::ReadData, P::Files],
        args: &[
            CONN,
            SQL,
            ("path", "string", "File to write", true),
            ("format", "string", "csv (default) or json", false),
        ],
    },
    Tool {
        name: "import_csv",
        description: "Imports a CSV file (first line = column names, mapped by name) into a table with the app's import service, in one transaction; previews the mapping and first rows unless apply=true.",
        powers: &[P::Files, P::Insert],
        args: &[
            CONN,
            TABLE,
            ("path", "string", "CSV file to read", true),
            (
                "mode",
                "string",
                "append (default) or replace (deletes every row first; needs DELETE)",
                false,
            ),
            (
                "upsertKeys",
                "string",
                "Comma-separated key columns: existing rows are updated (needs UPDATE)",
                false,
            ),
            APPLY,
        ],
    },
    Tool {
        name: "schema_compare",
        description: "Compares two schemas with the app's schema compare engine: tables (columns, keys, indexes, constraints), and on the same engine views, materialized views, procedures, functions, sequences and triggers; returns each difference and the sync script for the target (not run).",
        powers: &[P::ReadMetadata],
        args: &[
            ("source", "string", "Source connection", true),
            ("target", "string", "Target connection", true),
            SCHEMA,
            ("targetSchema", "string", "Schema on the target", false),
            (
                "includeDrops",
                "boolean",
                "Script DROPs for objects only in the target",
                false,
            ),
            (
                "showIdentical",
                "boolean",
                "List identical objects too",
                false,
            ),
            ("ddl", "boolean", "Include the DDL of both sides", false),
        ],
    },
    Tool {
        name: "data_compare",
        description: "Compares the rows of a table on two connections with the app's data compare engine (matched by key, numbers within a tolerance, columns ignored) and returns the counts, sample keys and the sync script that makes the target equal the source (not run).",
        powers: &[P::ReadData],
        args: &[
            ("source", "string", "Source connection", true),
            ("target", "string", "Target connection", true),
            TABLE,
            (
                "targetTable",
                "string",
                "Table on the target (default: the same name)",
                false,
            ),
            (
                "keys",
                "string",
                "Comma-separated key columns (default: the primary key)",
                false,
            ),
            (
                "tolerance",
                "number",
                "Numbers differing by at most this are equal (default 0: exact)",
                false,
            ),
            (
                "ignore",
                "string",
                "Comma-separated columns to leave out",
                false,
            ),
            ("inserts", "boolean", "Script INSERTs (default true)", false),
            ("updates", "boolean", "Script UPDATEs (default true)", false),
            (
                "deletes",
                "boolean",
                "Script DELETEs (default false)",
                false,
            ),
        ],
    },
    Tool {
        name: "transfer_table",
        description: "Copies a table's rows to another connection with the app's database copy (types translated between engines, batches); previews the mapping and preparing statements unless apply=true.",
        powers: &[P::ReadData, P::Insert],
        args: &[
            ("source", "string", "Source connection", true),
            ("target", "string", "Target connection", true),
            TABLE,
            (
                "targetTable",
                "string",
                "Target table (default: the same name)",
                false,
            ),
            (
                "mode",
                "string",
                "append (default), truncate (needs TRUNCATE), create (needs CREATE) or recreate (needs DROP and CREATE)",
                false,
            ),
            (
                "upsert",
                "boolean",
                "Update rows whose key exists (needs UPDATE and MERGE)",
                false,
            ),
            (
                "where",
                "string",
                "Filter on the source rows (a read)",
                false,
            ),
            APPLY,
        ],
    },
    Tool {
        name: "admin_view",
        description: "An administration view: variables, databaseSizes, tableSizes, locks, users, log, jobs, expensiveQueries, waits (locks, log and expensiveQueries also need the read-data power).",
        powers: &[P::ReadMetadata],
        args: &[CONN, ("view", "string", "One of the names above", true)],
    },
    Tool {
        name: "list_sessions",
        description: "The server's sessions (activity monitor).",
        powers: &[P::ReadMetadata],
        args: &[CONN],
    },
    Tool {
        name: "kill_session",
        description: "Ends another server session.",
        powers: &[P::Sessions],
        args: &[
            CONN,
            ("id", "string", "Session id from list_sessions", true),
        ],
    },
    Tool {
        name: "backup",
        description: "Backs a database up to a file (engine SQL or the engine's dump tool).",
        powers: &[P::BackupRestore],
        args: &[
            CONN,
            ("path", "string", "Backup file", true),
            (
                "database",
                "string",
                "Database (default: the connection's)",
                false,
            ),
            ("schemaOnly", "boolean", "Structure only", false),
            APPLY,
        ],
    },
    Tool {
        name: "restore",
        description: "Restores a database from a backup file.",
        powers: &[P::BackupRestore],
        args: &[
            CONN,
            ("path", "string", "Backup file", true),
            (
                "database",
                "string",
                "Database (default: the connection's)",
                false,
            ),
            APPLY,
        ],
    },
    Tool {
        name: "grant",
        description: "Grants or revokes privileges (users, roles and grants are listed by admin_view users).",
        powers: &[P::Security],
        args: &[
            CONN,
            ("privileges", "string", "Comma-separated privileges", true),
            (
                "object",
                "string",
                "Object, or empty for server/database-wide",
                false,
            ),
            ("grantee", "string", "User or role", true),
            ("revoke", "boolean", "Revoke instead of grant", false),
            APPLY,
        ],
    },
    Tool {
        name: "query_history",
        description: "The queries run in GoGoSql, newest first.",
        powers: &[P::ReadData],
        args: &[
            ("filter", "string", "Text to find", false),
            ("limit", "integer", "At most this many (default 50)", false),
        ],
    },
    Tool {
        name: "saved_queries",
        description: "Bookmarks (saved queries and script lines) and the built-in snippets.",
        powers: &[P::ReadMetadata],
        args: &[],
    },
    Tool {
        name: "work_sessions",
        description: "The saved work sessions (their connections and open documents).",
        powers: &[P::ReadMetadata],
        args: &[],
    },
    Tool {
        name: "er_diagram",
        description: "An entity-relationship diagram of a schema as SVG.",
        powers: &[P::ReadMetadata],
        args: &[CONN, SCHEMA],
    },
];

/// The tool of a name.
pub fn tool(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.name == name)
}

/// The tools the settings allow.
pub fn visible_tools(settings: &McpSettings) -> impl Iterator<Item = &'static Tool> {
    let powers = settings.powers();
    let on = settings.enabled();
    TOOLS
        .iter()
        .filter(move |t| on && powers.contains(t.needs()))
}

/// One JSON-RPC message; `None` for notifications.
pub fn rpc(
    message: &Json,
    peer: &str,
    host: &dyn McpHost,
    cancel: &CancellationToken,
) -> Option<Json> {
    let id = message.get("id").cloned()?;
    let method = message["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION),
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "gogosql", "version": env!("CARGO_PKG_VERSION")},
            "instructions": host.instructions(),
        })),
        "ping" => Ok(json!({})),
        "tools/list" => {
            let settings = host.settings();
            Ok(json!({"tools": visible_tools(&settings).map(|t| json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": t.schema(),
            })).collect::<Vec<_>>()}))
        }
        "tools/call" => {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            let args = &message["params"]["arguments"];
            let outcome = call_tool(name, args, peer, host, cancel);
            let (text, is_error) = match outcome {
                Ok(v) => (serde_json::to_string_pretty(&v).unwrap_or_default(), false),
                Err(e) => (e, true),
            };
            Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}))
        }
        _ => Err(json!({"code": -32601, "message": format!("Method not found: {method}")})),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    })
}

/// A message that is not JSON: the JSON-RPC parse error.
pub fn parse_error() -> Json {
    json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}})
}

/// The label of a power in the current language.
pub fn power_name(p: McpPower) -> String {
    let label = crate::i18n::t(p.key());
    match p.engine() {
        Some(g) => format!("{} – {label}", g.label()),
        None => label.to_string(),
    }
}

/// What one call works with: the host, the settings read once, the arguments, and the call's
/// own deadline, whose token every long operation is given.
pub struct Ctx<'a> {
    pub host: &'a dyn McpHost,
    pub settings: McpSettings,
    pub args: &'a Json,
    pub deadline: Deadline,
}

/// How long a tool may run before it is stopped. Every limit holds the session the user's
/// editor may share for no longer than this; long file and copy work gets more time.
pub fn time_limit(tool: &str) -> std::time::Duration {
    let seconds = match tool {
        "backup" | "restore" => 3600,
        "transfer_table" | "import_csv" | "export_query" | "data_compare" => 1800,
        _ => 300,
    };
    std::time::Duration::from_secs(seconds)
}

/// A token cancelled once `limit` has passed, or as soon as its parent is (the server stopped,
/// the client went away), unless the work ends first: dropping the deadline stops its watcher.
pub struct Deadline {
    token: CancellationToken,
    limit: std::time::Duration,
    state: Arc<(parking_lot::Mutex<DeadlineState>, parking_lot::Condvar)>,
}

#[derive(Default, PartialEq)]
enum DeadlineState {
    #[default]
    Running,
    Done,
    Expired,
}

impl Deadline {
    pub fn start(parent: &CancellationToken, limit: std::time::Duration) -> Self {
        let token = CancellationToken::child_of(parent);
        let state = Arc::new((
            parking_lot::Mutex::new(DeadlineState::Running),
            parking_lot::Condvar::new(),
        ));
        let (t, st) = (token.clone(), state.clone());
        // One waiter per call that sleeps on a condition variable: no polling, woken at once
        // when the call ends.
        let spawned = std::thread::Builder::new()
            .name("gogosql-mcp-deadline".into())
            .spawn(move || {
                let (lock, wake) = &*st;
                let mut state = lock.lock();
                let end = std::time::Instant::now() + limit;
                while *state == DeadlineState::Running {
                    if wake.wait_until(&mut state, end).timed_out() {
                        *state = DeadlineState::Expired;
                        drop(state);
                        t.cancel();
                        return;
                    }
                }
            });
        if spawned.is_err() {
            // Without a watcher the call still stops with the server.
            tracing::warn!(target: "gogosql_ui", "MCP: no thread for a call's deadline");
        }
        Self {
            token,
            limit,
            state,
        }
    }

    /// The token to hand to every operation of the call.
    pub fn token(&self) -> &CancellationToken {
        &self.token
    }

    /// The message for an operation that stopped, when the deadline or the server stopped it.
    pub fn stopped(&self, error: String) -> String {
        if *self.state.0.lock() == DeadlineState::Expired {
            format!("Stopped after {} seconds.", self.limit.as_secs())
        } else if self.token.is_cancelled() {
            "Stopped: the MCP server was stopped or the client went away.".into()
        } else {
            error
        }
    }
}

impl Drop for Deadline {
    fn drop(&mut self) {
        let (lock, wake) = &*self.state;
        let mut state = lock.lock();
        if *state == DeadlineState::Running {
            *state = DeadlineState::Done;
        }
        wake.notify_all();
    }
}

impl Ctx<'_> {
    pub fn arg(&self, k: &str) -> String {
        self.args[k].as_str().unwrap_or_default().trim().to_string()
    }
    pub fn flag(&self, k: &str) -> bool {
        self.args[k].as_bool().unwrap_or(false)
    }
    pub fn int(&self, k: &str) -> Option<usize> {
        self.args[k].as_u64().map(|n| n as usize)
    }
    pub fn grant(&self) -> McpGrant {
        McpGrant {
            powers: self.settings.powers(),
            allow_procedures: self.settings.allow_procedures,
        }
    }
    pub fn session(&self, key: &str) -> Result<Arc<Session>, String> {
        self.host.session(&self.arg(key), self.cancel())
    }
    /// The filter every tool that returns connection-scoped data from the library (history,
    /// bookmarks, work sessions) goes through: the allow-list of the settings in force
    /// (`--connection` included), or a connection the host offers by id.
    pub fn connection_filter(&self) -> impl Fn(Option<uuid::Uuid>, &str) -> bool + '_ {
        let offered: std::cell::OnceCell<Vec<String>> = std::cell::OnceCell::new();
        move |id, name| {
            allowed_by_list(&self.settings, id, name)
                || id.is_some_and(|id| {
                    let id = id.to_string();
                    offered
                        .get_or_init(|| {
                            self.host
                                .connections()
                                .iter()
                                .filter_map(|c| c["id"].as_str().map(str::to_string))
                                .collect()
                        })
                        .contains(&id)
                })
        }
    }
    /// Refuses unless every power in `needs` is granted.
    pub fn require(&self, needs: &[McpPower]) -> Result<(), String> {
        let missing: Vec<McpPower> = McpPowers::of(needs)
            .missing(self.settings.powers())
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(mcp_exec::refusal_text(
                &gogosql_sql::mcp_guard::Refusal::Missing(missing),
                power_name,
            ))
        }
    }
    /// Asks for approval of something that writes; refused on read-only connections.
    pub fn approve_write(&self, session: &Session, what: &str) -> Result<(), String> {
        let d = session.descriptor();
        if d.is_read_only {
            return Err("The connection is read-only.".into());
        }
        if !self
            .host
            .approve(&crate::workspace::connection_name(d), what, self.cancel())
        {
            return Err(if d.environment == ConnectionEnvironment::Production {
                "The user did not approve the statement on this Production connection.".into()
            } else {
                "The user did not approve the statement.".into()
            });
        }
        Ok(())
    }
    /// Asks for approval of a file the tool reads or writes on this machine, after
    /// [`files::FileRequest::check`]: the same window as a write, whatever the connection's
    /// read-only flag (the database is only read).
    pub fn approve_file(
        &self,
        session: &Session,
        file: &files::FileRequest,
        detail: &str,
    ) -> Result<(), String> {
        if self.host.approve(
            &crate::workspace::connection_name(session.descriptor()),
            &file.approval_text(detail),
            self.cancel(),
        ) {
            file.recheck()
        } else {
            Err("The user did not approve the file access.".into())
        }
    }
    /// [`Ctx::approve_write`] for a write that also touches a file: the file is checked again
    /// once approved.
    pub fn approve_file_write(
        &self,
        session: &Session,
        file: &files::FileRequest,
        detail: &str,
    ) -> Result<(), String> {
        self.approve_write(session, &file.approval_text(detail))?;
        file.recheck()
    }
    /// Classifies, checks, approves (when it writes) and runs SQL.
    pub fn run_sql(
        &self,
        session: &Session,
        sql: &str,
        max_rows: usize,
    ) -> Result<Vec<DriverResult>, String> {
        let req = mcp_exec::check(session, sql, self.grant())
            .map_err(|r| mcp_exec::refusal_text(&r, power_name))?;
        if req.writes() {
            self.approve_write(session, sql)?;
        }
        mcp_exec::run(session, sql, &req, max_rows, self.cancel())
            .map_err(|e| self.deadline.stopped(e.to_string()))
    }
    pub fn max_rows(&self) -> usize {
        self.settings.max_rows.max(1)
    }
    /// The call's token: cancelled by its deadline, by the server stopping or by the client
    /// going away.
    pub fn cancel(&self) -> &CancellationToken {
        self.deadline.token()
    }
    /// Fails with the deadline's message once the call was stopped: catalogue walks call it
    /// between steps, since the catalogue reads themselves take no token.
    pub fn checkpoint(&self) -> Result<(), String> {
        self.cancel()
            .check()
            .map_err(|e| self.deadline.stopped(e.to_string()))
    }
}

/// What the activity log shows in place of a statement carrying a password.
const SECRET_DETAIL: &str = "(a statement with a password, not logged)";

/// Runs one tool and records it in the activity log. `cancel` belongs to the transport (the
/// server's lifetime, the client's connection); the call adds its own deadline under it.
pub fn call_tool(
    name: &str,
    args: &Json,
    peer: &str,
    host: &dyn McpHost,
    cancel: &CancellationToken,
) -> Result<Json, String> {
    let ctx = Ctx {
        host,
        settings: host.settings(),
        args,
        deadline: Deadline::start(cancel, time_limit(name)),
    };
    let detail = match name {
        "run_query" | "explain" | "apply_ddl" | "classify_sql" => ctx.arg("sql"),
        "describe_table" | "search_data" | "edit_rows" => {
            format!("{} {}", ctx.arg("connection"), ctx.arg("table"))
        }
        // Every file tool logs the path it was given, read or write.
        "import_csv" => format!(
            "{} {} ← {}",
            ctx.arg("connection"),
            ctx.arg("table"),
            ctx.arg("path")
        ),
        "export_query" => format!("{} → {}", ctx.arg("sql"), ctx.arg("path")),
        "backup" | "restore" => format!("{} {}", ctx.arg("connection"), ctx.arg("path")),
        "schema_compare" | "data_compare" | "transfer_table" => {
            format!(
                "{} → {} {}",
                ctx.arg("source"),
                ctx.arg("target"),
                ctx.arg("table")
            )
        }
        _ => ctx.arg("connection"),
    };
    let outcome = match tool(name) {
        None => Err(format!("Unknown tool {name}")),
        Some(_) if !ctx.settings.enabled() => Err("The MCP server is disabled.".into()),
        Some(t) => ctx
            .require(t.powers)
            .and_then(|()| ops::dispatch(name, &ctx)),
    };
    // The history's rule: a statement with a password never reaches the log, in memory or on disk.
    let detail =
        gogosql_persistence::keep_statement(&detail, host.skip_secrets()).unwrap_or(SECRET_DETAIL);
    host.record(
        peer,
        name,
        detail,
        match &outcome {
            Ok(_) => "ok",
            Err(e) => e.as_str(),
        },
    );
    outcome
}

pub fn value_json(v: &Value) -> Json {
    match v {
        Value::Null => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::Int(n) => json!(n),
        Value::UInt(n) => json!(n),
        Value::Float(f) if f.is_finite() => json!(f),
        other => Json::String(other.to_string()),
    }
}

/// Results as JSON, `offset` rows skipped and `limit` kept per result set.
pub fn results_json(results: Vec<DriverResult>, offset: usize, limit: usize) -> Json {
    Json::Array(
        results
            .into_iter()
            .map(|r| match r {
                DriverResult::Rows { columns, rows, truncated, .. } => {
                    let total = rows.len();
                    json!({
                        "columns": columns.iter().map(|c| json!({"name": c.name, "type": c.engine_type_name})).collect::<Vec<_>>(),
                        "rows": rows.iter().skip(offset).take(limit).map(|r| r.iter().map(value_json).collect::<Vec<_>>()).collect::<Vec<_>>(),
                        "offset": offset,
                        "more": truncated || total > offset.saturating_add(limit),
                    })
                }
                DriverResult::Affected(n) => json!({"affectedRows": n}),
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::McpMode;

    fn with(mode: McpMode) -> McpSettings {
        let mut s = McpSettings::default();
        s.set_mode(mode);
        s
    }

    fn names(s: &McpSettings) -> Vec<&'static str> {
        visible_tools(s).map(|t| t.name).collect()
    }

    #[test]
    fn tools_follow_the_powers() {
        assert!(names(&with(McpMode::Disabled)).is_empty());
        let ro = names(&with(McpMode::ReadOnly));
        assert!(ro.contains(&"run_query") && ro.contains(&"describe_table"));
        for hidden in [
            "kill_session",
            "backup",
            "grant",
            "export_query",
            "import_csv",
            "transfer_table",
        ] {
            assert!(!ro.contains(&hidden), "{hidden}");
        }
        let rw = names(&with(McpMode::ReadWrite));
        assert!(rw.contains(&"transfer_table") && !rw.contains(&"backup"));
        assert_eq!(names(&with(McpMode::Administrator)).len(), TOOLS.len());
        let mut custom = with(McpMode::ReadOnly);
        custom.set_mode(McpMode::Custom);
        custom.custom_powers.set(McpPower::Sessions, true);
        assert!(names(&custom).contains(&"kill_session"));
    }

    #[test]
    fn every_tool_has_a_unique_name_and_a_schema() {
        let mut seen = std::collections::HashSet::new();
        for t in TOOLS {
            assert!(seen.insert(t.name), "{}", t.name);
            assert!(!t.powers.is_empty(), "{}", t.name);
            assert_eq!(t.schema()["type"], "object");
        }
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;

    #[test]
    fn a_deadline_cancels_its_token_and_names_the_limit() {
        let server = CancellationToken::new();
        let d = Deadline::start(&server, std::time::Duration::from_millis(20));
        let started = std::time::Instant::now();
        while !d.token().is_cancelled() && started.elapsed().as_secs() < 5 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(d.token().is_cancelled());
        assert!(d.stopped("x".into()).starts_with("Stopped after"));
        assert!(!server.is_cancelled(), "the server's token is the parent");
    }

    #[test]
    fn a_stopped_server_cancels_the_call_and_a_finished_call_never_expires() {
        let server = CancellationToken::new();
        let d = Deadline::start(&server, std::time::Duration::from_secs(60));
        assert_eq!(d.stopped("x".into()), "x");
        server.cancel();
        assert!(d.token().is_cancelled());
        assert!(d.stopped("x".into()).contains("server was stopped"));
    }
}
