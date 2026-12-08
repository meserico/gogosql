//! Oracle through `DBMS_DEBUG_JDWP`: this client listens on a TCP port as a JDWP debugger, the
//! target session attaches with `DBMS_DEBUG_JDWP.CONNECT_TCP(host, port)` before running the
//! call, and the session's PL/SQL units appear as classes (`$Oracle.Procedure.OWNER.NAME`)
//! whose code indexes are source lines.
//!
//! Needs `DEBUG CONNECT SESSION` (plus `DEBUG ANY PROCEDURE` or a `DEBUG` grant for another
//! schema's routine), the `JDWP` network ACL from 12c on, and the unit compiled for debugging
//! (otherwise its classes carry no line table).

use super::jdwp::{self, Client, Event, Id, JValue, Location};
use super::{
    DebugFrame, DebugLocation, DebugProtocol, DebugReadiness, DebugVariable, RoutineDebugger,
    VariableClass, first_row, sql_literal,
};
use crate::driver::{CancelHandle, DriverConnection};
use crate::errors;
use crate::information_schema::text;
use gogosql_abstractions::GgsResult;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The host the database server reaches this client at, when its own view of the client's
/// address (`SYS_CONTEXT('USERENV', 'IP_ADDRESS')`) is wrong (NAT, containers).
pub const CALLBACK_HOST_ENV: &str = "GOGOSQL_DEBUG_CALLBACK_HOST";
/// A fixed listening port (for a firewall), instead of any free one.
pub const CALLBACK_PORT_ENV: &str = "GOGOSQL_DEBUG_CALLBACK_PORT";
/// The local address the listener binds (`0.0.0.0` for every interface), instead of the one
/// chosen by [`bind_address`].
pub const BIND_ADDRESS_ENV: &str = "GOGOSQL_DEBUG_BIND_ADDRESS";
/// The addresses (comma-separated) allowed to attach, instead of the database host's.
pub const PEER_ADDRESS_ENV: &str = "GOGOSQL_DEBUG_PEER_ADDRESS";

/// How long the listener waits for the target session to attach.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(120);
/// The longest a write to the target session, or a reply to a command, may take. The wait for a
/// stop has no limit (a breakpoint may be hours away) and is ended by the interrupt handle.
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

pub struct OracleDebugger;

// ---- network -------------------------------------------------------------------------------

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// The addresses a host name resolves to (none when it does not resolve).
fn resolve(host: &str) -> Vec<IpAddr> {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return vec![ip];
    }
    (host, 0)
        .to_socket_addrs()
        .map(|addrs| addrs.map(|a| a.ip()).collect())
        .unwrap_or_default()
}

fn unspecified_like(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    }
}

/// The local address the system routes packets for `to` from (a UDP `connect` sends nothing).
fn route_from(to: IpAddr) -> Option<IpAddr> {
    let socket = UdpSocket::bind((unspecified_like(to), 0)).ok()?;
    socket.connect((to, 9)).ok()?;
    socket
        .local_addr()
        .ok()
        .map(|a| a.ip())
        .filter(|ip| !ip.is_unspecified())
}

/// Whether `ip` is an address of this machine (it can be bound).
fn is_local(ip: IpAddr) -> bool {
    ip.is_loopback() || TcpListener::bind((ip, 0)).is_ok()
}

/// The network facts the listener is chosen from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DebugNetwork {
    /// The database host's addresses (empty when the connection names no host, a TNS alias).
    pub servers: Vec<IpAddr>,
    /// The addresses of the host the server calls back (`CALLBACK_HOST_ENV`, or the client
    /// address the server sees).
    pub callback: Vec<IpAddr>,
    /// [`BIND_ADDRESS_ENV`], when set.
    pub bind: Option<String>,
    /// [`PEER_ADDRESS_ENV`], when set.
    pub peers: Option<String>,
}

impl DebugNetwork {
    fn read(server_host: Option<&str>, callback_host: &str) -> Self {
        Self {
            servers: server_host.map(resolve).unwrap_or_default(),
            callback: resolve(callback_host),
            bind: env_value(BIND_ADDRESS_ENV),
            peers: env_value(PEER_ADDRESS_ENV),
        }
    }

