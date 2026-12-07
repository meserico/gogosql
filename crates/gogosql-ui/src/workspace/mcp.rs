//! The built-in MCP server (Model Context Protocol, "Streamable HTTP" transport without
//! streaming): off by default, enabled in Preferences ▸ Assistant. It listens on 127.0.0.1 unless
//! the user allows other machines, answers only requests carrying the access token
//! (`Authorization: Bearer …`, the token lives in the system keychain), and refuses browser
//! origins other than localhost (DNS rebinding).
//!
//! Tools: `list_connections`, `list_objects`, `describe_table`, `run_query`. Reads run directly;
//! anything else is refused unless the preferences allow writes, and even then waits for the user
//! to approve it in the app. Every call goes to an activity log shown in the preferences.
//!
//! No HTTP framework: one listener thread, one short-lived thread per request, JSON-RPC 2.0 over
//! `POST /mcp` with `serde_json`.

use crate::i18n::t;
use crate::state::AppState;
use egui::RichText;
use gogosql_abstractions::McpSettings;
use gogosql_data::Session;
use parking_lot::Mutex;
use serde_json::Value as Json;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

/// The keychain name of the access token.
pub const TOKEN_SECRET: &str = "mcp.token";
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);
const LOG_LIMIT: usize = 200;

/// One line of the activity log.
#[derive(Clone)]
pub struct LogEntry {
    pub at: chrono::DateTime<chrono::Local>,
    pub peer: String,
    pub tool: String,
    pub detail: String,
    pub outcome: String,
}

/// A write waiting for the user's answer.
pub struct Approval {
    pub id: u64,
    pub connection: String,
    pub sql: String,
    reply: Sender<bool>,
}

struct Shared {
    sessions: Mutex<Vec<Arc<Session>>>,
    settings: Mutex<McpSettings>,
    token: Mutex<String>,
    log: Mutex<VecDeque<LogEntry>>,
    approvals: Mutex<Vec<Approval>>,
    next_id: AtomicU64,
    ctx: egui::Context,
    library: super::mcp_tools::Library,
}

struct Running {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    bind: (u16, bool),
    error: Option<String>,
}

static SERVER: Mutex<Option<Running>> = Mutex::new(None);

/// A fresh random access token.
pub fn new_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// The token in force (created and stored on first use).
pub fn token(state: &AppState) -> String {
    match state.stores.app_secret(TOKEN_SECRET) {
        Some(t) if !t.is_empty() => t,
        _ => {
            let t = new_token();
            let _ = state.stores.set_app_secret(TOKEN_SECRET, &t);
            t
        }
    }
}

/// Called every frame: starts, restarts or stops the server to follow the preferences, hands it
/// the open sessions and shows the approvals waiting.
pub fn frame(state: &mut AppState, ctx: &egui::Context) {
    let settings = state.settings.ext.mcp.clone();
    let mut guard = SERVER.lock();
    let bind = (settings.port, settings.allow_remote);
    if !settings.enabled() {
        if let Some(r) = guard.take() {
            r.stop.store(true, Ordering::SeqCst);
            reject_all(&r.shared);
        }
        return;
    }
    if guard.as_ref().is_some_and(|r| r.bind != bind)
        && let Some(r) = guard.take()
    {
        r.stop.store(true, Ordering::SeqCst);
        reject_all(&r.shared);
    }
    if guard.is_none() {
        *guard = Some(start(ctx, settings.clone(), token(state), &state.paths));
    }
    let Some(running) = guard.as_ref() else {
        return;
    };
    *running.shared.settings.lock() = settings;
    *running.shared.sessions.lock() = state.sessions();
    let shared = running.shared.clone();
    drop(guard);
    approvals_ui(ctx, &shared);
}

fn reject_all(shared: &Shared) {
    for a in shared.approvals.lock().drain(..) {
        let _ = a.reply.send(false);
    }
}

/// Whether the server runs, and the address or the error.
pub fn status() -> Option<Result<String, String>> {
    let guard = SERVER.lock();
    let r = guard.as_ref()?;
    Some(match &r.error {
        Some(e) => Err(e.clone()),
        None => Ok(format!(
            "http://{}:{}/mcp",
            if r.bind.1 { "0.0.0.0" } else { "127.0.0.1" },
            r.bind.0
        )),
    })
}

