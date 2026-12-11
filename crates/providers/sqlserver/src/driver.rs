//! Adapter: SQL Server through `tiberius`, an async TDS client, behind the synchronous
//! [`DriverConnection`] contract.
//!
//! Each connection owns a current-thread tokio runtime and drives tiberius with `block_on`, so the
//! layers above stay synchronous and every TDS token is decoded on the calling thread (which is
//! what lets [`crate::tap`] read the messages and row counts tiberius does not return).
//!
//! Cancelling: tiberius 0.12 cannot send a TDS attention. A side connection running `KILL <spid>`
//! needs ALTER ANY CONNECTION, which ordinary logins do not have, so it would cancel only for
//! administrators. The connection instead keeps a clone of its socket and shuts it down: the
//! running command ends at once for any login, the server rolls back what it was doing, and the
//! next command reconnects transparently. What lived only in that server session (temporary
//! tables, SET options, an open transaction) is gone, as it would be after a KILL. When a transaction
//! was open, the next command does not pretend otherwise: it fails once with an error saying the
//! transaction was rolled back, so a later COMMIT cannot succeed by doing nothing.

use crate::provider::EntraSignIn;
use crate::tap::{Outcome, TapEvent, TapLog, TapSummary, TdsTap};
use crate::values;
use futures_util::TryStreamExt;
use gogosql_abstractions::{
    CancellationToken, ErrorDetail, GgsError, GgsResult, ServerInfo, Value,
};
use gogosql_data::{
    CancelHandle, ColumnOrigin, CommandOptions, DriverColumn, DriverConnection, DriverResult,
    Parameter,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tiberius::{AuthMethod, Client, Column, Config, EncryptionLevel, Query, QueryItem, SqlBrowser};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

type TdsClient = Client<Compat<TcpStream>>;

/// How long a login may take before it is given up, the usual 15-second login timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// How many statement descriptions are remembered per connection.
const DESCRIBE_CACHE_LIMIT: usize = 256;

/// One live SQL Server connection.
pub struct SqlServerConnection {
    runtime: tokio::runtime::Runtime,
    config: Config,
    /// Entra ID sign-in: every login, reconnects included, takes a token that is still valid.
    entra: Option<EntraSignIn>,
    client: Option<TdsClient>,
    /// A second handle on the client's socket, shut down to cancel.
    socket: Arc<Mutex<Option<std::net::TcpStream>>>,
    /// Set when the socket was shut down on purpose.
    cancelled: Arc<AtomicBool>,
    tap: TapLog,
    dispatch: tracing::Dispatch,
    /// `sp_describe_first_result_set` answers per statement text.
    describe_cache: HashMap<String, Option<Vec<Option<ColumnOrigin>>>>,
    /// SHOWPLAN, FMTONLY, NOEXEC or PARSEONLY is on: statements are described, not run, and a
    /// description of their result would itself come back as a plan.
    statements_not_executed: bool,
    /// A transaction is open on the server. Owned by the server's own reports alone: the
    /// transaction ENVCHANGE tokens of every batch and `@@TRANCOUNT` when it is asked
    /// ([`Self::note_transaction`]), never the caller's idea of it.
    transaction_open: bool,
    /// The wire was dropped while a transaction was open: the server rolled it back.
    transaction_lost: bool,
    /// The wire was dropped after a cancel or a timeout: the next command reports that the
    /// session's SET options and temporary tables are gone.
    session_reset: bool,
    /// The last login went without TLS, credentials included: reported with the server's
    /// identity so the user sees it.
    login_plaintext: bool,
}

impl SqlServerConnection {
    /// Opens a connection, giving up when `cancel` fires.
    pub fn open(
        config: Config,
        entra: Option<EntraSignIn>,
        cancel: &CancellationToken,
    ) -> GgsResult<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| GgsError::other(format!("Could not start the SQL Server driver: {e}")))?;
        let tap = TapLog::default();
        let mut connection = Self {
            runtime,
            config,
            entra,
            client: None,
            socket: Arc::new(Mutex::new(None)),
            cancelled: Arc::new(AtomicBool::new(false)),
            dispatch: TdsTap::dispatch(tap.clone()),
            tap,
            describe_cache: HashMap::new(),
            statements_not_executed: false,
            transaction_open: false,
            transaction_lost: false,
            session_reset: false,
            login_plaintext: false,
        };
        connection.connect(cancel)?;
        Ok(connection)
    }

    fn connect(&mut self, cancel: &CancellationToken) -> GgsResult<()> {
        self.client = None;
        self.cancelled.store(false, Ordering::SeqCst);
        self.statements_not_executed = false;
        if let Some(entra) = &mut self.entra {
            let token = entra.token(cancel)?.to_string();
            self.config.authentication(AuthMethod::aad_token(token));
        }
        let config = self.config.clone();
        let opened = self.runtime.block_on(async {
            tokio::select! {
                result = tokio::time::timeout(CONNECT_TIMEOUT, connect_tds(config)) => Some(result),
                _ = wait_for(cancel) => None,
            }
        });
        match opened {
            None => Err(GgsError::Cancelled),
            Some(Err(_)) => Err(connect_timeout_error(&self.config.get_addr().to_string())),
            Some(Ok(result)) => {
                let (client, socket) = result.map_err(translate)?;
                self.login_plaintext = !client.login_encrypted();
                self.client = Some(client);
                *self.socket.lock() = Some(socket);
                Ok(())
            }
        }
    }

    /// Reconnects when the last command was cancelled or timed out, which left the wire unusable.
    fn ensure_connected(&mut self, cancel: &CancellationToken) -> GgsResult<()> {
        if self.client.is_none() {
            tracing::info!("Reconnecting to SQL Server after a cancelled or interrupted command");
            self.connect(cancel)?;
        }
        Ok(())
    }

    /// What the server said about its transaction: the one place the flag is set.
    fn note_transaction(&mut self, open: bool) {
        self.transaction_open = open;
    }

    /// Forgets the client after a failure that leaves the wire in an unknown state.
    fn drop_client(&mut self) {
        if self.transaction_open {
            self.transaction_open = false;
            self.transaction_lost = true;
        } else if self.client.is_some() {
            self.session_reset = true;
        }
        self.client = None;
        if let Some(socket) = self.socket.lock().take() {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }

    /// Runs `sql` and collects every result set, with the tap installed.
    fn execute(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
        let (results, messages, failure) =
            self.execute_partial(sql, params, options, cancel, None, Bound::Interruptible)?;
        match failure {
            Some(error) => Err(error),
            None => Ok((results, messages)),
        }
    }

    /// Runs `sql` and returns what was read before any error together with the error, so a batch
    /// whose second statement fails still shows the first statement's result. The outer `Err` is
    /// for failures before anything could be read (no connection, cancelled up front, timeout).
    /// With a `sink`, the first result set's rows go to it batch by batch as they arrive
    /// instead of being kept. `bound` says how the batch may be cut off (see [`Bound`]).
    fn execute_partial(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
        mut sink: Option<&mut StreamSink<'_>>,
        bound: Bound,
    ) -> GgsResult<(Vec<DriverResult>, Vec<String>, Option<GgsError>)> {
        cancel.check()?;
        // A Stop that landed after the previous batch had finished (or while the session was
        // idle) shut the socket down behind a client that still looks usable: drop it now, so
        // this command reconnects cleanly instead of failing on the dead wire as "cancelled".
        if self.cancelled.swap(false, Ordering::SeqCst) {
            self.drop_client();
        }
        if std::mem::take(&mut self.transaction_lost) {
            return Err(transaction_lost_error());
        }
        self.ensure_connected(cancel)?;
        let reset_notice = std::mem::take(&mut self.session_reset).then(session_reset_notice);
        let (text, binds) = rewrite_parameters(sql, params);

        // Cancelling the user's command shuts the socket down from whichever thread cancels. An
        // optional step is never interrupted on the wire: its bound lives on the server.
        let registration = (bound == Bound::Interruptible).then(|| {
            let socket = self.socket.clone();
            let cancelled = self.cancelled.clone();
            cancel.on_cancel(move || {
                cancelled.store(true, Ordering::SeqCst);
                if let Some(s) = socket.lock().as_ref() {
                    let _ = s.shutdown(std::net::Shutdown::Both);
                }
            })
        });

        self.tap.clear();
        let max_rows = options.max_rows;
        let timeout = (options.timeout_seconds > 0)
            .then(|| Duration::from_secs(u64::from(options.timeout_seconds)));
        let tap = self.tap.clone();
        let runtime = &self.runtime;
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| GgsError::other("The connection is closed."))?;
        // tiberius 0.12 panics (`todo!`) on some column types it cannot decode, `sql_variant`
        // above all (`SELECT * FROM sys.configurations`). The panic is caught here and becomes an
        // error, and the wire, left mid-stream, is dropped and reopened on the next command.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tracing::dispatcher::with_default(&self.dispatch, || {
                runtime.block_on(async {
                    let work = collect(client, &text, binds, max_rows, &tap, sink.as_deref_mut());
                    match timeout {
                        Some(limit) => tokio::time::timeout(limit, work).await.ok(),
                        None => Some(work.await),
                    }
                })
            })
        }));
        if let Some(registration) = registration {
            cancel.unregister(registration);
        }
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(panic) => {
                let _ = self.tap.take();
                self.drop_client();
                let detail = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default();
                return Err(unreadable_result_error(&detail));
            }
        };
        // Context changes are read first, so a transaction begun by this very batch is known to
        // be lost when the batch is cut off below.
        let TapSummary {
            outcomes,
            mut messages,
            database,
            transaction,
        } = self.tap.take();
        if let Some(open) = transaction {
            self.note_transaction(open);
        }
        let mut database_unknown = false;
        if let Some(name) = database {
            self.describe_cache.clear();
            // A reconnect after Stop or a timeout must land in the same database.
            match name {
                Some(name) => self.config.database(name),
                None => database_unknown = true,
            }
        }

        let (sets, failure) = match outcome {
            None => {
                self.drop_client();
                return Err(gogosql_data::cancel::timeout_error(options.timeout_seconds));
            }
            Some((sets, Some(error))) => {
                let stopped = self.cancelled.load(Ordering::SeqCst) || cancel.is_cancelled();
                let wire_broken = matches!(
                    error,
                    tiberius::error::Error::Io { .. } | tiberius::error::Error::Protocol(_)
                );
                if drops_wire(bound, stopped, wire_broken) {
                    self.drop_client();
                }
                let failure = if stopped && bound == Bound::Interruptible {
                    GgsError::Cancelled
                } else {
                    translate_in(error, sql)
                };
                (sets, Some(failure))
            }
            Some((sets, None)) => (sets, None),
        };
        // The sink refused a batch (a write failed, or Stop between batches): the rest of the
        // result was left on the wire, which is reopened on the next command.
        if sink.is_some_and(|sink| sink.failure.is_some()) {
            self.drop_client();
        }

        if database_unknown {
            self.refresh_database();
        }
        if let Some(notice) = reset_notice {
            messages.insert(0, notice);
        }
        Ok((assemble(sets, &outcomes), messages, failure))
    }

    /// Asks the server for the current database when its ENVCHANGE text was ambiguous, and keeps
    /// it for reconnecting. Nothing is learnt when the wire is already gone.
    fn refresh_database(&mut self) {
        if self.client.is_none() {
            return;
        }
        if let Ok((_, rows)) = self.query("SELECT DB_NAME()", &[])
            && let Some(name) = rows
                .into_iter()
                .next()
                .and_then(|row| row.into_iter().next())
                .and_then(|value| value.to_invariant_string())
        {
            self.config.database(name);
        }
    }

    /// `run` with the partial results kept: the statement's own results, described where the
    /// engine can say where their columns come from, and the failure that ended the batch.
    fn run_partial(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<DriverResult>, Vec<String>, Option<GgsError>)> {
        let mode_change = plan_mode_change(sql);
        let (mut results, messages, failure) =
            self.execute_partial(sql, params, options, cancel, None, Bound::Interruptible)?;
        // A batch that failed after switching a mode on may have left it on: describing is
        // given up until a later batch switches it off, rather than describing a plan.
        if let Some(on) = mode_change
            && (failure.is_none() || on)
        {
            self.statements_not_executed = on;
        }
        // Only lexed when there is something to forget, so a large script is not read twice.
        if !self.describe_cache.is_empty() && is_context_change(sql) {
            // A changed table may have a different key now.
            self.describe_cache.clear();
        }

        // Only a statement the user wrote, that returned rows, is described, and only its first
        // result: that is the one sp_describe_first_result_set speaks for.
        let first_rows = results
            .iter()
            .position(|r| matches!(r, DriverResult::Rows { .. }));
        if let Some(index) = first_rows
            && failure.is_none()
            && params.is_empty()
            && !self.statements_not_executed
            && options.describe_source
            && !self.transaction_open
            && wants_description(sql)
            && !cancel.is_cancelled()
            && let Some(origins) = self.describe(sql, options, cancel)
            && let DriverResult::Rows {
                columns,
                describes_source,
                ..
            } = &mut results[index]
            && origins.len() == columns.len()
        {
            for (column, origin) in columns.iter_mut().zip(origins) {
                column.origin = origin;
            }
            *describes_source = true;
        }
        Ok((results, messages, failure))
    }

    /// Asks the engine where the first result's columns come from. Errors mean "it cannot say"
    /// (a temporary table, a dynamic statement), never a failure of the user's statement.
    ///
    /// It is optional work, so it is bounded on the server and never by cutting the wire: a
    /// `SET LOCK_TIMEOUT` makes a schema lock end it with error 1222 while the session (its
    /// temporary tables and SET options) survives. Stop is checked before and after it; the
    /// client-side timeout is only a much longer hard bound against a server that stops
    /// answering.
    fn describe(
        &mut self,
        sql: &str,
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> Option<Vec<Option<ColumnOrigin>>> {
        if let Some(cached) = self.describe_cache.get(sql) {
            return cached.clone();
        }
        let described = self.describe_uncached(sql, describe_lock_timeout_ms(options), cancel);
        if cancel.is_cancelled() {
            // A Stop is not an answer: try again next time.
            return described;
        }
        // Only an answer is kept: a lock timeout or another failure may not happen next time.
        if described.is_some() {
            if self.describe_cache.len() >= DESCRIBE_CACHE_LIMIT {
                self.describe_cache.clear();
            }
            self.describe_cache
                .insert(sql.to_string(), described.clone());
        }
        described
    }

    fn describe_uncached(
        &mut self,
        sql: &str,
        lock_timeout_ms: u32,
        cancel: &CancellationToken,
    ) -> Option<Vec<Option<ColumnOrigin>>> {
        let options = CommandOptions {
            timeout_seconds: DESCRIBE_HARD_LIMIT_SECONDS,
            ..CommandOptions::default()
        };
        let params: Vec<Parameter> = vec![("@describe_sql".into(), Value::Text(sql.to_string()))];
        let (results, _, failure) = self
            .execute_partial(
                &describe_batch(lock_timeout_ms),
                &params,
                &options,
                cancel,
                None,
                Bound::ServerSide,
            )
            .ok()?;
        if failure.is_some() || cancel.is_cancelled() {
            return None;
        }
        let DriverResult::Rows { columns, rows, .. } = results
            .into_iter()
            .find(|r| matches!(r, DriverResult::Rows { .. }))?
        else {
            return None;
        };
        Some(origins_from_description(&columns, &rows))
    }
}