    /// The one local address the listener binds: the address the database server reaches
    /// this client at, never every interface unless [`BIND_ADDRESS_ENV`] asks for it.
    ///
    /// In order: the configured address; the callback host, when it is an address of this
    /// machine; the local interface the system routes to the database server from; and, for a
    /// server on loopback (a local container behind a forwarded port, which calls back from
    /// its own network), the interface routing to the callback host or else the default
    /// route's.
    pub fn bind_address(&self) -> GgsResult<IpAddr> {
        if let Some(value) = &self.bind {
            return value
                .parse::<IpAddr>()
                .map_err(|_| errors::debugger_bad_bind_address(value));
        }
        if let Some(ip) = self.callback.iter().copied().find(|ip| is_local(*ip)) {
            return Ok(ip);
        }
        let routed = self.servers.iter().copied().find_map(route_from);
        if let Some(ip) = routed.filter(|ip| !ip.is_loopback()) {
            return Ok(ip);
        }
        let default_route = || {
            // Documentation-only addresses: nothing is sent, the route is only looked up.
            route_from(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)))
                .or_else(|| route_from(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1))))
        };
        Ok(self
            .callback
            .iter()
            .copied()
            .find_map(route_from)
            .filter(|ip| !ip.is_loopback())
            .or_else(default_route)
            .or(routed)
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)))
    }

    /// Whether a connection from `peer` may be the database server's: one of the configured
    /// peers, one of the server's addresses, or (for a server on this machine, a local
    /// container behind a forwarded port) an address of this machine. With no server address
    /// known and none configured, any peer is taken.
    pub fn accepts(&self, peer: IpAddr) -> bool {
        let peer = canonical(peer);
        if let Some(list) = &self.peers {
            return list
                .split(',')
                .flat_map(resolve)
                .any(|ip| canonical(ip) == peer);
        }
        if self.servers.is_empty() {
            return true;
        }
        if self.servers.iter().any(|ip| canonical(*ip) == peer) {
            return true;
        }
        self.servers
            .iter()
            .any(|ip| ip.is_loopback() || is_local(*ip))
            && is_local(peer)
    }
}

/// An IPv4 address mapped into IPv6 as the IPv4 address, so both spellings compare equal.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

/// `OWNER.NAME` of a routine id (the debugged routine's id is `OWNER.NAME`; units stepped
/// into carry their type after `#`, e.g. `HR.PKG#PACKAGE BODY`).
pub fn split_id(routine_id: &str) -> GgsResult<(String, String, Option<String>)> {
    let (unit, unit_type) = match routine_id.split_once('#') {
        Some((u, t)) => (u, Some(t.to_string())),
        None => (routine_id, None),
    };
    let (owner, name) = unit
        .split_once('.')
        .filter(|(o, n)| !o.is_empty() && !n.is_empty())
        .ok_or_else(|| errors::debugger_bad_routine_id(routine_id))?;
    Ok((owner.to_string(), name.to_string(), unit_type))
}

/// The routine id and display name of a class signature such as
/// `L$Oracle/Procedure/IT/GGS_DBG;`; `None` for anonymous blocks and built-ins.
pub fn class_routine(signature: &str) -> Option<(String, String)> {
    let inner = signature
        .trim_start_matches('L')
        .trim_end_matches(';')
        .replace('.', "/");
    let mut parts = inner.split('/');
    if parts.next()? != "$Oracle" {
        return None;
    }
    let kind = parts.next()?;
    let owner = parts.next()?;
    let name = parts.next()?;
    let suffix = match kind {
        "Procedure" | "Function" => "",
        "Package" => "#PACKAGE",
        "PackageBody" => "#PACKAGE BODY",
        "TypeBody" => "#TYPE BODY",
        "Type" => "#TYPE",
        "Trigger" => "#TRIGGER",
        _ => return None,
    };
    Some((format!("{owner}.{name}{suffix}"), format!("{owner}.{name}")))
}

/// The SQL reading a unit's source, line by line.
pub fn source_sql(routine_id: &str) -> GgsResult<String> {
    let (owner, name, unit_type) = split_id(routine_id)?;
    let types = match unit_type {
        Some(t) => sql_literal(&t),
        None => "'PROCEDURE', 'FUNCTION'".to_string(),
    };
    Ok(format!(
        "SELECT text FROM all_source WHERE owner = {} AND name = {} AND type IN ({types}) \
         ORDER BY line",
        sql_literal(&owner),
        sql_literal(&name)
    ))
}

/// The type name of a PL/SQL value's class signature (`L$Oracle/Builtin/NUMBER;` → `NUMBER`).
pub fn type_name(signature: &str) -> String {
    signature
        .trim_start_matches('L')
        .trim_end_matches(';')
        .rsplit(['/', '.'])
        .next()
        .unwrap_or_default()
        .to_string()
}

/// What the readiness probes found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OracleProbe {
    pub user: String,
    pub owner: String,
    pub name: String,
    /// `PROCEDURE` or `FUNCTION`; `None` when the routine was not found.
    pub object_type: Option<String>,
    pub debug_connect: bool,
    pub debug_any: bool,
    pub debug_grant: bool,
    /// The error of a probing `CONNECT_TCP` to a closed port (`None`: not probed).
    pub connect_error: Option<String>,
    /// The host the server calls back (this client), the only one the ACL hint grants.
    pub callback_host: String,
    pub debug_compiled: bool,
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Reads the probes into a verdict with the statement that would fix it.
/// The statement probing the network ACL: an attach to a closed port of `callback_host`, the
/// one host the readiness hint grants and the debugger's own `CONNECT_TCP` calls.
pub fn probe_statement(callback_host: &str) -> String {
    format!(
        "BEGIN DBMS_DEBUG_JDWP.CONNECT_TCP({}, 1); END;",
        sql_literal(callback_host)
    )
}

