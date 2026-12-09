//! The built-in MCP server (Model Context Protocol, "Streamable HTTP" transport without
//! streaming): off by default, enabled in Preferences ▸ Assistant. It listens on 127.0.0.1 unless
//! the user allows other machines, answers only requests carrying the access token
//! (`Authorization: Bearer …`, the token lives in the system keychain), and refuses browser
//! origins other than localhost (DNS rebinding).
//!
//! The tools (see [`super::mcp_tools`]) are offered according to the powers granted in the
//! preferences: SQL is classified and refused when it needs a power the user has not granted,
//! reads run in a rolled-back read-only transaction, and anything that writes waits for the user
//! to approve it in the app. Every call goes to an activity log shown in the preferences.
//!
//! No HTTP framework: one listener thread, one short-lived thread per request (at most
//! [`MAX_HANDLERS`] at once), JSON-RPC 2.0 over `POST /mcp` with `serde_json`. Headers are read
//! within [`HEADER_LIMIT`] bytes and every request within [`REQUEST_DEADLINE`].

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
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

/// The keychain name of the access token.
pub const TOKEN_SECRET: &str = "mcp.token";
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);
const LOG_LIMIT: usize = 200;
/// Requests handled at once; more are answered "503" at once.
const MAX_HANDLERS: usize = 32;
/// The request line and headers together, before the token is checked.
const HEADER_LIMIT: u64 = 16 * 1024;
/// The longest a request may take to arrive, headers and body.
const REQUEST_DEADLINE: Duration = Duration::from_secs(30);
/// How often a server that failed to bind tries again.
const RETRY_EVERY: Duration = Duration::from_secs(1);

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
    /// The server's lifetime: cancelled on stop, it stops every call still running.
    cancel: gogosql_abstractions::CancellationToken,
    /// The history's "Don't keep statements with passwords" preference, for the log.
    skip_secrets: AtomicBool,
    /// Bumped on every new log line: the preferences rebuild their lines only then.
    log_revision: AtomicU64,
}

struct Running {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    bind: (u16, bool),
    error: Option<String>,
    /// The accept thread: joined on stop, so its listener is gone before a new bind.
    thread: Option<std::thread::JoinHandle<()>>,
    /// When a failed bind is tried again.
    retry_at: Option<std::time::Instant>,
    /// What the server was last handed: the settings, and the session list's revision.
    pushed: Option<(McpSettings, u64, u64)>,
}

