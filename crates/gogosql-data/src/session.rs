//! A live connection to one database, and everything done through it.
//!
//! The session owns exactly one driver connection behind a mutex: that mutex is the
//! connection's gate. A connection serves one command at a time, and the
//! statement executor, the catalogue reader behind the explorer and completion, the plan reader,
//! the grid writer and the scripter all share it, so every one of them waits for the same thing
//! instead of failing with "a command is already in progress" or, worse, beginning a transaction
//! under a query's open reader.
//!
//! State pattern: `Disconnected → Connecting → Open`, `Broken` when opening failed or the
//! connection died under a command; every transition is announced to state listeners (Observer).
//! Proxy: catalogue reads go through a cache keyed by node id, invalidated by subtree.

use crate::completion::CompletionCache;
use crate::diagnostics::TranslatorChain;
use crate::driver::{CommandOptions, DriverColumn, DriverConnection, DriverResult};
use crate::identity;
use crate::provider::DatabaseProvider;
use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, CorrelationId, ErrorDetail, ErrorSeverity,
    ExecutionPlan, ExecutionRequest, GgsError, GgsResult, MetadataNode, ObjectDetail,
    ProviderCapabilities, ResultColumn, ResultSet, RoutineDefinition, RowStore, ScriptKind,
    ServerInfo, SessionState, StatementInfo, StatementKind, StatementResult, TableDefinition,
    TaskContext,
};
use gogosql_sql::Dialect;
use gogosql_sql::{classifier, tokenizer};
use parking_lot::{Mutex, MutexGuard, RwLock};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Hears every state change: `(previous, current)`.
type SharedStateListener = Arc<dyn Fn(SessionState, SessionState) + Send + Sync>;

pub type SessionStateListener = Box<dyn Fn(SessionState, SessionState) + Send + Sync>;

type SharedCancel = Arc<dyn Fn() + Send + Sync>;
/// The held connection. Releasing it is the one place that closes every use of the connection:
/// a session-variable change the server reported during the use (MySQL's `SET sql_mode` or
/// `SET time_zone`, run by the editor, an MCP client, a procedure or a grid write) has the
/// session's dialect read again, so no later command builds SQL with a stale one; and the
/// session's last activity is stamped, so the time a session has been idle is measured from the
/// end of its last statement.
struct Gate<'a> {
    guard: MutexGuard<'a, Option<Box<dyn DriverConnection>>>,
    session: &'a Session,
}

impl std::ops::Deref for Gate<'_> {
    type Target = Option<Box<dyn DriverConnection>>;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl std::ops::DerefMut for Gate<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Drop for Gate<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.guard.as_mut() {
            self.session.refresh_dialect_under_lifetime(conn.as_mut());
        }
        self.session.activity.touch();
    }
}

/// When the connection was last used for the user (any statement, read or write), lock-free.
struct Activity {
    origin: Instant,
    last_ms: AtomicU64,
}

impl Activity {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            last_ms: AtomicU64::new(0),
        }
    }
    fn touch(&self) {
        let ms = self.origin.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        self.last_ms.store(ms, Ordering::Release);
    }
    fn last(&self) -> Instant {
        self.origin + Duration::from_millis(self.last_ms.load(Ordering::Acquire))
    }
}

/// The cache key of the root nodes; no node id can be it.
const ROOT_KEY: &str = "\0root";

/// How long closing waits for a running command to let go of the connection.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// How long work that is not the user's own statement (every catalogue read, with or without a
/// token, plans, commit and rollback, grid writes, opening over an old connection) waits for a
/// busy connection before giving up with "busy" (GGS-SES-0001) instead of hanging its caller
/// for as long as a query runs. Only statements the user runs, which Stop ends, wait unbounded.
const GATE_WAIT: Duration = Duration::from_secs(30);

/// The longest a re-read of the session's dialect may take, so a hung connection never holds
/// the gate past it.
const DIALECT_READ_TIMEOUT_SECONDS: u32 = 10;

/// How long a keep-alive ping may take before the connection counts as dead.
const PING_TIMEOUT_SECONDS: u32 = 5;

/// What the session knows about transactions on its connection.
#[derive(Debug, Default, Clone, Copy)]
struct TransactionState {
    /// Manual-commit mode (implicit transactions).
    manual_commit: bool,
    /// A transaction this session began through the driver, in manual-commit mode or for a
    /// grid write that joined it.
    driver_transaction: bool,
    /// The user's own BEGIN / START TRANSACTION, as far as the statements run say.
    explicit_transaction: bool,
    /// MySQL `autocommit=0` or SQL Server `IMPLICIT_TRANSACTIONS ON`: the engine keeps a
    /// transaction open after every statement until the user commits.
    implicit_transactions: bool,
    /// In that mode, work was done since the last COMMIT or ROLLBACK (a statement that is not
    /// a query, a grid write), or the server says a transaction is open: it is pending like an
    /// explicit one, and ends with COMMIT or ROLLBACK.
    implicit_open: bool,
}

impl TransactionState {
    fn pending(&self) -> bool {
        self.driver_transaction || self.explicit_transaction || self.implicit_open
    }
    fn in_transaction(&self) -> bool {
        self.pending() || self.implicit_transactions
    }
    fn clear_pending(&mut self) {
        self.driver_transaction = false;
        self.explicit_transaction = false;
        self.implicit_open = false;
    }

    /// Takes in what the server reported after a batch.
    fn apply_server(&mut self, server: crate::driver::ServerTransaction) {
        self.implicit_transactions = server.implicit_mode;
        match server.open {
            // Ended on the server (a COMMIT inside a procedure, an error that aborted it).
            Some(false) => self.clear_pending(),
            // Open without a BEGIN the session saw: pending, ended with COMMIT / ROLLBACK.
            Some(true) if !self.pending() => self.implicit_open = true,
            _ => {}
        }
    }
}

/// [`classifier::may_change`] with the dialect's engine and lexical rules.
fn may_change(dialect: &dyn Dialect, text: &str) -> bool {
    classifier::may_change(
        text,
        gogosql_sql::mcp_guard::McpEngine::from_provider(dialect.provider_id().as_str()),
        dialect.splitter_options(),
    )
}