pub fn oracle_readiness(p: &OracleProbe) -> DebugReadiness {
    let user = quoted(&p.user);
    let missing = |reason_key, hint: String| DebugReadiness::Missing {
        reason_key,
        hint: Some(hint),
    };
    let Some(object_type) = &p.object_type else {
        return DebugReadiness::Missing {
            reason_key: "Debugger_OracleNotFound",
            hint: None,
        };
    };
    if !p.debug_connect {
        return missing(
            "Debugger_OracleNoDebugConnect",
            format!("GRANT DEBUG CONNECT SESSION TO {user};"),
        );
    }
    if !p.owner.eq_ignore_ascii_case(&p.user) && !p.debug_any && !p.debug_grant {
        return missing(
            "Debugger_OracleNoDebugAny",
            format!(
                "GRANT DEBUG ON {}.{} TO {user};  -- or: GRANT DEBUG ANY PROCEDURE TO {user};",
                quoted(&p.owner),
                quoted(&p.name)
            ),
        );
    }
    if let Some(error) = &p.connect_error {
        // ORA-24247: network access denied by access control list.
        if error.contains("24247") {
            return missing(
                "Debugger_OracleNoAcl",
                format!(
                    "BEGIN\n  DBMS_NETWORK_ACL_ADMIN.APPEND_HOST_ACE(host => '{}',\n    ace => xs$ace_type(privilege_list => xs$name_list('jdwp'),\n      principal_name => '{}', principal_type => xs_acl.ptype_db));\nEND;",
                    p.callback_host.replace('\'', "''"),
                    p.user.replace('\'', "''")
                ),
            );
        }
        if error.contains("01031") {
            return missing(
                "Debugger_OracleNoDebugConnect",
                format!("GRANT DEBUG CONNECT SESSION TO {user};"),
            );
        }
    }
    if !p.debug_compiled {
        return missing(
            "Debugger_OracleNotDebugCompiled",
            format!(
                "ALTER {object_type} {}.{} COMPILE DEBUG;",
                quoted(&p.owner),
                quoted(&p.name)
            ),
        );
    }
    DebugReadiness::Ready
}

fn count(conn: &mut dyn DriverConnection, sql: &str) -> bool {
    first_row(conn, sql)
        .ok()
        .and_then(|r| crate::information_schema::int(&r, 0))
        .unwrap_or(0)
        > 0
}

impl RoutineDebugger for OracleDebugger {
    fn readiness(
        &self,
        conn: &mut dyn DriverConnection,
        routine_id: &str,
    ) -> GgsResult<DebugReadiness> {
        let (owner, name, _) = split_id(routine_id)?;
        let (o, n) = (sql_literal(&owner), sql_literal(&name));
        let mut p = OracleProbe {
            user: text(&first_row(conn, "SELECT USER FROM dual")?, 0).unwrap_or_default(),
            owner: owner.clone(),
            name: name.clone(),
            callback_host: self.target_identity(conn)?,
            ..OracleProbe::default()
        };
        p.object_type = conn
            .query(
                &format!(
                    "SELECT object_type FROM all_objects WHERE owner = {o} AND object_name = {n} \
                     AND object_type IN ('PROCEDURE', 'FUNCTION')"
                ),
                &[],
            )?
            .1
            .first()
            .and_then(|r| text(r, 0));
        let (_, privs) = conn.query(
            "SELECT privilege FROM session_privs \
             WHERE privilege IN ('DEBUG CONNECT SESSION', 'DEBUG ANY PROCEDURE')",
            &[],
        )?;
        let privs: Vec<String> = privs.iter().filter_map(|r| text(r, 0)).collect();
        p.debug_connect = privs.iter().any(|s| s == "DEBUG CONNECT SESSION");
        p.debug_any = privs.iter().any(|s| s == "DEBUG ANY PROCEDURE");
        p.debug_grant = count(
            conn,
            &format!(
                "SELECT COUNT(*) FROM all_tab_privs WHERE table_schema = {o} AND table_name = {n} \
                 AND privilege = 'DEBUG'"
            ),
        );
        p.debug_compiled = count(
            conn,
            &format!(
                "SELECT COUNT(*) FROM all_plsql_object_settings WHERE owner = {o} AND name = {n} \
                 AND type IN ('PROCEDURE', 'FUNCTION') AND plsql_debug = 'TRUE'"
            ),
        ) || count(
            // Units compiled with PLSQL_OPTIMIZE_LEVEL 0/1 keep their line table too.
            conn,
            &format!(
                "SELECT COUNT(*) FROM all_plsql_object_settings WHERE owner = {o} AND name = {n} \
                 AND type IN ('PROCEDURE', 'FUNCTION') AND plsql_optimize_level < 2"
            ),
        );
        if p.debug_connect {
            // The network ACL cannot be read by the user it applies to; a connection attempt to
            // a closed port tells: ORA-24247 when the ACL refuses, a connection error otherwise.
            // The probe goes to the host the hint grants and the run calls back, so granting
            // the hint is what clears it.
            p.connect_error = match conn.query(&probe_statement(&p.callback_host), &[]) {
                Ok(_) => {
                    let _ = conn.query("BEGIN DBMS_DEBUG_JDWP.DISCONNECT; END;", &[]);
                    None
                }
                Err(e) => Some(e.to_string()),
            };
        }
        Ok(oracle_readiness(&p))
    }

