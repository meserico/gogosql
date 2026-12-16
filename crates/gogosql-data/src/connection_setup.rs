//! What happens around an engine's own `connect` (**Decorator**, GoF): the password taken from a
//! command, the SSH tunnel or SOCKS proxy the driver is pointed at, and, once connected, the
//! connection's start-up SQL and default schema.

use crate::driver::DriverConnection;
use crate::provider::DatabaseProvider;
use gogosql_abstractions::CancellationToken;
use gogosql_abstractions::connection_options::{
    self as opts, PasswordSource, ProxyOptions, SshOptions,
};
use gogosql_abstractions::{ConnectionDescriptor, ConnectionParameterKind, GgsError, GgsResult};
use parking_lot::Mutex;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The name of the engine's password parameter, when it has one.
pub fn password_parameter(provider: &dyn DatabaseProvider) -> Option<&'static str> {
    provider
        .connection_parameters()
        .into_iter()
        .find(|p| p.kind == ConnectionParameterKind::Password)
        .map(|p| p.name)
}

/// The password parameter a connect has to ask for: the connection asks every time, or keeps
/// its password but has none saved (never saved, or lost by the system's store), and the
/// authentication it uses takes a password (SQL Server's Windows sign-in does not). `None` when
/// the connection can open as it is.
pub fn password_to_ask(
    provider: &dyn DatabaseProvider,
    descriptor: &ConnectionDescriptor,
) -> Option<&'static str> {
    use gogosql_abstractions::connection_options::PasswordSource;
    let parameter = provider
        .connection_parameters()
        .into_iter()
        .find(|p| p.kind == ConnectionParameterKind::Password)?;
    if let Some((depends_on, values)) = parameter.shown_when {
        let value = descriptor
            .parameters
            .get(depends_on)
            .map(String::as_str)
            .or_else(|| default_of(provider, depends_on))
            .unwrap_or_default();
        if !values.contains(&value) {
            return None;
        }
    }
    let missing = descriptor
        .parameters
        .get(parameter.name)
        .is_none_or(String::is_empty);
    match PasswordSource::of(descriptor) {
        PasswordSource::Ask | PasswordSource::Saved if missing => Some(parameter.name),
        _ => None,
    }
}

fn default_of(provider: &dyn DatabaseProvider, name: &str) -> Option<&'static str> {
    provider
        .connection_parameters()
        .into_iter()
        .find(|p| p.name == name)
        .and_then(|p| p.default_value)
}

/// How long a password command may run before it is stopped: one that waits for input it will
/// never get must not hang the connect, the reconnect or the keep-alive for good.
pub const PASSWORD_COMMAND_TIMEOUT: Duration = Duration::from_secs(120);

/// The system shell running `command`. On Windows the text goes to `cmd /C` as is: the usual
/// argument quoting escapes `"` as `\"`, which `cmd` does not understand, so a quoted path
/// (`"C:\Program Files\…\tool.exe" show entry`) would reach it mangled.
#[cfg(windows)]
fn shell_command(command: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut c = Command::new("cmd");
    c.arg("/C").raw_arg(command);
    c
}

/// The system shell running `command`, in a process group of its own so that everything it
/// starts can be stopped with it ([`kill_tree`]).
#[cfg(not(windows))]
fn shell_command(command: &str) -> Command {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new("sh");
    c.args(["-c", command]).process_group(0);
    c
}

/// Stops the shell and every process it started: its process group on Unix (the shell leads
/// it), its process tree on Windows. Killing the shell alone left a compound command's
/// children running, holding the output pipe open.
fn kill_tree(child: &mut std::process::Child) {
    let pid = child.id().to_string();
    #[cfg(not(windows))]
    let killer = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    #[cfg(windows)]
    let killer = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !killer.is_ok_and(|s| s.success()) {
        let _ = child.kill();
    }
    let _ = child.wait();
}

/// Reads a pipe to its end on a helper thread; the bytes arrive on the returned channel.
fn drain(pipe: Option<Box<dyn Read + Send>>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = tx.send(bytes);
    });
    rx
}