/// The activity log, newest first.
pub fn log() -> Vec<LogEntry> {
    SERVER
        .lock()
        .as_ref()
        .map(|r| r.shared.log.lock().iter().rev().cloned().collect())
        .unwrap_or_default()
}

/// Replaces the token of a running server (after "regenerate").
pub fn set_token(token: &str) {
    if let Some(r) = SERVER.lock().as_ref() {
        *r.shared.token.lock() = token.to_string();
    }
}

fn start(
    ctx: &egui::Context,
    settings: McpSettings,
    token: String,
    paths: &gogosql_core::AppPaths,
) -> Running {
    let bind = (settings.port, settings.allow_remote);
    let shared = Arc::new(Shared {
        sessions: Mutex::new(Vec::new()),
        settings: Mutex::new(settings),
        token: Mutex::new(token),
        log: Mutex::new(VecDeque::new()),
        approvals: Mutex::new(Vec::new()),
        next_id: AtomicU64::new(1),
        ctx: ctx.clone(),
        library: super::mcp_tools::Library::open(paths),
    });
    let stop = Arc::new(AtomicBool::new(false));
    let host = if bind.1 { "0.0.0.0" } else { "127.0.0.1" };
    let error = match TcpListener::bind((host, bind.0)) {
        Ok(listener) => {
            let _ = listener.set_nonblocking(true);
            let (shared, stop) = (shared.clone(), stop.clone());
            std::thread::Builder::new()
                .name("gogosql-mcp".into())
                .spawn(move || accept_loop(listener, shared, stop))
                .err()
                .map(|e| e.to_string())
        }
        Err(e) => Some(e.to_string()),
    };
    if let Some(e) = &error {
        tracing::warn!(target: "gogosql_ui", "The MCP server could not start: {e}");
    }
    Running {
        shared,
        stop,
        bind,
        error,
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                    let _ = handle(stream, &peer.to_string(), &shared);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

fn respond(stream: &mut TcpStream, status: &str, body: Option<&Json>) -> std::io::Result<()> {
    let text = body.map(|b| b.to_string()).unwrap_or_default();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    )?;
    stream.flush()
}

fn handle(mut stream: TcpStream, peer: &str, shared: &Shared) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut length = 0usize;
    let mut authorization = String::new();
    let mut origin = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let value = value.trim();
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => length = value.parse().unwrap_or(0),
                "authorization" => authorization = value.to_string(),
                "origin" => origin = value.to_ascii_lowercase(),
                _ => {}
            }
        }
    }
    let mut parts = request_line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if path != "/mcp" {
        return respond(&mut stream, "404 Not Found", None);
    }
    if !origin.is_empty()
        && ![
            "http://localhost",
            "http://127.0.0.1",
            "https://localhost",
            "https://127.0.0.1",
        ]
        .iter()
        .any(|o| origin == *o || origin.starts_with(&format!("{o}:")))
    {
        return respond(&mut stream, "403 Forbidden", None);
    }
    let expected = format!("Bearer {}", shared.token.lock());
    if !constant_time_eq(authorization.as_bytes(), expected.as_bytes()) {
        record(shared, peer, "-", "", "unauthorized");
        return respond(&mut stream, "401 Unauthorized", None);
    }
    if method != "POST" {
        return respond(&mut stream, "405 Method Not Allowed", None);
    }
    if length > 4 * 1024 * 1024 {
        return respond(&mut stream, "413 Payload Too Large", None);
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    let Ok(message) = serde_json::from_slice::<Json>(&body) else {
        let error = super::mcp_tools::parse_error();
        return respond(&mut stream, "400 Bad Request", Some(&error));
    };
    match message {
        Json::Array(batch) => {
            let answers: Vec<Json> = batch
                .iter()
                .filter_map(|m| super::mcp_tools::rpc(m, peer, shared))
                .collect();
            if answers.is_empty() {
                respond(&mut stream, "202 Accepted", None)
            } else {
                respond(&mut stream, "200 OK", Some(&Json::Array(answers)))
            }
        }
        m => match super::mcp_tools::rpc(&m, peer, shared) {
            Some(answer) => respond(&mut stream, "200 OK", Some(&answer)),
            None => respond(&mut stream, "202 Accepted", None),
        },
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn record(shared: &Shared, peer: &str, tool: &str, detail: &str, outcome: &str) {
    let mut log = shared.log.lock();
    log.push_back(LogEntry {
        at: chrono::Local::now(),
        peer: peer.to_string(),
        tool: tool.to_string(),
        detail: detail.chars().take(300).collect(),
        outcome: outcome.to_string(),
    });
    while log.len() > LOG_LIMIT {
        log.pop_front();
    }
    shared.ctx.request_repaint();
}

impl super::mcp_tools::McpHost for Shared {
    fn settings(&self) -> McpSettings {
        self.settings.lock().clone()
    }
    fn connections(&self) -> Vec<Json> {
        let settings = self.settings();
        self.sessions
            .lock()
            .iter()
            .filter(|s| super::mcp_tools::allowed(&settings, s.descriptor()))
            .map(|s| super::mcp_tools::session_json(s))
            .collect()
    }
    fn session(&self, key: &str) -> Result<Arc<Session>, String> {
        let settings = self.settings();
        let sessions = self.sessions.lock();
        let allowed: Vec<&Arc<Session>> = sessions
            .iter()
            .filter(|s| super::mcp_tools::allowed(&settings, s.descriptor()))
            .collect();
        allowed
            .iter()
            .find(|s| s.id().to_string() == key || s.descriptor().id.to_string() == key)
            .or_else(|| {
                allowed
                    .iter()
                    .find(|s| s.descriptor().display_name.eq_ignore_ascii_case(key))
            })
            .map(|s| (*s).clone())
            .ok_or_else(|| format!("No open connection '{key}'. Call list_connections."))
    }
    fn approve(&self, connection: &str, sql: &str) -> bool {
        let (tx, rx) = channel();
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.approvals.lock().push(Approval {
            id,
            connection: connection.to_string(),
            sql: sql.to_string(),
            reply: tx,
        });
        self.ctx.request_repaint();
        let approved = rx.recv_timeout(APPROVAL_TIMEOUT).unwrap_or(false);
        self.approvals.lock().retain(|a| a.id != id);
        approved
    }
    fn record(&self, peer: &str, tool: &str, detail: &str, outcome: &str) {
        record(self, peer, tool, detail, outcome);
    }
    fn library(&self) -> Option<&super::mcp_tools::Library> {
        Some(&self.library)
    }
    fn instructions(&self) -> &'static str {
        "GoGoSql database client. Use list_connections first; connection ids refer to \
         connections open in the app. Only the tools the user's MCP powers allow are listed; \
         anything that writes also needs the user's approval in the app."
    }
}

/// The writes waiting for approval, as windows in front of everything.
fn approvals_ui(ctx: &egui::Context, shared: &Shared) {
    let mut answers: Vec<(u64, bool)> = Vec::new();
    {
        let approvals = shared.approvals.lock();
        for a in approvals.iter() {
            egui::Window::new(t("Mcp_ApprovalTitle"))
                .id(egui::Id::unique(format!("mcp_approval_{}", a.id)))
                .collapsible(false)
                .resizable(true)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(crate::i18n::tf_strings(
                        "Mcp_ApprovalText",
                        std::slice::from_ref(&a.connection),
                    ));
                    egui::ScrollArea::vertical()
                        .max_height(240.0)
                        .show(ui, |ui| {
                            let mut sql = a.sql.clone();
                            crate::widgets::name_field(
                                ui.add(
                                    egui::TextEdit::multiline(&mut sql)
                                        .code_editor()
                                        .interactive(false)
                                        .desired_width(480.0),
                                ),
                                &t("A11y_SqlText"),
                            );
                        });
                    ui.horizontal(|ui| {
                        let approve = ui.button(RichText::new(t("Mcp_Approve")).strong());
                        if approve.clicked() {
                            answers.push((a.id, true));
                        }
                        if ui.button(t("Mcp_Reject")).clicked() {
                            answers.push((a.id, false));
                        }
                    });
                });
        }
    }
    if answers.is_empty() {
        return;
    }
    let mut approvals = shared.approvals.lock();
    for (id, yes) in answers {
        if let Some(pos) = approvals.iter().position(|a| a.id == id) {
            let a = approvals.remove(pos);
            let _ = a.reply.send(yes);
        }
    }
}

/// The preferences section (kept for the existing caller; the UI lives in `mcp_settings`).
pub fn preferences_ui(ui: &mut egui::Ui, state: &AppState, mcp: &mut McpSettings) {
    super::mcp_settings::mcp_settings_ui(ui, state, mcp);
}