    fn target_identity(&self, target: &mut dyn DriverConnection) -> GgsResult<String> {
        if let Ok(host) = std::env::var(CALLBACK_HOST_ENV)
            && !host.trim().is_empty()
        {
            return Ok(host.trim().to_string());
        }
        Ok(text(
            &first_row(
                target,
                "SELECT SYS_CONTEXT('USERENV', 'IP_ADDRESS') FROM dual",
            )?,
            0,
        )
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "127.0.0.1".into()))
    }

    fn prepare(
        &self,
        proxy: Box<dyn DriverConnection>,
        target_identity: &str,
        routine_id: &str,
        _call_sql: &str,
        server_host: Option<&str>,
    ) -> GgsResult<Box<dyn DebugProtocol>> {
        split_id(routine_id)?;
        let port: u16 = env_value(CALLBACK_PORT_ENV)
            .and_then(|p| p.parse().ok())
            .unwrap_or(0);
        let network = DebugNetwork::read(server_host, target_identity);
        let address = network.bind_address()?;
        let listener = TcpListener::bind((address, port)).map_err(|e| {
            errors::debugger_cannot_listen(&format!("{address}:{port}"), &e.to_string())
        })?;
        let port = listener
            .local_addr()
            .map_err(|e| errors::debugger_cannot_listen(&address.to_string(), &e.to_string()))?
            .port();
        tracing::info!(%address, port, "debugger: listening for the Oracle session");
        Ok(Box::new(OracleProtocol {
            proxy,
            listener: Some(listener),
            network,
            client: None,
            host: target_identity.to_string(),
            port,
            target: routine_id.to_string(),
            cancelled: Arc::new(AtomicBool::new(false)),
            socket: Arc::new(Mutex::new(None)),
            thread: 0,
            classes: HashMap::new(),
            line_tables: HashMap::new(),
            methods: HashMap::new(),
            breakpoints: Vec::new(),
            temporary: Vec::new(),
            step: None,
        }))
    }
}

struct Breakpoint {
    routine_id: String,
    line: i64,
    request: Option<i32>,
}

struct OracleProtocol {
    proxy: Box<dyn DriverConnection>,
    listener: Option<TcpListener>,
    /// Who may attach.
    network: DebugNetwork,
    client: Option<Client<TcpStream>>,
    host: String,
    port: u16,
    target: String,
    cancelled: Arc<AtomicBool>,
    socket: Arc<Mutex<Option<TcpStream>>>,
    thread: Id,
    /// Loaded classes: id → routine id.
    classes: HashMap<Id, Option<String>>,
    line_tables: HashMap<(Id, Id), Vec<(u64, i64)>>,
    methods: HashMap<Id, Vec<Id>>,
    breakpoints: Vec<Breakpoint>,
    /// The breakpoints on the target's first lines, cleared at the first stop.
    temporary: Vec<i32>,
    step: Option<i32>,
}

fn ended() -> gogosql_abstractions::GgsError {
    errors::debugger_session_ended()
}

impl OracleProtocol {
    fn client(&mut self) -> GgsResult<&mut Client<TcpStream>> {
        self.client.as_mut().ok_or_else(ended)
    }

    fn line_table(&mut self, class: Id, method: Id) -> GgsResult<Vec<(u64, i64)>> {
        if let Some(t) = self.line_tables.get(&(class, method)) {
            return Ok(t.clone());
        }
        let table = self.client()?.line_table(class, method).unwrap_or_default();
        self.line_tables.insert((class, method), table.clone());
        Ok(table)
    }

    fn class_methods(&mut self, class: Id) -> GgsResult<Vec<Id>> {
        if let Some(m) = self.methods.get(&class) {
            return Ok(m.clone());
        }
        let methods: Vec<Id> = self
            .client()?
            .methods(class)?
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        self.methods.insert(class, methods.clone());
        Ok(methods)
    }

    fn routine_of(&mut self, class: Id) -> GgsResult<Option<String>> {
        if let Some(r) = self.classes.get(&class) {
            return Ok(r.clone());
        }
        let signature = self.client()?.class_signature(class)?;
        let routine = class_routine(&signature).map(|(id, _)| id);
        self.classes.insert(class, routine.clone());
        Ok(routine)
    }