impl Running {
    /// Stops the server and waits for the listener to close (the accept loop polls every
    /// 100 ms), so the port is free for the next bind.
    fn shut_down(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.shared.cancel.cancel();
        reject_all(&self.shared);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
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

/// How often a failed keychain read is tried again.
const TOKEN_RETRY_EVERY: Duration = Duration::from_secs(10);

/// **State** (GoF) of what the server needs before it can listen: the token from the keychain
/// and the library stores, both prepared off the UI thread once per enabling.
enum Boot {
    Idle,
    Loading(Receiver<Result<(String, super::mcp_tools::Library), String>>),
    Failed {
        error: String,
        retry_at: std::time::Instant,
    },
}

static BOOT: Mutex<Boot> = Mutex::new(Boot::Idle);

/// A keychain failure about the token, with its code and the keychain's own message.
fn token_error(key: &str, e: &dyn std::fmt::Display) -> String {
    crate::results::file_io::error_text(&gogosql_abstractions::GgsError::detailed(
        gogosql_abstractions::ErrorDetail::new(key)
            .code("GGS-MCP-0003")
            .technical(e.to_string()),
    ))
}

/// Reads the stored token, creating and storing one only when the keychain says there is none.
/// A failed read is an error, never a reason to replace the token the clients hold.
fn load_token(secrets: &crate::stores::AppSecrets) -> Result<String, String> {
    match secrets.read(TOKEN_SECRET) {
        Ok(Some(t)) if !t.is_empty() => Ok(t),
        Ok(_) => {
            let t = new_token();
            secrets
                .write(TOKEN_SECRET, &t)
                .map_err(|e| token_error("Mcp_TokenStoreFailed", &e))?;
            Ok(t)
        }
        Err(e) => Err(token_error("Mcp_TokenReadFailed", &e)),
    }
}

/// Advances the boot; returns the token and library once they are ready.
fn boot(state: &AppState, ctx: &egui::Context) -> Option<(String, super::mcp_tools::Library)> {
    let mut boot = BOOT.lock();
    let now = std::time::Instant::now();
    match &*boot {
        Boot::Idle => {}
        Boot::Failed { retry_at, .. } if now < *retry_at => {
            ctx.request_repaint_after(retry_at.saturating_duration_since(now));
            return None;
        }
        Boot::Failed { .. } => {}
        Boot::Loading(rx) => {
            return match rx.try_recv() {
                Ok(Ok(ready)) => {
                    *boot = Boot::Idle;
                    Some(ready)
                }
                Ok(Err(error)) => {
                    tracing::warn!(target: "gogosql_ui", "MCP token: {error}");
                    *boot = Boot::Failed {
                        error,
                        retry_at: now + TOKEN_RETRY_EVERY,
                    };
                    ctx.request_repaint_after(TOKEN_RETRY_EVERY);
                    None
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                    None
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    *boot = Boot::Idle;
                    None
                }
            };
        }
    }
    let (tx, rx) = channel();
    let secrets = state.stores.app_secrets();
    let library = state.stores.library();
    let ctx = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("gogosql-mcp-boot".into())
        .spawn(move || {
            let ready = load_token(&secrets).map(|t| (t, library));
            let _ = tx.send(ready);
            ctx.request_repaint();
        });
    *boot = match spawned {
        Ok(_) => Boot::Loading(rx),
        Err(e) => Boot::Failed {
            error: e.to_string(),
            retry_at: now + TOKEN_RETRY_EVERY,
        },
    };
    None
}

/// The token of the running server: what "Copy access token" copies, so it is always the one
/// the clients must send.
pub fn current_token() -> Option<String> {
    SERVER
        .lock()
        .as_ref()
        .map(|r| r.shared.token.lock().clone())
}

/// Called every frame: starts, restarts or stops the server to follow the preferences, hands it
/// the open sessions and shows the approvals waiting.
pub fn frame(state: &mut AppState, ctx: &egui::Context) {
    let settings = &state.settings.ext.mcp;
    let mut guard = SERVER.lock();
    let bind = (settings.port, settings.allow_remote);
    if !settings.enabled() {
        if let Some(r) = guard.take() {
            r.shut_down();
        }
        *BOOT.lock() = Boot::Idle;
        return;
    }
    let now = std::time::Instant::now();
    let restart = guard
        .as_ref()
        .is_some_and(|r| r.bind != bind || r.retry_at.is_some_and(|at| now >= at));
    if restart && let Some(r) = guard.take() {
        // A retry reuses the token and the stores: no keychain call, nothing reopened.
        let ready = (r.shared.token.lock().clone(), r.shared.library.clone());
        r.shut_down();
        *guard = Some(start(ctx, settings.clone(), ready));
    }
    if guard.is_none() {
        drop(guard);
        let Some(ready) = boot(state, ctx) else {
            return;
        };
        guard = SERVER.lock();
        *guard = Some(start(ctx, settings.clone(), ready));
    }
    let Some(running) = guard.as_mut() else {
        return;
    };
    if let Some(at) = running.retry_at {
        ctx.request_repaint_after(at.saturating_duration_since(now));
    }
    // Settings and sessions are handed over only when they change, not every frame.
    let fingerprint = state.sessions_key();
    let changed = running
        .pushed
        .as_ref()
        .is_none_or(|(s, rev, closing)| s != settings || (*rev, *closing) != fingerprint);
    if changed {
        *running.shared.settings.lock() = settings.clone();
        *running.shared.sessions.lock() = state.sessions().to_vec();
        running.pushed = Some((settings.clone(), fingerprint.0, fingerprint.1));
    }
    running
        .shared
        .skip_secrets
        .store(state.settings.ext.history_skip_secrets, Ordering::Relaxed);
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
    let Some(r) = guard.as_ref() else {
        return match &*BOOT.lock() {
            Boot::Failed { error, .. } => Some(Err(error.clone())),
            _ => None,
        };
    };
    Some(match &r.error {
        Some(e) => Err(e.clone()),
        None => Ok(format!(
            "http://{}:{}/mcp",
            if r.bind.1 { "0.0.0.0" } else { "127.0.0.1" },
            r.bind.0
        )),
    })
}

/// A number that changes whenever the activity log does (and with each server start).
pub fn log_revision() -> (usize, u64) {
    SERVER.lock().as_ref().map_or((0, 0), |r| {
        (
            Arc::as_ptr(&r.shared) as usize,
            r.shared.log_revision.load(Ordering::SeqCst),
        )
    })
}

/// How many lines the activity log holds.
pub fn log_len() -> usize {
    SERVER
        .lock()
        .as_ref()
        .map_or(0, |r| r.shared.log.lock().len())
}

/// Visits the newest `limit` lines of the activity log, newest first, without copying them.
pub fn visit_log(limit: usize, mut visit: impl FnMut(&LogEntry)) {
    let shared = match SERVER.lock().as_ref() {
        Some(r) => r.shared.clone(),
        None => return,
    };
    for e in shared.log.lock().iter().rev().take(limit) {
        visit(e);
    }
}

/// "New token": a regeneration writing the keychain off the UI thread, then its outcome.
enum Regeneration {
    Idle,
    Writing(Receiver<Result<String, String>>),
    Done(Result<(), String>),
}

static REGENERATION: Mutex<Regeneration> = Mutex::new(Regeneration::Idle);

/// Starts "New token": a fresh token is written to the keychain on a background thread. The
/// running server switches to it only once the write succeeded ([`token_regeneration`]); on a
/// failure it keeps the old one, which is still the stored one.
pub fn regenerate_token(state: &AppState, ctx: &egui::Context) {
    let mut regen = REGENERATION.lock();
    if matches!(*regen, Regeneration::Writing(_)) {
        return;
    }
    let (tx, rx) = channel();
    let secrets = state.stores.app_secrets();
    let ctx = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("gogosql-mcp-token".into())
        .spawn(move || {
            let fresh = new_token();
            let stored = secrets
                .write(TOKEN_SECRET, &fresh)
                .map(|()| fresh)
                .map_err(|e| token_error("Mcp_TokenReplaceFailed", &e));
            let _ = tx.send(stored);
            ctx.request_repaint();
        });
    *regen = match spawned {
        Ok(_) => Regeneration::Writing(rx),
        Err(e) => Regeneration::Done(Err(token_error("Mcp_TokenReplaceFailed", &e))),
    };
}

/// Picks up a regeneration: `None` while nothing was asked, `Some(None)` while the keychain is
/// written, then the outcome (kept until the next regeneration). A stored token replaces the
/// running server's; a server still booting is sent back to read the keychain again, so it
/// never starts with the token it read before the write.
pub fn token_regeneration() -> Option<Option<Result<(), String>>> {
    let mut regen = REGENERATION.lock();
    if let Regeneration::Writing(rx) = &*regen {
        let outcome = match rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return Some(None),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(token_error(
                "Mcp_TokenReplaceFailed",
                &"the keychain thread stopped",
            )),
            Ok(Err(e)) => Err(e),
            Ok(Ok(token)) => {
                install_token(&token);
                Ok(())
            }
        };
        *regen = Regeneration::Done(outcome);
    }
    match &*regen {
        Regeneration::Idle => None,
        Regeneration::Writing(_) => Some(None),
        Regeneration::Done(r) => Some(Some(r.clone())),
    }
}

/// Puts a token that is already stored in force.
fn install_token(token: &str) {
    if let Some(r) = SERVER.lock().as_ref() {
        *r.shared.token.lock() = token.to_string();
        return;
    }
    let mut boot = BOOT.lock();
    if matches!(*boot, Boot::Loading(_)) {
        *boot = Boot::Idle;
    }
}

fn start(
    ctx: &egui::Context,
    settings: McpSettings,
    (token, library): (String, super::mcp_tools::Library),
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
        library,
        cancel: gogosql_abstractions::CancellationToken::new(),
        skip_secrets: AtomicBool::new(true),
        log_revision: AtomicU64::new(0),
    });
    let stop = Arc::new(AtomicBool::new(false));
    let host = if bind.1 { "0.0.0.0" } else { "127.0.0.1" };
    let mut thread = None;
    let mut retry_at = None;
    let error = match TcpListener::bind((host, bind.0)) {
        Ok(listener) => {
            let _ = listener.set_nonblocking(true);
            let (shared, stop) = (shared.clone(), stop.clone());
            match std::thread::Builder::new()
                .name("gogosql-mcp".into())
                .spawn(move || accept_loop(listener, shared, stop))
            {
                Ok(t) => {
                    thread = Some(t);
                    None
                }
                Err(e) => Some(e.to_string()),
            }
        }
        Err(e) => {
            // The port may still be held for a moment (another program, or a socket being
            // released): try again shortly instead of staying down.
            if e.kind() == std::io::ErrorKind::AddrInUse {
                retry_at = Some(std::time::Instant::now() + RETRY_EVERY);
            }
            Some(e.to_string())
        }
    };
    if let Some(e) = &error {
        tracing::warn!(target: "gogosql_ui", "The MCP server could not start: {e}");
    }
    Running {
        shared,
        stop,
        bind,
        error,
        thread,
        retry_at,
        pushed: None,
    }
}