/// How a batch may be cut off before it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    /// The user's own command: Stop and the timeout shut the socket down, and the session is
    /// reopened (and reported as reset) on the next command.
    Interruptible,
    /// An optional step the driver adds after the user's statement: bounded on the server, so
    /// neither Stop nor a server error ever costs the session. Only the hard client limit, which
    /// fires when the server stops answering, still drops the wire.
    ServerSide,
}

/// Whether a batch that ended in an error leaves a wire that must be dropped: a broken one
/// always, a stopped one only when Stop had shut it down (an interruptible batch).
pub fn drops_wire(bound: Bound, stopped: bool, wire_broken: bool) -> bool {
    wire_broken || (stopped && bound == Bound::Interruptible)
}

/// The longest the optional result description may wait on a lock, in seconds.
pub const DESCRIBE_TIMEOUT_SECONDS: u32 = 10;

/// The client-side hard bound of the description, for a server that stops answering.
pub const DESCRIBE_HARD_LIMIT_SECONDS: u32 = 120;

/// The description's lock timeout in milliseconds: the fixed bound, or the statement's own
/// timeout when that is shorter.
pub fn describe_lock_timeout_ms(options: &CommandOptions) -> u32 {
    let seconds = match options.timeout_seconds {
        0 => DESCRIBE_TIMEOUT_SECONDS,
        own => own.min(DESCRIBE_TIMEOUT_SECONDS),
    };
    seconds * 1000
}