    /// The location of a line of a loaded class.
    fn location_of(&mut self, class: Id, line: i64) -> GgsResult<Option<Location>> {
        for method in self.class_methods(class)? {
            let table = self.line_table(class, method)?;
            if let Some(index) = jdwp::index_of_line(&table, line) {
                return Ok(Some(Location {
                    type_tag: 1,
                    class,
                    method,
                    index,
                }));
            }
        }
        Ok(None)
    }

    fn class_of(&self, routine_id: &str) -> Option<Id> {
        self.classes
            .iter()
            .find(|(_, r)| r.as_deref() == Some(routine_id))
            .map(|(c, _)| *c)
    }

    /// Arms the pending breakpoints of a loaded class.
    fn arm(&mut self, class: Id, routine_id: &str) -> GgsResult<()> {
        let pending: Vec<(usize, i64)> = self
            .breakpoints
            .iter()
            .enumerate()
            .filter(|(_, b)| b.request.is_none() && b.routine_id == routine_id)
            .map(|(i, b)| (i, b.line))
            .collect();
        for (i, line) in pending {
            if let Some(at) = self.location_of(class, line)? {
                let request = self.client()?.set_breakpoint(&at)?;
                self.breakpoints[i].request = Some(request);
            }
        }
        Ok(())
    }

    /// Resumes until the target stops in a routine with source; `Err` when the session ended.
    fn run_until_stop(&mut self) -> GgsResult<DebugLocation> {
        self.client()?.resume()?;
        loop {
            // Waiting for the next stop has no limit; every command keeps the reply timeout.
            let client = self.client()?;
            client.set_read_timeout(None)?;
            let events = client.next_events();
            client.set_read_timeout(Some(REPLY_TIMEOUT))?;
            let (_, events) = events?;
            let mut stop = None;
            for event in events {
                match event {
                    Event::VmDeath => {
                        self.client = None;
                        return Err(ended());
                    }
                    Event::ClassPrepare {
                        class, signature, ..
                    } => {
                        let routine = class_routine(&signature).map(|(id, _)| id);
                        self.classes.insert(class, routine.clone());
                        if let Some(routine) = routine {
                            if routine == self.target && self.temporary.is_empty() {
                                // Stop at the first line of each of the target's methods.
                                for method in self.class_methods(class)? {
                                    let table = self.line_table(class, method)?;
                                    if let Some(&(index, _)) = table.iter().min_by_key(|(_, l)| *l)
                                    {
                                        let at = Location {
                                            type_tag: 1,
                                            class,
                                            method,
                                            index,
                                        };
                                        let r = self.client()?.set_breakpoint(&at)?;
                                        self.temporary.push(r);
                                    }
                                }
                            }
                            self.arm(class, &routine)?;
                        }
                    }
                    Event::Stop {
                        thread, location, ..
                    } => stop = Some((thread, location)),
                    Event::VmStart { thread } => self.thread = thread,
                    Event::Other(_) => {}
                }
            }
            let Some((thread, location)) = stop else {
                self.client()?.resume()?;
                continue;
            };
            self.thread = thread;
            if let Some(step) = self.step.take() {
                let _ = self.client()?.clear_request(jdwp::kind::SINGLE_STEP, step);
            }
            match self.routine_of(location.class)? {
                Some(routine_id) => {
                    for r in std::mem::take(&mut self.temporary) {
                        let _ = self.client()?.clear_request(jdwp::kind::BREAKPOINT, r);
                    }
                    let table = self.line_table(location.class, location.method)?;
                    let line =
                        jdwp::line_of(&table, location.index).unwrap_or(location.index as i64);
                    let routine_name =
                        class_routine(&self.client()?.class_signature(location.class)?)
                            .map(|(_, n)| n)
                            .unwrap_or_default();
                    return Ok(DebugLocation {
                        routine_id,
                        line,
                        routine_name,
                    });
                }
                // An anonymous block (the call itself): nothing to show, go on.
                None => self.client()?.resume()?,
            }
        }
    }

    fn frame0(&mut self) -> GgsResult<(Id, Location)> {
        let thread = self.thread;
        self.client()?
            .frames(thread)?
            .into_iter()
            .next()
            .ok_or_else(|| errors::debugger_no_answer("StackFrame"))
    }

    /// The display text of a value (PL/SQL values are objects with a `_value` field).
    fn render(&mut self, value: &JValue) -> GgsResult<Option<String>> {
        Ok(match value {
            JValue::Object { id: 0, .. } | JValue::Void => None,
            JValue::Object { tag: b's', id } => Some(self.client()?.string_value(*id)?),
            JValue::Object { id, .. } => {
                let client = self.client()?;
                let class = client.object_class(*id)?;
                let fields = client.fields(class)?;
                match fields.iter().find(|(_, n, _)| n == "_value") {
                    Some((field, _, _)) => {
                        let v = client.object_values(*id, &[*field])?;
                        match v.first() {
                            Some(inner @ JValue::Object { tag: b's', .. }) => {
                                let inner = inner.clone();
                                self.render(&inner)?
                            }
                            Some(JValue::Object { .. }) | None => None,
                            Some(other) => self.render(other)?,
                        }
                    }
                    None => Some(type_name(&client.class_signature(class)?)),
                }
            }
            JValue::Int(i) => Some(i.to_string()),
            JValue::Float(f) => Some(f.to_string()),
            JValue::Bool(b) => Some(if *b { "TRUE" } else { "FALSE" }.into()),
        })
    }

