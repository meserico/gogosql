//! Tunnels in front of a database connection: an SSH local forward (password, key with
//! passphrase, agent, `~/.ssh/config`, a chain of jump hosts, keep-alive, known-hosts check) and/or a
//! SOCKS5 proxy. **Proxy** pattern (GoF): the engine's driver connects to `127.0.0.1:<port>` as
//! if it were the server, and this crate carries the bytes to the real one.
//!
//! Each tunnel owns one thread running a small tokio runtime, so the synchronous drivers and the
//! rest of the application never see async code. Dropping the [`Tunnel`] closes it.

mod socks;
mod ssh_config;

use gogosql_abstractions::connection_options::{ProxyOptions, SshAuth, SshCredentials, SshOptions};
use russh::client;
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};

pub use ssh_config::{HostConfig, lookup as lookup_ssh_config};

/// Everything a tunnel needs.
#[derive(Debug, Clone)]
pub struct TunnelConfig {
    pub ssh: Option<SshOptions>,
    pub proxy: Option<ProxyOptions>,
    /// The database server, as the SSH server (or the proxy) sees it.
    pub target_host: String,
    pub target_port: u16,
}

/// An open tunnel; the driver connects to `127.0.0.1:local_port`.
pub struct Tunnel {
    local_port: u16,
    alive: Arc<AtomicBool>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Tunnel {
    pub fn local_port(&self) -> u16 {
        self.local_port
    }
    /// False once the SSH connection under the tunnel has dropped.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Opens a tunnel and waits until it accepts connections (or fails, with a readable reason).
pub fn open(config: TunnelConfig) -> Result<Tunnel, String> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<u16, String>>();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let alive = Arc::new(AtomicBool::new(true));
    let flag = alive.clone();
    let thread = std::thread::Builder::new()
        .name("gogosql-tunnel".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("The tunnel could not start: {e}")));
                    return;
                }
            };
            runtime.block_on(run(config, ready_tx, shutdown_rx, flag));
        })
        .map_err(|e| format!("The tunnel could not start: {e}"))?;
    match ready_rx.recv_timeout(CONNECT_TIMEOUT + Duration::from_secs(5)) {
        Ok(Ok(port)) => Ok(Tunnel {
            local_port: port,
            alive,
            shutdown: Some(shutdown_tx),
            thread: Some(thread),
        }),
        Ok(Err(reason)) => {
            let _ = thread.join();
            Err(reason)
        }
        Err(_) => {
            let _ = shutdown_tx.send(());
            Err("The tunnel did not open in time.".into())
        }
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// A TCP connection to `host:port`, through the proxy when there is one.
async fn dial(proxy: Option<&ProxyOptions>, host: &str, port: u16) -> Result<TcpStream, String> {
    let connect = async {
        match proxy {
            Some(p) => socks::connect(p, host, port).await,
            None => TcpStream::connect((host, port))
                .await
                .map_err(|e| format!("{host}:{port}: {e}")),
        }
    };
    tokio::time::timeout(CONNECT_TIMEOUT, connect)
        .await
        .map_err(|_| format!("{host}:{port}: the connection timed out"))?
}

async fn run(
    config: TunnelConfig,
    ready: std::sync::mpsc::Sender<Result<u16, String>>,
    shutdown: tokio::sync::oneshot::Receiver<()>,
    alive: Arc<AtomicBool>,
) {
    let listener = match TcpListener::bind(("127.0.0.1", 0)).await {
        Ok(l) => l,
        Err(e) => {
            let _ = ready.send(Err(format!("No local port for the tunnel: {e}")));
            return;
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);

    match &config.ssh {
        Some(ssh) => {
            let sessions =
                match tokio::time::timeout(CONNECT_TIMEOUT, open_ssh(ssh, config.proxy.as_ref()))
                    .await
                {
                    Ok(Ok(s)) => s,
                    Ok(Err(e)) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                    Err(_) => {
                        let _ = ready.send(Err("The SSH connection timed out.".into()));
                        return;
                    }
                };
            let _ = ready.send(Ok(port));
            let handle = sessions.main.clone();
            let target_host = config.target_host.clone();
            let target_port = config.target_port;
            let serve = async move {
                loop {
                    let Ok((mut socket, peer)) = listener.accept().await else {
                        break;
                    };
                    let handle = handle.clone();
                    let host = target_host.clone();
                    tokio::spawn(async move {
                        match handle
                            .channel_open_direct_tcpip(
                                host,
                                u32::from(target_port),
                                "127.0.0.1",
                                u32::from(peer.port()),
                            )
                            .await
                        {
                            Ok(channel) => {
                                let mut stream = channel.into_stream();
                                let _ =
                                    tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
                            }
                            Err(e) => {
                                tracing::warn!(target: "gogosql_tunnel", "The SSH server refused the forward: {e}")
                            }
                        }
                    });
                }
            };
            let watch = {
                let handle = sessions.main.clone();
                async move {
                    while !handle.is_closed() {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            };
            tokio::select! {
                _ = serve => {}
                _ = shutdown => {}
                _ = watch => { tracing::warn!(target: "gogosql_tunnel", "The SSH connection closed."); }
            }
            alive.store(false, Ordering::SeqCst);
            let _ = sessions
                .main
                .disconnect(russh::Disconnect::ByApplication, "", "en")
                .await;
            // The jump hosts close last-first, each after the session it carried.
            for jump in sessions.jumps.iter().rev() {
                let _ = jump
                    .disconnect(russh::Disconnect::ByApplication, "", "en")
                    .await;
            }
        }
        None => {
            let Some(proxy) = config.proxy.clone() else {
                let _ = ready.send(Err("A tunnel needs SSH or a proxy.".into()));
                return;
            };
            // The proxy is checked once now, so a wrong address fails the connect clearly.
            if let Err(e) = dial(Some(&proxy), &config.target_host, config.target_port).await {
                let _ = ready.send(Err(e));
                return;
            }
            let _ = ready.send(Ok(port));
            let serve = async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        break;
                    };
                    let proxy = proxy.clone();
                    let host = config.target_host.clone();
                    let target_port = config.target_port;
                    tokio::spawn(async move {
                        if let Ok(mut remote) = dial(Some(&proxy), &host, target_port).await {
                            let _ = tokio::io::copy_bidirectional(&mut socket, &mut remote).await;
                        }
                    });
                }
            };
            tokio::select! {
                _ = serve => {}
                _ = shutdown => {}
            }
            alive.store(false, Ordering::SeqCst);
        }
    }
}

struct Sessions {
    main: Arc<client::Handle<HostKeyCheck>>,
    /// The ProxyJump hosts, in the order they are passed through.
    jumps: Vec<Arc<client::Handle<HostKeyCheck>>>,
}

/// Checks the server's key against `~/.ssh/known_hosts`: a known key passes, a changed key is
/// refused, an unknown one is remembered (trust on first use) only when the policy allows it.
struct HostKeyCheck {
    host: String,
    port: u16,
    accept_new: bool,
    refusal: Arc<Mutex<Option<String>>>,
}

impl client::Handler for HostKeyCheck {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(cert) => {
                russh::keys::PublicKey::new(cert.public_key().clone(), "")
            }
        };
        let fingerprint = key.fingerprint(Default::default()).to_string();
        match russh::keys::check_known_hosts(&self.host, self.port, &key) {
            Ok(true) => Ok(true),
            // Trust on first use only when known_hosts is missing or readable: one that exists
            // but cannot be opened reads as empty, and a changed key would then pass as a new one.
            Ok(false) if self.accept_new => match unreadable_known_hosts() {
                Some(reason) => {
                    *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                        "known_hosts could not be read ({reason}), so the key {fingerprint} of {} cannot be checked; the connection was refused.",
                        self.host
                    ));
                    Ok(false)
                }
                None => {
                    if let Err(e) =
                        russh::keys::known_hosts::learn_known_hosts(&self.host, self.port, &key)
                    {
                        tracing::warn!(target: "gogosql_tunnel", "known_hosts could not be updated: {e}");
                    }
                    tracing::info!(target: "gogosql_tunnel", "New SSH host {} remembered ({fingerprint}).", self.host);
                    Ok(true)
                }
            },
            Ok(false) => {
                *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                    "The SSH host {} is not in known_hosts (key {fingerprint}); the connection's policy refuses unknown hosts.",
                    self.host
                ));
                Ok(false)
            }
            Err(russh::keys::Error::KeyChanged { line }) => {
                *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                    "WARNING: the SSH host key of {} has CHANGED (known_hosts line {line}; now {fingerprint}). This may be an attack; the connection was refused.",
                    self.host
                ));
                Ok(false)
            }
            // A missing file reads as empty (above); any error here is a damaged or unreadable
            // file, which never counts as "unknown host", even under trust on first use.
            Err(e) => {
                *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("known_hosts could not be read: {e}"));
                Ok(false)
            }
        }
    }
}

