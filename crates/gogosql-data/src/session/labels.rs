//! The connection's settings as an open session sees them. What the connection is called and how
//! it is guarded (name, environment, colour, safety rules) follow the saved connection while the
//! session is open; how it reaches the server stays what it was opened with.

use super::Session;
use gogosql_abstractions::ConnectionDescriptor;
use gogosql_abstractions::connection_options::with_labels_of;
use std::sync::OnceLock;

/// The descriptors a session has had, the one in force last. Earlier ones are kept, so that a
/// reader holds a plain reference and no lock; one is added only when the user edits the
/// connection.
pub(super) struct Versions {
    descriptor: ConnectionDescriptor,
    next: OnceLock<Box<Versions>>,
}

impl Versions {
    pub(super) fn new(descriptor: ConnectionDescriptor) -> Self {
        Self {
            descriptor,
            next: OnceLock::new(),
        }
    }

    /// The last version and how many came before it.
    fn last(&self) -> (&Self, usize) {
        let (mut last, mut count) = (self, 0);
        while let Some(next) = last.next.get() {
            (last, count) = (next, count + 1);
        }
        (last, count)
    }
}

impl Session {
    pub fn descriptor(&self) -> &ConnectionDescriptor {
        &self.descriptors.last().0.descriptor
    }

    /// Moves when [`Self::descriptor`] changes: for views that keep a caption made from it.
    pub fn descriptor_version(&self) -> usize {
        self.descriptors.last().1
    }

    /// Takes the name, environment, colour and safety rules of `saved`, the same connection as
    /// it is saved now, and passes them to the sessions of its other databases. Read-only is
    /// only ever turned on: turning it off needs a new connection. Whether anything changed.
    pub fn relabel(&self, saved: &ConnectionDescriptor) -> bool {
        let Some(updated) = with_labels_of(self.descriptor(), saved) else {
            return false;
        };
        for session in self.database_sessions() {
            if let Some(database) = &session.scope {
                let mut of_database = saved.clone();
                of_database.display_name = database_label(&saved.display_name, database);
                session.relabel(&of_database);
            }
        }
        let version = Box::new(Versions::new(updated));
        // Lost only to another relabel at the same moment, which is as recent.
        self.descriptors.last().0.next.set(version).is_ok()
    }
}

/// What the session of another database of connection `name` is called.
pub(super) fn database_label(name: &str, database: &str) -> String {
    format!("{name} ({database})")
}