    fn frame_variables(&mut self) -> GgsResult<Vec<(jdwp::SlotVar, JValue, bool)>> {
        let (frame, location) = self.frame0()?;
        let (args, vars) = self
            .client()?
            .variable_table(location.class, location.method)?;
        let visible: Vec<jdwp::SlotVar> = vars
            .into_iter()
            .filter(|v| v.slot < args || v.visible_at(location.index))
            .collect();
        let slots: Vec<(i32, u8)> = visible
            .iter()
            .map(|v| (v.slot, *v.signature.as_bytes().first().unwrap_or(&b'L')))
            .collect();
        let thread = self.thread;
        let values = self.client()?.frame_values(thread, frame, &slots)?;
        Ok(visible
            .into_iter()
            .zip(values)
            .map(|(v, value)| {
                let argument = v.slot < args;
                (v, value, argument)
            })
            .collect())
    }
}

impl DebugProtocol for OracleProtocol {
    fn target_prelude(&self) -> Option<String> {
        Some(format!(
            "BEGIN DBMS_DEBUG_JDWP.CONNECT_TCP({}, {}); END;",
            sql_literal(&self.host),
            self.port
        ))
    }

    fn target_epilogue(&self) -> Option<String> {
        Some("BEGIN DBMS_DEBUG_JDWP.DISCONNECT; END;".into())
    }