/// The description batch: `sp_describe_first_result_set` under a lock timeout, inside TRY so a
/// failure never aborts the batch. It runs with a parameter, so through `sp_executesql`, whose
/// scope the `SET LOCK_TIMEOUT` does not outlive: the session's own lock timeout is back once
/// the batch ends (`SET LOCK_TIMEOUT` takes no variable, so it could not be restored by hand).
pub fn describe_batch(lock_timeout_ms: u32) -> String {
    format!(
        "SET LOCK_TIMEOUT {lock_timeout_ms}; \
         BEGIN TRY \
         EXEC sp_describe_first_result_set @tsql = @describe_sql, @params = NULL, \
         @browse_information_mode = 1; \
         END TRY BEGIN CATCH \
         RETURN; \
         END CATCH;"
    )
}

/// Reads `sp_describe_first_result_set` rows into one origin per visible column, in order.
pub fn origins_from_description(
    columns: &[DriverColumn],
    rows: &[Vec<Value>],
) -> Vec<Option<ColumnOrigin>> {
    let index = |name: &str| {
        columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    };
    let text = |row: &Vec<Value>, i: Option<usize>| {
        i.and_then(|i| row.get(i))
            .and_then(|v| v.to_invariant_string())
            .filter(|s| !s.is_empty())
    };
    let flag = |row: &Vec<Value>, i: Option<usize>| match i.and_then(|i| row.get(i)) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Int(n)) => *n != 0,
        _ => false,
    };
    let (hidden, ordinal) = (index("is_hidden"), index("column_ordinal"));
    let (database, schema, table, column) = (
        index("source_database"),
        index("source_schema"),
        index("source_table"),
        index("source_column"),
    );
    let (identity, unique, updateable, computed) = (
        index("is_identity_column"),
        index("is_part_of_unique_key"),
        index("is_updateable"),
        index("is_computed_column"),
    );

    // Browse mode lists every column of the key it uses, adding the ones the query left out as
    // hidden rows: the key's size per table, so a result holding only part of it is not
    // taken for keyed.
    // A key column selected twice is still one column of the key: count distinct sources.
    type TableKey = (Option<String>, Option<String>, String);
    let mut key_columns: std::collections::HashMap<TableKey, std::collections::HashSet<String>> =
        Default::default();
    for row in rows.iter().filter(|row| flag(row, unique)) {
        if let (Some(table), Some(source)) = (text(row, table), text(row, column)) {
            key_columns
                .entry((text(row, database), text(row, schema), table))
                .or_default()
                .insert(source);
        }
    }
    let key_sizes: std::collections::HashMap<TableKey, usize> = key_columns
        .into_iter()
        .map(|(table, columns)| (table, columns.len()))
        .collect();
    let mut visible: Vec<(i64, Option<ColumnOrigin>)> = rows
        .iter()
        // Browse mode adds the key columns the query left out as hidden ones; they are not part
        // of the result the user sees.
        .filter(|row| !flag(row, hidden))
        .map(|row| {
            let position = match ordinal.and_then(|i| row.get(i)) {
                Some(Value::Int(n)) => *n,
                _ => i64::MAX,
            };
            let origin = match (text(row, table), text(row, column)) {
                (Some(table), Some(column)) => Some(ColumnOrigin {
                    key_columns: flag(row, unique)
                        .then(|| {
                            key_sizes
                                .get(&(text(row, database), text(row, schema), table.clone()))
                                .copied()
                        })
                        .flatten(),
                    catalog: text(row, database),
                    schema: text(row, schema),
                    table,
                    column,
                    is_key: flag(row, unique),
                    is_auto_increment: flag(row, identity),
                    is_expression: flag(row, computed),
                    is_read_only: !flag(row, updateable),
                }),
                _ => None,
            };
            (position, origin)
        })
        .collect();
    visible.sort_by_key(|(position, _)| *position);
    visible.into_iter().map(|(_, origin)| origin).collect()
}

/// One result set as collected from the wire.
pub struct CollectedSet {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
    pub truncated: bool,
}

