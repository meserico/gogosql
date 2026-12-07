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
use std::time::{Duration, Instant};

/// The name of the engine's password parameter, when it has one.
pub fn password_parameter(provider: &dyn DatabaseProvider) -> Option<&'static str> {
    provider
        .connection_parameters()
        .into_iter()
        .find(|p| p.kind == ConnectionParameterKind::Password)
        .map(|p| p.name)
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

/// The system shell running `command`.
#[cfg(not(windows))]
fn shell_command(command: &str) -> Command {
    let mut c = Command::new("sh");
    c.args(["-c", command]);
    c
}

/// Runs the password command and returns what it printed (first line, trimmed). It reads no
/// input (stdin is closed, so a command that prompts fails at once), is stopped when `cancel`
/// fires or after `timeout`, and its output is read on helper threads so a large output cannot
/// block it.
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
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    };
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
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                return Err(crate::errors::password_command_failed(&e.to_string()));
            }
        }
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(GgsError::Cancelled);
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(crate::errors::password_command_timed_out(timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();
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
        for statement in dialect.split(&startup) {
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
