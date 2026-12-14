//! `gogosql --mcp-stdio`: the MCP tools of the built-in server over stdin/stdout (newline
//! delimited JSON-RPC 2.0, the MCP "stdio" transport), without opening a window. The client
//! (Claude Code, Claude Desktop, an IDE) starts the process and talks to it through its pipes,
//! so no port is opened and no token is needed.
//!
//! Safety follows the preferences of the app (Preferences > Assistant > MCP server):
//! * the mode of the preferences decides the powers; `Disabled` (the default) refuses to start;
//! * powers that write are dropped unless the command line carries `--allow-writes` (nobody is
//!   there to approve a write), so the command line can narrow the powers, never widen them;
//! * the allow-list of the preferences limits the saved connections offered; `--connection NAME`
//!   (repeatable) narrows it further;
//! * a connection marked read-only stays read-only.
//!
//! Connections are the saved ones (passwords from the system keychain); each opens on first use
//! and closes when stdin ends. Logs go to stderr and the log file, never to stdout.

use super::mcp_tools::{self, McpHost};
use crate::stores::Stores;
use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, McpMode, McpPower, McpSettings,
};
use gogosql_data::{ConnectionManager, Session};
use parking_lot::Mutex;
use serde_json::{Value as Json, json};
use std::io::{BufRead, Write};
use std::sync::Arc;

/// The options of the command line.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StdioOptions {
    pub connections: Vec<String>,
    pub allow_writes: bool,
    pub max_rows: Option<usize>,
}

impl StdioOptions {
    /// Reads the arguments after `--mcp-stdio`.
    pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Self, String> {
        let mut options = Self::default();
        let mut args = args.into_iter();
        while let Some(a) = args.next() {
            match a.as_str() {
                "--mcp-stdio" => {}
                "--allow-writes" => options.allow_writes = true,
                "--connection" | "-c" => options
                    .connections
                    .push(args.next().ok_or("--connection needs a name")?),
                "--max-rows" => {
                    options.max_rows = Some(
                        args.next()
                            .and_then(|n| n.parse().ok())
                            .ok_or("--max-rows needs a number")?,
                    )
                }
                other => match other.split_once('=') {
                    Some(("--connection", v)) => options.connections.push(v.to_string()),
                    Some(("--max-rows", v)) => {
                        options.max_rows = Some(v.parse().map_err(|_| "--max-rows needs a number")?)
                    }
                    _ => return Err(format!("Unknown argument {other}")),
                },
            }
        }
        Ok(options)
    }

    /// The settings in force: the preferences, narrowed by the command line. The connections
    /// named on the command line are resolved against `saved`, so a name on one side and an id
    /// on the other still meet.
    pub fn effective(&self, prefs: &McpSettings, saved: &[ConnectionDescriptor]) -> McpSettings {
        let mut s = prefs.clone();
        if !self.allow_writes && s.enabled() {
            let powers = s.powers();
            s.mode = McpMode::Custom;
            s.custom_powers = gogosql_abstractions::McpPowers::of(
                &powers
                    .iter()
                    .filter(|p| !p.writes())
                    .collect::<Vec<McpPower>>(),
            );
        }
        if let Some(n) = self.max_rows {
            // Narrow only: the command line never raises the cap of the preferences.
            s.max_rows = n.clamp(1, prefs.max_rows.max(1));
        }
        if !self.connections.is_empty() {
            let named = McpSettings {
                allowed_connections: self.connections.clone(),
                ..McpSettings::default()
            };
            // Both lists must allow it: the command line cannot widen the preferences.
            s.allowed_connections = saved
                .iter()
                .filter(|d| mcp_tools::allowed(&named, d) && mcp_tools::allowed(prefs, d))
                .map(|d| d.id.to_string())
                .collect();
            if s.allowed_connections.is_empty() {
                // Nothing matches both: allow nothing rather than everything.
                s.allowed_connections = vec![String::from("\u{0}none")];
            }
        }
        s
    }
}

struct StdioHost {
    settings: McpSettings,
    library: mcp_tools::Library,
    saved: Vec<ConnectionDescriptor>,
    manager: ConnectionManager,
    open: Mutex<Vec<Arc<Session>>>,
    /// The history's "Don't keep statements with passwords" preference, for the log file.
    skip_secrets: bool,
}

impl StdioHost {
    fn offered(&self) -> impl Iterator<Item = &ConnectionDescriptor> {
        self.saved
            .iter()
            .filter(|d| mcp_tools::allowed(&self.settings, d))
    }
}

