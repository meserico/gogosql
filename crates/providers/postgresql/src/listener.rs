//! LISTEN / NOTIFY on a dedicated connection for the notification panel.
//!
//! The listening connection belongs to a background thread: it takes LISTEN / UNLISTEN orders
//! through a channel and, between orders, waits a short while for notifications, which it keeps
//! in a shared list the UI reads. Dropping the [`PgListener`] closes the connection.

use crate::driver::map_error;
use crate::{PostgreSqlProvider, SSL_MODE_PARAMETER, SslMode, TlsFiles, tls_connector};
use gogosql_abstractions::{ConnectionDescriptor, GgsResult};
use parking_lot::Mutex;
use postgres::fallible_iterator::FallibleIterator;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::Duration;

/// One notification as it arrived.
#[derive(Debug, Clone, PartialEq)]
pub struct PgNotification {
    pub received: chrono::DateTime<chrono::Local>,
    pub channel: String,
    pub pid: i32,
    pub payload: String,
}

enum Order {
    Listen(String),
    Unlisten(String),
    Notify(String, String),
}

/// How many notifications are kept; older ones are dropped (and counted) beyond it, so a busy
/// channel cannot grow the list without limit.
pub const MAX_NOTIFICATIONS: usize = 10_000;

/// The longest one round of waiting for notifications lasts before orders are served.
const ROUND: Duration = Duration::from_millis(250);
/// The most notifications taken in one round.
const ROUND_LIMIT: usize = 1_000;

/// What the listening thread shares with the UI.
#[derive(Default)]
pub struct ListenerShared {
    /// The newest [`MAX_NOTIFICATIONS`], oldest first. Changed only through
    /// [`ListenerShared::push_notifications`] and [`ListenerShared::clear_notifications`], which
    /// bump `version`.
    notifications: std::collections::VecDeque<PgNotification>,
    /// How many notifications were dropped to keep the cap since the last clear.
    dropped: u64,
    /// Bumped on every change to the notifications, so a reader copies them only when it moved.
    version: u64,
    pub channels: Vec<String>,
    /// The last error (a failed LISTEN, a lost connection).
    pub error: Option<String>,
    pub closed: bool,
}

impl ListenerShared {
    /// Appends what arrived, dropping the oldest beyond [`MAX_NOTIFICATIONS`].
    pub fn push_notifications(&mut self, arrived: impl IntoIterator<Item = PgNotification>) {
        self.notifications.extend(arrived);
        let excess = self.notifications.len().saturating_sub(MAX_NOTIFICATIONS);
        if excess > 0 {
            self.notifications.drain(..excess);
            self.dropped += excess as u64;
        }
        self.version += 1;
    }

    pub fn clear_notifications(&mut self) {
        self.notifications.clear();
        self.dropped = 0;
        self.version += 1;
    }