/// Counts a running handler; the count drops when it ends, whatever way.
struct HandlerSlot(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for HandlerSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>, stop: Arc<AtomicBool>) {
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((mut stream, peer)) => {
                let _ = stream.set_nonblocking(false);
                if active.fetch_add(1, Ordering::SeqCst) >= MAX_HANDLERS {
                    active.fetch_sub(1, Ordering::SeqCst);
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                    let _ = respond(&mut stream, "503 Service Unavailable", None);
                    continue;
                }
                let slot = HandlerSlot(active.clone());
                let shared = shared.clone();
                let spawned = std::thread::Builder::new()
                    .name("gogosql-mcp-request".into())
                    .spawn(move || {
                        let _slot = slot;
                        let _ = stream.set_write_timeout(Some(REQUEST_DEADLINE));
                        let _ = handle(stream, &peer.to_string(), &shared);
                    });
                if spawned.is_err() {
                    tracing::warn!(target: "gogosql_ui", "MCP: no thread for a request");
                }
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

/// A request stream that gives up once the request's deadline has passed: each read waits at
/// most what is left, so a client trickling bytes cannot hold a handler for long.
struct Deadline {
    stream: TcpStream,
    until: std::time::Instant,
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self
            .until
            .saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

fn handle(mut stream: TcpStream, peer: &str, shared: &Shared) -> std::io::Result<()> {
    let source = Deadline {
        stream: stream.try_clone()?,
        until: std::time::Instant::now() + REQUEST_DEADLINE,
    };
    // The headers come through a bounded reader: no line or header block grows past the limit.
    let mut reader = BufReader::new(source).take(HEADER_LIMIT);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut length = 0usize;
    let mut authorization = String::new();
    let mut origin = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            if reader.limit() == 0 {
                return respond(&mut stream, "431 Request Header Fields Too Large", None);
            }
            break;
        }
        if line.trim().is_empty() {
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
    reader.set_limit(length as u64);
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    let Ok(message) = serde_json::from_slice::<Json>(&body) else {
        let error = super::mcp_tools::parse_error();
        return respond(&mut stream, "400 Bad Request", Some(&error));
    };
    // The calls of this request stop with the server, or when the client hangs up.
    let watch = ClientWatch::start(&stream, &shared.cancel);
    let cancel = watch.token();
    match message {
        Json::Array(batch) => {
            let answers: Vec<Json> = batch
                .iter()
                .filter_map(|m| super::mcp_tools::rpc(m, peer, shared, cancel))
                .collect();
            if answers.is_empty() {
                respond(&mut stream, "202 Accepted", None)
            } else {
                respond(&mut stream, "200 OK", Some(&Json::Array(answers)))
            }
        }
        m => match super::mcp_tools::rpc(&m, peer, shared, cancel) {
            Some(answer) => respond(&mut stream, "200 OK", Some(&answer)),
            None => respond(&mut stream, "202 Accepted", None),
        },
    }
}

/// Watches a request's connection while its calls run: when the client closes it, the
/// request's token is cancelled, so the calls stop instead of holding the user's session for a
/// client that is gone. Dropping the watch stops it.
struct ClientWatch {
    token: gogosql_abstractions::CancellationToken,
    done: Arc<AtomicBool>,
}

impl ClientWatch {
    fn start(stream: &TcpStream, server: &gogosql_abstractions::CancellationToken) -> Self {
        let token = gogosql_abstractions::CancellationToken::child_of(server);
        let done = Arc::new(AtomicBool::new(false));
        if let Ok(probe) = stream.try_clone() {
            let (t, d) = (token.clone(), done.clone());
            let _ = std::thread::Builder::new()
                .name("gogosql-mcp-watch".into())
                .spawn(move || {
                    let _ = probe.set_read_timeout(Some(Duration::from_millis(250)));
                    let mut byte = [0u8; 1];
                    while !d.load(Ordering::SeqCst) {
                        match probe.peek(&mut byte) {
                            Ok(0) => {
                                t.cancel();
                                return;
                            }
                            // Bytes after the request (a pipelined one): nothing to judge.
                            Ok(_) => std::thread::sleep(Duration::from_millis(250)),
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    std::io::ErrorKind::WouldBlock
                                        | std::io::ErrorKind::TimedOut
                                        | std::io::ErrorKind::Interrupted
                                ) => {}
                            Err(_) => {
                                t.cancel();
                                return;
                            }
                        }
                    }
                });
        }
        Self { token, done }
    }

    fn token(&self) -> &gogosql_abstractions::CancellationToken {
        &self.token
    }
}

impl Drop for ClientWatch {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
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
    shared.log_revision.fetch_add(1, Ordering::SeqCst);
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
    fn session(
        &self,
        key: &str,
        _cancel: &gogosql_abstractions::CancellationToken,
    ) -> Result<Arc<Session>, String> {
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
    fn approve(
        &self,
        connection: &str,
        sql: &str,
        cancel: &gogosql_abstractions::CancellationToken,
    ) -> bool {
        wait_for_approval(self, connection, sql, cancel, APPROVAL_TIMEOUT)
    }
    fn record(&self, peer: &str, tool: &str, detail: &str, outcome: &str) {
        record(self, peer, tool, detail, outcome);
    }
    fn skip_secrets(&self) -> bool {
        self.skip_secrets.load(Ordering::Relaxed)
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

/// Queues an approval and waits for the user's answer, `limit` at most. The wait checks the
/// call's token every [`APPROVAL_POLL`]: once the call is stopped (its deadline, the client gone,
/// the server stopped) the question leaves the screen and counts as refused.
fn wait_for_approval(
    shared: &Shared,
    connection: &str,
    sql: &str,
    cancel: &gogosql_abstractions::CancellationToken,
    limit: Duration,
) -> bool {
    let (tx, rx) = channel();
    let id = shared.next_id.fetch_add(1, Ordering::SeqCst);
    shared.approvals.lock().push(Approval {
        id,
        connection: connection.to_string(),
        sql: sql.to_string(),
        reply: tx,
    });
    shared.ctx.request_repaint();
    let end = std::time::Instant::now() + limit;
    let approved = loop {
        if cancel.is_cancelled() {
            break false;
        }
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break false;
        }
        match rx.recv_timeout(left.min(APPROVAL_POLL)) {
            Ok(answer) => break answer,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break false,
        }
    };
    shared.approvals.lock().retain(|a| a.id != id);
    shared.ctx.request_repaint();
    approved
}

/// How often a waiting approval looks at its call's token.
const APPROVAL_POLL: Duration = Duration::from_millis(200);

/// The writes waiting for approval: one window, in front of everything, showing the oldest
/// request with "1 of N". Only one is ever on screen, so the user always approves the request
/// whose text they read; the next appears when it is answered.
fn approvals_ui(ctx: &egui::Context, shared: &Shared) {
    let mut answer: Option<(u64, bool)> = None;
    {
        let approvals = shared.approvals.lock();
        let Some(a) = approvals.first() else {
            return;
        };
        let total = approvals.len();
        egui::Window::new(t("Mcp_ApprovalTitle"))
            .id(egui::Id::unique("mcp_approval"))
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                if total > 1 {
                    ui.label(crate::i18n::tf_strings(
                        "Mcp_ApprovalCounter",
                        &["1".to_string(), total.to_string()],
                    ));
                }
                ui.label(crate::i18n::tf_strings(
                    "Mcp_ApprovalText",
                    std::slice::from_ref(&a.connection),
                ));
                egui::ScrollArea::vertical()
                    .id_salt(("mcp_approval_text", a.id))
                    .max_height(240.0)
                    .show(ui, |ui| {
                        let mut sql = a.sql.as_str();
                        crate::widgets::name_field(
                            ui.add(
                                egui::TextEdit::multiline(&mut sql)
                                    .code_editor()
                                    .desired_width(480.0),
                            ),
                            t("A11y_SqlText"),
                        );
                    });
                ui.horizontal(|ui| {
                    let approve = ui.button(RichText::new(t("Mcp_Approve")).strong());
                    if approve.clicked() {
                        answer = Some((a.id, true));
                    }
                    if ui.button(t("Mcp_Reject")).clicked() {
                        answer = Some((a.id, false));
                    }
                });
            });
    }
    let Some((id, yes)) = answer else {
        return;
    };
    let mut approvals = shared.approvals.lock();
    if let Some(pos) = approvals.iter().position(|a| a.id == id) {
        let a = approvals.remove(pos);
        let _ = a.reply.send(yes);
    }
}

/// The preferences section (kept for the existing caller; the UI lives in `mcp_settings`).
pub fn preferences_ui(ui: &mut egui::Ui, state: &AppState, mcp: &mut McpSettings) {
    super::mcp_settings::mcp_settings_ui(ui, state, mcp);
}

#[cfg(test)]
mod tests {

    /// A keychain whose reads fail and which records writes.
    #[derive(Default)]
    struct Broken(parking_lot::Mutex<Vec<String>>);
    impl gogosql_persistence::SecretStore for Broken {
        fn is_available(&self) -> bool {
            true
        }
        fn location_key(&self) -> &str {
            "x"
        }
        fn get(&self, _key: &str) -> gogosql_abstractions::GgsResult<Option<String>> {
            Err(gogosql_abstractions::GgsError::Other("locked".into()))
        }
        fn set(&self, key: &str, _secret: &str) -> gogosql_abstractions::GgsResult<()> {
            self.0.lock().push(key.to_string());
            Ok(())
        }
        fn delete(&self, _key: &str) -> gogosql_abstractions::GgsResult<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_keychain_read_never_replaces_the_token() {
        let broken = std::sync::Arc::new(Broken::default());
        let secrets = crate::stores::AppSecrets::new(broken.clone());
        let error = super::load_token(&secrets).unwrap_err();
        assert!(error.contains("GGS-MCP-0003"), "{error}");
        assert!(
            broken.0.lock().is_empty(),
            "the stored token was overwritten"
        );
        // A token that is simply missing is created and stored.
        let memory = std::sync::Arc::new(gogosql_persistence::MemorySecretStore::default());
        let secrets = crate::stores::AppSecrets::new(memory);
        let first = super::load_token(&secrets).unwrap();
        assert_eq!(super::load_token(&secrets).unwrap(), first);
    }
    use super::*;

    fn request(port: u16, text: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = s.write_all(text.as_bytes());
        let mut answer = String::new();
        let _ = s.read_to_string(&mut answer);
        answer
    }

    #[test]
    fn a_stopped_call_withdraws_its_approval() {
        let dir = tempfile::tempdir().unwrap();
        let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
        let running = start(
            &egui::Context::default(),
            McpSettings {
                port: 0,
                ..McpSettings::default()
            },
            (
                "t".into(),
                crate::stores::Stores::open(&paths, gogosql_providers::registry()).library(),
            ),
        );
        let shared = running.shared.clone();
        let cancel = gogosql_abstractions::CancellationToken::new();
        let waiter = {
            let (shared, cancel) = (shared.clone(), cancel.clone());
            std::thread::spawn(move || {
                wait_for_approval(&shared, "c", "DELETE", &cancel, Duration::from_secs(60))
            })
        };
        let started = std::time::Instant::now();
        while shared.approvals.lock().is_empty() && started.elapsed().as_secs() < 5 {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(shared.approvals.lock().len(), 1);
        cancel.cancel();
        assert!(!waiter.join().unwrap(), "a stopped call is refused");
        assert!(
            shared.approvals.lock().is_empty(),
            "the question left the screen"
        );
        running.shut_down();
    }

    #[test]
    fn rebinding_to_other_computers_keeps_the_server_up_and_headers_are_bounded() {
        let port = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let dir = tempfile::tempdir().unwrap();
        let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
        let ctx = egui::Context::default();
        let mut settings = McpSettings {
            port,
            ..McpSettings::default()
        };
        let local = start(
            &ctx,
            settings.clone(),
            (
                "t".into(),
                crate::stores::Stores::open(&paths, gogosql_providers::registry()).library(),
            ),
        );
        assert!(local.error.is_none(), "{:?}", local.error);
        local.shut_down();
        settings.allow_remote = true;
        let remote = start(
            &ctx,
            settings,
            (
                "t".into(),
                crate::stores::Stores::open(&paths, gogosql_providers::registry()).library(),
            ),
        );
        assert!(remote.error.is_none(), "{:?}", remote.error);
        assert!(request(port, "POST /mcp HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 401"));
        let huge = format!("POST /mcp HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(64 * 1024));
        assert!(request(port, &huge).starts_with("HTTP/1.1 431"));
        remote.shut_down();
    }
}