/// Opens the TCP connection (through the SQL Browser for a named instance), logs in, and follows
/// one Azure SQL redirection.
///
/// With encryption turned off ([`EncryptionLevel::Off`]) TDS still wraps the login packet in TLS,
/// so the password never travels in clear when the server can do TLS. When that handshake fails
/// (a server offering only TLS 1.0/1.1, a certificate or cipher rustls refuses) and the server
/// did not demand encryption, the login is retried once without TLS at all
/// ([`EncryptionLevel::NotSupported`]), which is what turning encryption off asks for. The
/// session then reports `Connection_LoginNotEncrypted` with the server's identity.
async fn connect_tds(mut config: Config) -> tiberius::Result<(TdsClient, std::net::TcpStream)> {
    match connect_routed(config.clone()).await {
        Err(e) if plaintext_fallback(&config, &e) => {
            tracing::warn!("TLS login handshake failed ({e}); retrying without encryption");
            config.encryption(EncryptionLevel::NotSupported);
            connect_routed(config).await
        }
        other => other,
    }
}

/// Whether a failed login may be retried without TLS: only when the user turned encryption off,
/// the configuration does not verify the server's identity (a CA file, a pinned fingerprint or
/// a client certificate demand TLS), the server did not insist on TLS (it would refuse a
/// plaintext login anyway), and the server's certificate was not refused (the credentials never
/// go to an endpoint that failed its identity check).
fn plaintext_fallback(config: &Config, error: &tiberius::error::Error) -> bool {
    config.get_encryption() == EncryptionLevel::Off
        && !config.requires_tls_login()
        && matches!(
            error,
            tiberius::error::Error::TlsHandshake {
                server_requires: false,
                certificate_rejected: false,
                ..
            }
        )
}

async fn connect_routed(mut config: Config) -> tiberius::Result<(TdsClient, std::net::TcpStream)> {
    for _ in 0..2 {
        let tcp = TcpStream::connect_named(&config).await?;
        tcp.set_nodelay(true)?;
        // A second handle on the same socket, kept to shut it down from another thread.
        let std_socket = tcp.into_std()?;
        let handle = std_socket.try_clone()?;
        let tcp = TcpStream::from_std(std_socket)?;
        match Client::connect(config.clone(), tcp.compat_write()).await {
            Ok(client) => return Ok((client, handle)),
            Err(tiberius::error::Error::Routing { host, port }) => {
                config.host(&host);
                config.port(port);
            }
            Err(e) => return Err(e),
        }
    }
    Err(tiberius::error::Error::Protocol(
        "The server redirected the connection more than once.".into(),
    ))
}

async fn wait_for(cancel: &CancellationToken) {
    while !cancel.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Where [`DriverConnection::stream_rows`] sends the first result set's rows while they are read.
struct StreamSink<'a> {
    batcher: gogosql_data::RowBatcher<'a>,
    /// The streamed result's columns, once its metadata arrived.
    columns: Option<Vec<DriverColumn>>,
    /// Index of the streamed set among the collected ones.
    set: Option<usize>,
    /// Why the sink stopped taking rows.
    failure: Option<GgsError>,
    cancel: &'a CancellationToken,
}

/// The [`DriverColumn`]s of a result set's metadata.
fn driver_columns(columns: &[Column]) -> Vec<DriverColumn> {
    columns
        .iter()
        .map(|c| {
            DriverColumn::new(
                c.name(),
                values::type_name(c.column_type()),
                values::value_kind(c.column_type()),
            )
        })
        .collect()
}

async fn collect(
    client: &mut TdsClient,
    sql: &str,
    binds: Vec<values::Bound>,
    max_rows: usize,
    tap: &TapLog,
    mut sink: Option<&mut StreamSink<'_>>,
) -> (Vec<CollectedSet>, Option<tiberius::error::Error>) {
    // Without parameters the text goes as a plain batch: wrapped in sp_executesql, a temporary
    // table created by the statement would vanish when it returned.
    let started = if binds.is_empty() {
        client.simple_query(sql).await
    } else {
        let mut query = Query::new(sql);
        for bound in binds {
            query.bind(bound);
        }
        query.query(client).await
    };
    let mut stream = match started {
        Ok(stream) => stream,
        Err(error) => return (Vec::new(), Some(error)),
    };
    let mut sets: Vec<CollectedSet> = Vec::new();
    loop {
        // An error ends the batch, but what was read before it is kept; tiberius drains the rest
        // of the wire before the next command.
        let item = match stream.try_next().await {
            Ok(Some(item)) => item,
            Ok(None) => break,
            Err(error) => return (sets, Some(error)),
        };
        match item {
            QueryItem::Metadata(meta) => {
                if let Some(sink) = sink.as_deref_mut()
                    && sink.columns.is_none()
                {
                    sink.columns = Some(driver_columns(meta.columns()));
                    sink.set = Some(sets.len());
                }
                tap.push(TapEvent::ResultStart(sets.len()));
                sets.push(CollectedSet {
                    columns: meta.columns().to_vec(),
                    rows: Vec::new(),
                    truncated: false,
                });
            }
            QueryItem::Row(row) => {
                if sets.is_empty() {
                    continue;
                }
                // The rest of the result is still read, because the wire has to be drained before
                // the next command, but it is not converted or kept. Nothing is cancelled, so a
                // transaction the user has open (`CommandOptions::in_transaction`) is never at risk.
                let index = sets.len() - 1;
                let set = &mut sets[index];
                if let Some(sink) = sink.as_deref_mut()
                    && sink.set == Some(index)
                {
                    // Streamed: counted, converted and handed over, never kept.
                    if max_rows > 0 && sink.batcher.rows_seen() >= max_rows {
                        set.truncated = true;
                        continue;
                    }
                    let value = row
                        .cells()
                        .map(|(_, data)| values::to_value(data))
                        .collect();
                    let columns = sink.columns.as_deref().unwrap_or_default();
                    let handed = sink
                        .cancel
                        .check()
                        .and_then(|()| sink.batcher.push(columns, value));
                    if let Err(error) = handed {
                        sink.failure = Some(error);
                        return (sets, None);
                    }
                    continue;
                }
                if max_rows > 0 && set.rows.len() >= max_rows {
                    set.truncated = true;
                    continue;
                }
                set.rows.push(
                    row.cells()
                        .map(|(_, data)| values::to_value(data))
                        .collect(),
                );
            }
        }
    }
    (sets, None)
}

/// Puts the collected result sets and the counted statements in the order the batch produced
/// them.
fn assemble(sets: Vec<CollectedSet>, outcomes: &[Outcome]) -> Vec<DriverResult> {
    let mut sets: Vec<Option<CollectedSet>> = sets.into_iter().map(Some).collect();
    let mut results = Vec::new();
    let to_rows = |set: CollectedSet| DriverResult::Rows {
        columns: driver_columns(&set.columns),
        rows: set.rows,
        truncated: set.truncated,
        describes_source: false,
    };
    for outcome in outcomes {
        match outcome {
            Outcome::Rows(i) => {
                if let Some(set) = sets.get_mut(*i).and_then(Option::take) {
                    results.push(to_rows(set));
                }
            }
            Outcome::Affected(n) => results.push(DriverResult::Affected(
                i64::try_from(*n).unwrap_or(i64::MAX),
            )),
        }
    }
    // Anything the tap did not see (tracing compiled out) still reaches the caller.
    results.extend(sets.into_iter().flatten().map(to_rows));
    results
}