/// Runs the password command and returns what it printed (first line, trimmed). It reads no
/// input (stdin is closed, so a command that prompts fails at once), is stopped with everything
/// it started when `cancel` fires or after `timeout`, and its output is read on helper threads
/// so a large output cannot block it; the wait for that output counts against the same
/// timeout, since a process the command left behind can keep the pipe open after it exits.
pub fn run_password_command(
    command: &str,
    cancel: &CancellationToken,
    timeout: Duration,
) -> GgsResult<String> {
    let mut child = shell_command(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| crate::errors::password_command_failed(&e.to_string()))?;
    let stdout = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let stderr = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let started = Instant::now();
    let timed_out = || crate::errors::password_command_timed_out(timeout.as_secs());
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                kill_tree(&mut child);
                return Err(crate::errors::password_command_failed(&e.to_string()));
            }
        }
        if cancel.is_cancelled() {
            kill_tree(&mut child);
            return Err(GgsError::Cancelled);
        }
        if started.elapsed() >= timeout {
            kill_tree(&mut child);
            return Err(timed_out());
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let mut collect = |rx: &mpsc::Receiver<Vec<u8>>| -> GgsResult<Vec<u8>> {
        loop {
            if cancel.is_cancelled() {
                kill_tree(&mut child);
                return Err(GgsError::Cancelled);
            }
            let left = timeout.saturating_sub(started.elapsed());
            if left.is_zero() {
                kill_tree(&mut child);
                return Err(timed_out());
            }
            match rx.recv_timeout(left.min(Duration::from_millis(100))) {
                Ok(bytes) => return Ok(bytes),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(Vec::new()),
            }
        }
    };
    let stdout = collect(&stdout)?;
    let stderr = collect(&stderr)?;
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        return Err(crate::errors::password_command_failed(&format!(
            "{status}: {}",
            stderr.trim()
        )));
    }
    let text = String::from_utf8_lossy(&stdout);
    Ok(text.lines().next().unwrap_or("").trim().to_string())
}

/// Whether the descriptor goes through a tunnel.
pub fn needs_tunnel(descriptor: &ConnectionDescriptor) -> bool {
    SshOptions::of(descriptor).is_some() || ProxyOptions::of(descriptor).is_some()
}

/// The descriptor the driver really connects with: password resolved and host/port pointed at
/// the tunnel. `tunnel` keeps the session's tunnel, reused while it is alive.
pub fn effective_descriptor(
    provider: &dyn DatabaseProvider,
    descriptor: &ConnectionDescriptor,
    tunnel: &Mutex<Option<gogosql_tunnel::Tunnel>>,
    cancel: &CancellationToken,
) -> GgsResult<ConnectionDescriptor> {
    let mut d = descriptor.clone();
    if PasswordSource::of(descriptor) == PasswordSource::Command
        && let Some(name) = password_parameter(provider)
    {
        let command = descriptor.parameter(opts::PASSWORD_COMMAND, "");
        if !command.trim().is_empty() {
            let password = run_password_command(&command, cancel, PASSWORD_COMMAND_TIMEOUT)?;
            d.parameters.insert(name.to_string(), password);
        }
    }
    if !needs_tunnel(descriptor) {
        return Ok(d);
    }
    let host_raw =
        descriptor.parameter("Host", default_of(provider, "Host").unwrap_or("localhost"));
    // SQL Server writes "host,port" and "host\instance"; an instance needs the browser service,
    // which a tunnel cannot reach, so only the port form is carried through.
    let (host, inline_port) = match host_raw.split_once(',') {
        Some((h, p)) => (h.trim().to_string(), p.trim().parse::<u16>().ok()),
        None => (
            host_raw.split('\\').next().unwrap_or("").trim().to_string(),
            None,
        ),
    };
    let port = inline_port
        .or_else(|| descriptor.parameter("Port", "").trim().parse().ok())
        .or_else(|| default_of(provider, "Port").and_then(|p| p.parse().ok()))
        .ok_or_else(crate::errors::tunnel_needs_port)?;
    let mut slot = tunnel.lock();
    let reuse = slot.as_ref().is_some_and(|t| t.is_alive());
    if !reuse {
        *slot = None;
        let config = gogosql_tunnel::TunnelConfig {
            ssh: SshOptions::of(descriptor),
            proxy: ProxyOptions::of(descriptor),
            target_host: host,
            target_port: port,
        };
        let opened = gogosql_tunnel::open(config)
            .map_err(|e| crate::errors::tunnel_failed(&e.to_string()))?;
        tracing::info!(name = %descriptor.display_name, port = opened.local_port(), "tunnel opened");
        *slot = Some(opened);
    }
    let local = slot.as_ref().map(|t| t.local_port()).unwrap_or_default();
    d.parameters.insert("Host".into(), "127.0.0.1".into());
    d.parameters.insert("Port".into(), local.to_string());
    Ok(d)
}

