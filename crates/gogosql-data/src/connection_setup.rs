//! What happens around an engine's own `connect` (**Decorator**, GoF): the password taken from a
//! command, the SSH tunnel or SOCKS proxy the driver is pointed at, and, once connected, the
//! connection's start-up SQL and default schema.

use crate::driver::DriverConnection;
use crate::provider::DatabaseProvider;
use gogosql_abstractions::connection_options::{
    self as opts, PasswordSource, ProxyOptions, SshOptions,
};
use gogosql_abstractions::{ConnectionDescriptor, ConnectionParameterKind, GgsError, GgsResult};
use parking_lot::Mutex;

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

/// Runs the password command and returns what it printed (first line, trimmed).
pub fn run_password_command(command: &str) -> GgsResult<String> {
    let output = if cfg!(windows) {
        std::process::Command::new("cmd")
            .args(["/C", command])
            .output()
    } else {
        std::process::Command::new("sh")
            .args(["-c", command])
            .output()
    }
    .map_err(|e| GgsError::other(format!("The password command could not run: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(GgsError::other(format!(
            "The password command failed ({}): {}",
            output.status,
            stderr.trim()
        )));
    }
    let text = String::from_utf8_lossy(&output.stdout);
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
) -> GgsResult<ConnectionDescriptor> {
    let mut d = descriptor.clone();
    if PasswordSource::of(descriptor) == PasswordSource::Command
        && let Some(name) = password_parameter(provider)
    {
        let command = descriptor.parameter(opts::PASSWORD_COMMAND, "");
        if !command.trim().is_empty() {
            let password = run_password_command(&command)?;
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
        .ok_or_else(|| GgsError::other("A tunnel needs the server's port."))?;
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
        let opened = gogosql_tunnel::open(config).map_err(GgsError::other)?;
        tracing::info!(name = %descriptor.display_name, port = opened.local_port(), "tunnel opened");
        *slot = Some(opened);
    }
    let local = slot.as_ref().map(|t| t.local_port()).unwrap_or_default();
    d.parameters.insert("Host".into(), "127.0.0.1".into());
    d.parameters.insert("Port".into(), local.to_string());
    Ok(d)
}

/// The statement that makes `schema` the default, per engine.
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
            .map_err(|e| GgsError::other(format!("The default schema could not be set: {e}")))?;
    }
    let startup = descriptor.parameter(opts::STARTUP_SQL, "");
    if !startup.trim().is_empty() {
        for statement in dialect.split(&startup) {
            conn.execute(&statement.text, &[]).map_err(|e| {
                GgsError::other(format!(
                    "Start-up SQL failed at \"{}\": {e}",
                    statement.text
                ))
            })?;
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