/// Turns the binding names the dialect writes (`@p0`) into tiberius' positional `@P1..@Pn`,
/// outside strings, quoted identifiers and comments, as the shared tokenizer places them with
/// SQL Server's rules (`N'…'`, brackets, nested comments). Text the tokenizer cannot place (an
/// unterminated string) is copied as is.
///
/// A NULL value is written as the literal `NULL` instead of being bound: a bound NULL needs a
/// declared type, and no type converts implicitly to every column type (an `nvarchar` NULL is
/// refused by `varbinary` and `image` columns). Only the non-NULL values are bound.
pub fn rewrite_parameters(sql: &str, params: &[Parameter]) -> (String, Vec<values::Bound>) {
    use gogosql_sql::Dialect;
    use gogosql_sql::tokenizer::{TokenKind, tokenize_checked};
    if params.is_empty() {
        return (sql.to_string(), Vec::new());
    }
    let names: Vec<&str> = params
        .iter()
        .map(|(name, _)| name.trim_start_matches('@'))
        .collect();
    // The positional number of each bound (non-NULL) parameter.
    let mut bound = 0;
    let slots: Vec<Option<usize>> = params
        .iter()
        .map(|(_, value)| {
            (!matches!(value, gogosql_abstractions::Value::Null)).then(|| {
                bound += 1;
                bound
            })
        })
        .collect();
    let dialect = crate::dialect::SqlServerDialect::instance();
    let (tokens, _) = tokenize_checked(sql, Some(dialect.splitter_options()));
    let mut out = String::with_capacity(sql.len() + 8);
    let mut copied = 0;
    for token in &tokens {
        if token.kind != TokenKind::Word {
            continue;
        }
        // `@@name` is a server variable, never a parameter.
        let Some(word) = token.text.strip_prefix('@').filter(|w| !w.starts_with('@')) else {
            continue;
        };
        let Some(position) = names
            .iter()
            .position(|n| !n.is_empty() && n.eq_ignore_ascii_case(word))
        else {
            continue;
        };
        out.push_str(&sql[copied..token.start]);
        match slots[position] {
            Some(n) => {
                let _ = write!(out, "@P{n}");
            }
            None => out.push_str("NULL"),
        }
        copied = token.start + token.text.len();
    }
    out.push_str(&sql[copied..]);
    (
        out,
        params
            .iter()
            .filter(|(_, value)| !matches!(value, gogosql_abstractions::Value::Null))
            .map(|(_, value)| values::to_parameter(value))
            .collect(),
    )
}

/// **Iterator** (GoF): the words of a batch as SQL Server lexes them. Comments, strings and
/// quoted names are skipped, so text inside them never passes for a keyword, and a leading
/// comment does not hide the first keyword.
fn words(sql: &str) -> impl Iterator<Item = &str> {
    use gogosql_sql::Dialect;
    let dialect = crate::dialect::SqlServerDialect::instance();
    gogosql_sql::tokenizer::Tokens::new(sql, Some(dialect.splitter_options()))
        .filter(|t| t.kind == gogosql_sql::TokenKind::Word)
        .map(|t| t.text)
}

/// Whether a statement turns on a mode in which statements are described instead of run: the
/// last `SET <options> ON|OFF` of the batch whose option list names one of those modes.
pub fn plan_mode_change(sql: &str) -> Option<bool> {
    const MODES: &[&str] = &[
        "SHOWPLAN_XML",
        "SHOWPLAN_ALL",
        "SHOWPLAN_TEXT",
        "FMTONLY",
        "NOEXEC",
        "PARSEONLY",
    ];
    let mut words = words(sql).peekable();
    let mut found = None;
    while let Some(word) = words.next() {
        if !word.eq_ignore_ascii_case("SET") {
            continue;
        }
        let mut names_mode = false;
        while let Some(option) = words.peek().copied() {
            if option.eq_ignore_ascii_case("SET") {
                break;
            }
            words.next();
            let on = option.eq_ignore_ascii_case("ON");
            if on || option.eq_ignore_ascii_case("OFF") {
                if names_mode {
                    found = Some(on);
                }
                break;
            }
            names_mode |= MODES.iter().any(|m| m.eq_ignore_ascii_case(option));
        }
    }
    found
}

/// Whether the description of a statement's first result is worth asking for.
fn wants_description(sql: &str) -> bool {
    words(sql)
        .next()
        .is_some_and(|w| w.eq_ignore_ascii_case("SELECT") || w.eq_ignore_ascii_case("WITH"))
}

/// [`translate`] for an error raised by `sql`: SQL Server reports the line of the batch, which
/// becomes an offset (at the name the message quotes when it quotes one) so the editor can
/// underline the exact place.
pub fn translate_in(error: tiberius::error::Error, sql: &str) -> GgsError {
    let line = match &error {
        tiberius::error::Error::Server(token) => Some(token.line() as usize),
        _ => None,
    };
    match translate(error) {
        GgsError::Database {
            message,
            sql_state,
            engine_code,
            position: None,
        } => {
            let position = line.and_then(|line| {
                gogosql_data::diagnostics::offset_from_line(
                    sql,
                    line,
                    gogosql_data::diagnostics::quoted_in_message(&message),
                )
            });
            GgsError::Database {
                message,
                sql_state,
                engine_code,
                position,
            }
        }
        other => other,
    }
}

/// The engine's error, with its number kept for the translator's remediation hints.
pub fn translate(error: tiberius::error::Error) -> GgsError {
    match error {
        tiberius::error::Error::Server(token) => GgsError::Database {
            message: token.message().to_string(),
            // SqlException.State is the error's state number, not a SQLSTATE; SQL Server reports
            // no SQLSTATE through this driver, so none is set.
            sql_state: None,
            engine_code: Some(token.code().to_string()),
            position: None,
        },
        tiberius::error::Error::Io { message, .. } => GgsError::connection_lost(message),
        tiberius::error::Error::TlsHandshake {
            certificate_rejected: true,
            message,
            ..
        } => certificate_rejected_error(&message),
        tiberius::error::Error::TlsHandshake {
            server_requires,
            message,
            ..
        } => tls_handshake_error(server_requires, &message),
        tiberius::error::Error::TlsUnavailable => tls_unavailable_error(),
        other => GgsError::Database {
            message: other.to_string(),
            sql_state: None,
            engine_code: None,
            position: None,
        },
    }
}

impl DriverConnection for SqlServerConnection {
    /// The same description a plain run gets (`sp_describe_first_result_set` under a lock
    /// timeout, cached per text), for a result read through `sp_cursoropen`, whose fetches carry
    /// no browse information. Not inside the user's transaction, as for a plain run: a failed
    /// description there could doom it under `XACT_ABORT`.
    fn describe_result(
        &mut self,
        sql: &str,
        cancel: &CancellationToken,
    ) -> Option<Vec<Option<ColumnOrigin>>> {
        if self.transaction_open
            || self.statements_not_executed
            || !wants_description(sql)
            || cancel.is_cancelled()
        {
            return None;
        }
        self.describe(sql, &CommandOptions::default(), cancel)
    }