/// Why `~/.ssh/known_hosts` exists but cannot be opened, `None` when it is missing or readable.
fn unreadable_known_hosts() -> Option<String> {
    let path = home()?.join(".ssh").join("known_hosts");
    match std::fs::File::open(&path) {
        Ok(_) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(format!("{}: {e}", path.display())),
    }
}

/// One SSH endpoint after `~/.ssh/config` is applied.
#[derive(Debug, Clone)]
struct Hop {
    host: String,
    port: u16,
    user: String,
    identity_files: Vec<PathBuf>,
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        Some(rest) => home().map(|h| h.join(rest)).unwrap_or_else(|| path.into()),
        None => PathBuf::from(path),
    }
}

/// Applies `~/.ssh/config` to an endpoint. `port` is `None` when the connection leaves it unset:
/// the config's `Port` applies then, else 22; a port that is set, 22 included, always wins.
fn resolve(host: &str, port: Option<u16>, user: &str, use_config: bool) -> (Hop, Option<String>) {
    let mut hop = Hop {
        host: host.to_string(),
        port: port.unwrap_or(22),
        user: user.to_string(),
        identity_files: Vec::new(),
    };
    let mut jump = None;
    let local_user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default();
    let mut identity_files = Vec::new();
    if use_config && let Some(found) = ssh_config::lookup(host) {
        if let Some(h) = found.host_name {
            // In HostName, `%h` is the alias as typed.
            hop.host = ssh_config::expand_tokens(
                &h,
                &ssh_config::Tokens {
                    host,
                    alias: host,
                    port: hop.port,
                    remote_user: user,
                    local_user: &local_user,
                },
            );
        }
        if port.is_none()
            && let Some(p) = found.port
        {
            hop.port = p;
        }
        if hop.user.is_empty()
            && let Some(u) = found.user
        {
            hop.user = u;
        }
        identity_files = found.identity_files;
        jump = found.proxy_jump;
    }
    if hop.user.is_empty() {
        hop.user = local_user.clone();
    }
    let tokens = ssh_config::Tokens {
        host: &hop.host,
        alias: host,
        port: hop.port,
        remote_user: &hop.user,
        local_user: &local_user,
    };
    hop.identity_files = identity_files
        .iter()
        .map(|f| expand(&ssh_config::expand_tokens(f, &tokens)))
        .collect();
    (hop, jump)
}