impl McpHost for StdioHost {
    fn settings(&self) -> McpSettings {
        self.settings.clone()
    }
    fn connections(&self) -> Vec<Json> {
        let open = self.open.lock();
        self.offered()
            .map(|d| {
                json!({
                    "id": d.id.to_string(),
                    "name": d.display_name,
                    "engine": d.provider_id.to_string(),
                    "environment": format!("{:?}", d.environment),
                    "readOnly": d.is_read_only,
                    "open": open.iter().any(|s| s.descriptor().id == d.id),
                })
            })
            .collect()
    }
    fn session(&self, key: &str, cancel: &CancellationToken) -> Result<Arc<Session>, String> {
        let descriptor = self
            .offered()
            .find(|d| d.id.to_string() == key)
            .or_else(|| {
                self.offered()
                    .find(|d| d.display_name.eq_ignore_ascii_case(key))
            })
            .cloned()
            .ok_or_else(|| format!("No connection '{key}'. Call list_connections."))?;
        let opened = |open: &[Arc<Session>]| {
            open.iter()
                .find(|s| s.descriptor().id == descriptor.id)
                .cloned()
        };
        if let Some(s) = opened(&self.open.lock()) {
            return Ok(s);
        }
        // Connected outside the lock and within the call's deadline: a server that never
        // answers stops this call only.
        let session = self
            .manager
            .connect(&descriptor, cancel)
            .map_err(|e| e.to_string())?;
        let mut open = self.open.lock();
        if let Some(s) = opened(&open) {
            session.close();
            return Ok(s);
        }
        open.push(session.clone());
        Ok(session)
    }
    fn disconnect(&self, key: &str) -> Result<(), String> {
        let mut open = self.open.lock();
        let pos = open
            .iter()
            .position(|s| {
                let d = s.descriptor();
                d.id.to_string() == key || d.display_name.eq_ignore_ascii_case(key)
            })
            .ok_or_else(|| format!("'{key}' is not open."))?;
        open.remove(pos).close();
        Ok(())
    }
    fn library(&self) -> Option<&mcp_tools::Library> {
        Some(&self.library)
    }
    fn approve(&self, connection: &str, _sql: &str, _cancel: &CancellationToken) -> bool {
        // Writes reach here only when both the preferences and `--allow-writes` allow them:
        // starting the server with that flag is the approval.
        tracing::info!(target: "gogosql_ui", "MCP (stdio) write on {connection}");
        true
    }
    fn record(&self, peer: &str, tool: &str, detail: &str, outcome: &str) {
        let detail: String = detail.chars().take(300).collect();
        tracing::info!(target: "gogosql_ui", "MCP {peer} {tool} {detail:?} -> {outcome}");
    }
    fn skip_secrets(&self) -> bool {
        self.skip_secrets
    }
    fn instructions(&self) -> &'static str {
        "GoGoSql database client. Use list_connections first: it lists the saved connections \
         you may use, each opened on first use. Only the tools the user's MCP powers allow are \
         listed; statements needing other powers are refused with the missing power named."
    }
}

/// Answers the messages of `input` on `output` until the input ends.
pub fn serve(
    host: &dyn McpHost,
    input: impl BufRead,
    mut output: impl Write,
) -> std::io::Result<()> {
    // The calls stop when the process does; each call also has its own deadline. A closed
    // input is not a cancellation: a client may send its requests and close the pipe at once.
    let cancel = CancellationToken::new();
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Json>(&line) {
            Err(_) => Some(mcp_tools::parse_error()),
            Ok(Json::Array(batch)) => {
                let answers: Vec<Json> = batch
                    .iter()
                    .filter_map(|m| mcp_tools::rpc(m, "stdio", host, &cancel))
                    .collect();
                (!answers.is_empty()).then_some(Json::Array(answers))
            }
            Ok(m) => mcp_tools::rpc(&m, "stdio", host, &cancel),
        };
        if let Some(answer) = answer {
            writeln!(output, "{answer}")?;
            output.flush()?;
        }
    }
    Ok(())
}