    fn run(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
        let (results, messages, failure) = self.run_partial(sql, params, options, cancel)?;
        match failure {
            Some(error) => Err(error),
            None => Ok((results, messages)),
        }
    }

    /// The statement's own count from `@@ROWCOUNT`, read in the same batch: a trigger's
    /// statements send counts of their own (DONEINPROC tokens, like the statement's under
    /// `sp_executesql`), which the tokens alone cannot tell apart, while `@@ROWCOUNT` after the
    /// statement is the statement's.
    fn execute_counted(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
    ) -> GgsResult<i64> {
        let batch = format!("{sql};\nSELECT CAST(@@ROWCOUNT AS bigint) AS ggs_rowcount");
        let (results, _) = self.run(&batch, params, options, cancel)?;
        Ok(results
            .iter()
            .rev()
            .find_map(|r| match r {
                DriverResult::Rows { rows, .. } => rows
                    .first()
                    .and_then(|row| gogosql_data::information_schema::int(row, 0)),
                DriverResult::Affected(_) => None,
            })
            .unwrap_or(-1))
    }

    /// Hands over the results read before a failing statement, then the failure. The results of
    /// one batch are handed over once the batch has been read: the order of row sets and row
    /// counts is only known from the tap at the end.
    fn run_streaming(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        cancel: &CancellationToken,
        on_result: &mut dyn FnMut(DriverResult),
        on_message: &mut dyn FnMut(String),
    ) -> GgsResult<()> {
        let (results, messages, failure) = self.run_partial(sql, params, options, cancel)?;
        results.into_iter().for_each(&mut *on_result);
        messages.into_iter().for_each(&mut *on_message);
        failure.map_or(Ok(()), Err)
    }

    /// Streams the first result set: its rows are handed over batch by batch while they come
    /// off the wire, so an export never holds the whole table.
    fn stream_rows(
        &mut self,
        sql: &str,
        params: &[Parameter],
        options: &CommandOptions,
        batch_size: usize,
        cancel: &CancellationToken,
        on_batch: &mut gogosql_data::RowBatchSink<'_>,
    ) -> GgsResult<()> {
        cancel.check()?;
        let mut sink = StreamSink {
            batcher: gogosql_data::RowBatcher::new(batch_size, on_batch),
            columns: None,
            set: None,
            failure: None,
            cancel,
        };
        let (_, _, failure) = self.execute_partial(
            sql,
            params,
            options,
            cancel,
            Some(&mut sink),
            Bound::Interruptible,
        )?;
        if let Some(error) = sink.failure.take().or(failure) {
            return Err(error);
        }
        let columns = sink.columns.take().unwrap_or_default();
        sink.batcher.finish(&columns)
    }

    fn server_info(&mut self) -> GgsResult<ServerInfo> {
        let (_, rows) = self.query(
            "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128)), DB_NAME()",
            &[],
        )?;
        let row = rows.into_iter().next().unwrap_or_default();
        let text = |i: usize| {
            row.get(i)
                .and_then(|v| v.to_invariant_string())
                .unwrap_or_default()
        };
        let info = ServerInfo::new("Microsoft SQL Server", text(0), text(1));
        Ok(if self.login_plaintext {
            info.with_notice("Connection_LoginNotEncrypted")
        } else {
            info
        })
    }

    fn begin(&mut self) -> GgsResult<()> {
        self.transaction_lost = false;
        self.execute(
            "BEGIN TRANSACTION",
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .map(|_| ())
    }

    /// A transaction lost to a dropped connection fails here instead of committing nothing.
    fn commit(&mut self) -> GgsResult<()> {
        self.execute(
            "IF @@TRANCOUNT > 0 COMMIT TRANSACTION",
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .map(|_| ())
    }

    fn rollback(&mut self) -> GgsResult<()> {
        // The server already rolled a lost transaction back; that is what was asked for.
        self.transaction_lost = false;
        self.execute(
            "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION",
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .map(|_| ())
    }

    /// SQL Server names a savepoint with SAVE TRANSACTION.
    fn savepoint(&mut self, name: &str) -> GgsResult<()> {
        self.execute(
            &format!("SAVE TRANSACTION {}", quote_savepoint(name)),
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .map(|_| ())
    }

    /// Rolling back to a savepoint leaves the transaction open, as the contract needs.
    fn rollback_to_savepoint(&mut self, name: &str) -> GgsResult<()> {
        self.execute(
            &format!("ROLLBACK TRANSACTION {}", quote_savepoint(name)),
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .map(|_| ())
    }

    /// SQL Server has no statement that releases a savepoint; it lapses with the transaction.
    fn release_savepoint(&mut self, _name: &str) -> GgsResult<()> {
        Ok(())
    }

    fn cancel_handle(&self) -> Option<CancelHandle> {
        let socket = self.socket.clone();
        let cancelled = self.cancelled.clone();
        Some(Box::new(move || {
            cancelled.store(true, Ordering::SeqCst);
            if let Some(s) = socket.lock().as_ref() {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        }))
    }

    /// `@@TRANCOUNT` and the IMPLICIT_TRANSACTIONS bit of `@@OPTIONS`: what is open on the
    /// server, whatever started it. Not asked while the connection is down (it would reconnect).
    fn transaction_status(&mut self) -> Option<GgsResult<gogosql_data::ServerTransaction>> {
        if self.client.is_none() || self.transaction_lost {
            return None;
        }
        Some(
            self.query("SELECT @@TRANCOUNT, @@OPTIONS & 2", &[])
                .map(|(_, rows)| {
                    let number = |i: usize| {
                        rows.first()
                            .and_then(|r| r.get(i))
                            .and_then(|v| v.to_invariant_string())
                            .and_then(|t| t.trim().parse::<i64>().ok())
                            .unwrap_or(0)
                    };
                    let open = number(0) > 0;
                    self.note_transaction(open);
                    gogosql_data::ServerTransaction {
                        implicit_mode: number(1) != 0,
                        open: Some(open),
                    }
                }),
        )
    }

    /// A connection lost to a cancel is reopened on the next command, so it counts as alive,
    /// unless a transaction was lost with it: that breakage is not hidden.
    fn is_alive(&mut self) -> bool {
        if self.transaction_lost {
            return false;
        }
        if self.client.is_none() {
            return self.connect(&CancellationToken::none()).is_ok();
        }
        self.execute(
            "SELECT 1",
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .is_ok()
    }
}

impl Drop for SqlServerConnection {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            let _ = self.runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(2), client.close()).await
            });
        }
    }
}

/// Whether a batch may change what a cached description says: DDL anywhere in it changes a
/// table's key, `sp_rename` its names, USE which tables the same text names. Any other EXEC is
/// not one: a procedure call is far more often a read, and a USE inside it is still seen through
/// its ENVCHANGE token.
fn is_context_change(sql: &str) -> bool {
    words(sql).any(|word| {
        let name = word.rsplit('.').next().unwrap_or(word);
        ["CREATE", "ALTER", "DROP", "USE", "SP_RENAME"]
            .iter()
            .any(|k| k.eq_ignore_ascii_case(name))
    })
}

/// A savepoint name as a bracketed identifier.
fn quote_savepoint(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// What the first command after a dropped connection reports when a transaction was open.
pub fn transaction_lost_error() -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_MssqlTransactionLost")
            .code("GGS-MSSQL-0004")
            .technical("the connection was reset and the server rolled back the open transaction"),
    )
}

/// The login did not finish within [`CONNECT_TIMEOUT`].
pub fn connect_timeout_error(address: &str) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_MssqlConnectTimeout")
            .arg(address)
            .arg(CONNECT_TIMEOUT.as_secs())
            .code("GGS-MSSQL-0002")
            .technical(format!(
                "no connection to {address} within {} seconds",
                CONNECT_TIMEOUT.as_secs()
            )),
    )
}