/// `[user@]host[:port]`, with an IPv6 host in brackets (`[::1]:2222`). The port is `None` when
/// the text has none.
fn parse_jump(text: &str) -> (String, String, Option<u16>) {
    let text = text.trim();
    let (user, rest) = match text.rsplit_once('@') {
        Some((u, r)) => (u.to_string(), r),
        None => (String::new(), text),
    };
    if let Some(bracketed) = rest.strip_prefix('[')
        && let Some((host, after)) = bracketed.split_once(']')
    {
        let port = after.strip_prefix(':').and_then(|p| p.parse().ok());
        return (user, host.to_string(), port);
    }
    // A bare IPv6 address has several colons and no port.
    match rest.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => match p.parse::<u16>() {
            Ok(port) => (user, h.to_string(), Some(port)),
            Err(_) => (user, rest.to_string(), None),
        },
        _ => (user, rest.to_string(), None),
    }
}

fn ssh_config(keep_alive: u64) -> Arc<client::Config> {
    Arc::new(client::Config {
        keepalive_interval: (keep_alive > 0).then(|| Duration::from_secs(keep_alive)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    })
}

/// Which host of the chain a hop is: each authenticates with credentials of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HopRole {
    /// The first jump host, the one the jump host credentials are typed for.
    FirstJump,
    /// A jump host after the first (`ProxyJump a,b`: b): it signs in with the agent and its
    /// own `IdentityFile`s only.
    LaterJump,
    Target,
}