/// Runs the stdio server; returns the process exit code.
pub fn run(args: Vec<String>) -> i32 {
    let options = match StdioOptions::parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("gogosql --mcp-stdio: {e}");
            eprintln!(
                "usage: gogosql --mcp-stdio [--connection NAME]... [--allow-writes] [--max-rows N]"
            );
            return 2;
        }
    };
    let paths = crate::stores::app_paths();
    let _ = paths.ensure_created();
    let _logging = gogosql_core::init_logging(&paths);
    let registry = gogosql_providers::registry();
    let stores = Stores::open(&paths, registry.clone());
    let saved = match stores.load_connections() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("gogosql --mcp-stdio: the saved connections could not be read: {e}");
            return 1;
        }
    };
    let settings = options.effective(&stores.current_settings().ext.mcp, &saved);
    if !settings.enabled() {
        eprintln!(
            "gogosql --mcp-stdio: the MCP server is disabled. Choose a mode in Preferences > MCP server."
        );
        return 1;
    }
    let host = StdioHost {
        settings,
        library: stores.library(),
        saved,
        manager: ConnectionManager::new(registry),
        open: Mutex::new(Vec::new()),
        skip_secrets: stores.current_settings().ext.history_skip_secrets,
    };
    tracing::info!(target: "gogosql_ui", "MCP stdio server started");
    let result = serve(&host, std::io::stdin().lock(), std::io::stdout().lock());
    for s in host.open.lock().drain(..) {
        s.close();
    }
    stores.shutdown();
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("gogosql --mcp-stdio: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;
    impl McpHost for Fake {
        fn settings(&self) -> McpSettings {
            let mut s = McpSettings::default();
            s.set_mode(McpMode::ReadOnly);
            s
        }
        fn connections(&self) -> Vec<Json> {
            vec![json!({"name": "a"})]
        }
        fn session(&self, key: &str, _: &CancellationToken) -> Result<Arc<Session>, String> {
            Err(format!("No connection '{key}'"))
        }
        fn approve(&self, _: &str, _: &str, _: &CancellationToken) -> bool {
            false
        }
        fn record(&self, _: &str, _: &str, _: &str, _: &str) {}
        fn instructions(&self) -> &'static str {
            "test"
        }
    }

    /// Keeps what reaches the log.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);
    impl McpHost for Recorder {
        fn settings(&self) -> McpSettings {
            Fake.settings()
        }
        fn connections(&self) -> Vec<Json> {
            Vec::new()
        }
        fn session(&self, key: &str, c: &CancellationToken) -> Result<Arc<Session>, String> {
            Fake.session(key, c)
        }
        fn approve(&self, _: &str, _: &str, _: &CancellationToken) -> bool {
            false
        }
        fn record(&self, _: &str, _: &str, detail: &str, _: &str) {
            self.0.lock().push(detail.to_string());
        }
        fn instructions(&self) -> &'static str {
            "test"
        }
    }

    #[test]
    fn a_statement_with_a_password_never_reaches_the_log() {
        let host = Recorder::default();
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"run_query","arguments":{"connection":"x","sql":"ALTER USER app PASSWORD 'S3cret!'"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"run_query","arguments":{"connection":"x","sql":"SELECT 1"}}}"#,
            "\n",
        );
        serve(&host, input.as_bytes(), &mut Vec::new()).unwrap();
        let log = host.0.lock();
        assert_eq!(log.len(), 2);
        assert!(!log[0].contains("S3cret"), "{}", log[0]);
        assert_eq!(log[1], "SELECT 1");
    }

    #[test]
    fn serves_newline_delimited_json_rpc() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_connections","arguments":{}}}"#,
            "\n",
            "not json\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"run_query","arguments":{"connection":"x","sql":"select 1"}}}"#,
            "\n",
        );
        let mut out = Vec::new();
        serve(&Fake, input.as_bytes(), &mut out).unwrap();
        let lines: Vec<Json> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["result"]["serverInfo"]["name"], "gogosql");
        assert!(
            lines[1]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("\"a\"")
        );
        assert_eq!(lines[2]["error"]["code"], -32700);
        assert_eq!(lines[3]["result"]["isError"], true);
    }

    #[test]
    fn command_line_cannot_widen_the_preferences() {
        let o = StdioOptions::parse(
            [
                "--mcp-stdio",
                "--connection",
                "Prod",
                "--allow-writes",
                "--max-rows=10",
            ]
            .map(String::from),
        )
        .unwrap();
        let descriptor = |name: &str| ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: name.into(),
            provider_id: gogosql_abstractions::ProviderId::new("sqlite"),
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        let saved = vec![descriptor("Prod"), descriptor("Dev")];
        let prod_id = saved[0].id.to_string();
        let prefs = McpSettings::default();
        let s = o.effective(&prefs, &saved);
        assert!(!s.enabled(), "a disabled server stays disabled");
        assert_eq!(s.max_rows, 10);
        assert_eq!(s.allowed_connections, vec![prod_id.clone()]);
        // A name on the command line meets an id in the preferences.
        let by_id = McpSettings {
            allowed_connections: vec![prod_id.clone()],
            ..McpSettings::default()
        };
        assert_eq!(
            o.effective(&by_id, &saved).allowed_connections,
            vec![prod_id]
        );
        let mut prefs = McpSettings {
            allowed_connections: vec!["Dev".into()],
            ..McpSettings::default()
        };
        prefs.set_mode(McpMode::ReadWrite);
        let s = o.effective(&prefs, &saved);
        assert_eq!(s.powers(), McpMode::ReadWrite.preset());
        let no_writes = StdioOptions::default().effective(&prefs, &saved);
        assert!(
            !no_writes.powers().can_write(),
            "no --allow-writes, no write powers"
        );
        assert!(no_writes.powers().has(McpPower::ReadData));
        assert!(
            !s.allowed_connections
                .iter()
                .any(|c| c == "Prod" || c == "Dev")
        );
        assert!(StdioOptions::parse(["--bogus".to_string()]).is_err());
        let huge = StdioOptions {
            max_rows: Some(100_000_000),
            ..StdioOptions::default()
        };
        assert_eq!(huge.effective(&prefs, &saved).max_rows, prefs.max_rows);
    }
}
