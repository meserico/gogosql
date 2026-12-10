//! Facade over open sessions.
//! Observer: listeners hear every session opened or closed.
//!
//! Sessions are fully independent, which is what allows several databases, of different
//! engines, to be queried at the same time in one window.

use crate::registry::ProviderRegistry;
use crate::session::Session;
use gogosql_abstractions::{CancellationToken, ConnectionDescriptor, GgsResult, ServerInfo};
use parking_lot::RwLock;
use std::sync::Arc;

#[derive(Clone)]
pub enum ConnectionEvent {
    Opened(Arc<Session>),
    Closed(uuid::Uuid),
}

pub type ConnectionListener = Box<dyn Fn(&ConnectionEvent) + Send + Sync>;

type SharedConnectionListener = Arc<dyn Fn(&ConnectionEvent) + Send + Sync>;

pub struct ConnectionManager {
    registry: Arc<ProviderRegistry>,
    sessions: RwLock<Vec<Arc<Session>>>,
    listeners: RwLock<Vec<SharedConnectionListener>>,
    /// Bumped whenever a session is added or removed: observers copy the list only on change.
    revision: std::sync::atomic::AtomicU64,
}

impl ConnectionManager {
    pub fn new(registry: Arc<ProviderRegistry>) -> Self {
        Self {
            registry,
            sessions: RwLock::new(Vec::new()),
            listeners: RwLock::new(Vec::new()),
            revision: std::sync::atomic::AtomicU64::new(0),
        }
    }
    /// Changes whenever the list of sessions changes.
    pub fn revision(&self) -> u64 {
        self.revision.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub fn registry(&self) -> &Arc<ProviderRegistry> {
        &self.registry
    }
    pub fn sessions(&self) -> Vec<Arc<Session>> {
        self.sessions.read().clone()
    }
    pub fn subscribe(&self, listener: ConnectionListener) {
        self.listeners.write().push(Arc::from(listener));
    }

    fn publish(&self, event: &ConnectionEvent) {
        // A snapshot: a listener may subscribe from its callback without deadlocking.
        let listeners = self.listeners.read().clone();
        for listener in listeners.iter() {
            listener(event);
        }
    }

    /// Opens a new session; the same descriptor may be open more than once.
    pub fn connect(
        &self,
        descriptor: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<Arc<Session>> {
        let provider = self.registry.get_required(&descriptor.provider_id)?;
        let session = Arc::new(Session::new(provider, descriptor.clone()));
        if let Err(error) = session.open(cancel) {
            // A half-open session must never reach the list, or the UI would offer a connection
            // that cannot serve a single statement.
            session.close();
            return Err(error);
        }
        self.sessions.write().push(session.clone());
        self.revision
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tracing::info!(
            name = %descriptor.display_name,
            provider = %descriptor.provider_id,
            session = %session.id(),
            "opened session"
        );
        self.publish(&ConnectionEvent::Opened(session.clone()));
        Ok(session)
    }

    /// Opens and closes a throwaway connection, returning what the server says it is.
    pub fn test(
        &self,
        descriptor: &ConnectionDescriptor,
        cancel: &CancellationToken,
    ) -> GgsResult<ServerInfo> {
        let provider = self.registry.get_required(&descriptor.provider_id)?;
        let session = Session::new(provider, descriptor.clone());
        let outcome = session.open(cancel).and_then(|()| {
            session
                .server_info()
                .ok_or_else(crate::errors::no_server_info)
        });
        session.close();
        outcome
    }

    /// Closes a session. What runs on it is cancelled first, so it ends as cancelled rather than
    /// failing half-way on a closed connection; listeners cancel work they own on hearing
    /// `Closed` (tasks are tagged with the session id as owner).
    pub fn disconnect(&self, session_id: uuid::Uuid) {
        let session = {
            let mut sessions = self.sessions.write();
            let Some(index) = sessions.iter().position(|s| s.id() == session_id) else {
                return;
            };
            let removed = sessions.remove(index);
            self.revision
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            removed
        };
        let databases: Vec<uuid::Uuid> =
            session.database_sessions().iter().map(|d| d.id()).collect();
        session.cancel_running();
        session.close();
        tracing::info!(session = %session_id, "closed session");
        // The database sessions closed with it: whatever listens for them lets go too.
        for id in databases {
            self.publish(&ConnectionEvent::Closed(id));
        }
        self.publish(&ConnectionEvent::Closed(session_id));
    }

    /// The session with this id: an open connection, or one of the database sessions the
    /// explorer made for one ([`Session::database_session`]).
    pub fn find(&self, session_id: uuid::Uuid) -> Option<Arc<Session>> {
        let sessions = self.sessions.read();
        sessions
            .iter()
            .find(|s| s.id() == session_id)
            .cloned()
            .or_else(|| {
                sessions.iter().find_map(|s| {
                    s.database_sessions()
                        .into_iter()
                        .find(|d| d.id() == session_id)
                })
            })
    }

    /// The open connection a session belongs to: itself, or the connection whose explorer made
    /// the database session. Disconnecting acts on it.
    pub fn connection_of(&self, session_id: uuid::Uuid) -> Option<Arc<Session>> {
        self.sessions
            .read()
            .iter()
            .find(|s| {
                s.id() == session_id || s.database_sessions().iter().any(|d| d.id() == session_id)
            })
            .cloned()
    }

    /// Starts the keep-alive thread: every few seconds each open session whose connection asks
    /// for keep-alive pings its idle connection (and reconnects a dead one, by its policy). The
    /// thread ends when the manager is dropped.
    pub fn start_keep_alive(self: &Arc<Self>) -> GgsResult<()> {
        let weak = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("gogosql-keepalive".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    let Some(manager) = weak.upgrade() else {
                        break;
                    };
                    for session in manager.sessions() {
                        session.keep_alive_tick();
                    }
                }
            })
            .map(drop)
            .map_err(crate::errors::keep_alive_no_thread)
    }