/// The agent, then the hop's key files: what a later jump host signs in with.
static AGENT_AND_KEY_FILES: SshCredentials = SshCredentials {
    auth: SshAuth::Agent,
    password: String::new(),
    key_file: String::new(),
    key_passphrase: String::new(),
};

/// The credentials a hop authenticates with: the target's for the target, the jump host
/// credentials for the first jump host only, and the agent with the host's own key files for
/// every later one. A password (or key) is never offered to a host it was not typed for: the
/// first jump's password does not go to the second.
fn credentials_for(options: &SshOptions, role: HopRole) -> &SshCredentials {
    match role {
        HopRole::Target => &options.credentials,
        HopRole::FirstJump => &options.jump_credentials,
        HopRole::LaterJump => &AGENT_AND_KEY_FILES,
    }
}

async fn handshake<S: Stream + 'static>(
    stream: S,
    hop: &Hop,
    options: &SshOptions,
    role: HopRole,
) -> Result<client::Handle<HostKeyCheck>, String> {
    let refusal = Arc::new(Mutex::new(None));
    let handler = HostKeyCheck {
        host: hop.host.clone(),
        port: hop.port,
        accept_new: options.accept_new_host_keys,
        refusal: refusal.clone(),
    };
    let mut handle =
        client::connect_stream(ssh_config(options.keep_alive_seconds), stream, handler)
            .await
            .map_err(|e| {
                refusal
                    .lock()
                    .ok()
                    .and_then(|r| r.clone())
                    .unwrap_or_else(|| format!("SSH to {}:{} failed: {e}", hop.host, hop.port))
            })?;
    authenticate(&mut handle, hop, credentials_for(options, role)).await?;
    Ok(handle)
}

/// The key files tried for a hop: the one given, then the host's `IdentityFile`s, else the
/// usual files of `~/.ssh`.
fn key_candidates(key_file: &str, hop: &Hop) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if !key_file.is_empty() {
        candidates.push(expand(key_file));
    }
    candidates.extend(hop.identity_files.iter().cloned());
    if candidates.is_empty()
        && let Some(h) = home()
    {
        for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
            candidates.push(h.join(".ssh").join(name));
        }
    }
    candidates
}

/// Offers each key file of `candidates` that exists; `Ok(true)` once one is accepted, else the
/// reason the last one failed.
async fn try_key_files(
    handle: &mut client::Handle<HostKeyCheck>,
    user: &str,
    candidates: &[PathBuf],
    passphrase: &str,
) -> Result<Result<(), String>, String> {
    let hash = handle
        .best_supported_rsa_hash()
        .await
        .ok()
        .flatten()
        .flatten();
    let mut last = String::from("no key file");
    for path in candidates.iter().filter(|p| p.exists()) {
        let passphrase = (!passphrase.is_empty()).then_some(passphrase);
        let key = match russh::keys::load_secret_key(path, passphrase) {
            Ok(k) => k,
            Err(e) => {
                last = format!("{}: {e}", path.display());
                continue;
            }
        };
        let ok = handle
            .authenticate_publickey(
                user.to_string(),
                PrivateKeyWithHashAlg::new(Arc::new(key), hash),
            )
            .await
            .map_err(|e| e.to_string())?
            .success();
        if ok {
            return Ok(Ok(()));
        }
        last = format!("{} was refused", path.display());
    }
    Ok(Err(last))
}