/// The statement that makes `schema` the default, per engine. SQL Server has no session default
/// schema (it belongs to the user): there the option names the default database, and the form
/// labels it so.
pub fn default_schema_sql(
    provider_id: &str,
    schema: &str,
    quote: &dyn Fn(&str) -> String,
) -> Option<String> {
    let q = quote(schema);
    match provider_id.to_ascii_lowercase().as_str() {
        "postgresql" => Some(format!("SET search_path TO {q}")),
        "mysql" | "sqlserver" => Some(format!("USE {q}")),
        "oracle" => Some(format!("ALTER SESSION SET CURRENT_SCHEMA = {q}")),
        "duckdb" => Some(format!("USE {q}")),
        _ => None,
    }
}

/// Runs the default-schema statement and the start-up SQL on a fresh connection.
pub fn after_connect(
    provider: &dyn DatabaseProvider,
    descriptor: &ConnectionDescriptor,
    conn: &mut dyn DriverConnection,
) -> GgsResult<()> {
    let dialect = provider.dialect();
    let schema = descriptor.parameter(opts::DEFAULT_SCHEMA, "");
    if !schema.trim().is_empty()
        && let Some(sql) = default_schema_sql(provider.id().as_str(), schema.trim(), &|s| {
            dialect.quote_identifier(s)
        })
    {
        conn.execute(&sql, &[])
            .map_err(|e| crate::errors::default_schema_failed(&e))?;
    }
    let startup = descriptor.parameter(opts::STARTUP_SQL, "");
    if !startup.trim().is_empty() {
        for statement in dialect.split_script(&startup).statements {
            conn.execute(&statement.text, &[])
                .map_err(|e| crate::errors::startup_sql_failed(&statement.text, &e))?;
        }
    }
    Ok(())
}

/// The cheapest statement that proves a connection is alive.
pub fn ping_sql(provider_id: &str) -> &'static str {
    match provider_id.to_ascii_lowercase().as_str() {
        "oracle" => "SELECT 1 FROM DUAL",
        _ => "SELECT 1",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A quoted program path reaches `cmd` intact (no `\"` escaping).
    #[cfg(windows)]
    #[test]
    fn a_quoted_program_path_runs_on_windows() {
        let out = run_password_command(
            r#""%SystemRoot%\System32\cmd.exe" /C echo secret"#,
            &CancellationToken::none(),
            Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(out, "secret");
    }

    #[cfg(unix)]
    #[test]
    fn the_password_command_prints_its_first_line() {
        let out = run_password_command(
            "printf 'secret\\nmore'",
            &CancellationToken::none(),
            PASSWORD_COMMAND_TIMEOUT,
        )
        .unwrap();
        assert_eq!(out, "secret");
    }

    #[cfg(unix)]
    #[test]
    fn a_password_command_that_waits_for_input_gets_none() {
        // stdin is closed: a read ends at once instead of waiting on the terminal.
        let out = run_password_command(
            "read x; echo \"got:$x\"",
            &CancellationToken::none(),
            Duration::from_secs(10),
        );
        assert!(matches!(out.as_deref(), Ok("got:") | Err(_)), "{out:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_password_command_that_hangs_is_stopped() {
        let started = Instant::now();
        let error = run_password_command(
            "sleep 30",
            &CancellationToken::none(),
            Duration::from_millis(300),
        )
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            matches!(&error, GgsError::Detailed(d) if d.code.as_deref() == Some("GGS-CONN-0002"))
        );
    }

    /// A command whose background child keeps the output open after the shell exited is
    /// still bounded by the timeout, and the child is stopped with it.
    #[cfg(unix)]
    #[test]
    fn a_child_holding_the_output_open_is_stopped() {
        let started = Instant::now();
        let error = run_password_command(
            "sleep 30 & echo secret",
            &CancellationToken::none(),
            Duration::from_millis(500),
        )
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            matches!(&error, GgsError::Detailed(d) if d.code.as_deref() == Some("GGS-CONN-0002"))
        );
    }

    /// Stopping a compound command stops the processes it started, not only the shell.
    #[cfg(unix)]
    #[test]
    fn the_whole_process_group_is_stopped() {
        let marker = std::env::temp_dir().join(format!("ggs-pwcmd-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let command = format!("sleep 1; touch '{}'; sleep 30", marker.display());
        let _ = run_password_command(
            &format!("({command}) & wait"),
            &CancellationToken::none(),
            Duration::from_millis(300),
        );
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!marker.exists(), "a child outlived the stop");
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_stops_the_password_command() {
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            trigger.cancel();
        });
        let started = Instant::now();
        let error =
            run_password_command("sleep 30", &cancel, PASSWORD_COMMAND_TIMEOUT).unwrap_err();
        assert!(error.is_cancelled());
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