/// The TLS handshake of the login failed. `server_requires`: the server answered ENCRYPT_REQ, so
/// turning encryption off cannot help; otherwise it can.
pub fn tls_handshake_error(server_requires: bool, detail: &str) -> GgsError {
    let (key, code) = if server_requires {
        ("Error_MssqlTlsRequired", "GGS-MSSQL-0007")
    } else {
        ("Error_MssqlTlsHandshake", "GGS-MSSQL-0006")
    };
    GgsError::detailed(
        ErrorDetail::new(key)
            .arg(detail)
            .code(code)
            .technical(format!("TLS handshake failed: {detail}")),
    )
}

/// The server's certificate was refused (CA file, pinned fingerprint, name or dates): the login
/// is not sent, with or without TLS.
pub fn certificate_rejected_error(detail: &str) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_MssqlCertificateRejected")
            .arg(detail)
            .code("GGS-MSSQL-0008")
            .technical(format!("server certificate refused: {detail}")),
    )
}

/// The server offers no TLS, but the connection verifies its identity or sends a client
/// certificate: the login is not sent in clear.
pub fn tls_unavailable_error() -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_MssqlTlsUnavailable")
            .code("GGS-MSSQL-0009")
            .technical("the server offers no TLS; the certificate settings demand it"),
    )
}

/// The driver gave up decoding a result (it panics on some column types, `sql_variant` above
/// all).
pub fn unreadable_result_error(detail: &str) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_MssqlUnreadableResult")
            .arg(detail)
            .code("GGS-MSSQL-0003")
            .technical(format!("the driver cannot read this result ({detail})")),
    )
}

/// What the first command after a dropped connection reports when no transaction was open.
fn session_reset_notice() -> String {
    gogosql_localization::trf::<&str>("Messages_MssqlSessionReset", &[])
}