    pub fn notifications(&self) -> &std::collections::VecDeque<PgNotification> {
        &self.notifications
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn version(&self) -> u64 {
        self.version
    }
}

pub struct PgListener {
    orders: Sender<Order>,
    pub shared: Arc<Mutex<ListenerShared>>,
}

/// What a notification is sent with: the channel exactly as named (the same name `LISTEN`
/// receives from [`quote_channel`]) and the payload, both as parameters.
const NOTIFY_SQL: &str = "SELECT pg_catalog.pg_notify($1, $2)";

/// A channel name as an identifier: quoted, doubled quotes inside.
pub fn quote_channel(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl PgListener {
    /// Connects (blocking) and starts listening; `wake` is called whenever something changed.
    pub fn start(
        descriptor: &ConnectionDescriptor,
        wake: impl Fn() + Send + 'static,
    ) -> GgsResult<Self> {
        let mode = SslMode::parse(&descriptor.parameter(SSL_MODE_PARAMETER, "Prefer"));
        let tls = tls_connector(mode, &TlsFiles::from_descriptor(descriptor))?;
        let mut config = PostgreSqlProvider::build_config(descriptor)?;
        config.application_name("GoGoSql (LISTEN)");
        let client = config.connect(tls).map_err(|e| map_error(&e, None))?;
        let shared = Arc::new(Mutex::new(ListenerShared::default()));
        let (orders, rx) = channel();
        let thread_shared = shared.clone();
        std::thread::Builder::new()
            .name("pg-listen".into())
            .spawn(move || run(client, rx, thread_shared, wake))
            .map_err(|e| gogosql_abstractions::GgsError::other(e.to_string()))?;
        Ok(Self { orders, shared })
    }

    pub fn listen(&self, channel: &str) {
        let _ = self.orders.send(Order::Listen(channel.to_string()));
    }

    pub fn unlisten(&self, channel: &str) {
        let _ = self.orders.send(Order::Unlisten(channel.to_string()));
    }

    /// Sends a notification from the listening connection (handy for testing a channel).
    pub fn notify(&self, channel: &str, payload: &str) {
        let _ = self
            .orders
            .send(Order::Notify(channel.to_string(), payload.to_string()));
    }
}

fn run(
    mut client: postgres::Client,
    orders: Receiver<Order>,
    shared: Arc<Mutex<ListenerShared>>,
    wake: impl Fn(),
) {
    loop {
        loop {
            let order = match orders.try_recv() {
                Ok(order) => order,
                Err(TryRecvError::Empty) => break,
                // The listener was dropped: the connection closes with the client.
                Err(TryRecvError::Disconnected) => return,
            };
            let (sql, change) = match &order {
                Order::Listen(c) => (
                    format!("LISTEN {}", quote_channel(c)),
                    Some((c.clone(), true)),
                ),
                Order::Unlisten(c) => (
                    format!("UNLISTEN {}", quote_channel(c)),
                    Some((c.clone(), false)),
                ),
                // Channel and payload travel as parameters: no quoting, whatever the server's
                // `standard_conforming_strings` says about backslashes.
                Order::Notify(..) => (NOTIFY_SQL.to_string(), None),
            };
            let result = match &order {
                Order::Notify(c, p) => client.execute(NOTIFY_SQL, &[c, p]).map(|_| ()),
                _ => client.batch_execute(&sql),
            };
            let mut s = shared.lock();
            match result {
                Ok(()) => {
                    s.error = None;
                    match change {
                        Some((c, true)) if !s.channels.contains(&c) => s.channels.push(c),
                        Some((c, false)) => s.channels.retain(|x| *x != c),
                        _ => {}
                    }
                }
                Err(e) => s.error = Some(map_error(&e, Some(&sql)).to_string()),
            }
            drop(s);
            wake();
        }
        let mut arrived = Vec::new();
        let mut failed = None;
        {
            // One bounded round: a channel that never falls silent still yields to the UI and to
            // LISTEN / UNLISTEN orders (and to the listener being dropped) every round.
            let round = std::time::Instant::now();
            let mut notes = client.notifications();
            let mut iter = notes.timeout_iter(ROUND);
            loop {
                if arrived.len() >= ROUND_LIMIT || round.elapsed() >= ROUND {
                    break;
                }
                match iter.next() {
                    Ok(Some(n)) => arrived.push(PgNotification {
                        received: chrono::Local::now(),
                        channel: n.channel().to_string(),
                        pid: n.process_id(),
                        payload: n.payload().to_string(),
                    }),
                    Ok(None) => break,
                    Err(e) => {
                        failed = Some(map_error(&e, None).to_string());
                        break;
                    }
                }
            }
        }
        if !arrived.is_empty() || failed.is_some() {
            let mut s = shared.lock();
            s.push_notifications(arrived);
            if let Some(error) = failed {
                s.error = Some(error);
                s.closed = true;
                drop(s);
                wake();
                return;
            }
            drop(s);
            wake();
        }
        if client.is_closed() {
            let mut s = shared.lock();
            s.closed = true;
            drop(s);
            wake();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn channels_are_quoted() {
        assert_eq!(super::quote_channel("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn the_notification_list_is_bounded_and_versioned() {
        use super::{ListenerShared, MAX_NOTIFICATIONS, PgNotification};
        let note = |pid: i32| PgNotification {
            received: chrono::Local::now(),
            channel: "c".into(),
            pid,
            payload: String::new(),
        };
        let mut shared = ListenerShared::default();
        assert_eq!(shared.version(), 0);
        shared.push_notifications((0..MAX_NOTIFICATIONS as i32 + 5).map(note));
        assert_eq!(shared.notifications().len(), MAX_NOTIFICATIONS);
        assert_eq!(shared.dropped(), 5);
        assert_eq!(shared.notifications().front().map(|n| n.pid), Some(5));
        assert_eq!(shared.version(), 1);
        shared.clear_notifications();
        assert!(shared.notifications().is_empty());
        assert_eq!((shared.dropped(), shared.version()), (0, 2));
    }
}