    fn interrupt_handle(&self) -> Option<CancelHandle> {
        let (flag, socket) = (self.cancelled.clone(), self.socket.clone());
        Some(Box::new(move || {
            flag.store(true, Ordering::SeqCst);
            if let Some(s) = socket.lock().as_ref() {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        }))
    }

    fn wait_for_target(&mut self) -> GgsResult<DebugLocation> {
        let listener = self.listener.take().ok_or_else(ended)?;
        listener
            .set_nonblocking(true)
            .map_err(errors::debugger_protocol)?;
        let started = Instant::now();
        let stream = loop {
            if self.cancelled.load(Ordering::SeqCst) {
                return Err(ended());
            }
            match listener.accept() {
                // Only the database server may attach: anyone else is dropped, and the wait
                // goes on.
                Ok((s, peer)) if self.network.accepts(peer.ip()) => break s,
                Ok((s, peer)) => {
                    tracing::warn!(%peer, "debugger: refused a connection not from the database server");
                    let _ = s.shutdown(std::net::Shutdown::Both);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if started.elapsed() > ATTACH_TIMEOUT {
                        return Err(errors::debugger_attach_timeout(&self.host, self.port));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(errors::debugger_protocol(e)),
            }
        };
        stream
            .set_nonblocking(false)
            .map_err(errors::debugger_protocol)?;
        let _ = stream.set_nodelay(true);
        stream
            .set_write_timeout(Some(REPLY_TIMEOUT))
            .and_then(|()| stream.set_read_timeout(Some(REPLY_TIMEOUT)))
            .map_err(errors::debugger_protocol)?;
        *self.socket.lock() = stream.try_clone().ok();
        // A Stop pressed after the accept but before the socket was stored found nothing to
        // shut down: honour it now.
        if self.cancelled.load(Ordering::SeqCst) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return Err(ended());
        }
        let mut client = Client::open(stream)?;
        // The VM start arrives first, the session suspended.
        let (_, events) = client.next_events()?;
        for e in events {
            if let Event::VmStart { thread } = e {
                self.thread = thread;
            }
        }
        client.set_request(jdwp::kind::CLASS_PREPARE, &[])?;
        self.client = Some(client);
        self.run_until_stop()
    }

    fn step_into(&mut self) -> GgsResult<DebugLocation> {
        let thread = self.thread;
        self.step = Some(self.client()?.set_step(thread, jdwp::STEP_INTO)?);
        self.run_until_stop()
    }

    fn step_over(&mut self) -> GgsResult<DebugLocation> {
        let thread = self.thread;
        self.step = Some(self.client()?.set_step(thread, jdwp::STEP_OVER)?);
        self.run_until_stop()
    }

    fn resume(&mut self) -> GgsResult<DebugLocation> {
        self.run_until_stop()
    }

    fn abort(&mut self) -> GgsResult<()> {
        if let Some(mut client) = self.client.take() {
            // Ends the target's call with ORA-30687 (session terminated by debugger).
            let body = client.out().i32(1).bytes;
            let _ = client.command(jdwp::cmd::VM, jdwp::cmd::VM_EXIT, &body);
        }
        Ok(())
    }

    fn source(&mut self, routine_id: &str) -> GgsResult<String> {
        let (_, rows) = self.proxy.query(&source_sql(routine_id)?, &[])?;
        Ok(rows
            .iter()
            .map(|r| {
                text(r, 0)
                    .unwrap_or_default()
                    .trim_end_matches(['\n', '\r'])
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    fn stack(&mut self) -> GgsResult<Vec<DebugFrame>> {
        let thread = self.thread;
        let frames = self.client()?.frames(thread)?;
        let mut out = Vec::new();
        for (level, (_, location)) in frames.into_iter().enumerate() {
            let signature = self.client()?.class_signature(location.class)?;
            let Some((routine_id, routine_name)) = class_routine(&signature) else {
                continue;
            };
            let table = self.line_table(location.class, location.method)?;
            out.push(DebugFrame {
                level: level as i64,
                routine_name,
                routine_id,
                line: jdwp::line_of(&table, location.index).unwrap_or(location.index as i64),
                arguments: String::new(),
            });
        }
        Ok(out)
    }

    fn variables(&mut self) -> GgsResult<Vec<DebugVariable>> {
        let mut out = Vec::new();
        for (var, value, argument) in self.frame_variables()? {
            out.push(DebugVariable {
                name: var.name.clone(),
                class: if argument {
                    VariableClass::Argument
                } else {
                    VariableClass::Local
                },
                line: i64::from(var.slot),
                is_const: false,
                type_name: type_name(&var.signature),
                value: self.render(&value)?,
            });
        }
        Ok(out)
    }

    fn deposit(&mut self, variable: &DebugVariable, value: &str) -> GgsResult<bool> {
        let Some((_, current, _)) = self
            .frame_variables()?
            .into_iter()
            .find(|(v, _, _)| i64::from(v.slot) == variable.line && v.name == variable.name)
        else {
            return Ok(false);
        };
        let JValue::Object { id, .. } = current else {
            return Ok(false);
        };
        if id == 0 {
            return Ok(false);
        }
        let client = self.client()?;
        let class = client.object_class(id)?;
        let Some((field, _, signature)) = client
            .fields(class)?
            .into_iter()
            .find(|(_, n, _)| n == "_value")
        else {
            return Ok(false);
        };
        let null = value.trim().eq_ignore_ascii_case("null");
        let encoded = match signature.as_bytes().first() {
            Some(b'I') => match value.trim().parse::<i32>() {
                Ok(i) => i.to_be_bytes().to_vec(),
                Err(_) => return Ok(false),
            },
            Some(b'L') => {
                let s = if null {
                    0
                } else {
                    client.create_string(value)?
                };
                client.out().object(s).bytes
            }
            _ => return Ok(false),
        };
        Ok(client.set_object_value(id, field, &encoded).is_ok())
    }

    fn set_breakpoint(&mut self, routine_id: &str, line: i64) -> GgsResult<()> {
        if self
            .breakpoints
            .iter()
            .any(|b| b.routine_id == routine_id && b.line == line)
        {
            return Ok(());
        }
        let mut request = None;
        if let Some(class) = self.class_of(routine_id) {
            let at = self
                .location_of(class, line)?
                .ok_or_else(|| errors::debugger_no_statement_at(line))?;
            request = Some(self.client()?.set_breakpoint(&at)?);
        }
        self.breakpoints.push(Breakpoint {
            routine_id: routine_id.to_string(),
            line,
            request,
        });
        Ok(())
    }

    fn drop_breakpoint(&mut self, routine_id: &str, line: i64) -> GgsResult<()> {
        if let Some(i) = self
            .breakpoints
            .iter()
            .position(|b| b.routine_id == routine_id && b.line == line)
        {
            let bp = self.breakpoints.remove(i);
            if let Some(r) = bp.request {
                self.client()?.clear_request(jdwp::kind::BREAKPOINT, r)?;
            }
        }
        Ok(())
    }
}

impl Drop for OracleProtocol {
    fn drop(&mut self) {
        // Detaching lets a still-running session go on without the debugger.
        if let Some(mut client) = self.client.take() {
            let _ = client.command(jdwp::cmd::VM, jdwp::cmd::VM_DISPOSE, &[]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_map_to_routines() {
        assert_eq!(
            class_routine("L$Oracle/Procedure/IT/GGS_DBG;"),
            Some(("IT.GGS_DBG".into(), "IT.GGS_DBG".into()))
        );
        assert_eq!(
            class_routine("$Oracle.PackageBody.HR.PKG"),
            Some(("HR.PKG#PACKAGE BODY".into(), "HR.PKG".into()))
        );
        assert_eq!(class_routine("L$Oracle/Builtin/NUMBER;"), None);
        assert_eq!(class_routine("Ljava/lang/String;"), None);
        assert_eq!(type_name("L$Oracle/Builtin/VARCHAR2;"), "VARCHAR2");
    }

    #[test]
    fn ids_split_and_source_is_queried_by_type() {
        assert_eq!(
            split_id("HR.PKG#PACKAGE BODY").unwrap(),
            ("HR".into(), "PKG".into(), Some("PACKAGE BODY".into()))
        );
        assert!(split_id("NODOT").is_err());
        let sql = source_sql("IT.P").unwrap();
        assert!(sql.contains("FROM all_source") && sql.contains("'PROCEDURE', 'FUNCTION'"));
        assert!(source_sql("O'X.P#TRIGGER").unwrap().contains("'O''X'"));
    }

    #[test]
    fn only_the_database_server_may_attach() {
        let remote: IpAddr = "203.0.113.7".parse().unwrap();
        let stranger: IpAddr = "198.51.100.9".parse().unwrap();
        let network = DebugNetwork {
            servers: vec![remote],
            ..DebugNetwork::default()
        };
        assert!(network.accepts(remote));
        assert!(network.accepts("::ffff:203.0.113.7".parse().unwrap()));
        assert!(!network.accepts(stranger));
        assert!(!network.accepts(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        // A server on this machine (a forwarded container) calls back from a local address.
        let local = DebugNetwork {
            servers: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            ..DebugNetwork::default()
        };
        assert!(local.accepts(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(!local.accepts(stranger));
        // Configured peers replace the server's addresses.
        let configured = DebugNetwork {
            servers: vec![remote],
            peers: Some("198.51.100.9, 192.0.2.4".into()),
            ..DebugNetwork::default()
        };
        assert!(configured.accepts(stranger));
        assert!(!configured.accepts(remote));
    }

    #[test]
    fn the_listener_binds_one_address() {
        let configured = DebugNetwork {
            bind: Some("0.0.0.0".into()),
            ..DebugNetwork::default()
        };
        assert!(configured.bind_address().unwrap().is_unspecified());
        assert!(
            DebugNetwork {
                bind: Some("not an address".into()),
                ..DebugNetwork::default()
            }
            .bind_address()
            .is_err()
        );
        // A loopback callback host is an address of this machine: bound as it is.
        let local = DebugNetwork {
            servers: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            callback: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            ..DebugNetwork::default()
        };
        assert_eq!(
            local.bind_address().unwrap(),
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        );
        // Never every interface by default.
        let remote = DebugNetwork {
            servers: vec!["203.0.113.7".parse().unwrap()],
            ..DebugNetwork::default()
        };
        assert!(!remote.bind_address().unwrap().is_unspecified());
    }

    #[test]
    fn readiness_names_the_missing_privilege() {
        let base = OracleProbe {
            user: "IT".into(),
            owner: "IT".into(),
            name: "P".into(),
            object_type: Some("PROCEDURE".into()),
            debug_connect: true,
            debug_compiled: true,
            ..OracleProbe::default()
        };
        assert_eq!(oracle_readiness(&base), DebugReadiness::Ready);
        let key = |p: &OracleProbe| match oracle_readiness(p) {
            DebugReadiness::Missing { reason_key, hint } => (reason_key, hint.unwrap_or_default()),
            DebugReadiness::Ready => ("", String::new()),
        };
        let (k, h) = key(&OracleProbe {
            debug_connect: false,
            ..base.clone()
        });
        assert_eq!(k, "Debugger_OracleNoDebugConnect");
        assert!(h.contains("GRANT DEBUG CONNECT SESSION TO \"IT\""));
        let (k, h) = key(&OracleProbe {
            owner: "HR".into(),
            ..base.clone()
        });
        assert_eq!(k, "Debugger_OracleNoDebugAny");
        assert!(h.contains("DEBUG ANY PROCEDURE"));
        let (k, h) = key(&OracleProbe {
            connect_error: Some("ORA-24247: network access denied".into()),
            callback_host: "10.0.0.5".into(),
            ..base.clone()
        });
        assert_eq!(k, "Debugger_OracleNoAcl");
        assert!(h.contains("APPEND_HOST_ACE") && h.contains("'jdwp'"));
        assert!(
            h.contains("host => '10.0.0.5'") && !h.contains("'*'"),
            "{h}"
        );
        // The probe tests the host the hint grants, so following the hint clears it.
        assert_eq!(
            probe_statement("10.0.0.5"),
            "BEGIN DBMS_DEBUG_JDWP.CONNECT_TCP('10.0.0.5', 1); END;"
        );
        // A refused connection to the closed port means the ACL let it through.
        assert_eq!(
            oracle_readiness(&OracleProbe {
                connect_error: Some("ORA-30683: failure establishing connection".into()),
                ..base.clone()
            }),
            DebugReadiness::Ready
        );
        let (k, h) = key(&OracleProbe {
            debug_compiled: false,
            ..base.clone()
        });
        assert_eq!(k, "Debugger_OracleNotDebugCompiled");
        assert_eq!(h, "ALTER PROCEDURE \"IT\".\"P\" COMPILE DEBUG;");
        assert_eq!(
            key(&OracleProbe {
                object_type: None,
                ..base
            })
            .0,
            "Debugger_OracleNotFound"
        );
    }
}