async fn authenticate(
    handle: &mut client::Handle<HostKeyCheck>,
    hop: &Hop,
    credentials: &SshCredentials,
) -> Result<(), String> {
    let user = hop.user.clone();
    let failed = |what: &str| format!("SSH authentication of {user}@{} failed ({what}).", hop.host);
    match credentials.auth {
        SshAuth::Password => {
            let ok = handle
                .authenticate_password(user.clone(), credentials.password.clone())
                .await
                .map_err(|e| e.to_string())?
                .success();
            if ok {
                return Ok(());
            }
            // Servers that only offer keyboard-interactive still ask for the same password.
            if let Ok(client::KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. }) = handle
                .authenticate_keyboard_interactive_start(user.clone(), None::<String>)
                .await
            {
                let answers = prompts
                    .iter()
                    .map(|_| credentials.password.clone())
                    .collect();
                if let Ok(client::KeyboardInteractiveAuthResponse::Success) = handle
                    .authenticate_keyboard_interactive_respond(answers)
                    .await
                {
                    return Ok(());
                }
            }
            Err(failed("password"))
        }
        SshAuth::Key => {
            let candidates = key_candidates(&credentials.key_file, hop);
            try_key_files(handle, &user, &candidates, &credentials.key_passphrase)
                .await?
                .map_err(|last| failed(&last))
        }
        SshAuth::Agent => {
            let agent = agent_auth(handle, &user).await;
            if matches!(agent, Ok(true)) {
                return Ok(());
            }
            // Every host left to the agent also tries its own `IdentityFile`s (and the usual
            // key files), as OpenSSH does for the target and each host of a ProxyJump chain.
            if try_key_files(handle, &user, &key_candidates("", hop), "")
                .await?
                .is_ok()
            {
                return Ok(());
            }
            agent
                .and_then(|ok| {
                    ok.then_some(())
                        .ok_or_else(|| "no identity was accepted".into())
                })
                .map_err(|e| failed(&e))
        }
    }
}

#[cfg(unix)]
async fn agent_auth(handle: &mut client::Handle<HostKeyCheck>, user: &str) -> Result<bool, String> {
    let agent = russh::keys::agent::client::AgentClient::connect_env()
        .await
        .map_err(|e| format!("no SSH agent: {e}"))?;
    agent_try(handle, user, agent).await
}

#[cfg(windows)]
async fn agent_auth(handle: &mut client::Handle<HostKeyCheck>, user: &str) -> Result<bool, String> {
    // The OpenSSH agent of Windows first, then Pageant.
    if let Ok(agent) =
        russh::keys::agent::client::AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent")
            .await
        && agent_try(handle, user, agent).await?
    {
        return Ok(true);
    }
    let agent = russh::keys::agent::client::AgentClient::connect_pageant()
        .await
        .map_err(|e| format!("no SSH agent: {e}"))?;
    agent_try(handle, user, agent).await
}