    pub fn disconnect_all(&self) {
        let ids: Vec<uuid::Uuid> = self.sessions.read().iter().map(|s| s.id()).collect();
        for id in ids {
            self.disconnect(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeProvider, descriptor};
    use parking_lot::Mutex;
    use std::sync::atomic::Ordering;

    fn manager(provider: Arc<FakeProvider>) -> ConnectionManager {
        ConnectionManager::new(Arc::new(ProviderRegistry::new(vec![provider])))
    }

    #[test]
    fn connect_registers_and_announces_and_disconnect_removes() {
        let provider = FakeProvider::new();
        let m = manager(provider.clone());
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        m.subscribe(Box::new(move |e| {
            seen.lock().push(match e {
                ConnectionEvent::Opened(_) => "opened",
                ConnectionEvent::Closed(_) => "closed",
            })
        }));
        let s = m
            .connect(&descriptor(false), &CancellationToken::none())
            .unwrap();
        assert!(s.is_open());
        assert_eq!(m.sessions().len(), 1);
        assert!(m.find(s.id()).is_some());
        m.disconnect(s.id());
        assert!(m.sessions().is_empty());
        assert!(!s.is_open());
        assert_eq!(*events.lock(), vec!["opened", "closed"]);
    }

    #[test]
    fn a_failed_connect_registers_nothing() {
        let provider = FakeProvider::new();
        provider.fail_connect.store(true, Ordering::SeqCst);
        let m = manager(provider);
        assert!(
            m.connect(&descriptor(false), &CancellationToken::none())
                .is_err()
        );
        assert!(m.sessions().is_empty());
    }

    #[test]
    fn test_reports_the_server_and_keeps_nothing_open() {
        let provider = FakeProvider::new();
        let m = manager(provider.clone());
        let info = m
            .test(&descriptor(false), &CancellationToken::none())
            .unwrap();
        assert_eq!(info.product_name, "Fake");
        assert!(m.sessions().is_empty());
        assert_eq!(provider.server.connects.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_unknown_engine_is_refused() {
        let m = manager(FakeProvider::new());
        let mut d = descriptor(false);
        d.provider_id = gogosql_abstractions::ProviderId::new("nope");
        assert!(m.connect(&d, &CancellationToken::none()).is_err());
    }

    #[test]
    fn disconnect_all_closes_everything() {
        let m = manager(FakeProvider::new());
        m.connect(&descriptor(false), &CancellationToken::none())
            .unwrap();
        m.connect(&descriptor(false), &CancellationToken::none())
            .unwrap();
        m.disconnect_all();
        assert!(m.sessions().is_empty());
    }
}