/// The first `count` words of a statement, upper-cased. Only a prefix is tokenized, doubled
/// until it holds them (a long leading comment) or is the whole text, so a multi-megabyte
/// INSERT costs a few hundred bytes of tokenizing, not its whole length. A word the prefix cuts
/// is not taken: the next round reads it whole.
fn leading_words(text: &str, dialect: &dyn Dialect, count: usize) -> Vec<String> {
    let mut size = 256usize;
    loop {
        let whole = size >= text.len();
        let mut cut = text.len().min(size);
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        let prefix = &text[..cut];
        let words: Vec<String> = tokenizer::tokenize(prefix, Some(dialect.splitter_options()))
            .into_iter()
            .filter(|t| {
                matches!(
                    t.kind,
                    tokenizer::TokenKind::Word | tokenizer::TokenKind::QuotedIdentifier
                ) && (whole || t.start + t.text.len() < cut)
            })
            .take(count)
            .map(|t| t.text.to_uppercase())
            .collect();
        if whole || words.len() == count {
            return words;
        }
        size = size.saturating_mul(2);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TxEffect {
    Begin,
    End,
    Implicit(bool),
}

/// What a statement does to the transaction, from its first words (upper-cased) and its text.
fn transaction_effect(first: &str, second: &str, third: &str, text: &str) -> Option<TxEffect> {
    match first {
        // BEGIN alone, or followed by what opens a transaction — not T-SQL's BEGIN TRY or a
        // PL/SQL block, which begin a block of statements.
        "BEGIN"
            if matches!(
                second,
                "" | "TRAN"
                    | "TRANSACTION"
                    | "WORK"
                    | "ISOLATION"
                    | "READ"
                    | "DEFERRED"
                    | "IMMEDIATE"
                    | "EXCLUSIVE"
                    | "DISTRIBUTED"
            ) =>
        {
            Some(TxEffect::Begin)
        }
        "START" if second == "TRANSACTION" => Some(TxEffect::Begin),
        "COMMIT" => Some(TxEffect::End),
        // PostgreSQL's ABORT is ROLLBACK.
        "ABORT" => Some(TxEffect::End),
        "END" if matches!(second, "" | "TRANSACTION" | "WORK") => Some(TxEffect::End),
        "ROLLBACK" => {
            // ROLLBACK [WORK|TRAN|TRANSACTION] TO [SAVEPOINT] x, and T-SQL's
            // ROLLBACK TRAN savepoint_name, undo part of the transaction and leave it open.
            let partial = second == "TO"
                || (matches!(second, "WORK" | "TRAN" | "TRANSACTION")
                    && !matches!(third, "" | "AND" | "NO" | "RELEASE"));
            (!partial).then_some(TxEffect::End)
        }
        "SET" => {
            let compact: String = text
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
                .to_uppercase();
            // MySQL's autocommit and SQL Server's implicit transactions keep a transaction open
            // after every statement until the user commits.
            if compact.contains("AUTOCOMMIT=0")
                || compact.contains("AUTOCOMMIT=OFF")
                || compact.contains("IMPLICIT_TRANSACTIONSON")
            {
                Some(TxEffect::Implicit(true))
            } else if compact.contains("AUTOCOMMIT=1")
                || compact.contains("AUTOCOMMIT=ON")
                || compact.contains("IMPLICIT_TRANSACTIONSOFF")
            {
                Some(TxEffect::Implicit(false))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Whether a use of a broken session hands the user the report of a lost transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LostReport {
    /// The user's own work: the report is delivered, and the next use reconnects.
    Deliver,
    /// Anything else: the same error, the report kept for the user.
    Keep,
}

/// A node found on the server, with the ids of the nodes above it (root first).
pub type FoundNode = (MetadataNode, Vec<String>);

/// A freshly opened connection, with the server's identity and the dialect chosen for it.
type OpenedConnection = (
    Box<dyn DriverConnection>,
    ServerInfo,
    Arc<dyn Dialect>,
    ConnectionDescriptor,
);

pub struct Session {
    id: uuid::Uuid,
    descriptors: labels::Versions,
    provider: Arc<dyn DatabaseProvider>,
    dialect: RwLock<Arc<dyn Dialect>>,
    state: Mutex<SessionState>,
    server_info: RwLock<Option<ServerInfo>>,
    /// The gate: one command at a time.
    connection: Mutex<Option<Box<dyn DriverConnection>>>,
    /// Set when closing could not wait for a running command; whoever next takes the gate drops
    /// the connection.
    close_requested: AtomicBool,
    /// Cancels whatever runs on the connection right now; taken without the gate.
    running_cancel: Mutex<Option<SharedCancel>>,
    /// Children per node id (`ROOT_KEY` for roots).
    metadata_cache: Mutex<HashMap<String, Vec<MetadataNode>>>,
    /// The engine's collation names, read once per connection ([`Session::collations`]).
    collations: Mutex<Option<Arc<Vec<String>>>>,
    transaction: Mutex<TransactionState>,
    translators: TranslatorChain,
    listeners: RwLock<Vec<SharedStateListener>>,
    pub(crate) completion_cache: Mutex<CompletionCache>,
    /// The connection died under the session: the next use reopens it transparently.
    reopen_on_use: AtomicBool,
    /// A dialect re-read that failed (cancelled, timed out): the next use reads it again.
    dialect_stale: AtomicBool,
    /// A transaction was pending when the connection died: the next use reports, once, that it
    /// was rolled back, instead of reopening silently.
    lost_transaction: AtomicBool,
    /// Set when the session reopened on its own; the UI tells the user, once.
    reconnected: AtomicBool,
    /// The SSH tunnel or SOCKS forward the driver connects through, when the connection has one.
    tunnel: Mutex<Option<gogosql_tunnel::Tunnel>>,
    /// When the keep-alive last pinged the connection.
    last_ping: Mutex<Instant>,
    /// When a statement last released the connection (the keep-alive's pings do not count).
    activity: Activity,
    /// Server-side cursors kept open over results cut at the row limit.
    cursors: Mutex<Vec<OpenCursor>>,
    next_cursor: AtomicU64,
    /// The session began a transaction only to hold cursors (PostgreSQL); it ends when the last
    /// cursor closes.
    cursor_transaction: AtomicBool,
    /// The descriptor the open connection was made with (password command run, host and port
    /// of the tunnel): what side programs (backup tools, terminals) must connect with too.
    connected_as: RwLock<Option<Arc<ConnectionDescriptor>>>,
    /// Cancelled and replaced by every [`Session::close`]: an `open` that started before the
    /// close sees it cancelled and throws its connection away instead of installing it, and the
    /// keep-alive's reopen runs under it, so a close stops it.
    lifetime: Mutex<CancellationToken>,
    /// Makes opening single-flight: a second caller waits, then finds the session open.
    opening: Mutex<()>,
    /// The keep-alive is reopening the dead connection on its own thread.
    reconnecting: AtomicBool,
    /// The database this session is positioned on when it is one of the explorer's database
    /// sessions ([`Session::database_session`]); `None` for a connection the user opened.
    scope: Option<String>,
    /// The database the connection opens, where the engine lists databases in the explorer.
    own_database: Option<String>,
    /// The further databases the explorer lists under this connection.
    databases: RwLock<Vec<String>>,
    /// The explorer lists every database of the server the login can open, not only `databases`.
    show_all_databases: AtomicBool,
    /// The sessions positioned on other databases of the server, made on first use, by
    /// lower-cased name.
    database_sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// Set on a database session when the session that made it closed: it then never opens
    /// again on use.
    retired: AtomicBool,
    /// Holds ([`databases::DatabaseHold`]) keeping a database session closed (its database is
    /// being dropped): it does not open on use while one is alive.
    held: AtomicU64,
}

/// A server-side cursor the session keeps open: **Iterator** (GoF) over the rest of a result,
/// one "Load more" batch at a time.
struct OpenCursor {
    id: u64,
    /// The engine's handle (a cursor name or an API cursor number); empty for a native cursor.
    handle: String,
    /// The cursor lives in the driver ([`DriverConnection::open_row_cursor`]), not in SQL.
    native: bool,
    /// A row read ahead to know whether more exist.
    ahead: Vec<Vec<gogosql_abstractions::Value>>,
}

/// Where a session's long side work writes: **Proxy** (GoF) over either a private connection of
/// its own (closed when this is dropped) or, where the database lives in one connection only,
/// the session itself (its gate, cancel and liveness rules). Built by
/// [`Session::open_side_connection`].
pub enum SideConnection<'a> {
    Private(Mutex<Box<dyn DriverConnection>>),
    Shared(&'a Session),
}

impl SideConnection<'_> {
    /// Whether the work runs on a connection of its own.
    pub fn is_private(&self) -> bool {
        matches!(self, Self::Private(_))
    }

    /// Runs `work` on the connection. `cancel` interrupts, through the driver, a statement that
    /// waits (on a lock, say).
    pub fn run<R>(
        &self,
        cancel: &CancellationToken,
        work: impl FnOnce(&mut dyn DriverConnection) -> GgsResult<R>,
    ) -> GgsResult<R> {
        match self {
            Self::Private(conn) => {
                cancel.check()?;
                let mut conn = conn.lock();
                let registration = conn.cancel_handle().map(|handle| cancel.on_cancel(handle));
                let outcome = work(conn.as_mut());
                if let Some(id) = registration {
                    cancel.unregister(id);
                }
                outcome
            }
            Self::Shared(session) => session.with_connection_cancellable(cancel, work),
        }
    }
}

/// The rows a cursor fetch read.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CursorBatch {
    pub rows: Vec<Vec<gogosql_abstractions::Value>>,
    /// The cursor still has rows (and stays open).
    pub more: bool,
}

impl Session {
    pub fn new(provider: Arc<dyn DatabaseProvider>, descriptor: ConnectionDescriptor) -> Self {
        Self::build(provider, descriptor, None)
    }

    /// A session of `descriptor`; `scope` names the database of a database session.
    fn build(
        provider: Arc<dyn DatabaseProvider>,
        descriptor: ConnectionDescriptor,
        scope: Option<String>,
    ) -> Self {
        let own_database = provider.default_database(&descriptor);
        // The connection's own database is listed first anyway, never a second time.
        let databases = match (&own_database, &scope) {
            (Some(own), None) => {
                gogosql_abstractions::connection_options::explorer_databases(&descriptor)
                    .into_iter()
                    .filter(|d| !d.eq_ignore_ascii_case(own))
                    .collect()
            }
            _ => Vec::new(),
        };
        let show_all_databases = own_database.is_some()
            && scope.is_none()
            && gogosql_abstractions::connection_options::show_all_databases(&descriptor);
        let dialect = provider.dialect();
        let translators = TranslatorChain::for_engine(provider.exception_translators());
        Self {
            id: uuid::Uuid::new_v4(),
            descriptors: labels::Versions::new(descriptor),
            provider,
            dialect: RwLock::new(dialect),
            state: Mutex::new(SessionState::Disconnected),
            server_info: RwLock::new(None),
            connection: Mutex::new(None),
            close_requested: AtomicBool::new(false),
            running_cancel: Mutex::new(None),
            metadata_cache: Mutex::new(HashMap::new()),
            collations: Mutex::new(None),
            transaction: Mutex::new(TransactionState::default()),
            translators,
            listeners: RwLock::new(Vec::new()),
            completion_cache: Mutex::new(CompletionCache::default()),
            reopen_on_use: AtomicBool::new(false),
            dialect_stale: AtomicBool::new(false),
            lost_transaction: AtomicBool::new(false),
            reconnected: AtomicBool::new(false),
            tunnel: Mutex::new(None),
            last_ping: Mutex::new(Instant::now()),
            activity: Activity::new(),
            cursors: Mutex::new(Vec::new()),
            next_cursor: AtomicU64::new(1),
            cursor_transaction: AtomicBool::new(false),
            connected_as: RwLock::new(None),
            lifetime: Mutex::new(CancellationToken::new()),
            opening: Mutex::new(()),
            reconnecting: AtomicBool::new(false),
            scope,
            own_database,
            databases: RwLock::new(databases),
            show_all_databases: AtomicBool::new(show_all_databases),
            database_sessions: Mutex::new(HashMap::new()),
            retired: AtomicBool::new(false),
            held: AtomicU64::new(0),
        }
    }

    pub fn id(&self) -> uuid::Uuid {
        self.id
    }
    pub fn provider(&self) -> &Arc<dyn DatabaseProvider> {
        &self.provider
    }
    pub fn state(&self) -> SessionState {
        *self.state.lock()
    }
    pub fn is_open(&self) -> bool {
        self.state() == SessionState::Open
    }
    pub fn capabilities(&self) -> ProviderCapabilities {
        self.provider.capabilities()
    }
    pub fn dialect(&self) -> Arc<dyn Dialect> {
        self.dialect.read().clone()
    }
    pub fn server_info(&self) -> Option<ServerInfo> {
        self.server_info.read().clone()
    }
    /// The error-translation chain this session uses.
    pub fn translators(&self) -> &TranslatorChain {
        &self.translators
    }

    /// Registers a listener told about every state change.
    pub fn subscribe_state(&self, listener: SessionStateListener) {
        self.listeners.write().push(Arc::from(listener));
    }

    fn set_state(&self, new_state: SessionState) {
        let previous = {
            let mut state = self.state.lock();
            if *state == new_state {
                return;
            }
            std::mem::replace(&mut *state, new_state)
        };
        // A snapshot: a listener that subscribes (or changes state) from its callback must not
        // deadlock on the list's lock.
        let listeners = self.listeners.read().clone();
        for listener in listeners.iter() {
            listener(previous, new_state);
        }
    }

    // ---- lifecycle ---------------------------------------------------------------------------

    /// Connects, reads the server's identity, picks the dialect for it, applies read-only.
    ///
    /// Single-flight: a caller that arrives while another opens waits for it and then finds the
    /// session open. A [`Session::close`] while connecting wins: the new connection (and any
    /// tunnel made for it) is dropped and the session stays disconnected.
    pub fn open(&self, cancel: &CancellationToken) -> GgsResult<()> {
        self.open_under(cancel, None)
    }

    /// [`Session::open`] under the lifetime `under` when given (the keep-alive's reopen, which
    /// took the lifetime before its thread started), else the session's current one. A close
    /// since `under` was taken cancelled it: the reopen then gives up, and the session the user
    /// closed stays closed.
    fn open_under(
        &self,
        cancel: &CancellationToken,
        under: Option<&CancellationToken>,
    ) -> GgsResult<()> {
        if self.state() == SessionState::Open {
            return Ok(());
        }
        let _flight = loop {
            cancel.check()?;
            if let Some(flight) = self.opening.try_lock_for(Duration::from_millis(50)) {
                break flight;
            }
        };
        if self.state() == SessionState::Open {
            return Ok(());
        }
        let lifetime = match under {
            Some(token) => token.clone(),
            None => self.lifetime.lock().clone(),
        };
        if lifetime.is_cancelled() {
            return Err(GgsError::Cancelled);
        }
        self.set_state(SessionState::Connecting);

        let opened = (|| -> GgsResult<OpenedConnection> {
            let effective = crate::connection_setup::effective_descriptor(
                self.provider.as_ref(),
                self.descriptor(),
                &self.tunnel,
                cancel,
            )?;
            let mut conn = self.provider.connect(&effective, cancel)?;
            crate::connection_setup::after_connect(
                self.provider.as_ref(),
                self.descriptor(),
                conn.as_mut(),
            )?;
            // A connection tagged read-only is a promise to the user, usually about a production
            // database: where the engine can enforce it for the whole session it is told so before
            // anything runs, so the promise does not rest on reading statements alone.
            if self.descriptor().is_read_only {
                self.provider.apply_read_only(conn.as_mut())?;
            }
            let info = conn.server_info()?;
            // Some engines need to ask the live connection (MySQL's sql_mode) to know their dialect.
            let dialect = self
                .provider
                .dialect_for_connection(
                    &info,
                    conn.as_mut(),
                    crate::provider::PlanLimits::new(cancel, DIALECT_READ_TIMEOUT_SECONDS),
                )
                .unwrap_or_else(|_| self.provider.dialect_for_server(&info));
            Ok((conn, info, dialect, effective))
        })();

        if lifetime.is_cancelled() {
            // Closed while connecting: nothing made for this attempt outlives it.
            drop(opened);
            *self.tunnel.lock() = None;
            tracing::info!(session = %self.id, "the session was closed while it was opening");
            return Err(GgsError::Cancelled);
        }
        match opened {
            Ok((conn, info, dialect, effective)) => {
                *self.dialect.write() = dialect;
                let cancel_handle: Option<SharedCancel> = conn.cancel_handle().map(Arc::from);
                {
                    // Bounded and cancellable: a command that will not let go must not hang open.
                    let mut gate = match self.enter_within(cancel, Some(GATE_WAIT)) {
                        Ok(gate) => gate,
                        Err(error) => {
                            *self.server_info.write() = None;
                            self.set_state(SessionState::Broken);
                            return Err(error);
                        }
                    };
                    // Checked again under the gate, where `close` takes the connection away.
                    if lifetime.is_cancelled() {
                        drop(gate);
                        drop(conn);
                        *self.tunnel.lock() = None;
                        return Err(GgsError::Cancelled);
                    }
                    // An old connection still in the gate is rolled back and closed, not dropped
                    // with the user's transaction in it.
                    if let Some(mut old) = gate.take() {
                        self.rollback_pending_quietly(old.as_mut());
                    }
                    *gate = Some(conn);
                    self.close_requested.store(false, Ordering::SeqCst);
                    // Under the gate: a batch starting now must not have its cursor or
                    // transaction flags wiped after it set them.
                    self.forget_connection_state();
                }
                *self.running_cancel.lock() = cancel_handle;
                *self.server_info.write() = Some(info);
                *self.connected_as.write() = Some(Arc::new(effective));
                self.metadata_cache.lock().clear();
                *self.completion_cache.lock() = CompletionCache::default();
                self.set_state(SessionState::Open);
                tracing::info!(session = %self.id, name = %self.descriptor().display_name, "session opened");
                Ok(())
            }
            Err(error) => {
                // Everything built on the connection goes with it, so a second attempt to open
                // starts clean; a session closed meanwhile stays disconnected.
                *self.server_info.write() = None;
                if lifetime.is_cancelled() {
                    return Err(error);
                }
                self.set_state(SessionState::Broken);
                Err(error)
            }
        }
    }

    /// Closes the connection; the session stays usable for a later `open`. A running command is
    /// cancelled and given a moment to let go; a transaction still pending is rolled back.
    pub fn close(&self) {
        // Ends this lifetime: an open under way discards what it made.
        std::mem::take(&mut *self.lifetime.lock()).cancel();
        self.cancel_running();
        match self.connection.try_lock_for(CLOSE_WAIT) {
            Some(mut gate) => {
                if let Some(mut conn) = gate.take() {
                    self.rollback_pending_quietly(conn.as_mut());
                }
                self.forget_connection_state();
            }
            // A command that will not stop does not keep the session open for ever: the
            // connection is dropped, and its state forgotten, by whoever takes the gate next.
            None => self.close_requested.store(true, Ordering::SeqCst),
        }
        *self.running_cancel.lock() = None;
        *self.connected_as.write() = None;
        self.metadata_cache.lock().clear();
        *self.completion_cache.lock() = CompletionCache::default();
        self.set_state(SessionState::Disconnected);
        *self.tunnel.lock() = None;
        self.retire_database_sessions();
        tracing::info!(session = %self.id, "session closed");
    }

    fn rollback_pending_quietly(&self, conn: &mut dyn DriverConnection) {
        let tx = *self.transaction.lock();
        let outcome = if tx.driver_transaction {
            conn.rollback()
        } else if tx.explicit_transaction || tx.implicit_open {
            conn.execute("ROLLBACK", &[]).map(|_| ())
        } else {
            Ok(())
        };
        if let Err(error) = outcome {
            tracing::warn!(session = %self.id, %error, "rolling back the pending transaction on close failed");
        }
    }

    /// Interrupts the command running on the connection, where the driver can.
    pub fn cancel_running(&self) {
        let handle = self.running_cancel.lock().clone();
        if let Some(handle) = handle {
            handle();
        }
    }

    // ---- the gate ----------------------------------------------------------------------------

    /// Waits until nothing else runs on the connection, then holds it. The wait itself can be
    /// cancelled.
    fn enter(&self, cancel: &CancellationToken) -> GgsResult<Gate<'_>> {
        self.enter_within(cancel, None)
    }

    /// Like [`Session::enter`], giving up after `limit` (when given) with a "busy" error.
    fn enter_within(
        &self,
        cancel: &CancellationToken,
        limit: Option<Duration>,
    ) -> GgsResult<Gate<'_>> {
        let deadline = limit.map(|l| std::time::Instant::now() + l);
        loop {
            cancel.check()?;
            if let Some(guard) = self.connection.try_lock_for(Duration::from_millis(50)) {
                let mut gate = Gate {
                    guard,
                    session: self,
                };
                self.activity.touch();
                if self.close_requested.swap(false, Ordering::SeqCst)
                    && let Some(mut conn) = gate.take()
                {
                    self.rollback_pending_quietly(conn.as_mut());
                    self.forget_connection_state();
                }
                return Ok(gate);
            }
            if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                return Err(crate::errors::connection_busy());
            }
        }
    }

    /// The gate for work without a token of its own: bounded by [`GATE_WAIT`].
    fn enter_bounded(&self) -> GgsResult<Gate<'_>> {
        self.enter_within(&CancellationToken::none(), Some(GATE_WAIT))
    }

    fn not_open() -> GgsError {
        crate::errors::session_not_open()
    }

    /// Forgets what lived on the connection that was replaced or dropped: its transactions and
    /// its server-side cursors (a cursor id of an old connection is no longer "open", and closing
    /// it must not send CLOSE or COMMIT to the new one). The one place that rule lives.
    fn forget_connection_state(&self) {
        {
            let mut tx = self.transaction.lock();
            tx.clear_pending();
            tx.implicit_transactions = false;
        }
        self.cursors.lock().clear();
        self.cursor_transaction.store(false, Ordering::SeqCst);
    }

    /// The one check after work on the connection: a connection the driver abandoned (a call
    /// that would not end, left to finish on its own thread) is dropped at once, whatever the
    /// outcome; after any other failure but a cancellation the connection is probed.
    fn after_work<R>(&self, gate: &mut Option<Box<dyn DriverConnection>>, outcome: &GgsResult<R>) {
        if gate.as_ref().is_some_and(|c| c.is_abandoned()) {
            self.drop_dead_connection(gate);
        } else if outcome.as_ref().is_err_and(|e| !e.is_cancelled()) {
            self.check_alive(gate);
        }
    }

    /// After a failure: a connection that died takes the session to `Broken`.
    fn check_alive(&self, gate: &mut Option<Box<dyn DriverConnection>>) {
        if gate.as_mut().is_some_and(|c| !c.is_alive()) {
            self.drop_dead_connection(gate);
        }
    }

    /// Drops the session's connection as dead: the session is broken and reconnects on use.
    fn drop_dead_connection(&self, gate: &mut Option<Box<dyn DriverConnection>>) {
        gate.take();
        *self.running_cancel.lock() = None;
        self.mark_connection_lost();
        self.forget_connection_state();
        tracing::warn!(session = %self.id, "the connection died; the session is broken");
    }

    /// The one rule for a connection the session will not use again (it died, or it was
    /// discarded): a transaction pending on it is lost, which the next use reports
    /// (GGS-TX-0002) before anything reconnects; the session is broken and reopens on use.
    fn mark_connection_lost(&self) {
        let pending = self.transaction.lock().pending();
        self.lost_transaction.store(pending, Ordering::SeqCst);
        self.reopen_on_use.store(true, Ordering::SeqCst);
        self.set_state(SessionState::Broken);
    }

    /// Never reuses the connection held now: called, with the gate held, by work that may have
    /// left server state on it it could not clear (an MCP wrapper whose ROLLBACK failed). The
    /// next use drops it, which ends its transaction on the server, and connects again.
    pub(crate) fn discard_connection(&self) {
        self.close_requested.store(true, Ordering::SeqCst);
        self.mark_connection_lost();
        tracing::warn!(session = %self.id, "the connection is discarded and will be reopened");
    }

    /// Reopens a connection that died under the session (SQL Server after a cancel, Oracle after
    /// a call timeout), transparently, on the next use. Never while a transaction was pending: the
    /// first use after such a loss reports that the transaction was rolled back, and only the
    /// one after it reopens.
    ///
    /// The loss is session state ([`Session::has_lost_transaction`]), not a token any caller
    /// can take: only the user's own work ([`LostReport::Deliver`]: a batch, Commit or Rollback,
    /// a grid write, "Load more") clears it with the report. Every other use (catalogue reads,
    /// monitors, MCP, tools) gets the same error and leaves the state for the user to see, so a
    /// background read that drops its error can never make the next run reconnect silently.
    fn reopen_if_lost(&self, cancel: &CancellationToken, report: LostReport) -> GgsResult<()> {
        // An open under way (a database session's first use, the keep-alive's reopen) is waited
        // for: a use arriving meanwhile would otherwise find no connection yet and fail with
        // "the session must be open" (GGS-SES-0002).
        if self.state() == SessionState::Connecting {
            self.wait_for_open(cancel)?;
        }
        if self.opens_on_use() {
            return self.open(cancel);
        }
        if self.state() != SessionState::Broken || !self.reopen_on_use.load(Ordering::SeqCst) {
            return Ok(());
        }
        let lost = match report {
            LostReport::Deliver => self.lost_transaction.swap(false, Ordering::SeqCst),
            LostReport::Keep => self.lost_transaction.load(Ordering::SeqCst),
        };
        if lost {
            return Err(GgsError::detailed(transaction_lost()));
        }
        if gogosql_abstractions::connection_options::ReconnectPolicy::of(self.descriptor())
            == gogosql_abstractions::connection_options::ReconnectPolicy::Never
        {
            return Err(crate::errors::lost_without_reconnect());
        }
        self.open(cancel)?;
        self.reopen_on_use.store(false, Ordering::SeqCst);
        self.reconnected.store(true, Ordering::SeqCst);
        tracing::info!(session = %self.id, "the connection was lost and has been reopened");
        Ok(())
    }

    /// Waits until no open is under way (opening is single-flight: its lock is held for the
    /// whole open), or `cancel` fires.
    fn wait_for_open(&self, cancel: &CancellationToken) -> GgsResult<()> {
        loop {
            cancel.check()?;
            if self
                .opening
                .try_lock_for(Duration::from_millis(50))
                .is_some()
            {
                return Ok(());
            }
        }
    }

    /// Whether a transaction was lost with the connection and the user has not been told yet
    /// (GGS-TX-0002): the next batch, Commit or Rollback reports it, then reconnects.
    pub fn has_lost_transaction(&self) -> bool {
        self.lost_transaction.load(Ordering::SeqCst)
    }

    /// When the session last finished (or started) using its connection for the user.
    pub fn last_activity(&self) -> Instant {
        self.activity.last()
    }

    /// Whether something holds the connection right now (a statement is running).
    pub fn is_busy(&self) -> bool {
        self.connection.is_locked()
    }

    /// Keep-alive: pings the connection when its interval has passed and nothing else holds it.
    /// A dead connection is noticed here, between commands, rather than by the next statement.
    /// The ping is bounded ([`PING_TIMEOUT_SECONDS`]); reconnecting a dead connection, which may
    /// take a full connect or tunnel timeout, runs on a thread of its own (one per session at a
    /// time), so one slow server never stalls the pings of the others.
    pub fn keep_alive_tick(self: &Arc<Self>) {
        for session in self.database_sessions() {
            session.keep_alive_tick();
        }
        let seconds: u64 = self
            .descriptor()
            .parameter(
                gogosql_abstractions::connection_options::KEEP_ALIVE_SECONDS,
                "0",
            )
            .trim()
            .parse()
            .unwrap_or(0);
        if seconds == 0 || self.state() != SessionState::Open {
            return;
        }
        {
            let mut last = self.last_ping.lock();
            if last.elapsed() < Duration::from_secs(seconds) {
                return;
            }
            *last = Instant::now();
        }
        // Never waits: a busy connection is alive by definition.
        let Some(mut gate) = self.connection.try_lock() else {
            return;
        };
        // Open cursors mean the connection is in use, and a ping would end them on drivers that
        // cannot run another command while a result is pending.
        if !self.cursors.lock().is_empty() {
            return;
        }
        let sql = crate::connection_setup::ping_sql(self.provider.id().as_str());
        let failed = match gate.as_mut() {
            // Bounded: a connection a firewall dropped silently would otherwise block here (and
            // hold the gate) until the system's TCP timeout.
            Some(conn) => conn
                .execute_with(
                    sql,
                    &[],
                    &CommandOptions {
                        timeout_seconds: PING_TIMEOUT_SECONDS,
                        ..CommandOptions::default()
                    },
                    &CancellationToken::none(),
                )
                .is_err(),
            None => false,
        };
        if failed {
            self.check_alive(&mut gate);
            if self.state() == SessionState::Broken
                && gogosql_abstractions::connection_options::ReconnectPolicy::of(self.descriptor())
                    != gogosql_abstractions::connection_options::ReconnectPolicy::Never
                && !self.lost_transaction.load(Ordering::SeqCst)
            {
                drop(gate);
                self.reconnect_in_background();
            }
        }
    }

    /// Reopens a dead connection for the keep-alive on a short-lived thread, at most one per
    /// session at a time, under the session's lifetime (a close while reconnecting stops it).
    fn reconnect_in_background(self: &Arc<Self>) {
        if self.reconnecting.swap(true, Ordering::SeqCst) {
            return;
        }
        let session = Arc::clone(self);
        // Taken now, not on the thread: a close between this tick and the thread's start
        // cancels this very token, so the reopen never brings back a session the user closed.
        let lifetime = self.lifetime.lock().clone();
        let spawned = std::thread::Builder::new()
            .name("gogosql-reconnect".into())
            .spawn(move || {
                if session.open_under(&lifetime, Some(&lifetime)).is_ok() {
                    session.reopen_on_use.store(false, Ordering::SeqCst);
                    session.reconnected.store(true, Ordering::SeqCst);
                }
                session.reconnecting.store(false, Ordering::SeqCst);
            });
        if let Err(error) = spawned {
            // The next use reopens the connection instead.
            tracing::warn!(session = %self.id, %error, "cannot start the reconnect thread");
            self.reconnecting.store(false, Ordering::SeqCst);
        }
    }

    /// Whether the session reopened its connection on its own since the last call; true once.
    pub fn take_reconnected(&self) -> bool {
        self.reconnected.swap(false, Ordering::SeqCst)
    }

    /// Runs `work` on the connection, holding the gate.
    pub fn with_connection<R>(
        &self,
        work: impl FnOnce(&mut dyn DriverConnection) -> GgsResult<R>,
    ) -> GgsResult<R> {
        self.reopen_if_lost(&CancellationToken::none(), LostReport::Keep)?;
        let mut gate = self.enter_bounded()?;
        let conn = gate.as_mut().ok_or_else(Self::not_open)?;
        // Raw access may write or change the schema: open cursors close first.
        self.close_cursors_before(conn.as_mut());
        let outcome = work(conn.as_mut());
        self.after_work(&mut gate, &outcome);
        outcome
    }

    /// Runs a catalogue read on the connection, holding the gate. Unlike
    /// [`Session::with_connection`] it leaves open cursors alone where they survive it (see
    /// [`Session::close_cursors_a_read_would_end`]).
    pub(crate) fn with_reader<R>(
        &self,
        work: impl FnOnce(&mut dyn DriverConnection) -> GgsResult<R>,
    ) -> GgsResult<R> {
        self.with_reader_cancellable(&CancellationToken::none(), work)
    }

    /// [`Session::with_reader`] with a token that cancels the wait for the gate and, through
    /// the driver, the read itself; open cursors are treated the same way. The wait is bounded
    /// by [`GATE_WAIT`] like every catalogue read, whatever the token.
    pub(crate) fn with_reader_cancellable<R>(
        &self,
        cancel: &CancellationToken,
        work: impl FnOnce(&mut dyn DriverConnection) -> GgsResult<R>,
    ) -> GgsResult<R> {
        self.reopen_if_lost(cancel, LostReport::Keep)?;
        let mut gate = self.enter_within(cancel, Some(GATE_WAIT))?;
        let conn = gate.as_mut().ok_or_else(Self::not_open)?;
        self.close_cursors_a_read_would_end(conn.as_mut(), false);
        let registration = self.register_cancel(cancel);
        let outcome = work(conn.as_mut());
        if let Some(id) = registration {
            cancel.unregister(id);
        }
        self.after_work(&mut gate, &outcome);
        outcome
    }

    /// Like [`Session::with_connection`], with a token that cancels the wait for the gate and,
    /// through the driver, the work itself.
    pub fn with_connection_cancellable<R>(
        &self,
        cancel: &CancellationToken,
        work: impl FnOnce(&mut dyn DriverConnection) -> GgsResult<R>,
    ) -> GgsResult<R> {
        self.reopen_if_lost(cancel, LostReport::Keep)?;
        let mut gate = self.enter(cancel)?;
        let conn = gate.as_mut().ok_or_else(Self::not_open)?;
        self.close_cursors_before(conn.as_mut());
        let registration = self.register_cancel(cancel);
        let outcome = work(conn.as_mut());
        if let Some(id) = registration {
            cancel.unregister(id);
        }
        self.after_work(&mut gate, &outcome);
        outcome
    }

    /// Like [`Session::with_connection_cancellable`], for work that only reads (statements a
    /// classifier accepted as reads, run inside a read-only transaction): the user's open
    /// cursors stay open unless the read would end them (see
    /// [`Session::close_cursors_a_read_would_end`]).
    pub fn with_read_connection<R>(
        &self,
        cancel: &CancellationToken,
        work: impl FnOnce(&mut dyn DriverConnection) -> GgsResult<R>,
    ) -> GgsResult<R> {
        self.reopen_if_lost(cancel, LostReport::Keep)?;
        let mut gate = self.enter(cancel)?;
        let conn = gate.as_mut().ok_or_else(Self::not_open)?;
        self.close_cursors_a_read_would_end(conn.as_mut(), true);
        let registration = self.register_cancel(cancel);
        let outcome = work(conn.as_mut());
        if let Some(id) = registration {
            cancel.unregister(id);
        }
        self.after_work(&mut gate, &outcome);
        outcome
    }

    fn register_cancel(&self, cancel: &CancellationToken) -> Option<u64> {
        let handle = self.running_cancel.lock().clone()?;
        Some(cancel.on_cancel(move || handle()))
    }

    /// The descriptor the open connection was made with (password resolved, host and port of the
    /// tunnel), or the stored one when the session is not open. Backup tools and terminals
    /// connect with it, so they go through the same tunnel with the same password. Cheap: no
    /// command runs and no tunnel opens.
    pub fn connected_descriptor(&self) -> Arc<ConnectionDescriptor> {
        self.connected_as
            .read()
            .clone()
            .unwrap_or_else(|| Arc::new(self.descriptor().clone()))
    }

    /// The descriptor a new connection of this session would use (password command run, tunnel
    /// in place): for engine-specific side connections such as PostgreSQL's LISTEN.
    pub fn effective_descriptor(&self) -> GgsResult<ConnectionDescriptor> {
        crate::connection_setup::effective_descriptor(
            self.provider.as_ref(),
            self.descriptor(),
            &self.tunnel,
            &CancellationToken::none(),
        )
    }

    /// A second, private connection for long transfers, so the session's own stays free.
    pub fn open_private_connection(
        &self,
        cancel: &CancellationToken,
    ) -> GgsResult<Box<dyn DriverConnection>> {
        let effective = crate::connection_setup::effective_descriptor(
            self.provider.as_ref(),
            self.descriptor(),
            &self.tunnel,
            cancel,
        )?;
        let mut conn = self.provider.connect(&effective, cancel)?;
        crate::connection_setup::after_connect(
            self.provider.as_ref(),
            self.descriptor(),
            conn.as_mut(),
        )?;
        if self.descriptor().is_read_only {
            self.provider.apply_read_only(conn.as_mut())?;
        }
        Ok(conn)
    }

    /// The connection long writes of the session's database run on (a database copy), so their
    /// transactions and session switches (constraint checks off, IDENTITY_INSERT on) never
    /// touch the user's connection or a transaction pending on it. A private connection of the
    /// same descriptor where one reaches the same database; where it cannot (a database that
    /// lives in this connection only, see [`DatabaseProvider::database_is_per_connection`]), the
    /// session's own, refused with GGS-SES-0009 while the user has a transaction open on it.
    pub fn open_side_connection(
        &self,
        cancel: &CancellationToken,
    ) -> GgsResult<SideConnection<'_>> {
        if !self.provider.database_is_per_connection(self.descriptor()) {
            let conn = self.open_private_connection(cancel)?;
            return Ok(SideConnection::Private(Mutex::new(conn)));
        }
        if self.in_transaction() {
            return Err(crate::errors::side_work_needs_commit());
        }
        Ok(SideConnection::Shared(self))
    }

    // ---- execution ---------------------------------------------------------------------------

    /// Runs the request's statements in order, handing each outcome to `on_result` as soon as it
    /// is known. Read-only connections refuse unsafe statements (GGS-RO-0001) before they reach
    /// the engine. Cancelling `cancel` interrupts the running command through the driver and ends
    /// the call with [`GgsError::Cancelled`]; outcomes already handed over stay valid.
    pub fn execute(
        &self,
        request: &ExecutionRequest,
        context: &dyn TaskContext,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(StatementResult),
    ) -> GgsResult<()> {
        use gogosql_abstractions::connection_options::ReconnectPolicy;
        // A script that brackets itself in its own transaction (an all-or-nothing rebuild with
        // SQLite's foreign-key switch, which cannot change inside one, so a savepoint cannot hold
        // it; an Agent job change ending in COMMIT or ROLLBACK) must never end the user's own
        // pending work, so it is refused first.
        if request.options.needs_own_transaction() {
            self.refuse_inside_user_transaction()?;
        }
        if ReconnectPolicy::of(self.descriptor()) != ReconnectPolicy::ReconnectAndRetry {
            return self.execute_once(request, context, cancel, on_result);
        }
        // "Reconnect and run again": outcomes are held back until the first one that succeeded,
        // so a batch that met a dead connection before doing anything is run again on a fresh one
        // without showing the failure; once something ran, nothing is repeated.
        let mut held: Vec<StatementResult> = Vec::new();
        let mut passing = false;
        let first = {
            let mut sink = |r: StatementResult| {
                if passing {
                    on_result(r);
                } else if matches!(r, StatementResult::Error { .. }) {
                    held.push(r);
                } else {
                    passing = true;
                    for h in held.drain(..) {
                        on_result(h);
                    }
                    on_result(r);
                }
            };
            self.execute_once(request, context, cancel, &mut sink)
        };
        let died = self.state() == SessionState::Broken
            && self.reopen_on_use.load(Ordering::SeqCst)
            && !self.lost_transaction.load(Ordering::SeqCst);
        if !passing && died && !cancel.is_cancelled() {
            tracing::info!(session = %self.id, "the connection died; reconnecting and running the batch again");
            return self.execute_once(request, context, cancel, on_result);
        }
        for h in held {
            on_result(h);
        }
        first
    }

    fn execute_once(
        &self,
        request: &ExecutionRequest,
        context: &dyn TaskContext,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(StatementResult),
    ) -> GgsResult<()> {
        self.reopen_if_lost(cancel, LostReport::Deliver)?;
        // The gate is held for the whole batch, so nothing else can start a command while it runs.
        let mut gate = self.enter(cancel)?;
        let conn = gate.as_mut().ok_or_else(Self::not_open)?;
        // Running anything closes the cursors kept open by earlier runs; a change reported as
        // one closes is followed there, so the batch starts from the dialect read after it.
        self.close_all_cursors(conn.as_mut(), self.dialect().as_ref());
        let mut dialect = self.dialect();
        let registration = self.register_cancel(cancel);
        let outcome = self.run_batch(
            conn.as_mut(),
            &mut dialect,
            request,
            context,
            cancel,
            on_result,
        );
        if let Some(id) = registration {
            cancel.unregister(id);
        }
        // A change the server reported while the batch stopped (a cancel, a lost statement) is
        // still followed: the next run starts from the session's real state.
        if let Some(conn) = gate.as_mut() {
            self.follow_dialect(conn.as_mut(), &mut dialect, None, cancel);
        }
        match outcome {
            Ok(failed) => {
                if failed {
                    self.check_alive(&mut gate);
                }
                if let Some(conn) = gate.as_mut() {
                    self.sync_transaction_with_server(conn.as_mut());
                }
                Ok(())
            }
            Err(error) => {
                if !error.is_cancelled() {
                    self.check_alive(&mut gate);
                }
                Err(error)
            }
        }
    }

    /// **State** (GoF): the dialect a statement runs with is a snapshot of the session's state
    /// when it starts. After each statement it is read again from the connection when the server
    /// reported a change of the variables it depends on (MySQL's session-state tracking, which
    /// sees a `SET time_zone` inside a stored procedure too) or the statement's text sets one;
    /// the next statement, and every later command, uses the new snapshot.
    fn follow_dialect(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &mut Arc<dyn Dialect>,
        sql: Option<&str>,
        cancel: &CancellationToken,
    ) {
        // Both asked: the report is cleared even when the text already says so.
        let reported = conn.take_session_variables_changed();
        let typed = sql.is_some_and(|s| self.provider.statement_changes_dialect(s));
        let stale = self.dialect_stale.swap(false, Ordering::SeqCst);
        if !(reported || typed || stale) {
            return;
        }
        let Some(info) = self.server_info() else {
            return;
        };
        // Bounded by `cancel` and a timeout; a connection that died is not asked at all. A read
        // that fails keeps the snapshot and is tried again at the next use.
        let limits = crate::provider::PlanLimits::new(cancel, DIALECT_READ_TIMEOUT_SECONDS);
        let fresh = if conn.is_alive() && !cancel.is_cancelled() {
            self.provider.dialect_for_connection(&info, conn, limits)
        } else {
            Err(GgsError::Cancelled)
        };
        // Reading the variables reports nothing new.
        conn.take_session_variables_changed();
        match fresh {
            Ok(fresh) => {
                *self.dialect.write() = fresh.clone();
                *dialect = fresh;
            }
            Err(_) => self.dialect_stale.store(true, Ordering::SeqCst),
        }
    }

    /// Returns whether a statement failed (so the caller checks the connection is still alive).
    fn run_batch(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &mut Arc<dyn Dialect>,
        request: &ExecutionRequest,
        context: &dyn TaskContext,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(StatementResult),
    ) -> GgsResult<bool> {
        conn.script_started();
        let mut stopped_early = true;
        let outcome = self.run_statements(
            conn,
            dialect,
            request,
            context,
            cancel,
            on_result,
            &mut stopped_early,
        );
        // A failure of the last statement counts too: it does not stop the batch early, yet an
        // atomic script that failed there (its COMMIT refused) must still be rolled back.
        let failed = stopped_early || !matches!(outcome, Ok(false));
        let rolled_back = failed && request.options.rollback_on_error;
        if rolled_back {
            // An atomic script (a table rebuild) never leaves its transaction open; there may
            // be none left to roll back (SQLite's `INSERT OR ROLLBACK` already did).
            let _ = conn.rollback();
            self.transaction.lock().clear_pending();
        }
        // An ordinary script that ran to its end keeps what it set, even when its last statement
        // failed; a rolled-back one puts its switches back.
        conn.script_finished(stopped_early || outcome.is_err() || rolled_back);
        outcome
    }

    /// The statements of [`Session::run_batch`] in order; `stopped_early` is cleared once the
    /// last one has run (whatever its outcome) or every failure was passed over.
    #[allow(clippy::too_many_arguments)]
    fn run_statements(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &mut Arc<dyn Dialect>,
        request: &ExecutionRequest,
        context: &dyn TaskContext,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(StatementResult),
        stopped_early: &mut bool,
    ) -> GgsResult<bool> {
        // `GO n` repeats come from the request's plan: each pass runs the same statements, with
        // stop-on-error and cancel honoured between passes as between statements.
        let total = request.run_count();
        let mut any_failed = false;
        for (index, run) in request.runs().enumerate() {
            let statement = run.statement;
            cancel.check()?;
            context.report_fraction(
                index as f64 / total as f64,
                Some("Execution_RunningStatement"),
                &[(index + 1).to_string(), total.to_string()],
            );

            let last = index + 1 == total;
            let failed = self.execute_statement(
                conn,
                dialect.as_ref(),
                statement,
                request,
                last,
                cancel,
                on_result,
            );
            // Whatever its outcome, a statement that changed the session variables the dialect
            // was read from has the next one run with the dialect read again.
            self.follow_dialect(conn, dialect, Some(&statement.text), cancel);
            let failed = failed?;
            if !failed {
                for part in dialect
                    .statements_within(std::slice::from_ref(statement))
                    .iter()
                {
                    self.track_transaction(dialect.as_ref(), part);
                }
                let every = request.options.commit_every;
                if every > 0 && (index + 1) % every == 0 {
                    self.commit_batch_part(conn)?;
                }
            } else {
                any_failed = true;
                // A batch that failed may have begun or ended a transaction before that.
                if dialect.splitter_options().whole_batches && conn.is_alive() {
                    self.sync_transaction_with_server(conn);
                }
                // A dead connection cannot run the next statement either.
                if !last
                    && (request.options.stop_on_error
                        || request.options.rollback_on_error
                        || !conn.is_alive())
                {
                    return Ok(true);
                }
            }
        }
        *stopped_early = false;
        context.report_fraction(1.0, None, &[]);
        Ok(any_failed)
    }

    /// Runs one statement, handing each outcome over as soon as it is known; returns whether the
    /// statement failed. Result sets read before a failure are handed over first, then the
    /// messages, then the error: a batch whose second result divides by zero keeps its first grid.
    /// The results of a batch of several statements are handed over once it has run, each with
    /// the statement it came from where that is certain ([`batch::owners`]).
    #[allow(clippy::too_many_arguments)]
    fn execute_statement(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        statement: &StatementInfo,
        request: &ExecutionRequest,
        last: bool,
        cancel: &CancellationToken,
        emit: &mut dyn FnMut(StatementResult),
    ) -> GgsResult<bool> {
        let started = Instant::now();

        if self.descriptor().is_read_only
            && !classifier::is_read_only_safe(
                &statement.text,
                gogosql_sql::mcp_guard::McpEngine::from_provider(dialect.provider_id().as_str()),
                dialect.splitter_options(),
            )
        {
            // Only what is known to read is let through: on a read-only connection a false refusal
            // costs a retry elsewhere, while a false acceptance can cost the data.
            emit(StatementResult::Error {
                statement: statement.clone(),
                elapsed: Duration::ZERO,
                error: read_only_refusal(statement),
            });
            return Ok(true);
        }

        let mut messages: Vec<String> = Vec::new();
        let mut result_set_index = 0;
        let mut affected: i64 = 0;
        let parts = gogosql_sql::splitter::batch_parts(statement, dialect.splitter_options());
        let mut held: Vec<DriverResult> = Vec::new();
        let set_of = |statement: &StatementInfo, index: usize, result: DriverResult| {
            let DriverResult::Rows {
                columns,
                rows,
                truncated,
                describes_source,
            } = result
            else {
                return None;
            };
            let identity =
                identity::resolve(&columns, describes_source, self.descriptor(), dialect);
            Some(StatementResult::ResultSet(ResultSet {
                statement: statement.clone(),
                elapsed: started.elapsed(),
                result_set_index: index,
                columns: result_columns(&columns),
                rows: Arc::new(RowStore {
                    rows,
                    is_truncated: truncated,
                    cursor: None,
                }),
                identity,
            }))
        };

        let outcome = match self.begin_if_manual(conn, dialect, statement) {
            Err(error) => Err(error),
            Ok(())
                if last
                    && request.options.keep_cursor
                    && request.options.max_rows > 0
                    && cursor_eligible(statement, dialect)
                    && let Some(opened) =
                        self.open_cursor(conn, dialect, statement, request, started, cancel) =>
            {
                opened.map(|set| {
                    if let Some(set) = set {
                        emit(StatementResult::ResultSet(set));
                        result_set_index += 1;
                    }
                })
            }
            Ok(()) => {
                let options = CommandOptions {
                    max_rows: request.options.max_rows,
                    timeout_seconds: request.options.command_timeout_seconds,
                    in_transaction: self.transaction.lock().in_transaction(),
                    describe_source: true,
                };
                let mut on_result = |result: DriverResult| match result {
                    DriverResult::Affected(n) => affected += n.max(0),
                    DriverResult::Rows { ref columns, .. } if columns.is_empty() => {}
                    rows if !parts.is_empty() => held.push(rows),
                    rows => {
                        if let Some(set) = set_of(statement, result_set_index, rows) {
                            emit(set);
                            result_set_index += 1;
                        }
                    }
                };
                let mut on_message = |message: String| messages.push(message);
                conn.run_streaming(
                    &statement.text,
                    &[],
                    &options,
                    cancel,
                    &mut on_result,
                    &mut on_message,
                )
            }
        };
        let elapsed = started.elapsed();

        let owners = outcome
            .is_ok()
            .then(|| batch::owners(&parts, held.len(), dialect))
            .flatten();
        for (index, mut result) in held.into_iter().enumerate() {
            let owner = owners.as_ref().map(|o| o[index]);
            // The driver describes the first result of what it ran; the others are asked about
            // one by one, each by its own statement.
            if let Some(owner) = owner
                && let DriverResult::Rows {
                    columns,
                    describes_source,
                    ..
                } = &mut result
                && !*describes_source
                && let Some(origins) = conn.describe_result(&owner.text, cancel)
                && origins.len() == columns.len()
            {
                for (column, origin) in columns.iter_mut().zip(origins) {
                    column.origin = origin;
                }
                *describes_source = true;
            }
            // A set with its own statement is the first (and only) one of that statement.
            let (of, position) = owner.map_or((statement, index), |o| (o, 0));
            if let Some(set) = set_of(of, position, result) {
                emit(set);
                result_set_index += 1;
            }
        }

        if let Err(error) = &outcome
            && (error.is_cancelled() || cancel.is_cancelled())
        {
            return Err(GgsError::Cancelled);
        }

        // A batch can return rows and change data too: both are told.
        let changed = !parts.is_empty()
            && (affected > 0
                || matches!(
                    statement.kind,
                    StatementKind::SchemaChange | StatementKind::DataModification
                ));
        if outcome.is_ok() && (result_set_index == 0 || changed) {
            // No result set means the statement changed data or schema. Which of the two comes from
            // the statement's own keyword: drivers disagree on what they report for DDL.
            emit(if statement.kind == StatementKind::SchemaChange {
                StatementResult::SchemaChange {
                    statement: statement.clone(),
                    elapsed,
                }
            } else {
                StatementResult::AffectedRows {
                    statement: statement.clone(),
                    elapsed,
                    affected_rows: affected,
                }
            });
        }
        if !messages.is_empty() {
            emit(StatementResult::Messages {
                statement: statement.clone(),
                elapsed,
                messages,
            });
        }
        match outcome {
            Ok(()) => Ok(false),
            Err(error) => {
                let (statement, error) = self.translate(statement, &parts, &error);
                emit(StatementResult::Error {
                    statement: statement.clone(),
                    elapsed,
                    error,
                });
                Ok(true)
            }
        }
    }

    /// The error for the user and the statement it is about: the one of the batch's `parts` the
    /// engine's position falls in, else the whole `statement`.
    fn translate<'a>(
        &self,
        statement: &'a StatementInfo,
        parts: &'a [StatementInfo],
        error: &GgsError,
    ) -> (&'a StatementInfo, ErrorDetail) {
        let mut detail = self.translators.translate_statement_failure(error);
        // The engine's position is inside the statement; the editor wants it in the buffer.
        let position = detail
            .statement_offset
            .map(|offset| statement.start_offset + offset);
        let failed = position
            .and_then(|at| batch::part_at(parts, at))
            .unwrap_or(statement);
        detail.statement_text = Some(failed.text.clone());
        detail.statement_offset = Some(position.unwrap_or(failed.start_offset));
        (failed, detail)
    }

    /// Runs one statement outside [`Session::execute`] (an MCP client's statement) under the
    /// same transaction rules as the editor: a transaction is begun first in manual-commit mode,
    /// the driver is told whether a transaction is open, and what the statement does to the
    /// transaction is followed afterwards. Called with the gate held; the caller ends its batch
    /// with [`Session::sync_transaction_with_server`]. The session stays the one owner of its
    /// transaction state.
    pub(crate) fn run_tracked(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        statement: &StatementInfo,
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<Vec<DriverResult>> {
        self.begin_if_manual(conn, dialect, statement)?;
        let options = CommandOptions {
            in_transaction: self.transaction.lock().in_transaction(),
            ..options.clone()
        };
        let outcome = conn.run(&statement.text, &[], &options, cancel);
        // Whatever its outcome, a statement that set a variable the dialect depends on has the
        // next one built with the dialect read again.
        self.refresh_dialect(conn, Some(&statement.text), cancel);
        let (results, _) = outcome?;
        self.track_transaction(dialect, statement);
        Ok(results)
    }

    /// In manual-commit mode, opens a transaction before the first statement that can change
    /// something and leaves it open for the user to commit or roll back.
    fn begin_if_manual(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        statement: &StatementInfo,
    ) -> GgsResult<()> {
        let tx = *self.transaction.lock();
        if !tx.manual_commit || tx.in_transaction() || !self.needs_transaction(dialect, statement) {
            return Ok(());
        }
        conn.begin()?;
        self.transaction.lock().driver_transaction = true;
        Ok(())
    }

    /// Whether a statement may change something, so manual-commit mode opens the transaction
    /// before it. The whole text is read ([`classifier::may_change`]): a T-SQL batch whose
    /// first statement reads, `EXPLAIN ANALYZE DELETE`, a write behind a comment. Unsure means
    /// yes.
    fn needs_transaction(&self, dialect: &dyn Dialect, statement: &StatementInfo) -> bool {
        match statement.kind {
            StatementKind::TransactionControl => false,
            // DDL is transactional only on some engines; elsewhere it commits on its own and a
            // transaction around it would only mislead the pending indicator.
            StatementKind::SchemaChange
                if !self
                    .capabilities()
                    .contains(ProviderCapabilities::TRANSACTIONAL_DDL) =>
            {
                false
            }
            _ => may_change(dialect, &statement.text),
        }
    }

    /// Follows whether the user has a transaction open, from the statements that open and end one.
    fn track_transaction(&self, dialect: &dyn Dialect, statement: &StatementInfo) {
        let words = leading_words(&statement.text, dialect, 4);
        let Some(first) = words.first() else {
            return;
        };
        let second = words.get(1).map(String::as_str).unwrap_or("");
        let third = words.get(2).map(String::as_str).unwrap_or("");
        let transactional_ddl = self
            .capabilities()
            .contains(ProviderCapabilities::TRANSACTIONAL_DDL);
        let mut tx = self.transaction.lock();
        let effect = transaction_effect(first, second, third, &statement.text);
        // `SET autocommit = 0` classifies as a schema change, yet commits nothing: its effect on
        // the transaction mode is read before the implicit commit of DDL below.
        if let Some(TxEffect::Implicit(on)) = effect {
            tx.implicit_transactions = on;
            return;
        }
        // Engines without transactional DDL (MySQL, Oracle) commit implicitly around DDL.
        if statement.kind == StatementKind::SchemaChange && !transactional_ddl {
            tx.clear_pending();
            return;
        }
        match effect {
            Some(TxEffect::Begin) => tx.explicit_transaction = true,
            Some(TxEffect::End) => tx.clear_pending(),
            Some(TxEffect::Implicit(on)) => tx.implicit_transactions = on,
            // In implicit-transaction mode any change stays pending until COMMIT or ROLLBACK.
            None if tx.implicit_transactions
                && (statement.kind != StatementKind::Query
                    || may_change(dialect, &statement.text)) =>
            {
                tx.implicit_open = true;
            }
            None => {}
        }
    }

    /// After a batch: takes in what the server says about the transaction
    /// ([`DriverConnection::transaction_status`]). Skipped while a cursor keeps a result open on
    /// the connection.
    pub(crate) fn sync_transaction_with_server(&self, conn: &mut dyn DriverConnection) {
        if !self.cursors.lock().is_empty() {
            return;
        }
        match conn.transaction_status() {
            Some(Ok(server)) => self.transaction.lock().apply_server(server),
            Some(Err(error)) => {
                tracing::debug!(session = %self.id, %error, "the transaction state could not be read from the server");
            }
            None => {}
        }
    }

    // ---- server-side cursors -------------------------------------------------------------------

    /// Runs a query through a server-side cursor: reads `max_rows` rows (and one ahead) and, when
    /// more exist, keeps the cursor open for [`Session::fetch_cursor`]. `None` when the engine has
    /// no cursor or opening it failed: whatever was begun is undone and the statement runs the
    /// ordinary way (which reports a real error the usual way). `Some(Err)` when a native cursor
    /// executed the statement and it failed: that is the statement's error, and running it again
    /// would only double its cost and its timeout. `Some(Ok(None))` when a native cursor ran the
    /// statement and it returned no rows.
    fn open_cursor(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        statement: &StatementInfo,
        request: &ExecutionRequest,
        started: Instant,
        cancel: &CancellationToken,
    ) -> Option<GgsResult<Option<ResultSet>>> {
        let id = self.next_cursor.fetch_add(1, Ordering::SeqCst);
        let name = format!("gg_cursor_{id}");
        let Some(open) = dialect.open_cursor_sql(&name, &statement.text) else {
            return self.open_native_cursor(id, conn, dialect, statement, request, started, cancel);
        };
        let in_tx = self.transaction.lock().in_transaction();
        // Asked before the cursor (and any transaction it needs) opens: the fetches cannot say
        // which table the rows come from, the engine can say it of the statement itself.
        let described = conn.describe_result(&statement.text, cancel);
        let options = CommandOptions {
            max_rows: 0,
            timeout_seconds: request.options.command_timeout_seconds,
            in_transaction: true,
            describe_source: true,
        };
        let mut began = false;
        let mut savepoint = false;
        if in_tx || self.cursor_transaction.load(Ordering::SeqCst) {
            if conn.supports_savepoints() {
                conn.savepoint(CURSOR_SAVEPOINT).ok()?;
                savepoint = true;
            } else if in_tx {
                return None;
            }
        } else if dialect.cursor_needs_transaction() {
            conn.begin().ok()?;
            began = true;
        }
        let undo = |conn: &mut dyn DriverConnection| {
            if savepoint {
                let _ = conn.rollback_to_savepoint(CURSOR_SAVEPOINT);
                let _ = conn.release_savepoint(CURSOR_SAVEPOINT);
            }
            if began {
                let _ = conn.rollback();
            }
        };
        let handle = match conn.run(&open, &[], &options, cancel) {
            Ok((results, _)) => {
                let returned = results.into_iter().rev().find_map(|r| match r {
                    DriverResult::Rows { rows, .. } => rows.into_iter().next()?.into_iter().next(),
                    DriverResult::Affected(_) => None,
                });
                match returned {
                    None => name,
                    Some(gogosql_abstractions::Value::Int(h)) => h.to_string(),
                    Some(gogosql_abstractions::Value::UInt(h)) => h.to_string(),
                    Some(_) => {
                        undo(conn);
                        return None;
                    }
                }
            }
            Err(error) => {
                tracing::debug!(session = %self.id, %error, "opening a cursor failed; running the statement plainly");
                undo(conn);
                return None;
            }
        };
        let max = request.options.max_rows;
        let fetched = conn
            .run(
                &dialect.fetch_cursor_sql(&handle, max + 1),
                &[],
                &options,
                cancel,
            )
            .ok()
            .and_then(|(results, _)| {
                results.into_iter().rev().find_map(|r| match r {
                    DriverResult::Rows {
                        columns,
                        rows,
                        describes_source,
                        ..
                    } if !columns.is_empty() => Some((columns, rows, describes_source)),
                    _ => None,
                })
            });
        let Some((mut columns, mut rows, mut describes_source)) = fetched else {
            let _ = conn.run(&dialect.close_cursor_sql(&handle), &[], &options, cancel);
            undo(conn);
            return None;
        };
        let extra = dialect.cursor_fetch_extra_columns();
        columns.truncate(columns.len().saturating_sub(extra));
        drop_trailing(&mut rows, extra);
        if savepoint {
            let _ = conn.release_savepoint(CURSOR_SAVEPOINT);
        }
        let more = rows.len() > max;
        let ahead = if more {
            rows.split_off(max)
        } else {
            Vec::new()
        };
        if more {
            if began {
                self.cursor_transaction.store(true, Ordering::SeqCst);
            }
            self.cursors.lock().push(OpenCursor {
                id,
                handle,
                native: false,
                ahead,
            });
        } else {
            let _ = conn.run(&dialect.close_cursor_sql(&handle), &[], &options, cancel);
            if began {
                let _ = conn.commit();
            }
        }
        if !describes_source
            && let Some(origins) = described
            && origins.len() == columns.len()
        {
            for (column, origin) in columns.iter_mut().zip(origins) {
                column.origin = origin;
            }
            describes_source = true;
        }
        let identity = identity::resolve(&columns, describes_source, self.descriptor(), dialect);
        Some(Ok(Some(ResultSet {
            statement: statement.clone(),
            elapsed: started.elapsed(),
            result_set_index: 0,
            columns: result_columns(&columns),
            rows: Arc::new(RowStore {
                rows,
                is_truncated: more,
                cursor: more.then_some(id),
            }),
            identity,
        })))
    }

    /// The driver-side twin of [`Session::open_cursor`] (SQLite, DuckDB, MySQL, Oracle, ODBC):
    /// the driver keeps the statement's result open on the connection and reads on from it.
    #[allow(clippy::too_many_arguments)]
    fn open_native_cursor(
        &self,
        id: u64,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        statement: &StatementInfo,
        request: &ExecutionRequest,
        started: Instant,
        cancel: &CancellationToken,
    ) -> Option<GgsResult<Option<ResultSet>>> {
        let max = request.options.max_rows;
        let options = CommandOptions {
            max_rows: max + 1,
            timeout_seconds: request.options.command_timeout_seconds,
            in_transaction: self.transaction.lock().in_transaction(),
            describe_source: true,
        };
        let opened = match conn.open_row_cursor(&statement.text, &options, cancel) {
            Ok(Some(DriverResult::Rows {
                columns,
                rows,
                truncated,
                describes_source,
            })) if !columns.is_empty() => Some((columns, rows, truncated, describes_source)),
            // Executed, and it turned out to return no rows: done, not to be run again.
            Ok(Some(DriverResult::Affected(_))) => {
                conn.close_row_cursor();
                return Some(Ok(None));
            }
            Ok(_) => None,
            // The driver ran the statement and it failed: reported as is, never run twice.
            Err(error) => {
                conn.close_row_cursor();
                return Some(Err(error));
            }
        };
        let Some((columns, mut rows, open, describes_source)) = opened else {
            conn.close_row_cursor();
            return None;
        };
        // An exhausted cursor already handed over every row: they are all shown.
        let more = open && rows.len() > max;
        if more {
            let ahead = rows.split_off(max);
            self.cursors.lock().push(OpenCursor {
                id,
                handle: String::new(),
                native: true,
                ahead,
            });
        } else {
            conn.close_row_cursor();
        }
        let identity = identity::resolve(&columns, describes_source, self.descriptor(), dialect);
        Some(Ok(Some(ResultSet {
            statement: statement.clone(),
            elapsed: started.elapsed(),
            result_set_index: 0,
            columns: result_columns(&columns),
            rows: Arc::new(RowStore {
                rows,
                is_truncated: more,
                cursor: more.then_some(id),
            }),
            identity,
        })))
    }

    /// Whether the cursor is still open (running anything else on the session, ending a
    /// transaction or a write closes it).
    pub fn has_cursor(&self, cursor: u64) -> bool {
        self.cursors.lock().iter().any(|c| c.id == cursor)
    }

    /// The next `rows` rows of an open cursor (`0`: all the rest). `Ok(None)` when the cursor is
    /// no longer open; the caller then runs the statement again, telling the user. The cursor is
    /// closed once it has nothing more.
    pub fn fetch_cursor(
        &self,
        cursor: u64,
        rows: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<CursorBatch>> {
        self.reopen_if_lost(cancel, LostReport::Deliver)?;
        let mut gate = self.enter(cancel)?;
        let conn = gate.as_mut().ok_or_else(Self::not_open)?;
        let dialect = self.dialect();
        // Found and read under one lock, by id: the list may change between two locks.
        let Some((handle, native, mut out)) = self
            .cursors
            .lock()
            .iter_mut()
            .find(|c| c.id == cursor)
            .map(|c| (c.handle.clone(), c.native, std::mem::take(&mut c.ahead)))
        else {
            return Ok(None);
        };
        let options = CommandOptions {
            max_rows: 0,
            timeout_seconds: 0,
            in_transaction: true,
            describe_source: false,
        };
        let registration = self.register_cancel(cancel);
        // Read until `rows` are there plus one ahead (all of it for 0), in chunks.
        const CHUNK: usize = 50_000;
        let wanted = if rows == 0 { usize::MAX } else { rows + 1 };
        let mut exhausted = false;
        let mut failure = None;
        while out.len() < wanted {
            let chunk = (wanted - out.len()).min(CHUNK);
            if native {
                match conn.fetch_row_cursor(chunk, cancel) {
                    Ok(Some(got)) => {
                        let short = got.len() < chunk;
                        out.extend(got);
                        if short {
                            exhausted = true;
                            break;
                        }
                    }
                    Ok(None) => {
                        failure = Some(GgsError::database("the cursor was closed"));
                        break;
                    }
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
                continue;
            }
            match conn.run(
                &dialect.fetch_cursor_sql(&handle, chunk),
                &[],
                &options,
                cancel,
            ) {
                Ok((results, _)) => {
                    let mut got: Vec<Vec<gogosql_abstractions::Value>> = results
                        .into_iter()
                        .rev()
                        .find_map(|r| match r {
                            DriverResult::Rows { rows, .. } => Some(rows),
                            DriverResult::Affected(_) => None,
                        })
                        .unwrap_or_default();
                    let short = got.len() < chunk;
                    drop_trailing(&mut got, dialect.cursor_fetch_extra_columns());
                    out.extend(got);
                    if short {
                        exhausted = true;
                        break;
                    }
                }
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        if let Some(id) = registration {
            cancel.unregister(id);
        }
        if let Some(error) = failure {
            self.close_cursor_on(conn.as_mut(), dialect.as_ref(), cursor);
            if error.is_cancelled() || cancel.is_cancelled() {
                return Err(GgsError::Cancelled);
            }
            tracing::debug!(session = %self.id, %error, "a cursor fetch failed; the cursor is closed");
            // A connection that died during "Load more" breaks the session now, so the next
            // statement reconnects instead of failing once first.
            self.check_alive(&mut gate);
            return Ok(None);
        }
        let more = !exhausted && rows != 0 && out.len() > rows;
        let ahead = if more {
            out.split_off(rows)
        } else {
            Vec::new()
        };
        if more {
            if let Some(c) = self.cursors.lock().iter_mut().find(|c| c.id == cursor) {
                c.ahead = ahead;
            }
        } else {
            self.close_cursor_on(conn.as_mut(), dialect.as_ref(), cursor);
        }
        Ok(Some(CursorBatch { rows: out, more }))
    }

    /// Closes a cursor (a result tab closed); quietly does nothing when it is gone already.
    pub fn close_cursor(&self, cursor: u64) {
        if !self.has_cursor(cursor)
            || self
                .reopen_if_lost(&CancellationToken::none(), LostReport::Keep)
                .is_err()
        {
            return;
        }
        if let Ok(mut gate) = self.enter_bounded()
            && let Some(conn) = gate.as_mut()
        {
            let dialect = self.dialect();
            self.close_cursor_on(conn.as_mut(), dialect.as_ref(), cursor);
        }
    }

    fn close_cursor_on(&self, conn: &mut dyn DriverConnection, dialect: &dyn Dialect, cursor: u64) {
        let closed = {
            let mut cursors = self.cursors.lock();
            cursors
                .iter()
                .position(|c| c.id == cursor)
                .map(|i| cursors.remove(i))
        };
        let Some(closed) = closed else { return };
        if closed.native {
            conn.close_row_cursor();
            self.end_cursor_transaction_if_idle(conn, true);
            self.refresh_dialect_under_lifetime(conn);
            return;
        }
        let options = CommandOptions {
            in_transaction: true,
            ..Default::default()
        };
        let ok = conn
            .run(
                &dialect.close_cursor_sql(&closed.handle),
                &[],
                &options,
                &CancellationToken::new(),
            )
            .is_ok();
        self.end_cursor_transaction_if_idle(conn, ok);
        self.refresh_dialect_under_lifetime(conn);
    }

    /// Reads the session's dialect again when the server reported a change of the variables it
    /// depends on, or `sql` (a statement just run) sets one. Called after a cursor is read to its
    /// end or closed (the server's last report waited while the result was open), after each
    /// MCP statement, and whenever the gate is released ([`Gate`]'s drop), so every path that
    /// ran SQL on the connection leaves the dialect current.
    fn refresh_dialect(
        &self,
        conn: &mut dyn DriverConnection,
        sql: Option<&str>,
        cancel: &CancellationToken,
    ) {
        let mut dialect = self.dialect();
        self.follow_dialect(conn, &mut dialect, sql, cancel);
    }

    /// [`Session::refresh_dialect`] where no command's token applies (the gate's release, a
    /// cursor closed): the session's lifetime (a close) and the timeout bound it.
    fn refresh_dialect_under_lifetime(&self, conn: &mut dyn DriverConnection) {
        let lifetime = self.lifetime.lock().clone();
        self.refresh_dialect(conn, None, &lifetime);
    }

    /// Closes every open cursor: a new run, a write, or the end of a transaction.
    fn close_all_cursors(&self, conn: &mut dyn DriverConnection, dialect: &dyn Dialect) {
        let all = std::mem::take(&mut *self.cursors.lock());
        let mut ok = true;
        for c in all {
            if c.native {
                conn.close_row_cursor();
                continue;
            }
            let options = CommandOptions {
                in_transaction: true,
                ..Default::default()
            };
            ok &= conn
                .run(
                    &dialect.close_cursor_sql(&c.handle),
                    &[],
                    &options,
                    &CancellationToken::new(),
                )
                .is_ok();
        }
        self.end_cursor_transaction_if_idle(conn, ok);
        self.refresh_dialect_under_lifetime(conn);
    }

    /// Ends the transaction begun only for cursors once none is left: committed (it only read),
    /// or rolled back when closing failed (the transaction was aborted under the cursor).
    fn end_cursor_transaction_if_idle(&self, conn: &mut dyn DriverConnection, ok: bool) {
        if self.cursors.lock().is_empty() && self.cursor_transaction.swap(false, Ordering::SeqCst) {
            let _ = if ok { conn.commit() } else { conn.rollback() };
        }
    }

    /// The one rule for open cursors before a read that is not theirs (a catalogue read, an MCP
    /// read; the keep-alive ping skips a connection with open cursors instead): they are closed
    /// when the read ends the transaction they live in (`ends_transaction`, an MCP read in its
    /// own read-only transaction), or when the driver cannot run another command while a cursor
    /// is open ([`DriverConnection::keeps_cursor_across_commands`]). Closing them here keeps the
    /// session's list truthful: "Load more" then re-runs the statement and says so, instead of
    /// reading from a cursor the driver already dropped.
    fn close_cursors_a_read_would_end(
        &self,
        conn: &mut dyn DriverConnection,
        ends_transaction: bool,
    ) {
        let open = !self.cursors.lock().is_empty();
        if (ends_transaction && self.cursor_transaction.load(Ordering::SeqCst))
            || (open && !conn.keeps_cursor_across_commands())
        {
            let dialect = self.dialect();
            self.close_all_cursors(conn, dialect.as_ref());
        }
    }

    /// Closes the cursors before the transaction they may live in ends or is written to.
    fn close_cursors_before(&self, conn: &mut dyn DriverConnection) {
        if !self.cursors.lock().is_empty() || self.cursor_transaction.load(Ordering::SeqCst) {
            let dialect = self.dialect();
            self.close_all_cursors(conn, dialect.as_ref());
        }
    }

    // ---- transactions (manual-commit mode) ---------------------------------------------------

    /// Whether every statement commits on its own (the default).
    pub fn auto_commit(&self) -> bool {
        !self.transaction.lock().manual_commit
    }

    /// Switches manual-commit mode. Turning auto-commit back on commits what is pending, as
    /// is customary; an engine without transactions refuses manual mode.
    pub fn set_auto_commit(&self, auto_commit: bool) -> GgsResult<()> {
        if !auto_commit {
            if !self
                .capabilities()
                .contains(ProviderCapabilities::TRANSACTIONS)
            {
                return Err(crate::errors::no_transactions());
            }
            self.transaction.lock().manual_commit = true;
            return Ok(());
        }
        if self.has_pending_transaction() {
            self.commit()?;
        }
        self.transaction.lock().manual_commit = false;
        Ok(())
    }

    /// Whether a transaction is open that the user has to commit or roll back: one begun in
    /// manual-commit mode, or the user's own BEGIN.
    pub fn has_pending_transaction(&self) -> bool {
        self.transaction.lock().pending()
    }

    /// Whether the engine holds a transaction open on this connection: a pending one, or the
    /// implicit transaction MySQL `autocommit=0` and SQL Server `IMPLICIT_TRANSACTIONS ON` keep
    /// after every statement. Work that brackets itself in its own transaction (MCP reads) must
    /// not run then: beginning one would commit or nest the user's work.
    pub fn in_transaction(&self) -> bool {
        self.transaction.lock().in_transaction()
    }

    /// The one rule for work that opens and ends a transaction of its own: refused
    /// (GGS-SES-0010) while the user has one open on the connection, which it would end too.
    pub fn refuse_inside_user_transaction(&self) -> GgsResult<()> {
        if self.in_transaction() {
            return Err(crate::errors::atomic_script_needs_commit());
        }
        Ok(())
    }

    pub fn commit(&self) -> GgsResult<()> {
        self.end_transaction(true, &CancellationToken::none())
    }

    pub fn rollback(&self) -> GgsResult<()> {
        self.end_transaction(false, &CancellationToken::none())
    }

    /// Commits (`commit`) or rolls back what is pending; Stop (`cancel`) interrupts a COMMIT
    /// or ROLLBACK that waits on the server.
    pub fn end_transaction_cancellable(
        &self,
        commit: bool,
        cancel: &CancellationToken,
    ) -> GgsResult<()> {
        self.end_transaction(commit, cancel)
    }

    /// "Commit every N": commits what a running batch has pending, on the batch's own
    /// connection (the gate is already held).
    fn commit_batch_part(&self, conn: &mut dyn DriverConnection) -> GgsResult<()> {
        let tx = *self.transaction.lock();
        if !tx.pending() {
            return Ok(());
        }
        if tx.driver_transaction {
            conn.commit()?;
        } else {
            conn.execute("COMMIT", &[])?;
        }
        self.transaction.lock().clear_pending();
        Ok(())
    }

    fn end_transaction(&self, commit: bool, cancel: &CancellationToken) -> GgsResult<()> {
        // A transaction lost with its connection is reported here (GGS-TX-0002), not as
        // "session not open".
        self.reopen_if_lost(cancel, LostReport::Deliver)?;
        let mut gate = self.enter_within(cancel, Some(GATE_WAIT))?;
        let conn = gate.as_mut().ok_or_else(Self::not_open)?;
        self.close_cursors_before(conn.as_mut());
        let tx = *self.transaction.lock();
        if !tx.pending() {
            return Ok(());
        }
        let registration = self.register_cancel(cancel);
        let outcome = if tx.driver_transaction {
            if commit {
                conn.commit()
            } else {
                conn.rollback()
            }
        } else {
            conn.execute_with(
                if commit { "COMMIT" } else { "ROLLBACK" },
                &[],
                &CommandOptions::default(),
                cancel,
            )
            .map(|_| ())
        };
        if let Some(id) = registration {
            cancel.unregister(id);
        }
        match outcome {
            Ok(()) => {
                self.transaction.lock().clear_pending();
                Ok(())
            }
            Err(error) => {
                // A failed rollback leaves nothing worth committing either; a failed commit keeps
                // the transaction pending so the user can still roll it back.
                if !commit {
                    self.transaction.lock().clear_pending();
                }
                self.check_alive(&mut gate);
                Err(error)
            }
        }
    }

    /// Runs `work` as one transaction, holding the gate: what the grid writer and an import use.
    ///
    /// With nothing pending in auto-commit mode the work gets its own transaction, committed on
    /// success and rolled back on failure. In manual-commit mode with nothing pending, the work
    /// begins the transaction and leaves it open for the user; a failure rolls back only what the
    /// work did, which is all that transaction holds.
    ///
    /// When the user already has a transaction open, the work joins it inside a savepoint: a
    /// failure rolls back to the savepoint only, leaving the user's earlier uncommitted work open
    /// and intact; success releases the savepoint and leaves the transaction open. A driver without
    /// savepoints makes the work refused before anything runs (`Grid_CommitPendingFirst`, code
    /// GGS-TX-0001): the user's work is never rolled back silently.
    ///
    /// `cancel` interrupts the wait for the gate and, through the driver, a statement of the work
    /// (one waiting on a row lock); the work passes the same token to its statements.
    pub fn run_in_transaction<R>(
        &self,
        cancel: &CancellationToken,
        work: impl FnOnce(&mut dyn DriverConnection) -> GgsResult<R>,
    ) -> GgsResult<R> {
        self.reopen_if_lost(cancel, LostReport::Deliver)?;
        let mut gate = self.enter_within(cancel, Some(GATE_WAIT))?;
        let registration = self.register_cancel(cancel);
        let outcome = self.run_in_transaction_held(&mut gate, work);
        if let Some(id) = registration {
            cancel.unregister(id);
        }
        outcome
    }

    fn run_in_transaction_held<R>(
        &self,
        gate: &mut Gate<'_>,
        work: impl FnOnce(&mut dyn DriverConnection) -> GgsResult<R>,
    ) -> GgsResult<R> {
        let conn = gate.as_mut().ok_or_else(Self::not_open)?;
        self.close_cursors_before(conn.as_mut());
        let tx = *self.transaction.lock();

        // The savepoint path only when a transaction is known to be open: in an implicit mode
        // with nothing pending, SQL Server has no transaction yet and refuses SAVE TRANSACTION.
        if tx.pending() {
            if !conn.supports_savepoints() {
                return Err(GgsError::detailed(commit_pending_first()));
            }
            conn.savepoint(WRITE_SAVEPOINT)?;
            let outcome = work(conn.as_mut());
            return match outcome {
                Ok(value) => {
                    if let Err(error) = conn.release_savepoint(WRITE_SAVEPOINT) {
                        // What the work did stands inside the user's transaction either way.
                        tracing::warn!(session = %self.id, %error, "releasing the write savepoint failed");
                    }
                    Ok(value)
                }
                Err(work_error) => {
                    let rolled_back = conn.rollback_to_savepoint(WRITE_SAVEPOINT);
                    let result = match rolled_back {
                        // The savepoint itself outlives a rollback to it on most engines.
                        Ok(()) => {
                            let _ = conn.release_savepoint(WRITE_SAVEPOINT);
                            Err(work_error)
                        }
                        // The work's partial changes may still be inside the user's transaction:
                        // that must reach the user, never only the log. The transaction stays
                        // pending so the user can roll it back.
                        Err(rollback_error) => {
                            tracing::warn!(session = %self.id, %rollback_error, "rolling back to the write savepoint failed");
                            Err(crate::errors::savepoint_rollback_failed(
                                &work_error,
                                &rollback_error,
                            ))
                        }
                    };
                    self.check_alive(gate);
                    result
                }
            };
        }

        // An implicit mode with nothing pending: the engine opens the transaction with the
        // work itself, which then stays pending until the user's COMMIT.
        if tx.implicit_transactions {
            let outcome = work(conn.as_mut());
            if outcome.is_ok() {
                self.transaction.lock().implicit_open = true;
            } else {
                // Nothing was pending, so the rollback undoes only this work.
                if let Err(error) = conn.rollback() {
                    tracing::warn!(session = %self.id, %error, "rolling back after a failed write failed");
                }
                self.transaction.lock().clear_pending();
                self.check_alive(gate);
            }
            return outcome;
        }

        if tx.manual_commit {
            conn.begin()?;
            self.transaction.lock().driver_transaction = true;
            let outcome = work(conn.as_mut());
            if outcome.is_err() {
                // The transaction holds nothing but this work, so undoing it all undoes only it.
                if let Err(error) = conn.rollback() {
                    tracing::warn!(session = %self.id, %error, "rolling back after a failed write failed");
                }
                self.transaction.lock().clear_pending();
                self.check_alive(gate);
            }
            return outcome;
        }

        conn.begin()?;
        match work(conn.as_mut()) {
            Ok(value) => match conn.commit() {
                Ok(()) => Ok(value),
                Err(error) => {
                    let _ = conn.rollback();
                    self.check_alive(gate);
                    Err(error)
                }
            },
            Err(error) => {
                if let Err(rollback_error) = conn.rollback() {
                    tracing::warn!(session = %self.id, %rollback_error, "rollback failed");
                }
                self.check_alive(gate);
                Err(error)
            }
        }
    }

    // ---- activity monitor / session manager ---------------------------------

    /// The server's sessions, where the engine can list them; `None` where it cannot.
    pub fn activity(&self) -> GgsResult<Option<crate::RowSet>> {
        let Some(sql) = self.provider.activity_query() else {
            return Ok(None);
        };
        self.with_reader(|conn| conn.query(sql, &[])).map(Some)
    }

    /// Ends another server session. Refused on a read-only connection, which promises not to
    /// change the server, and where the engine has no such statement.
    pub fn kill_session(&self, session_id: &str) -> GgsResult<()> {
        let Some(sql) = self.provider.kill_session_sql(session_id) else {
            return Err(crate::errors::cannot_end_sessions());
        };
        if self.descriptor().is_read_only {
            let statement = StatementInfo {
                index: 0,
                length: sql.len(),
                text: sql,
                start_offset: 0,
                start_line: 1,
                kind: StatementKind::Other,
            };
            return Err(GgsError::detailed(read_only_refusal(&statement)));
        }
        self.with_connection(|conn| conn.execute(&sql, &[]))
            .map(|_| ())
    }

    // ---- metadata (cached; ids are hierarchical with '/' separators) --------------------------

    pub fn roots(&self) -> GgsResult<Vec<MetadataNode>> {
        self.roots_cancellable(&CancellationToken::none())
    }

    /// [`Session::roots`] that `cancel` stops: the wait for the connection and, through the
    /// driver, the catalogue read itself. A cached answer is returned without waiting.
    pub fn roots_cancellable(&self, cancel: &CancellationToken) -> GgsResult<Vec<MetadataNode>> {
        if let Some(cached) = self.metadata_cache.lock().get(ROOT_KEY) {
            return Ok(cached.clone());
        }
        let catalog = self.provider.catalog();
        let dialect = self.dialect();
        let mut roots = self.with_reader_cancellable(cancel, |conn| {
            catalog.roots(conn, dialect.as_ref(), self.descriptor())
        })?;
        self.place_under_database(&mut roots);
        // The server's jobs sit beside the databases when the explorer lists them
        // ([`Session::explorer_roots`]), not inside one.
        if self.own_database.is_none()
            && let Some(folder) = self.jobs_folder(cancel)?
        {
            roots.push(folder);
        }
        self.metadata_cache
            .lock()
            .insert(ROOT_KEY.to_string(), roots.clone());
        Ok(roots)
    }

    pub fn children(&self, node: &MetadataNode) -> GgsResult<Vec<MetadataNode>> {
        self.children_cancellable(node, &CancellationToken::none())
    }

    /// [`Session::children`] that `cancel` stops (see [`Session::roots_cancellable`]).
    pub fn children_cancellable(
        &self,
        node: &MetadataNode,
        cancel: &CancellationToken,
    ) -> GgsResult<Vec<MetadataNode>> {
        if let Some(owner) = self.owner_of(node) {
            return owner.children_cancellable(node, cancel);
        }
        if self.is_own_database_node(node) {
            return self.roots_cancellable(cancel);
        }
        if let Some(cached) = self.metadata_cache.lock().get(&node.id) {
            return Ok(cached.clone());
        }
        let children = if node.id == crate::jobs::JOBS_FOLDER_ID {
            self.job_nodes(node, cancel)?
        } else {
            let catalog = self.provider.catalog();
            let dialect = self.dialect();
            let mut children = self.with_reader_cancellable(cancel, |conn| {
                catalog.children(conn, dialect.as_ref(), node)
            })?;
            self.stamp_database(&mut children);
            children
        };
        self.metadata_cache
            .lock()
            .insert(node.id.clone(), children.clone());
        Ok(children)
    }

    /// The schedulers installed on the server ([`crate::jobs::detect_query`]); empty where the
    /// engine has none or the login cannot see them.
    pub fn job_flavours(&self) -> Vec<crate::jobs::JobFlavour> {
        self.job_flavours_cancellable(&CancellationToken::none())
            .unwrap_or_default()
    }

    /// [`Session::job_flavours`] that `cancel` stops; a cancel is an error, a login that cannot
    /// see the schedulers reads none.
    fn job_flavours_cancellable(
        &self,
        cancel: &CancellationToken,
    ) -> GgsResult<Vec<crate::jobs::JobFlavour>> {
        let engine = crate::admin::Engine::of(&self.provider.id());
        let Some(sql) = crate::jobs::detect_query(engine) else {
            return Ok(Vec::new());
        };
        match self.with_reader_cancellable(cancel, |conn| conn.query_strings(sql, &[])) {
            Ok(tokens) => Ok(crate::jobs::flavours_from(&tokens)),
            Err(error) if error.is_cancelled() || cancel.is_cancelled() => Err(GgsError::Cancelled),
            Err(_) => Ok(Vec::new()),
        }
    }

    /// The explorer's Jobs folder, where a scheduler is installed.
    fn jobs_folder(&self, cancel: &CancellationToken) -> GgsResult<Option<MetadataNode>> {
        let flavours = self.job_flavours_cancellable(cancel)?;
        if flavours.is_empty() {
            return Ok(None);
        }
        let mut folder = MetadataNode::folder(
            crate::jobs::JOBS_FOLDER_ID,
            crate::jobs::JOBS_FOLDER_KEY,
            None,
        );
        folder.attributes.insert(
            crate::jobs::FLAVOUR_ATTRIBUTE.into(),
            flavours
                .iter()
                .map(|f| f.token())
                .collect::<Vec<_>>()
                .join(","),
        );
        Ok(Some(folder))
    }

    /// The jobs the explorer has read (the Jobs folder's cached children), without reading the
    /// server: empty when the folder was never expanded.
    pub fn listed_jobs(&self) -> Vec<(crate::jobs::JobFlavour, crate::jobs::Job)> {
        self.metadata_cache
            .lock()
            .get(crate::jobs::JOBS_FOLDER_ID)
            .map(|nodes| nodes.iter().filter_map(job_of).collect())
            .unwrap_or_default()
    }

    /// The jobs of every scheduler named by the Jobs folder, as explorer nodes: the name, the
    /// schedule as annotation, and the job's fields as attributes (`enabled`, `schedule`,
    /// `description`, `body`, and the flavour). `cancel` stops the reads.
    fn job_nodes(
        &self,
        folder: &MetadataNode,
        cancel: &CancellationToken,
    ) -> GgsResult<Vec<MetadataNode>> {
        let tokens: Vec<String> = folder
            .attributes
            .get(crate::jobs::FLAVOUR_ATTRIBUTE)
            .map(|s| s.split(',').map(str::to_string).collect())
            .unwrap_or_default();
        let mut out = Vec::new();
        for flavour in crate::jobs::flavours_from(&tokens) {
            let (_, rows) =
                self.with_reader_cancellable(cancel, |conn| conn.query(flavour.list_query(), &[]))?;
            for row in rows {
                let texts: Vec<Option<String>> =
                    row.iter().map(|v| v.to_invariant_string()).collect();
                out.push(job_node(
                    folder,
                    flavour,
                    crate::jobs::Job::from_row(&texts),
                ));
            }
        }
        Ok(out)
    }

    pub fn detail(&self, node: &MetadataNode) -> GgsResult<Option<ObjectDetail>> {
        if let Some(owner) = self.owner_of(node) {
            return owner.detail(node);
        }
        let catalog = self.provider.catalog();
        let dialect = self.dialect();
        self.with_reader(|conn| catalog.detail(conn, dialect.as_ref(), node))
    }

    pub fn routine_definition(&self, node: &MetadataNode) -> GgsResult<Option<RoutineDefinition>> {
        if let Some(owner) = self.owner_of(node) {
            return owner.routine_definition(node);
        }
        let catalog = self.provider.catalog();
        let dialect = self.dialect();
        self.with_reader(|conn| catalog.routine_definition(conn, dialect.as_ref(), node))
    }

    pub fn table_definition(&self, node: &MetadataNode) -> GgsResult<Option<TableDefinition>> {
        self.table_definition_cancellable(node, &CancellationToken::none())
    }

    /// [`Session::table_definition`] that `cancel` stops (see [`Session::roots_cancellable`]).
    pub fn table_definition_cancellable(
        &self,
        node: &MetadataNode,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<TableDefinition>> {
        if let Some(owner) = self.owner_of(node) {
            return owner.table_definition_cancellable(node, cancel);
        }
        let catalog = self.provider.catalog();
        let dialect = self.dialect();
        self.with_reader_cancellable(cancel, |conn| {
            catalog.table_definition(conn, dialect.as_ref(), node)
        })
    }

    /// The foreign keys of other tables that point at table `node`, read with one catalogue
    /// query (on the node's own database); `None` where the engine has no such query or the
    /// node names no schema. Blocking: call it from a background task.
    pub fn referencing_keys_cancellable(
        &self,
        node: &MetadataNode,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<crate::information_schema::ReferencingKey>>> {
        if let Some(owner) = self.owner_of(node) {
            return owner.referencing_keys_cancellable(node, cancel);
        }
        let Some(schema) = node.schema_name.clone() else {
            return Ok(None);
        };
        let catalog = self.provider.catalog();
        let dialect = self.dialect();
        self.with_reader_cancellable(cancel, |conn| {
            catalog.referencing_keys(conn, dialect.as_ref(), &schema, &node.name)
        })
    }

    /// The collations a column can be given, read from the catalogue once and kept for the
    /// session's life (a server's collations do not change under a connection); empty where
    /// the engine lists none. Blocking: call it from a background task.
    pub fn collations(&self, cancel: &CancellationToken) -> GgsResult<Arc<Vec<String>>> {
        if let Some(cached) = self.collations.lock().clone() {
            return Ok(cached);
        }
        let catalog = self.provider.catalog();
        let dialect = self.dialect();
        let read =
            Arc::new(self.with_reader_cancellable(cancel, |conn| {
                catalog.collations(conn, dialect.as_ref())
            })?);
        *self.collations.lock() = Some(read.clone());
        Ok(read)
    }

    /// Asks the server for objects whose name contains `text` and finds each again in the tree,
    /// so it can be revealed and opened like any node: each comes with the ids of the nodes
    /// above it, root first. `None` where the engine cannot be asked; an object the tree does
    /// not show (a hidden schema) is left out.
    pub fn find_objects(&self, text: &str, limit: usize) -> GgsResult<Option<Vec<FoundNode>>> {
        self.find_objects_cancellable(text, limit, &CancellationToken::none())
    }

    /// [`Session::find_objects`] that `cancel` stops: the wait for the connection, the
    /// catalogue query and the walk to each hit's node. A search made stale by more typing
    /// gives the connection back at once.
    pub fn find_objects_cancellable(
        &self,
        text: &str,
        limit: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<FoundNode>>> {
        let catalog = self.provider.catalog();
        let dialect = self.dialect();
        let Some(found) = self.with_reader_cancellable(cancel, |conn| {
            catalog.find_objects(conn, dialect.as_ref(), text, limit)
        })?
        else {
            return Ok(None);
        };
        let mut out: Vec<(MetadataNode, Vec<String>)> = Vec::new();
        for object in found {
            if cancel.is_cancelled() {
                return Err(GgsError::Cancelled);
            }
            if let Some(hit) = self.locate(&object, cancel)?
                && !out.iter().any(|(n, _)| n.id == hit.0.id)
            {
                out.push(hit);
            }
        }
        // Where the explorer lists databases, the way to a hit starts at its database's node.
        if let Some(own) = self.default_database() {
            let database = MetadataNode::database_id(own);
            for (_, path) in &mut out {
                path.insert(0, database.clone());
            }
        }
        self.find_in_databases(text, limit, &mut out, cancel)?;
        Ok(Some(out))
    }

    /// Walks the (cached) tree to the node of a found object: into its schema, then the folder
    /// holding its kind first, the other folders after.
    fn locate(
        &self,
        object: &crate::provider::FoundObject,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<(MetadataNode, Vec<String>)>> {
        use gogosql_abstractions::MetadataNodeKind as K;
        let family = |kind: K| match kind {
            K::View | K::MaterializedView => 1,
            K::Procedure | K::Function => 2,
            K::Table => 0,
            _ => 3,
        };
        let is_it =
            |n: &MetadataNode| n.name == object.name && family(n.kind) == family(object.kind);
        let mut path = Vec::new();
        let mut level = self.roots_cancellable(cancel)?;
        if let Some(schema) = &object.schema {
            let container = level
                .iter()
                .find(|n| matches!(n.kind, K::Schema | K::Database) && n.name == *schema)
                .or_else(|| {
                    level.iter().find(|n| {
                        matches!(n.kind, K::Schema | K::Database)
                            && n.name.eq_ignore_ascii_case(schema)
                    })
                })
                .cloned();
            let Some(container) = container else {
                return Ok(None);
            };
            path.push(container.id.clone());
            level = self.children_cancellable(&container, cancel)?;
        }
        if let Some(node) = level.iter().find(|n| is_it(n)) {
            return Ok(Some((node.clone(), path)));
        }
        let folder_key = match family(object.kind) {
            0 => "Metadata_Tables",
            1 => "Metadata_Views",
            _ => "Metadata_Routines",
        };
        // Only the folders that can hold such an object: reading triggers or indexes to look for
        // a table would cost a round trip for nothing.
        let holds = |n: &&MetadataNode| {
            n.kind == K::Folder
                && matches!(
                    n.display_name_key.as_deref(),
                    Some("Metadata_Tables" | "Metadata_Views" | "Metadata_Routines")
                )
        };
        let mut folders: Vec<&MetadataNode> = level.iter().filter(holds).collect();
        folders.sort_by_key(|f| f.display_name_key.as_deref() != Some(folder_key));
        for folder in folders {
            if let Some(node) = self
                .children_cancellable(folder, cancel)?
                .into_iter()
                .find(|n| is_it(n))
            {
                path.push(folder.id.clone());
                return Ok(Some((node, path)));
            }
        }
        Ok(None)
    }

    /// Drops cached children of `scope` and of every node below it; `None` drops everything.
    pub fn invalidate(&self, scope: Option<&MetadataNode>) {
        if let Some(node) = scope
            && let Some(owner) = self.owner_of(node)
        {
            // A database node stands for everything its session read.
            let below =
                (node.kind != gogosql_abstractions::MetadataNodeKind::Database).then_some(node);
            owner.invalidate(below);
            return;
        }
        // Whatever completion read from the catalogue is stale along with it.
        *self.completion_cache.lock() = CompletionCache::default();
        let mut cache = self.metadata_cache.lock();
        let scope = match scope {
            None => {
                cache.clear();
                drop(cache);
                for session in self.database_sessions() {
                    session.invalidate(None);
                }
                return;
            }
            // Everything this session read lies in its own database.
            Some(node) if self.is_own_database_node(node) => {
                cache.clear();
                return;
            }
            Some(node) => node,
        };
        // Dropping the subtree root is not enough: descendants cached under their own ids would
        // otherwise survive a refresh and keep showing objects that no longer exist.
        let prefix = format!("{}/", scope.id);
        cache.retain(|key, _| key != &scope.id && !key.starts_with(&prefix));
    }

    // ---- scripting and plans -----------------------------------------------------------------

    pub fn can_script(&self, node: &MetadataNode, kind: ScriptKind) -> bool {
        self.provider.scripter().can_script(node, kind)
    }

    pub fn script(&self, node: &MetadataNode, kind: ScriptKind) -> GgsResult<Option<String>> {
        if let Some(owner) = self.owner_of(node) {
            return owner.script(node, kind);
        }
        let scripter = self.provider.scripter();
        if !scripter.can_script(node, kind) {
            return Ok(None);
        }
        let dialect = self.dialect();
        self.with_reader(|conn| scripter.script(conn, dialect.as_ref(), node, kind))
    }

    pub fn can_explain(&self) -> bool {
        self.provider.plan_reader().is_some()
    }

    /// The plan for `sql` with explain options (EXPLAIN ANALYZE, BUFFERS…). An engine that
    /// cannot honour an option answers with the plain plan; an engine without plan support says
    /// so rather than returning an empty plan. Stop (`cancel`) and the command timeout bound
    /// every statement the reader sends, as they bound a query.
    pub fn explain_with(
        &self,
        sql: &str,
        options: gogosql_abstractions::PlanOptions,
        cancel: &CancellationToken,
        timeout_seconds: u32,
    ) -> GgsResult<ExecutionPlan> {
        let Some(reader) = self.provider.plan_reader() else {
            return Err(crate::errors::no_plan_support());
        };
        if sql.trim().is_empty() {
            return Err(crate::errors::nothing_to_explain());
        }
        let dialect = self.dialect();
        // EXPLAIN ANALYZE runs the statement for real (on SQL Server and Oracle as well, where the
        // read-only tag is not enforced by the engine): a read-only connection lets through only
        // what is known to read, as running it would.
        if options.analyze && self.descriptor().is_read_only {
            let splitter = dialect.splitter_options();
            let engine =
                gogosql_sql::mcp_guard::McpEngine::from_provider(dialect.provider_id().as_str());
            for statement in dialect.split(sql) {
                if !classifier::is_read_only_safe(&statement.text, engine, splitter) {
                    return Err(GgsError::detailed(read_only_refusal(&statement)));
                }
            }
        }
        let limits = crate::provider::PlanLimits::new(cancel, timeout_seconds);
        self.with_connection_cancellable(cancel, |conn| {
            if !options.analyze {
                return reader.explain_with(conn, dialect.as_ref(), sql, options, limits);
            }
            // The analysed statements really run, under the transaction rules running them
            // follows: in manual-commit mode a write opens the transaction first and stays
            // pending for the user to commit or roll back, and what the server says about the
            // transaction afterwards is taken in.
            for statement in dialect.split(sql) {
                self.begin_if_manual(conn, dialect.as_ref(), &statement)?;
            }
            let plan = reader.explain_with(conn, dialect.as_ref(), sql, options, limits);
            self.sync_transaction_with_server(conn);
            plan
        })
    }

    /// Whether the engine can run a statement and report its real plan.
    pub fn can_analyze(&self) -> bool {
        self.provider
            .plan_reader()
            .is_some_and(|r| r.supports_analyze())
    }

    /// The engine's estimated plan for `sql`, within Stop and the command timeout.
    pub fn explain(
        &self,
        sql: &str,
        cancel: &CancellationToken,
        timeout_seconds: u32,
    ) -> GgsResult<ExecutionPlan> {
        self.explain_with(sql, Default::default(), cancel, timeout_seconds)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // A pending transaction is rolled back rather than left to the driver's whim.
        if let Some(mut conn) = self.connection.get_mut().take() {
            self.rollback_pending_quietly(conn.as_mut());
        }
    }
}

fn result_columns(columns: &[DriverColumn]) -> Vec<ResultColumn> {
    columns
        .iter()
        .enumerate()
        .map(|(ordinal, c)| ResultColumn {
            ordinal,
            name: c.name.clone(),
            engine_type_name: c.engine_type_name.clone(),
            kind: c.kind,
            hidden: c.hidden,
        })
        .collect()
}

/// The savepoint a write joining the user's transaction runs inside.
const WRITE_SAVEPOINT: &str = "ggs_write";
/// The savepoint that protects the user's transaction while a cursor is opened in it.
const CURSOR_SAVEPOINT: &str = "ggs_cursor";

/// Whether a statement can be read through a cursor: a plain query (SELECT, WITH, VALUES, TABLE)
/// that writes nothing and creates nothing (no INSERT/UPDATE/DELETE/MERGE, no SELECT INTO).
fn cursor_eligible(statement: &StatementInfo, dialect: &dyn Dialect) -> bool {
    if statement.kind != StatementKind::Query {
        return false;
    }
    let mut words = tokenizer::tokenize(&statement.text, Some(dialect.splitter_options()))
        .into_iter()
        .filter(|t| t.kind == tokenizer::TokenKind::Word || t.text == ";")
        .map(|t| t.text.to_ascii_uppercase());
    let Some(first) = words.next() else {
        return false;
    };
    matches!(first.as_str(), "SELECT" | "WITH" | "VALUES" | "TABLE")
        && words.all(|w| {
            !matches!(
                w.as_str(),
                "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "INTO" | ";"
            )
        })
}

/// The refusal of a write while the user's transaction is pending on a driver without savepoints.
pub fn commit_pending_first() -> ErrorDetail {
    let mut detail = ErrorDetail::new("Grid_CommitPendingFirst")
        .code("GGS-TX-0001")
        .severity(ErrorSeverity::Warning)
        .remediation("Remediation_CommitOrRollBackFirst");
    detail.correlation_id = CorrelationId::new();
    detail
}

/// What the first use after a lost connection reports when a transaction was pending: the server
/// rolled it back; the next use reopens the connection.
pub fn transaction_lost() -> ErrorDetail {
    let mut detail = ErrorDetail::new("Session_TransactionLost")
        .code("GGS-TX-0002")
        .severity(ErrorSeverity::Error)
        .connection_lost();
    detail.correlation_id = CorrelationId::new();
    detail
}

/// The refusal of a statement on a read-only connection.
pub fn read_only_refusal(statement: &StatementInfo) -> ErrorDetail {
    let mut detail = ErrorDetail::new("Error_ReadOnlyConnection")
        .code("GGS-RO-0001")
        .severity(ErrorSeverity::Error)
        .remediation("Remediation_UseWritableConnection");
    detail.correlation_id = CorrelationId::new();
    detail.statement_text = Some(statement.text.clone());
    detail.statement_offset = Some(statement.start_offset);
    detail
}

mod batch;
mod databases;
mod labels;
pub use databases::DatabaseHold;

#[cfg(test)]
mod tests;

/// An explorer node for a job of the Jobs folder.
pub fn job_node(
    folder: &MetadataNode,
    flavour: crate::jobs::JobFlavour,
    job: crate::jobs::Job,
) -> MetadataNode {
    let mut node = MetadataNode::new(
        // A scheduler that lets two jobs share a name (pgAgent) lists its id: the node is told
        // apart by it.
        MetadataNode::child_id(
            &format!("{}/{}", folder.id, flavour.token()),
            if job.id.is_empty() {
                &job.name
            } else {
                &job.id
            },
        ),
        job.name.clone(),
        gogosql_abstractions::MetadataNodeKind::Job,
    );
    node.parent_id = Some(folder.id.clone());
    let schedule = job.schedule.trim().to_string();
    node.annotation = (!schedule.is_empty()).then(|| schedule.clone());
    let a = &mut node.attributes;
    a.insert(
        crate::jobs::FLAVOUR_ATTRIBUTE.into(),
        flavour.token().into(),
    );
    a.insert("enabled".into(), job.enabled.to_string());
    a.insert("schedule".into(), schedule);
    a.insert("description".into(), job.description.trim().to_string());
    a.insert("body".into(), job.body);
    if !job.database.is_empty() {
        a.insert("database".into(), job.database);
    }
    if !job.id.is_empty() {
        a.insert("job_id".into(), job.id);
    }
    node
}

/// The job an explorer node of the Jobs folder stands for, with its scheduler.
pub fn job_of(node: &MetadataNode) -> Option<(crate::jobs::JobFlavour, crate::jobs::Job)> {
    if node.kind != gogosql_abstractions::MetadataNodeKind::Job {
        return None;
    }
    let a = &node.attributes;
    let flavour = crate::jobs::JobFlavour::from_token(a.get(crate::jobs::FLAVOUR_ATTRIBUTE)?)?;
    let text = |k: &str| a.get(k).cloned().unwrap_or_default();
    Some((
        flavour,
        crate::jobs::Job {
            name: node.name.clone(),
            enabled: crate::jobs::is_true(&text("enabled")),
            schedule: text("schedule"),
            description: text("description"),
            body: text("body"),
            database: text("database"),
            id: text("job_id"),
        },
    ))
}

/// Drops the `extra` columns a cursor fetch adds after the query's own from every row.
fn drop_trailing(rows: &mut [Vec<gogosql_abstractions::Value>], extra: usize) {
    if extra > 0 {
        for row in rows {
            row.truncate(row.len().saturating_sub(extra));
        }
    }
}