async fn agent_try<R>(
    handle: &mut client::Handle<HostKeyCheck>,
    user: &str,
    mut agent: russh::keys::agent::client::AgentClient<R>,
) -> Result<bool, String>
where
    R: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let identities = agent
        .request_identities()
        .await
        .map_err(|e| format!("the agent did not answer: {e}"))?;
    let hash = handle
        .best_supported_rsa_hash()
        .await
        .ok()
        .flatten()
        .flatten();
    for identity in identities {
        let key = identity.public_key().into_owned();
        if let Ok(result) = handle
            .authenticate_publickey_with(user.to_string(), key, hash, &mut agent)
            .await
            && result.success()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn open_ssh(options: &SshOptions, proxy: Option<&ProxyOptions>) -> Result<Sessions, String> {
    let (hop, config_jump) = resolve(
        &options.host,
        options.port,
        &options.user,
        options.use_config,
    );
    let jump_text = if options.jump_host.is_empty() {
        config_jump.filter(|j| !j.eq_ignore_ascii_case("none"))
    } else {
        Some(options.jump_host.clone())
    };
    // `ProxyJump a,b` goes through a, then b: each hop is reached through the one before it.
    let jump_texts: Vec<&str> = jump_text
        .as_deref()
        .map(|j| {
            j.split(',')
                .map(str::trim)
                .filter(|j| !j.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut jumps: Vec<Arc<client::Handle<HostKeyCheck>>> = Vec::with_capacity(jump_texts.len());
    for text in jump_texts {
        let (user, host, port) = parse_jump(text);
        // As OpenSSH: the jump's own configured user, else the local user (never the target's).
        let (jump_hop, _) = resolve(&host, port, &user, options.use_config);
        let role = if jumps.is_empty() {
            HopRole::FirstJump
        } else {
            HopRole::LaterJump
        };
        let session = through(jumps.last(), proxy, &jump_hop, options, role).await?;
        jumps.push(Arc::new(session));
    }
    let main = through(jumps.last(), proxy, &hop, options, HopRole::Target).await?;
    Ok(Sessions {
        main: Arc::new(main),
        jumps,
    })
}

/// The SSH session with `hop`, reached directly (or through the proxy) when `previous` is
/// `None`, else through a channel of the previous jump host.
async fn through(
    previous: Option<&Arc<client::Handle<HostKeyCheck>>>,
    proxy: Option<&ProxyOptions>,
    hop: &Hop,
    options: &SshOptions,
    role: HopRole,
) -> Result<client::Handle<HostKeyCheck>, String> {
    match previous {
        None => handshake(dial(proxy, &hop.host, hop.port).await?, hop, options, role).await,
        Some(previous) => {
            let channel = previous
                .channel_open_direct_tcpip(hop.host.clone(), u32::from(hop.port), "127.0.0.1", 0)
                .await
                .map_err(|e| format!("The jump host could not reach {}: {e}", hop.host))?;
            handshake(channel.into_stream(), hop, options, role).await
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn jump_hosts_parse() {
        assert_eq!(
            super::parse_jump("me@bastion:2222"),
            ("me".into(), "bastion".into(), Some(2222))
        );
        assert_eq!(
            super::parse_jump("bastion"),
            ("".into(), "bastion".into(), None)
        );
        assert_eq!(
            super::parse_jump("me@[::1]:2222"),
            ("me".into(), "::1".into(), Some(2222))
        );
        assert_eq!(
            super::parse_jump("[fe80::1]"),
            ("".into(), "fe80::1".into(), None)
        );
        assert_eq!(super::parse_jump("::1"), ("".into(), "::1".into(), None));
    }

    #[test]
    fn jump_hosts_never_get_the_targets_credentials() {
        use gogosql_abstractions::connection_options::{SshAuth, SshCredentials, SshOptions};
        let options = SshOptions {
            host: "db-gw".into(),
            port: None,
            user: "me".into(),
            credentials: SshCredentials {
                auth: SshAuth::Password,
                password: "target".into(),
                ..Default::default()
            },
            jump_host: "jump.example".into(),
            jump_credentials: SshCredentials {
                auth: SshAuth::Agent,
                ..Default::default()
            },
            keep_alive_seconds: 30,
            accept_new_host_keys: true,
            use_config: false,
        };
        let jump = super::credentials_for(&options, super::HopRole::FirstJump);
        assert_eq!(jump.auth, SshAuth::Agent);
        assert!(jump.password.is_empty());
        // The first jump's password never reaches the second jump host.
        let options = SshOptions {
            jump_credentials: SshCredentials {
                auth: SshAuth::Password,
                password: "first-jump".into(),
                ..Default::default()
            },
            ..options
        };
        let later = super::credentials_for(&options, super::HopRole::LaterJump);
        assert_eq!(later.auth, SshAuth::Agent);
        assert!(later.password.is_empty() && later.key_file.is_empty());
        let target = super::credentials_for(&options, super::HopRole::Target);
        assert_eq!(target.password, "target");
    }

    #[test]
    fn an_explicit_port_wins_over_the_default() {
        let (hop, _) = super::resolve("h", Some(22), "u", false);
        assert_eq!(hop.port, 22);
        let (hop, _) = super::resolve("h", None, "u", false);
        assert_eq!(hop.port, 22);
        let (hop, _) = super::resolve("h", Some(2200), "u", false);
        assert_eq!(hop.port, 2200);
    }
}