/// A detail for a failure that happens before the engine is reached.
pub fn configuration_error(message: impl Into<String>) -> GgsError {
    let message = message.into();
    GgsError::detailed(
        ErrorDetail::new("Error_DatabaseFailure")
            .arg(&message)
            .code("GGS-MSSQL-0001")
            .technical(message),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::ValueKind;

    #[test]
    fn plaintext_fallback_only_when_encryption_is_off_and_not_required() {
        let failed = |server_requires, certificate_rejected| tiberius::error::Error::TlsHandshake {
            server_requires,
            certificate_rejected,
            message: "tls handshake eof".into(),
        };
        let level = |level| {
            let mut config = Config::new();
            config.encryption(level);
            config
        };
        let off = level(EncryptionLevel::Off);
        assert!(plaintext_fallback(&off, &failed(false, false)));
        assert!(!plaintext_fallback(&off, &failed(true, false)));
        // A refused certificate: the endpoint failed its identity check.
        assert!(!plaintext_fallback(&off, &failed(false, true)));
        assert!(!plaintext_fallback(
            &level(EncryptionLevel::Required),
            &failed(false, false)
        ));
        let io = tiberius::error::Error::Io {
            kind: std::io::ErrorKind::UnexpectedEof,
            message: "eof".into(),
        };
        assert!(!plaintext_fallback(&off, &io));
    }

    #[test]
    fn a_verified_identity_never_falls_back_to_plaintext() {
        let failed = tiberius::error::Error::TlsHandshake {
            server_requires: false,
            certificate_rejected: false,
            message: "protocol version".into(),
        };
        let mut pinned = Config::new();
        pinned.encryption(EncryptionLevel::Off);
        pinned.server_certificate_check(std::sync::Arc::new(|_: &[u8]| Ok(())));
        assert!(!plaintext_fallback(&pinned, &failed));
        let mut ca = Config::new();
        ca.encryption(EncryptionLevel::Off);
        ca.trust_cert_ca("ca.pem");
        assert!(!plaintext_fallback(&ca, &failed));
        let mut client = Config::new();
        client.encryption(EncryptionLevel::Off);
        client.client_certificate(vec![vec![0]], vec![0]);
        assert!(!plaintext_fallback(&client, &failed));
    }

    #[test]
    fn tls_handshake_failures_carry_their_codes() {
        let code = |error| match translate(error) {
            GgsError::Detailed(d) => d.code.clone(),
            other => panic!("unexpected {other:?}"),
        };
        let failed = |server_requires, certificate_rejected| {
            code(tiberius::error::Error::TlsHandshake {
                server_requires,
                certificate_rejected,
                message: "tls handshake eof".into(),
            })
        };
        assert_eq!(failed(false, false).as_deref(), Some("GGS-MSSQL-0006"));
        assert_eq!(failed(true, false).as_deref(), Some("GGS-MSSQL-0007"));
        assert_eq!(failed(true, true).as_deref(), Some("GGS-MSSQL-0008"));
        assert_eq!(
            code(tiberius::error::Error::TlsUnavailable).as_deref(),
            Some("GGS-MSSQL-0009")
        );
    }

    #[test]
    fn the_description_is_always_bounded() {
        let mut options = CommandOptions::default();
        assert_eq!(
            describe_lock_timeout_ms(&options),
            DESCRIBE_TIMEOUT_SECONDS * 1000
        );
        options.timeout_seconds = 3;
        assert_eq!(describe_lock_timeout_ms(&options), 3000);
        options.timeout_seconds = 600;
        assert_eq!(
            describe_lock_timeout_ms(&options),
            DESCRIBE_TIMEOUT_SECONDS * 1000
        );
        let batch = describe_batch(3000);
        assert!(batch.contains("SET LOCK_TIMEOUT 3000;"));
        assert!(batch.contains("BEGIN TRY"));
    }

    #[test]
    fn a_failed_or_stopped_description_keeps_the_session() {
        // Stop, a lock timeout or any server error during the description never drops the wire
        // (and so never marks the session as reset); only a broken wire does.
        assert!(!drops_wire(Bound::ServerSide, true, false));
        assert!(!drops_wire(Bound::ServerSide, false, false));
        assert!(drops_wire(Bound::ServerSide, false, true));
        // The user's own command still drops the wire Stop shut down.
        assert!(drops_wire(Bound::Interruptible, true, false));
        assert!(!drops_wire(Bound::Interruptible, false, false));
    }

    #[test]
    fn null_parameters_are_written_as_literals_and_not_bound() {
        let params: Vec<Parameter> =
            vec![("@p0".into(), Value::Null), ("@p1".into(), Value::Int(7))];
        let (sql, binds) = rewrite_parameters("UPDATE t SET blob = @p0 WHERE id = @p1", &params);
        assert_eq!(sql, "UPDATE t SET blob = NULL WHERE id = @P1");
        assert_eq!(binds.len(), 1);
    }

    #[test]
    fn named_parameters_become_positional_outside_strings_and_comments() {
        let params: Vec<Parameter> = vec![
            ("@p0".into(), Value::Int(1)),
            ("@p1".into(), Value::Text("x".into())),
        ];
        let (sql, binds) = rewrite_parameters(
            "SELECT '@p0', [@p1], @p1 -- @p0\nFROM t WHERE a = @p0 AND b = @@ROWCOUNT /* @p1 */ AND c = @p10",
            &params,
        );
        assert_eq!(
            sql,
            "SELECT '@p0', [@p1], @P2 -- @p0\nFROM t WHERE a = @P1 AND b = @@ROWCOUNT /* @p1 */ AND c = @p10"
        );
        assert_eq!(binds.len(), 2);
        // A Unicode literal and a nested comment hide their names as well.
        let (sql, _) = rewrite_parameters("SELECT N'@p0', /* a /* @p0 */ @p1 */ @P0", &params);
        assert_eq!(sql, "SELECT N'@p0', /* a /* @p0 */ @p1 */ @P1");
    }

    #[test]
    fn savepoint_names_are_quoted() {
        assert_eq!(quote_savepoint("sp1"), "[sp1]");
        assert_eq!(quote_savepoint("a]b; DROP"), "[a]]b; DROP]");
    }

    #[test]
    fn use_clears_descriptions_and_exec_does_not() {
        assert!(is_context_change("USE other"));
        assert!(is_context_change("alter table t add c int"));
        assert!(!is_context_change("EXEC dbo.p"));
        assert!(!is_context_change("SELECT 1"));
        assert!(is_context_change(
            "-- new key\nALTER TABLE t DROP CONSTRAINT pk"
        ));
        assert!(is_context_change("SELECT 1; DROP INDEX i ON t"));
        assert!(is_context_change("EXEC sp_rename N'dbo.t', N'u'"));
        assert!(is_context_change("EXEC sys.sp_rename N'dbo.t', N'u'"));
        assert!(!is_context_change("SELECT 'DROP' AS [alter] -- create"));
    }

    #[test]
    fn plan_modes_are_tracked_from_the_statement() {
        assert_eq!(plan_mode_change("SET SHOWPLAN_XML ON"), Some(true));
        assert_eq!(plan_mode_change("set showplan_xml off;"), Some(false));
        assert_eq!(plan_mode_change("SET NOCOUNT ON"), None);
        assert_eq!(plan_mode_change("SELECT 1"), None);
        assert_eq!(plan_mode_change("SET NOCOUNT, NOEXEC ON"), Some(true));
        assert_eq!(plan_mode_change("PRINT 'SET NOEXEC ON'"), None);
        assert_eq!(plan_mode_change("-- SET FMTONLY ON\nSELECT 1"), None);
        assert_eq!(
            plan_mode_change("SET NOEXEC ON; SELECT 1; SET NOEXEC OFF"),
            Some(false)
        );
    }

    #[test]
    fn only_queries_are_described() {
        assert!(wants_description("  select * from t"));
        assert!(wants_description(
            "WITH c AS (SELECT 1 AS n) SELECT n FROM c"
        ));
        assert!(!wants_description("EXEC dbo.p"));
        assert!(wants_description("-- report\n/* v2 */ SELECT * FROM t"));
        assert!(wants_description("(SELECT 1) UNION (SELECT 2)"));
        assert!(!wants_description(
            "INSERT INTO t OUTPUT inserted.* VALUES (1)"
        ));
    }

    #[test]
    fn a_description_maps_visible_columns_to_their_origin() {
        let names = [
            "is_hidden",
            "column_ordinal",
            "name",
            "source_database",
            "source_schema",
            "source_table",
            "source_column",
            "is_identity_column",
            "is_part_of_unique_key",
            "is_updateable",
            "is_computed_column",
        ];
        let columns: Vec<DriverColumn> = names
            .iter()
            .map(|n| DriverColumn::new(*n, "x", ValueKind::Text))
            .collect();
        let t = |s: &str| Value::Text(s.into());
        let rows = vec![
            vec![
                Value::Bool(false),
                Value::Int(2),
                t("label"),
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Bool(false),
                Value::Bool(false),
                Value::Bool(false),
                Value::Bool(false),
            ],
            vec![
                Value::Bool(false),
                Value::Int(1),
                t("id"),
                t("shop"),
                t("dbo"),
                t("orders"),
                t("id"),
                Value::Bool(true),
                Value::Bool(true),
                Value::Bool(false),
                Value::Bool(false),
            ],
            vec![
                Value::Bool(true),
                Value::Int(3),
                t("k"),
                t("shop"),
                t("dbo"),
                t("orders"),
                t("k"),
                Value::Bool(false),
                Value::Bool(true),
                Value::Bool(true),
                Value::Bool(false),
            ],
        ];
        let origins = origins_from_description(&columns, &rows);
        assert_eq!(origins.len(), 2);
        let id = origins[0].as_ref().unwrap();
        assert_eq!(
            (id.table.as_str(), id.column.as_str(), id.schema.as_deref()),
            ("orders", "id", Some("dbo"))
        );
        assert!(id.is_key && id.is_auto_increment && id.is_read_only);
        // The hidden `k` is the rest of the key: the visible `id` alone is only part of it.
        assert_eq!(id.key_columns, Some(2));
        assert!(origins[1].is_none());

        // The key column selected twice (`SELECT id, id AS copy, label`) is still one key column.
        let mut twice = rows.clone();
        let mut copy = rows[1].clone();
        copy[1] = Value::Int(4);
        copy[2] = t("copy");
        twice.push(copy);
        let origins = origins_from_description(&columns, &twice);
        assert_eq!(origins.len(), 3);
        assert_eq!(origins[0].as_ref().unwrap().key_columns, Some(2));
        assert_eq!(origins[2].as_ref().unwrap().key_columns, Some(2));
    }

    #[test]
    fn results_keep_the_order_of_the_batch() {
        let set = |n: usize| CollectedSet {
            columns: Vec::new(),
            rows: vec![vec![Value::Int(n as i64)]],
            truncated: false,
        };
        let results = assemble(
            vec![set(0), set(1)],
            &[Outcome::Affected(3), Outcome::Rows(0), Outcome::Rows(1)],
        );
        assert!(matches!(results[0], DriverResult::Affected(3)));
        assert!(
            matches!(&results[1], DriverResult::Rows { rows, .. } if rows[0][0] == Value::Int(0))
        );
        assert!(
            matches!(&results[2], DriverResult::Rows { rows, .. } if rows[0][0] == Value::Int(1))
        );
    }
}
